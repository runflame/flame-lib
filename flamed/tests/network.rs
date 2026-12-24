//! A network of minters: their burns and BFT keys on a generated regtest chain make them the minters of its sessions,
//! and they mint, notarize and finalize one Flame chain between them. A node that comes late starts from their
//! snapshot, once a block of it is sealed on Bitcoin.

#![cfg(feature = "btc-embedded")]

mod common;

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{config, genesis, read_test_entries, settings, test_entry, until_within};
use deflagation::Addresses;
use deflagation_bft::timeout::Filter;
use flame_btc::bitcoin::absolute::LockTime;
use flame_btc::bitcoin::opcodes::all::OP_RETURN;
use flame_btc::bitcoin::script::{Builder, PushBytes};
use flame_btc::bitcoin::{Amount, Network, OutPoint, Sequence, TxOut};
use flame_btc::generator::{Generator, serve};
use flame_btc::seal::KEY_VIEW;
use flamechain::{Block, BlockHash};
use flamed::bitcoin::BitcoinLink;
use flamed::minters::{Key, Signer};
use flamed::sessions::AHEAD;
use flamed::{FullNode, Settings};
use flamestore::{GenesisFile, Node, SharedNode};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// How many minters the network has.
const MINTERS: u8 = 3;

/// How many Flame blocks every minter must have finalized.
const FINAL: u64 = 3;

/// Long enough for the opening session's timeout, the links, and three heights on a debug build.
const PATIENCE: Duration = Duration::from_secs(90);

/// How long a round waits: short, all minters sharing one machine.
const ROUND: Duration = Duration::from_secs(2);

/// How far apart the blocks the minters keep snapshots of are, in the late node's test: the snapshot is that of
/// height [`EVERY`], offered until the minters keep two later ones.
const EVERY: u64 = 3;

/// What each minter burns, in satoshis.
const BURNED: u64 = 1_000_000;

/// The Bitcoin height the minters' burns are confirmed at.
const BURNED_AT: u32 = 4;

/// The Bitcoin height the burns start at, as early as the minters' keys count: those of the group of a height are the
/// keys as they stood [`KEY_VIEW`] blocks below it.
const START: u32 = BURNED_AT + KEY_VIEW;

/// The Bitcoin height the generator mines to: the block that begins the group of [`START`], the first whose minters
/// the burns make.
const TOP: u32 = START - AHEAD;

/// An `OP_RETURN` output of one push of `parts` joined, carrying `sats`.
fn entry(parts: &[&[u8]], sats: u64) -> TxOut {
    let payload = parts.concat();
    TxOut {
        value: Amount::from_sat(sats),
        script_pubkey: Builder::new()
            .push_opcode(OP_RETURN)
            .push_slice(<&PushBytes>::try_from(&payload[..]).expect("short"))
            .into_script(),
    }
}

/// A burn of [`BURNED`], voting from [`START`] on, for long.
fn burn() -> TxOut {
    entry(
        &[
            b"BURN",
            &[7; 56],
            &START.to_le_bytes(),
            &1_000u16.to_le_bytes(),
        ],
        BURNED,
    )
}

/// The `ID01` entry of `key`.
fn bft_key(key: Key) -> TxOut {
    entry(&[b"ID01", &key], 0)
}

/// The minter secret of `seed`.
fn secret(seed: u8) -> [u8; 56] {
    let mut secret = [seed; 56];
    secret[55] = 0;
    secret
}

/// The block `flamestore` holds at `height`, if any.
fn block_at(chain: &SharedNode, height: u64) -> Option<impl PartialEq + std::fmt::Debug> {
    let chain = chain.lock().expect("no node panics");
    chain.block_summary(height).ok().map(|summary| summary.id)
}

/// Settings of a node on a port of its own, advertised on localhost, keeping snapshots of every `every`th block.
fn local_settings(every: u64) -> Settings {
    let port = UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut settings = settings(
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        Some(Addresses {
            v4: Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)),
            v6: None,
        }),
    );
    settings.filter = Filter::Fixed(ROUND);
    settings.snapshot_every = every;
    settings
}

/// The minters, each over its own `flamestore` in `dir`, keeping snapshots of every `every`th block.
fn minters(dir: &Path, genesis: &Path, every: u64) -> Vec<FullNode> {
    let file = GenesisFile::load(genesis).unwrap();
    let nodes: Vec<FullNode> = (1..=MINTERS)
        .map(|seed| {
            let mut settings = local_settings(every);
            settings.minter = Some(secret(seed));
            let name = format!("minter-{seed}");
            FullNode::new(
                Node::open(&file, &config(dir, &name, genesis)).unwrap(),
                settings,
            )
            .unwrap()
        })
        .collect();
    for (seed, node) in (1..=MINTERS).zip(&nodes) {
        assert_eq!(
            node.minter_key(),
            Signer::new(secret(seed), Arc::default()).key()
        );
    }
    nodes
}

