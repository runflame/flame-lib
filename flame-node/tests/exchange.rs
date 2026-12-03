//! Three nodes on this machine, each on its own UDP port, talking QUIC as on a real network. A mints on a timer;
//! B joins through A, C through B. Blocks and transactions must cross by announcement and pull (network/spec.md
//! RL-2, RL-3, SY-3), whoever ends up linked to whom.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use flame_node::{FullNode, Settings};
use flamechain::BlockTx;
use flamed::config::{ChainParamsFile, NetworkName};
use flamed::{GenesisFile, Node, NodeConfig, SharedNode, TxStatus};
use flamevm::{CellValue, Limits, ScriptBuilder, TxHeader};
use tempfile::TempDir;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;

const MINT_EVERY: Duration = Duration::from_millis(300);
const PATIENCE: Duration = Duration::from_secs(30);

/// One genesis for the whole network, with no allocations: the transaction below spends nothing.
fn genesis(dir: &Path) -> std::path::PathBuf {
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

fn open(root: &Path, name: &str, genesis: &Path) -> Node {
    let data_dir = root.join(name);
    let cfg = NodeConfig {
        data_dir,
        genesis: Some(genesis.to_path_buf()),
        rpc_bind: "127.0.0.1:0".parse().expect("a literal address"),
        block_interval_secs: 1,
        minimum_fee: 0,
        indexer_dir: None,
        cold_path: None,
    };
    let file = GenesisFile::load(genesis).expect("read genesis.json");
    Node::open(&file, &cfg).expect("open a node")
}

fn local() -> SocketAddr {
    "127.0.0.1:0".parse().expect("a literal address")
}

/// A transaction that only logs `tag`: no inputs, no fee, valid on any chain.
fn logging(tag: u8) -> Vec<u8> {
    let limits = Limits { gas: 10_000_000 };
    let tx = ScriptBuilder::new()
        .push_literal(CellValue::from_bytes(vec![tag; 8]).expect("a literal"))
        .log()
        .build_tx(
            TxHeader {
                version: 1,
                locktime: 0,
            },
            limits,
        )
        .expect("builds")
        .without_signature()
        .expect("needs no signature");
    BlockTx {
        tx,
        limits,
        proofs: Vec::new(),
    }
    .to_bytes()
    .expect("encodes")
}

/// Waits until `done`; on timeout, fails saying `what`, as it stands then.
async fn until(what: impl Fn() -> String, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting until {}",
            what()
        );
        sleep(Duration::from_millis(50)).await;
    }
}

fn height(node: &SharedNode) -> u64 {
    node.lock().expect("not poisoned").tip().height
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocks_and_transactions_cross_a_line_of_nodes() {
    let dir = TempDir::new().expect("a temporary directory");
    let genesis = genesis(dir.path());
    let shutdown = CancellationToken::new();

    let a = FullNode::new(
        open(dir.path(), "a", &genesis),
        Settings {
            listen: local(),
            seeds: Vec::new(),
            mint_every: Some(MINT_EVERY),
        },
    )
    .expect("node a");
    let b = FullNode::new(
        open(dir.path(), "b", &genesis),
        Settings {
            listen: local(),
            seeds: vec![a.contact().expect("a's contact")],
            mint_every: None,
        },
    )
    .expect("node b");
    let c = FullNode::new(
        open(dir.path(), "c", &genesis),
        Settings {
            listen: local(),
            seeds: vec![b.contact().expect("b's contact")],
            mint_every: None,
        },
    )
    .expect("node c");
    let (na, nb, nc) = (a.chain(), b.chain(), c.chain());
    let tasks = [a, b, c].map(|node| tokio::spawn(node.run(shutdown.clone())));

    // Blocks: C follows A's chain, block for block.
    until(
        || format!("c is three blocks up (at {})", height(&nc)),
        || height(&nc) >= 3,
    )
    .await;
    for height in 1..=3 {
        let at_a = na.lock().unwrap().block_summary(height).unwrap().id;
        let at_c = nc.lock().unwrap().block_summary(height).unwrap().id;
        assert_eq!(at_a, at_c, "a and c agree at height {height}");
    }

    // Transactions: one submitted at C is minted by A and confirmed everywhere.
    let txid = nc.lock().unwrap().submit(&logging(7)).expect("c admits it");
    for (name, node) in [("a", &na), ("b", &nb), ("c", &nc)] {
        let what = || {
            format!(
                "{name} confirms the transaction (heights a {} b {} c {})",
                height(&na),
                height(&nb),
                height(&nc)
            )
        };
        until(what, || {
            matches!(
                node.lock().unwrap().tx_status(&txid),
                TxStatus::Confirmed { .. }
            )
        })
        .await;
    }

    shutdown.cancel();
    for task in tasks {
        task.await.expect("joins").expect("runs clean");
    }
}
