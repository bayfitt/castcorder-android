//! Room-scoped control streams carried inside NIP-59 gift wraps.
//!
//! The relay sees only gift-wrap metadata and the admission-derived mailbox
//! tag. Stream identifiers and bytes stay inside the NIP-59 payload; the
//! caller still performs Castcorder's pinned Noise handshake and AEAD framing.
//! This transport is intentionally limited to short control exchanges.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io::{self, ErrorKind, Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ::nostr::{
    message::{ClientMessage, RelayMessage},
    nips::nip59::{GiftWrapBuilder, UnwrappedGift},
    prelude::{
        Event, EventBuilder, Filter, FinalizeEvent, FinalizeUnsignedEvent, Keys, Kind, PublicKey,
        SecretKey, SubscriptionId, Timestamp,
    },
};
use control_proto::Key;
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use tokio::{
    runtime::Builder as RuntimeBuilder,
    sync::{mpsc, watch},
    time,
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Message},
};

const RUMOR_KIND: u16 = 21_060;
const FRAME_MAGIC: &[u8; 4] = b"CCNS";
const FRAME_VERSION: u8 = 1;
const FRAME_HEADER_BYTES: usize = 32;
const DATA_BYTES: usize = 1024;
const MAX_REORDER_FRAMES: usize = 64;
const MAX_STREAM_BYTES: usize = 512 * 1024;
const MAX_STREAMS: usize = 16;
const COMMAND_QUEUE: usize = 32;
const READ_QUEUE: usize = 8;
const ACCEPT_QUEUE: usize = 16;
const MAX_EVENT_BYTES: usize = 16 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(2_500);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
const READ_TIMEOUT: Duration = Duration::from_millis(2_000);
const SUBSCRIPTION_TIMEOUT: Duration = Duration::from_millis(800);
const RETRY_DELAY: Duration = Duration::from_secs(2);
const IDLE_STREAM_AGE: Duration = Duration::from_secs(60);
const PREOPEN_STREAM_AGE: Duration = Duration::from_secs(10);
const MAX_EVENT_AGE: u64 = 120;
const MAX_FUTURE_SKEW: u64 = 30;
const SEEN_EVENTS: usize = 2048;

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Role {
    Host,
    Guest,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct StreamId([u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameKind {
    Open = 1,
    Data = 2,
    Close = 3,
    Reset = 4,
}

#[derive(Debug, Eq, PartialEq)]
struct Frame {
    kind: FrameKind,
    id: StreamId,
    sequence: u64,
    payload: Vec<u8>,
}

enum ReadEvent {
    Data(Vec<u8>),
    Eof,
    Error(ErrorKind, &'static str),
}

enum Command {
    Dial {
        id: StreamId,
        incoming: std_mpsc::SyncSender<ReadEvent>,
        reply: std_mpsc::SyncSender<Result<()>>,
    },
    Write {
        id: StreamId,
        bytes: Vec<u8>,
        reply: std_mpsc::SyncSender<io::Result<usize>>,
    },
    Close {
        id: StreamId,
    },
}

struct StreamState {
    peer: PublicKey,
    opened: bool,
    incoming: Option<std_mpsc::SyncSender<ReadEvent>>,
    tx_sequence: u64,
    rx_sequence: u64,
    tx_bytes: usize,
    rx_bytes: usize,
    pending: BTreeMap<u64, Frame>,
    tx_closed: bool,
    rx_closed: bool,
    last_activity: Instant,
}

struct WorkerConfig {
    role: Role,
    keys: Keys,
    host_key: PublicKey,
    url: String,
}

/// One connected secure Nostr relay. The host subscribes to an admission-key
/// mailbox; guests subscribe to their own short-lived reply key.
pub(crate) struct NostrSocket {
    role: Role,
    commands: mpsc::Sender<Command>,
    accepted: Mutex<std_mpsc::Receiver<NostrStream>>,
    open: Arc<AtomicBool>,
    shutdown: watch::Sender<bool>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

/// Blocking byte stream for the existing Noise and encrypted JSON exchange.
/// Reads time out so the caller can proceed to its next signaling path.
pub(crate) struct NostrStream {
    id: StreamId,
    commands: mpsc::Sender<Command>,
    incoming: std_mpsc::Receiver<ReadEvent>,
    read_buffer: Vec<u8>,
    read_offset: usize,
    read_eof: bool,
    written: usize,
}

impl NostrSocket {
    /// Connect to one WSS relay without waiting for a room peer.
    pub(crate) fn new(url: &str, admission: &Key, role: Role) -> Result<Self> {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err("NostrSocket::new must run outside a Tokio runtime".to_owned());
        }
        let relay_url = validate_relay_url(url)?;
        crate::network::ensure_rustls_provider()?;
        if *admission == [0; 32] {
            return Err("The Nostr room admission key is invalid".to_owned());
        }
        let (keys, host_key) = match role {
            Role::Host => {
                let keys = admission_keys(admission)?;
                let host_key = keys.public_key();
                (keys, host_key)
            }
            Role::Guest => {
                let host_key = admission_keys(admission)?.public_key();
                (Keys::generate(), host_key)
            }
        };

        let (commands, command_rx) = mpsc::channel(COMMAND_QUEUE);
        let (accepted_tx, accepted_rx) = std_mpsc::sync_channel(ACCEPT_QUEUE);
        let (shutdown, shutdown_rx) = watch::channel(false);
        let open = Arc::new(AtomicBool::new(false));
        let worker_open = open.clone();
        let (ready_tx, ready_rx) = std_mpsc::sync_channel(1);
        let worker_config = WorkerConfig {
            role,
            keys,
            host_key,
            url: relay_url.to_string(),
        };
        let worker_commands = commands.clone();
        let worker = thread::Builder::new()
            .name("castcorder-nostr-control".to_owned())
            .spawn(move || {
                let runtime = match RuntimeBuilder::new_current_thread().enable_all().build() {
                    Ok(runtime) => runtime,
                    Err(_) => {
                        let _ = ready_tx
                            .send(Err("Could not start the Nostr control worker".to_owned()));
                        return;
                    }
                };
                runtime.block_on(run_worker(
                    worker_config,
                    worker_commands,
                    command_rx,
                    accepted_tx,
                    shutdown_rx,
                    worker_open,
                    ready_tx,
                ));
            })
            .map_err(|_| "Could not start the Nostr control worker".to_owned())?;

        match ready_rx
            .recv_timeout(CONNECT_TIMEOUT + SUBSCRIPTION_TIMEOUT + Duration::from_millis(500))
        {
            Ok(Ok(())) => Ok(Self {
                role,
                commands,
                accepted: Mutex::new(accepted_rx),
                open,
                shutdown,
                worker: Mutex::new(Some(worker)),
            }),
            Ok(Err(error)) => {
                let _ = shutdown.send(true);
                let _ = worker.join();
                Err(error)
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                let _ = shutdown.send(true);
                let _ = worker.join();
                Err("Timed out connecting to the Nostr relay".to_owned())
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                let _ = shutdown.send(true);
                let _ = worker.join();
                Err("The Nostr worker stopped before connecting".to_owned())
            }
        }
    }

    /// Open a guest-to-host signaling stream. The host is discovered through
    /// a NIP-59 event; the Noise handshake remains the first application data.
    pub(crate) fn dial(&self) -> Result<NostrStream> {
        if self.role != Role::Guest {
            return Err("Only a guest can dial the Nostr room mailbox".to_owned());
        }
        ensure_blocking_context()?;
        if !self.open.load(Ordering::Acquire) {
            return Err("The Nostr relay connection is unavailable".to_owned());
        }
        let id = random_stream_id()?;
        let (stream, incoming) = create_stream(self.commands.clone(), id);
        let (reply_tx, reply_rx) = std_mpsc::sync_channel(1);
        self.commands
            .try_send(Command::Dial {
                id,
                incoming,
                reply: reply_tx,
            })
            .map_err(|_| "The Nostr control command queue is full or unavailable".to_owned())?;
        match reply_rx.recv_timeout(COMMAND_TIMEOUT) {
            Ok(Ok(())) => Ok(stream),
            Ok(Err(error)) => Err(error),
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                Err("Timed out opening a Nostr control stream".to_owned())
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                Err("The Nostr worker stopped while opening a stream".to_owned())
            }
        }
    }

    /// Return the next host-side control stream without waiting.
    pub(crate) fn accept(&self) -> Option<NostrStream> {
        if self.role != Role::Host {
            return None;
        }
        self.accepted.lock().ok()?.try_recv().ok()
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }
}

impl Drop for NostrSocket {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        if let Ok(worker) = self.worker.get_mut() {
            if let Some(worker) = worker.take() {
                let _ = worker.join();
            }
        }
    }
}

impl Read for NostrStream {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.read_eof {
            return Ok(0);
        }
        ensure_blocking_context_io()?;
        while self.read_offset >= self.read_buffer.len() {
            self.read_buffer.clear();
            self.read_offset = 0;
            match self.incoming.recv_timeout(READ_TIMEOUT) {
                Ok(ReadEvent::Data(bytes)) if !bytes.is_empty() => {
                    self.read_buffer = bytes;
                    break;
                }
                Ok(ReadEvent::Data(_)) => continue,
                Ok(ReadEvent::Eof) => {
                    self.read_eof = true;
                    return Ok(0);
                }
                Ok(ReadEvent::Error(kind, message)) => {
                    self.read_eof = true;
                    return Err(io::Error::new(kind, message));
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => {
                    return Err(io::Error::new(
                        ErrorKind::TimedOut,
                        "Nostr control read timed out",
                    ));
                }
                Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                    self.read_eof = true;
                    return Err(io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "Nostr control stream closed",
                    ));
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

impl Write for NostrStream {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        if input.is_empty() {
            return Ok(0);
        }
        ensure_blocking_context_io()?;
        if self.read_eof
            || self.written.saturating_add(input.len().min(DATA_BYTES)) > MAX_STREAM_BYTES
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "Nostr control stream limit exceeded",
            ));
        }
        let count = input.len().min(DATA_BYTES);
        let (reply_tx, reply_rx) = std_mpsc::sync_channel(1);
        self.commands
            .try_send(Command::Write {
                id: self.id,
                bytes: input[..count].to_vec(),
                reply: reply_tx,
            })
            .map_err(command_io_error)?;
        let written = reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|_| io::Error::new(ErrorKind::TimedOut, "Nostr control write timed out"))??;
        self.written = self.written.saturating_add(written);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        ensure_blocking_context_io()
    }
}

