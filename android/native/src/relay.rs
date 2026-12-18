//! DERP transport for encrypted Castcorder control streams and WireGuard datagrams.
//!
//! Callers own the end-to-end Noise and WireGuard sessions. This module
//! provides authenticated TLS to DERP, frame transport, and peer-key routing.

use control_proto::Key;
use std::{
    collections::HashMap,
    io::{self, ErrorKind, Read, Write},
    sync::{mpsc as std_mpsc, Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::{
    runtime::Builder as RuntimeBuilder,
    sync::{mpsc, watch},
    time,
};
use ts_derp::{DefaultClient, ServerConnInfo};
use ts_http_util::Client as _;
use ts_keys::{Export, ExportableKey, NodeKeyPair, NodePrivateKey, NodePublicKey};
use url::Url;

const MAGIC: &[u8; 4] = b"CCRL";
const MEDIA_MAGIC: &[u8; 4] = b"CCRM";
const VERSION: u8 = 1;
const HEADER_LEN: usize = 34;
const MEDIA_HEADER_LEN: usize = 8;
const DATA: u8 = 1;
const FINISH: u8 = 2;
const RESET: u8 = 3;
const MAX_FRAME_BYTES: usize = 16 * 1024;
const MAX_STREAM_BYTES: usize = 4 * 1024 * 1024;
const MAX_STREAMS: usize = 16;
const COMMAND_QUEUE: usize = 32;
const MEDIA_QUEUE: usize = 32;
const READ_QUEUE: usize = 8;
const ACCEPT_QUEUE: usize = 16;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_TIMEOUT: Duration = Duration::from_secs(8);
const READ_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_MEDIA_DATAGRAM_BYTES: usize = 65_507;

type Result<T> = std::result::Result<T, String>;
type Accepted = (RelayStream, Key);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct StreamId([u8; 16]);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct StreamKey {
    peer: Key,
    id: StreamId,
}

/// Shared TLS connection to one DERP region. Streams are routed by the peer's
/// Tailscale node key. All public blocking methods must run outside Tokio.
#[derive(Clone)]
pub(crate) struct RelaySocket {
    inner: Arc<RelaySocketInner>,
}

struct RelaySocketInner {
    local_key: Key,
    commands: mpsc::Sender<Command>,
    media_commands: mpsc::Sender<MediaSend>,
    media_received: Arc<Mutex<std_mpsc::Receiver<(Key, Vec<u8>)>>>,
    accepted: Mutex<std_mpsc::Receiver<Accepted>>,
    shutdown: watch::Sender<bool>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

/// Nonblocking access to encrypted peer datagrams on this socket's existing
/// DERP connection. The receive queue is shared across cloned handles and has
/// one logical consumer.
#[derive(Clone)]
pub(crate) struct RelayMediaHandle {
    inner: Arc<RelaySocketInner>,
}

struct MediaSend {
    peer: Key,
    packet: Vec<u8>,
}

enum Command {
    Open {
        key: StreamKey,
        incoming: std_mpsc::SyncSender<ReadEvent>,
        reply: std_mpsc::SyncSender<Result<()>>,
    },
    Write {
        key: StreamKey,
        bytes: Vec<u8>,
        reply: std_mpsc::SyncSender<io::Result<usize>>,
    },
    Finish {
        key: StreamKey,
        reply: std_mpsc::SyncSender<io::Result<()>>,
    },
    Drop {
        key: StreamKey,
    },
}

pub(crate) struct RelayStream {
    key: StreamKey,
    commands: mpsc::Sender<Command>,
    incoming: std_mpsc::Receiver<ReadEvent>,
    read_buffer: Vec<u8>,
    read_offset: usize,
    read_eof: bool,
    write_closed: bool,
    written: usize,
}

enum ReadEvent {
    Data(Vec<u8>),
    Error(ErrorKind, &'static str),
}

struct StreamState {
    incoming: Option<std_mpsc::SyncSender<ReadEvent>>,
    tx_sequence: u64,
    rx_sequence: u64,
    tx_bytes: usize,
    rx_bytes: usize,
    tx_closed: bool,
    rx_closed: bool,
}

struct WorkerState {
    local_key: Key,
    commands: mpsc::Sender<Command>,
    accepted: std_mpsc::SyncSender<Accepted>,
    media_received: std_mpsc::SyncSender<(Key, Vec<u8>)>,
    streams: HashMap<StreamKey, StreamState>,
}

impl RelaySocket {
    /// Connect to an HTTPS DERP URL with normal TLS certificate validation.
    pub(crate) fn new(url: &str, mut node_secret: Key) -> Result<Self> {
        if tokio::runtime::Handle::try_current().is_ok() {
            node_secret.fill(0);
            return Err("RelaySocket::new must run outside a Tokio runtime".to_owned());
        }
        let server = match server_info(url) {
            Ok(server) => server,
            Err(error) => {
                node_secret.fill(0);
                return Err(error);
            }
        };
        if let Err(error) = crate::network::ensure_rustls_provider() {
            node_secret.fill(0);
            return Err(error);
        }
        if node_secret == [0; 32] {
            node_secret.fill(0);
            return Err("The DERP node secret is invalid".to_owned());
        }

        let private = Export::<NodePrivateKey>::from_bytes(node_secret).import();
        node_secret.fill(0);
        let node = NodeKeyPair::from(private);
        let (commands, command_rx) = mpsc::channel(COMMAND_QUEUE);
        let (media_commands, media_command_rx) = mpsc::channel(MEDIA_QUEUE);
        let (media_received_tx, media_received_rx) = std_mpsc::sync_channel(MEDIA_QUEUE);
        let (accepted_tx, accepted_rx) = std_mpsc::sync_channel(ACCEPT_QUEUE);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (ready_tx, ready_rx) = std_mpsc::sync_channel(1);
        let worker_commands = commands.clone();
        let worker_media_received = media_received_tx;

        let worker = thread::Builder::new()
            .name("castcorder-derp-relay".to_owned())
            .spawn(move || {
                run_worker(
                    server,
                    node,
                    worker_commands,
                    worker_media_received,
                    command_rx,
                    media_command_rx,
                    accepted_tx,
                    shutdown_rx,
                    ready_tx,
                );
            })
            .map_err(|_| "Could not start the DERP control worker".to_owned())?;

        let connected_key = match ready_rx.recv_timeout(CONNECT_TIMEOUT + Duration::from_secs(2)) {
            Ok(Ok(key)) => key,
            Ok(Err(error)) => {
                let _ = shutdown_tx.send(true);
                let _ = worker.join();
                return Err(error);
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                let _ = shutdown_tx.send(true);
                let _ = worker.join();
                return Err("Timed out connecting to the DERP server".to_owned());
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                let _ = shutdown_tx.send(true);
                let _ = worker.join();
                return Err("The DERP worker stopped before connecting".to_owned());
            }
        };

        Ok(Self {
            inner: Arc::new(RelaySocketInner {
                local_key: connected_key,
                commands,
                media_commands,
                media_received: Arc::new(Mutex::new(media_received_rx)),
                accepted: Mutex::new(accepted_rx),
                shutdown: shutdown_tx,
                worker: Mutex::new(Some(worker)),
            }),
        })
    }

    pub(crate) fn local_key(&self) -> Key {
        self.inner.local_key
    }

    pub(crate) fn is_open(&self) -> bool {
        !self.inner.commands.is_closed()
    }

    /// Return a nonblocking encrypted-packet handle for this socket's DERP
    /// identity and connection. Clones share one bounded receive queue.
    pub(crate) fn media_handle(&self) -> RelayMediaHandle {
        RelayMediaHandle { inner: self.inner.clone() }
    }

    /// Register an outbound peer stream. The coordinator's Noise handshake is
    /// carried as encrypted stream data after this method returns.
    pub(crate) fn dial(&self, peer: Key) -> Result<RelayStream> {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err("Blocking DERP dial must run outside a Tokio runtime".to_owned());
        }
        if peer == [0; 32] || peer == self.inner.local_key {
            return Err("The DERP peer key is invalid".to_owned());
        }

        let key = StreamKey { peer, id: random_stream_id()? };
        let (stream, incoming) = create_stream(self.inner.commands.clone(), key);
        let (reply_tx, reply_rx) = std_mpsc::sync_channel(1);
        self.inner
            .commands
            .try_send(Command::Open { key, incoming, reply: reply_tx })
            .map_err(|_| "The DERP worker command queue is full or unavailable".to_owned())?;
        match reply_rx.recv_timeout(SEND_TIMEOUT + Duration::from_secs(1)) {
            Ok(Ok(())) => Ok(stream),
            Ok(Err(error)) => Err(error),
            Err(_) => Err("The DERP worker did not register the stream".to_owned()),
        }
    }

    /// Return the next inbound stream after its first encrypted data frame.
    /// This method never waits.
    pub(crate) fn accept(&self) -> Option<Accepted> {
        self.inner.accepted.lock().ok()?.try_recv().ok()
    }
}

impl RelayMediaHandle {
    /// Queue one raw end-to-end encrypted datagram for a DERP peer. This never
    /// waits; a full media queue returns `WouldBlock` without affecting the
    /// control stream queue.
    pub(crate) fn try_send_to(&self, peer: Key, encrypted_datagram: &[u8]) -> io::Result<()> {
        if peer == [0; 32] || peer == self.inner.local_key {
            return Err(io::Error::new(ErrorKind::InvalidInput, "DERP media peer key is invalid"));
        }
        let packet = encode_media_packet(encrypted_datagram)?;
        self.inner.media_commands
            .try_send(MediaSend { peer, packet })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => io::Error::new(ErrorKind::WouldBlock, "DERP media send queue is full"),
                mpsc::error::TrySendError::Closed(_) => io::Error::new(ErrorKind::BrokenPipe, "DERP worker stopped"),
            })
    }

    /// Receive one raw end-to-end encrypted datagram and its DERP source node
    /// key. This never waits; overflow drops incoming media packets.
    pub(crate) fn try_recv_from(&self) -> Option<(Key, Vec<u8>)> {
        self.inner.media_received.try_lock().ok()?.try_recv().ok()
    }
}

impl Drop for RelaySocketInner {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        if let Ok(worker) = self.worker.get_mut() {
            if let Some(worker) = worker.take() {
                let _ = worker.join();
            }
        }
    }
}

