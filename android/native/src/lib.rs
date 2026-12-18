use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket},
    path::PathBuf,
    str::FromStr,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use control_proto::{
    public,
    room::{
        self, directory::Directory, Announce, DirectRoute, Invite, LanScope, Roster, Scope,
        MAX_MEMBERS,
    },
    Key, Message,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use snow::{params::NoiseParams, Builder, TransportState};
use subtle::ConstantTimeEq;

mod media;
mod network;
mod nostr;
mod relay;
mod rendezvous;
mod tor;
use media::MediaPlane;
use rendezvous::{GuestSignaling, HostSignaling};
use tor::TorHost;

const NOISE_PATTERN: &str = "Noise_NK_25519_ChaChaPoly_BLAKE2s";
const INVITE_PREFIX: &str = "castroom-v3-";
const ROUTED_INVITE_PREFIX: &str = "castroom-v4-";
const CONTROL_PORT: u16 = 0;
const MAX_INVITE_AGE: u64 = 4 * 60 * 60;
const PRESENCE_AGE: u64 = 20;
const MAX_NAME_BYTES: usize = 64;
const MAX_SIGNAL_BYTES: usize = 32 * 1024;
const MAX_WIRE_BYTES: usize = 48 * 1024;
const MAX_HANDSHAKE_BYTES: usize = 2048;
const MAX_CONNECTIONS: usize = 16;
const MAX_QUEUED_SIGNALS: usize = 64;
const IO_TIMEOUT: Duration = Duration::from_secs(8);
const SERVER_TICK: Duration = Duration::from_millis(30);

type Result<T> = std::result::Result<T, String>;
type SharedMediaRelay = Arc<Mutex<Option<relay::RelayMediaHandle>>>;

#[derive(Clone, Serialize, Deserialize)]
struct RoomCode {
    version: u8,
    address: Ipv4Addr,
    port: u16,
    network: Ipv4Addr,
    prefix: u8,
    relay: Option<String>,
    room: Key,
    host: Key,
    noise: Key,
    host_node: Key,
    admission: Key,
    expires: u64,
    signed_claim: Vec<u8>,
    #[serde(skip)]
    fallbacks: FallbackRoutes,
    #[serde(skip)]
    signed_fallbacks: Vec<u8>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
struct FallbackRoutes {
    nostr: Option<String>,
    onion: Option<String>,
}

impl FallbackRoutes {
    fn validate(&self) -> Result<()> {
        if let Some(url) = self.nostr.as_deref() {
            network::nostr_url(url)?;
        }
        if let Some(hostname) = self.onion.as_deref() {
            network::validate_onion(hostname)?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct RoutedRoomCode {
    code: RoomCode,
    signed_fallbacks: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct FallbackClaim {
    room: Key,
    routes: FallbackRoutes,
}

impl Message for FallbackClaim {
    const PURPOSE: u8 = 44;
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct RoomCodeClaim {
    version: u8,
    address: Ipv4Addr,
    port: u16,
    network: Ipv4Addr,
    prefix: u8,
    relay: Option<String>,
    room: Key,
    host: Key,
    noise: Key,
    host_node: Key,
    admission: Key,
    expires: u64,
}

impl Message for RoomCodeClaim {
    const PURPOSE: u8 = 43;
}

impl RoomCode {
    fn claim(&self) -> RoomCodeClaim {
        RoomCodeClaim {
            version: self.version,
            address: self.address,
            port: self.port,
            network: self.network,
            prefix: self.prefix,
            relay: self.relay.clone(),
            room: self.room,
            host: self.host,
            noise: self.noise,
            host_node: self.host_node,
            admission: self.admission,
            expires: self.expires,
        }
    }

    fn sign(&mut self, seed: &Key) -> Result<()> {
        if public(seed) != self.host {
            return Err("Room code signer does not match the pinned host identity".to_owned());
        }
        self.signed_claim = self
            .claim()
            .sign(seed)
            .map_err(|_| "Could not sign the room invitation".to_owned())?;
        if self.fallbacks != FallbackRoutes::default() {
            self.fallbacks.validate()?;
            if self.relay.is_none() {
                return Err("Fallback signaling requires an across-networks room".to_owned());
            }
            self.signed_fallbacks = FallbackClaim { room: self.room, routes: self.fallbacks.clone() }
                .sign(seed)
                .map_err(|_| "Could not sign the room's fallback routes".to_owned())?;
        }
        Ok(())
    }

    fn verify(&self) -> Result<()> {
        let claim = RoomCodeClaim::verify(&self.signed_claim, &self.host).map_err(|_| {
            "Invitation signature does not match its pinned host identity".to_owned()
        })?;
        if claim != self.claim() {
            return Err("Invitation fields were changed after the host signed them".to_owned());
        }
        if !self.signed_fallbacks.is_empty() {
            let claim = FallbackClaim::verify(&self.signed_fallbacks, &self.host)
                .map_err(|_| "Room fallback routes failed their host signature".to_owned())?;
            if claim.room != self.room || claim.routes != self.fallbacks || self.relay.is_none() {
                return Err("Fallback routes do not match the invited room".to_owned());
            }
            claim.routes.validate()?;
        }
        Ok(())
    }

    fn lan(&self) -> Result<LanScope> {
        LanScope::new(self.network, self.prefix)
            .map_err(|_| "Invitation has an invalid private network scope".to_owned())
    }

    fn scope(&self) -> Result<Scope> {
        if self.relay.is_some() {
            Ok(Scope::Internet)
        } else {
            self.lan().map(Scope::Lan)
        }
    }

    fn signaling_paths(&self) -> Vec<&'static str> {
        if self.relay.is_none() {
            return vec!["lan"];
        }
        let mut paths = vec!["derp"];
        if self.fallbacks.nostr.is_some() {
            paths.push("nostr");
        }
        if self.fallbacks.onion.is_some() {
            paths.push("tor");
        }
        paths
    }

    fn encode(&self) -> Result<String> {
        self.verify()?;
        let (prefix, bytes) = if self.signed_fallbacks.is_empty() {
            (INVITE_PREFIX, postcard::to_allocvec(self))
        } else {
            (ROUTED_INVITE_PREFIX, postcard::to_allocvec(&RoutedRoomCode {
                code: self.clone(),
                signed_fallbacks: self.signed_fallbacks.clone(),
            }))
        };
        let bytes = bytes.map_err(|_| "Could not encode the room invitation".to_owned())?;
        Ok(format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes)))
    }

    fn decode(value: &str) -> Result<Self> {
        let (encoded, routed) = if let Some(encoded) = value.strip_prefix(ROUTED_INVITE_PREFIX) {
            (encoded, true)
        } else if let Some(encoded) = value.strip_prefix(INVITE_PREFIX) {
            (encoded, false)
        } else {
            return Err("Use an invite from a recent Castcorder build".to_owned());
        };
        if encoded.len() > if routed { 2048 } else { 1024 } {
            return Err("Invitation is too large".to_owned());
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| "Invitation text is not valid base64url".to_owned())?;
        if URL_SAFE_NO_PAD.encode(&bytes) != encoded {
            return Err("Invitation is not in canonical base64url form".to_owned());
        }
        let error = || "Invitation data is invalid or from an unsupported version".to_owned();
        let code: Self = if routed {
            let mut routed: RoutedRoomCode = postcard::from_bytes(&bytes).map_err(|_| error())?;
            let claim = FallbackClaim::verify(&routed.signed_fallbacks, &routed.code.host)
                .map_err(|_| "Room fallback routes failed their host signature".to_owned())?;
            if claim.room != routed.code.room || claim.routes == FallbackRoutes::default() || routed.code.relay.is_none() {
                return Err("Fallback routes do not match the invited room".to_owned());
            }
            routed.code.fallbacks = claim.routes;
            routed.code.signed_fallbacks = routed.signed_fallbacks;
            routed.code
        } else {
            postcard::from_bytes(&bytes).map_err(|_| error())?
        };
        code.verify()?;
        if code.version != 3
            || code.room == [0; 32]
            || code.host == [0; 32]
            || code.noise == [0; 32]
            || code.host_node == [0; 32]
            || code.host_node == code.noise
            || code.admission == [0; 32]
        {
            return Err("Invitation does not describe a valid private room".to_owned());
        }
        if let Some(url) = &code.relay {
            network::derp_url(url)?;
            if !code.address.is_unspecified()
                || code.port != 0
                || !code.network.is_unspecified()
                || code.prefix != 0
            {
                return Err("An Internet invitation contains unexpected LAN details".to_owned());
            }
        } else if code.port == 0
            || !code.lan()?.contains(code.address)
            || !code.address.is_private()
        {
            return Err("Invitation does not describe a valid nearby room".to_owned());
        }
        if code.expires <= unix_time()?
            || code.expires.saturating_sub(unix_time()?) > MAX_INVITE_AGE
        {
            return Err("Invitation has expired".to_owned());
        }
        Ok(code)
    }
}

#[derive(Serialize)]
struct Peer {
    id: String,
    name: String,
}

#[derive(Clone, Serialize)]
struct Take {
    id: String,
    state: String,
}

#[derive(Serialize)]
struct Signal {
    from: String,
    message: Value,
}

#[derive(Serialize)]
struct Response {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "hostId")]
    host_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "roomId")]
    room_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    invite: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    peers: Option<Vec<Peer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signals: Option<Vec<Signal>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    take: Option<Take>,
}

