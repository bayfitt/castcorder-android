//! Per-peer WebRTC UDP proxies carried inside the signed room WireGuard mesh.
//!
//! Each peer gets a local UDP socket on the device interface. The browser
//! sends ICE and media datagrams to that socket; this module wraps them in a
//! small IPv4/UDP packet and sends it through `RoomLink`.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use control_proto::{room::DirectRoute, Key};
use serde_json::{json, Value};
use wg_link::{room::RoomLink, Action, Datagram};

const IPV4_HEADER_LEN: usize = 20;
const UDP_HEADER_LEN: usize = 8;
const WIREGUARD_OVERHEAD: usize = 32;
const MAX_MEDIA_DATAGRAM: usize = 65_507 - IPV4_HEADER_LEN - UDP_HEADER_LEN - WIREGUARD_OVERHEAD;
const MEDIA_UDP_PORT: u16 = 0xca57;
const STUN_COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
const PATH_TICK: &[u8; 8] = b"CCPATH01";
const HANDSHAKE_RETRY: Duration = Duration::from_secs(2);
const PATH_TICK_INTERVAL: Duration = Duration::from_secs(1);
const MAX_PATH_TICKS: u8 = 8;
const IDLE_POLL: Duration = Duration::from_millis(3);
const MAX_DRAIN_PER_SOCKET: usize = 64;

type Result<T> = std::result::Result<T, String>;

