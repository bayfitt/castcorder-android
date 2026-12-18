//! Small, allocation-light STUN Binding codec for endpoint discovery.
//!
//! This module deliberately supports only Binding requests and successful
//! Binding responses. It validates the STUN header, transaction ID, attribute
//! framing, XOR-MAPPED-ADDRESS, and an optional FINGERPRINT. It is `no_std`
//! compatible and does not open or manage sockets.

use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};

pub type TransactionId = [u8; 12];

const HEADER_LEN: usize = 20;
const MAGIC_COOKIE: u32 = 0x2112_a442;
const FINGERPRINT_XOR: u32 = 0x5354_554e;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const ATTR_FINGERPRINT: u16 = 0x8028;

/// Errors from the strict subset of STUN supported by this codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StunError {
    /// Invalid header, attribute framing, or attribute value.
    Format,
    /// A comprehension-required attribute is not supported here.
    UnsupportedAttribute,
    /// The transaction ID did not match the expected transaction.
    Transaction,
    /// FINGERPRINT is malformed or its CRC does not match.
    Fingerprint,
    /// An address cannot be represented in the supported socket-address form.
    Address,
}

/// Encode a Binding request with a FINGERPRINT attribute.
pub fn encode_binding_request(transaction_id: &TransactionId) -> [u8; 28] {
    let mut packet = [0u8; 28];
    write_header(
        &mut packet[..HEADER_LEN],
        BINDING_REQUEST,
        8,
        transaction_id,
    );
    packet[20..22].copy_from_slice(&ATTR_FINGERPRINT.to_be_bytes());
    packet[22..24].copy_from_slice(&4u16.to_be_bytes());
    let fingerprint = crc32(&packet[..20]) ^ FINGERPRINT_XOR;
    packet[24..28].copy_from_slice(&fingerprint.to_be_bytes());
    packet
}

/// Decode a Binding request and return its transaction ID.
pub fn decode_binding_request(packet: &[u8]) -> Result<TransactionId, StunError> {
    let (transaction_id, attrs) = parse_header(packet, BINDING_REQUEST)?;
    let mut fingerprint_seen = false;
    for attr in attrs {
        let attr = attr?;
        if attr.kind == ATTR_FINGERPRINT {
            check_fingerprint(packet, attr, &mut fingerprint_seen)?;
        } else if attr.kind < 0x8000 {
            return Err(StunError::UnsupportedAttribute);
        }
    }
    Ok(transaction_id)
}

/// Encode a successful Binding response containing XOR-MAPPED-ADDRESS and a
/// FINGERPRINT. IPv6 addresses with a nonzero scope ID cannot be encoded.
pub fn encode_binding_success(
    transaction_id: TransactionId,
    mapped: SocketAddr,
) -> Result<Vec<u8>, StunError> {
    let address_len = match mapped {
        SocketAddr::V4(_) => 8,
        SocketAddr::V6(address) if address.scope_id() == 0 => 20,
        SocketAddr::V6(_) => return Err(StunError::Address),
    };
    let message_len = address_len + 12; // XOR-MAPPED-ADDRESS plus FINGERPRINT.
    let mut packet = Vec::with_capacity(HEADER_LEN + message_len);
    packet.resize(HEADER_LEN, 0);
    write_header(
        &mut packet[..HEADER_LEN],
        BINDING_SUCCESS,
        message_len as u16,
        &transaction_id,
    );
    packet.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
    packet.extend_from_slice(&(address_len as u16).to_be_bytes());
    match mapped {
        SocketAddr::V4(address) => {
            packet.push(0);
            packet.push(1);
            packet.extend_from_slice(&(address.port() ^ (MAGIC_COOKIE >> 16) as u16).to_be_bytes());
            let mut octets = address.ip().octets();
            xor_bytes(&mut octets, &MAGIC_COOKIE.to_be_bytes());
            packet.extend_from_slice(&octets);
        }
        SocketAddr::V6(address) => {
            packet.push(0);
            packet.push(2);
            packet.extend_from_slice(&(address.port() ^ (MAGIC_COOKIE >> 16) as u16).to_be_bytes());
            let mut octets = address.ip().octets();
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(&transaction_id);
            xor_bytes(&mut octets, &mask);
            packet.extend_from_slice(&octets);
        }
    }
    let fingerprint_offset = packet.len();
    packet.extend_from_slice(&ATTR_FINGERPRINT.to_be_bytes());
    packet.extend_from_slice(&4u16.to_be_bytes());
    let fingerprint = crc32(&packet[..fingerprint_offset]) ^ FINGERPRINT_XOR;
    packet.extend_from_slice(&fingerprint.to_be_bytes());
    Ok(packet)
}