impl RelayStream {
    pub(crate) fn finish_write(&mut self) -> io::Result<()> {
        if self.write_closed {
            return Ok(());
        }
        ensure_blocking_context()?;
        let (reply_tx, reply_rx) = std_mpsc::sync_channel(1);
        self.commands
            .try_send(Command::Finish { key: self.key, reply: reply_tx })
            .map_err(command_io_error)?;
        reply_rx
            .recv_timeout(SEND_TIMEOUT + Duration::from_secs(1))
            .map_err(|_| io::Error::new(ErrorKind::TimedOut, "DERP stream close timed out"))??;
        self.write_closed = true;
        Ok(())
    }
}

impl Read for RelayStream {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.read_eof {
            return Ok(0);
        }
        ensure_blocking_context()?;
        while self.read_offset >= self.read_buffer.len() {
            self.read_buffer.clear();
            self.read_offset = 0;
            match self.incoming.recv_timeout(READ_TIMEOUT) {
                Ok(ReadEvent::Data(bytes)) if !bytes.is_empty() => {
                    self.read_buffer = bytes;
                    break;
                }
                Ok(ReadEvent::Data(_)) => continue,
                Ok(ReadEvent::Error(kind, message)) => {
                    self.read_eof = true;
                    return Err(io::Error::new(kind, message));
                }
                Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                    self.read_eof = true;
                    return Ok(0);
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => {
                    self.read_eof = true;
                    return Err(io::Error::new(ErrorKind::TimedOut, "DERP control read timed out"));
                }
            }
        }
        let count = output.len().min(self.read_buffer.len() - self.read_offset);
        output[..count]
            .copy_from_slice(&self.read_buffer[self.read_offset..self.read_offset + count]);
        self.read_offset += count;
        Ok(count)
    }
}

