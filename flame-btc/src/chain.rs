//! The tree of Bitcoin headers the node knows, and the tip with the most work.

use std::collections::{HashMap, HashSet};
use std::fmt;

use bitcoin::block::Header;
use bitcoin::params::Params;
use bitcoin::{BlockHash, CompactTarget, Network, Work};

/// A header in the tree.
#[derive(Debug, Clone)]
pub struct Entry {
    /// The header.
    pub header: Header,
    /// Its height; genesis is 0.
    pub height: u32,
    /// The work of the chain up to and including it.
    pub work: Work,
}

/// Why a header was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderError {
    /// Its parent is not known.
    UnknownParent,
    /// It descends from a block found invalid.
    InvalidAncestor,
    /// Its `bits` are not the target Bitcoin requires at its height.
    WrongTarget,
    /// Its hash does not meet its target.
    BadProofOfWork,
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownParent => "unknown parent",
            Self::InvalidAncestor => "descends from an invalid block",
            Self::WrongTarget => "wrong target",
            Self::BadProofOfWork => "hash above target",
        })
    }
}

impl std::error::Error for HeaderError {}

/// The headers the node knows, from genesis, with the most-work tip among those not found invalid.
#[derive(Debug)]
pub struct HeaderChain {
    params: Params,
    entries: HashMap<BlockHash, Entry>,
    genesis: BlockHash,
    best: BlockHash,
    /// The chain to `best`, by height: ancestors on it are found at once.
    main: Vec<BlockHash>,
    /// Blocks found invalid, and their descendants.
    invalid: HashSet<BlockHash>,
}

impl HeaderChain {
    /// The chain of `network`, holding its genesis header.
    #[must_use]
    pub fn new(network: Network) -> Self {
        Self::with_params(
            Params::new(network),
            bitcoin::constants::genesis_block(network).header,
        )
    }

    /// A chain with these rules and this genesis header.
    #[must_use]
    pub fn with_params(params: Params, genesis: Header) -> Self {
        let hash = genesis.block_hash();
        let entry = Entry {
            header: genesis,
            height: 0,
            work: genesis.work(),
        };
        Self {
            params,
            entries: HashMap::from([(hash, entry)]),
            genesis: hash,
            best: hash,
            main: vec![hash],
            invalid: HashSet::new(),
        }
    }

    /// Adds `header`; `Ok(false)` if it was known already.
    ///
    /// # Errors
    ///
    /// If it does not link to a known valid header, or its proof of work is not what Bitcoin requires.
    pub fn accept(&mut self, header: Header) -> Result<bool, HeaderError> {
        let hash = header.block_hash();
        if self.entries.contains_key(&hash) {
            return Ok(false);
        }
        if self.invalid.contains(&header.prev_blockhash) {
            return Err(HeaderError::InvalidAncestor);
        }
        let parent = self
            .entries
            .get(&header.prev_blockhash)
            .ok_or(HeaderError::UnknownParent)?;
        let required = self.next_target(parent, &header);
        if header.bits != required {
            return Err(HeaderError::WrongTarget);
        }
        header
            .validate_pow(required.into())
            .map_err(|_| HeaderError::BadProofOfWork)?;
        let entry = Entry {
            header,
            height: parent.height + 1,
            work: parent.work + header.work(),
        };
        let better = entry.work > self.entries[&self.best].work;
        self.entries.insert(hash, entry);
        if better {
            self.set_best(hash);
        }
        Ok(true)
    }

    /// The target a child of `parent` must carry (Core's `GetNextWorkRequired`, without BIP94).
    fn next_target(&self, parent: &Entry, header: &Header) -> CompactTarget {
        let interval =
            u32::try_from(self.params.difficulty_adjustment_interval()).unwrap_or(u32::MAX);
        let pow_limit = self.params.max_attainable_target.to_compact_lossy();
        if !(parent.height + 1).is_multiple_of(interval) {
            if self.params.allow_min_difficulty_blocks {
                // A block more than twice the spacing after its parent may be at the minimum difficulty; otherwise it
                // carries the last target that was not.
                let spacing = u32::try_from(self.params.pow_target_spacing).unwrap_or(u32::MAX);
                if header.time > parent.header.time.saturating_add(spacing.saturating_mul(2)) {
                    return pow_limit;
                }
                let mut entry = parent;
                while !entry.height.is_multiple_of(interval) && entry.header.bits == pow_limit {
                    match self.entries.get(&entry.header.prev_blockhash) {
                        Some(previous) => entry = previous,
                        None => break,
                    }
                }
                return entry.header.bits;
            }
            return parent.header.bits;
        }
        let first = self
            .ancestor_entry(parent, parent.height + 1 - interval)
            .expect("an ancestor within the chain");
        let timespan = u64::from(parent.header.time.saturating_sub(first.header.time));
        CompactTarget::from_next_work_required(parent.header.bits, timespan, &self.params)
    }