impl Drop for NostrStream {
    fn drop(&mut self) {
        let _ = self.commands.try_send(Command::Close { id: self.id });
    }
}

fn create_stream(
    commands: mpsc::Sender<Command>,
    id: StreamId,
) -> (NostrStream, std_mpsc::SyncSender<ReadEvent>) {
    let (incoming_tx, incoming_rx) = std_mpsc::sync_channel(READ_QUEUE);
    (
        NostrStream {
            id,
            commands,
            incoming: incoming_rx,
            read_buffer: Vec::new(),
            read_offset: 0,
            read_eof: false,
            written: 0,
        },
        incoming_tx,
    )
}

async fn run_worker(
    config: WorkerConfig,
    command_sender: mpsc::Sender<Command>,
    mut commands: mpsc::Receiver<Command>,
    accepted: std_mpsc::SyncSender<NostrStream>,
    mut shutdown: watch::Receiver<bool>,
    open: Arc<AtomicBool>,
    ready: std_mpsc::SyncSender<Result<()>>,
) {
    let mut ready = Some(ready);
    let mut streams = HashMap::<StreamId, StreamState>::new();
    let mut seen = VecDeque::<String>::new();
    let mut seen_set = HashSet::<String>::new();

    loop {
        if *shutdown.borrow() {
            break;
        }
        let connected = match connect_relay(&config.url).await {
            Ok(connection) => connection,
            Err(error) => {
                open.store(false, Ordering::Release);
                if let Some(ready) = ready.take() {
                    let _ = ready.send(Err(error));
                    return;
                }
                fail_streams(
                    &mut streams,
                    ErrorKind::ConnectionReset,
                    "Nostr relay disconnected",
                );
                tokio::select! {
                    _ = shutdown.changed() => break,
                    _ = time::sleep(RETRY_DELAY) => continue,
                }
            }
        };
        let (mut sink, mut source) = connected.split();
        let subscription = SubscriptionId::generate();
        let filter = Filter::new()
            .kind(Kind::GiftWrap)
            .pubkey(config.keys.public_key())
            .limit(256);
        let request = ClientMessage::req(subscription.clone(), vec![filter]);
        let request = match serde_json::to_string(&request) {
            Ok(request) => request,
            Err(_) => {
                open.store(false, Ordering::Release);
                break;
            }
        };
        if !matches!(
            time::timeout(COMMAND_TIMEOUT, sink.send(Message::text(request))).await,
            Ok(Ok(()))
        ) {
            open.store(false, Ordering::Release);
            if let Some(ready) = ready.take() {
                let _ = ready.send(Err(
                    "Could not subscribe to the Nostr control mailbox".to_owned()
                ));
                return;
            }
            fail_streams(
                &mut streams,
                ErrorKind::ConnectionReset,
                "Nostr subscription failed",
            );
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = time::sleep(RETRY_DELAY) => continue,
            }
        }
        let mut cleanup = time::interval(Duration::from_secs(10));
        let subscribe_deadline = time::sleep(SUBSCRIPTION_TIMEOUT);
        tokio::pin!(subscribe_deadline);
        let mut subscribed = false;
        let disconnected = loop {
            tokio::select! {
                _ = shutdown.changed() => break true,
                _ = &mut subscribe_deadline, if !subscribed => {
                    open.store(false, Ordering::Release);
                    if let Some(ready) = ready.take() {
                        let _ = ready.send(Err("The Nostr relay did not activate the room subscription".to_owned()));
                        return;
                    }
                    break false;
                }
                command = commands.recv() => {
                    let Some(command) = command else { break true; };
                    if !handle_command(
                        command,
                        &config,
                        &mut streams,
                        &mut sink,
                    ).await {
                        break false;
                    }
                }
                message = source.next() => {
                    match message {
                        Some(Ok(Message::Text(text))) if text.len() <= MAX_EVENT_BYTES => {
                            match relay_input(text.as_ref(), &subscription) {
                                Some(RelayInput::Event(event)) => {
                                    let result = handle_event(
                                        &config,
                                        &event,
                                        &mut streams,
                                        &accepted,
                                        &command_sender,
                                        &mut seen,
                                        &mut seen_set,
                                    );
                                    if !result { break false; }
                                }
                                Some(RelayInput::Eose) => {
                                    if !subscribed {
                                        subscribed = true;
                                        open.store(true, Ordering::Release);
                                        if let Some(ready) = ready.take() {
                                            let _ = ready.send(Ok(()));
                                        }
                                    }
                                }
                                Some(RelayInput::Closed) => break false,
                                None => {}
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            if !matches!(time::timeout(COMMAND_TIMEOUT, sink.send(Message::Pong(payload))).await, Ok(Ok(()))) {
                                break false;
                            }
                        }
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break false,
                        Some(Ok(_)) => {}
                    }
                }
                _ = cleanup.tick() => {
                    expire_streams(&mut streams);
                }
            }
        };

        open.store(false, Ordering::Release);
        fail_streams(
            &mut streams,
            ErrorKind::ConnectionReset,
            "Nostr relay disconnected",
        );
        if disconnected || *shutdown.borrow() {
            break;
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = time::sleep(RETRY_DELAY) => {}
        }
    }

    open.store(false, Ordering::Release);
    fail_streams(
        &mut streams,
        ErrorKind::UnexpectedEof,
        "Nostr control worker stopped",
    );
}