impl Write for RelayStream {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        if input.is_empty() {
            return Ok(0);
        }
        if self.write_closed {
            return Err(io::Error::new(ErrorKind::BrokenPipe, "DERP write side is closed"));
        }
        ensure_blocking_context()?;
        if self.written >= MAX_STREAM_BYTES {
            return Err(io::Error::new(ErrorKind::InvalidInput, "DERP control stream reached its byte limit"));
        }
        let count = input.len().min(MAX_FRAME_BYTES).min(MAX_STREAM_BYTES - self.written);
        let (reply_tx, reply_rx) = std_mpsc::sync_channel(1);
        self.commands
            .try_send(Command::Write { key: self.key, bytes: input[..count].to_vec(), reply: reply_tx })
            .map_err(command_io_error)?;
        let written = reply_rx
            .recv_timeout(SEND_TIMEOUT + Duration::from_secs(1))
            .map_err(|_| io::Error::new(ErrorKind::TimedOut, "DERP write timed out"))??;
        self.written = self.written.saturating_add(written);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for RelayStream {
    fn drop(&mut self) {
        let _ = self.commands.try_send(Command::Drop { key: self.key });
    }
}

fn ensure_blocking_context() -> io::Result<()> {
    if tokio::runtime::Handle::try_current().is_ok() {
        Err(io::Error::new(ErrorKind::WouldBlock, "Blocking DERP stream I/O cannot run inside a Tokio runtime"))
    } else {
        Ok(())
    }
}

fn command_io_error(error: mpsc::error::TrySendError<Command>) -> io::Error {
    match error {
        mpsc::error::TrySendError::Full(_) => io::Error::new(ErrorKind::WouldBlock, "DERP worker command queue is full"),
        mpsc::error::TrySendError::Closed(_) => io::Error::new(ErrorKind::BrokenPipe, "DERP worker stopped"),
    }
}

fn server_info(value: &str) -> Result<ServerConnInfo> {
    let url = Url::parse(value).map_err(|_| "The DERP URL is invalid".to_owned())?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/derp"
    {
        return Err("Use a clean HTTPS DERP URL ending in /derp".to_owned());
    }
    ServerConnInfo::default_from_url(&url)
        .ok_or_else(|| "The DERP URL does not contain a valid HTTPS host".to_owned())
}

fn random_stream_id() -> Result<StreamId> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "Secure randomness is unavailable".to_owned())?;
    Ok(StreamId(bytes))
}