    fn ancestor_entry<'a>(&'a self, mut entry: &'a Entry, height: u32) -> Option<&'a Entry> {
        while entry.height > height {
            entry = self.entries.get(&entry.header.prev_blockhash)?;
        }
        (entry.height == height).then_some(entry)
    }

    /// The hash and height of the most-work tip.
    #[must_use]
    pub fn best(&self) -> (BlockHash, u32) {
        (self.best, self.entries[&self.best].height)
    }

    /// The genesis hash.
    #[must_use]
    pub const fn genesis(&self) -> BlockHash {
        self.genesis
    }

    /// The header with `hash`, if known.
    #[must_use]
    pub fn get(&self, hash: &BlockHash) -> Option<&Entry> {
        self.entries.get(hash)
    }

    /// The ancestor of `hash` at `height`, itself included.
    #[must_use]
    pub fn ancestor(&self, hash: &BlockHash, height: u32) -> Option<BlockHash> {
        let entry = self.entries.get(hash)?;
        if height > entry.height {
            return None;
        }
        if self.main.get(entry.height as usize) == Some(hash) {
            return Some(self.main[height as usize]);
        }
        let entry = self.ancestor_entry(entry, height)?;
        Some(entry.header.block_hash())
    }

    /// Makes `best` the tip, and the chain to it the main one: from where it meets the old main chain up.
    fn set_best(&mut self, best: BlockHash) {
        self.best = best;
        let mut branch = Vec::new();
        let mut at = best;
        loop {
            let entry = &self.entries[&at];
            if self.main.get(entry.height as usize) == Some(&at) {
                break;
            }
            branch.push(at);
            at = entry.header.prev_blockhash;
        }
        let meets = self.entries[&at].height as usize;
        self.main.truncate(meets + 1);
        self.main.extend(branch.into_iter().rev());
    }

    /// The hashes from the most-work tip back to genesis, ten one by one, then ever further apart: what a
    /// `getheaders` request carries.
    #[must_use]
    pub fn locator(&self) -> Vec<BlockHash> {
        let (tip, height) = self.best();
        let mut hashes = Vec::new();
        let mut step = 1;
        let mut at = i64::from(height);
        while at > 0 {
            let height = u32::try_from(at).expect("positive");
            hashes.push(self.ancestor(&tip, height).expect("on the chain"));
            if hashes.len() >= 10 {
                step *= 2;
            }
            at -= step;
        }
        hashes.push(self.genesis);
        hashes
    }

    /// Marks `hash` and its descendants invalid, and moves the tip to the most-work header left.
    pub fn invalidate(&mut self, hash: BlockHash) {
        self.invalid.insert(hash);
        let descendants: Vec<BlockHash> = self
            .entries
            .keys()
            .filter(|&&other| self.descends(other, hash))
            .copied()
            .collect();
        for descendant in &descendants {
            self.invalid.insert(*descendant);
        }
        for invalid in std::iter::once(hash).chain(descendants) {
            self.entries.remove(&invalid);
        }
        let best = self
            .entries
            .iter()
            .max_by_key(|(_, entry)| entry.work)
            .map(|(hash, _)| *hash)
            .expect("genesis stays");
        self.main.truncate(1);
        self.set_best(best);
    }

