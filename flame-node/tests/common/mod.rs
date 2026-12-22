//! What the node tests share: a `flamed` chain for each node on one genesis, how a node runs, waiting, and the
//! stand-in `TEST` entries that carry a node's contact on Bitcoin.

#![allow(dead_code, reason = "each test uses its own part")]

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::path::{Path, PathBuf};
use std::time::Duration;

use deflagation::{Addresses, Contact};
use deflagation_bft::timeout::{Filter, START};
use flame_btc::bitcoin::opcodes::all::OP_RETURN;
use flame_btc::bitcoin::script::{Builder, PushBytes};
use flame_btc::bitcoin::{Amount, Transaction, TxOut};
use flame_node::Settings;
use flamed::NodeConfig;
use flamed::config::{ChainParamsFile, NetworkName};
use tokio::time::{Instant, sleep};

pub const PATIENCE: Duration = Duration::from_secs(30);

pub fn genesis(dir: &Path) -> PathBuf {
    let path = dir.join("genesis.json");
    let params = ChainParamsFile {
        version: 1,
        network: NetworkName::Testnet,
        storage: Default::default(),
        limits: Default::default(),
        genesis: Vec::new(),
    };
    flamed::genesis::write(&params, &path).expect("derive genesis.json");
    path
}

pub fn config(root: &Path, name: &str, genesis: &Path) -> NodeConfig {
    NodeConfig {
        data_dir: root.join(name),
        genesis: Some(genesis.to_path_buf()),
        rpc_bind: "127.0.0.1:0".parse().expect("a literal address"),
        block_interval_secs: 1,
        minimum_fee: 0,
        indexer_dir: None,
        checkpoint_blocks: 1_000,
    }
}

pub fn local() -> SocketAddr {
    "127.0.0.1:0".parse().expect("a literal address")
}

/// How a test node runs, on `listen`, seen at `advertise`.
pub fn settings(listen: SocketAddr, advertise: Option<Addresses>) -> Settings {
    Settings {
        listen,
        advertise,
        trusted: Vec::new(),
        secret: None,
        minter: None,
        filter: Filter::Fixed(START),
        snapshot_every: flame_node::snapshots::EVERY,
        from_snapshot: false,
    }
}

/// Waits, up to [`PATIENCE`], until `done`.
pub async fn until(what: impl Fn() -> String, done: impl FnMut() -> bool) {
    until_within(PATIENCE, what, done).await;
}

/// Waits, up to `patience`, until `done`.
pub async fn until_within(
    patience: Duration,
    what: impl Fn() -> String,
    mut done: impl FnMut() -> bool,
) {
    let deadline = Instant::now() + patience;
    while !done() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting until {}",
            what()
        );
        sleep(Duration::from_millis(50)).await;
    }
}

/// A stand-in layout for entries until the real one is settled: `OP_RETURN "TEST" ‖ link_key (32) ‖ ipv4 (4) ‖
/// port (2) ‖ ipv6 (16) ‖ port (2)`, the addresses as NW-4 has them.
pub fn test_entry(contact: Contact) -> TxOut {
    let addresses = contact.addresses;
    let payload = [
        &b"TEST"[..],
        &contact.key,
        &addresses.v4.map_or([0; 4], |v4| v4.ip().octets()),
        &addresses.v4.map_or(0, |v4| v4.port()).to_be_bytes(),
        &addresses.v6.map_or([0; 16], |v6| v6.ip().octets()),
        &addresses.v6.map_or(0, |v6| v6.port()).to_be_bytes(),
    ]
    .concat();
    TxOut {
        value: Amount::ZERO,
        script_pubkey: Builder::new()
            .push_opcode(OP_RETURN)
            .push_slice(<&PushBytes>::try_from(&payload[..]).unwrap())
            .into_script(),
    }
}

pub fn read_test_entries(tx: &Transaction) -> Vec<Contact> {
    tx.output
        .iter()
        .filter_map(|output| {
            let script = output.script_pubkey.as_bytes();
            let payload = script.strip_prefix(&[OP_RETURN.to_u8(), 60][..])?;
            let payload = payload.strip_prefix(b"TEST")?;
            let key = payload.get(..32)?.try_into().ok()?;
            let v4 = Ipv4Addr::from(<[u8; 4]>::try_from(payload.get(32..36)?).ok()?);
            let v4_port = u16::from_be_bytes(payload.get(36..38)?.try_into().ok()?);
            let v6 = Ipv6Addr::from(<[u8; 16]>::try_from(payload.get(38..54)?).ok()?);
            let v6_port = u16::from_be_bytes(payload.get(54..56)?.try_into().ok()?);
            Some(Contact {
                addresses: Addresses {
                    v4: (v4_port != 0).then_some(SocketAddrV4::new(v4, v4_port)),
                    v6: (v6_port != 0).then_some(SocketAddrV6::new(v6, v6_port, 0, 0)),
                },
                key,
            })
        })
        .collect()
}