fn node_public_key(key: Key) -> NodePublicKey {
    Export::<NodePublicKey>::from_bytes(key).import()
}

fn encode_frame(kind: u8, id: StreamId, sequence: u64, bytes: &[u8]) -> Result<Vec<u8>> {
    if bytes.len() > MAX_FRAME_BYTES || bytes.len() > u16::MAX as usize {
        return Err("DERP frame exceeds its control limit".to_owned());
    }
    if kind != DATA && !bytes.is_empty() {
        return Err("DERP close frame cannot carry data".to_owned());
    }
    let mut packet = Vec::with_capacity(HEADER_LEN + bytes.len());
    packet.extend_from_slice(MAGIC);
    packet.push(VERSION);
    packet.push(kind);
    packet.extend_from_slice(&[0, 0]);
    packet.extend_from_slice(&id.0);
    packet.extend_from_slice(&sequence.to_be_bytes());
    packet.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    packet.extend_from_slice(bytes);
    Ok(packet)
}

fn decode_frame(packet: &[u8]) -> Result<(u8, StreamId, u64, &[u8])> {
    if packet.len() < HEADER_LEN || packet.len() > HEADER_LEN + MAX_FRAME_BYTES {
        return Err("DERP frame length is outside the control limit".to_owned());
    }
    if &packet[..4] != MAGIC || packet[4] != VERSION || packet[6] != 0 || packet[7] != 0 {
        return Err("DERP control frame header is invalid".to_owned());
    }
    let kind = packet[5];
    if !matches!(kind, DATA | FINISH | RESET) {
        return Err("DERP control frame type is invalid".to_owned());
    }
    let mut id = [0u8; 16];
    id.copy_from_slice(&packet[8..24]);
    let sequence = u64::from_be_bytes(packet[24..32].try_into().unwrap());
    let len = u16::from_be_bytes(packet[32..34].try_into().unwrap()) as usize;
    if len != packet.len() - HEADER_LEN || (kind != DATA && len != 0) {
        return Err("DERP control frame payload length is invalid".to_owned());
    }
    Ok((kind, StreamId(id), sequence, &packet[HEADER_LEN..]))
}