pub(crate) struct MediaPlane {
    state: Arc<Mutex<PlaneState>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

struct PlaneState {
    device_ip: Ipv4Addr,
    device_port: u16,
    secret: Key,
    room: Option<Key>,
    local_node: Option<Key>,
    peers: BTreeMap<String, PeerState>,
}

struct PeerState {
    local_ip: Ipv4Addr,
    peer_ip: Ipv4Addr,
    expires: u64,
    established: bool,
    initiator: bool,
    last_handshake: Option<Instant>,
    last_path_tick: Option<Instant>,
    path_ticks_sent: u8,
    path_ticks_received: u8,
    link: RoomLink,
    proxy: Option<Proxy>,
    sent: u64,
    received: u64,
}

struct Proxy {
    socket: UdpSocket,
    address: SocketAddrV4,
    browser: Option<SocketAddr>,
}

struct PreparedRoute {
    id: String,
    route: DirectRoute,
    link: RoomLink,
}

impl MediaPlane {
    pub(crate) fn new(udp: UdpSocket, secret: Key) -> Result<Self> {
        let local = udp
            .local_addr()
            .map_err(|_| "Could not inspect the room UDP socket".to_owned())?;
        let SocketAddr::V4(local) = local else {
            return Err("The room media path requires IPv4".to_owned());
        };
        if local.ip().is_unspecified() || !device_bind_ip(*local.ip()) || local.port() < 1024 {
            return Err(
                "The room UDP socket must use this device's app-local IPv4 address".to_owned(),
            );
        }
        if secret == [0; 32] {
            return Err("The room WireGuard identity is invalid".to_owned());
        }
        udp.set_nonblocking(true)
            .map_err(|_| "Could not prepare the room UDP socket".to_owned())?;

        let state = Arc::new(Mutex::new(PlaneState {
            device_ip: *local.ip(),
            device_port: local.port(),
            secret,
            room: None,
            local_node: None,
            peers: BTreeMap::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_state = Arc::clone(&state);
        let worker_stop = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("castcorder-media-plane".to_owned())
            .spawn(move || run_worker(udp, worker_state, worker_stop))
            .map_err(|_| "Could not start the direct media worker".to_owned())?;

        Ok(Self {
            state,
            stop,
            worker: Some(worker),
        })
    }

    pub(crate) fn update_routes(&self, routes: Vec<DirectRoute>, now: u64) -> Result<()> {
        let secret = {
            let state = self
                .state
                .lock()
                .map_err(|_| "The direct media plane is unavailable".to_owned())?;
            state.secret
        };

        let (room, local_node, prepared) = prepare_routes(routes, secret, now)?;

        let mut state = self
            .state
            .lock()
            .map_err(|_| "The direct media plane is unavailable".to_owned())?;
        let same_room =
            room.is_none_or(|room| state.room == Some(room) && state.local_node == local_node);
        let mut previous = if same_room {
            std::mem::take(&mut state.peers)
        } else {
            BTreeMap::new()
        };
        for peer in previous.values_mut() {
            keep_established(peer, now);
        }
        let mut updated = BTreeMap::new();
        for PreparedRoute {
            id,
            route,
            link: fresh_link,
        } in prepared
        {
            let peer_node = route.peer_node();
            let mut peer = if let Some(mut old) = previous.remove(&id) {
                if old.link.renew(route, now).is_ok() {
                    old.expires = old.expires.max(route.expires());
                    old
                } else {
                    old.local_ip = route.local();
                    old.peer_ip = route.peer();
                    old.expires = route.expires();
                    old.established = false;
                    old.initiator = route.local_node() < peer_node;
                    old.last_handshake = None;
                    old.last_path_tick = None;
                    old.path_ticks_sent = 0;
                    old.path_ticks_received = 0;
                    old.link = fresh_link;
                    old
                }
            } else {
                PeerState {
                    local_ip: route.local(),
                    peer_ip: route.peer(),
                    expires: route.expires(),
                    established: false,
                    initiator: route.local_node() < peer_node,
                    last_handshake: None,
                    last_path_tick: None,
                    path_ticks_sent: 0,
                    path_ticks_received: 0,
                    link: fresh_link,
                    proxy: None,
                    sent: 0,
                    received: 0,
                }
            };
            // A valid renewal preserves the tunnel and proxy; a changed route
            // keeps the proxy for the same peer while replacing its link.
            peer.local_ip = route.local();
            peer.peer_ip = route.peer();
            updated.insert(id, peer);
        }
        for (id, peer) in previous {
            if peer.established || (peer.proxy.is_some() && peer.expires > now) {
                updated.insert(id, peer);
            }
        }
        state.peers = updated;
        if room.is_some() {
            state.room = room;
            state.local_node = local_node;
        }
        Ok(())
    }

    pub(crate) fn open(&self, peer_id: &str) -> Result<SocketAddrV4> {
        let now = super::unix_time()?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "The direct media plane is unavailable".to_owned())?;
        let local_ip = state.device_ip;
        let peer = state
            .peers
            .get_mut(peer_id)
            .ok_or_else(|| "No signed direct route exists for this room peer".to_owned())?;
        keep_established(peer, now);
        if peer.expires <= now {
            return Err("The signed direct route has expired".to_owned());
        }
        if let Some(proxy) = &peer.proxy {
            return Ok(proxy.address);
        }

        let socket = UdpSocket::bind(SocketAddrV4::new(local_ip, 0))
            .map_err(|_| "Could not bind a local media proxy for this room peer".to_owned())?;
        socket
            .set_nonblocking(true)
            .map_err(|_| "Could not prepare the local media proxy".to_owned())?;
        let address = match socket
            .local_addr()
            .map_err(|_| "Could not inspect the local media proxy".to_owned())?
        {
            SocketAddr::V4(address) if *address.ip() == local_ip && address.port() >= 1024 => {
                address
            }
            _ => {
                return Err("The local media proxy did not bind to the device interface".to_owned())
            }
        };
        peer.proxy = Some(Proxy {
            socket,
            address,
            browser: None,
        });
        Ok(address)
    }

    pub(crate) fn stats(&self, now: u64, mapped: Option<SocketAddrV4>) -> Result<Value> {
        let state = self
            .state
            .lock()
            .map_err(|_| "The direct media plane is unavailable".to_owned())?;
        let mapping = mapped.map(|endpoint| json!({
            "addressTranslated": endpoint.ip() != &state.device_ip,
            "portTranslated": endpoint.port() != state.device_port,
        }));
        let links: Vec<_> = state.peers.iter().map(|(id, peer)| {
            let remote = peer.link.endpoint();
            json!({
                "peer": id,
                "ready": peer.link.ready(now),
                "punchSent": peer.path_ticks_sent,
                "punchReceived": peer.path_ticks_received,
                "sent": peer.sent,
                "received": peer.received,
                "differentPublicAddress": mapped.map(|endpoint| IpAddr::V4(*endpoint.ip()) != remote.ip()),
            })
        }).collect();
        Ok(json!({
            "ok": true,
            "transport": "wireguard",
            "relay": false,
            "stunMapping": mapping,
            "links": links,
        }))
    }
}

impl Drop for MediaPlane {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run_worker(udp: UdpSocket, state: Arc<Mutex<PlaneState>>, stop: Arc<AtomicBool>) {
    let mut wire_buffer = vec![0; u16::MAX as usize];
    let mut media_buffer = vec![0; u16::MAX as usize];
    while !stop.load(Ordering::Acquire) {
        let mut worked = false;
        for _ in 0..MAX_DRAIN_PER_SOCKET {
            match udp.recv_from(&mut wire_buffer) {
                Ok((length, from)) => {
                    worked = true;
                    if let Ok(mut state) = state.lock() {
                        receive_wire(&udp, &mut state, from, &wire_buffer[..length]);
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        if let Ok(now) = super::unix_time() {
            if let Ok(mut state) = state.lock() {
                let PlaneState {
                    device_ip, peers, ..
                } = &mut *state;
                for peer in peers.values_mut() {
                    worked |= receive_browser(&udp, *device_ip, peer, &mut media_buffer, now);
                }
                for peer in peers.values_mut() {
                    service_peer(&udp, peer, now);
                }
            }
        }
        if !worked {
            thread::sleep(IDLE_POLL);
        }
    }
}

fn prepare_routes(
    routes: Vec<DirectRoute>,
    secret: Key,
    now: u64,
) -> Result<(Option<Key>, Option<Key>, Vec<PreparedRoute>)> {
    // DirectRoute values come from the verified room roster. Keep one IPv4
    // path per peer; its endpoint is a signed LAN or allowed public address.
    // `local()` and `peer()` are the signed 100.64.1.x room addresses.
    let mut selected = BTreeMap::<String, DirectRoute>::new();
    for route in routes {
        let SocketAddr::V4(endpoint) = route.endpoint() else {
            continue;
        };
        if endpoint.port() < 1024
            || endpoint.ip().is_unspecified()
            || !(endpoint.ip().is_private() || control_proto::punch::permitted(route.endpoint()))
        {
            return Err("The signed room endpoint is not allowed for direct UDP".to_owned());
        }

        let id = super::peer_id(&route.peer_node());
        if let Some(existing) = selected.get_mut(&id) {
            if existing.room() != route.room()
                || existing.local() != route.local()
                || existing.local_node() != route.local_node()
                || existing.peer() != route.peer()
                || existing.endpoint() != route.endpoint()
            {
                return Err("The signed room roster has conflicting routes for one peer".to_owned());
            }
            if route.expires() > existing.expires() {
                *existing = route;
            }
        } else {
            selected.insert(id, route);
        }
    }

    let mut endpoints = BTreeSet::new();
    let mut room = None;
    let mut local_node = None;
    let mut prepared = Vec::with_capacity(selected.len());
    for (id, route) in selected {
        if room.is_some_and(|expected| expected != route.room())
            || local_node.is_some_and(|expected| expected != route.local_node())
        {
            return Err("The signed routes do not belong to one room identity".to_owned());
        }
        room = Some(route.room());
        local_node = Some(route.local_node());
        if !endpoints.insert(route.endpoint()) {
            return Err(
                "The signed room roster assigns one UDP endpoint to multiple peers".to_owned(),
            );
        }
        let link = RoomLink::new(route, secret, now).map_err(|_| {
            "The signed room route does not match this WireGuard identity".to_owned()
        })?;
        prepared.push(PreparedRoute { id, route, link });
    }
    Ok((room, local_node, prepared))
}

fn receive_wire(udp: &UdpSocket, state: &mut PlaneState, from: SocketAddr, bytes: &[u8]) {
    let Some(peer) = state
        .peers
        .values_mut()
        .find(|peer| peer.link.endpoint() == from)
    else {
        return;
    };
    if bytes == PATH_TICK {
        peer.path_ticks_received = peer.path_ticks_received.saturating_add(1);
        return;
    }
    let Ok(now) = super::unix_time() else {
        return;
    };
    let result = peer.link.receive_datagram(from, bytes, now);
    keep_established(peer, now);
    match result {
        Ok(Action::SendToNetwork(datagram)) => {
            let _ = send_datagram(udp, &datagram);
        }
        Ok(Action::DeliverIpv4(packet)) => {
            let Some(payload) = parse_media_packet(&packet, peer.peer_ip, peer.local_ip) else {
                return;
            };
            let Some(proxy) = peer.proxy.as_ref() else {
                return;
            };
            let Some(browser) = proxy.browser else {
                return;
            };
            if proxy
                .socket
                .send_to(payload, browser)
                .is_ok_and(|sent| sent == payload.len())
            {
                peer.received = peer.received.saturating_add(1);
            }
        }
        Ok(Action::Done) | Err(_) => {}
    }
}

fn receive_browser(
    udp: &UdpSocket,
    device_ip: Ipv4Addr,
    peer: &mut PeerState,
    buffer: &mut [u8],
    now: u64,
) -> bool {
    let Some(proxy) = peer.proxy.as_mut() else {
        return false;
    };
    let mut worked = false;
    for _ in 0..MAX_DRAIN_PER_SOCKET {
        let (length, from) = match proxy.socket.recv_from(buffer) {
            Ok(packet) => packet,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(_) => break,
        };
        worked = true;
        if length == 0
            || length > MAX_MEDIA_DATAGRAM
            || from.ip() != IpAddr::V4(device_ip)
            || proxy.address.ip() != &device_ip
        {
            continue;
        }
        match proxy.browser {
            None if valid_stun(&buffer[..length]) => proxy.browser = Some(from),
            Some(existing) if existing == from => {}
            Some(_) if valid_stun(&buffer[..length]) => proxy.browser = Some(from),
            _ => continue,
        }
        if !peer.link.ready(now) {
            continue;
        }
        let packet = match make_media_packet(peer.local_ip, peer.peer_ip, &buffer[..length]) {
            Ok(packet) => packet,
            Err(_) => continue,
        };
        let Ok(datagram) = peer.link.send_ipv4(&packet, now) else {
            continue;
        };
        if send_datagram(udp, &datagram) {
            peer.sent = peer.sent.saturating_add(1);
        }
    }
    worked
}

fn service_peer(udp: &UdpSocket, peer: &mut PeerState, now: u64) {
    if let Ok(Some(datagram)) = peer.link.service_timers(now) {
        let _ = send_datagram(udp, &datagram);
    }
    if peer.expires > now
        && !peer.link.ready(now)
        && peer.path_ticks_sent < MAX_PATH_TICKS
        && peer
            .last_path_tick
            .is_none_or(|sent| sent.elapsed() >= PATH_TICK_INTERVAL)
    {
        if udp.send_to(PATH_TICK, peer.link.endpoint()).is_ok() {
            peer.path_ticks_sent = peer.path_ticks_sent.saturating_add(1);
        }
        peer.last_path_tick = Some(Instant::now());
    }
    if peer.expires > now
        && peer.initiator
        && peer.path_ticks_sent > 0
        && !peer.link.ready(now)
        && peer
            .last_handshake
            .is_none_or(|started| started.elapsed() >= HANDSHAKE_RETRY)
    {
        if let Ok(datagram) = peer.link.begin_handshake(now) {
            let _ = send_datagram(udp, &datagram);
        }
        peer.last_handshake = Some(Instant::now());
    }
    keep_established(peer, now);
}

fn keep_established(peer: &mut PeerState, now: u64) {
    if !peer.established && peer.link.ready(now) && peer.link.keep_established(now).is_ok() {
        peer.established = true;
        peer.expires = u64::MAX;
    }
}

fn send_datagram(udp: &UdpSocket, datagram: &Datagram) -> bool {
    udp.send_to(&datagram.bytes, datagram.endpoint)
        .is_ok_and(|sent| sent == datagram.bytes.len())
}

fn make_media_packet(source: Ipv4Addr, destination: Ipv4Addr, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.is_empty() || payload.len() > MAX_MEDIA_DATAGRAM {
        return Err("The media datagram is outside the supported size".to_owned());
    }
    let udp_len = UDP_HEADER_LEN + payload.len();
    let total_len = IPV4_HEADER_LEN + udp_len;
    let mut packet = vec![0; total_len];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
    packet[8] = 64;
    packet[9] = 17;
    packet[12..16].copy_from_slice(&source.octets());
    packet[16..20].copy_from_slice(&destination.octets());
    let checksum = internet_checksum(&packet[..IPV4_HEADER_LEN]);
    packet[10..12].copy_from_slice(&checksum.to_be_bytes());
    packet[IPV4_HEADER_LEN..IPV4_HEADER_LEN + 2].copy_from_slice(&MEDIA_UDP_PORT.to_be_bytes());
    packet[IPV4_HEADER_LEN + 2..IPV4_HEADER_LEN + 4].copy_from_slice(&MEDIA_UDP_PORT.to_be_bytes());
    packet[IPV4_HEADER_LEN + 4..IPV4_HEADER_LEN + 6]
        .copy_from_slice(&(udp_len as u16).to_be_bytes());
    // IPv4 permits a zero UDP checksum; the authenticated WireGuard datagram
    // protects the complete inner packet in transit.
    packet[IPV4_HEADER_LEN + UDP_HEADER_LEN..].copy_from_slice(payload);
    Ok(packet)
}

fn parse_media_packet(packet: &[u8], source: Ipv4Addr, destination: Ipv4Addr) -> Option<&[u8]> {
    if packet.len() < IPV4_HEADER_LEN + UDP_HEADER_LEN
        || packet[0] != 0x45
        || u16::from_be_bytes([packet[2], packet[3]]) as usize != packet.len()
        || packet[6] != 0
        || packet[7] != 0
        || packet[9] != 17
        || internet_checksum(&packet[..IPV4_HEADER_LEN]) != 0
        || packet[12..16] != source.octets()
        || packet[16..20] != destination.octets()
    {
        return None;
    }
    let udp = &packet[IPV4_HEADER_LEN..];
    if u16::from_be_bytes([udp[0], udp[1]]) != MEDIA_UDP_PORT
        || u16::from_be_bytes([udp[2], udp[3]]) != MEDIA_UDP_PORT
        || u16::from_be_bytes([udp[4], udp[5]]) as usize != udp.len()
        || udp[6] != 0
        || udp[7] != 0
    {
        return None;
    }
    let payload = &udp[UDP_HEADER_LEN..];
    (!payload.is_empty() && payload.len() <= MAX_MEDIA_DATAGRAM).then_some(payload)
}

fn valid_stun(bytes: &[u8]) -> bool {
    if bytes.len() < 20 || bytes[0] & 0xc0 != 0 || bytes[4..8] != STUN_COOKIE {
        return false;
    }
    let message_len = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
    message_len % 4 == 0 && bytes.len() == 20 + message_len
}

fn device_bind_ip(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_private() || (octets[0] == 100 && (64..=127).contains(&octets[1]))
}

fn internet_checksum(bytes: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut words = bytes.chunks_exact(2);
    for word in &mut words {
        sum += u16::from_be_bytes([word[0], word[1]]) as u32;
    }
    if let Some(last) = words.remainder().first() {
        sum += (*last as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use control_proto::{
        public,
        punch::Paths,
        room::{Announce, Invite, LanScope, Member, Roster, Scope},
        Message,
    };

    #[test]
    fn media_packet_round_trips_only_for_the_expected_peer_and_udp_shape() {
        let local = Ipv4Addr::new(192, 168, 10, 2);
        let peer = Ipv4Addr::new(192, 168, 10, 3);
        let payload = b"opaque WebRTC datagram";
        let packet = make_media_packet(local, peer, payload).unwrap();
        assert_eq!(
            parse_media_packet(&packet, local, peer),
            Some(payload.as_slice())
        );
        assert_eq!(parse_media_packet(&packet, peer, local), None);

        let mut bad_port = packet.clone();
        bad_port[IPV4_HEADER_LEN + 1] ^= 1;
        assert_eq!(parse_media_packet(&bad_port, local, peer), None);
        let mut bad_length = packet;
        bad_length[IPV4_HEADER_LEN + 5] ^= 1;
        assert_eq!(parse_media_packet(&bad_length, local, peer), None);
    }

    #[test]
    fn proxy_learns_only_a_well_formed_stun_message() {
        let mut stun = vec![0; 20];
        stun[..2].copy_from_slice(&0x0001u16.to_be_bytes());
        stun[4..8].copy_from_slice(&STUN_COOKIE);
        assert!(valid_stun(&stun));
        stun[7] ^= 1;
        assert!(!valid_stun(&stun));
    }

    #[test]
    fn device_proxy_bind_allows_rfc1918_and_carrier_shared_addresses_only() {
        assert!(device_bind_ip(Ipv4Addr::new(192, 168, 10, 3)));
        assert!(device_bind_ip(Ipv4Addr::new(100, 64, 2, 3)));
        assert!(device_bind_ip(Ipv4Addr::new(100, 127, 2, 3)));
        assert!(!device_bind_ip(Ipv4Addr::new(100, 128, 2, 3)));
        assert!(!device_bind_ip(Ipv4Addr::new(203, 0, 113, 3)));
    }

    #[test]
    fn signed_lan_route_keeps_overlay_addresses_separate_from_the_underlay() {
        let local_device_ip = Ipv4Addr::new(192, 168, 10, 3);
        let peer_device_ip = Ipv4Addr::new(192, 168, 10, 2);
        let local_overlay_ip = Ipv4Addr::new(100, 64, 1, 3);
        let peer_overlay_ip = Ipv4Addr::new(100, 64, 1, 2);
        let scope = Scope::Lan(LanScope::new(Ipv4Addr::new(192, 168, 10, 0), 24).unwrap());
        let (routes, local_secret, room, local_node, peer_node) = signed_routes(
            scope,
            SocketAddrV4::new(local_device_ip, 41_003),
            SocketAddrV4::new(peer_device_ip, 41_002),
        );
        let (verified_room, verified_local_node, prepared) =
            prepare_routes(routes, local_secret, 100).unwrap();
        assert_eq!(verified_room, Some(room));
        assert_eq!(verified_local_node, Some(local_node));
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].id, super::super::peer_id(&peer_node));
        assert_eq!(prepared[0].route.local(), local_overlay_ip);
        assert_eq!(prepared[0].route.peer(), peer_overlay_ip);
        assert_eq!(
            prepared[0].route.endpoint(),
            SocketAddr::V4(SocketAddrV4::new(peer_device_ip, 41_002))
        );
    }

    #[test]
    fn signed_internet_route_accepts_only_an_allowed_direct_udp_endpoint() {
        let (routes, local_secret, _room, _local_node, _peer_node) = signed_routes(
            Scope::Internet,
            SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 11), 41_003),
            SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 12), 41_002),
        );
        let (_, _, prepared) = prepare_routes(routes, local_secret, 100).unwrap();
        assert_eq!(prepared.len(), 1);
        assert_eq!(
            prepared[0].route.endpoint(),
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 12), 41_002))
        );
    }

