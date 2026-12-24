//! Whom a node dials: the entries Bitcoin carries (AD-1), and the nodes its operator trusts (AD-4).
//!
//! Entries come from the blocks of the active Bitcoin chain, each living `ENTRY_LIFETIME` blocks from its own; a
//! block that a reorg takes away takes its entries with it. The operator's nodes are permanent: always dialed,
//! never dropped, and outside the node's target and limit (`Weight::Known`).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::Path;

use deflagation::{Addresses, Contact, LinkKey, Ranker, Seen, Weight};

/// How many Bitcoin blocks an on-chain entry lives, from its own (AD-1).
pub const ENTRY_LIFETIME: u32 = 300;

/// Where a link key was seen on chain: the block, its height, and the addresses the entry gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sighting {
    block: [u8; 32],
    height: u32,
    addresses: Addresses,
}

/// The on-chain entries of the active Bitcoin chain (AD-2), by link key.
#[derive(Debug, Default)]
pub struct Entries {
    sightings: BTreeMap<LinkKey, Vec<Sighting>>,
}

impl Entries {
    /// Takes the entries of `block`, connected at `height`.
    pub fn connected(&mut self, block: [u8; 32], height: u32, contacts: &[Contact]) {
        for contact in contacts {
            self.sightings
                .entry(contact.key)
                .or_default()
                .push(Sighting {
                    block,
                    height,
                    addresses: contact.addresses,
                });
        }
        let oldest = height.saturating_sub(ENTRY_LIFETIME);
        self.sightings.retain(|_, sightings| {
            sightings.retain(|sighting| sighting.height >= oldest);
            !sightings.is_empty()
        });
    }

    /// Drops the entries of `block`, disconnected.
    pub fn disconnected(&mut self, block: [u8; 32]) {
        self.sightings.retain(|_, sightings| {
            sightings.retain(|sighting| sighting.block != block);
            !sightings.is_empty()
        });
    }

    /// Each link key's latest entry.
    #[must_use]
    pub fn contacts(&self) -> Vec<Contact> {
        self.sightings
            .iter()
            .filter_map(|(&key, sightings)| {
                let latest = sightings.iter().max_by_key(|sighting| sighting.height)?;
                Some(Contact {
                    addresses: latest.addresses,
                    key,
                })
            })
            .collect()
    }
}

/// Guides the node: it vouches for the operator's nodes and the on-chain entries, and ranks the operator's nodes as
/// known and everyone else alike, until weights come from the chain (NW-7).
#[derive(Debug, Default)]
pub struct Peers {
    trusted: Vec<Contact>,
    entries: Entries,
}

impl Peers {
    /// Peers with the operator's `trusted` nodes and no entries yet.
    #[must_use]
    pub const fn new(trusted: Vec<Contact>) -> Self {
        Self {
            trusted,
            entries: Entries {
                sightings: BTreeMap::new(),
            },
        }
    }

    /// The operator's nodes.
    #[must_use]
    pub fn trusted(&self) -> &[Contact] {
        &self.trusted
    }

    /// The on-chain entries, to feed from Bitcoin.
    pub const fn entries_mut(&mut self) -> &mut Entries {
        &mut self.entries
    }
}

impl Ranker for Peers {
    fn contacts(&self) -> Vec<Contact> {
        let mut contacts = self.trusted.clone();
        contacts.extend(
            self.entries
                .contacts()
                .into_iter()
                .filter(|entry| !self.trusted.iter().any(|trusted| trusted.key == entry.key)),
        );
        contacts
    }

    fn observe(&mut self, _: Seen) {}

    fn weight(&self, key: &LinkKey) -> Weight {
        if self.trusted.iter().any(|trusted| &trusted.key == key) {
            Weight::Known
        } else {
            Weight::Measured(0)
        }
    }
}

/// A line of a trusted-nodes file that does not read.
#[derive(Debug)]
pub struct BadLine {
    /// Its number, from 1.
    pub line: usize,
    /// What is wrong with it.
    pub reason: &'static str,
}

impl fmt::Display for BadLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.reason)
    }
}

impl std::error::Error for BadLine {}

/// Reads the operator's nodes: one per line, `<link key, 64 hex digits>@<address>[,<address>]`, an IPv4 address, an
/// IPv6 one or one of each, such as `5f…e1@203.0.113.7:4040,[2001:db8::7]:4040`. Blank lines and those starting with `#` are skipped.
///
/// # Errors
///
/// The first line that does not read.
pub fn parse_trusted(text: &str) -> Result<Vec<Contact>, BadLine> {
    let mut contacts = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |reason| BadLine {
            line: index + 1,
            reason,
        };
        let (key, list) = line
            .split_once('@')
            .ok_or_else(|| bad("expected <link key>@<address>[,<address>]"))?;
        let key = parse_key(key).ok_or_else(|| bad("the link key is not 64 hex digits"))?;
        let mut addresses = Addresses::NONE;
        for address in list.split(',') {
            let address: SocketAddr = address
                .trim()
                .parse()
                .map_err(|_| bad("an address is not <ip>:<port>"))?;
            let one = Addresses::from(address);
            if (one.v4.is_some() && addresses.v4.is_some())
                || (one.v6.is_some() && addresses.v6.is_some())
            {
                return Err(bad("at most one IPv4 and one IPv6 address"));
            }
            addresses.v4 = addresses.v4.or(one.v4);
            addresses.v6 = addresses.v6.or(one.v6);
        }
        contacts.push(Contact { addresses, key });
    }
    Ok(contacts)
}