async fn connect_relay(
    url: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
> {
    let config = WebSocketConfig::default()
        .read_buffer_size(4 * 1024)
        .write_buffer_size(4 * 1024)
        .max_message_size(Some(MAX_EVENT_BYTES))
        .max_frame_size(Some(MAX_EVENT_BYTES));
    let (socket, _) = time::timeout(
        CONNECT_TIMEOUT,
        connect_async_with_config(url, Some(config), false),
    )
    .await
    .map_err(|_| "Timed out connecting to the Nostr relay".to_owned())?
    .map_err(|_| "Could not connect securely to the Nostr relay".to_owned())?;
    Ok(socket)
}

async fn handle_command<S>(
    command: Command,
    config: &WorkerConfig,
    streams: &mut HashMap<StreamId, StreamState>,
    sink: &mut S,
) -> bool
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    match command {
        Command::Dial {
            id,
            incoming,
            reply,
        } => {
            if config.role != Role::Guest
                || streams.len() >= MAX_STREAMS
                || streams.contains_key(&id)
            {
                let _ = reply.send(Err("Nostr control stream limit was reached".to_owned()));
                return true;
            }
            let frame = Frame {
                kind: FrameKind::Open,
                id,
                sequence: 0,
                payload: Vec::new(),
            };
            match send_frame(config, config.host_key, &frame, sink).await {
                Ok(()) => {
                    streams.insert(
                        id,
                        StreamState {
                            peer: config.host_key,
                            opened: true,
                            incoming: Some(incoming),
                            tx_sequence: 1,
                            rx_sequence: 0,
                            tx_bytes: 0,
                            rx_bytes: 0,
                            pending: BTreeMap::new(),
                            tx_closed: false,
                            rx_closed: false,
                            last_activity: Instant::now(),
                        },
                    );
                    let _ = reply.send(Ok(()));
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            }
            true
        }
        Command::Write { id, bytes, reply } => {
            let Some(state) = streams.get(&id) else {
                let _ = reply.send(Err(io::Error::new(
                    ErrorKind::BrokenPipe,
                    "Nostr stream is closed",
                )));
                return true;
            };
            if state.tx_closed
                || bytes.is_empty()
                || bytes.len() > DATA_BYTES
                || state.tx_bytes.saturating_add(bytes.len()) > MAX_STREAM_BYTES
            {
                let _ = reply.send(Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "Nostr control stream limit exceeded",
                )));
                return true;
            }
            let frame = Frame {
                kind: FrameKind::Data,
                id,
                sequence: state.tx_sequence,
                payload: bytes.clone(),
            };
            let peer = state.peer;
            match send_frame(config, peer, &frame, sink).await {
                Ok(()) => {
                    if let Some(state) = streams.get_mut(&id) {
                        state.tx_sequence = state.tx_sequence.wrapping_add(1);
                        state.tx_bytes += bytes.len();
                        state.last_activity = Instant::now();
                    }
                    let _ = reply.send(Ok(bytes.len()));
                }
                Err(_) => {
                    let _ = reply.send(Err(io::Error::new(
                        ErrorKind::BrokenPipe,
                        "Nostr relay rejected the control write",
                    )));
                }
            }
            true
        }
        Command::Close { id } => {
            let Some(state) = streams.get(&id) else {
                return true;
            };
            if state.tx_closed {
                return true;
            }
            let frame = Frame {
                kind: FrameKind::Close,
                id,
                sequence: state.tx_sequence,
                payload: Vec::new(),
            };
            let peer = state.peer;
            if send_frame(config, peer, &frame, sink).await.is_ok() {
                if let Some(state) = streams.get_mut(&id) {
                    state.tx_sequence = state.tx_sequence.wrapping_add(1);
                    state.tx_closed = true;
                    state.last_activity = Instant::now();
                    if state.rx_closed {
                        streams.remove(&id);
                    }
                }
            }
            true
        }
    }
}

