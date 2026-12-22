//! What goes on the wire: addresses and region records.
//!
//! An address is `ip (16) ‖ port (2, BE)`, IPv4 mapped into IPv6: where a punch says to dial (PN-2). Where a node
//! accepts links is `ipv4 (4) ‖ port (2, BE) ‖ ipv6 (16) ‖ port (2, BE)`, each all zeros if it has none there
//! (NW-5). A record is the one of AD-5:
//!
//! ```text
//! link_key (32) ‖ addresses (24) ‖ state (1) ‖ age (2, LE, seconds) ‖ count (2, LE) ‖ count × peer link_key (32)
//! ```

use alloc::vec::Vec;
use core::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

use crate::{Addresses, Contact, LinkKey};

/// The length of an address on the wire.
pub(crate) const ADDRESS_LEN: usize = 18;
/// The length of where a node accepts links on the wire.
pub(crate) const ADDRESSES_LEN: usize = 24;
/// The length of a link key on the wire.
const KEY_LEN: usize = 32;

/// How loaded a node is (NW-8), from least to most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    /// It takes callers and does not shed load.
    Open = 0,
    /// It takes callers but sheds load.
    Burdened = 1,
    /// It has reached its limit of links.
    Closed = 2,
}

/// What a node says about one node (AD-5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    /// The node's link key.
    pub key: LinkKey,
    /// Where the node accepts links; none if it accepts none, reached only through its peers (PN-1).
    pub addresses: Addresses,
    /// How loaded it is.
    pub state: State,
    /// How old the record is, in seconds.
    pub age: u16,
    /// The link keys of its peers.
    pub peers: Vec<LinkKey>,
}

impl Record {
    /// What it takes to dial the node, if it accepts links.
    pub(crate) fn contact(&self) -> Option<Contact> {
        (!self.addresses.is_empty()).then_some(Contact {
            addresses: self.addresses,
            key: self.key,
        })
    }
}

pub(crate) fn encode_address(address: SocketAddr) -> [u8; ADDRESS_LEN] {
    let ip = match address {
        SocketAddr::V4(v4) => v4.ip().to_ipv6_mapped(),
        SocketAddr::V6(v6) => *v6.ip(),
    };
    let mut bytes = [0; ADDRESS_LEN];
    bytes[..16].copy_from_slice(&ip.octets());
    bytes[16..].copy_from_slice(&address.port().to_be_bytes());
    bytes
}

/// An address from exactly [`ADDRESS_LEN`] bytes; `None` for the all-zero one, of a node that accepts no links.
pub(crate) fn decode_address(bytes: &[u8]) -> Option<SocketAddr> {
    let bytes: &[u8; ADDRESS_LEN] = bytes.try_into().ok()?;
    let octets: [u8; 16] = bytes[..16].try_into().ok()?;
    let port = u16::from_be_bytes([bytes[16], bytes[17]]);
    let ip = Ipv6Addr::from(octets);
    if ip.is_unspecified() && port == 0 {
        return None;
    }
    Some(match ip.to_ipv4_mapped() {
        Some(v4) => SocketAddr::from((v4, port)),
        None => SocketAddr::from((ip, port)),
    })
}

pub(crate) fn encode_addresses(addresses: Addresses) -> [u8; ADDRESSES_LEN] {
    let mut bytes = [0; ADDRESSES_LEN];
    if let Some(v4) = addresses.v4 {
        bytes[..4].copy_from_slice(&v4.ip().octets());
        bytes[4..6].copy_from_slice(&v4.port().to_be_bytes());
    }
    if let Some(v6) = addresses.v6 {
        bytes[6..22].copy_from_slice(&v6.ip().octets());
        bytes[22..].copy_from_slice(&v6.port().to_be_bytes());
    }
    bytes
}

/// Where a node accepts links, from exactly [`ADDRESSES_LEN`] bytes; `None` if the length is wrong. An IPv4
/// address mapped into IPv6 in the IPv6 place is malformed too: it belongs in the IPv4 place.
pub(crate) fn decode_addresses(bytes: &[u8]) -> Option<Addresses> {
    let bytes: &[u8; ADDRESSES_LEN] = bytes.try_into().ok()?;
    let v4 = Ipv4Addr::from(<[u8; 4]>::try_from(&bytes[..4]).ok()?);
    let v4_port = u16::from_be_bytes([bytes[4], bytes[5]]);
    let v6 = Ipv6Addr::from(<[u8; 16]>::try_from(&bytes[6..22]).ok()?);
    let v6_port = u16::from_be_bytes([bytes[22], bytes[23]]);
    if v6.to_ipv4_mapped().is_some() {
        return None;
    }
    Some(Addresses {
        v4: (!v4.is_unspecified() || v4_port != 0).then_some(SocketAddrV4::new(v4, v4_port)),
        v6: (!v6.is_unspecified() || v6_port != 0).then_some(SocketAddrV6::new(v6, v6_port, 0, 0)),
    })
}

