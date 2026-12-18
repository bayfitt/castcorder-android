use std::{
    fmt,
    net::SocketAddr,
    sync::atomic::{AtomicU32, Ordering},
};

pub mod room;

const MAX_IPV4_PACKET: usize = 65_535;
const MAX_WIREGUARD_OVERHEAD: usize = 32;
const MIN_WIREGUARD_BUFFER: usize = 148;

static NEXT_INDEX: AtomicU32 = AtomicU32::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidEndpoint,
    InvalidPeerTable,
    InvalidIpv4,
    WrongEndpoint,
    PeerNotActive,
    NoEndpoint,
    HandshakeNotComplete,
    Ipv6Unsupported,
    WireGuard,
    OutputBuffer,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::InvalidEndpoint => "invalid WireGuard endpoint",
            Error::InvalidPeerTable => "room peer addresses or keys are invalid",
            Error::InvalidIpv4 => "invalid IPv4 packet",
            Error::WrongEndpoint => "datagram did not come from the configured peer endpoint",
            Error::PeerNotActive => "room peer is no longer active",
            Error::NoEndpoint => "room peer has no authenticated UDP endpoint",
            Error::HandshakeNotComplete => "WireGuard handshake has not completed",
            Error::Ipv6Unsupported => "this link accepts IPv4 packets only",
            Error::WireGuard => "WireGuard packet was rejected",
            Error::OutputBuffer => "WireGuard returned an unexpected output action",
        })
    }
}

impl std::error::Error for Error {}

/// One datagram for the caller to send to the configured peer endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Datagram {
    pub endpoint: SocketAddr,
    pub bytes: Vec<u8>,
}

/// The next action for the caller after receiving a WireGuard datagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    SendToNetwork(Datagram),
    DeliverIpv4(Vec<u8>),
    Done,
}

fn next_index() -> u32 {
    let index = NEXT_INDEX.fetch_add(1, Ordering::Relaxed) & 0x00ff_ffff;
    if index == 0 { 1 } else { index }
}

fn ipv4_addresses(packet: &[u8]) -> Result<([u8; 4], [u8; 4]), Error> {
    if packet.len() < 20 || packet[0] >> 4 != 4 {
        return Err(Error::InvalidIpv4);
    }
    let header_len = usize::from(packet[0] & 0x0f) * 4;
    let total_len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    if header_len < 20 || header_len > packet.len() || total_len != packet.len() {
        return Err(Error::InvalidIpv4);
    }
    let source = packet[12..16].try_into().map_err(|_| Error::InvalidIpv4)?;
    let destination = packet[16..20].try_into().map_err(|_| Error::InvalidIpv4)?;
    Ok((source, destination))
}