/// Decode a successful Binding response for the supplied transaction.
///
/// Responses may omit FINGERPRINT. If present, it must be the final attribute
/// and must contain the correct CRC. Unknown optional attributes are ignored;
/// unknown comprehension-required attributes are rejected.
pub fn decode_binding_success(
    packet: &[u8],
    expected_transaction_id: &TransactionId,
) -> Result<SocketAddr, StunError> {
    let (transaction_id, attrs) = parse_header(packet, BINDING_SUCCESS)?;
    if &transaction_id != expected_transaction_id {
        return Err(StunError::Transaction);
    }
    let mut mapped = None;
    let mut fingerprint_seen = false;
    for attr in attrs {
        let attr = attr?;
        match attr.kind {
            ATTR_XOR_MAPPED_ADDRESS => {
                if mapped.is_some() {
                    return Err(StunError::Format);
                }
                mapped = Some(decode_xor_mapped(attr.value, &transaction_id)?);
            }
            ATTR_FINGERPRINT => check_fingerprint(packet, attr, &mut fingerprint_seen)?,
            kind if kind < 0x8000 => return Err(StunError::UnsupportedAttribute),
            _ => {}
        }
    }
    mapped.ok_or(StunError::Format)
}

#[derive(Clone, Copy)]
struct Attribute<'a> {
    kind: u16,
    value: &'a [u8],
    start: usize,
    end: usize,
}

fn parse_header(
    packet: &[u8],
    expected_type: u16,
) -> Result<(TransactionId, Attrs<'_>), StunError> {
    if packet.len() < HEADER_LEN {
        return Err(StunError::Format);
    }
    let message_type = u16::from_be_bytes([packet[0], packet[1]]);
    let message_len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    let expected_len = HEADER_LEN
        .checked_add(message_len)
        .ok_or(StunError::Format)?;
    if message_type != expected_type
        || message_len & 3 != 0
        || packet.len() != expected_len
        || packet[4..8] != MAGIC_COOKIE.to_be_bytes()
    {
        return Err(StunError::Format);
    }
    let transaction_id: TransactionId = packet
        .get(8..HEADER_LEN)
        .ok_or(StunError::Format)?
        .try_into()
        .map_err(|_| StunError::Format)?;
    Ok((
        transaction_id,
        Attrs {
            packet,
            offset: HEADER_LEN,
        },
    ))
}

struct Attrs<'a> {
    packet: &'a [u8],
    offset: usize,
}

impl<'a> Iterator for Attrs<'a> {
    type Item = Result<Attribute<'a>, StunError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset == self.packet.len() {
            return None;
        }
        let start = self.offset;
        let Some(header_end) = start.checked_add(4) else {
            self.offset = self.packet.len();
            return Some(Err(StunError::Format));
        };
        let Some(header) = self.packet.get(start..header_end) else {
            self.offset = self.packet.len();
            return Some(Err(StunError::Format));
        };
        let kind = u16::from_be_bytes([header[0], header[1]]);
        let len = usize::from(u16::from_be_bytes([header[2], header[3]]));
        let Some(value_end) = header_end.checked_add(len) else {
            self.offset = self.packet.len();
            return Some(Err(StunError::Format));
        };
        let Some(padded_len) = len.checked_add(3).map(|n| n & !3) else {
            self.offset = self.packet.len();
            return Some(Err(StunError::Format));
        };
        let Some(end) = header_end.checked_add(padded_len) else {
            self.offset = self.packet.len();
            return Some(Err(StunError::Format));
        };
        let (Some(value), Some(padding)) = (
            self.packet.get(header_end..value_end),
            self.packet.get(value_end..end),
        ) else {
            self.offset = self.packet.len();
            return Some(Err(StunError::Format));
        };
        if padding.iter().any(|byte| *byte != 0) {
            self.offset = self.packet.len();
            return Some(Err(StunError::Format));
        }
        self.offset = end;
        Some(Ok(Attribute {
            kind,
            value,
            start,
            end,
        }))
    }
}

fn check_fingerprint(packet: &[u8], attr: Attribute<'_>, seen: &mut bool) -> Result<(), StunError> {
    if *seen || attr.value.len() != 4 || attr.end != packet.len() {
        return Err(StunError::Fingerprint);
    }
    *seen = true;
    let expected = crc32(&packet[..attr.start]) ^ FINGERPRINT_XOR;
    let actual = u32::from_be_bytes(attr.value.try_into().map_err(|_| StunError::Fingerprint)?);
    if actual != expected {
        return Err(StunError::Fingerprint);
    }
    Ok(())
}