impl Response {
    fn error(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(error.into()),
            id: None,
            host_id: None,
            room_id: None,
            invite: None,
            peers: None,
            signals: None,
            take: None,
        }
    }

    fn json(self) -> String {
        match serde_json::to_string(&self) {
            Ok(text) => text,
            Err(_) => r#"{"ok":false,"error":"Could not encode response"}"#.to_owned(),
        }
    }
}

struct HostHandle {
    app: Arc<HostApp>,
    media: MediaPlane,
    stop: Arc<AtomicBool>,
    server: Option<JoinHandle<()>>,
}

impl Drop for HostHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

struct GuestHandle {
    code: RoomCode,
    id: String,
    signer: Key,
    grant: Vec<u8>,
    auth: Key,
    udp_endpoint: SocketAddrV4,
    media: MediaPlane,
    signaling: GuestSignaling,
}

enum Session {
    Host(HostHandle),
    Guest(GuestHandle),
}

impl Session {
    fn media(&self) -> &MediaPlane {
        match self {
            Self::Host(host) => &host.media,
            Self::Guest(guest) => &guest.media,
        }
    }
}

#[derive(Default)]
struct Engine {
    session: Option<Session>,
}

static ENGINE: OnceLock<Mutex<Engine>> = OnceLock::new();

#[derive(Clone)]
struct PendingJoin {
    issued_at: u64,
    id: String,
    name: String,
    node: Key,
    signer: Key,
    address: Ipv4Addr,
    grant: Vec<u8>,
    auth: Key,
}

struct Member {
    id: String,
    name: String,
    node: Key,
    signer: Key,
    address: Ipv4Addr,
    grant: Vec<u8>,
    auth: Key,
    last_seen: u64,
    host: bool,
}

struct RoomState {
    directory: Directory,
    members: BTreeMap<String, Member>,
    pending: HashMap<Key, PendingJoin>,
    signals: HashMap<String, VecDeque<Signal>>,
    take: Option<Take>,
    take_sequence: u64,
}

struct HostApp {
    code: RoomCode,
    code_text: String,
    signing_seed: Key,
    noise_private: Vec<u8>,
    id: String,
    name: String,
    udp: UdpSocket,
    udp_endpoint: SocketAddrV4,
    state: Mutex<RoomState>,
}

#[derive(Clone, Copy)]
enum ControlSource {
    Lan(Ipv4Addr),
    Derp(Key),
    Rendezvous,
}