fn handle_event(
    config: &WorkerConfig,
    event: &Event,
    streams: &mut HashMap<StreamId, StreamState>,
    accepted: &std_mpsc::SyncSender<NostrStream>,
    command_sender: &mpsc::Sender<Command>,
    seen: &mut VecDeque<String>,
    seen_set: &mut HashSet<String>,
) -> bool {
    if event.kind != Kind::GiftWrap || !has_recipient_tag(event, config.keys.public_key()) {
        return true;
    }
    let gift = match UnwrappedGift::from_gift_wrap(&config.keys, event) {
        Ok(gift) => gift,
        Err(_) => return true,
    };
    let now = unix_time();
    let created = gift.rumor.created_at.as_secs();
    if created.saturating_add(MAX_EVENT_AGE) < now
        || created > now.saturating_add(MAX_FUTURE_SKEW)
        || gift.rumor.kind != Kind::from_u16(RUMOR_KIND)
    {
        return true;
    }
    if !remember_event(seen, seen_set, event.id.to_hex()) {
        return true;
    }
    let bytes = match hex::decode(&gift.rumor.content) {
        Ok(bytes) if bytes.len() <= FRAME_HEADER_BYTES + DATA_BYTES => bytes,
        _ => return true,
    };
    let frame = match decode_frame(&bytes) {
        Ok(frame) => frame,
        Err(_) => return true,
    };

    if frame.kind == FrameKind::Open {
        if config.role != Role::Host
            || frame.sequence != 0
            || !frame.payload.is_empty()
            || gift.sender == config.keys.public_key()
        {
            return true;
        }
        if let Some(state) = streams.get(&frame.id) {
            if state.opened || state.peer != gift.sender {
                return true;
            }
        } else if streams.len() >= MAX_STREAMS {
            return true;
        }

        let (stream, incoming) = create_stream(command_sender.clone(), frame.id);
        match accepted.try_send(stream) {
            Ok(()) => {
                let state = streams.entry(frame.id).or_insert_with(|| StreamState {
                    peer: gift.sender,
                    opened: true,
                    incoming: None,
                    tx_sequence: 0,
                    rx_sequence: 1,
                    tx_bytes: 0,
                    rx_bytes: 0,
                    pending: BTreeMap::new(),
                    tx_closed: false,
                    rx_closed: false,
                    last_activity: Instant::now(),
                });
                state.opened = true;
                state.incoming = Some(incoming);
                state.tx_sequence = 0;
                state.rx_sequence = 1;
                state.last_activity = Instant::now();
                if drain_pending(state) {
                    streams.remove(&frame.id);
                }
            }
            Err(std_mpsc::TrySendError::Full(_)) | Err(std_mpsc::TrySendError::Disconnected(_)) => {
                streams.remove(&frame.id);
            }
        }
        return true;
    }

    let stream_id = frame.id;
    if !streams.contains_key(&stream_id) {
        if config.role != Role::Host || frame.sequence == 0 || streams.len() >= MAX_STREAMS {
            return true;
        }
        streams.insert(
            stream_id,
            StreamState {
                peer: gift.sender,
                opened: false,
                incoming: None,
                tx_sequence: 0,
                rx_sequence: 0,
                tx_bytes: 0,
                rx_bytes: 0,
                pending: BTreeMap::new(),
                tx_closed: false,
                rx_closed: false,
                last_activity: Instant::now(),
            },
        );
    }
    let mut remove_stream = false;
    if let Some(state) = streams.get_mut(&stream_id) {
        if gift.sender != state.peer || state.rx_closed || frame.sequence < state.rx_sequence {
            return true;
        }
        if !state.opened && frame.sequence == 0 {
            return true;
        }
        if frame.sequence > state.rx_sequence {
            let gap = frame.sequence.saturating_sub(state.rx_sequence);
            if gap > MAX_REORDER_FRAMES as u64 || state.pending.len() >= MAX_REORDER_FRAMES {
                notify_state(
                    state,
                    ReadEvent::Error(
                        ErrorKind::InvalidData,
                        "Nostr frame reorder window exceeded",
                    ),
                );
                remove_stream = true;
            } else {
                state.pending.entry(frame.sequence).or_insert(frame);
                state.last_activity = Instant::now();
            }
        } else {
            let mut next = Some(frame);
            while let Some(frame) = next {
                if deliver_in_order(state, frame) {
                    remove_stream = true;
                    break;
                }
                next = state.pending.remove(&state.rx_sequence);
            }
        }
    }
    if remove_stream {
        streams.remove(&stream_id);
    }
    true
}

