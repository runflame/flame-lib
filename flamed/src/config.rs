//! `flamed.toml`: one node's local policy, in one file.
//!
//! Its top-level keys are the store's ([`flamestore::NodeConfig`]): where the data lives, where wallets' JSON-RPC
//! listens, the fee floor, checkpoints. `[links]` is how the node links to others, and `[bitcoin]`, if there, the
//! Bitcoin peer its own Bitcoin node follows. Each section refuses keys it does not know.
//!
//! The node's two secrets are not in it: they live in the data directory, made on first start and kept
//! ([`Config::settings`]).

use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use deflagation::{Addresses, Contact};
use deflagation_bft::timeout::{FILTERS, Filter};
use flamestore::NodeConfig;
use serde::Deserialize;

use crate::Settings;
use crate::peering::{load_or_create_secret, parse_trusted};
use crate::snapshots;

/// The timeout filter a node uses when its file names none: the fixed timeout every node had before filtering.
pub const DEFAULT_FILTER: &str = "fixed";

/// A node's `flamed.toml`, read.
#[derive(Debug, Clone)]
pub struct Config {
    /// The store's part: the file's top-level keys.
    pub store: NodeConfig,
    /// `[links]`.
    pub links: Links,
    /// `[bitcoin]`: none if the file has no such section, and then the node has no Bitcoin node and no sessions.
    #[cfg(feature = "btc-embedded")]
    pub bitcoin: Option<Bitcoin>,
}

/// `[links]`: how the node links to others.
#[derive(Debug, Clone)]
pub struct Links {
    /// The socket it links over, `listen`.
    pub listen: SocketAddr,
    /// Where others reach it, `advertise`: at most one IPv4 and one IPv6 address. None if the list is empty or
    /// absent: then the socket's address, unless bound to all interfaces ([`Settings::advertise`]).
    pub advertise: Option<Addresses>,
    /// Its operator's other nodes and the nodes it trusts, `trusted`: `<link key hex>@<address>[,<address>]` each.
    pub trusted: Vec<Contact>,
    /// How it sets its timeout, `filter`: a name from [`FILTERS`], [`DEFAULT_FILTER`] if absent.
    pub filter: Filter,
    /// How far apart the finalized blocks it serves snapshots of are, `snapshot_every`; [`snapshots::EVERY`] if
    /// absent.
    pub snapshot_every: u64,
    /// Whether, at genesis, it starts from a peer's snapshot, `from_snapshot`; no if absent.
    pub from_snapshot: bool,
}

/// `[bitcoin]`: the Bitcoin peer the node's own Bitcoin node follows.
#[cfg(feature = "btc-embedded")]
#[derive(Debug, Clone)]
pub struct Bitcoin {
    /// `network`: `bitcoin`, `testnet`, `testnet4`, `signet` or `regtest`.
    pub network: flame_btc::bitcoin::Network,
    /// `peer`: where the peer listens for Bitcoin P2P.
    pub peer: SocketAddr,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLinks {
    listen: SocketAddr,
    #[serde(default)]
    advertise: Vec<SocketAddr>,
    #[serde(default)]
    trusted: Vec<String>,
    #[serde(default)]
    filter: Option<String>,
    #[serde(default)]
    snapshot_every: Option<u64>,
    #[serde(default)]
    from_snapshot: bool,
}

#[cfg(feature = "btc-embedded")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBitcoin {
    network: String,
    peer: SocketAddr,
}

/// Where in the data directory the node keeps its link key secret.
pub const LINK_KEY_FILE: &str = "link.key";
/// Where in the data directory the node keeps its BFT secret.
pub const MINTER_KEY_FILE: &str = "minter.key";