impl ControlSource {
    fn matches_node(self, node: &Key) -> bool {
        match self {
            Self::Lan(_) | Self::Rendezvous => true,
            Self::Derp(authenticated) => &authenticated == node,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Begin {
    Join {
        room: Key,
        admission: Key,
        name: String,
        signer: Key,
        node: Key,
    },
    Session {
        id: String,
        auth: Key,
    },
}

#[derive(Serialize, Deserialize)]
struct Challenge {
    nonce: Key,
    #[serde(skip_serializing_if = "Option::is_none")]
    grant: Option<Vec<u8>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct JoinFinish {
    invite: Vec<u8>,
    announce: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum SessionRequest {
    Poll {
        invite: Vec<u8>,
        announce: Vec<u8>,
    },
    Signal {
        invite: Vec<u8>,
        announce: Vec<u8>,
        to: String,
        message: Value,
    },
    Take {
        invite: Vec<u8>,
        announce: Vec<u8>,
        state: String,
    },
    Leave {
        invite: Vec<u8>,
        announce: Vec<u8>,
    },
}

struct VerifiedAnnouncement {
    grant: Invite,
    announce: Announce,
}

struct OnlineSettings {
    relay: String,
    nostr: String,
    tor_dir: Option<PathBuf>,
}

impl HostApp {
    fn own_source(&self) -> ControlSource {
        if self.code.relay.is_some() {
            ControlSource::Derp(self.code.host_node)
        } else {
            ControlSource::Lan(self.code.address)
        }
    }

    fn start(
        ip: Ipv4Addr,
        prefix: u8,
        name: String,
        host_node: Key,
        online: Option<OnlineSettings>,
    ) -> Result<(Arc<Self>, Option<TcpListener>, Option<TorHost>)> {
        validate_name(&name)?;
        let relay = online.as_ref().map(|settings| settings.relay.clone());
        let (network, port, listener, udp, udp_endpoint) = if let Some(url) = &relay {
            let (udp, endpoint) = network::internet_socket(url)?;
            (Ipv4Addr::UNSPECIFIED, 0, None, udp, endpoint)
        } else {
            if !ip.is_private() {
                return Err("Choose the phone's private Wi-Fi or hotspot IPv4 address".to_owned());
            }
            let (network, _) = subnet(ip, prefix)?;
            let listener =
                TcpListener::bind(SocketAddrV4::new(ip, CONTROL_PORT)).map_err(|_| {
                    "Could not bind the room host to this Wi-Fi or hotspot interface".to_owned()
                })?;
            listener
                .set_nonblocking(true)
                .map_err(|_| "Could not start the room listener".to_owned())?;
            let port = listener
                .local_addr()
                .map_err(|_| "Could not read the room listener address".to_owned())?
                .port();
            let udp = UdpSocket::bind(SocketAddrV4::new(ip, 0)).map_err(|_| {
                "Could not reserve a private UDP endpoint on this interface".to_owned()
            })?;
            let endpoint = local_udp_v4(&udp)?;
            (network, port, Some(listener), udp, endpoint)
        };

        let mut signing_seed = [0; 32];
        random(&mut signing_seed)?;
        let host = public(&signing_seed);
        let mut room = [0; 32];
        random(&mut room)?;
        let mut admission = [0; 32];
        random(&mut admission)?;
        let tor = online
            .as_ref()
            .and_then(|settings| settings.tor_dir.as_ref())
            .and_then(|directory| TorHost::start(directory, rendezvous::tor_key(&room, &admission)).ok());
        let onion = tor.as_ref().map(TorHost::address);
        let fallbacks = FallbackRoutes { nostr: online.map(|settings| settings.nostr), onion };

        let params = NoiseParams::from_str(NOISE_PATTERN)
            .map_err(|_| "Room encryption is unavailable in this build".to_owned())?;
        let keypair = Builder::new(params)
            .generate_keypair()
            .map_err(|_| "Could not generate the room encryption key".to_owned())?;
        let noise_private = keypair.private;
        let noise_public: Key = keypair
            .public
            .try_into()
            .map_err(|_| "The room encryption key has an unsupported size".to_owned())?;
        let expires = unix_time()?.saturating_add(MAX_INVITE_AGE);
        let code = RoomCode {
            version: 3,
            address: ip,
            port,
            network,
            prefix,
            relay,
            room,
            host,
            noise: noise_public,
            host_node,
            admission,
            expires,
            signed_claim: Vec::new(),
            fallbacks,
            signed_fallbacks: Vec::new(),
        };
        let mut code = code;
        code.sign(&signing_seed)?;
        let code_text = code.encode()?;
        let id = peer_id(&code.host_node);
        let host_grant = Invite {
            room,
            signer: host,
            node: code.host_node,
            host,
            address: Ipv4Addr::new(100, 64, 1, 2),
            expires,
            scope: code.scope()?,
        }
        .sign(&signing_seed)
        .map_err(|_| "Could not sign the host's room identity".to_owned())?;
        let mut app = Self {
            code,
            code_text,
            signing_seed,
            noise_private,
            id: id.clone(),
            name,
            udp,
            udp_endpoint,
            state: Mutex::new(RoomState {
                directory: Directory::default(),
                members: BTreeMap::new(),
                pending: HashMap::new(),
                signals: HashMap::new(),
                take: None,
                take_sequence: 0,
            }),
        };
        app.initialize_host(&host_grant)?;
        Ok((Arc::new(app), listener, tor))
    }

    fn initialize_host(&mut self, signed_grant: &[u8]) -> Result<()> {
        let grant = Invite::verify(signed_grant, &self.code.host)
            .map_err(|_| "Could not verify the host's room identity".to_owned())?;
        let mut nonce = [0; 32];
        random(&mut nonce)?;
        let announce = Announce {
            room: self.code.room,
            nonce,
            paths: control_proto::punch::Paths {
                v6: None,
                v4: Some(self.udp_endpoint),
            },
            expires: unix_time()?.saturating_add(PRESENCE_AGE),
        };
        let signed_announce = announce
            .sign(&self.signing_seed)
            .map_err(|_| "Could not sign the host's room announcement".to_owned())?;
        let frame = room::frame(signed_grant, &signed_announce)
            .map_err(|_| "Could not encode the host's room announcement".to_owned())?;
        let now = unix_time()?;
        let source = self.own_source();
        let directory = &mut self
            .state
            .get_mut()
            .map_err(|_| "Room state is unavailable".to_owned())?
            .directory;
        let roster = publish_announcement(
            directory,
            &self.code,
            &self.signing_seed,
            &frame,
            now,
            source,
        )?;
        Roster::verify(&roster, &self.code.host)
            .map_err(|_| "Could not verify the host room directory".to_owned())?;
        let host_node = grant.node;
        self.state
            .get_mut()
            .map_err(|_| "Room state is unavailable".to_owned())?
            .members
            .insert(
                self.id.clone(),
                Member {
                    id: self.id.clone(),
                    name: self.name.clone(),
                    node: host_node,
                    signer: self.code.host,
                    address: grant.address,
                    grant: signed_grant.to_vec(),
                    auth: [0; 32],
                    last_seen: now,
                    host: true,
                },
            );
        Ok(())
    }

    fn new_join(&self, name: String, signer: Key, node: Key) -> Result<(Key, PendingJoin)> {
        validate_name(&name)?;
        if signer == [0; 32]
            || node == [0; 32]
            || signer == self.code.host
            || node == self.code.host_node
        {
            return Err("This device identity is not valid for the room".to_owned());
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Room state is unavailable".to_owned())?;
        prune(&mut state, unix_time()?);
        if state.members.len() + state.pending.len() >= MAX_MEMBERS {
            return Err("This room already has the maximum of eight phones".to_owned());
        }
        if state
            .members
            .values()
            .any(|member| member.node == node || member.signer == signer)
            || state
                .pending
                .values()
                .any(|pending| pending.node == node || pending.signer == signer)
        {
            return Err("This phone has already joined the room".to_owned());
        }
        let used: Vec<u8> = state
            .members
            .values()
            .map(|member| member.address.octets()[3])
            .chain(
                state
                    .pending
                    .values()
                    .map(|pending| pending.address.octets()[3]),
            )
            .collect();
        let address = (3..=254)
            .find(|candidate| !used.contains(candidate))
            .ok_or_else(|| "The room has no free private peer addresses".to_owned())?;
        let assigned = Ipv4Addr::new(100, 64, 1, address);
        let grant = Invite {
            room: self.code.room,
            signer,
            node,
            host: self.code.host,
            address: assigned,
            expires: self.code.expires,
            scope: self.code.scope()?,
        }
        .sign(&self.signing_seed)
        .map_err(|_| "Could not issue a signed room invitation for this phone".to_owned())?;
        let mut challenge = [0; 32];
        let mut auth = [0; 32];
        random(&mut challenge)?;
        random(&mut auth)?;
        let pending = PendingJoin {
            issued_at: unix_time()?,
            id: peer_id(&node),
            name,
            node,
            signer,
            address: assigned,
            grant,
            auth,
        };
        state.pending.insert(challenge, pending.clone());
        Ok((challenge, pending))
    }

    fn establish_member(
        &self,
        source: ControlSource,
        finish: JoinFinish,
        challenge: Key,
    ) -> Result<Value> {
        let now = unix_time()?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Room state is unavailable".to_owned())?;
        prune(&mut state, now);
        let pending = state.pending.remove(&challenge).ok_or_else(|| {
            "Join challenge expired; reconnect with the room invitation".to_owned()
        })?;
        if now.saturating_sub(pending.issued_at) > 10 || finish.invite != pending.grant {
            return Err(
                "Join challenge expired or did not match the signed room invitation".to_owned(),
            );
        }
        let verified = verify_announce(&finish.invite, &finish.announce, &self.code.host, now)?;
        if verified.announce.nonce != challenge
            || verified.grant.signer != pending.signer
            || verified.grant.node != pending.node
            || verified.grant.address != pending.address
        {
            return Err("Phone identity did not match the signed join challenge".to_owned());
        }
        self.refresh_host(&mut state, now)?;
        let frame = room::frame(&finish.invite, &finish.announce)
            .map_err(|_| "Join announcement is too large".to_owned())?;
        let roster = publish_announcement(
            &mut state.directory,
            &self.code,
            &self.signing_seed,
            &frame,
            now,
            source,
        )?;
        state.members.insert(
            pending.id.clone(),
            Member {
                id: pending.id.clone(),
                name: pending.name,
                node: pending.node,
                signer: pending.signer,
                address: pending.address,
                grant: pending.grant,
                auth: pending.auth,
                last_seen: now,
                host: false,
            },
        );
        state.signals.entry(pending.id.clone()).or_default();
        let peers = active_peers(&state);
        Ok(room_result(
            self,
            pending.id,
            Some(pending.auth),
            roster,
            Vec::new(),
            state.take.clone(),
            peers,
        ))
    }

    fn session_call(
        &self,
        source: ControlSource,
        id: &str,
        auth: Key,
        challenge: Key,
        request: SessionRequest,
    ) -> Result<Value> {
        let now = unix_time()?;
        let (signed_grant, signed_announce) = match &request {
            SessionRequest::Poll { invite, announce }
            | SessionRequest::Signal {
                invite, announce, ..
            }
            | SessionRequest::Take {
                invite, announce, ..
            }
            | SessionRequest::Leave { invite, announce } => (invite, announce),
        };
        let verified = verify_announce(signed_grant, signed_announce, &self.code.host, now)?;
        if verified.announce.nonce != challenge {
            return Err("Request challenge was stale; retry the operation".to_owned());
        }
        let frame = room::frame(signed_grant, signed_announce)
            .map_err(|_| "Room announcement is too large".to_owned())?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Room state is unavailable".to_owned())?;
        prune(&mut state, now);
        self.refresh_host(&mut state, now)?;
        let member = state.members.get(id).ok_or_else(|| {
            "This phone is no longer a member; join again with the invitation".to_owned()
        })?;
        if member.host
            || member.auth.ct_eq(&auth).unwrap_u8() != 1
            || member.grant != *signed_grant
            || member.node != verified.grant.node
            || member.signer != verified.grant.signer
        {
            return Err("This room credential is not authorized for that phone".to_owned());
        }
        let roster = publish_announcement(
            &mut state.directory,
            &self.code,
            &self.signing_seed,
            &frame,
            now,
            source,
        )?;
        if let Some(member) = state.members.get_mut(id) {
            member.last_seen = now;
        }
        let mut leave = false;
        let poll_requested = matches!(&request, SessionRequest::Poll { .. });
        match request {
            SessionRequest::Poll { .. } => {}
            SessionRequest::Signal { to, message, .. } => {
                if serde_json::to_vec(&message).map_or(true, |bytes| bytes.len() > MAX_SIGNAL_BYTES)
                {
                    return Err("Signaling message exceeds the 32 KiB room limit".to_owned());
                }
                if to == id || !state.members.contains_key(&to) {
                    return Err(
                        "Choose an active peer in this room as the signal recipient".to_owned()
                    );
                }
                let queued = state.signals.entry(to).or_default();
                if queued.len() >= MAX_QUEUED_SIGNALS {
                    return Err(
                        "The recipient's signaling queue is full; wait for them to reconnect"
                            .to_owned(),
                    );
                }
                queued.push_back(Signal {
                    from: id.to_owned(),
                    message,
                });
            }
            SessionRequest::Take { .. } => {
                return Err("Only the room host can start or stop the take".to_owned());
            }
            SessionRequest::Leave { .. } => leave = true,
        }
        let signals = if poll_requested {
            state
                .signals
                .entry(id.to_owned())
                .or_default()
                .drain(..)
                .collect()
        } else {
            Vec::new()
        };
        let response_id = id.to_owned();
        let peers = active_peers(&state);
        let mut result = room_result(
            self,
            response_id,
            None,
            roster,
            signals,
            state.take.clone(),
            peers,
        );
        if leave {
            state.members.remove(id);
            state.signals.remove(id);
        }
        if let Some(map) = result.as_object_mut() {
            map.remove("_auth");
        }
        Ok(result)
    }

    fn host_poll(&self) -> Result<(Value, Vec<DirectRoute>)> {
        self.host_snapshot(true)
    }

    fn host_snapshot(&self, drain_signals: bool) -> Result<(Value, Vec<DirectRoute>)> {
        let now = unix_time()?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Room state is unavailable".to_owned())?;
        prune(&mut state, now);
        let (roster, announce) = self.refresh_host(&mut state, now)?;
        let grant = &state.members[&self.id].grant;
        let routes = Roster::direct_routes(&roster, &self.code.host, grant, &announce, now)
            .map_err(|_| "Could not verify the host's signed WireGuard routes".to_owned())?;
        let signals = if drain_signals {
            state
                .signals
                .entry(self.id.clone())
                .or_default()
                .drain(..)
                .collect()
        } else {
            Vec::new()
        };
        let peers = active_peers(&state);
        let snapshot = room_result(
            self,
            self.id.clone(),
            None,
            roster,
            signals,
            state.take.clone(),
            peers,
        );
        Ok((snapshot, routes))
    }

    fn host_signal(&self, to: String, message: Value) -> Result<Value> {
        if serde_json::to_vec(&message).map_or(true, |bytes| bytes.len() > MAX_SIGNAL_BYTES) {
            return Err("Signaling message exceeds the 32 KiB room limit".to_owned());
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Room state is unavailable".to_owned())?;
        prune(&mut state, unix_time()?);
        if to == self.id || !state.members.contains_key(&to) {
            return Err("Choose an active peer in this room as the signal recipient".to_owned());
        }
        let queue = state.signals.entry(to).or_default();
        if queue.len() >= MAX_QUEUED_SIGNALS {
            return Err(
                "The recipient's signaling queue is full; wait for them to reconnect".to_owned(),
            );
        }
        queue.push_back(Signal {
            from: self.id.clone(),
            message,
        });
        drop(state);
        self.host_snapshot(false).map(|(snapshot, _)| snapshot)
    }

    fn host_take(&self, take_state: &str) -> Result<Value> {
        if !matches!(take_state, "start" | "stop") {
            return Err("Take state must be start or stop".to_owned());
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Room state is unavailable".to_owned())?;
        prune(&mut state, unix_time()?);
        update_take(&mut state, self.code.room, take_state)?;
        drop(state);
        self.host_snapshot(false).map(|(snapshot, _)| snapshot)
    }

    fn refresh_host(&self, state: &mut RoomState, now: u64) -> Result<(Vec<u8>, Announce)> {
        let mut nonce = [0; 32];
        random(&mut nonce)?;
        let grant = state
            .members
            .get(&self.id)
            .ok_or_else(|| "Room host identity is missing".to_owned())?;
        let announce = Announce {
            room: self.code.room,
            nonce,
            paths: control_proto::punch::Paths {
                v6: None,
                v4: Some(self.udp_endpoint),
            },
            expires: now.saturating_add(PRESENCE_AGE),
        };
        let signed_announce = announce
            .sign(&self.signing_seed)
            .map_err(|_| "Could not refresh the host's room announcement".to_owned())?;
        let frame = room::frame(&grant.grant, &signed_announce)
            .map_err(|_| "Could not encode the host's room announcement".to_owned())?;
        let roster = publish_announcement(
            &mut state.directory,
            &self.code,
            &self.signing_seed,
            &frame,
            now,
            self.own_source(),
        )?;
        Ok((roster, announce))
    }
}

fn publish_announcement(
    directory: &mut Directory,
    code: &RoomCode,
    signer: &Key,
    frame: &[u8],
    now: u64,
    source: ControlSource,
) -> Result<Vec<u8>> {
    let roster = match source {
        ControlSource::Lan(ip) => directory.announce_lan(frame, signer, now, ip, code.lan()?),
        ControlSource::Derp(_) | ControlSource::Rendezvous => directory.announce(frame, signer, now),
    };
    roster.map_err(|_| {
        "Phone address or identity did not match its signed room invitation".to_owned()
    })
}

fn room_result(
    app: &HostApp,
    id: String,
    auth: Option<Key>,
    roster: Vec<u8>,
    signals: Vec<Signal>,
    take: Option<Take>,
    peers: Vec<Peer>,
) -> Value {
    let mut value = json!({
        "ok": true,
        "id": id,
        "hostId": app.id,
        "online": app.code.relay.is_some(),
        "signalingPaths": app.code.signaling_paths(),
        "roomId": hex::encode(app.code.room),
        "peers": peers,
        "signals": signals,
        "take": take,
        "_roster": roster,
    });
    if let Some(auth) = auth {
        value["_auth"] = json!(auth);
    }
    value
}

fn active_peers(state: &RoomState) -> Vec<Peer> {
    let now = unix_time().unwrap_or(0);
    state
        .members
        .values()
        .filter(|member| member.host || now.saturating_sub(member.last_seen) <= PRESENCE_AGE)
        .map(|member| Peer {
            id: member.id.clone(),
            name: member.name.clone(),
        })
        .collect()
}

fn prune(state: &mut RoomState, now: u64) {
    state
        .pending
        .retain(|_, pending| now.saturating_sub(pending.issued_at) <= 10);
    state
        .members
        .retain(|_, member| member.host || now.saturating_sub(member.last_seen) <= 120);
    let member_ids: std::collections::BTreeSet<_> = state.members.keys().cloned().collect();
    state.signals.retain(|id, _| member_ids.contains(id));
}

fn update_take(state: &mut RoomState, room: Key, requested: &str) -> Result<()> {
    match requested {
        "start" => {
            if state
                .take
                .as_ref()
                .is_some_and(|take| take.state == "start")
            {
                return Ok(());
            }
            state.take_sequence = state
                .take_sequence
                .checked_add(1)
                .ok_or_else(|| "Take sequence is exhausted; restart the room".to_owned())?;
            state.take = Some(Take {
                id: format!("{}-{}", hex::encode(room), state.take_sequence),
                state: "start".to_owned(),
            });
        }
        "stop" => {
            if let Some(take) = state.take.as_mut() {
                take.state = "stop".to_owned();
            }
        }
        _ => return Err("Take state must be start or stop".to_owned()),
    }
    Ok(())
}

fn verify_announce(
    signed_grant: &[u8],
    signed_announce: &[u8],
    host: &Key,
    now: u64,
) -> Result<VerifiedAnnouncement> {
    let grant = Invite::verify(signed_grant, host)
        .map_err(|_| "Room invitation signature is not valid".to_owned())?;
    grant
        .check(now)
        .map_err(|_| "Room invitation has expired or is invalid".to_owned())?;
    let announce = Announce::verify(signed_announce, &grant.signer)
        .map_err(|_| "Phone's signed room announcement is not valid".to_owned())?;
    announce
        .check(&grant, now)
        .map_err(|_| "Phone's room announcement is expired or out of scope".to_owned())?;
    Ok(VerifiedAnnouncement { grant, announce })
}

trait ControlStream: Read + Write + Send {}

impl<T: Read + Write + Send> ControlStream for T {}

fn serve_host(
    app: Arc<HostApp>,
    stop: Arc<AtomicBool>,
    mut accept: impl FnMut() -> Option<(Box<dyn ControlStream>, ControlSource)>,
) {
    let active = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::Acquire) {
        let Some((mut stream, source)) = accept() else {
            thread::sleep(SERVER_TICK);
            continue;
        };
        if active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
            continue;
        }
        active.fetch_add(1, Ordering::Relaxed);
        let app = app.clone();
        let active = active.clone();
        thread::spawn(move || {
            let _guard = ActiveGuard(active);
            let _ = handle_stream(stream.as_mut(), source, app);
        });
    }
}

struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn configure_tcp(stream: &TcpStream) -> Result<()> {
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|_| "Could not set the room stream timeout".to_owned())?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|_| "Could not set the room stream timeout".to_owned())
}

fn handle_stream(
    mut stream: &mut dyn ControlStream,
    source: ControlSource,
    app: Arc<HostApp>,
) -> Result<()> {
    if let ControlSource::Lan(ip) = source {
        if !app.code.lan()?.contains(ip) {
            return Err("Phone is outside the invited private subnet".to_owned());
        }
    }
    let params = NoiseParams::from_str(NOISE_PATTERN)
        .map_err(|_| "Room encryption is unavailable in this build".to_owned())?;
    let mut handshake = Builder::new(params)
        .local_private_key(&app.noise_private)
        .map_err(|_| "Could not load the room's pinned encryption key".to_owned())?
        .build_responder()
        .map_err(|_| "Could not start the authenticated room handshake".to_owned())?;
    let mut first = vec![0; MAX_HANDSHAKE_BYTES];
    let first_len = read_short_frame(&mut stream, &mut first, MAX_HANDSHAKE_BYTES)?;
    let mut scratch = vec![0; MAX_HANDSHAKE_BYTES];
    handshake
        .read_message(&first[..first_len], &mut scratch)
        .map_err(|_| "Room handshake did not match the pinned host identity".to_owned())?;
    let mut reply = vec![0; MAX_HANDSHAKE_BYTES];
    let reply_len = handshake
        .write_message(&[], &mut reply)
        .map_err(|_| "Could not finish the authenticated room handshake".to_owned())?;
    write_short_frame(&mut stream, &reply[..reply_len])?;
    if !handshake.is_handshake_finished() {
        return Err("Room handshake did not complete".to_owned());
    }
    let mut transport = handshake
        .into_transport_mode()
        .map_err(|_| "Could not enter the encrypted room stream".to_owned())?;
    let begin: Begin = read_json(&mut stream, &mut transport)?;
    match begin {
        Begin::Join {
            room,
            admission,
            name,
            signer,
            node,
        } => {
            if room != app.code.room
                || app.code.expires <= unix_time()?
                || admission.ct_eq(&app.code.admission).unwrap_u8() != 1
                || !source.matches_node(&node)
            {
                return write_error(
                    &mut stream,
                    &mut transport,
                    "Room invitation is invalid or expired",
                );
            }
            let (challenge, pending) = match app.new_join(name, signer, node) {
                Ok(value) => value,
                Err(error) => return write_error(&mut stream, &mut transport, &error),
            };
            let challenge_msg = Challenge {
                nonce: challenge,
                grant: Some(pending.grant.clone()),
                id: Some(pending.id.clone()),
            };
            write_json(&mut stream, &mut transport, &challenge_msg)?;
            let finish: JoinFinish = read_json(&mut stream, &mut transport)?;
            match app.establish_member(source, finish, challenge) {
                Ok(result) => write_json(&mut stream, &mut transport, &result)?,
                Err(error) => write_error(&mut stream, &mut transport, &error)?,
            }
        }
        Begin::Session { id, auth } => {
            let identity_matches = match source {
                ControlSource::Lan(_) | ControlSource::Rendezvous => true,
                ControlSource::Derp(node) => peer_id(&node) == id,
            };
            if id.len() != 64 || !identity_matches {
                return write_error(
                    &mut stream,
                    &mut transport,
                    "Room control identity is invalid",
                );
            }
            let mut challenge = [0; 32];
            random(&mut challenge)?;
            write_json(
                &mut stream,
                &mut transport,
                &Challenge {
                    nonce: challenge,
                    grant: None,
                    id: Some(id.clone()),
                },
            )?;
            let request: SessionRequest = read_json(&mut stream, &mut transport)?;
            match app.session_call(source, &id, auth, challenge, request) {
                Ok(result) => write_json(&mut stream, &mut transport, &result)?,
                Err(error) => write_error(&mut stream, &mut transport, &error)?,
            }
        }
    }
    Ok(())
}

fn negotiate_control(stream: &mut dyn ControlStream, code: &RoomCode) -> Result<TransportState> {
    let params = NoiseParams::from_str(NOISE_PATTERN)
        .map_err(|_| "Room encryption is unavailable in this build".to_owned())?;
    let mut handshake = Builder::new(params)
        .remote_public_key(&code.noise)
        .map_err(|_| "Invitation contains an invalid pinned host key".to_owned())?
        .build_initiator()
        .map_err(|_| "Could not start the pinned room handshake".to_owned())?;
    let mut first = vec![0; MAX_HANDSHAKE_BYTES];
    let first_len = handshake
        .write_message(&[], &mut first)
        .map_err(|_| "Could not start the pinned room handshake".to_owned())?;
    write_short_frame(stream, &first[..first_len])?;
    let mut reply = vec![0; MAX_HANDSHAKE_BYTES];
    let reply_len = read_short_frame(stream, &mut reply, MAX_HANDSHAKE_BYTES)?;
    let mut scratch = vec![0; MAX_HANDSHAKE_BYTES];
    handshake
        .read_message(&reply[..reply_len], &mut scratch)
        .map_err(|_| {
            "The phone at this address did not have the invited host identity".to_owned()
        })?;
    if !handshake.is_handshake_finished() {
        return Err("Pinned room handshake did not complete".to_owned());
    }
    handshake
        .into_transport_mode()
        .map_err(|_| "Could not enter the encrypted room stream".to_owned())
}

fn client_exchange<T, C, R, F>(
    code: &RoomCode,
    signaling: &mut GuestSignaling,
    request: &T,
    finish: F,
) -> Result<(R, C, &'static str)>
where
    T: Serialize,
    R: for<'de> Deserialize<'de>,
    F: FnOnce(&Challenge) -> Result<(Value, C)>,
{
    let (mut stream, mut transport, path) = signaling.open(code)?;
    write_json(&mut stream, &mut transport, request)?;
    let challenge: Challenge = read_json(&mut stream, &mut transport)?;
    let (finish_value, context) = finish(&challenge)?;
    write_json(&mut stream, &mut transport, &finish_value)?;
    let response: R = read_json(&mut stream, &mut transport)?;
    Ok((response, context, path))
}

fn read_json<T: for<'de> Deserialize<'de>>(
    stream: &mut dyn ControlStream,
    transport: &mut TransportState,
) -> Result<T> {
    let bytes = read_transport(stream, transport)?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| "Room sent malformed JSON".to_owned())?;
    if let Some(error) = value.get("_error").and_then(Value::as_str) {
        return Err(error.to_owned());
    }
    serde_json::from_value(value).map_err(|_| "Room message is missing required fields".to_owned())
}

fn write_json<T: Serialize>(
    stream: &mut dyn ControlStream,
    transport: &mut TransportState,
    value: &T,
) -> Result<()> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| "Could not encode room request".to_owned())?;
    if bytes.len() > MAX_WIRE_BYTES {
        return Err("Room request exceeds the 48 KiB encrypted transport limit".to_owned());
    }
    write_transport(stream, transport, &bytes)
}

fn write_error(
    stream: &mut dyn ControlStream,
    transport: &mut TransportState,
    message: &str,
) -> Result<()> {
    write_json(stream, transport, &json!({"_error": message}))
}

fn write_transport(
    stream: &mut dyn ControlStream,
    transport: &mut TransportState,
    bytes: &[u8],
) -> Result<()> {
    let mut encrypted = vec![0; bytes.len() + 128];
    let len = transport
        .write_message(bytes, &mut encrypted)
        .map_err(|_| "Could not encrypt room data".to_owned())?;
    if len > MAX_WIRE_BYTES + 128 {
        return Err("Encrypted room message exceeds the transport limit".to_owned());
    }
    stream
        .write_all(&(len as u32).to_be_bytes())
        .and_then(|_| stream.write_all(&encrypted[..len]))
        .and_then(|_| stream.flush())
        .map_err(|_| "Room connection closed while sending".to_owned())
}

fn read_transport(
    stream: &mut dyn ControlStream,
    transport: &mut TransportState,
) -> Result<Vec<u8>> {
    let mut length = [0; 4];
    stream
        .read_exact(&mut length)
        .map_err(|_| "Room connection closed while receiving".to_owned())?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_WIRE_BYTES + 128 || length < 16 {
        return Err("Room encrypted frame length is out of bounds".to_owned());
    }
    let mut encrypted = vec![0; length];
    stream
        .read_exact(&mut encrypted)
        .map_err(|_| "Room connection closed while receiving".to_owned())?;
    let mut clear = vec![0; length];
    let clear_len = transport
        .read_message(&encrypted, &mut clear)
        .map_err(|_| "Room encrypted message failed authentication".to_owned())?;
    clear.truncate(clear_len);
    Ok(clear)
}

fn write_short_frame(stream: &mut dyn ControlStream, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_HANDSHAKE_BYTES || bytes.len() > u16::MAX as usize {
        return Err("Room handshake frame length is out of bounds".to_owned());
    }
    stream
        .write_all(&(bytes.len() as u16).to_be_bytes())
        .and_then(|_| stream.write_all(bytes))
        .and_then(|_| stream.flush())
        .map_err(|_| "Room connection closed during handshake".to_owned())
}

fn read_short_frame(
    stream: &mut dyn ControlStream,
    buffer: &mut [u8],
    max: usize,
) -> Result<usize> {
    let mut length = [0; 2];
    stream
        .read_exact(&mut length)
        .map_err(|_| "Room connection closed during handshake".to_owned())?;
    let length = usize::from(u16::from_be_bytes(length));
    if length == 0 || length > max || length > buffer.len() {
        return Err("Room handshake frame length is out of bounds".to_owned());
    }
    stream
        .read_exact(&mut buffer[..length])
        .map_err(|_| "Room connection closed during handshake".to_owned())?;
    Ok(length)
}

pub fn native_control(input: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(input) else {
        return Response::error("Control request must be valid JSON").json();
    };
    if serde_json::to_vec(&value).map_or(true, |bytes| bytes.len() > MAX_WIRE_BYTES) {
        return Response::error("Control request exceeds the 48 KiB limit").json();
    }
    let engine = ENGINE.get_or_init(|| Mutex::new(Engine::default()));
    let mut engine = if value.get("op").and_then(Value::as_str) == Some("media_status") {
        engine.try_lock().ok()
    } else {
        engine.lock().ok()
    };
    match engine.as_mut() {
        Some(engine) => dispatch_value(engine, value),
        None => Response::error("Native room state is busy or unavailable").json(),
    }
}

fn dispatch_value(engine: &mut Engine, value: Value) -> String {
    let result = match value.get("op").and_then(Value::as_str) {
        Some("host") => op_host(engine, &value),
        Some("join") => op_join(engine, &value),
        Some("inspect_invite") => inspect_invite(&value),
        Some("poll") => op_poll(engine),
        Some("signal") => op_signal(engine, &value),
        Some("media_open") => op_media_open(engine, &value),
        Some("media_status") => op_media_status(engine),
        Some("take") => op_take(engine, &value),
        Some("leave") => op_leave(engine),
        _ => Err("Unknown room operation".to_owned()),
    };
    match result {
        Ok(value) => serde_json::to_string(&remove_internal(value))
            .unwrap_or_else(|_| Response::error("Could not encode control response").json()),
        Err(error) => Response::error(error).json(),
    }
}

fn inspect_invite(value: &Value) -> Result<Value> {
    let invite = value
        .get("invite")
        .and_then(Value::as_str)
        .ok_or_else(|| "Invite inspection requires a castroom code".to_owned())?;
    let code = RoomCode::decode(invite)?;
    Ok(json!({
        "ok": true,
        "ip": code.address,
        "prefix": code.prefix,
        "port": code.port,
        "roomId": hex::encode(code.room),
        "hostId": peer_id(&code.host_node),
        "online": code.relay.is_some(),
        "signalingPaths": code.signaling_paths(),
    }))
}

fn tor_directory(value: &Value) -> Option<PathBuf> {
    value.get("_torDirectory").and_then(Value::as_str).map(PathBuf::from)
}

fn op_host(engine: &mut Engine, value: &Value) -> Result<Value> {
    if engine.session.is_some() {
        return Err("Leave the current room before hosting another".to_owned());
    }
    let (ip, prefix, online_settings) = if value.get("online").and_then(Value::as_bool) == Some(true) {
        let url = value
            .get("relay")
            .and_then(Value::as_str)
            .unwrap_or(network::DEFAULT_DERP);
        let nostr = value
            .get("nostr")
            .and_then(Value::as_str)
            .unwrap_or(network::DEFAULT_NOSTR);
        (
            Ipv4Addr::UNSPECIFIED,
            0,
            Some(OnlineSettings {
                relay: network::derp_url(url)?.to_string(),
                nostr: network::nostr_url(nostr)?.to_string(),
                tor_dir: tor_directory(value),
            }),
        )
    } else {
        let ip = value
            .get("ip")
            .and_then(Value::as_str)
            .ok_or_else(|| "Host requires a private Wi-Fi or hotspot IPv4 address".to_owned())?
            .parse::<Ipv4Addr>()
            .map_err(|_| "Host IP must be a valid IPv4 address".to_owned())?;
        let prefix = value
            .get("prefix")
            .and_then(Value::as_u64)
            .and_then(|prefix| u8::try_from(prefix).ok())
            .ok_or_else(|| {
                "Host requires the interface's IPv4 prefix (for example 24)".to_owned()
            })?;
        (ip, prefix, None)
    };
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .map(clean_name)
        .unwrap_or_else(|| "Host".to_owned());
    let mut wireguard = [0; 32];
    random(&mut wireguard)?;
    let (app, listener, tor) =
        HostApp::start(ip, prefix, name, wireguard_public(wireguard), online_settings)?;
    let media_socket = app
        .udp
        .try_clone()
        .map_err(|_| "Could not start the host WireGuard socket".to_owned())?;
    let media_relay = SharedMediaRelay::default();
    let media = MediaPlane::new(media_socket, wireguard, media_relay.clone())?;
    let stop = Arc::new(AtomicBool::new(false));
    let server_app = app.clone();
    let server_stop = stop.clone();
    let server = thread::Builder::new()
        .name("castcorder-room-host".to_owned())
        .spawn(move || {
            if let Some(listener) = listener {
                serve_host(server_app, server_stop, || {
                    let (stream, remote) = listener.accept().ok()?;
                    let IpAddr::V4(ip) = remote.ip() else {
                        return None;
                    };
                    configure_tcp(&stream).ok()?;
                    Some((
                        Box::new(stream) as Box<dyn ControlStream>,
                        ControlSource::Lan(ip),
                    ))
                });
            } else {
                let code = server_app.code.clone();
                let mut signaling = HostSignaling::new(wireguard, tor, media_relay);
                serve_host(server_app, server_stop, || signaling.accept(&code));
            }
        })
        .map_err(|_| "Could not start the room coordinator".to_owned())?;
    let host_handle = HostHandle {
        app: app.clone(),
        media,
        stop,
        server: Some(server),
    };
    engine.session = Some(Session::Host(host_handle));
    let value = op_poll(engine)?;
    Ok(with_invite(value, &app.code_text))
}

fn op_join(engine: &mut Engine, value: &Value) -> Result<Value> {
    if engine.session.is_some() {
        return Err("Leave the current room before joining another".to_owned());
    }
    let code_text = value
        .get("invite")
        .and_then(Value::as_str)
        .ok_or_else(|| "Join requires a castroom invitation code".to_owned())?;
    let code = RoomCode::decode(code_text)?;
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .map(clean_name)
        .unwrap_or_else(|| "Guest".to_owned());
    validate_name(&name)?;
    let mut signer = [0; 32];
    let mut wireguard = [0; 32];
    random(&mut signer)?;
    random(&mut wireguard)?;
    let node = wireguard_public(wireguard);
    let signer_public = public(&signer);
    let (udp, local) = if let Some(url) = &code.relay {
        network::internet_socket(url)?
    } else {
        let probe = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
            .map_err(|_| "Could not select the room's local interface".to_owned())?;
        probe
            .connect(SocketAddrV4::new(code.address, code.port))
            .map_err(|_| "Could not select the room's local interface".to_owned())?;
        let local_ip = *local_udp_v4(&probe)?.ip();
        if !code.lan()?.contains(local_ip) {
            return Err(
                "This phone's selected network interface does not match the invited room subnet"
                    .to_owned(),
            );
        }
        let socket = UdpSocket::bind(SocketAddrV4::new(local_ip, 0))
            .map_err(|_| "Could not bind the room's WireGuard socket".to_owned())?;
        let endpoint = local_udp_v4(&socket)?;
        (socket, endpoint)
    };
    let mut signaling = GuestSignaling::new(wireguard, tor_directory(value));
    let begin = Begin::Join {
        room: code.room,
        admission: code.admission,
        name: name.clone(),
        signer: signer_public,
        node,
    };
    let expected_id = peer_id(&node);
    let (mut response, (signed_grant, announce), path): (Value, (Vec<u8>, Vec<u8>), _) =
        client_exchange(&code, &mut signaling, &begin, |challenge| {
            if challenge.id.as_deref() != Some(expected_id.as_str()) {
                return Err(
                    "Host join challenge did not match this phone's peer identity".to_owned(),
                );
            }
            let signed_grant = challenge
                .grant
                .clone()
                .ok_or_else(|| "Host omitted the signed room invitation".to_owned())?;
            let grant = Invite::verify(&signed_grant, &code.host)
                .map_err(|_| "Host returned an invalid signed room invitation".to_owned())?;
            if grant.room != code.room
                || grant.signer != signer_public
                || grant.node != node
                || grant.host != code.host
                || grant.scope != code.scope()?
            {
                return Err(
                    "Host invitation did not match the pinned room or phone identity".to_owned(),
                );
            }
            let announce = make_announce(&code, challenge.nonce, local, &signer)?;
            let finish = serde_json::to_value(JoinFinish {
                invite: signed_grant.clone(),
                announce: announce.clone(),
            })
            .map_err(|_| "Could not encode the signed join announcement".to_owned())?;
            Ok((finish, (signed_grant, announce)))
        })?;
    let auth: Key = parse_key(
        response.get("_auth"),
        "Host response is missing the room credential",
    )?;
    let routes = validate_server_response(&response, &code, &signed_grant, &announce)?;
    let media = MediaPlane::new(udp, wireguard, signaling.media_relay())?;
    media.update_routes(routes, unix_time()?)?;
    let id = peer_id(&node);
    engine.session = Some(Session::Guest(GuestHandle {
        code: code.clone(),
        id: id.clone(),
        signer,
        grant: signed_grant,
        auth,
        udp_endpoint: local,
        media,
        signaling,
    }));
    response["signaling"] = json!(path);
    Ok(remove_internal(response))
}

fn op_poll(engine: &mut Engine) -> Result<Value> {
    match engine.session.as_mut() {
        Some(Session::Host(host)) => {
            let (snapshot, routes) = host.app.host_poll()?;
            host.media.update_routes(routes, unix_time()?)?;
            Ok(snapshot)
        }
        Some(Session::Guest(guest)) => guest_call(guest, "poll", None),
        None => Err("Host or join a room before polling".to_owned()),
    }
}

fn op_media_open(engine: &Engine, value: &Value) -> Result<Value> {
    let peer = value
        .get("peer")
        .and_then(Value::as_str)
        .ok_or_else(|| "Media endpoint requires a room peer ID".to_owned())?;
    let session = engine
        .session
        .as_ref()
        .ok_or_else(|| "Host or join a room before opening media".to_owned())?;
    let address = session.media().open(peer)?;
    Ok(json!({"ok": true, "ip": address.ip(), "port": address.port()}))
}

fn op_media_status(engine: &Engine) -> Result<Value> {
    let session = engine
        .session
        .as_ref()
        .ok_or_else(|| "Host or join a room before checking media".to_owned())?;
    let mapped = match session {
        Session::Host(host) => host.app.code.relay.as_ref().map(|_| host.app.udp_endpoint),
        Session::Guest(guest) => guest.code.relay.as_ref().map(|_| guest.udp_endpoint),
    };
    session.media().stats(unix_time()?, mapped)
}

fn op_signal(engine: &mut Engine, value: &Value) -> Result<Value> {
    let to = value
        .get("to")
        .and_then(Value::as_str)
        .ok_or_else(|| "Signal requires the recipient peer id in to".to_owned())?
        .to_owned();
    let message = value
        .get("message")
        .cloned()
        .ok_or_else(|| "Signal requires a message field".to_owned())?;
    if serde_json::to_vec(&message).map_or(true, |bytes| bytes.len() > MAX_SIGNAL_BYTES) {
        return Err("Signaling message exceeds the 32 KiB room limit".to_owned());
    }
    match engine.session.as_mut() {
        Some(Session::Host(host)) => host.app.host_signal(to, message),
        Some(Session::Guest(guest)) => guest_call(guest, "signal", Some((to, message))),
        None => Err("Host or join a room before sending signaling".to_owned()),
    }
}

fn op_take(engine: &mut Engine, value: &Value) -> Result<Value> {
    let state = value
        .get("state")
        .and_then(Value::as_str)
        .ok_or_else(|| "Take requires state start or stop".to_owned())?;
    match engine.session.as_mut() {
        Some(Session::Host(host)) => host.app.host_take(state),
        Some(Session::Guest(guest)) => {
            guest_call(guest, "take", Some((String::new(), json!(state))))
        }
        None => Err("Host or join a room before controlling the take".to_owned()),
    }
}

fn op_leave(engine: &mut Engine) -> Result<Value> {
    let Some(session) = engine.session.take() else {
        return Err("There is no active room to leave".to_owned());
    };
    match session {
        Session::Host(host) => {
            let (response, _) = host.app.host_poll()?;
            drop(host);
            Ok(response)
        }
        Session::Guest(mut guest) => {
            let _ = guest_call(&mut guest, "leave", None);
            Ok(json!({
                "ok": true,
                "id": guest.id,
                "hostId": peer_id(&guest.code.host_node),
                "roomId": hex::encode(guest.code.room),
                "peers": [],
                "signals": [],
                "take": null
            }))
        }
    }
}

fn with_invite(mut value: Value, invite: &str) -> Value {
    value["invite"] = json!(invite);
    value
}

fn guest_call(
    guest: &mut GuestHandle,
    op: &str,
    payload: Option<(String, Value)>,
) -> Result<Value> {
    let local = guest.udp_endpoint;
    let begin = Begin::Session {
        id: guest.id.clone(),
        auth: guest.auth,
    };
    let (mut response, announce, path): (Value, _, _) =
        client_exchange(&guest.code, &mut guest.signaling, &begin, |challenge| {
            if challenge.id.as_deref() != Some(guest.id.as_str()) {
                return Err("Host challenge did not match this phone's peer identity".to_owned());
            }
            let announce = make_announce(&guest.code, challenge.nonce, local, &guest.signer)?;
            let request = match op {
                "poll" => SessionRequest::Poll {
                    invite: guest.grant.clone(),
                    announce: announce.clone(),
                },
                "signal" => {
                    let (to, message) = payload
                        .clone()
                        .ok_or_else(|| "Signal request is incomplete".to_owned())?;
                    SessionRequest::Signal {
                        invite: guest.grant.clone(),
                        announce: announce.clone(),
                        to,
                        message,
                    }
                }
                "take" => {
                    let (_, state) = payload
                        .clone()
                        .ok_or_else(|| "Take request is incomplete".to_owned())?;
                    let state = state
                        .as_str()
                        .ok_or_else(|| "Take state must be start or stop".to_owned())?;
                    SessionRequest::Take {
                        invite: guest.grant.clone(),
                        announce: announce.clone(),
                        state: state.to_owned(),
                    }
                }
                "leave" => SessionRequest::Leave {
                    invite: guest.grant.clone(),
                    announce: announce.clone(),
                },
                _ => return Err("Unsupported guest operation".to_owned()),
            };
            let request = serde_json::to_value(request)
                .map_err(|_| "Could not encode guest operation".to_owned())?;
            Ok((request, announce))
        })?;
    let routes = validate_server_response(&response, &guest.code, &guest.grant, &announce)?;
    guest.media.update_routes(routes, unix_time()?)?;
    response["signaling"] = json!(path);
    Ok(remove_internal(response))
}

fn make_announce(
    code: &RoomCode,
    nonce: Key,
    local: SocketAddrV4,
    signer: &Key,
) -> Result<Vec<u8>> {
    let announce = Announce {
        room: code.room,
        nonce,
        paths: control_proto::punch::Paths {
            v6: None,
            v4: Some(local),
        },
        expires: unix_time()?.saturating_add(PRESENCE_AGE),
    };
    announce
        .sign(signer)
        .map_err(|_| "Could not sign the phone's room announcement".to_owned())
}

fn validate_server_response(
    value: &Value,
    code: &RoomCode,
    signed_grant: &[u8],
    signed_announce: &[u8],
) -> Result<Vec<DirectRoute>> {
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Room rejected the request")
            .to_owned());
    }
    let room_id = value
        .get("roomId")
        .and_then(Value::as_str)
        .ok_or_else(|| "Host response omitted the room identity".to_owned())?;
    if room_id != hex::encode(code.room) {
        return Err("Host response belongs to a different room".to_owned());
    }
    let expected_host_id = peer_id(&code.host_node);
    if value.get("hostId").and_then(Value::as_str) != Some(expected_host_id.as_str()) {
        return Err("Host response did not match the pinned host peer ID".to_owned());
    }
    let roster: Vec<u8> = serde_json::from_value(
        value
            .get("_roster")
            .cloned()
            .ok_or_else(|| "Host response omitted the signed room roster".to_owned())?,
    )
    .map_err(|_| "Host response contains an invalid room roster".to_owned())?;
    let signed_invite = Invite::verify(signed_grant, &code.host)
        .map_err(|_| "Host's room invitation signature is invalid".to_owned())?;
    let expected_id = peer_id(&signed_invite.node);
    if value.get("id").and_then(Value::as_str) != Some(expected_id.as_str()) {
        return Err("Host response did not match this room member ID".to_owned());
    }
    let announce = Announce::verify(signed_announce, &signed_invite.signer)
        .map_err(|_| "Phone's signed room announcement is invalid".to_owned())?;
    let routes = Roster::direct_routes(&roster, &code.host, signed_grant, &announce, unix_time()?)
        .map_err(|_| "Host's signed room roster is invalid or expired".to_owned())?;
    if !routes
        .iter()
        .any(|route| route.peer_node() == code.host_node)
    {
        return Err("Pinned host is missing from its signed room roster".to_owned());
    }
    let ids: Vec<String> = value
        .get("peers")
        .and_then(Value::as_array)
        .ok_or_else(|| "Host response omitted the room peer list".to_owned())?
        .iter()
        .filter_map(|peer| {
            peer.get("id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .collect();
    if !ids.contains(&peer_id(&signed_invite.node)) {
        return Err("Host response omitted this phone from the room peer list".to_owned());
    }
    Ok(routes)
}

fn remove_internal(mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.remove("_auth");
        object.remove("_roster");
    }
    value
}

fn parse_key(value: Option<&Value>, error: &str) -> Result<Key> {
    let bytes: Vec<u8> = serde_json::from_value(value.cloned().ok_or_else(|| error.to_owned())?)
        .map_err(|_| error.to_owned())?;
    bytes.try_into().map_err(|_| error.to_owned())
}

fn validate_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.len() > MAX_NAME_BYTES || name.chars().any(char::is_control) {
        return Err("Name must contain 1 to 64 printable UTF-8 bytes".to_owned());
    }
    Ok(())
}

fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|character| !character.is_control())
        .take(MAX_NAME_BYTES)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn subnet(ip: Ipv4Addr, prefix: u8) -> Result<(Ipv4Addr, u32)> {
    if !(8..=30).contains(&prefix) {
        return Err("Private room prefix must be between /8 and /30".to_owned());
    }
    let mask = u32::MAX << (32 - prefix);
    let network = Ipv4Addr::from(u32::from(ip) & mask);
    let scope = LanScope::new(network, prefix).map_err(|_| {
        "Selected address and prefix do not describe a private IPv4 subnet".to_owned()
    })?;
    if !scope.contains(ip) {
        return Err("Selected host address is a network or broadcast address".to_owned());
    }
    Ok((network, mask))
}