/// Bitcoin: at `BURNED_AT`, each minter's seal chain is born of its burn, with its BFT key and its contact; then
/// blocks up to `TOP`, where the chains have their confirmations. The generator, and each chain's output.
fn bitcoin(nodes: &[FullNode]) -> (Arc<Mutex<Generator>>, Vec<OutPoint>) {
    let mut generator = Generator::new();
    let mut tip = generator.genesis();
    let mut coins = Vec::new();
    for _ in 1..BURNED_AT {
        tip = generator.mine(tip, Vec::new());
        coins.push(generator.coinbase(&tip));
    }
    let births: Vec<_> = nodes
        .iter()
        .zip(coins)
        .map(|(node, coin)| {
            let mut birth = Generator::spend(&[coin], 1);
            birth.output.push(burn());
            birth.output.push(bft_key(node.minter_key()));
            birth.output.push(test_entry(node.contact()));
            birth
        })
        .collect();
    let chains = births
        .iter()
        .map(|birth| OutPoint::new(birth.compute_txid(), 0))
        .collect();
    tip = generator.mine(tip, births);
    for _ in BURNED_AT..TOP {
        tip = generator.mine(tip, Vec::new());
    }
    (Arc::new(Mutex::new(generator)), chains)
}

/// A seal of Flame block `hash` at Bitcoin height `height`, carrying on the seal chain of output `chain`.
fn seal(chain: OutPoint, height: u32, hash: [u8; 32]) -> flame_btc::bitcoin::Transaction {
    let mut seal = Generator::spend(&[chain], 1);
    seal.lock_time = LockTime::from_height(height).unwrap();
    seal.input[0].sequence = Sequence::ENABLE_LOCKTIME_NO_RBF;
    seal.output
        .push(entry(&[b"SEAL", &height.to_le_bytes(), &hash], 0));
    seal
}

/// Runs each node on Bitcoin from `peer` until `shutdown`.
fn run(
    nodes: Vec<FullNode>,
    peer: SocketAddr,
    shutdown: &CancellationToken,
) -> Vec<tokio::task::JoinHandle<Result<(), flamestore::NodeError>>> {
    nodes
        .into_iter()
        .map(|node| {
            let node = node.with_bitcoin(
                BitcoinLink::new(Network::Regtest, peer).with_entries(read_test_entries),
            );
            tokio::spawn(node.run(shutdown.clone()))
        })
        .collect()
}