    /// Whether `hash` descends from `ancestor`, or is it.
    fn descends(&self, hash: BlockHash, ancestor: BlockHash) -> bool {
        let Some(height) = self.entries.get(&ancestor).map(|entry| entry.height) else {
            return false;
        };
        self.ancestor(&hash, height) == Some(ancestor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::block::Version;
    use bitcoin::hashes::Hash;
    use bitcoin::{Target, TxMerkleNode};

    /// A child of `parent` at `time` with `bits`, with a nonce that meets them (or not, if `meets` is false).
    fn child(parent: &Header, time: u32, bits: CompactTarget, meets: bool) -> Header {
        let mut header = Header {
            version: Version::TWO,
            prev_blockhash: parent.block_hash(),
            merkle_root: TxMerkleNode::all_zeros(),
            time,
            bits,
            nonce: 0,
        };
        while header.validate_pow(Target::from_compact(bits)).is_ok() != meets {
            header.nonce += 1;
        }
        header
    }

    fn regtest() -> (HeaderChain, Header) {
        let chain = HeaderChain::new(Network::Regtest);
        let genesis = chain.get(&chain.genesis()).unwrap().header;
        (chain, genesis)
    }

    #[test]
    fn a_header_must_link_carry_the_required_target_and_meet_it() {
        let (mut chain, genesis) = regtest();
        let bits = genesis.bits;
        let orphan = child(&child(&genesis, 1, bits, true), 2, bits, true);
        assert_eq!(chain.accept(orphan), Err(HeaderError::UnknownParent));
        let easier = CompactTarget::from_consensus(0x2100_ffff);
        assert_eq!(
            chain.accept(child(&genesis, 1, easier, true)),
            Err(HeaderError::WrongTarget)
        );
        assert_eq!(
            chain.accept(child(&genesis, 1, bits, false)),
            Err(HeaderError::BadProofOfWork)
        );
        let good = child(&genesis, genesis.time + 1, bits, true);
        assert_eq!(chain.accept(good), Ok(true));
        assert_eq!(chain.accept(good), Ok(false));
        assert_eq!(chain.best(), (good.block_hash(), 1));
    }

    #[test]
    fn the_tip_is_the_header_with_most_work_and_ties_keep_the_first() {
        let (mut chain, genesis) = regtest();
        let bits = genesis.bits;
        let a1 = child(&genesis, 1, bits, true);
        let b1 = child(&genesis, 2, bits, true);
        chain.accept(a1).unwrap();
        chain.accept(b1).unwrap();
        assert_eq!(chain.best().0, a1.block_hash());
        let b2 = child(&b1, 3, bits, true);
        chain.accept(b2).unwrap();
        assert_eq!(chain.best(), (b2.block_hash(), 2));
        assert_eq!(chain.ancestor(&b2.block_hash(), 1), Some(b1.block_hash()));
    }

    #[test]
    fn an_invalid_block_takes_its_descendants_and_the_tip_falls_back() {
        let (mut chain, genesis) = regtest();
        let bits = genesis.bits;
        let a1 = child(&genesis, 1, bits, true);
        let b1 = child(&genesis, 2, bits, true);
        let b2 = child(&b1, 3, bits, true);
        for header in [a1, b1, b2] {
            chain.accept(header).unwrap();
        }
        chain.invalidate(b1.block_hash());
        assert_eq!(chain.best(), (a1.block_hash(), 1));
        assert_eq!(
            chain.accept(child(&b1, 4, bits, true)),
            Err(HeaderError::InvalidAncestor)
        );
        assert!(chain.get(&b2.block_hash()).is_none());
    }

    #[test]
    fn the_target_changes_at_each_retarget_by_the_time_the_period_took() {
        // Four blocks a period, ten minutes apart; the easiest target is regtest's.
        let mut params = Params::REGTEST;
        params.no_pow_retargeting = false;
        params.allow_min_difficulty_blocks = false;
        params.pow_target_timespan = 4 * 600;
        let genesis = bitcoin::constants::genesis_block(Network::Regtest).header;
        let mut chain = HeaderChain::with_params(params.clone(), genesis);
        let mut tip = genesis;
        for height in 1..4 {
            // A period that takes a quarter of its time: the next target is four times harder.
            tip = child(&tip, genesis.time + height * 150, genesis.bits, true);
            chain.accept(tip).unwrap();
        }
        let expected = CompactTarget::from_next_work_required(genesis.bits, 3 * 150, &params);
        assert_ne!(expected, genesis.bits);
        assert_eq!(
            chain.accept(child(&tip, tip.time + 600, genesis.bits, true)),
            Err(HeaderError::WrongTarget)
        );
        assert_eq!(
            chain.accept(child(&tip, tip.time + 600, expected, true)),
            Ok(true)
        );
    }

    #[test]
    fn the_locator_walks_back_ten_by_one_then_doubling_to_genesis() {
        let (mut chain, genesis) = regtest();
        let mut tip = genesis;
        for time in 1..=30 {
            tip = child(&tip, time, genesis.bits, true);
            chain.accept(tip).unwrap();
        }
        let heights: Vec<u32> = chain
            .locator()
            .iter()
            .map(|hash| chain.get(hash).unwrap().height)
            .collect();
        assert_eq!(
            heights,
            [30, 29, 28, 27, 26, 25, 24, 23, 22, 21, 19, 15, 7, 0]
        );
    }
}
