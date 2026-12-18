//! Optional Arti transport for Castcorder's encrypted room-control stream.
//!
//! This module never carries media or WireGuard packets. The host exposes a
//! per-room v3 onion service on virtual port 80 and bridges each accepted
//! stream to an app-local loopback TCP listener. Guests get a blocking Unix
//! stream whose other end is driven by an Arti worker. The existing Noise_NK
//! framing and room handler remain the application protocol.
//!
//! `discovery_secret` must be a room-specific, domain-separated derivation
//! from the signed invitation's admission secret. It is deliberately not
//! derived here so the invite format and KDF stay under the room coordinator.

use arti_client::{
    DormantMode, ErrorKind, HasKind, HsClientDescEncKey, HsId, KeystoreSelector, StreamPrefs,
    TorClient as ArtiClient, config::TorClientConfigBuilder,
};
use futures_util::StreamExt;
use safelog::DisplayRedacted;
use std::{
    fs,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
    time,
};
use tor_cell::relaycell::msg::Connected;
use tor_llcrypto::pk::curve25519::StaticSecret as ArtiStaticSecret;
use tor_hscrypto::pk::HsClientDescEncSecretKey;
use tor_hsservice::{OnionServiceConfig, handle_rend_requests};
use tor_proto::stream::IncomingStreamRequest;
use x25519_dalek::{PublicKey, StaticSecret as DalekStaticSecret};

const TOR_PORT: u16 = 80;
const CLIENT_COMMANDS: usize = 4;
const HOST_STREAMS: usize = 8;
const CLIENT_STREAMS: usize = 4;
const DIAL_TIMEOUT: Duration = Duration::from_secs(150);
const CONNECT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(25);
const LOCAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(30);

type Result<T> = std::result::Result<T, String>;

const STARTING: u8 = 0;
const READY: u8 = 1;
const REACHABLE: u8 = 2;
const FAILED: u8 = 3;
const STOPPED: u8 = 4;

/// Coarse setup state; it never contains a Tor path, endpoint, or key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TorStatus {
    Starting,
    Ready,
    Reachable,
    Failed,
    Stopped,
}

impl TorStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Reachable => "reachable",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }
}

/// Owns one per-room onion service and its app-local loopback bridge.
///
/// `address()` is available before Tor bootstrap. Check `status()` before
/// describing the onion service as reachable.
pub(crate) struct TorHost {
    onion: String,
    listener: TcpListener,
    status: Arc<AtomicU8>,
    stop: watch::Sender<bool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl TorHost {
    /// Start a new per-room service without waiting for Tor bootstrap.
    ///
    /// `app_dir` should be Android's app-private no-backup directory. A fresh
    /// Arti identity is generated below a random private child and deleted
    /// after the worker stops, so rooms do not reuse an onion name or state.
    pub(crate) fn start(app_dir: &Path, discovery_secret: [u8; 32]) -> Result<Self> {
        ensure_blocking_context()?;
        crate::network::ensure_rustls_provider()?;
        if discovery_secret == [0; 32] {
            return Err("The room discovery key is invalid".to_owned());
        }

        let root = secure_app_dir(app_dir)?;
        let state_root = EphemeralState(ephemeral_dir(&root, "castcorder-host")?);
        let state_dir = private_subdir(&state_root.0, "arti-state")?;
        let cache_dir = private_subdir(&state_root.0, "arti-cache")?;
        let config = TorClientConfigBuilder::from_directories(&state_dir, &cache_dir)
            .build()
            .map_err(|_| "Could not prepare private Tor state".to_owned())?;

        let descriptor_key = descriptor_public_key(discovery_secret);
        let listener = TcpListener::bind(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            0,
        ))
        .map_err(|_| "Could not create the local Tor bridge".to_owned())?;
        listener
            .set_nonblocking(true)
            .map_err(|_| "Could not prepare the local Tor bridge".to_owned())?;
        let bridge_addr = listener
            .local_addr()
            .map_err(|_| "Could not inspect the local Tor bridge".to_owned())?;

        let status = Arc::new(AtomicU8::new(STARTING));
        let worker_status = Arc::clone(&status);
        let (stop, stop_rx) = watch::channel(false);
        let (ready_tx, ready_rx) = sync_channel(1);
        let worker = thread::Builder::new()
            .name("castcorder-tor-host".to_owned())
            .spawn(move || {
                let result = host_worker(
                    config,
                    descriptor_key,
                    bridge_addr,
                    stop_rx,
                    Arc::clone(&worker_status),
                    state_root,
                    ready_tx,
                );
                let state = if result.is_ok() { STOPPED } else { FAILED };
                worker_status.store(state, Ordering::Release);
            })
            .map_err(|_| "Could not start the Tor host worker".to_owned())?;

        let onion = match ready_rx.recv() {
            Ok(Ok(onion)) => onion,
            Ok(Err(error)) => {
                let _ = worker.join();
                return Err(error);
            }
            Err(_) => {
                let _ = worker.join();
                return Err("Could not provision the room onion identity".to_owned());
            }
        };

        Ok(Self {
            onion,
            listener,
            status,
            stop,
            worker: Mutex::new(Some(worker)),
        })
    }