/// The heights of `chains`' tips.
fn heights(chains: &[SharedNode]) -> Vec<u64> {
    chains
        .iter()
        .map(|chain| chain.lock().expect("no node panics").tip().height)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn minters_of_a_bitcoin_session_finalize_one_flame_chain() {
    let dir = TempDir::new().expect("a temporary directory");
    let genesis = genesis(dir.path());
    let shutdown = CancellationToken::new();
    let nodes = minters(dir.path(), &genesis, flamed::snapshots::EVERY);
    let (generator, _) = bitcoin(&nodes);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = listener.local_addr().unwrap();
    tokio::spawn(serve(Arc::clone(&generator), listener, shutdown.clone()));

    let chains: Vec<SharedNode> = nodes.iter().map(FullNode::chain).collect();
    let tasks = run(nodes, peer, &shutdown);

    until_within(
        PATIENCE,
        || {
            format!(
                "every minter finalizes {FINAL} blocks (they have {:?})",
                heights(&chains)
            )
        },
        || heights(&chains).iter().all(|&height| height >= FINAL),
    )
    .await;

    for height in 1..=FINAL {
        let blocks: Vec<_> = chains.iter().map(|chain| block_at(chain, height)).collect();
        assert!(blocks[0].is_some(), "a block at height {height}");
        assert!(
            blocks.iter().all(|block| *block == blocks[0]),
            "one block at height {height}: {blocks:?}"
        );
    }

    shutdown.cancel();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_node_starts_from_a_snapshot_sealed_on_bitcoin() {
    let dir = TempDir::new().expect("a temporary directory");
    let genesis = genesis(dir.path());
    let shutdown = CancellationToken::new();
    let nodes = minters(dir.path(), &genesis, EVERY);
    let (generator, chains_out) = bitcoin(&nodes);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = listener.local_addr().unwrap();
    tokio::spawn(serve(Arc::clone(&generator), listener, shutdown.clone()));

    let chains: Vec<SharedNode> = nodes.iter().map(FullNode::chain).collect();
    let mut tasks = run(nodes, peer, &shutdown);
    // Well past the snapshot block, as when its seal lands on Bitcoin a block later: the minters have kept newer
    // snapshots since.
    let past = 4 * EVERY;
    until_within(
        PATIENCE,
        || {
            format!(
                "every minter finalizes height {past}, past the snapshot block, {EVERY} (they have {:?})",
                heights(&chains)
            )
        },
        || heights(&chains).iter().all(|&height| height >= past),
    )
    .await;

    // The first minter seals the snapshot block, of the session of `START`: confirmed in the block above `START`.
    let header = {
        let mut chain = chains[0].lock().unwrap();
        let hash = BlockHash::new(chain.block_summary(EVERY).unwrap().id.0);
        Block::header_of(&chain.block_bytes(&hash).unwrap().unwrap()).unwrap()
    };
    assert_eq!(
        header.slot.session,
        u64::from(START),
        "the snapshot block is of the first session"
    );
    {
        let mut generator = generator.lock().unwrap();
        for _ in TOP..START {
            let best = generator.best();
            generator.mine(best, Vec::new());
        }
        let best = generator.best();
        generator.mine(
            best,
            vec![seal(chains_out[0], START, header.id().into_bytes())],
        );
    }

    // The late node: its `flamestore` empty, it starts from the minters' snapshot.
    let mut settings = local_settings(EVERY);
    settings.from_snapshot = true;
    let late = FullNode::open(
        GenesisFile::load(&genesis).unwrap(),
        config(dir.path(), "late", &genesis),
        settings,
    )
    .unwrap();
    let late_chain = late.chain();
    let stop_late = shutdown.child_token();
    let late_task = run(vec![late], peer, &stop_late).remove(0);

    let above = EVERY + 2;
    until_within(
        PATIENCE,
        || {
            format!(
                "the late node follows to height {above} (it has {:?}, the minters {:?})",
                heights(std::slice::from_ref(&late_chain)),
                heights(&chains)
            )
        },
        // The minters too, to compare with: a node can hear a block is final before another does.
        || heights(std::slice::from_ref(&late_chain))[0] >= above && heights(&chains)[0] >= above,
    )
    .await;
    assert!(
        block_at(&late_chain, 1).is_none(),
        "the late node has no block below its snapshot"
    );
    for height in EVERY + 1..=above {
        assert_eq!(
            block_at(&late_chain, height),
            block_at(&chains[0], height),
            "one block at height {height}"
        );
    }

    // Live, it takes the coins below its snapshot from the minters.
    until_within(
        PATIENCE,
        || "the late node has every coin".to_owned(),
        || late_chain.lock().unwrap().has_coins(),
    )
    .await;
    assert_eq!(
        late_chain.lock().unwrap().utxo_count().expect("reads"),
        chains[0].lock().unwrap().utxo_count().expect("reads"),
        "the minters' coins, no block having spent or made any"
    );

    // Restarted, the late node opens from its `flamestore`, its BFT from that tip, the headers below its snapshot kept.
    stop_late.cancel();
    late_task.await.unwrap().unwrap();
    drop(late_chain);
    let late = FullNode::open(
        GenesisFile::load(&genesis).unwrap(),
        config(dir.path(), "late", &genesis),
        local_settings(EVERY),
    )
    .unwrap();
    let late_chain = late.chain();
    let reopened = heights(std::slice::from_ref(&late_chain))[0];
    assert!(reopened >= above, "it reopens where it was");
    assert!(
        late_chain.lock().unwrap().has_coins(),
        "it reopens with every coin"
    );
    tasks.extend(run(vec![late], peer, &shutdown));
    until_within(
        PATIENCE,
        || {
            format!(
                "the restarted late node follows past height {reopened} (it has {:?}, the minters {:?})",
                heights(std::slice::from_ref(&late_chain)),
                heights(&chains)
            )
        },
        || heights(std::slice::from_ref(&late_chain))[0] > reopened,
    )
    .await;
    assert_eq!(
        block_at(&late_chain, reopened + 1),
        block_at(&chains[0], reopened + 1),
        "one block at height {}",
        reopened + 1
    );

    shutdown.cancel();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
}