/// Reads the operator's nodes from the file at `path`, as [`parse_trusted`] does.
///
/// # Errors
///
/// If the file cannot be read, or a line does not read.
pub fn load_trusted(path: &Path) -> io::Result<Vec<Contact>> {
    let text = fs::read_to_string(path)?;
    parse_trusted(&text).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: {error}", path.display()),
        )
    })
}

/// A secret of the node of `N` bytes, kept at `path`: read if the file is there, made and written (readable by its
/// owner only) if not, so that the node keeps its key across restarts: its link key (32 bytes), which its operator's
/// other nodes trust, and its BFT key (56), which a seal chain names.
///
/// # Errors
///
/// If the file cannot be read or written, or does not hold `N` bytes.
pub fn load_or_create_secret<const N: usize>(path: &Path) -> io::Result<[u8; N]> {
    match fs::read(path) {
        Ok(bytes) => bytes.try_into().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: this secret is {N} bytes", path.display()),
            )
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut rng: rand::rngs::StdRng = rand::make_rng();
            let mut secret = [0; N];
            rand::Rng::fill_bytes(&mut rng, &mut secret);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            write_private(path, &secret)?;
            Ok(secret)
        }
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::write(path, bytes)
}

fn parse_key(hex: &str) -> Option<LinkKey> {
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut key = [0; 32];
    for (byte, pair) in key.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contact(n: u8, port: u16) -> Contact {
        Contact {
            addresses: Addresses::from(SocketAddr::from(([10, 0, 0, n], port))),
            key: [n; 32],
        }
    }

    #[test]
    fn an_entry_lives_its_lifetime_from_its_block() {
        let mut entries = Entries::default();
        entries.connected([1; 32], 10, &[contact(1, 1)]);
        entries.connected([2; 32], 10 + ENTRY_LIFETIME, &[]);
        assert_eq!(entries.contacts(), vec![contact(1, 1)]);
        entries.connected([3; 32], 11 + ENTRY_LIFETIME, &[]);
        assert_eq!(entries.contacts(), Vec::new());
    }

    #[test]
    fn a_disconnected_block_takes_its_entries_and_leaves_earlier_ones() {
        let mut entries = Entries::default();
        entries.connected([1; 32], 1, &[contact(1, 1)]);
        entries.connected([2; 32], 2, &[contact(1, 2), contact(2, 2)]);
        assert_eq!(entries.contacts(), vec![contact(1, 2), contact(2, 2)]);
        entries.disconnected([2; 32]);
        assert_eq!(entries.contacts(), vec![contact(1, 1)]);
    }

    #[test]
    fn the_operators_nodes_are_known_and_come_first() {
        let mut peers = Peers::new(vec![contact(1, 1)]);
        peers
            .entries_mut()
            .connected([1; 32], 1, &[contact(1, 9), contact(2, 2)]);
        assert_eq!(peers.contacts(), vec![contact(1, 1), contact(2, 2)]);
        assert_eq!(peers.weight(&[1; 32]), Weight::Known);
        assert_eq!(peers.weight(&[2; 32]), Weight::Measured(0));
    }

    #[test]
    fn a_trusted_file_reads_key_at_address_lines() {
        let key = "01".repeat(32);
        let text = format!("# ours\n\n{key}@10.0.0.1:1\n  {key}@[::1]:2 , 10.0.0.1:1 \n");
        let contacts = parse_trusted(&text).unwrap();
        assert_eq!(
            contacts,
            vec![
                contact(1, 1),
                Contact {
                    addresses: Addresses {
                        v4: Some("10.0.0.1:1".parse().unwrap()),
                        v6: Some("[::1]:2".parse().unwrap()),
                    },
                    key: [1; 32]
                }
            ]
        );
        for (text, line) in [
            ("nokey", 1),
            ("# fine\nab@10.0.0.1:1", 2),
            (&format!("{key}@nowhere")[..], 1),
            (&format!("{key}@10.0.0.1:1,10.0.0.2:1")[..], 1),
        ] {
            assert_eq!(parse_trusted(text).unwrap_err().line, line, "{text}");
        }
    }

    #[test]
    fn a_secret_is_made_once_and_kept() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("node").join("link.key");
        let made: [u8; 32] = load_or_create_secret(&path).unwrap();
        assert_eq!(load_or_create_secret(&path).unwrap(), made);
        fs::write(&path, [0; 31]).unwrap();
        assert!(load_or_create_secret::<32>(&path).is_err());
    }
}