fn drain_pending(state: &mut StreamState) -> bool {
    while let Some(frame) = state.pending.remove(&state.rx_sequence) {
        if deliver_in_order(state, frame) {
            return true;
        }
    }
    false
}

/// Process an in-order frame. Return true when its stream should be removed.
fn deliver_in_order(state: &mut StreamState, frame: Frame) -> bool {
    state.rx_sequence = state.rx_sequence.wrapping_add(1);
    state.last_activity = Instant::now();
    match frame.kind {
        FrameKind::Data => {
            if state.rx_bytes.saturating_add(frame.payload.len()) > MAX_STREAM_BYTES {
                notify_state(
                    state,
                    ReadEvent::Error(
                        ErrorKind::InvalidData,
                        "Nostr control frame exceeds its limit",
                    ),
                );
                return true;
            }
            state.rx_bytes += frame.payload.len();
            if let Some(incoming) = state.incoming.as_ref() {
                if incoming.try_send(ReadEvent::Data(frame.payload)).is_err() {
                    notify_state(
                        state,
                        ReadEvent::Error(ErrorKind::WouldBlock, "Nostr control read queue is full"),
                    );
                    return true;
                }
            }
            false
        }
        FrameKind::Close => {
            state.rx_closed = true;
            state.pending.clear();
            notify_state(state, ReadEvent::Eof);
            state.tx_closed
        }
        FrameKind::Reset => {
            notify_state(
                state,
                ReadEvent::Error(ErrorKind::ConnectionReset, "Nostr peer reset the stream"),
            );
            true
        }
        FrameKind::Open => {
            notify_state(
                state,
                ReadEvent::Error(ErrorKind::InvalidData, "Unexpected Nostr stream open frame"),
            );
            true
        }
    }
}