impl Config {
    /// Reads one from disk.
    ///
    /// # Errors
    ///
    /// If the file does not read, or says something this node does not take.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&text)
    }

    /// Reads one from the text of a file.
    ///
    /// # Errors
    ///
    /// If it says something this node does not take.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut table: toml::Table = toml::from_str(text)?;
        let links = table.remove("links").ok_or(ConfigError::NoLinks)?;
        #[cfg(feature = "btc-embedded")]
        let bitcoin = table
            .remove("bitcoin")
            .map(|bitcoin| {
                bitcoin
                    .try_into()
                    .map_err(ConfigError::from)
                    .and_then(Bitcoin::read)
            })
            .transpose()?;
        #[cfg(not(feature = "btc-embedded"))]
        if table.contains_key("bitcoin") {
            return Err(ConfigError::NoBitcoinNode);
        }
        Ok(Self {
            store: NodeConfig::from_table(table)?,
            links: Links::read(links.try_into()?)?,
            #[cfg(feature = "btc-embedded")]
            bitcoin,
        })
    }

    /// How the node runs: its links as the file says, and its two secrets from the data directory, each made and
    /// written there, readable by its owner alone, if it is not there yet.
    ///
    /// # Errors
    ///
    /// If a secret does not read, or cannot be written.
    pub fn settings(&self) -> io::Result<Settings> {
        let links = &self.links;
        Ok(Settings {
            listen: links.listen,
            advertise: links.advertise,
            trusted: links.trusted.clone(),
            secret: Some(load_or_create_secret(&self.link_key_path())?),
            minter: Some(load_or_create_secret(&self.minter_key_path())?),
            filter: links.filter,
            snapshot_every: links.snapshot_every,
            from_snapshot: links.from_snapshot,
        })
    }

    /// Where the node keeps its link key secret.
    #[must_use]
    pub fn link_key_path(&self) -> PathBuf {
        self.store.data_dir.join(LINK_KEY_FILE)
    }

    /// Where the node keeps its BFT secret.
    #[must_use]
    pub fn minter_key_path(&self) -> PathBuf {
        self.store.data_dir.join(MINTER_KEY_FILE)
    }
}

impl Links {
    fn read(raw: RawLinks) -> Result<Self, ConfigError> {
        let mut advertise = Addresses::NONE;
        for address in raw.advertise {
            let one = Addresses::from(address);
            if (one.v4.is_some() && advertise.v4.is_some())
                || (one.v6.is_some() && advertise.v6.is_some())
            {
                return Err(ConfigError::Advertise(address));
            }
            advertise.v4 = advertise.v4.or(one.v4);
            advertise.v6 = advertise.v6.or(one.v6);
        }
        let mut trusted = Vec::with_capacity(raw.trusted.len());
        for (index, entry) in raw.trusted.iter().enumerate() {
            match parse_trusted(entry) {
                Ok(contacts) if contacts.len() == 1 => trusted.extend(contacts),
                Ok(_) => {
                    return Err(ConfigError::Trusted {
                        index,
                        reason: "not one `<key>@<address>[,<address>]`",
                    });
                }
                Err(error) => {
                    return Err(ConfigError::Trusted {
                        index,
                        reason: error.reason,
                    });
                }
            }
        }
        let name = raw.filter.as_deref().unwrap_or(DEFAULT_FILTER);
        let filter = FILTERS
            .iter()
            .find(|(known, _)| *known == name)
            .map(|&(_, filter)| filter)
            .ok_or_else(|| ConfigError::Filter(name.to_owned()))?;
        let snapshot_every = raw.snapshot_every.unwrap_or(snapshots::EVERY);
        if snapshot_every == 0 {
            return Err(ConfigError::SnapshotEvery);
        }
        Ok(Self {
            listen: raw.listen,
            advertise: (!advertise.is_empty()).then_some(advertise),
            trusted,
            filter,
            snapshot_every,
            from_snapshot: raw.from_snapshot,
        })
    }
}

#[cfg(feature = "btc-embedded")]
impl Bitcoin {
    fn read(raw: RawBitcoin) -> Result<Self, ConfigError> {
        Ok(Self {
            network: raw
                .network
                .parse()
                .map_err(|_| ConfigError::BitcoinNetwork(raw.network))?,
            peer: raw.peer,
        })
    }
}

