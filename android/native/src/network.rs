use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use control_proto::{punch, stun};
use url::Url;

use super::{local_udp_v4, random, Result};

pub(crate) const DEFAULT_DERP: &str = "https://derp1k.tailscale.com/derp";
pub(crate) const DEFAULT_NOSTR: &str = "wss://nos.lol";

pub(crate) fn ensure_rustls_provider() -> Result<()> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Use the same provider for Tor, DERP and Nostr when dependencies
        // enable both providers and Rustls cannot choose one automatically.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    rustls::crypto::CryptoProvider::get_default()
        .map(|_| ())
        .ok_or_else(|| "The room signaling TLS provider is unavailable".to_owned())
}

pub(crate) fn nostr_url(input: &str) -> Result<Url> {
    let url = Url::parse(input).map_err(|_| "The Nostr relay address is invalid".to_owned())?;
    if url.scheme() != "wss"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || input.len() > 240
    {
        return Err("Use a secure WSS address for Nostr room signaling".to_owned());
    }
    Ok(url)
}

pub(crate) fn validate_onion(address: &str) -> Result<()> {
    let name = address
        .strip_suffix(".onion")
        .ok_or_else(|| "Expected a Tor onion service address".to_owned())?;
    if name.len() != 56 || !name.bytes().all(|c| matches!(c, b'a'..=b'z' | b'2'..=b'7')) {
        return Err("Invalid v3 Tor onion service address".to_owned());
    }
    Ok(())
}

pub(crate) fn derp_url(input: &str) -> Result<Url> {
    let url = Url::parse(input).map_err(|_| "The DERP address is invalid".to_owned())?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/derp"
        || input.len() > 240
    {
        return Err("Use an HTTPS DERP URL ending in /derp".to_owned());
    }
    Ok(url)
}

pub(crate) fn internet_socket(relay: &str) -> Result<(UdpSocket, SocketAddrV4)> {
    let url = derp_url(relay)?;
    let hostname = url
        .host_str()
        .ok_or_else(|| "DERP hostname is missing".to_owned())?;
    let resolver = [
        ("stun.l.google.com", 19302),
        ("stun.cloudflare.com", 3478),
        (hostname, 3478),
    ];
    for service in resolver {
        if let Ok(servers) = service.to_socket_addrs() {
            for server in servers.filter(SocketAddr::is_ipv4).take(2) {
                if let Ok(path) = discover_v4(server) {
                    return Ok(path);
                }
            }
        }
    }
    Err("Could not discover a direct IPv4 UDP path on this network. Try another Wi-Fi or cellular connection.".to_owned())
}

fn discover_v4(server: SocketAddr) -> Result<(UdpSocket, SocketAddrV4)> {
    let probe = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|_| "Could not select an Internet route for the room".to_owned())?;
    probe
        .connect(server)
        .map_err(|_| "STUN server has no reachable IPv4 route".to_owned())?;
    let selected = *local_udp_v4(&probe)?.ip();
    let socket = UdpSocket::bind(SocketAddrV4::new(selected, 0))
        .map_err(|_| "Could not bind the room's direct UDP socket".to_owned())?;
    let mut nonce = [0; 12];
    random(&mut nonce)?;
    let query = stun::encode_binding_request(&nonce);
    socket
        .set_read_timeout(Some(Duration::from_millis(650)))
        .map_err(|_| "Could not set the STUN timeout".to_owned())?;
    let mut response = [0; 512];
    for _ in 0..3 {
        socket
            .send_to(&query, server)
            .map_err(|_| "Could not send a STUN binding request".to_owned())?;
        let Ok((size, source)) = socket.recv_from(&mut response) else {
            continue;
        };
        if source != server {
            continue;
        }
        if let Ok(SocketAddr::V4(endpoint)) =
            stun::decode_binding_success(&response[..size], &nonce)
        {
            if !punch::permitted(endpoint.into()) {
                continue;
            }
            socket
                .set_read_timeout(None)
                .map_err(|_| "Could not prepare the direct UDP socket".to_owned())?;
            return Ok((socket, endpoint));
        }
    }
    Err("No public IPv4 UDP endpoint was discovered".to_owned())
}