async fn send_frame<S>(
    config: &WorkerConfig,
    peer: PublicKey,
    frame: &Frame,
    sink: &mut S,
) -> Result<()>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    let encoded_frame = encode_frame(frame)?;
    let rumor = EventBuilder::new(Kind::from_u16(RUMOR_KIND), hex::encode(encoded_frame))
        .custom_created_at(Timestamp::now())
        .finalize_unsigned(config.keys.public_key());
    let gift = GiftWrapBuilder::new(peer, rumor)
        .finalize(&config.keys)
        .map_err(|_| "Could not seal the Nostr control event".to_owned())?;
    let json = serde_json::to_string(&ClientMessage::event(gift))
        .map_err(|_| "Could not encode the Nostr control event".to_owned())?;
    if json.len() > MAX_EVENT_BYTES {
        return Err("Nostr control event exceeds its size limit".to_owned());
    }
    time::timeout(COMMAND_TIMEOUT, sink.send(Message::text(json)))
        .await
        .map_err(|_| "Timed out sending a Nostr control event".to_owned())?
        .map_err(|_| "Could not send the Nostr control event".to_owned())?;
    Ok(())
}

enum RelayInput {
    Event(Event),
    Eose,
    Closed,
}

fn relay_input(message: &str, subscription: &SubscriptionId) -> Option<RelayInput> {
    match RelayMessage::from_json(message).ok()? {
        RelayMessage::Event {
            subscription_id,
            event,
        } if subscription_id.as_ref().as_str() == subscription.as_str() => {
            Some(RelayInput::Event(event.into_owned()))
        }
        RelayMessage::EndOfStoredEvents(subscription_id)
            if subscription_id.as_ref().as_str() == subscription.as_str() =>
        {
            Some(RelayInput::Eose)
        }
        RelayMessage::Closed {
            subscription_id, ..
        } if subscription_id.as_ref().as_str() == subscription.as_str() => Some(RelayInput::Closed),
        _ => None,
    }
}

fn encode_frame(frame: &Frame) -> Result<Vec<u8>> {
    if frame.payload.len() > DATA_BYTES || frame.payload.len() > u16::MAX as usize {
        return Err("Nostr control frame exceeds its size limit".to_owned());
    }
    let mut bytes = Vec::with_capacity(FRAME_HEADER_BYTES + frame.payload.len());
    bytes.extend_from_slice(FRAME_MAGIC);
    bytes.push(FRAME_VERSION);
    bytes.push(frame.kind as u8);
    bytes.extend_from_slice(&frame.id.0);
    bytes.extend_from_slice(&frame.sequence.to_be_bytes());
    bytes.extend_from_slice(&(frame.payload.len() as u16).to_be_bytes());
    bytes.extend_from_slice(&frame.payload);
    Ok(bytes)
}

fn decode_frame(bytes: &[u8]) -> Result<Frame> {
    if bytes.len() < FRAME_HEADER_BYTES
        || bytes.len() > FRAME_HEADER_BYTES + DATA_BYTES
        || bytes.get(..4) != Some(FRAME_MAGIC.as_slice())
        || bytes[4] != FRAME_VERSION
    {
        return Err("Nostr control frame header is invalid".to_owned());
    }
    let kind = match bytes[5] {
        1 => FrameKind::Open,
        2 => FrameKind::Data,
        3 => FrameKind::Close,
        4 => FrameKind::Reset,
        _ => return Err("Nostr control frame kind is invalid".to_owned()),
    };
    let mut id = [0; 16];
    id.copy_from_slice(&bytes[6..22]);
    let sequence = u64::from_be_bytes(
        bytes[22..30]
            .try_into()
            .map_err(|_| "Nostr control sequence is invalid".to_owned())?,
    );
    let length = u16::from_be_bytes(
        bytes[30..32]
            .try_into()
            .map_err(|_| "Nostr control payload length is invalid".to_owned())?,
    ) as usize;
    if length != bytes.len() - FRAME_HEADER_BYTES {
        return Err("Nostr control payload length does not match".to_owned());
    }
    if (kind == FrameKind::Data && length == 0) || (kind != FrameKind::Data && length != 0) {
        return Err("Nostr control frame payload is invalid".to_owned());
    }
    Ok(Frame {
        kind,
        id: StreamId(id),
        sequence,
        payload: bytes[FRAME_HEADER_BYTES..].to_vec(),
    })
}

fn has_recipient_tag(event: &Event, expected: PublicKey) -> bool {
    let expected = expected.to_hex();
    event.tags.iter().any(|tag| {
        let parts = tag.as_slice();
        parts.first().is_some_and(|part| part == "p")
            && parts.get(1).is_some_and(|part| part == &expected)
    })
}

fn admission_keys(admission: &Key) -> Result<Keys> {
    for counter in 0_u32..8 {
        let mut hash = Sha256::new();
        hash.update(b"Castcorder Nostr room mailbox v1\0");
        hash.update(admission);
        hash.update(counter.to_be_bytes());
        let mut secret: [u8; 32] = hash.finalize().into();
        if let Ok(secret_key) = SecretKey::from_slice(&secret) {
            secret.fill(0);
            return Ok(Keys::new(secret_key));
        }
        secret.fill(0);
    }
    Err("Could not derive the Nostr room mailbox".to_owned())
}

fn validate_relay_url(input: &str) -> Result<String> {
    #[cfg(test)]
    {
        if let Ok(url) = url::Url::parse(input) {
            let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "::1"));
            if url.scheme() == "ws"
                && loopback
                && url.port().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
            {
                return Ok(url.to_string());
            }
        }
    }
    Ok(crate::network::nostr_url(input)?.to_string())
}