fn encode_media_packet(datagram: &[u8]) -> io::Result<Vec<u8>> {
    if datagram.is_empty() || datagram.len() > MAX_MEDIA_DATAGRAM_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidInput, "DERP media datagram length is invalid"));
    }
    let mut packet = Vec::with_capacity(MEDIA_HEADER_LEN + datagram.len());
    packet.extend_from_slice(MEDIA_MAGIC);
    packet.push(VERSION);
    packet.extend_from_slice(&[0, 0, 0]);
    packet.extend_from_slice(datagram);
    Ok(packet)
}

fn decode_media_packet(packet: &[u8]) -> io::Result<&[u8]> {
    if packet.len() <= MEDIA_HEADER_LEN || packet.len() > MEDIA_HEADER_LEN + MAX_MEDIA_DATAGRAM_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidData, "DERP media packet length is invalid"));
    }
    if &packet[..4] != MEDIA_MAGIC
        || packet[4] != VERSION
        || packet[5] != 0
        || packet[6] != 0
        || packet[7] != 0
    {
        return Err(io::Error::new(ErrorKind::InvalidData, "DERP media packet header is invalid"));
    }
    Ok(&packet[MEDIA_HEADER_LEN..])
}

fn create_stream(commands: mpsc::Sender<Command>, key: StreamKey) -> (RelayStream, std_mpsc::SyncSender<ReadEvent>) {
    let (incoming_tx, incoming_rx) = std_mpsc::sync_channel(READ_QUEUE);
    (
        RelayStream {
            key,
            commands,
            incoming: incoming_rx,
            read_buffer: Vec::new(),
            read_offset: 0,
            read_eof: false,
            write_closed: false,
            written: 0,
        },
        incoming_tx,
    )
}

async fn connect_derp(server: &ServerConnInfo, node: &NodeKeyPair) -> Result<DefaultClient> {
    let Some((tls, _, address)) = ts_derp::dial::dial_region_tls(std::iter::once(server))
        .await
        .map_err(|_| "Could not authenticate the DERP server".to_owned())?
    else {
        return Err("DERP server is unreachable".to_owned());
    };
    let url = Url::parse(&format!("https://{address}/derp"))
        .map_err(|_| "DERP server returned an invalid address".to_owned())?;
    let http = ts_http_util::http1::connect(tls)
        .await
        .map_err(|_| "Could not open the DERP HTTP stream".to_owned())?;
    let request = ts_http_util::make_upgrade_req(&url, "DERP", None)
        .map_err(|_| "Could not request the DERP protocol upgrade".to_owned())?;
    let response = http.send(request)
        .await
        .map_err(|_| "DERP server did not accept its protocol upgrade request".to_owned())?;
    let conn = ts_http_util::do_upgrade(response)
        .await
        .map_err(|_| "DERP server did not upgrade the connection".to_owned())?;
    DefaultClient::handshake(conn, node)
        .await
        .map_err(|_| "Could not authenticate the DERP session".to_owned())
}

