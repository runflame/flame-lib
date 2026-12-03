//! Block and transaction exchange, without I/O: announce and pull (network/spec.md RL-2, RL-3, SY-3).
//!
//! The exchange keeps no chain. It asks a [`Chain`] what it has and hands it what comes, and says what to send in
//! [`Out`]s, which the caller carries over its links. It keeps no clock either: the caller gives it the time.
//!
//! - A node announces each block of its chain once it has it, minted or connected, to every peer but the one it came
//!   from, and each transaction it admitted the same way.
//! - On an announcement it pulls what it has not got and has not asked for lately, from the peer that announced it.
//! - A block whose parent it has not got waits, and its parent is pulled from the same peer, and so on back: that is
//!   how a node that missed announcements catches up.
//! - A transaction comes with the `contracts` root its proofs are against. This node cannot update proofs yet, so it
//!   takes only transactions against its own tip's root, and drops the rest (RL-3 "if it can").

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use deflagation::LinkId;

use crate::wire::{Hash, Message};

/// How long a request is waited for before the same thing is asked again of whoever announces it next.
pub const REQUEST_WAIT: Duration = Duration::from_secs(5);

/// At most this many blocks wait for their parents; past it, new orphans are dropped.
pub const MAX_ORPHANS: usize = 1024;

/// What the exchange needs of the chain.
pub trait Chain {
    /// A decoded block.
    type Block;
    /// What the chain cannot carry on from.
    type Error;

    /// `bytes` as a block of this chain, if they are one.
    fn decode_block(&self, bytes: &[u8]) -> Option<Self::Block>;
    /// The hash of `block` and of its parent.
    fn block_id(block: &Self::Block) -> (Hash, Hash);
    /// Whether the chain has the block with `hash`.
    fn has_block(&self, hash: &Hash) -> bool;
    /// The bytes of a block the chain has; `None` for one it has not, or one nobody sends, as genesis.
    ///
    /// # Errors
    ///
    /// If the chain cannot read it.
    fn block_bytes(&mut self, hash: &Hash) -> Result<Option<Vec<u8>>, Self::Error>;
    /// Connects `block` on the tip. `Ok(false)` if the chain refuses it.
    ///
    /// # Errors
    ///
    /// If the chain can no longer be trusted.
    fn connect(&mut self, block: &Self::Block) -> Result<bool, Self::Error>;
    /// Whether the chain has the transaction, pending or confirmed.
    fn has_tx(&self, txid: &Hash) -> bool;
    /// The bytes of a pending transaction.
    ///
    /// # Errors
    ///
    /// If the chain cannot encode it.
    fn pending_tx(&self, txid: &Hash) -> Result<Option<Vec<u8>>, Self::Error>;
    /// The ids of all pending transactions.
    fn pending_txids(&self) -> Vec<Hash>;
    /// The `contracts` root at the tip.
    fn root(&self) -> Hash;
    /// Admits a transaction to the mempool, and gives its id; `None` if refused.
    fn admit_tx(&mut self, bytes: &[u8]) -> Option<Hash>;
}

/// What the caller carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    /// Send `message` on `link`.
    Send(LinkId, Message),
    /// Send `message` to every peer but `except`.
    Announce(Message, Option<LinkId>),
}

/// The exchange of one node.
#[derive(Debug)]
pub struct Exchange<B> {
    /// Blocks asked for: of which link, when.
    wanted_blocks: HashMap<Hash, (LinkId, Duration)>,
    /// Transactions asked for: of which link, when.
    wanted_txs: HashMap<Hash, (LinkId, Duration)>,
    /// Blocks waiting for their parent, by the parent's hash, with their own hash and size.
    orphans: HashMap<Hash, Vec<(Hash, B, u32)>>,
    /// The hashes of the blocks in `orphans`.
    orphan_hashes: HashSet<Hash>,
    /// Pending transactions already announced.
    announced_txs: HashSet<Hash>,
}

impl<B> Default for Exchange<B> {
    fn default() -> Self {
        Self {
            wanted_blocks: HashMap::new(),
            wanted_txs: HashMap::new(),
            orphans: HashMap::new(),
            orphan_hashes: HashSet::new(),
            announced_txs: HashSet::new(),
        }
    }
}

impl<B> Exchange<B> {
    /// An exchange that has asked for nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The node minted a block of `size` bytes: announce it.
    #[must_use]
    pub fn minted(&self, hash: Hash, size: u32) -> Vec<Out> {
        vec![Out::Announce(
            Message::BlockAnnouncement(vec![(hash, size)]),
            None,
        )]
    }

    /// Announces the pending transactions not announced yet: those submitted to this node directly, as over RPC.
    ///
    /// # Errors
    ///
    /// If the chain fails.
    pub fn pending<C: Chain<Block = B>>(&mut self, chain: &C) -> Result<Vec<Out>, C::Error> {
        let pending = chain.pending_txids();
        let current: HashSet<Hash> = pending.iter().copied().collect();
        self.announced_txs.retain(|txid| current.contains(txid));
        let mut fresh = Vec::new();
        for txid in pending {
            if self.announced_txs.insert(txid)
                && let Some(bytes) = chain.pending_tx(&txid)?
            {
                fresh.push((txid, size(&bytes)));
            }
        }
        Ok(if fresh.is_empty() {
            Vec::new()
        } else {
            vec![Out::Announce(Message::TxAnnouncement(fresh), None)]
        })
    }