fn random_stream_id() -> Result<StreamId> {
    let mut id = [0; 16];
    getrandom::fill(&mut id)
        .map_err(|_| "Could not create a Nostr stream identifier".to_owned())?;
    Ok(StreamId(id))
}

fn remember_event(seen: &mut VecDeque<String>, seen_set: &mut HashSet<String>, id: String) -> bool {
    if !seen_set.insert(id.clone()) {
        return false;
    }
    seen.push_back(id);
    if seen.len() > SEEN_EVENTS {
        if let Some(oldest) = seen.pop_front() {
            seen_set.remove(&oldest);
        }
    }
    true
}

fn expire_streams(streams: &mut HashMap<StreamId, StreamState>) {
    let now = Instant::now();
    streams.retain(|_, state| {
        let max_age = if state.opened {
            IDLE_STREAM_AGE
        } else {
            PREOPEN_STREAM_AGE
        };
        if now.duration_since(state.last_activity) <= max_age {
            return true;
        }
        notify_state(
            state,
            ReadEvent::Error(ErrorKind::TimedOut, "Nostr control stream expired"),
        );
        false
    });
}

fn fail_streams(
    streams: &mut HashMap<StreamId, StreamState>,
    kind: ErrorKind,
    message: &'static str,
) {
    for state in streams.values_mut() {
        notify_state(state, ReadEvent::Error(kind, message));
    }
    streams.clear();
}

fn notify_state(state: &mut StreamState, event: ReadEvent) {
    if let Some(incoming) = state.incoming.take() {
        let _ = incoming.try_send(event);
    }
}

fn command_io_error(_: mpsc::error::TrySendError<Command>) -> io::Error {
    io::Error::new(ErrorKind::WouldBlock, "Nostr control command queue is full")
}

fn ensure_blocking_context() -> Result<()> {
    if tokio::runtime::Handle::try_current().is_ok() {
        Err("Blocking Nostr control I/O cannot run inside Tokio".to_owned())
    } else {
        Ok(())
    }
}

