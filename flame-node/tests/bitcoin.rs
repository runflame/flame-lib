//! A full node with its own Bitcoin node: it follows a generated regtest chain over Bitcoin P2P and dials the nodes
//! whose entries it carries.

#![cfg(feature = "btc-embedded")]

mod common;

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use common::{config, genesis, local, read_test_entries, settings, test_entry, until};
use deflagation::Addresses;
use flame_btc::bitcoin::Network;
use flame_btc::generator::{Generator, serve};
use flame_node::FullNode;
use flame_node::bitcoin::BitcoinLink;
use flamed::{GenesisFile, Node};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_with_no_peers_finds_one_by_its_entry_on_bitcoin() {
    let dir = TempDir::new().expect("a temporary directory");
    let genesis = genesis(dir.path());
    let file = GenesisFile::load(&genesis).unwrap();
    let shutdown = CancellationToken::new();

    // A knows nobody, on both IPv4 and IPv6; B knows nobody but follows Bitcoin, on IPv4 only, so its dial at A's
    // IPv6 address fails and it falls back to the IPv4 one.
    let port = UdpSocket::bind("[::]:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let a = FullNode::new(
        Node::open(&file, &config(dir.path(), "a", &genesis)).unwrap(),
        settings(
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)),
            Some(Addresses {
                v4: Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)),
                v6: Some(SocketAddrV6::new(Ipv6Addr::LOCALHOST, port, 0, 0)),
            }),
        ),
    )
    .unwrap();
    let a_contact = a.contact();

    // Bitcoin carries A's entry in its second block.
    let generator = Arc::new(Mutex::new(Generator::new()));
    {
        let mut generator = generator.lock().unwrap();
        let genesis = generator.genesis();
        let first = generator.mine(genesis, Vec::new());
        let mut announce = Generator::spend(&[generator.coinbase(&first)], 1);
        announce.output.push(test_entry(a_contact));
        generator.mine(first, vec![announce]);
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = listener.local_addr().unwrap();
    tokio::spawn(serve(Arc::clone(&generator), listener, shutdown.clone()));

    let b = FullNode::new(
        Node::open(&file, &config(dir.path(), "b", &genesis)).unwrap(),
        settings(local(), None),
    )
    .unwrap()
    .with_bitcoin(BitcoinLink::new(Network::Regtest, peer).with_entries(read_test_entries));
    let links = b.links();
    let tasks = [a, b].map(|node| tokio::spawn(node.run(shutdown.clone())));

    until(
        || "b links to a".to_owned(),
        || links.load(Ordering::Relaxed) > 0,
    )
    .await;

    shutdown.cancel();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
}
