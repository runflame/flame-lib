mod bitcoin_relay;
mod chain;
mod engine;
mod flight;
mod fork_choice;
mod ledger;
mod miner;
mod node;
mod p2p;
mod records;
mod report;
mod scenario;
mod session;
mod sync;
mod trace;

use btc_integration::watcher::BtcWatcher;
use btc_integration::watcher::impls::MemoryStorage;
use commonware_cryptography::{Signer as _, ed25519, sha256};
use commonware_runtime::{Clock, Runner as _, Supervisor as _, deterministic};
use ledger::Ledger;
use miner::{Mined, Miner};
use p2p::Channels;
use scenario::{NODES, REGIONS, SCENARIO, SETTLE};
use std::time::Duration;
use trace::{Event, Trace};

pub type Context = deterministic::Context;
pub type Digest = sha256::Digest;
pub type PublicKey = ed25519::PublicKey;

pub struct Outcome {
    pub events: Vec<Event>,
    pub mined: Vec<Mined>,
    pub ledger: Ledger,
    pub state: String,
}

fn simulate(seed: u64) -> Outcome {
    let cfg = deterministic::Config::new()
        .with_seed(seed)
        .with_cycle(Duration::from_millis(1))
        .with_timeout(Some(Duration::from_secs(3_600)));

    deterministic::Runner::new(cfg).start(|context| async move {
        // A node is named by the place of its key among the sorted keys.
        let mut keys: Vec<_> = (0..NODES as u64)
            .map(ed25519::PrivateKey::from_seed)
            .collect();
        keys.sort_by_key(|key| key.public_key());
        let peers: Vec<PublicKey> = keys.iter().map(|key| key.public_key()).collect();

        let mut miner = Miner::new(peers.clone());
        let oracle = p2p::start(context.child("network"), &peers).await;
        let trace = Trace::new(&peers);
        for (node, key) in keys.into_iter().enumerate() {
            let context = context.child("validator").with_attribute("index", node);
            let trace = trace.of_node(node, context.child("trace"));
            let channels = Channels::open(&context, &oracle, &peers[node], trace.clone()).await;
            let (source, bitcoin) = miner.connect(context.child("bitcoin"));
            let watcher = BtcWatcher::new(source, MemoryStorage::new(), miner.genesis_id);
            let wallet = miner.wallet(node);
            let context = context.child("node");
            node::start(context, key, trace, watcher, bitcoin, wallet, channels);
        }

        for step in SCENARIO {
            context.sleep(step.after).await;
            miner.play(step, context.current()).await;
        }
        context.sleep(SETTLE).await;

        Outcome {
            ledger: miner.ledger().await,
            events: trace.snapshot(),
            mined: miner.mined,
            state: context.auditor().state(),
        }
    })
}

fn main() {
    let seed = std::env::args()
        .nth(1)
        .and_then(|seed| seed.parse().ok())
        .unwrap_or(42);
    println!("seed = {seed}, nodes: {REGIONS:?}\n");

    let outcome = simulate(seed);
    report::print(&outcome);

    let replay = simulate(seed);
    assert_eq!(outcome.state, replay.state, "non-deterministic run!");
    println!("\nauditor state: {}", outcome.state);
}
