//! Endpoint candidates and address policy for Internet room connections.

use super::Error;
use core::net::{SocketAddr, SocketAddrV4, SocketAddrV6};
use serde::{Deserialize, Serialize};

/// Exactly one UDP socket per address family. No DNS, port ranges or lists.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paths {
    pub v6: Option<SocketAddrV6>,
    pub v4: Option<SocketAddrV4>,
}

pub fn permitted(addr: SocketAddr) -> bool {
    if addr.port() < 1024 || !valid_hint(addr) {
        return false;
    }
    match addr {
        SocketAddr::V6(a) => {
            a.scope_id() == 0
                && a.flowinfo() == 0
                && !matches!(a.ip().segments(), [0x2002, ..] | [0x2001, 0, ..])
        }
        SocketAddr::V4(a) => !matches!(
            a.ip().octets(),
            [100, 64..=127, ..] | [192, 0, 0, _] | [192, 88, 99, _] | [198, 18..=19, ..]
        ),
    }
}
fn valid_hint(addr: SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match addr.ip() {
        core::net::IpAddr::V4(ip) => {
            !ip.is_unspecified()
                && !ip.is_multicast()
                && !ip.is_link_local()
                && !ip.is_private()
                && !ip.is_loopback()
                && ip.octets()[0] < 224
                && ip.octets()[0] != 0
        }
        core::net::IpAddr::V6(ip) => ip.segments()[0] & 0xe000 == 0x2000,
    }
}

impl Paths {
    pub fn iter(&self) -> impl Iterator<Item = SocketAddr> {
        self.v6
            .map(SocketAddr::V6)
            .into_iter()
            .chain(self.v4.map(SocketAddr::V4))
    }
    pub fn add(&mut self, addr: SocketAddr) -> Result<(), Error> {
        if !permitted(addr) {
            return Err(Error::Identity);
        }
        match addr {
            SocketAddr::V6(a) if self.v6.is_none() => self.v6 = Some(a),
            SocketAddr::V4(a) if self.v4.is_none() => self.v4 = Some(a),
            _ => return Err(Error::Format),
        }
        Ok(())
    }
    pub fn valid(&self) -> bool {
        self.iter().all(permitted)
    }
    pub fn empty(&self) -> bool {
        self.v6.is_none() && self.v4.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_lan_cgnat_or_reserved_destinations() {
        for addr in [
            "127.0.0.1:51820",
            "192.168.1.1:51820",
            "10.1.0.1:5555",
            "169.254.169.254:51820",
            "100.64.0.1:51820",
            "1.2.3.4:53",
            "[::1]:51820",
            "[::ffff:10.0.0.1]:34567",
            "[fe80::a]:1234",
            "[fc00::1]:50000",
            "[2002:7f00:1::]:5555",
            "224.0.0.1:1234",
        ] {
            assert!(!permitted(addr.parse().unwrap()), "{addr}");
        }
        let mut paths = Paths::default();
        for addr in ["192.0.2.2:49152", "[2001:db8::1]:45123"] {
            paths.add(addr.parse().unwrap()).unwrap();
            assert!(paths.add(addr.parse().unwrap()).is_err());
        }
        assert!(paths.valid());
    }
}
