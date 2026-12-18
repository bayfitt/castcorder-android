use std::{
    net::{SocketAddr, SocketAddrV4, TcpStream},
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use control_proto::Key;
use sha2::{Digest, Sha256};
use snow::TransportState;

use crate::{
    configure_tcp, negotiate_control, nostr::{NostrSocket, Role}, relay::RelaySocket,
    tor::{TorClient, TorHost}, ControlSource, ControlStream, Result, RoomCode, SharedMediaRelay,
};

const RETRY: Duration = Duration::from_secs(4);

pub(crate) fn tor_key(room: &Key, admission: &Key) -> Key {
    let mut hash = Sha256::new();
    hash.update(b"Castcorder v4 Tor descriptor discovery\0");
    hash.update(room);
    hash.update(admission);
    hash.finalize().into()
}

#[derive(Clone, Copy, Default)]
enum Route {
    #[default]
    Derp,
    Nostr,
    Tor,
}

impl Route {
    fn order(self) -> [Self; 3] {
        match self {
            Self::Derp => [Self::Derp, Self::Nostr, Self::Tor],
            Self::Nostr => [Self::Nostr, Self::Derp, Self::Tor],
            Self::Tor => [Self::Tor, Self::Derp, Self::Nostr],
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Derp => "derp",
            Self::Nostr => "nostr",
            Self::Tor => "tor",
        }
    }
}

pub(crate) struct GuestSignaling {
    private_node: Key,
    derp: Option<RelaySocket>,
    media_relay: SharedMediaRelay,
    nostr: Option<NostrSocket>,
    tor: Option<TorClient>,
    tor_dir: Option<PathBuf>,
    preferred: Route,
}

impl GuestSignaling {
    pub(crate) fn new(private_node: Key, tor_dir: Option<PathBuf>) -> Self {
        Self {
            private_node,
            derp: None,
            media_relay: SharedMediaRelay::default(),
            nostr: None,
            tor: None,
            tor_dir,
            preferred: Route::Derp,
        }
    }

    pub(crate) fn media_relay(&self) -> SharedMediaRelay {
        self.media_relay.clone()
    }

    pub(crate) fn open(
        &mut self,
        code: &RoomCode,
    ) -> Result<(Box<dyn ControlStream>, TransportState, &'static str)> {
        if code.relay.is_none() {
            let address = SocketAddr::V4(SocketAddrV4::new(code.address, code.port));
            let stream = TcpStream::connect_timeout(&address, Duration::from_millis(1600))
                .map_err(|_| "Could not reach the invited phone on this Wi-Fi or hotspot".to_owned())?;
            configure_tcp(&stream)?;
            let mut stream: Box<dyn ControlStream> = Box::new(stream);
            let transport = negotiate_control(stream.as_mut(), code)?;
            return Ok((stream, transport, "lan"));
        }

        // Try another path before sending any join, update, or leave request.
        // Once a path authenticates the host, a failed request is not replayed.
        let mut errors = Vec::new();
        for route in self.preferred.order() {
            let mut stream = match self.stream(route, code) {
                Ok(Some(stream)) => stream,
                Ok(None) => continue,
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            };
            match negotiate_control(stream.as_mut(), code) {
                Ok(transport) => {
                    self.preferred = route;
                    return Ok((stream, transport, route.label()));
                }
                Err(error) => errors.push(format!("{}: {error}", route.label())),
            }
        }
        Err(format!("Could not reach the host phone. {}", errors.join(". ")))
    }

    fn stream(&mut self, route: Route, code: &RoomCode) -> Result<Option<Box<dyn ControlStream>>> {
        match route {
            Route::Derp => {
                let Some(url) = code.relay.as_deref() else { return Ok(None) };
                if self.derp.as_ref().is_none_or(|socket| !socket.is_open()) {
                    self.derp = None;
                    if let Ok(mut relay) = self.media_relay.lock() {
                        *relay = None;
                    }
                    let socket = RelaySocket::new(url, self.private_node)?;
                    if let Ok(mut relay) = self.media_relay.lock() {
                        *relay = Some(socket.media_handle());
                    }
                    self.derp = Some(socket);
                }
                let socket = self.derp.as_ref().expect("DERP connected");
                Ok(Some(Box::new(socket.dial(code.host_node)?)))
            }
            Route::Nostr => {
                let Some(url) = code.fallbacks.nostr.as_deref() else { return Ok(None) };
                if self.nostr.as_ref().is_none_or(|socket| !socket.is_open()) {
                    self.nostr = Some(NostrSocket::new(url, &code.admission, Role::Guest)?);
                }
                let socket = self.nostr.as_ref().expect("Nostr connected");
                match socket.dial() {
                    Ok(stream) => Ok(Some(Box::new(stream))),
                    Err(error) => {
                        self.nostr = None;
                        Err(error)
                    }
                }
            }
            Route::Tor => {
                let (Some(onion), Some(root)) = (code.fallbacks.onion.as_deref(), self.tor_dir.as_ref())
                    else { return Ok(None) };
                if self.tor.is_none() {
                    self.tor = Some(TorClient::new(root)?);
                }
                let client = self.tor.as_ref().expect("Tor client initialized");
                Ok(Some(Box::new(client.dial(onion, tor_key(&code.room, &code.admission))?)))
            }
        }
    }
}

impl Drop for GuestSignaling {
    fn drop(&mut self) {
        self.private_node.fill(0);
    }
}

/// Keep slow relay connections off the host coordinator's accept loop.
struct Connector<T> {
    pending: Option<mpsc::Receiver<Result<T>>>,
    ready: Option<T>,
    retry: Instant,
}

impl<T: Send + 'static> Connector<T> {
    fn new() -> Self {
        Self { pending: None, ready: None, retry: Instant::now() }
    }

    fn poll(&mut self, connect: impl FnOnce() -> Result<T> + Send + 'static) -> Option<&T> {
        if let Some(pending) = &self.pending {
            match pending.try_recv() {
                Ok(Ok(endpoint)) => {
                    self.ready = Some(endpoint);
                    self.pending = None;
                }
                Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.retry = Instant::now() + RETRY;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.ready.is_none() && self.pending.is_none() && Instant::now() >= self.retry {
            let (sender, receiver) = mpsc::sync_channel(1);
            self.pending = Some(receiver);
            thread::spawn(move || { let _ = sender.send(connect()); });
        }
        self.ready.as_ref()
    }
}

pub(crate) struct HostSignaling {
    derp: Connector<RelaySocket>,
    media_relay: SharedMediaRelay,
    nostr: Connector<NostrSocket>,
    tor: Option<TorHost>,
    private_node: Key,
}

impl HostSignaling {
    pub(crate) fn new(private_node: Key, tor: Option<TorHost>, media_relay: SharedMediaRelay) -> Self {
        Self { derp: Connector::new(), media_relay, nostr: Connector::new(), tor, private_node }
    }

    pub(crate) fn accept(&mut self, code: &RoomCode) -> Option<(Box<dyn ControlStream>, ControlSource)> {
        if self.derp.ready.as_ref().is_some_and(|socket| !socket.is_open()) {
            self.derp.ready = None;
        }
        if self.nostr.ready.as_ref().is_some_and(|socket| !socket.is_open()) {
            self.nostr.ready = None;
        }
        let derp = code.relay.clone().and_then(|url| {
            let private_node = self.private_node;
            self.derp.poll(move || RelaySocket::new(&url, private_node))
        });
        if let Ok(mut relay) = self.media_relay.lock() {
            *relay = derp.map(RelaySocket::media_handle);
        }
        let nostr = code.fallbacks.nostr.clone().and_then(|url| {
            let admission = code.admission;
            self.nostr.poll(move || NostrSocket::new(&url, &admission, Role::Host))
        });
        if let Some((stream, node)) = derp.and_then(RelaySocket::accept) {
            return Some((Box::new(stream), ControlSource::Derp(node)));
        }
        if let Some(stream) = nostr.and_then(NostrSocket::accept) {
            return Some((Box::new(stream), ControlSource::Rendezvous));
        }
        let stream = self.tor.as_ref()?.accept()?;
        configure_tcp(&stream).ok()?;
        Some((Box::new(stream), ControlSource::Rendezvous))
    }
}

impl Drop for HostSignaling {
    fn drop(&mut self) {
        self.private_node.fill(0);
    }
}