fn run_worker(
    server: ServerConnInfo,
    node: NodeKeyPair,
    commands: mpsc::Sender<Command>,
    media_received: std_mpsc::SyncSender<(Key, Vec<u8>)>,
    command_rx: mpsc::Receiver<Command>,
    media_command_rx: mpsc::Receiver<MediaSend>,
    accepted: std_mpsc::SyncSender<Accepted>,
    shutdown: watch::Receiver<bool>,
    ready: std_mpsc::SyncSender<Result<Key>>,
) {
    let runtime = match RuntimeBuilder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(_) => {
            let _ = ready.send(Err("Could not start the DERP async runtime".to_owned()));
            return;
        }
    };
    let client = runtime.block_on(async {
        time::timeout(CONNECT_TIMEOUT, connect_derp(&server, &node))
            .await
            .map_err(|_| "Timed out completing the DERP TLS connection".to_owned())?
    });
    let client = match client {
        Ok(client) => client,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let local_key = *node.public.export().as_bytes();
    if ready.send(Ok(local_key)).is_err() {
        return;
    }
    let state = WorkerState { local_key, commands, accepted, media_received, streams: HashMap::new() };
    runtime.block_on(run_loop(client, state, command_rx, media_command_rx, shutdown));
}

async fn run_loop(
    client: DefaultClient,
    mut state: WorkerState,
    mut commands: mpsc::Receiver<Command>,
    mut media_commands: mpsc::Receiver<MediaSend>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
            }
            message = client.recv_one() => {
                match message {
                    Ok((source, packet)) => {
                        let peer = *source.export().as_bytes();
                        if !state.handle_packet(&client, peer, packet.as_ref()).await { break; }
                    }
                    Err(_) => break,
                }
            }
            command = commands.recv() => {
                match command {
                    Some(command) => if !state.handle_command(&client, command).await { break; },
                    None => break,
                }
            }
            packet = media_commands.recv() => {
                match packet {
                    Some(packet) => if !state.send_media(&client, packet).await { break; },
                    None => break,
                }
            }
        }
    }
    state.fail_all();
}

impl WorkerState {
    async fn handle_command(&mut self, client: &DefaultClient, command: Command) -> bool {
        match command {
            Command::Open { key, incoming, reply } => {
                if self.streams.len() >= MAX_STREAMS || self.streams.contains_key(&key) {
                    let _ = reply.send(Err("DERP stream limit was reached".to_owned()));
                    return true;
                }
                self.streams.insert(key, new_stream_state(Some(incoming)));
                let _ = reply.send(Ok(()));
                true
            }
            Command::Write { key, bytes, reply } => self.write(client, key, bytes, reply).await,
            Command::Finish { key, reply } => self.finish(client, key, reply).await,
            Command::Drop { key } => self.drop_stream(client, key).await,
        }
    }

    async fn handle_packet(&mut self, client: &DefaultClient, peer: Key, packet: &[u8]) -> bool {
        if packet.starts_with(MEDIA_MAGIC) {
            if peer != [0; 32] && peer != self.local_key {
                if let Ok(datagram) = decode_media_packet(packet) {
                    // Media is best-effort and cannot consume control stream
                    // capacity. Drop newest on overflow to keep memory bounded.
                    let _ = self.media_received.try_send((peer, datagram.to_vec()));
                }
            }
            return true;
        }

        let (kind, id, sequence, bytes) = match decode_frame(packet) {
            Ok(frame) => frame,
            Err(_) => return true,
        };
        let key = StreamKey { peer, id };

        if !self.streams.contains_key(&key) {
            if kind != DATA || bytes.is_empty() || peer == [0; 32] || peer == self.local_key || self.streams.len() >= MAX_STREAMS {
                return true;
            }
            let (stream, incoming) = create_stream(self.commands.clone(), key);
            match self.accepted.try_send((stream, peer)) {
                Ok(()) => {}
                Err(std_mpsc::TrySendError::Full(_)) => return true,
                Err(std_mpsc::TrySendError::Disconnected(_)) => return false,
            }
            self.streams.insert(key, new_stream_state(Some(incoming)));
        }

        match kind {
            DATA => {
                let result = {
                    let Some(state) = self.streams.get_mut(&key) else { return true; };
                    if state.rx_closed || sequence != state.rx_sequence || bytes.is_empty()
                        || state.rx_bytes.saturating_add(bytes.len()) > MAX_STREAM_BYTES {
                        Err(())
                    } else {
                        state.rx_sequence = state.rx_sequence.wrapping_add(1);
                        state.rx_bytes += bytes.len();
                        Ok(state.incoming.clone())
                    }
                };
                match result {
                    Err(()) => self.reset_stream(client, key, ErrorKind::InvalidData, "DERP frame order or size is invalid").await,
                    Ok(Some(incoming)) => match incoming.try_send(ReadEvent::Data(bytes.to_vec())) {
                        Ok(()) => true,
                        Err(std_mpsc::TrySendError::Full(_)) => self.reset_stream(client, key, ErrorKind::WouldBlock, "DERP stream queue is full").await,
                        Err(std_mpsc::TrySendError::Disconnected(_)) => self.drop_stream(client, key).await,
                    },
                    Ok(None) => true,
                }
            }
            FINISH => {
                let invalid = self.streams.get(&key).map_or(true, |state| sequence != state.rx_sequence || state.rx_closed);
                if invalid {
                    return self.reset_stream(client, key, ErrorKind::InvalidData, "DERP finish sequence is invalid").await;
                }
                let remove = if let Some(state) = self.streams.get_mut(&key) {
                    state.rx_sequence = state.rx_sequence.wrapping_add(1);
                    state.rx_closed = true;
                    state.incoming.take();
                    state.tx_closed
                } else { false };
                if remove { self.streams.remove(&key); }
                true
            }
            RESET => {
                if let Some(mut state) = self.streams.remove(&key) {
                    notify_read(&mut state, ReadEvent::Error(ErrorKind::ConnectionReset, "DERP peer reset the stream"));
                }
                true
            }
            _ => true,
        }
    }

