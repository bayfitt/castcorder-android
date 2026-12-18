//! Signed endpoint discovery for a private recording room. The broker only
//! handles authorization and endpoints. WireGuard keys and media stay at peers.

use super::{punch::Paths, Error, Key, Message, MAX_FRAME};
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddr};
use serde::{Deserialize, Serialize};

pub const MAX_MEMBERS: usize = 8;
pub const PRESENCE_SECONDS: u64 = 30;
pub const MAX_INVITE_SECONDS: u64 = 24 * 60 * 60;
pub const FRAME: &[u8; 4] = b"RMP1";

pub mod directory;

/// The host chooses the endpoint policy when it signs a room invite.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Scope {
    Internet,
    Lan(LanScope),
}

/// A single private IPv4 subnet selected by the room host.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LanScope {
    network: Ipv4Addr,
    prefix: u8,
}

impl LanScope {
    pub fn new(network: Ipv4Addr, prefix: u8) -> Result<Self, Error> {
        if !(8..=31).contains(&prefix) || !network.is_private() {
            return Err(Error::Identity);
        }
        let host_bits = u32::MAX >> prefix;
        let first = u32::from(network);
        if first & host_bits != 0 || !Ipv4Addr::from(first | host_bits).is_private() {
            return Err(Error::Identity);
        }
        Ok(Self { network, prefix })
    }

    pub fn contains(self, address: Ipv4Addr) -> bool {
        if Self::new(self.network, self.prefix).is_err() {
            return false;
        }
        let host_bits = u32::MAX >> self.prefix;
        let ip = u32::from(address);
        if ip & !host_bits != u32::from(self.network) {
            return false;
        }
        self.prefix == 31 || ![0, host_bits].contains(&(ip & host_bits))
    }
}

impl Scope {
    fn accepts(self, paths: Paths) -> bool {
        match self {
            Self::Internet => paths.valid(),
            Self::Lan(subnet) => {
                paths.v6.is_none()
                    && paths
                        .v4
                        .is_some_and(|addr| subnet.contains(*addr.ip()) && addr.port() >= 1024)
            }
        }
    }
}

/// An operator-issued grant for one app identity and room. Its purpose is
/// separate from a Reader enrollment or entitlement.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Invite {
    pub room: Key,
    pub signer: Key,
    pub node: Key,
    pub host: Key,
    pub address: Ipv4Addr,
    pub expires: u64,
    pub scope: Scope,
}

impl Message for Invite {
    const PURPOSE: u8 = 40;
}

impl Invite {
    pub fn check(&self, now: u64) -> Result<(), Error> {
        fresh(self.expires, now, MAX_INVITE_SECONDS)?;
        if [self.room, self.signer, self.node, self.host].contains(&[0; 32])
            || !member_address(self.address)
            || matches!(self.scope, Scope::Lan(lan) if LanScope::new(lan.network, lan.prefix).is_err())
        {
            return Err(Error::Identity);
        }
        Ok(())
    }
}

/// Endpoints observed from the same UDP sockets the client will use.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Announce {
    pub room: Key,
    pub nonce: Key,
    pub paths: Paths,
    pub expires: u64,
}

impl Message for Announce {
    const PURPOSE: u8 = 41;
}