/// Appends records to `bytes`.
pub(crate) fn encode_records<'a>(
    bytes: &mut Vec<u8>,
    records: impl IntoIterator<Item = &'a Record>,
) {
    for record in records {
        bytes.extend(record.key);
        bytes.extend(encode_addresses(record.addresses));
        bytes.push(record.state as u8);
        bytes.extend(record.age.to_le_bytes());
        let count = u16::try_from(record.peers.len()).unwrap_or(u16::MAX);
        bytes.extend(count.to_le_bytes());
        for peer in record.peers.iter().take(usize::from(count)) {
            bytes.extend(peer);
        }
    }
}

/// Records, all of `bytes`; `None` if any of them is malformed.
pub(crate) fn decode_records(mut bytes: &[u8]) -> Option<Vec<Record>> {
    const HEAD: usize = KEY_LEN + ADDRESSES_LEN;
    let mut records = Vec::new();
    while !bytes.is_empty() {
        let (head, rest) = bytes.split_at_checked(HEAD + 5)?;
        let key = head[..KEY_LEN].try_into().ok()?;
        let addresses = decode_addresses(&head[KEY_LEN..HEAD])?;
        let state = match head[HEAD] {
            0 => State::Open,
            1 => State::Burdened,
            2 => State::Closed,
            _ => return None,
        };
        let age = u16::from_le_bytes([head[HEAD + 1], head[HEAD + 2]]);
        let count = usize::from(u16::from_le_bytes([head[HEAD + 3], head[HEAD + 4]]));
        let (peers, rest) = rest.split_at_checked(count * KEY_LEN)?;
        let peers = peers.as_chunks::<KEY_LEN>().0.to_vec();
        records.push(Record {
            key,
            addresses,
            state,
            age,
            peers,
        });
        bytes = rest;
    }
    Some(records)
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    #[test]
    fn records_come_back_as_they_went() {
        let a = SocketAddr::from(([127, 0, 0, 1], 1));
        let b = SocketAddr::from(([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1], 2));
        let records = vec![
            Record {
                key: [1; 32],
                addresses: Addresses::from(a),
                state: State::Burdened,
                age: 7,
                peers: vec![[2; 32]],
            },
            Record {
                key: [2; 32],
                addresses: Addresses::from(b),
                state: State::Closed,
                age: 0,
                peers: vec![],
            },
            // A node that accepts links at both.
            Record {
                key: [4; 32],
                addresses: Addresses {
                    v4: Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 4), 4)),
                    v6: Some(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 6, 0, 0)),
                },
                state: State::Open,
                age: 0,
                peers: vec![],
            },
            // A node that accepts no links (PN-1).
            Record {
                key: [3; 32],
                addresses: Addresses::NONE,
                state: State::Open,
                age: 0,
                peers: vec![[1; 32]],
            },
        ];
        let mut bytes = Vec::new();
        encode_records(&mut bytes, &records);
        assert_eq!(decode_records(&bytes), Some(records));
    }

    #[test]
    fn both_addresses_take_their_own_places_and_a_mapped_one_in_the_ipv6_place_is_malformed() {
        let mapped = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 1), 1));
        let bytes = encode_addresses(Addresses::from(mapped));
        assert_eq!(&bytes[..6], &[10, 0, 0, 1, 0, 1]);
        assert_eq!(&bytes[6..], &[0; 18]);
        let mut bytes = [0; ADDRESSES_LEN];
        bytes[6..22].copy_from_slice(&Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped().octets());
        assert_eq!(decode_addresses(&bytes), None);
        assert_eq!(decode_addresses(&[0; ADDRESSES_LEN]), Some(Addresses::NONE));
    }

    #[test]
    fn a_cut_record_is_malformed() {
        let a = SocketAddr::from(([127, 0, 0, 1], 1));
        let mut bytes = Vec::new();
        encode_records(
            &mut bytes,
            &[Record {
                key: [1; 32],
                addresses: Addresses::from(a),
                state: State::Open,
                age: 0,
                peers: vec![[1; 32]],
            }],
        );
        assert_eq!(decode_records(&bytes[..bytes.len() - 1]), None);
    }
}