    /// Stable for this room lifetime, even while the service is bootstrapping.
    pub(crate) fn address(&self) -> String {
        self.onion.clone()
    }

    pub(crate) fn status(&self) -> TorStatus {
        status(self.status.load(Ordering::Acquire))
    }

    /// Nonblocking accept for the existing synchronous room coordinator.
    pub(crate) fn accept(&self) -> Option<TcpStream> {
        match self.listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                Some(stream)
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => None,
            Err(_) => {
                self.status.store(FAILED, Ordering::Release);
                None
            }
        }
    }
}

impl Drop for TorHost {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        reap_worker(&self.worker);
    }
}

/// Reusable guest-side Arti client for short room-control streams.
///
/// The Tor runtime bootstraps on a background thread. `new()` returns without
/// waiting for the network; `dial()` waits for bootstrap and descriptor
/// propagation with a bounded timeout. The returned Unix stream implements
/// blocking `Read + Write + Send` and contains only the room-control stream.
pub(crate) struct TorClient {
    commands: mpsc::Sender<ClientCommand>,
    status: Arc<AtomicU8>,
    stop: watch::Sender<bool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

type TorStream = UnixStream;

struct ClientCommand {
    onion: String,
    discovery_secret: [u8; 32],
    bridge: UnixStream,
    reply: SyncSender<Result<()>>,
}

impl TorClient {
    /// Create a lazy, app-scoped Tor client. Bootstrap proceeds in parallel.
    pub(crate) fn new(app_dir: &Path) -> Result<Self> {
        ensure_blocking_context()?;
        crate::network::ensure_rustls_provider()?;
        let root = secure_app_dir(app_dir)?;
        let state_root = EphemeralState(ephemeral_dir(&root, "castcorder-client")?);
        let state_dir = private_subdir(&state_root.0, "arti-state")?;
        let cache_dir = private_subdir(&state_root.0, "arti-cache")?;
        let config = TorClientConfigBuilder::from_directories(&state_dir, &cache_dir)
            .build()
            .map_err(|_| "Could not prepare private Tor state".to_owned())?;

        let (commands, receiver) = mpsc::channel(CLIENT_COMMANDS);
        let (stop, stop_rx) = watch::channel(false);
        let status = Arc::new(AtomicU8::new(STARTING));
        let worker_status = Arc::clone(&status);
        let worker = thread::Builder::new()
            .name("castcorder-tor-client".to_owned())
            .spawn(move || {
                let result = client_worker(config, receiver, stop_rx, Arc::clone(&worker_status));
                let state = if result.is_ok() { STOPPED } else { FAILED };
                worker_status.store(state, Ordering::Release);
                drop(state_root);
            })
            .map_err(|_| "Could not start the Tor client worker".to_owned())?;

        Ok(Self {
            commands,
            status,
            stop,
            worker: Mutex::new(Some(worker)),
        })
    }

