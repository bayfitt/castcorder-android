//! A direct, app-local WireGuard link to one authorized recording-room peer.
//! The caller owns the UDP socket and can maintain a link for each room peer.

use std::net::{Ipv4Addr, SocketAddr};

use boringtun::{
    noise::{Packet, Tunn, TunnResult, errors::WireGuardError},
    x25519::{PublicKey, StaticSecret},
};
use control_proto::{Key, room::DirectRoute};

use crate::{
    Action, Datagram, Error, MAX_IPV4_PACKET, MAX_WIREGUARD_OVERHEAD, MIN_WIREGUARD_BUFFER,
    ipv4_addresses, next_index,
};

pub struct RoomLink {
    room: Key,
    local: Ipv4Addr,
    local_node: Key,
    peer: Ipv4Addr,
    peer_node: Key,
    endpoint: SocketAddr,
    expires: u64,
    tunnel: Tunn,
    confirmed: bool,
    keep_established: bool,
}

impl RoomLink {
    pub fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }

    /// The route can only be obtained from a signed room roster.
    pub fn new(route: DirectRoute, secret: Key, now: u64) -> Result<Self, Error> {
        let link = Self::from_peer(
            route.room(),
            route.local(),
            route.peer(),
            route.peer_node(),
            route.endpoint(),
            route.expires(),
            secret,
        )?;
        if route.local_node() != link.local_node {
            return Err(Error::PeerNotActive);
        }
        link.check_expiry(now)?;
        Ok(link)
    }

    fn from_peer(
        room: Key,
        local: Ipv4Addr,
        peer: Ipv4Addr,
        peer_node: Key,
        endpoint: SocketAddr,
        expires: u64,
        secret: Key,
    ) -> Result<Self, Error> {
        let private = StaticSecret::from(secret);
        let local_node = PublicKey::from(&private).to_bytes();
        if secret == [0; 32] || peer_node == [0; 32] || peer_node == local_node || local == peer {
            return Err(Error::InvalidPeerTable);
        }
        let tunnel = Tunn::new(
            private,
            PublicKey::from(peer_node),
            None,
            None,
            next_index(),
            None,
        );
        Ok(Self {
            room,
            local,
            local_node,
            peer,
            peer_node,
            endpoint,
            expires,
            tunnel,
            confirmed: false,
            keep_established: false,
        })
    }

    /// Extend an unchanged, active route without restarting its handshake.
    /// An address or identity change requires a new link.
    pub fn renew(&mut self, route: DirectRoute, now: u64) -> Result<(), Error> {
        self.check_expiry(now)?;
        if route.room() != self.room
            || route.local() != self.local
            || route.local_node() != self.local_node
            || route.peer() != self.peer
            || route.peer_node() != self.peer_node
            || route.endpoint() != self.endpoint
            || route.expires() <= now
        {
            return Err(Error::PeerNotActive);
        }
        self.expires = self.expires.max(route.expires());
        Ok(())
    }

    /// An authenticated exchange on the pinned UDP route is required.
    pub fn ready(&self, now: u64) -> bool {
        self.confirmed && (self.keep_established || now < self.expires)
    }

    /// Keep this already authenticated peer and its exact endpoint available
    /// for the caller's room session, even if discovery goes offline.
    pub fn keep_established(&mut self, now: u64) -> Result<(), Error> {
        if !self.ready(now) {
            return Err(Error::HandshakeNotComplete);
        }
        self.keep_established = true;
        Ok(())
    }

    fn check_expiry(&self, now: u64) -> Result<(), Error> {
        if !self.keep_established && now >= self.expires {
            return Err(Error::PeerNotActive);
        }
        Ok(())
    }

    pub fn begin_handshake(&mut self, now: u64) -> Result<Datagram, Error> {
        self.check_expiry(now)?;
        let mut output = [0; MIN_WIREGUARD_BUFFER];
        let TunnResult::WriteToNetwork(bytes) =
            self.tunnel.format_handshake_initiation(&mut output, true)
        else {
            return Err(Error::WireGuard);
        };
        self.confirmed = false;
        Ok(Datagram {
            endpoint: self.endpoint,
            bytes: bytes.to_vec(),
        })
    }

    pub fn service_timers(&mut self, now: u64) -> Result<Option<Datagram>, Error> {
        self.check_expiry(now)?;
        let mut output = [0; MIN_WIREGUARD_BUFFER];
        match self.tunnel.update_timers(&mut output) {
            TunnResult::Done => Ok(None),
            TunnResult::WriteToNetwork(bytes) => Ok(Some(Datagram {
                endpoint: self.endpoint,
                bytes: bytes.to_vec(),
            })),
            TunnResult::Err(WireGuardError::ConnectionExpired) => {
                self.confirmed = false;
                Ok(None)
            }
            _ => Err(Error::WireGuard),
        }
    }

    pub fn send_ipv4(&mut self, packet: &[u8], now: u64) -> Result<Datagram, Error> {
        self.check_expiry(now)?;
        if !self.ready(now) {
            return Err(Error::HandshakeNotComplete);
        }
        if ipv4_addresses(packet)? != (self.local.octets(), self.peer.octets()) {
            return Err(Error::PeerNotActive);
        }
        let mut output = vec![0; (packet.len() + MAX_WIREGUARD_OVERHEAD).max(MIN_WIREGUARD_BUFFER)];
        match self.tunnel.encapsulate(packet, &mut output) {
            TunnResult::WriteToNetwork(bytes) if is_transport_data(bytes) => Ok(Datagram {
                endpoint: self.endpoint,
                bytes: bytes.to_vec(),
            }),
            TunnResult::WriteToNetwork(_) | TunnResult::Done => {
                self.confirmed = false;
                // The socket driver never asks BoringTun to drain queued
                // packets. The application can retry on a fresh direct link.
                Err(Error::HandshakeNotComplete)
            }
            _ => Err(Error::WireGuard),
        }
    }

    pub fn receive_datagram(
        &mut self,
        from: SocketAddr,
        bytes: &[u8],
        now: u64,
    ) -> Result<Action, Error> {
        self.check_expiry(now)?;
        if from != self.endpoint {
            return Err(Error::WrongEndpoint);
        }
        if bytes.is_empty() || bytes.len() > MAX_IPV4_PACKET {
            return Err(Error::WireGuard);
        }
        let parsed = Tunn::parse_incoming_packet(bytes).map_err(|_| Error::WireGuard)?;
        let mut output = vec![0; bytes.len().max(MIN_WIREGUARD_BUFFER)];
        match self.tunnel.decapsulate(Some(from.ip()), bytes, &mut output) {
            TunnResult::WriteToNetwork(response) => {
                // A rate-limit cookie response is not key confirmation.
                if matches!(parsed, Packet::HandshakeResponse(_)) && is_transport_data(response) {
                    self.confirmed = true;
                }
                Ok(Action::SendToNetwork(Datagram {
                    endpoint: self.endpoint,
                    bytes: response.to_vec(),
                }))
            }
            TunnResult::WriteToTunnelV4(packet, _) => {
                if ipv4_addresses(packet)? != (self.peer.octets(), self.local.octets()) {
                    return Err(Error::PeerNotActive);
                }
                self.confirmed = true;
                Ok(Action::DeliverIpv4(packet.to_vec()))
            }
            TunnResult::WriteToTunnelV6(_, _) => Err(Error::Ipv6Unsupported),
            TunnResult::Done => {
                // An empty authenticated transport packet confirms the
                // return path for the responder. Cookie replies do not.
                if matches!(parsed, Packet::PacketData(_)) {
                    self.confirmed = true;
                }
                Ok(Action::Done)
            }
            TunnResult::Err(_) => Err(Error::WireGuard),
        }
    }
}

