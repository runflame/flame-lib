//! The full node's own Bitcoin node (feature `btc-embedded`): it follows one Bitcoin peer over P2P, given by the
//! operator, and the minter anchors each Flame block to what it sees.
//!
//! A block is anchored `lag` Bitcoin blocks below the active tip, with that block's time, so a reorg of the top
//! `lag` blocks does not touch it. While the node is still syncing, with headers ahead of the blocks it has
//! connected, there is nothing to anchor to and the minter skips its turn.
//!
//! The same blocks carry the entries other nodes are dialed by (AD-1). Their layout is not settled, so the reader
//! is given: [`BitcoinLink::with_entries`]. Without one the node reads none. They carry the seal chains too, whose
//! members make each Bitcoin block's BFT session.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use deflagation::Contact;
use flame_btc::bitcoin::hashes::Hash;
use flame_btc::bitcoin::{BlockHash, Network, Transaction};
use flame_btc::{BtcNode, Event, Seals, p2p};
use flamestore::{CoreBlock, CoreError, CoreIndexer};
use tokio_util::sync::CancellationToken;

use crate::peering::Entries;

/// How long to wait before dialing the Bitcoin peer again after the link drops.
const RECONNECT: Duration = Duration::from_secs(1);

/// Reads the entries a Bitcoin transaction carries (AD-1).
pub type ReadEntries = fn(&Transaction) -> Vec<Contact>;

/// A Bitcoin node, the peer it follows, and how to read entries from its blocks.
#[derive(Debug, Clone)]
pub struct BitcoinLink {
    node: Arc<Mutex<BtcNode>>,
    network: Network,
    peer: SocketAddr,
    read: Option<ReadEntries>,
}

impl BitcoinLink {
    /// A node of `network` at its genesis, to follow `peer`.
    #[must_use]
    pub fn new(network: Network, peer: SocketAddr) -> Self {
        Self {
            node: Arc::new(Mutex::new(BtcNode::new(network))),
            network,
            peer,
            read: None,
        }
    }

    /// Reads entries from its blocks with `read`.
    #[must_use]
    pub fn with_entries(mut self, read: ReadEntries) -> Self {
        self.read = Some(read);
        self
    }

    /// The Bitcoin node, shared.
    #[must_use]
    pub fn node(&self) -> Arc<Mutex<BtcNode>> {
        Arc::clone(&self.node)
    }

    /// Takes into `entries` and `seals` the blocks connected and disconnected since it last did; gives the height
    /// and hash of each connected, in order.
    pub(crate) fn read_blocks(
        &self,
        entries: &mut Entries,
        seals: &mut Seals,
    ) -> Vec<(u32, [u8; 32])> {
        let mut node = lock(&self.node);
        let mut connected = Vec::new();
        while let Some(event) = node.next_event() {
            match event {
                Event::Connected { hash, height } => {
                    let block = node.block(&hash);
                    let contacts: Vec<Contact> = match (self.read, block) {
                        (Some(read), Some(block)) => block.txdata.iter().flat_map(read).collect(),
                        _ => Vec::new(),
                    };
                    if let Some(block) = block {
                        seals.connect(block, height);
                    }
                    entries.connected(hash.to_byte_array(), height, &contacts);
                    connected.push((height, hash.to_byte_array()));
                }
                Event::Disconnected { hash, .. } => {
                    seals.disconnect(&hash);
                    entries.disconnected(hash.to_byte_array());
                }
            }
        }
        connected
    }

    /// Follows the peer until `shutdown`, dialing it again whenever the link drops.
    pub(crate) async fn follow(self, shutdown: CancellationToken) {
        loop {
            let result = p2p::follow(self.peer, self.network, self.node(), shutdown.clone()).await;
            if shutdown.is_cancelled() {
                return;
            }
            if let Err(error) = result {
                eprintln!("bitcoin peer {}: {error}", self.peer);
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(RECONNECT) => {}
            }
        }
    }
}

/// Anchors Flame blocks to the active Bitcoin chain of a [`BitcoinLink`], `lag` blocks below its tip.
#[derive(Debug)]
pub struct EmbeddedIndexer {
    node: Arc<Mutex<BtcNode>>,
    lag: u32,
}

impl EmbeddedIndexer {
    /// An indexer over `link`'s node, anchoring `lag` blocks below its tip.
    #[must_use]
    pub fn new(link: &BitcoinLink, lag: u32) -> Self {
        Self {
            node: link.node(),
            lag,
        }
    }
}

impl CoreIndexer for EmbeddedIndexer {
    fn anchor(&mut self, _flame_height: u64) -> Result<CoreBlock, CoreError> {
        let node = lock(&self.node);
        let (tip, height) = node.tip();
        let (_, best) = node.headers().best();
        if best > height {
            return Err(CoreError::Unavailable(format!(
                "bitcoin is syncing: {height} of {best} blocks"
            )));
        }
        let at = height.checked_sub(self.lag).ok_or_else(|| {
            CoreError::Unavailable(format!(
                "bitcoin is at {height}, below the lag of {}",
                self.lag
            ))
        })?;
        let hash = node.headers().ancestor(&tip, at).expect("below the tip");
        let header = node.headers().get(&hash).expect("known").header;
        Ok(CoreBlock {
            hash: hash.to_byte_array(),
            time: u64::from(header.time),
        })
    }

    fn time_of(&self, hash: &[u8; 32]) -> Result<Option<u64>, CoreError> {
        Ok(lock(&self.node)
            .headers()
            .get(&BlockHash::from_byte_array(*hash))
            .map(|entry| u64::from(entry.header.time)))
    }
}

fn lock(node: &Mutex<BtcNode>) -> MutexGuard<'_, BtcNode> {
    node.lock().unwrap_or_else(PoisonError::into_inner)
}