    pub(crate) fn status(&self) -> TorStatus {
        status(self.status.load(Ordering::Acquire))
    }

    /// Connect to a signed v3 onion invitation and return its control stream.
    pub(crate) fn dial(&self, onion: &str, discovery_secret: [u8; 32]) -> Result<TorStream> {
        ensure_blocking_context()?;
        if matches!(self.status(), TorStatus::Failed | TorStatus::Stopped) {
            return Err("The Tor client is unavailable".to_owned());
        }
        if discovery_secret == [0; 32] {
            return Err("The room discovery key is invalid".to_owned());
        }
        let hsid: HsId = onion
            .parse()
            .map_err(|_| "Invitation contains an invalid onion address".to_owned())?;
        let (local, bridge) = UnixStream::pair()
            .map_err(|_| "Could not create the local Tor control stream".to_owned())?;
        bridge
            .set_nonblocking(true)
            .map_err(|_| "Could not prepare the local Tor control stream".to_owned())?;
        local
            .set_read_timeout(Some(IO_TIMEOUT))
            .map_err(|_| "Could not prepare the local Tor control stream".to_owned())?;
        local
            .set_write_timeout(Some(IO_TIMEOUT))
            .map_err(|_| "Could not prepare the local Tor control stream".to_owned())?;

        let (reply, response) = sync_channel(1);
        self.commands
            .try_send(ClientCommand {
                onion: hsid.display_unredacted().to_string(),
                discovery_secret,
                bridge,
                reply,
            })
            .map_err(|_| "The Tor client is busy or unavailable".to_owned())?;
        match response.recv_timeout(DIAL_TIMEOUT) {
            Ok(Ok(())) => Ok(local),
            Ok(Err(error)) => Err(error),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err("Tor connection timed out".to_owned())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err("The Tor client worker stopped".to_owned())
            }
        }
    }
}

impl Drop for TorClient {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        reap_worker(&self.worker);
    }
}

struct EphemeralState(PathBuf);

impl Drop for EphemeralState {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn status(value: u8) -> TorStatus {
    match value {
        READY => TorStatus::Ready,
        REACHABLE => TorStatus::Reachable,
        FAILED => TorStatus::Failed,
        STOPPED => TorStatus::Stopped,
        _ => TorStatus::Starting,
    }
}

fn ensure_blocking_context() -> Result<()> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err("Tor setup and dialing must run outside a Tokio runtime".to_owned());
    }
    Ok(())
}

fn secure_app_dir(path: &Path) -> Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| "The private app data directory is unavailable".to_owned())?;
    if !metadata.file_type().is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err("A private app data directory is required for Tor".to_owned());
    }
    fs::canonicalize(path)
        .map_err(|_| "The private app data directory is unavailable".to_owned())
}

fn ephemeral_dir(root: &Path, prefix: &str) -> Result<PathBuf> {
    for _ in 0..4 {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random)
            .map_err(|_| "Secure randomness is unavailable for Tor state".to_owned())?;
        let name = format!("{prefix}-{}", hex::encode(random));
        random.fill(0);
        let path = root.join(name);
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => {
                let metadata = fs::symlink_metadata(&path)
                    .map_err(|_| "Could not prepare private Tor state".to_owned())?;
                if !metadata.file_type().is_dir() || metadata.permissions().mode() & 0o077 != 0 {
                    let _ = fs::remove_dir_all(&path);
                    return Err("Private Tor state permissions are too broad".to_owned());
                }
                return fs::canonicalize(path)
                    .map_err(|_| "Could not prepare private Tor state".to_owned());
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("Could not create private Tor state".to_owned()),
        }
    }
    Err("Could not allocate private Tor state".to_owned())
}