fn socket_v4(address: SocketAddr) -> Result<SocketAddrV4> {
    match address {
        SocketAddr::V4(address) if address.port() >= 1024 => Ok(address),
        _ => Err("Room requires a private IPv4 UDP endpoint on this interface".to_owned()),
    }
}

fn local_udp_v4(socket: &UdpSocket) -> Result<SocketAddrV4> {
    let address = socket
        .local_addr()
        .map_err(|_| "Could not read this phone's UDP peer endpoint".to_owned())?;
    socket_v4(address)
}

fn peer_id(node: &Key) -> String {
    hex::encode(node)
}

fn wireguard_public(secret: Key) -> Key {
    x25519_dalek::x25519(secret, x25519_dalek::X25519_BASEPOINT_BYTES)
}

fn random(bytes: &mut [u8]) -> Result<()> {
    getrandom::fill(bytes).map_err(|_| "System secure randomness is unavailable".to_owned())
}

fn unix_time() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| "System clock is before the Unix epoch".to_owned())
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_bayfitt_castcorder_MainActivity_nativeControl(
    mut env: jni::JNIEnv,
    _activity: jni::objects::JObject,
    input: jni::objects::JString,
) -> jni::sys::jstring {
    let response = match env.get_string(&input) {
        Ok(input) => native_control(&input.to_string_lossy()),
        Err(_) => Response::error("Control request must be a Java string").json(),
    };
    env.new_string(response)
        .map(|value| value.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitation_code_round_trips_and_rejects_corruption() {
        let code = RoomCode {
            version: 3,
            address: Ipv4Addr::new(192, 168, 7, 4),
            port: 54000,
            network: Ipv4Addr::new(192, 168, 7, 0),
            prefix: 24,
            relay: None,
            room: [1; 32],
            host: public(&[2; 32]),
            noise: [3; 32],
            host_node: wireguard_public([5; 32]),
            admission: [4; 32],
            expires: unix_time().unwrap() + 60,
            signed_claim: Vec::new(),
            fallbacks: FallbackRoutes::default(),
            signed_fallbacks: Vec::new(),
        };
        let mut code = code;
        code.sign(&[2; 32]).unwrap();
        let encoded = code.encode().unwrap();
        let decoded = RoomCode::decode(&encoded).unwrap();
        assert_eq!(decoded.room, code.room);
        let inspected = inspect_invite(&json!({"invite": encoded.clone()})).unwrap();
        assert_eq!(inspected["ip"], "192.168.7.4");
        assert_eq!(inspected["prefix"], 24);
        assert_eq!(inspected["port"], 54000);
        assert_eq!(inspected["hostId"], peer_id(&code.host_node));
        assert!(RoomCode::decode(&encoded.replace(INVITE_PREFIX, "castroom-v9-")).is_err());
        let corrupt = format!("{encoded}x");
        assert!(RoomCode::decode(&corrupt).is_err());
    }

    #[test]
    fn internet_invitation_pins_fallbacks_to_its_room() {
        let seed = [2; 32];
        let mut code = RoomCode {
            version: 3,
            address: Ipv4Addr::UNSPECIFIED,
            port: 0,
            network: Ipv4Addr::UNSPECIFIED,
            prefix: 0,
            relay: Some(network::DEFAULT_DERP.to_owned()),
            room: [1; 32],
            host: public(&seed),
            noise: [3; 32],
            host_node: wireguard_public([5; 32]),
            admission: [4; 32],
            expires: unix_time().unwrap() + 60,
            signed_claim: Vec::new(),
            fallbacks: FallbackRoutes {
                nostr: Some(network::DEFAULT_NOSTR.to_owned()),
                onion: Some(format!("{}.onion", "a".repeat(56))),
            },
            signed_fallbacks: Vec::new(),
        };
        code.sign(&seed).unwrap();
        let text = code.encode().unwrap();
        assert!(text.starts_with(ROUTED_INVITE_PREFIX));
        let decoded = RoomCode::decode(&text).unwrap();
        assert_eq!(decoded.fallbacks, code.fallbacks);

        let signed_fallbacks = code.signed_fallbacks.clone();
        code.room = [7; 32];
        code.sign(&seed).unwrap();
        let wrong_room = RoutedRoomCode { code, signed_fallbacks };
        let bytes = postcard::to_allocvec(&wrong_room).unwrap();
        let text = format!("{ROUTED_INVITE_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
        assert!(RoomCode::decode(&text).is_err());
    }

    #[test]
    fn host_subnet_is_private_and_contains_no_network_or_broadcast_address() {
        assert!(subnet(Ipv4Addr::new(192, 168, 7, 6), 24).is_ok());
        assert!(subnet(Ipv4Addr::new(192, 168, 7, 0), 24).is_err());
        assert!(subnet(Ipv4Addr::new(8, 8, 8, 8), 24).is_err());
        assert!(subnet(Ipv4Addr::new(192, 168, 7, 6), 31).is_err());
    }

    #[test]
    fn names_and_signal_payloads_have_explicit_bounds() {
        assert!(validate_name("🍊Ben").is_ok());
        assert!(validate_name(&"a".repeat(MAX_NAME_BYTES + 1)).is_err());
        assert!(validate_name("  ").is_err());
        let too_large = Value::String("x".repeat(MAX_SIGNAL_BYTES + 1));
        assert!(serde_json::to_vec(&too_large).unwrap().len() > MAX_SIGNAL_BYTES);
    }

    #[test]
    fn stop_preserves_the_active_take_identifier() {
        let mut state = RoomState {
            directory: Directory::default(),
            members: BTreeMap::new(),
            pending: HashMap::new(),
            signals: HashMap::new(),
            take: None,
            take_sequence: 0,
        };
        let room = [7; 32];
        update_take(&mut state, room, "start").unwrap();
        let started = state.take.clone().unwrap();
        update_take(&mut state, room, "stop").unwrap();
        let stopped = state.take.clone().unwrap();
        assert_eq!(started.id, stopped.id);
        assert_eq!(started.state, "start");
        assert_eq!(stopped.state, "stop");
        assert_eq!(state.take_sequence, 1);
    }

    #[test]
    fn native_json_errors_are_actionable() {
        assert!(native_control("not json").contains("valid JSON"));
        assert!(native_control("{\"op\":\"host\"}").contains("private Wi-Fi"));
    }
}