    async fn send_media(&mut self, client: &DefaultClient, media: MediaSend) -> bool {
        if media.peer == [0; 32] || media.peer == self.local_key {
            return true;
        }
        send_packet(client, media.peer, &media.packet).await.is_ok()
    }

    async fn write(&mut self, client: &DefaultClient, key: StreamKey, bytes: Vec<u8>, reply: std_mpsc::SyncSender<io::Result<usize>>) -> bool {
        let packet = {
            let Some(state) = self.streams.get_mut(&key) else {
                let _ = reply.send(Err(io::Error::new(ErrorKind::BrokenPipe, "DERP stream is closed")));
                return true;
            };
            if state.tx_closed || bytes.is_empty() || bytes.len() > MAX_FRAME_BYTES || state.tx_bytes.saturating_add(bytes.len()) > MAX_STREAM_BYTES {
                let _ = reply.send(Err(io::Error::new(ErrorKind::InvalidInput, "DERP control stream limit exceeded")));
                return true;
            }
            let packet = match encode_frame(DATA, key.id, state.tx_sequence, &bytes) {
                Ok(packet) => packet,
                Err(_) => {
                    let _ = reply.send(Err(io::Error::new(ErrorKind::InvalidInput, "DERP frame is invalid")));
                    return true;
                }
            };
            state.tx_sequence = state.tx_sequence.wrapping_add(1);
            state.tx_bytes += bytes.len();
            packet
        };
        match send_packet(client, key.peer, &packet).await {
            Ok(()) => { let _ = reply.send(Ok(bytes.len())); true }
            Err(_) => { let _ = reply.send(Err(io::Error::new(ErrorKind::BrokenPipe, "DERP connection failed"))); false }
        }
    }

    async fn finish(&mut self, client: &DefaultClient, key: StreamKey, reply: std_mpsc::SyncSender<io::Result<()>>) -> bool {
        let packet = {
            let Some(state) = self.streams.get_mut(&key) else {
                let _ = reply.send(Err(io::Error::new(ErrorKind::BrokenPipe, "DERP stream is closed")));
                return true;
            };
            if state.tx_closed { let _ = reply.send(Ok(())); return true; }
            let packet = match encode_frame(FINISH, key.id, state.tx_sequence, &[]) {
                Ok(packet) => packet,
                Err(_) => {
                    let _ = reply.send(Err(io::Error::new(ErrorKind::InvalidInput, "DERP close frame is invalid")));
                    return true;
                }
            };
            state.tx_sequence = state.tx_sequence.wrapping_add(1);
            state.tx_closed = true;
            let remove = state.rx_closed;
            if remove { self.streams.remove(&key); }
            packet
        };
        match send_packet(client, key.peer, &packet).await {
            Ok(()) => { let _ = reply.send(Ok(())); true }
            Err(_) => { let _ = reply.send(Err(io::Error::new(ErrorKind::BrokenPipe, "DERP connection failed"))); false }
        }
    }