impl Announce {
    pub fn check(&self, invite: &Invite, now: u64) -> Result<(), Error> {
        invite.check(now)?;
        fresh(self.expires, now, PRESENCE_SECONDS)?;
        if self.room != invite.room
            || self.nonce == [0; 32]
            || self.expires > invite.expires
            || !invite.scope.accepts(self.paths)
        {
            return Err(Error::Identity);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Member {
    pub node: Key,
    pub address: Ipv4Addr,
    pub paths: Paths,
    pub expires: u64,
}

/// Reply bound to the requester, room and request nonce.
#[derive(Serialize, Deserialize)]
pub struct Roster {
    pub room: Key,
    pub host: Key,
    pub recipient: Key,
    pub nonce: Key,
    pub expires: u64,
    pub peers: Vec<Member>,
}

impl Message for Roster {
    const PURPOSE: u8 = 42;
}

/// The exact source and destination of a direct link from a verified roster.
#[derive(Clone, Copy)]
pub struct DirectRoute {
    room: Key,
    local: Ipv4Addr,
    local_node: Key,
    peer: Member,
    endpoint: SocketAddr,
    expires: u64,
}

impl DirectRoute {
    pub fn room(&self) -> Key {
        self.room
    }

    pub fn local(&self) -> Ipv4Addr {
        self.local
    }

    pub fn local_node(&self) -> Key {
        self.local_node
    }

    pub fn peer(&self) -> Ipv4Addr {
        self.peer.address
    }

    pub fn peer_node(&self) -> Key {
        self.peer.node
    }

    pub fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }

    pub fn expires(&self) -> u64 {
        self.expires
    }
}

impl Roster {
    /// Verify the broker's reply before turning any endpoint into a route.
    pub fn direct_routes(
        signed: &[u8],
        broker: &Key,
        signed_invite: &[u8],
        announce: &Announce,
        now: u64,
    ) -> Result<Vec<DirectRoute>, Error> {
        let invite = Invite::verify(signed_invite, broker)?;
        announce.check(&invite, now)?;
        let roster = Self::verify(signed, broker)?;
        fresh(roster.expires, now, PRESENCE_SECONDS)?;
        if roster.room != invite.room
            || roster.host != invite.host
            || roster.recipient != invite.node
            || roster.nonce != announce.nonce
            || roster.expires > announce.expires
            || roster.peers.len() >= MAX_MEMBERS
        {
            return Err(Error::Identity);
        }
        let mut routes = Vec::new();
        for (index, peer) in roster.peers.iter().enumerate() {
            fresh(peer.expires, now, PRESENCE_SECONDS)?;
            if !member_address(peer.address)
                || peer.address == invite.address
                || peer.node == [0; 32]
                || peer.node == invite.node
                || !invite.scope.accepts(peer.paths)
                || roster.peers[..index]
                    .iter()
                    .any(|earlier| earlier.address == peer.address || earlier.node == peer.node)
            {
                return Err(Error::Identity);
            }
            for endpoint in peer.paths.iter() {
                routes.push(DirectRoute {
                    room: roster.room,
                    local: invite.address,
                    local_node: invite.node,
                    peer: *peer,
                    endpoint,
                    expires: roster.expires.min(peer.expires),
                });
            }
        }
        Ok(routes)
    }
}

/// Join an already provisioned room using the signed invite and a fresh
/// announcement signed by the app identity named in that invite.
pub fn frame(invite: &[u8], announce: &[u8]) -> Result<Vec<u8>, Error> {
    if !(69..=MAX_FRAME).contains(&invite.len())
        || !(69..=MAX_FRAME).contains(&announce.len())
        || invite.len() + announce.len() + 6 > MAX_FRAME
    {
        return Err(Error::Format);
    }
    Ok([
        FRAME.as_slice(),
        &(invite.len() as u16).to_be_bytes(),
        invite,
        announce,
    ]
    .concat())
}

pub fn verify_announcement(
    bytes: &[u8],
    broker: &Key,
    now: u64,
) -> Result<(Invite, Announce), Error> {
    if bytes.len() > MAX_FRAME {
        return Err(Error::Format);
    }
    let data = bytes.strip_prefix(FRAME).ok_or(Error::Format)?;
    let (&length, parts) = data.split_first_chunk::<2>().ok_or(Error::Format)?;
    let length = usize::from(u16::from_be_bytes(length));
    if length > parts.len() {
        return Err(Error::Format);
    }
    let (invite, announce) = parts.split_at(length);
    let invite = Invite::verify(invite, broker)?;
    let announce = Announce::verify(announce, &invite.signer)?;
    announce.check(&invite, now)?;
    Ok((invite, announce))
}

fn member_address(address: Ipv4Addr) -> bool {
    // The existing Reader hub uses 100.64.0.0/24. Use a different prefix for
    // these app-local addresses so room traffic cannot address the Reader hub.
    matches!(address.octets(), [100, 64, 1, 2..=254])
}

fn fresh(expires: u64, now: u64, maximum: u64) -> Result<(), Error> {
    if expires <= now || expires - now > maximum {
        return Err(Error::Expired);
    }
    Ok(())
}
