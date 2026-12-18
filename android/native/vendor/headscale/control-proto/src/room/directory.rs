//! Ephemeral endpoint exchange for authorized recording rooms.
//! The directory receives no IP packets, media streams or files.

use alloc::{collections::BTreeMap, vec::Vec};
use core::net::Ipv4Addr;

use super::{verify_announcement, LanScope, Member, Roster, Scope, MAX_MEMBERS};
use crate::{public, Error, Key, Message};

const MAX_ROOMS: usize = 64;
const MAX_NONCES: usize = 4096;

#[derive(Default)]
pub struct Directory {
    rooms: BTreeMap<Key, Room>,
    nonces: BTreeMap<(Key, Key), u64>,
}

struct Room {
    host: Key,
    scope: Scope,
    peers: BTreeMap<Key, Member>,
}

impl Directory {
    /// Publish endpoints over the restricted control service.
    pub fn announce(&mut self, bytes: &[u8], signer: &Key, now: u64) -> Result<Vec<u8>, Error> {
        self.admit(bytes, signer, now, None)
    }

    /// Publish an endpoint from a LAN stream. The caller supplies the IP of
    /// the accepted TCP connection, so a joiner can only announce its own IP.
    pub fn announce_lan(
        &mut self,
        bytes: &[u8],
        signer: &Key,
        now: u64,
        source: Ipv4Addr,
        subnet: LanScope,
    ) -> Result<Vec<u8>, Error> {
        self.admit(bytes, signer, now, Some((source, subnet)))
    }

    fn admit(
        &mut self,
        bytes: &[u8],
        signer: &Key,
        now: u64,
        source: Option<(Ipv4Addr, LanScope)>,
    ) -> Result<Vec<u8>, Error> {
        let (invite, announcement) = verify_announcement(bytes, &public(signer), now)?;
        match (invite.scope, source) {
            (Scope::Internet, None) => {}
            (Scope::Lan(subnet), Some((source, bound_subnet)))
                if subnet == bound_subnet
                    && subnet.contains(source)
                    && announcement
                        .paths
                        .v4
                        .is_some_and(|addr| *addr.ip() == source) => {}
            _ => return Err(Error::Identity),
        }
        self.rooms.retain(|_, room| {
            room.peers.retain(|_, peer| peer.expires > now);
            !room.peers.is_empty()
        });
        self.nonces.retain(|_, expires| *expires > now);
        let nonce = (invite.signer, announcement.nonce);
        if self.nonces.contains_key(&nonce) || self.nonces.len() >= MAX_NONCES {
            return Err(Error::Identity);
        }
        if !self.rooms.contains_key(&invite.room) && self.rooms.len() >= MAX_ROOMS {
            return Err(Error::Identity);
        }
        let room = self.rooms.entry(invite.room).or_insert_with(|| Room {
            host: invite.host,
            scope: invite.scope,
            peers: BTreeMap::new(),
        });
        if room.host != invite.host
            || room.scope != invite.scope
            || room.peers.values().any(|peer| {
                let same_node = peer.node == invite.node;
                let same_address = peer.address == invite.address;
                same_node != same_address
            })
            || (!room.peers.contains_key(&invite.node) && room.peers.len() >= MAX_MEMBERS)
        {
            return Err(Error::Identity);
        }
        let roster = Roster {
            room: invite.room,
            host: invite.host,
            recipient: invite.node,
            nonce: announcement.nonce,
            expires: announcement.expires,
            peers: room
                .peers
                .values()
                .filter(|peer| peer.node != invite.node)
                .copied()
                .collect(),
        };
        let reply = roster.sign(signer)?;
        room.peers.insert(
            invite.node,
            Member {
                node: invite.node,
                address: invite.address,
                paths: announcement.paths,
                expires: announcement.expires,
            },
        );
        self.nonces.insert(nonce, announcement.expires);
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::*;
    use crate::{
        punch::Paths,
        room::{self, Announce, Invite},
    };

    fn request(
        room: Key,
        device: Key,
        node: Key,
        nonce: Key,
        address: u8,
        signed_by: &Key,
    ) -> (Invite, Announce, Vec<u8>) {
        let invite = Invite {
            room,
            signer: public(&device),
            node,
            host: [2; 32],
            address: [100, 64, 1, address].into(),
            expires: 150,
            scope: Scope::Internet,
        };
        let mut paths = Paths::default();
        paths
            .add(format!("192.0.2.{address}:51820").parse().unwrap())
            .unwrap();
        let announce = Announce {
            room,
            nonce,
            paths,
            expires: 120,
        };
        let signed_invite = invite.sign(signed_by).unwrap();
        let signed_announce = announce.sign(&device).unwrap();
        (
            invite,
            announce,
            room::frame(&signed_invite, &signed_announce).unwrap(),
        )
    }

    #[test]
    fn roster_delivers_only_current_room_members_to_an_authorized_requester() {
        let mut directory = Directory::default();
        let broker = [1; 32];
        let room = [9; 32];
        let (_, _, host) = request(room, [10; 32], [2; 32], [4; 32], 2, &broker);
        let (_, _, other_room) = request([8; 32], [13; 32], [6; 32], [7; 32], 6, &broker);
        directory.announce(&host, &broker, 100).unwrap();
        directory.announce(&other_room, &broker, 100).unwrap();
        let (guest_invite, guest_announce, guest) =
            request(room, [11; 32], [3; 32], [5; 32], 3, &broker);
        let signed_guest_invite = guest_invite.sign(&broker).unwrap();
        let roster = directory.announce(&guest, &broker, 101).unwrap();
        let routes = Roster::direct_routes(
            &roster,
            &public(&broker),
            &signed_guest_invite,
            &guest_announce,
            101,
        )
        .unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].room(), room);
        assert_eq!(routes[0].local().octets(), [100, 64, 1, 3]);
        assert_eq!(routes[0].peer_node(), [2; 32]);
        assert_eq!(routes[0].expires(), 120);
        assert!(directory.announce(&guest, &broker, 102).is_err());
        let mut next_announce = guest_announce;
        next_announce.nonce = [6; 32];
        assert!(Roster::direct_routes(
            &roster,
            &public(&broker),
            &signed_guest_invite,
            &next_announce,
            102
        )
        .is_err());
        assert!(Roster::direct_routes(
            &roster,
            &public(&broker),
            &signed_guest_invite,
            &guest_announce,
            120
        )
        .is_err());
        let (_, _, conflicting_ip) = request(room, [12; 32], [6; 32], [6; 32], 3, &broker);
        assert!(directory.announce(&conflicting_ip, &broker, 102).is_err());
        let forged = room::frame(
            &signed_guest_invite,
            &next_announce.sign(&[99; 32]).unwrap(),
        )
        .unwrap();
        assert!(directory.announce(&forged, &broker, 103).is_err());
    }
}