    async fn drop_stream(&mut self, client: &DefaultClient, key: StreamKey) -> bool {
        let Some(mut state) = self.streams.remove(&key) else { return true; };
        let packet = encode_frame(RESET, key.id, state.tx_sequence, &[]).ok();
        notify_read(&mut state, ReadEvent::Error(ErrorKind::ConnectionReset, "DERP stream was dropped"));
        if let Some(packet) = packet { let _ = send_packet(client, key.peer, &packet).await; }
        true
    }

    async fn reset_stream(&mut self, client: &DefaultClient, key: StreamKey, kind: ErrorKind, message: &'static str) -> bool {
        let Some(mut state) = self.streams.remove(&key) else { return true; };
        let packet = encode_frame(RESET, key.id, state.tx_sequence, &[]).ok();
        notify_read(&mut state, ReadEvent::Error(kind, message));
        if let Some(packet) = packet { let _ = send_packet(client, key.peer, &packet).await; }
        true
    }

    fn fail_all(&mut self) {
        for (_, mut state) in self.streams.drain() {
            notify_read(&mut state, ReadEvent::Error(ErrorKind::UnexpectedEof, "DERP connection closed"));
        }
    }
}

fn new_stream_state(incoming: Option<std_mpsc::SyncSender<ReadEvent>>) -> StreamState {
    StreamState { incoming, tx_sequence: 0, rx_sequence: 0, tx_bytes: 0, rx_bytes: 0, tx_closed: false, rx_closed: false }
}

fn notify_read(state: &mut StreamState, event: ReadEvent) {
    if let Some(incoming) = state.incoming.take() { let _ = incoming.try_send(event); }
}

async fn send_packet(client: &DefaultClient, peer: Key, packet: &[u8]) -> Result<()> {
    time::timeout(SEND_TIMEOUT, client.send_one(node_public_key(peer), packet))
        .await
        .map_err(|_| "Timed out sending a DERP packet".to_owned())?
        .map_err(|_| "The DERP server rejected a packet".to_owned())
}

#[cfg(test)]
mod media_packet_tests {
    use super::*;

    #[test]
    fn media_frame_round_trips_raw_encrypted_datagram() {
        let encrypted_datagram = [0x13, 0x37, 0x00, 0xff, 0xa5];
        let frame = encode_media_packet(&encrypted_datagram).unwrap();

        assert_eq!(&frame[..4], MEDIA_MAGIC);
        assert_eq!(frame[4], VERSION);
        assert_eq!(&frame[5..MEDIA_HEADER_LEN], &[0, 0, 0][..]);
        assert_eq!(decode_media_packet(&frame).unwrap(), &encrypted_datagram[..]);
        assert!(decode_frame(&frame).is_err());
    }

    #[test]
    fn media_framing_rejects_invalid_datagram_lengths() {
        assert_eq!(encode_media_packet(&[]).unwrap_err().kind(), ErrorKind::InvalidInput);
        let oversized = vec![0u8; MAX_MEDIA_DATAGRAM_BYTES + 1];
        assert_eq!(encode_media_packet(&oversized).unwrap_err().kind(), ErrorKind::InvalidInput);

        let mut empty = MEDIA_MAGIC.to_vec();
        empty.extend_from_slice(&[VERSION, 0, 0, 0]);
        assert_eq!(decode_media_packet(&empty).unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn media_framing_rejects_unknown_versions_and_reserved_bits() {
        let frame = encode_media_packet(&[1]).unwrap();

        let mut wrong_version = frame.clone();
        wrong_version[4] = VERSION + 1;
        assert_eq!(decode_media_packet(&wrong_version).unwrap_err().kind(), ErrorKind::InvalidData);

        let mut reserved = frame;
        reserved[7] = 1;
        assert_eq!(decode_media_packet(&reserved).unwrap_err().kind(), ErrorKind::InvalidData);
    }
}