fn ensure_blocking_context_io() -> io::Result<()> {
    if tokio::runtime::Handle::try_current().is_ok() {
        Err(io::Error::new(
            ErrorKind::WouldBlock,
            "Blocking Nostr control I/O cannot run inside Tokio",
        ))
    } else {
        Ok(())
    }
}

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{net::TcpListener, sync::broadcast};
    use tokio_tungstenite::accept_async;

    struct LocalRelay {
        url: String,
        shutdown: watch::Sender<bool>,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl LocalRelay {
        fn start() -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local relay");
            listener.set_nonblocking(true).expect("set nonblocking");
            let address = listener.local_addr().expect("local relay address");
            let (shutdown, mut shutdown_rx) = watch::channel(false);
            let worker = thread::Builder::new()
                .name("castcorder-local-nostr-test".to_owned())
                .spawn(move || {
                    let runtime = RuntimeBuilder::new_multi_thread()
                        .enable_all()
                        .build()
                        .expect("test runtime");
                    runtime.block_on(async move {
                        let listener =
                            TcpListener::from_std(listener).expect("Tokio local listener");
                        let (events, _) = broadcast::channel::<Event>(64);
                        loop {
                            tokio::select! {
                                _ = shutdown_rx.changed() => break,
                                accepted = listener.accept() => {
                                    let Ok((stream, _)) = accepted else { break; };
                                    let events_tx = events.clone();
                                    let events_rx = events.subscribe();
                                    tokio::spawn(serve_local_relay_client(stream, events_tx, events_rx));
                                }
                            }
                        }
                    });
                })
                .expect("start local relay fixture");
            Self {
                url: format!("ws://{address}"),
                shutdown,
                worker: Some(worker),
            }
        }
    }

    impl Drop for LocalRelay {
        fn drop(&mut self) {
            let _ = self.shutdown.send(true);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    async fn serve_local_relay_client(
        stream: tokio::net::TcpStream,
        events: broadcast::Sender<Event>,
        mut incoming_events: broadcast::Receiver<Event>,
    ) {
        let Ok(socket) = accept_async(stream).await else {
            return;
        };
        let (mut sink, mut source) = socket.split();
        let mut subscription: Option<SubscriptionId> = None;
        loop {
            tokio::select! {
                message = source.next() => {
                    match message {
                        Some(Ok(Message::Text(text))) => {
                            match ClientMessage::from_json::<&str>(text.as_ref()) {
                                Ok(ClientMessage::Req { subscription_id, .. }) => {
                                    let subscription_id = subscription_id.into_owned();
                                    let response = RelayMessage::eose(subscription_id.clone());
                                    subscription = Some(subscription_id);
                                    if sink.send(Message::text(serde_json::to_string(&response).unwrap())).await.is_err() {
                                        return;
                                    }
                                }
                                Ok(ClientMessage::Event(event)) => {
                                    let _ = events.send(event.into_owned());
                                }
                                Ok(ClientMessage::Close(_)) => return,
                                Ok(_) | Err(_) => {}
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            if sink.send(Message::Pong(payload)).await.is_err() { return; }
                        }
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                        Some(Ok(_)) => {}
                    }
                }
                event = incoming_events.recv() => {
                    if let (Some(subscription), Ok(event)) = (subscription.as_ref(), event) {
                        let response = RelayMessage::event(subscription.clone(), event);
                        if sink.send(Message::text(serde_json::to_string(&response).unwrap())).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn control_frames_round_trip_and_reject_corruption() {
        let frame = Frame {
            kind: FrameKind::Data,
            id: StreamId([0x5a; 16]),
            sequence: 0x0102_0304_0506_0708,
            payload: b"short encrypted control payload".to_vec(),
        };
        let encoded = encode_frame(&frame).expect("encode frame");
        assert_eq!(decode_frame(&encoded).expect("decode frame"), frame);

        let mut invalid = encoded;
        invalid[31] ^= 1;
        assert!(decode_frame(&invalid).is_err());
    }

    #[test]
    fn reorder_buffer_emits_contiguous_control_data_in_sequence() {
        let peer = Keys::generate().public_key();
        let id = StreamId([0x71; 16]);
        let (incoming, received) = std_mpsc::sync_channel(4);
        let mut state = StreamState {
            peer,
            opened: true,
            incoming: Some(incoming),
            tx_sequence: 0,
            rx_sequence: 1,
            tx_bytes: 0,
            rx_bytes: 0,
            pending: BTreeMap::new(),
            tx_closed: false,
            rx_closed: false,
            last_activity: Instant::now(),
        };
        state.pending.insert(
            2,
            Frame {
                kind: FrameKind::Data,
                id,
                sequence: 2,
                payload: b"second".to_vec(),
            },
        );
        state.pending.insert(
            1,
            Frame {
                kind: FrameKind::Data,
                id,
                sequence: 1,
                payload: b"first".to_vec(),
            },
        );

        assert!(!drain_pending(&mut state));
        assert!(matches!(received.recv().unwrap(), ReadEvent::Data(data) if data == b"first"));
        assert!(matches!(received.recv().unwrap(), ReadEvent::Data(data) if data == b"second"));
    }

    #[test]
    fn mailbox_key_is_stable_and_admission_scoped() {
        let first = admission_keys(&[0x11; 32]).expect("derive first mailbox");
        let same = admission_keys(&[0x11; 32]).expect("derive same mailbox");
        let other = admission_keys(&[0x22; 32]).expect("derive other mailbox");

        assert_eq!(first.public_key(), same.public_key());
        assert_ne!(first.public_key(), other.public_key());
    }

    #[test]
    fn nip59_wrap_hides_control_frame_and_recipient_only_can_open_it() {
        let sender = Keys::generate();
        let recipient = admission_keys(&[0x33; 32]).expect("derive room mailbox");
        let frame = Frame {
            kind: FrameKind::Open,
            id: StreamId([0xa5; 16]),
            sequence: 0,
            payload: Vec::new(),
        };
        let encoded = encode_frame(&frame).expect("encode frame");
        let cleartext = hex::encode(&encoded);
        let rumor = EventBuilder::new(Kind::from_u16(RUMOR_KIND), cleartext.clone())
            .custom_created_at(Timestamp::now())
            .finalize_unsigned(sender.public_key());
        let wrapped = GiftWrapBuilder::new(recipient.public_key(), rumor)
            .finalize(&sender)
            .expect("wrap control frame");

        assert_eq!(wrapped.kind, Kind::GiftWrap);
        assert!(has_recipient_tag(&wrapped, recipient.public_key()));
        assert!(wrapped
            .tags
            .iter()
            .all(|tag| { tag.as_slice().first().is_some_and(|kind| kind == "p") }));
        assert!(!wrapped.content.contains(&cleartext));

        let unwrapped =
            UnwrappedGift::from_gift_wrap(&recipient, &wrapped).expect("recipient opens gift wrap");
        assert_eq!(unwrapped.sender, sender.public_key());
        assert_eq!(
            decode_frame(&hex::decode(unwrapped.rumor.content).expect("hex frame")).unwrap(),
            frame
        );

        let outsider = Keys::generate();
        assert!(UnwrappedGift::from_gift_wrap(&outsider, &wrapped).is_err());
    }

    #[test]
    fn guest_and_host_exchange_control_bytes_through_local_relay() {
        let fixture = LocalRelay::start();
        let admission = [0x44; 32];
        let host = NostrSocket::new(&fixture.url, &admission, Role::Host)
            .expect("connect host to loopback relay");
        let guest = NostrSocket::new(&fixture.url, &admission, Role::Guest)
            .expect("connect guest to loopback relay");

        let mut guest_stream = guest.dial().expect("guest opens control stream");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut host_stream = loop {
            if let Some(stream) = host.accept() {
                break stream;
            }
            assert!(
                Instant::now() < deadline,
                "host did not accept the control stream"
            );
            thread::sleep(Duration::from_millis(10));
        };

        guest_stream
            .write_all(b"Noise control request")
            .expect("send control bytes");
        let mut request = [0; 21];
        host_stream
            .read_exact(&mut request)
            .expect("receive control bytes");
        assert_eq!(&request, b"Noise control request");

        host_stream
            .write_all(b"Noise control reply")
            .expect("send response bytes");
        let mut response = [0; 19];
        guest_stream
            .read_exact(&mut response)
            .expect("receive response bytes");
        assert_eq!(&response, b"Noise control reply");
    }
}