/// A `flamed.toml` this node does not take.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file itself.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        source: io::Error,
    },
    /// Its TOML, or a key a section does not know.
    #[error(transparent)]
    Toml(#[from] toml::de::Error),
    /// The store's part.
    #[error(transparent)]
    Store(#[from] flamestore::config::ConfigError),
    /// No `[links]`.
    #[error("[links] is missing: a node needs at least `listen`")]
    NoLinks,
    /// A second address of one family.
    #[error(
        "[links] advertise: {0} is a second address of its family; give at most one IPv4 and one IPv6"
    )]
    Advertise(SocketAddr),
    /// A trusted node it cannot read.
    #[error("[links] trusted, entry {index} (from 0): {reason}")]
    Trusted {
        /// Its place in the list.
        index: usize,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A filter of no such name.
    #[error("[links] filter: no filter {0:?}; the filters are {names}", names = filter_names())]
    Filter(String),
    /// Snapshots zero blocks apart.
    #[error("[links] snapshot_every must be at least 1; omit it for the default")]
    SnapshotEvery,
    /// A Bitcoin network of no such name.
    #[error(
        "[bitcoin] network: no network {0:?}; the networks are bitcoin, testnet, testnet4, signet, regtest"
    )]
    BitcoinNetwork(String),
    /// `[bitcoin]` in a build with no Bitcoin node.
    #[error("[bitcoin]: this flamed is built without its Bitcoin node (feature `btc-embedded`)")]
    NoBitcoinNode,
}