fn decode_xor_mapped(
    value: &[u8],
    transaction_id: &TransactionId,
) -> Result<SocketAddr, StunError> {
    if value.len() < 4 || value[0] != 0 {
        return Err(StunError::Format);
    }
    let port = u16::from_be_bytes([value[2], value[3]]) ^ (MAGIC_COOKIE >> 16) as u16;
    match value[1] {
        1 if value.len() == 8 => {
            let mut octets: [u8; 4] = value[4..8].try_into().map_err(|_| StunError::Format)?;
            xor_bytes(&mut octets, &MAGIC_COOKIE.to_be_bytes());
            Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(octets)), port))
        }
        2 if value.len() == 20 => {
            let mut octets: [u8; 16] = value[4..20].try_into().map_err(|_| StunError::Format)?;
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(transaction_id);
            xor_bytes(&mut octets, &mask);
            Ok(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(octets),
                port,
                0,
                0,
            )))
        }
        _ => Err(StunError::Format),
    }
}

fn write_header(packet: &mut [u8], message_type: u16, message_len: u16, txid: &TransactionId) {
    packet[0..2].copy_from_slice(&message_type.to_be_bytes());
    packet[2..4].copy_from_slice(&message_len.to_be_bytes());
    packet[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    packet[8..20].copy_from_slice(txid);
}

fn xor_bytes<const N: usize>(bytes: &mut [u8; N], mask: &[u8; N]) {
    for (byte, mask_byte) in bytes.iter_mut().zip(mask) {
        *byte ^= *mask_byte;
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let low_bit = crc & 1;
            crc >>= 1;
            if low_bit != 0 {
                crc ^= 0xedb8_8320;
            }
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::net::{SocketAddr, SocketAddrV4, SocketAddrV6};

    const TXID: TransactionId = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];

    #[test]
    fn binding_request_round_trip_checks_fingerprint() {
        let request = encode_binding_request(&TXID);
        assert_eq!(decode_binding_request(&request), Ok(TXID));

        let mut tampered = request;
        tampered[24] ^= 1;
        assert_eq!(
            decode_binding_request(&tampered),
            Err(StunError::Fingerprint)
        );
    }

    #[test]
    fn ipv4_and_ipv6_xor_mapped_round_trip() {
        for address in [
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 12), 45000)),
            SocketAddr::V6(SocketAddrV6::new(
                "2001:db8::1234".parse().unwrap(),
                45001,
                0,
                0,
            )),
        ] {
            let response = encode_binding_success(TXID, address).unwrap();
            assert_eq!(decode_binding_success(&response, &TXID), Ok(address));
        }
    }

    #[test]
    fn response_fingerprint_is_optional_but_checked_when_present() {
        let response =
            encode_binding_success(TXID, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3478))
                .unwrap();
        assert_eq!(
            decode_binding_success(&response, &TXID).unwrap().port(),
            3478
        );

        let mut without_fingerprint = response[..response.len() - 8].to_vec();
        without_fingerprint[2..4].copy_from_slice(&12u16.to_be_bytes());
        assert!(decode_binding_success(&without_fingerprint, &TXID).is_ok());

        let mut tampered = response;
        tampered[36] ^= 1;
        assert_eq!(
            decode_binding_success(&tampered, &TXID),
            Err(StunError::Fingerprint)
        );
    }

    #[test]
    fn rejects_wrong_transaction_unknown_required_and_malformed_offsets() {
        let response =
            encode_binding_success(TXID, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3478))
                .unwrap();
        let other = [0u8; 12];
        assert_eq!(
            decode_binding_success(&response, &other),
            Err(StunError::Transaction)
        );

        let mut unknown = response[..32].to_vec();
        unknown.extend_from_slice(&[0, 3, 0, 0]); // Unknown comprehension-required attribute.
        unknown.extend_from_slice(&response[32..]);
        let message_len = (unknown.len() - HEADER_LEN) as u16;
        unknown[2..4].copy_from_slice(&message_len.to_be_bytes());
        // FINGERPRINT was no longer final, so recompute its valid checksum.
        let fp_offset = unknown.len() - 8;
        let fingerprint = crc32(&unknown[..fp_offset]) ^ FINGERPRINT_XOR;
        unknown[fp_offset + 4..].copy_from_slice(&fingerprint.to_be_bytes());
        assert_eq!(
            decode_binding_success(&unknown, &TXID),
            Err(StunError::UnsupportedAttribute)
        );

        let mut truncated = response;
        truncated[2..4].copy_from_slice(&100u16.to_be_bytes());
        assert_eq!(
            decode_binding_success(&truncated, &TXID),
            Err(StunError::Format)
        );
    }
}