fn private_subdir(root: &Path, name: &str) -> Result<PathBuf> {
    let path = root.join(name);
    match fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err("Could not create private Tor state".to_owned()),
    }
    let metadata = fs::symlink_metadata(&path)
        .map_err(|_| "Private Tor state is unavailable".to_owned())?;
    if !metadata.file_type().is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err("Private Tor state permissions are too broad".to_owned());
    }
    Ok(path)
}

fn descriptor_public_key(secret: [u8; 32]) -> String {
    let secret = DalekStaticSecret::from(secret);
    let public = PublicKey::from(&secret).to_bytes();
    format!("descriptor:x25519:{}", base32(&public))
}

fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut output = String::with_capacity(bytes.len() * 8 / 5 + 1);
    let mut accumulator = 0u32;
    let mut bits = 0u8;
    for byte in bytes {
        accumulator = (accumulator << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            output.push(ALPHABET[((accumulator >> bits) & 31) as usize] as char);
        }
    }
    if bits != 0 {
        output.push(ALPHABET[((accumulator << (5 - bits)) & 31) as usize] as char);
    }
    output
}

fn service_config(descriptor_key: &str) -> Result<OnionServiceConfig> {
    let mut service = OnionServiceConfig::builder();
    service.nickname(
        "castcorder"
            .parse()
            .map_err(|_| "Could not configure the Tor service".to_owned())?,
    );
    let restricted = service.restricted_discovery();
    restricted.enabled(true);
    restricted
        .static_keys()
        .access()
        .push((
            "room"
                .parse()
                .map_err(|_| "Could not configure the Tor service".to_owned())?,
            descriptor_key
                .parse()
                .map_err(|_| "Could not configure the room discovery key".to_owned())?,
        ));
    service
        .build()
        .map_err(|_| "Could not configure the Tor service".to_owned())
}

fn provision_address(
    config: &arti_client::TorClientConfig,
    service: OnionServiceConfig,
) -> Result<String> {
    let service = ArtiClient::<tor_rtcompat::PreferredRuntime>::create_onion_service(config, service)
        .map_err(|_| "Could not provision the room onion identity".to_owned())?;
    let address = service
        .generate_identity_key(KeystoreSelector::Primary)
        .map_err(|_| "Could not provision the room onion identity".to_owned())?;
    let onion = address.display_unredacted().to_string();
    Ok(onion)
}

