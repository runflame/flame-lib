//! The node without I/O: it takes headers and blocks from its peers, says which blocks it wants, and keeps the
//! active chain, the one with the most work whose blocks it has, connected to its unspent outputs.

use std::collections::{HashMap, HashSet, VecDeque};

use bitcoin::block::Header;
use bitcoin::{Block, BlockHash, Network};

use crate::chain::{HeaderChain, HeaderError};
use crate::utxo::{Undo, Utxos};

/// How many blocks may be asked for and not have come yet.
pub const MAX_IN_FLIGHT: usize = 16;

/// A change of the active chain, in the order it happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The block at `height` was connected on top.
    Connected {
        /// Its hash.
        hash: BlockHash,
        /// Its height.
        height: u32,
    },
    /// The top block, at `height`, was disconnected.
    Disconnected {
        /// Its hash.
        hash: BlockHash,
        /// Its height.
        height: u32,
    },
}

/// A Bitcoin node's chain state.
#[derive(Debug)]
pub struct BtcNode {
    headers: HeaderChain,
    utxos: Utxos,
    /// The active chain by height, from genesis, which is never connected: its coinbase cannot be spent.
    active: Vec<BlockHash>,
    /// The blocks it holds: those of the active chain, and those waiting to be connected.
    blocks: HashMap<BlockHash, Block>,
    /// What each block of the active chain spent.
    undo: HashMap<BlockHash, Undo>,
    /// Blocks asked for that have not come.
    requested: HashSet<BlockHash>,
    events: VecDeque<Event>,
}

impl BtcNode {
    /// A node of `network` at its genesis.
    #[must_use]
    pub fn new(network: Network) -> Self {
        Self::with_headers(HeaderChain::new(network))
    }

    /// A node over `headers`, at its genesis.
    #[must_use]
    pub fn with_headers(headers: HeaderChain) -> Self {
        let genesis = headers.genesis();
        Self {
            headers,
            utxos: Utxos::new(),
            active: vec![genesis],
            blocks: HashMap::new(),
            undo: HashMap::new(),
            requested: HashSet::new(),
            events: VecDeque::new(),
        }
    }

    /// The headers it knows.
    #[must_use]
    pub const fn headers(&self) -> &HeaderChain {
        &self.headers
    }

    /// The unspent outputs at the active tip.
    #[must_use]
    pub const fn utxos(&self) -> &Utxos {
        &self.utxos
    }

    /// The hash and height of the active tip.
    #[must_use]
    pub fn tip(&self) -> (BlockHash, u32) {
        let height = u32::try_from(self.active.len() - 1).expect("heights fit u32");
        (self.active[self.active.len() - 1], height)
    }

    /// The block of the active chain at `height`.
    #[must_use]
    pub fn block_at(&self, height: u32) -> Option<&Block> {
        self.blocks
            .get(self.active.get(usize::try_from(height).ok()?)?)
    }

    /// The block `hash`, if it holds it: on the active chain, waiting to be connected, or disconnected by a reorg.
    #[must_use]
    pub fn block(&self, hash: &BlockHash) -> Option<&Block> {
        self.blocks.get(hash)
    }

    /// What the active block `hash` spent.
    #[must_use]
    pub fn undo(&self, hash: &BlockHash) -> Option<&Undo> {
        self.undo.get(hash)
    }

    /// The next change of the active chain, if any.
    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Takes headers from a peer, in order; returns how many were new.
    ///
    /// # Errors
    ///
    /// At the first header that does not connect or has bad proof of work: the peer is at fault.
    pub fn take_headers(&mut self, headers: &[Header]) -> Result<usize, HeaderError> {
        let mut new = 0;
        for header in headers {
            new += usize::from(self.headers.accept(*header)?);
        }
        Ok(new)
    }

    /// The blocks to ask for now: those of the most-work chain past where it leaves the active one, that it neither
    /// holds nor has asked for, up to [`MAX_IN_FLIGHT`] at a time. They count as asked for from now on.
    pub fn wanted(&mut self) -> Vec<BlockHash> {
        let (best, height) = self.headers.best();
        let fork = self.fork_height(best);
        let mut wanted = Vec::new();
        for at in fork + 1..=height {
            if self.requested.len() >= MAX_IN_FLIGHT {
                break;
            }
            let hash = self.headers.ancestor(&best, at).expect("on the best chain");
            if !self.blocks.contains_key(&hash) && self.requested.insert(hash) {
                wanted.push(hash);
            }
        }
        wanted
    }

    /// Forgets what it asked for, as the peer asked is gone: those blocks are wanted again.
    pub fn forget_requests(&mut self) {
        self.requested.clear();
    }

    /// Takes a block from a peer. One whose header it does not know, or whose transactions do not match its header,
    /// is dropped: the header may still be good, and the block is asked for again.
    pub fn take_block(&mut self, block: Block) {
        let hash = block.block_hash();
        self.requested.remove(&hash);
        if self.headers.get(&hash).is_none() || self.blocks.contains_key(&hash) {
            return;
        }
        if !block.check_merkle_root() || !block.check_witness_commitment() {
            return;
        }
        self.blocks.insert(hash, block);
        self.advance();
    }

    /// The height at which the chain to `tip` leaves the active chain.
    fn fork_height(&self, tip: BlockHash) -> u32 {
        let (_, active) = self.tip();
        let mut height = active.min(self.headers.get(&tip).expect("known").height);
        while self.headers.ancestor(&tip, height) != Some(self.active[height as usize]) {
            height -= 1;
        }
        height
    }

    /// Moves the active chain toward the most-work one, as far as it holds the blocks, once that is more work than
    /// it has. A block that does not connect is invalid: it and its descendants are dropped, and the next best chain
    /// is tried.
    fn advance(&mut self) {
        loop {
            let (best, height) = self.headers.best();
            let fork = self.fork_height(best);
            let mut reach = fork;
            while reach < height {
                let next = self
                    .headers
                    .ancestor(&best, reach + 1)
                    .expect("on the best chain");
                if !self.blocks.contains_key(&next) {
                    break;
                }
                reach += 1;
            }
            if reach == fork {
                return;
            }
            let target = self
                .headers
                .ancestor(&best, reach)
                .expect("on the best chain");
            let (tip, tip_height) = self.tip();
            if fork < tip_height
                && self.headers.get(&target).expect("known").work
                    <= self.headers.get(&tip).expect("known").work
            {
                return;
            }
            while self.tip().1 > fork {
                let hash = self.active.pop().expect("above genesis");
                let undo = self
                    .undo
                    .remove(&hash)
                    .expect("connected blocks have undo data");
                self.utxos.disconnect(&self.blocks[&hash], &undo);
                self.events.push_back(Event::Disconnected {
                    hash,
                    height: u32::try_from(self.active.len()).expect("heights fit u32"),
                });
            }
            for at in fork + 1..=reach {
                let hash = self.headers.ancestor(&best, at).expect("on the best chain");
                match self.utxos.connect(&self.blocks[&hash], at) {
                    Ok(undo) => {
                        self.undo.insert(hash, undo);
                        self.active.push(hash);
                        self.events.push_back(Event::Connected { hash, height: at });
                    }
                    Err(_) => {
                        self.headers.invalidate(hash);
                        let headers = &self.headers;
                        self.blocks.retain(|hash, _| headers.get(hash).is_some());
                        self.requested.retain(|hash| headers.get(hash).is_some());
                        break;
                    }
                }
            }
        }
    }
}