fn filter_names() -> String {
    FILTERS
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";

    fn minimal() -> String {
        "data_dir = \"./data\"\nrpc_bind = \"127.0.0.1:8545\"\n\n[links]\nlisten = \"[::]:7740\"\n"
            .to_owned()
    }

    #[test]
    fn a_minimal_file_takes_the_defaults() {
        let config = Config::parse(&minimal()).unwrap();
        assert_eq!(config.store.data_dir, PathBuf::from("./data"));
        assert_eq!(config.store.rpc_bind, "127.0.0.1:8545".parse().unwrap());
        assert_eq!(config.links.listen, "[::]:7740".parse().unwrap());
        assert_eq!(config.links.advertise, None);
        assert!(config.links.trusted.is_empty());
        assert_eq!(config.links.filter, FILTERS[0].1);
        assert_eq!(config.links.snapshot_every, snapshots::EVERY);
        assert!(!config.links.from_snapshot);
        #[cfg(feature = "btc-embedded")]
        assert!(config.bitcoin.is_none());
    }

    #[test]
    fn a_full_file_reads_every_section() {
        let text = format!(
            "data_dir = \"/var/lib/flamed\"\ngenesis = \"/etc/flamed/genesis.json\"\nrpc_bind = \"127.0.0.1:8545\"\n\
             minimum_fee = 7\ncheckpoint_blocks = 10\n\n\
             [links]\nlisten = \"0.0.0.0:7740\"\nadvertise = [\"203.0.113.1:7740\", \"[2001:db8::1]:7740\"]\n\
             trusted = [\"{KEY}@10.0.0.1:1\", \"{KEY}@[::1]:2,10.0.0.1:1\"]\nfilter = \"box32\"\n\
             snapshot_every = 12\nfrom_snapshot = true\n\n\
             [bitcoin]\nnetwork = \"testnet4\"\npeer = \"127.0.0.1:48333\"\n"
        );
        #[cfg(not(feature = "btc-embedded"))]
        let text = text.split("[bitcoin]").next().unwrap().to_owned();
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.store.minimum_fee, 7);
        assert_eq!(config.store.checkpoint_blocks, 10);
        assert_eq!(
            config.store.genesis_path(),
            PathBuf::from("/etc/flamed/genesis.json")
        );
        assert_eq!(
            config.links.advertise,
            Some(Addresses {
                v4: Some("203.0.113.1:7740".parse().unwrap()),
                v6: Some("[2001:db8::1]:7740".parse().unwrap()),
            })
        );
        assert_eq!(config.links.trusted.len(), 2);
        assert_eq!(config.links.trusted[0].key, [1; 32]);
        assert_eq!(
            config.links.trusted[1].addresses,
            Addresses {
                v4: Some("10.0.0.1:1".parse().unwrap()),
                v6: Some("[::1]:2".parse().unwrap()),
            }
        );
        assert_eq!(config.links.filter, FILTERS[2].1);
        assert_eq!(config.links.snapshot_every, 12);
        assert!(config.links.from_snapshot);
        #[cfg(feature = "btc-embedded")]
        {
            let bitcoin = config.bitcoin.unwrap();
            assert_eq!(bitcoin.network, flame_btc::bitcoin::Network::Testnet4);
            assert_eq!(bitcoin.peer, "127.0.0.1:48333".parse().unwrap());
        }
    }

    #[test]
    fn unknown_keys_are_refused_in_every_section() {
        for text in [
            minimal().replace("[links]", "block_interval_secs = 5\n\n[links]"),
            format!("{}listen_too = 1\n", minimal()),
            format!(
                "{}\n[bitcoin]\nnetwork = \"regtest\"\npeer = \"127.0.0.1:1\"\nrpc = 1\n",
                minimal()
            ),
            format!("{}\n[control]\nbind = \"127.0.0.1:1\"\n", minimal()),
        ] {
            assert!(Config::parse(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_file_without_links_is_refused() {
        let text = "data_dir = \"./data\"\nrpc_bind = \"127.0.0.1:8545\"\n";
        assert!(matches!(Config::parse(text), Err(ConfigError::NoLinks)));
    }

    #[test]
    fn at_most_one_address_of_each_family_is_advertised() {
        let text =
            minimal() + "advertise = [\"203.0.113.1:1\", \"[2001:db8::1]:1\", \"203.0.113.2:1\"]\n";
        assert!(matches!(
            Config::parse(&text),
            Err(ConfigError::Advertise(address)) if address == "203.0.113.2:1".parse().unwrap()
        ));
    }

    #[test]
    fn a_bad_trusted_entry_is_named_by_its_place() {
        for (entry, index) in [
            (format!("[\"{KEY}@10.0.0.1:1\", \"nokey\"]"), 1),
            (format!("[\"{KEY}@nowhere\"]"), 0),
            (format!("[\"{KEY}@10.0.0.1:1\\n{KEY}@10.0.0.2:1\"]"), 0),
            ("[\"\"]".to_owned(), 0),
        ] {
            let text = format!("{}trusted = {entry}\n", minimal());
            assert!(
                matches!(Config::parse(&text), Err(ConfigError::Trusted { index: got, .. }) if got == index),
                "{entry}"
            );
        }
    }

    #[test]
    fn a_filter_must_be_one_of_the_list() {
        let text = minimal() + "filter = \"box17\"\n";
        let error = Config::parse(&text).unwrap_err();
        assert!(matches!(&error, ConfigError::Filter(name) if name == "box17"));
        assert!(error.to_string().contains("box32"), "{error}");
    }

    #[test]
    fn snapshots_zero_blocks_apart_are_refused() {
        let text = minimal() + "snapshot_every = 0\n";
        assert!(matches!(
            Config::parse(&text),
            Err(ConfigError::SnapshotEvery)
        ));
    }

    #[cfg(feature = "btc-embedded")]
    #[test]
    fn an_unknown_bitcoin_network_is_refused() {
        let text = minimal() + "\n[bitcoin]\nnetwork = \"mainnet\"\npeer = \"127.0.0.1:8333\"\n";
        assert!(matches!(
            Config::parse(&text),
            Err(ConfigError::BitcoinNetwork(name)) if name == "mainnet"
        ));
    }

    #[test]
    fn the_secrets_are_made_once_and_kept_in_the_data_directory() {
        let dir = tempfile::TempDir::new().unwrap();
        let text = minimal().replace("./data", &dir.path().join("data").display().to_string());
        let config = Config::parse(&text).unwrap();
        let first = config.settings().unwrap();
        let again = config.settings().unwrap();
        assert_eq!(first.secret, again.secret);
        assert_eq!(first.minter, again.minter);
        assert!(config.link_key_path().exists());
        assert!(config.minter_key_path().exists());
    }
}