fn host_worker(
    config: arti_client::TorClientConfig,
    descriptor_key: String,
    bridge_addr: SocketAddr,
    mut stop: watch::Receiver<bool>,
    status: Arc<AtomicU8>,
    _state_root: EphemeralState,
    ready: SyncSender<Result<String>>,
) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .thread_name("castcorder-arti-host")
        .build()
        .map_err(|_| "Could not start the Tor runtime".to_owned())?;
    let expected_onion = match provision_address(&config, service_config(&descriptor_key)?) {
        Ok(onion) => {
            let _ = ready.send(Ok(onion.clone()));
            onion
        }
        Err(error) => {
            let _ = ready.send(Err(error.clone()));
            return Err(error);
        }
    };
    runtime.block_on(async move {
        let mut delay = 2u64;
        let client = loop {
            if *stop.borrow() {
                return Ok(());
            }
            let result = tokio::select! {
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        return Ok(());
                    }
                    continue;
                }
                result = ArtiClient::create_bootstrapped(config.clone()) => result,
            };
            match result {
                Ok(client) => break client,
                Err(_) => {
                    tokio::select! {
                        changed = stop.changed() => {
                            if changed.is_err() || *stop.borrow() {
                                return Ok(());
                            }
                        }
                        _ = time::sleep(Duration::from_secs(delay)) => {}
                    }
                    delay = (delay * 2).min(60);
                }
            }
        };

        let service = service_config(&descriptor_key)?;
        let (running, requests) = client
            .launch_onion_service(service)
            .map_err(|_| "Could not publish the room onion service".to_owned())?
            .ok_or_else(|| "The room onion service is disabled".to_owned())?;
        let launched_address = running
            .onion_address()
            .ok_or_else(|| "The room onion identity is unavailable".to_owned())?
            .display_unredacted()
            .to_string();
        if launched_address != expected_onion {
            return Err("The room onion identity changed during startup".to_owned());
        }

        let mut incoming = Box::pin(handle_rend_requests(requests));
        let mut statuses = running.status_events();
        let permits = Arc::new(tokio::sync::Semaphore::new(HOST_STREAMS));
        let mut streams = JoinSet::new();
        loop {
            tokio::select! {
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        break;
                    }
                }
                status_event = statuses.next() => {
                    match status_event {
                        Some(event) if event.state().is_fully_reachable() => {
                            status.store(REACHABLE, Ordering::Release);
                        }
                        Some(_) => {
                            if status.load(Ordering::Acquire) == REACHABLE {
                                status.store(READY, Ordering::Release);
                            }
                        }
                        None => return Err("The Tor service status stream stopped".to_owned()),
                    }
                }
                request = incoming.next() => {
                    let Some(request) = request else {
                        return Err("The Tor service request stream stopped".to_owned());
                    };
                    if !matches!(request.request(), IncomingStreamRequest::Begin(begin) if begin.port().get() == TOR_PORT) {
                        let _ = request.shutdown_circuit();
                        continue;
                    }
                    let Ok(permit) = permits.clone().try_acquire_owned() else {
                        let _ = request.shutdown_circuit();
                        continue;
                    };
                    streams.spawn(async move {
                        let _permit = permit;
                        let Ok(Ok(mut tor_stream)) = time::timeout(
                            LOCAL_CONNECT_TIMEOUT,
                            request.accept(Connected::new_empty()),
                        ).await else {
                            return;
                        };
                        let Ok(Ok(mut local)) = time::timeout(
                            LOCAL_CONNECT_TIMEOUT,
                            tokio::net::TcpStream::connect(bridge_addr),
                        ).await else {
                            return;
                        };
                        let _ = tokio::io::copy_bidirectional(&mut tor_stream, &mut local).await;
                    });
                }
                _ = streams.join_next(), if !streams.is_empty() => {}
            }
        }
        streams.abort_all();
        while streams.join_next().await.is_some() {}
        client.set_dormant(DormantMode::Soft);
        drop(running);
        drop(client);
        Ok(())
    })
}