    fn signed_routes(
        scope: Scope,
        local_endpoint: SocketAddrV4,
        peer_endpoint: SocketAddrV4,
    ) -> (Vec<DirectRoute>, Key, Key, Key, Key) {
        let broker = [11; 32];
        let host = [12; 32];
        let local_signer = [13; 32];
        let local_secret = [14; 32];
        let local_node = x25519_dalek::x25519(local_secret, x25519_dalek::X25519_BASEPOINT_BYTES);
        let peer_node = [15; 32];
        let room = [16; 32];
        let now = 100;
        let local_overlay_ip = Ipv4Addr::new(100, 64, 1, 3);
        let peer_overlay_ip = Ipv4Addr::new(100, 64, 1, 2);
        let invite = Invite {
            room,
            signer: public(&local_signer),
            node: local_node,
            host: public(&host),
            address: local_overlay_ip,
            expires: 1_000,
            scope,
        };
        let signed_invite = invite.sign(&broker).unwrap();

        let mut local_paths = Paths::default();
        local_paths.v4 = Some(local_endpoint);
        let announce = Announce {
            room,
            nonce: [17; 32],
            paths: local_paths,
            expires: 120,
        };
        let signed_announce = announce.sign(&local_signer).unwrap();
        let announce = Announce::verify(&signed_announce, &invite.signer).unwrap();

        let mut peer_paths = Paths::default();
        peer_paths.v4 = Some(peer_endpoint);
        let roster = Roster {
            room,
            host: invite.host,
            recipient: local_node,
            nonce: announce.nonce,
            expires: 120,
            peers: vec![Member {
                node: peer_node,
                address: peer_overlay_ip,
                paths: peer_paths,
                expires: 120,
            }],
        };
        let signed_roster = roster.sign(&broker).unwrap();
        let verified = Roster::direct_routes(
            &signed_roster,
            &public(&broker),
            &signed_invite,
            &announce,
            now,
        )
        .unwrap();
        (verified, local_secret, room, local_node, peer_node)
    }
}