    /// Takes a message that came on `link` and `channel` at `now`.
    ///
    /// # Errors
    ///
    /// If the chain fails.
    pub fn received<C: Chain<Block = B>>(
        &mut self,
        chain: &mut C,
        link: LinkId,
        channel: u8,
        bytes: &[u8],
        now: Duration,
    ) -> Result<Vec<Out>, C::Error> {
        let Some(message) = Message::decode(channel, bytes) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        match message {
            Message::BlockAnnouncement(blocks) => {
                let wanted: Vec<Hash> = blocks
                    .into_iter()
                    .map(|(hash, _)| hash)
                    .filter(|hash| !chain.has_block(hash) && !self.orphan_hashes.contains(hash))
                    .filter(|hash| ask(&mut self.wanted_blocks, *hash, link, now))
                    .collect();
                if !wanted.is_empty() {
                    out.push(Out::Send(link, Message::BlocksRequest(wanted)));
                }
            }
            Message::BlocksRequest(hashes) => {
                let mut blocks = Vec::new();
                for hash in hashes {
                    if let Some(bytes) = chain.block_bytes(&hash)? {
                        blocks.push(bytes);
                    }
                }
                out.push(Out::Send(link, Message::BlocksAnswer(blocks)));
            }
            Message::BlocksAnswer(blocks) => {
                for bytes in blocks {
                    self.take_block(chain, link, &bytes, now, &mut out)?;
                }
            }
            Message::TxAnnouncement(txs) => {
                let wanted: Vec<Hash> = txs
                    .into_iter()
                    .map(|(txid, _)| txid)
                    .filter(|txid| !chain.has_tx(txid))
                    .filter(|txid| ask(&mut self.wanted_txs, *txid, link, now))
                    .collect();
                if !wanted.is_empty() {
                    out.push(Out::Send(link, Message::TxsRequest(wanted)));
                }
            }
            Message::TxsRequest(txids) => {
                let root = chain.root();
                let mut txs = Vec::new();
                for txid in txids {
                    if let Some(bytes) = chain.pending_tx(&txid)? {
                        txs.push((root, bytes));
                    }
                }
                out.push(Out::Send(link, Message::TxsAnswer(txs)));
            }
            Message::TxsAnswer(txs) => {
                let root = chain.root();
                let mut admitted = Vec::new();
                for (their_root, bytes) in txs {
                    if their_root != root {
                        continue;
                    }
                    if let Some(txid) = chain.admit_tx(&bytes) {
                        self.wanted_txs.remove(&txid);
                        self.announced_txs.insert(txid);
                        admitted.push((txid, size(&bytes)));
                    }
                }
                if !admitted.is_empty() {
                    out.push(Out::Announce(Message::TxAnnouncement(admitted), Some(link)));
                }
            }
        }
        Ok(out)
    }

    fn is_orphan(&self, hash: &Hash) -> bool {
        self.orphan_hashes.contains(hash)
    }

    /// A block that came on `link`: connected and announced, or kept until its parent comes, which is pulled.
    fn take_block<C: Chain<Block = B>>(
        &mut self,
        chain: &mut C,
        link: LinkId,
        bytes: &[u8],
        now: Duration,
        out: &mut Vec<Out>,
    ) -> Result<(), C::Error> {
        let Some(block) = chain.decode_block(bytes) else {
            return Ok(());
        };
        let (hash, parent) = C::block_id(&block);
        self.wanted_blocks.remove(&hash);
        if chain.has_block(&hash) || self.is_orphan(&hash) {
            return Ok(());
        }
        if !chain.has_block(&parent) {
            if self.orphan_hashes.len() < MAX_ORPHANS {
                self.orphans
                    .entry(parent)
                    .or_default()
                    .push((hash, block, size(bytes)));
                self.orphan_hashes.insert(hash);
            }
            if !self.is_orphan(&parent) && ask(&mut self.wanted_blocks, parent, link, now) {
                out.push(Out::Send(link, Message::BlocksRequest(vec![parent])));
            }
            return Ok(());
        }
        // The block and every orphan it was waiting to bring.
        let mut ready = vec![(hash, block, size(bytes))];
        let mut announced = Vec::new();
        while let Some((hash, block, size)) = ready.pop() {
            if !chain.connect(&block)? {
                continue;
            }
            announced.push((hash, size));
            for child in self.orphans.remove(&hash).unwrap_or_default() {
                self.orphan_hashes.remove(&child.0);
                ready.push(child);
            }
        }
        if !announced.is_empty() {
            out.push(Out::Announce(
                Message::BlockAnnouncement(announced),
                Some(link),
            ));
        }
        Ok(())
    }
}

/// Records asking for `hash` of `link` at `now`, unless it was asked for less than [`REQUEST_WAIT`] ago; says
/// whether to ask.
fn ask(
    wanted: &mut HashMap<Hash, (LinkId, Duration)>,
    hash: Hash,
    link: LinkId,
    now: Duration,
) -> bool {
    match wanted.get(&hash) {
        Some(&(_, at)) if now.saturating_sub(at) < REQUEST_WAIT => false,
        _ => {
            wanted.insert(hash, (link, now));
            true
        }
    }
}

fn size(bytes: &[u8]) -> u32 {
    u32::try_from(bytes.len()).unwrap_or(u32::MAX)
}