fn is_transport_data(bytes: &[u8]) -> bool {
    matches!(
        Tunn::parse_incoming_packet(bytes),
        Ok(Packet::PacketData(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::UdpSocket, time::Duration};

    fn endpoint() -> UdpSocket {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        socket
    }

    fn route(from: &UdpSocket, to: &UdpSocket, peer: &mut RoomLink, datagram: Datagram) -> Action {
        assert_eq!(datagram.endpoint, to.local_addr().unwrap());
        from.send_to(&datagram.bytes, datagram.endpoint).unwrap();
        let mut buffer = [0; 2048];
        let (len, source) = to.recv_from(&mut buffer).unwrap();
        peer.receive_datagram(source, &buffer[..len], 100).unwrap()
    }

    fn ipv4(source: Ipv4Addr, destination: Ipv4Addr, body: &[u8]) -> Vec<u8> {
        let mut packet = vec![0; 20];
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&((20 + body.len()) as u16).to_be_bytes());
        packet[8] = 64;
        packet[9] = 17;
        packet[12..16].copy_from_slice(&source.octets());
        packet[16..20].copy_from_slice(&destination.octets());
        packet.extend_from_slice(body);
        packet
    }

    #[test]
    fn two_room_peers_exchange_packets_over_direct_udp() {
        let a = endpoint();
        let b = endpoint();
        let a_secret = [1; 32];
        let b_secret = [2; 32];
        let a_public = PublicKey::from(&StaticSecret::from(a_secret)).to_bytes();
        let b_public = PublicKey::from(&StaticSecret::from(b_secret)).to_bytes();
        let a_ip = Ipv4Addr::new(100, 64, 1, 2);
        let b_ip = Ipv4Addr::new(100, 64, 1, 3);
        let mut left = RoomLink::from_peer(
            [4; 32],
            a_ip,
            b_ip,
            b_public,
            b.local_addr().unwrap(),
            120,
            a_secret,
        )
        .unwrap();
        let mut right = RoomLink::from_peer(
            [4; 32],
            b_ip,
            a_ip,
            a_public,
            a.local_addr().unwrap(),
            120,
            b_secret,
        )
        .unwrap();
        let left_packet = ipv4(a_ip, b_ip, b"guest frame");
        assert_eq!(
            left.send_ipv4(&left_packet, 100),
            Err(Error::HandshakeNotComplete)
        );

        let init = left.begin_handshake(100).unwrap();
        let Action::SendToNetwork(response) = route(&a, &b, &mut right, init) else {
            panic!("the peer did not respond to the handshake");
        };
        assert!(!right.ready(100));
        let Action::SendToNetwork(confirm) = route(&b, &a, &mut left, response) else {
            panic!("the initiator did not confirm the handshake");
        };
        assert!(left.ready(100));
        assert_eq!(route(&a, &b, &mut right, confirm), Action::Done);
        assert!(right.ready(100));

        let encrypted = left.send_ipv4(&left_packet, 100).unwrap();
        assert!(
            !encrypted
                .bytes
                .windows(11)
                .any(|part| part == b"guest frame")
        );
        assert_eq!(
            route(&a, &b, &mut right, encrypted),
            Action::DeliverIpv4(left_packet.clone())
        );
        let reply = ipv4(b_ip, a_ip, b"host frame");
        let encrypted_reply = right.send_ipv4(&reply, 100).unwrap();
        assert_eq!(
            route(&b, &a, &mut left, encrypted_reply),
            Action::DeliverIpv4(reply)
        );

        assert_eq!(
            left.send_ipv4(
                &ipv4(a_ip, Ipv4Addr::new(100, 64, 0, 1), b"wrong destination"),
                100
            ),
            Err(Error::PeerNotActive)
        );
        assert_eq!(
            left.receive_datagram(a.local_addr().unwrap(), &[0; 32], 100),
            Err(Error::WrongEndpoint)
        );
        assert!(!left.ready(120));
        assert_eq!(left.send_ipv4(&left_packet, 120), Err(Error::PeerNotActive));
        assert_eq!(right.service_timers(120), Err(Error::PeerNotActive));
    }
}