fn client_worker(
    config: arti_client::TorClientConfig,
    mut commands: mpsc::Receiver<ClientCommand>,
    mut stop: watch::Receiver<bool>,
    status: Arc<AtomicU8>,
) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .thread_name("castcorder-arti-client")
        .build()
        .map_err(|_| "Could not start the Tor runtime".to_owned())?;
    runtime.block_on(async move {
        let client = tokio::select! {
            changed = stop.changed() => {
                let _ = changed;
                status.store(STOPPED, Ordering::Release);
                return Ok(());
            }
            client = ArtiClient::create_bootstrapped(config) => {
                client.map_err(|_| "Tor bootstrap failed".to_owned())?
            }
        };
        status.store(READY, Ordering::Release);
        let permits = Arc::new(tokio::sync::Semaphore::new(CLIENT_STREAMS));

        loop {
            let command = tokio::select! {
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        break;
                    }
                    continue;
                }
                command = commands.recv() => command,
            };
            let Some(mut command) = command else {
                break;
            };
            let Ok(permit) = permits.clone().try_acquire_owned() else {
                let _ = command.reply.send(Err("The Tor client stream limit was reached".to_owned()));
                continue;
            };
            let onion: HsId = match command.onion.parse() {
                Ok(onion) => onion,
                Err(_) => {
                    let _ = command.reply.send(Err("Invitation contains an invalid onion address".to_owned()));
                    command.discovery_secret.fill(0);
                    continue;
                }
            };
            let mut discovery_secret = command.discovery_secret;
            command.discovery_secret.fill(0);
            let secret = HsClientDescEncSecretKey::from(ArtiStaticSecret::from(discovery_secret));
            discovery_secret.fill(0);
            let expected_key = HsClientDescEncKey::from(&secret);
            let current_key = match client.get_service_discovery_key(onion) {
                Ok(key) => key,
                Err(_) => {
                    let _ = command.reply.send(Err("Could not read the room discovery key".to_owned()));
                    continue;
                }
            };
            if current_key.as_ref() != Some(&expected_key) {
                if current_key.is_some()
                    && client
                        .remove_service_discovery_key(KeystoreSelector::Primary, onion)
                        .is_err()
                {
                    let _ = command.reply.send(Err("Could not replace the room discovery key".to_owned()));
                    continue;
                }
                match client.insert_service_discovery_key(
                    KeystoreSelector::Primary,
                    onion,
                    secret,
                ) {
                    Ok(inserted) if inserted == expected_key => {}
                    _ => {
                        let _ = command.reply.send(Err("Could not install the room discovery key".to_owned()));
                        continue;
                    }
                }
            }

            let onion_text = command.onion;
            let mut prefs = StreamPrefs::new();
            prefs.connect_to_onion_services(arti_client::config::BoolOrAuto::Explicit(true));
            let started = time::Instant::now();
            let mut connected = None;
            let mut failure = "Tor discovery timed out";
            for attempt in 1..=5usize {
                let result = time::timeout(
                    CONNECT_ATTEMPT_TIMEOUT,
                    client.connect_with_prefs((onion_text.as_str(), TOR_PORT), &prefs),
                )
                .await;
                match result {
                    Ok(Ok(stream)) => {
                        connected = Some(stream);
                        break;
                    }
                    Ok(Err(error))
                        if matches!(
                            error.kind(),
                            ErrorKind::OnionServiceWrongClientAuth
                                | ErrorKind::OnionServiceMissingClientAuth
                        ) =>
                    {
                        if let Some(offset) = [4u64, 22, 46, 66].get(attempt - 1) {
                            time::sleep_until(started + Duration::from_secs(*offset)).await;
                        } else {
                            failure = "The room discovery key was rejected";
                            break;
                        }
                    }
                    Ok(Err(_)) if attempt == 5 => {
                        failure = "Tor could not reach the room service";
                    }
                    Err(_) if attempt == 5 => {
                        failure = "Tor discovery timed out";
                    }
                    Ok(Err(_)) => time::sleep(Duration::from_secs(2 * attempt as u64)).await,
                    Err(_) => {}
                }
            }
            let Some(mut tor_stream) = connected else {
                let _ = command.reply.send(Err(failure.to_owned()));
                continue;
            };
            let mut bridge = match tokio::net::UnixStream::from_std(command.bridge) {
                Ok(bridge) => bridge,
                Err(_) => {
                    let _ = command.reply.send(Err("Could not start the local Tor stream".to_owned()));
                    continue;
                }
            };
            tokio::spawn(async move {
                let _permit = permit;
                let _ = tokio::io::copy_bidirectional(&mut bridge, &mut tor_stream).await;
            });
            let _ = command.reply.send(Ok(()));
        }
        client.set_dormant(DormantMode::Soft);
        drop(client);
        status.store(STOPPED, Ordering::Release);
        Ok(())
    })
}

fn reap_worker(worker: &Mutex<Option<JoinHandle<()>>>) {
    let Ok(mut worker) = worker.lock() else {
        return;
    };
    let Some(worker) = worker.take() else {
        return;
    };
    if worker.is_finished() {
        let _ = worker.join();
    } else {
        let _ = thread::Builder::new()
            .name("castcorder-tor-reaper".to_owned())
            .spawn(move || {
                let _ = worker.join();
            });
    }
}
