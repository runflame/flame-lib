//! The node following a generated regtest chain over Bitcoin P2P on the loopback: it syncs, takes new blocks as they
//! are announced, and reorgs.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bitcoin::{BlockHash, Network};
use flame_btc::BtcNode;
use flame_btc::generator::{Generator, serve};
use flame_btc::p2p::follow;
use tokio::net::TcpListener;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;

const PATIENCE: Duration = Duration::from_secs(10);

async fn until_tip(node: &Mutex<BtcNode>, hash: BlockHash) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let tip = node.lock().unwrap().tip();
        if tip.0 == hash {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the node is at {tip:?}, not {hash}"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_node_syncs_follows_announcements_and_reorgs_over_p2p() {
    let generator = Arc::new(Mutex::new(Generator::new()));
    let tip = {
        let mut generator = generator.lock().unwrap();
        let mut tip = generator.genesis();
        // More than one headers answer and many blocks in flight.
        for _ in 0..2100 {
            tip = generator.mine(tip, Vec::new());
        }
        tip
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let shutdown = CancellationToken::new();
    tokio::spawn(serve(Arc::clone(&generator), listener, shutdown.clone()));

    let node = Arc::new(Mutex::new(BtcNode::new(Network::Regtest)));
    let following = tokio::spawn(follow(
        address,
        Network::Regtest,
        Arc::clone(&node),
        shutdown.clone(),
    ));
    until_tip(&node, tip).await;
    assert_eq!(node.lock().unwrap().utxos().len(), 2100);

    // A new block is announced.
    let next = generator.lock().unwrap().mine(tip, Vec::new());
    until_tip(&node, next).await;

    // A longer branch from five blocks back.
    let branch = {
        let mut generator = generator.lock().unwrap();
        let mut at = node
            .lock()
            .unwrap()
            .headers()
            .ancestor(&next, 2096)
            .unwrap();
        for _ in 0..6 {
            at = generator.mine(at, Vec::new());
        }
        at
    };
    until_tip(&node, branch).await;
    assert_eq!(node.lock().unwrap().tip().1, 2102);

    shutdown.cancel();
    following.await.unwrap().unwrap();
}
