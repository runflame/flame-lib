//! The seal chains (flame-spec `consensus/seal-chain.md`, "Seal chain"; `consensus/seal-preagreement.md`, "Bitcoin
//! records" and "BFT membership and weight"): burns, seals of Flame blocks, BFT keys and peer addresses, replayed from
//! the transactions of the active Bitcoin chain, with no I/O. The caller hands it each block the Bitcoin node connects,
//! and takes the top one back on a reorg.
//!
//! - **Records.** An output whose script is `OP_RETURN`, then one direct push of 1 to 75 bytes: a four-byte selector,
//!   its required fields, then extension bytes, ignored, as is anything after the push. `BURN` reward address (56
//!   bytes), start height `S` (4), duration `d` (2); `SEAL` height (4), Flame block hash (32); `ID01` key (56), which is
//!   also the key its node links with; `ID00`, no fields, which clears it; `ADDR` IPv6 address (16, IPv4 mapped) and
//!   port (2), where the node takes calls.
//!   Numbers are little-endian. A push too short for its fields, or of another encoding, is no record.
//! - **Replay** begins at Bitcoin height `G − `[`REPLAY`], `G` the genesis Flame block's target height; anything
//!   earlier is ignored. A transaction is followed if it spends a chain's output or makes a well-formed burn; records
//!   elsewhere are nothing.
//! - **Burns.** Well formed if `d ≥ `[`MIN_DURATION`], its voting power `V = floor(B / d) ≥ 1` for the `B` satoshis
//!   burned, and its last target `L = S + d − 1 ≤ `[`MAX_LAST`]. A burn confirmed at `b` votes at each target from
//!   `max(G + 1, S, b + `[`CONFIRMED`]`)` through `L`; the scheduled total of a target counts every well-formed burn
//!   voting at it, whatever becomes of its chain.
//! - **Chains.** A followed transaction merges the chains its inputs carry into the first one's (burns together, the
//!   highest last sealed height, forfeiting the unused rights through it), adds its burns, a new chain starting at its
//!   first output that is not `OP_RETURN`, then takes its seals, and carries the chain on to that output, or ends it if
//!   there is none. A chain retires at the end of the block at the deadline of the latest last target of its burns: its
//!   output carries nothing on.
//! - **Seals.** A seal of target `H` is well formed if its output carries no value, `H ≥ 1`,
//!   `H − 1 ≤ nLockTime < 500,000,000`, and some input's `nSequence` is not final. Seals of a transaction are taken
//!   in output order; one at or below the chain's last sealed height is ignored. Any other advances it to `H`,
//!   forfeiting the rights skipped and using up those at `H`: their power counts for the sealed block if the seal is
//!   confirmed by the deadline of `H`, and for nothing later.
//! - **Clock.** Each target `h` past genesis has one deadline on every Flame fork, `E_h = T_{h−1} + `[`D`], where
//!   `T_G = G` and `T_h` is the first Bitcoin height from `h` and `T_{h−1}` on at which one hash has a majority, more
//!   than half the scheduled total, or `E_h` arrives. A deadline is unknown, so not past, until the target before
//!   ticks. A target no hash gets a majority of, one with nothing scheduled too, holds the clock until its deadline.
//! - **Weight.** A block's [`crate::choice::weight`]: the power of the timely seals of its height and hash, over the
//!   scheduled total of the height. Fork choice may count it once it has a majority or its deadline arrives.
//! - **Keys and addresses.** An `ID01` sets the chain's key and an `ID00` clears it, the last one of a transaction
//!   winning; the `ADDR`s of a transaction replace the chain's list. Merged chains keep those of the first input's
//!   chain, even if it has none.
//! - **Members.** The minters of the group of Bitcoin height `H`, `G(H)`, are the chains as they stood at block
//!   `H − `[`VIEW`], each with the power of its burns voting at `H`, under the key it had there. A chain with no key
//!   there is no member. Chains with one key weigh together, as one minter.
//!
//! Everything lives in memory, with what each block changed so a reorg of any depth can take it back. Ended burns
//! and the record of old blocks are kept for now.

use std::collections::{BTreeMap, HashMap};
use std::net::Ipv6Addr;

use bitcoin::{Block, BlockHash, OutPoint, Script, Transaction};

use crate::choice::{self, Weights};

/// How many Bitcoin blocks after the clock ticks for a target the next target's deadline comes: the last block whose
/// seals of it weigh.
pub const D: u32 = 6;

/// How many Bitcoin blocks before genesis's target height replay begins.
pub const REPLAY: u32 = 288;

/// How many Bitcoin blocks after the one confirming it a burn first votes.
pub const CONFIRMED: u32 = 6;

/// How many blocks a burn lasts at least; a shorter one is no burn.
pub const MIN_DURATION: u16 = 144;

/// The latest last target a burn may have: seals' locktimes count heights below 500,000,000.
pub const MAX_LAST: u64 = 500_000_000;

/// How far below a group's height `H` it reads the seal chains, burns and keys: as they stood at block `H - VIEW`.
pub const VIEW: u32 = 6;

/// How many bytes a key or a reward address takes.
pub const KEY: usize = 56;

/// A key or a reward address, as the records carry it.
pub type Key = [u8; KEY];

const OP_RETURN: u8 = 0x6a;
const MAX_PUSH: u8 = 75;
const LOCKTIME_THRESHOLD: u32 = 500_000_000;

const BURN: &[u8; 4] = b"BURN";
const SEAL: &[u8; 4] = b"SEAL";
const IDENTITY: &[u8; 4] = b"ID01";
const NO_IDENTITY: &[u8; 4] = b"ID00";
const ADDRESS: &[u8; 4] = b"ADDR";

/// A well-formed burn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Burn {
    /// The output that burned, which names it.
    pub outpoint: OutPoint,
    /// The satoshis burned, `B`.
    pub amount: u64,
    /// Where its rewards go.
    pub reward: Key,
    /// Its start height, `S`.
    pub start: u32,
    /// How many targets it lasts, `d`.
    pub duration: u16,
    /// The height of the Bitcoin block that confirmed it.
    pub confirmed: u32,
    /// The first target it votes at; past [`Self::last`] it votes at none.
    pub first: u32,
}

impl Burn {
    /// Its voting power at each target it votes at, `V = floor(B / d)`.
    #[must_use]
    pub fn power(&self) -> u64 {
        self.amount / u64::from(self.duration)
    }

    /// Its last target, `L = S + d − 1`.
    #[must_use]
    pub fn last(&self) -> u32 {
        self.start + u32::from(self.duration) - 1
    }

    /// Whether it votes at target `height`.
    #[must_use]
    pub fn votes(&self, height: u32) -> bool {
        self.first <= height && height <= self.last()
    }
}

/// A seal of a Flame block that advanced its chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seal {
    /// The chain that sealed it.
    pub chain: OutPoint,
    /// Its target height.
    pub height: u32,
    /// The Flame block.
    pub hash: [u8; 32],
    /// The height of the Bitcoin block that confirmed it.
    pub confirmed: u32,
    /// The voting power it gives the block: its chain's rights at the height, none if it came late.
    pub power: u64,
}

/// Where a seal chain's node takes calls; the caller links with the chain's key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
    /// Its IP address, IPv4 mapped into IPv6.
    pub ip: Ipv6Addr,
    /// Its port.
    pub port: u16,
}

/// A live seal chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealChain {
    /// The output it was born at, which names it.
    pub id: OutPoint,
    /// The output that carries it now.
    pub output: OutPoint,
    /// Its burns.
    pub burns: Vec<Burn>,
    /// Its BFT key.
    pub key: Option<Key>,
    /// The last target it sealed.
    pub sealed: Option<u32>,
    /// Where its node takes calls: its latest list.
    pub addresses: Vec<Address>,
}

impl SealChain {
    /// The voting power of its burns at target `height`.
    #[must_use]
    pub fn power(&self, height: u32) -> u64 {
        self.burns
            .iter()
            .filter(|burn| burn.votes(height))
            .map(Burn::power)
            .sum()
    }

    /// The latest last target of its burns, `Lmax`.
    fn last(&self) -> u32 {
        self.burns.iter().map(Burn::last).max().unwrap_or(0)
    }
}

/// A minter at a Bitcoin height: a BFT key and its voting power.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    /// Its BFT key.
    pub key: Key,
    /// The voting power of its burns at the height.
    pub power: u64,
}

/// What one Bitcoin block changed.
#[derive(Debug, Clone)]
struct Change {
    hash: BlockHash,
    height: u32,
    /// Each chain it touched, as it was before: `None` for one born in it.
    before: HashMap<OutPoint, Option<SealChain>>,
    /// How many burns there were before it.
    burns: usize,
    /// The target of each seal it added, in order.
    seals: Vec<u32>,
    /// How many times the clock had ticked before it.
    ticks: usize,
}

/// A record of an `OP_RETURN` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Record {
    Burn {
        reward: Key,
        start: u32,
        duration: u16,
    },
    Seal {
        height: u32,
        hash: [u8; 32],
    },
    Key(Key),
    NoKey,
    Address(Address),
}

impl Record {
    /// The record `script` carries, if any.
    fn read(script: &Script) -> Option<Self> {
        let [OP_RETURN, length, rest @ ..] = script.as_bytes() else {
            return None;
        };
        if !(1..=MAX_PUSH).contains(length) {
            return None;
        }
        let payload = rest.get(..usize::from(*length))?;
        let (selector, fields) = payload.split_first_chunk::<4>()?;
        match selector {
            BURN => {
                let (reward, fields) = fields.split_first_chunk::<KEY>()?;
                let (start, fields) = fields.split_first_chunk::<4>()?;
                let (duration, _) = fields.split_first_chunk::<2>()?;
                Some(Self::Burn {
                    reward: *reward,
                    start: u32::from_le_bytes(*start),
                    duration: u16::from_le_bytes(*duration),
                })
            }
            SEAL => {
                let (height, fields) = fields.split_first_chunk::<4>()?;
                let (hash, _) = fields.split_first_chunk::<32>()?;
                Some(Self::Seal {
                    height: u32::from_le_bytes(*height),
                    hash: *hash,
                })
            }
            IDENTITY => Some(Self::Key(*fields.split_first_chunk::<KEY>()?.0)),
            NO_IDENTITY => Some(Self::NoKey),
            ADDRESS => {
                let (ip, fields) = fields.split_first_chunk::<16>()?;
                let (port, _) = fields.split_first_chunk::<2>()?;
                Some(Self::Address(Address {
                    ip: Ipv6Addr::from(*ip),
                    port: u16::from_le_bytes(*port),
                }))
            }
            _ => None,
        }
    }
}

/// The seal chains of the active Bitcoin chain.
#[derive(Debug)]
pub struct Seals {
    /// The genesis Flame block's target height, `G`.
    genesis: u32,
    chains: HashMap<OutPoint, SealChain>,
    /// The chain each output carries.
    carriers: HashMap<OutPoint, OutPoint>,
    /// The well-formed burns, in the order they were confirmed.
    burns: Vec<Burn>,
    /// The seals that advanced their chains, by target, in the order they were confirmed.
    seals: BTreeMap<u32, Vec<Seal>>,
    /// The clock: `T_h` of each target from genesis on, as far as it has ticked.
    ticks: Vec<u32>,
    changes: Vec<Change>,
}

impl Seals {
    /// No chains, no blocks, for the genesis Flame block of target height `genesis`.
    #[must_use]
    pub fn new(genesis: u32) -> Self {
        Self {
            genesis,
            chains: HashMap::new(),
            carriers: HashMap::new(),
            burns: Vec::new(),
            seals: BTreeMap::new(),
            ticks: vec![genesis],
            changes: Vec::new(),
        }
    }

    /// The live chains, in no order.
    pub fn chains(&self) -> impl Iterator<Item = &SealChain> {
        self.chains.values()
    }

    /// The live chain named `id`.
    #[must_use]
    pub fn chain(&self, id: &OutPoint) -> Option<&SealChain> {
        self.chains.get(id)
    }

    /// The hash and height of the last block it took, if any.
    #[must_use]
    pub fn top(&self) -> Option<(BlockHash, u32)> {
        self.changes
            .last()
            .map(|change| (change.hash, change.height))
    }

    /// Takes the block at `height`, connected on top.
    pub fn connect(&mut self, block: &Block, height: u32) {
        let mut change = Change {
            hash: block.block_hash(),
            height,
            before: HashMap::new(),
            burns: self.burns.len(),
            seals: Vec::new(),
            ticks: self.ticks.len(),
        };
        if height >= self.genesis.saturating_sub(REPLAY) {
            for tx in &block.txdata {
                self.take(tx, &mut change);
            }
        }
        self.run_clock(height);
        let retired: Vec<OutPoint> = self
            .chains
            .values()
            .filter(|chain| {
                self.deadline(chain.last())
                    .is_some_and(|deadline| height >= deadline)
            })
            .map(|chain| chain.id)
            .collect();
        for id in retired {
            self.remove(id, &mut change);
        }
        self.changes.push(change);
    }

    /// Ticks the clock for each target that has a majority or is at its deadline, the block at `now` taken.
    fn run_clock(&mut self, now: u32) {
        while let Some(next) = u32::try_from(self.ticks.len())
            .ok()
            .and_then(|ticks| self.genesis.checked_add(ticks))
            .filter(|&next| next <= now)
        {
            let expired = self.deadline(next).is_some_and(|deadline| now >= deadline);
            let sealed = self.seals.get(&next).into_iter().flatten();
            if !expired
                && !sealed
                    .into_iter()
                    .any(|seal| self.majority(next, &seal.hash))
            {
                return;
            }
            self.ticks.push(now);
        }
    }

    /// Takes back the top block, `hash`, disconnected; `false`, changing nothing, if it is not the top.
    pub fn disconnect(&mut self, hash: &BlockHash) -> bool {
        if self
            .changes
            .last()
            .is_none_or(|change| change.hash != *hash)
        {
            return false;
        }
        let Some(change) = self.changes.pop() else {
            return false;
        };
        self.burns.truncate(change.burns);
        self.ticks.truncate(change.ticks);
        for height in change.seals {
            if let Some(seals) = self.seals.get_mut(&height) {
                seals.pop();
                if seals.is_empty() {
                    self.seals.remove(&height);
                }
            }
        }
        for (id, before) in change.before {
            if let Some(chain) = self.chains.remove(&id) {
                self.carriers.remove(&chain.output);
            }
            if let Some(chain) = before {
                self.carriers.insert(chain.output, id);
                self.chains.insert(id, chain);
            }
        }
        true
    }

    /// The scheduled total of target `height`, `N[h]`: the power of every well-formed burn voting at it.
    #[must_use]
    pub fn scheduled(&self, height: u32) -> u64 {
        self.burns
            .iter()
            .filter(|burn| burn.votes(height))
            .map(Burn::power)
            .sum()
    }

    /// The seals of target `height` that advanced their chains, in the order they were confirmed.
    #[must_use]
    pub fn seals(&self, height: u32) -> Vec<Seal> {
        self.seals.get(&height).cloned().unwrap_or_default()
    }

    /// The voting power of the timely seals of the Flame block `hash` at target `height`.
    #[must_use]
    pub fn power(&self, height: u32, hash: &[u8; 32]) -> u64 {
        self.seals
            .get(&height)
            .into_iter()
            .flatten()
            .filter(|seal| seal.hash == *hash)
            .map(|seal| seal.power)
            .sum()
    }

    /// The deadline of target `height`, `E_h`: the last Bitcoin height whose seals of it weigh, on every Flame fork.
    /// `None` while the clock has not ticked for the target before, so it cannot be past. Genesis's height for any
    /// target up to it.
    #[must_use]
    pub fn deadline(&self, height: u32) -> Option<u32> {
        if height <= self.genesis {
            return Some(self.genesis);
        }
        let before = usize::try_from(height - self.genesis - 1).ok()?;
        self.ticks.get(before).map(|tick| tick.saturating_add(D))
    }

    /// Whether the Flame block `hash` has a majority at target `height`: more than half the scheduled total.
    #[must_use]
    pub fn majority(&self, height: u32, hash: &[u8; 32]) -> bool {
        2 * u128::from(self.power(height, hash)) > u128::from(self.scheduled(height))
    }

    /// Whether fork choice may count the Flame block `hash` of target `height` as of the last block taken, its parent
    /// aside: Bitcoin has reached the height, and the block has a majority or the deadline has arrived.
    #[must_use]
    pub fn unlocked(&self, height: u32, hash: &[u8; 32]) -> bool {
        self.top().is_some_and(|(_, now)| {
            now >= height
                && (self
                    .deadline(height)
                    .is_some_and(|deadline| now >= deadline)
                    || self.majority(height, hash))
        })
    }

    /// The direct weight of the Flame block `hash` at target `height`.
    #[must_use]
    pub fn weight(&self, height: u32, hash: &[u8; 32]) -> u64 {
        choice::weight(self.power(height, hash), self.scheduled(height))
    }

    /// The direct weight of every Flame block some timely seal gives power, for [`choice::tip`].
    #[must_use]
    pub fn weights(&self) -> Weights {
        let mut powers: HashMap<(u32, [u8; 32]), u64> = HashMap::new();
        for seal in self.seals.values().flatten() {
            if seal.power > 0 {
                *powers.entry((seal.height, seal.hash)).or_default() += seal.power;
            }
        }
        powers
            .into_iter()
            .map(|((height, hash), power)| {
                let weight = choice::weight(power, self.scheduled(height));
                ((height, hash), weight)
            })
            .collect()
    }

    /// The minters of the group of Bitcoin height `height`, by key: the chains as of block `height - VIEW`.
    #[must_use]
    pub fn members(&self, height: u32) -> Vec<Member> {
        let mut powers: BTreeMap<Key, u64> = BTreeMap::new();
        for chain in self.as_of(height.saturating_sub(VIEW)).values() {
            if let Some(key) = chain.key {
                *powers.entry(key).or_default() += chain.power(height);
            }
        }
        powers
            .into_iter()
            .filter(|&(_, power)| power > 0)
            .map(|(key, power)| Member { key, power })
            .collect()
    }

    /// The chains as they stood at block `settled`.
    fn as_of(&self, settled: u32) -> HashMap<OutPoint, SealChain> {
        let mut chains = self.chains.clone();
        for change in self
            .changes
            .iter()
            .rev()
            .take_while(|change| change.height > settled)
        {
            for (id, before) in &change.before {
                match before {
                    Some(chain) => chains.insert(*id, chain.clone()),
                    None => chains.remove(id),
                };
            }
        }
        chains
    }

    /// The burn `record` makes at output `outpoint` of `amount` satoshis, confirmed at `confirmed`, if well formed.
    fn burn(
        &self,
        outpoint: OutPoint,
        amount: u64,
        record: Record,
        confirmed: u32,
    ) -> Option<Burn> {
        let Record::Burn {
            reward,
            start,
            duration,
        } = record
        else {
            return None;
        };
        if duration < MIN_DURATION || amount / u64::from(duration) == 0 {
            return None;
        }
        if u64::from(start) + u64::from(duration) - 1 > MAX_LAST {
            return None;
        }
        let first = (self.genesis.saturating_add(1))
            .max(start)
            .max(confirmed.saturating_add(CONFIRMED));
        Some(Burn {
            outpoint,
            amount,
            reward,
            start,
            duration,
            confirmed,
            first,
        })
    }

    fn take(&mut self, tx: &Transaction, change: &mut Change) {
        let txid = tx.compute_txid();
        let spent: Vec<OutPoint> = tx
            .input
            .iter()
            .filter_map(|input| self.carriers.get(&input.previous_output).copied())
            .collect();
        let mut records = Vec::new();
        let mut carrier = None;
        for (vout, output) in (0u32..).zip(&tx.output) {
            if output.script_pubkey.as_bytes().first() == Some(&OP_RETURN) {
                if let Some(record) = Record::read(&output.script_pubkey) {
                    records.push((OutPoint::new(txid, vout), output.value.to_sat(), record));
                }
            } else if carrier.is_none() {
                carrier = Some(OutPoint::new(txid, vout));
            }
        }
        let burns: Vec<Burn> = records
            .iter()
            .filter_map(|&(outpoint, amount, record)| {
                self.burn(outpoint, amount, record, change.height)
            })
            .collect();
        if spent.is_empty() && burns.is_empty() {
            return;
        }
        self.burns.extend(&burns);

        let mut joined = spent
            .iter()
            .map(|&id| self.remove(id, change))
            .collect::<Vec<_>>()
            .into_iter();
        let mut chain = match joined.next() {
            Some(chain) => chain,
            None => {
                let Some(output) = carrier else {
                    return;
                };
                change.before.entry(output).or_insert(None);
                SealChain {
                    id: output,
                    output,
                    burns: Vec::new(),
                    key: None,
                    sealed: None,
                    addresses: Vec::new(),
                }
            }
        };
        for other in joined {
            chain.burns.extend(other.burns);
            chain.sealed = chain.sealed.max(other.sealed);
        }
        chain.burns.extend(burns);

        let unlocking = tx
            .input
            .iter()
            .any(|input| input.sequence.to_consensus_u32() != u32::MAX);
        let lock = tx.lock_time.to_consensus_u32();
        let mut addresses = Vec::new();
        for (_, amount, record) in records {
            match record {
                Record::Burn { .. } => {}
                Record::Seal { height, hash } => {
                    let well_formed = amount == 0
                        && height >= 1
                        && height - 1 <= lock
                        && lock < LOCKTIME_THRESHOLD
                        && unlocking;
                    if !well_formed || chain.sealed.is_some_and(|sealed| height <= sealed) {
                        continue;
                    }
                    chain.sealed = Some(height);
                    let timely = change.height >= height
                        && self
                            .deadline(height)
                            .is_none_or(|deadline| change.height <= deadline);
                    change.seals.push(height);
                    self.seals.entry(height).or_default().push(Seal {
                        chain: chain.id,
                        height,
                        hash,
                        confirmed: change.height,
                        power: if timely { chain.power(height) } else { 0 },
                    });
                }
                Record::Key(key) => chain.key = Some(key),
                Record::NoKey => chain.key = None,
                Record::Address(address) => addresses.push(address),
            }
        }
        if !addresses.is_empty() {
            chain.addresses = addresses;
        }
        let Some(output) = carrier else {
            return;
        };
        chain.output = output;
        self.carriers.insert(chain.output, chain.id);
        self.chains.insert(chain.id, chain);
    }

    /// Takes chain `id` out, remembering in `change` how it was before the block.
    fn remove(&mut self, id: OutPoint, change: &mut Change) -> SealChain {
        let chain = self.chains.remove(&id).expect("carried chains exist");
        self.carriers.remove(&chain.output);
        change
            .before
            .entry(id)
            .or_insert_with(|| Some(chain.clone()));
        chain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::absolute::LockTime;
    use bitcoin::block::{Header, Version};
    use bitcoin::hashes::Hash;
    use bitcoin::opcodes::all::OP_RETURN as RETURN;
    use bitcoin::script::{Builder, PushBytesBuf};
    use bitcoin::transaction::Version as TxVersion;
    use bitcoin::{
        Amount, CompactTarget, ScriptBuf, Sequence, TxIn, TxMerkleNode, TxOut, Txid, Witness,
    };

    const REWARD: Key = [7; KEY];
    const KEY_A: Key = [0xa; KEY];
    const KEY_B: Key = [0xb; KEY];

    /// An `OP_RETURN` output of one push of `payload`, carrying `sats`.
    fn record(payload: &[u8], sats: u64) -> TxOut {
        raw(
            Builder::new()
                .push_opcode(RETURN)
                .push_slice(PushBytesBuf::try_from(payload.to_vec()).expect("short"))
                .into_script()
                .into_bytes(),
            sats,
        )
    }

    /// An output of script `bytes`, carrying `sats`.
    fn raw(bytes: Vec<u8>, sats: u64) -> TxOut {
        TxOut {
            value: Amount::from_sat(sats),
            script_pubkey: ScriptBuf::from_bytes(bytes),
        }
    }

    fn burn_payload(start: u32, duration: u16) -> Vec<u8> {
        [
            BURN.as_slice(),
            &REWARD,
            &start.to_le_bytes(),
            &duration.to_le_bytes(),
        ]
        .concat()
    }

    fn burn(sats: u64, start: u32, duration: u16) -> TxOut {
        record(&burn_payload(start, duration), sats)
    }

    fn seal_payload(height: u32, hash: u8) -> Vec<u8> {
        [SEAL.as_slice(), &height.to_le_bytes(), &[hash; 32]].concat()
    }

    fn seal(height: u32, hash: u8) -> TxOut {
        record(&seal_payload(height, hash), 0)
    }

    fn key(key: Key) -> TxOut {
        record(&[IDENTITY.as_slice(), &key].concat(), 0)
    }

    fn address(port: u16) -> TxOut {
        record(
            &[
                ADDRESS.as_slice(),
                &Ipv6Addr::LOCALHOST.octets(),
                &port.to_le_bytes(),
            ]
            .concat(),
            0,
        )
    }

    fn pay(sats: u64) -> TxOut {
        raw(vec![0x51], sats)
    }

    /// A transaction spending `inputs`, or a fresh coin numbered `tag` if none, with `lock` as its locktime and
    /// sequences that let it count.
    fn tx(inputs: &[OutPoint], outputs: Vec<TxOut>, lock: u32, tag: u8) -> Transaction {
        let inputs = if inputs.is_empty() {
            vec![OutPoint::new(Txid::from_byte_array([tag; 32]), 0)]
        } else {
            inputs.to_vec()
        };
        Transaction {
            version: TxVersion::TWO,
            lock_time: LockTime::from_consensus(lock),
            input: inputs
                .into_iter()
                .map(|previous_output| TxIn {
                    previous_output,
                    script_sig: ScriptBuf::new(),
                    sequence: Sequence::ENABLE_LOCKTIME_NO_RBF,
                    witness: Witness::new(),
                })
                .collect(),
            output: outputs,
        }
    }

    fn block(height: u32, txdata: Vec<Transaction>) -> Block {
        Block {
            header: Header {
                version: Version::TWO,
                prev_blockhash: BlockHash::all_zeros(),
                merkle_root: TxMerkleNode::all_zeros(),
                time: height,
                bits: CompactTarget::from_consensus(0x207f_ffff),
                nonce: 0,
            },
            txdata,
        }
    }

    /// Connects `txs` in one block at `height`; returns its hash.
    fn connect(seals: &mut Seals, height: u32, txs: Vec<Transaction>) -> BlockHash {
        let block = block(height, txs);
        seals.connect(&block, height);
        block.block_hash()
    }

    /// Connects empty blocks from `from` to `to`, both included.
    fn idle(seals: &mut Seals, from: u32, to: u32) {
        for height in from..=to {
            connect(seals, height, vec![]);
        }
    }

    fn carried(tx: &Transaction, vout: u32) -> OutPoint {
        OutPoint::new(tx.compute_txid(), vout)
    }

    /// A chain born at block 10 of a burn of 144,000 satoshis from target 20 for 144: 1,000 a target. The seals, with
    /// genesis at 0, and the chain's output.
    fn one_chain() -> (Seals, OutPoint) {
        let mut seals = Seals::new(0);
        let birth = tx(&[], vec![burn(144_000, 20, 144), pay(500)], 0, 1);
        let id = carried(&birth, 1);
        connect(&mut seals, 10, vec![birth]);
        (seals, id)
    }

    #[test]
    fn a_burn_gives_birth_to_a_chain_at_its_first_output_that_is_not_op_return() {
        let (seals, id) = one_chain();
        let chain = seals.chain(&id).expect("born");
        assert_eq!(chain.output, id);
        assert_eq!(
            chain.burns,
            [Burn {
                outpoint: OutPoint::new(id.txid, 0),
                amount: 144_000,
                reward: REWARD,
                start: 20,
                duration: 144,
                confirmed: 10,
                first: 20,
            }]
        );
        assert_eq!(
            (
                chain.power(19),
                chain.power(20),
                chain.power(163),
                chain.power(164)
            ),
            (0, 1_000, 1_000, 0)
        );
    }

    #[test]
    fn voting_power_is_the_whole_satoshis_a_target_and_the_rest_earns_nothing() {
        let mut seals = Seals::new(0);
        let odd = tx(&[], vec![burn(1_000, 20, 144), pay(1)], 0, 1);
        connect(&mut seals, 10, vec![odd.clone()]);
        assert_eq!(seals.chain(&carried(&odd, 1)).expect("born").power(20), 6);
        assert_eq!(seals.scheduled(20), 6);
    }

    #[test]
    fn a_burn_votes_from_genesis_its_start_or_six_blocks_after_it_whichever_is_latest() {
        let mut seals = Seals::new(100);
        let early = tx(&[], vec![burn(144_000, 50, 144), pay(1)], 0, 1);
        let late = tx(&[], vec![burn(144_000, 101, 144), pay(1)], 0, 2);
        connect(&mut seals, 96, vec![early.clone(), late.clone()]);
        let first = |tx: &Transaction| seals.chain(&carried(tx, 1)).expect("born").burns[0].first;
        assert_eq!(
            first(&early),
            102,
            "start before genesis; six blocks after 96"
        );
        assert_eq!(first(&late), 102, "the spec's G − 4");
        assert_eq!(seals.scheduled(101), 0);
        assert_eq!(seals.scheduled(102), 2_000);
        assert_eq!(seals.scheduled(193), 2_000, "the early burn's last target");
        assert_eq!(seals.scheduled(194), 1_000);
    }

    #[test]
    fn replay_begins_288_blocks_before_genesis() {
        let mut seals = Seals::new(1_000);
        let before = tx(&[], vec![burn(144_000, 1_001, 144), pay(1)], 0, 1);
        let at = tx(&[], vec![burn(144_000, 1_001, 144), pay(1)], 0, 2);
        connect(&mut seals, 711, vec![before.clone()]);
        connect(&mut seals, 712, vec![at.clone()]);
        assert!(seals.chain(&carried(&before, 1)).is_none());
        assert!(seals.chain(&carried(&at, 1)).is_some());
        assert_eq!(seals.scheduled(1_001), 1_000);
        connect(
            &mut seals,
            713,
            vec![tx(&[carried(&before, 1)], vec![key(KEY_A), pay(1)], 0, 0)],
        );
        assert_eq!(seals.chains().count(), 1, "its output carries nothing");
    }

    #[test]
    fn an_ill_formed_burn_counts_for_nothing() {
        let mut seals = Seals::new(0);
        let short = tx(&[], vec![burn(144_000, 20, 143), pay(1)], 0, 1);
        let powerless = tx(&[], vec![burn(143, 20, 144), pay(1)], 0, 2);
        let past = tx(
            &[],
            vec![burn(144_000, 500_000_000 - 142, 144), pay(1)],
            0,
            3,
        );
        let latest = tx(
            &[],
            vec![burn(144_000, 500_000_000 - 143, 144), pay(1)],
            0,
            4,
        );
        connect(&mut seals, 10, vec![short, powerless, past, latest.clone()]);
        assert_eq!(seals.chains().count(), 1);
        assert!(
            seals.chain(&carried(&latest, 1)).is_some(),
            "L = 500,000,000"
        );
        assert_eq!(seals.scheduled(20), 0);

        let (mut seals, id) = one_chain();
        connect(
            &mut seals,
            11,
            vec![tx(&[id], vec![burn(1_000, 20, 143), pay(1)], 0, 0)],
        );
        assert_eq!(seals.chain(&id).expect("carried on").burns.len(), 1);
        assert_eq!(seals.scheduled(20), 1_000);
    }

    #[test]
    fn a_burn_with_no_other_output_has_no_chain_yet_is_scheduled() {
        let mut seals = Seals::new(0);
        connect(
            &mut seals,
            10,
            vec![tx(&[], vec![burn(144_000, 20, 144)], 0, 1)],
        );
        assert_eq!(seals.chains().count(), 0);
        assert_eq!(seals.scheduled(20), 1_000);
    }

    #[test]
    fn a_record_is_one_direct_push_whose_extension_and_trailing_bytes_are_ignored() {
        let mut seals = Seals::new(0);
        let mut extended = burn_payload(20, 144);
        extended.extend([0xee; 9]);
        let mut trailing = record(&extended, 144_000).script_pubkey.into_bytes();
        trailing.extend([0x6a, 0x01]);
        let good = tx(&[], vec![raw(trailing, 144_000), pay(1)], 0, 1);

        let mut too_long = burn_payload(20, 144);
        too_long.extend([0xee; 10]);
        let split = raw(
            Builder::new()
                .push_opcode(RETURN)
                .push_slice(PushBytesBuf::try_from(burn_payload(20, 144)[..40].to_vec()).unwrap())
                .push_slice(PushBytesBuf::try_from(burn_payload(20, 144)[40..].to_vec()).unwrap())
                .into_script()
                .into_bytes(),
            144_000,
        );
        let mut truncated = record(&burn_payload(20, 144), 144_000)
            .script_pubkey
            .into_bytes();
        truncated.pop();
        let unknown = record(
            &[b"BURX".as_slice(), &burn_payload(20, 144)[4..]].concat(),
            144_000,
        );
        // A length byte of 76 is `OP_PUSHDATA1`, whatever follows.
        let bare_76 = [[OP_RETURN, 76].as_slice(), &too_long].concat();
        let bad = [
            record(&too_long, 144_000),
            raw(bare_76, 144_000),
            split,
            raw(truncated, 144_000),
            unknown,
        ];
        let bad: Vec<Transaction> = (2..)
            .zip(bad)
            .map(|(tag, output)| tx(&[], vec![output, pay(1)], 0, tag))
            .collect();
        connect(&mut seals, 10, [vec![good.clone()], bad].concat());

        assert_eq!(seals.chains().count(), 1);
        assert_eq!(
            seals.chain(&carried(&good, 1)).expect("born").burns.len(),
            1
        );
    }

    #[test]
    fn records_outside_a_chain_are_nothing() {
        let mut seals = Seals::new(0);
        let stray = tx(
            &[],
            vec![key(KEY_A), seal(9, 1), address(1), pay(500)],
            9,
            1,
        );
        connect(&mut seals, 10, vec![stray]);
        assert_eq!(seals.chains().count(), 0);
        assert!(seals.seals(9).is_empty());
    }

    #[test]
    fn a_transaction_spending_a_chain_carries_it_on_with_its_key_and_addresses() {
        let (mut seals, id) = one_chain();
        let next = tx(
            &[id],
            vec![key(KEY_A), address(1), address(2), pay(400)],
            0,
            0,
        );
        let mut extended = [IDENTITY.as_slice(), &KEY_B].concat();
        extended.extend([0xee; 15]);
        let rotated = tx(
            &[carried(&next, 3)],
            vec![pay(300), record(&extended, 0), address(3)],
            0,
            0,
        );
        connect(&mut seals, 11, vec![next, rotated.clone()]);

        let chain = seals.chain(&id).expect("carried on");
        assert_eq!(chain.output, carried(&rotated, 0));
        assert_eq!(chain.key, Some(KEY_B));
        assert_eq!(
            chain.addresses.iter().map(|a| a.port).collect::<Vec<_>>(),
            [3]
        );
        assert_eq!(chain.burns.len(), 1);
    }

    #[test]
    fn an_address_over_75_bytes_is_no_address() {
        let (mut seals, id) = one_chain();
        let long = record(
            &[
                ADDRESS.as_slice(),
                &Ipv6Addr::LOCALHOST.octets(),
                &1u16.to_le_bytes(),
                &KEY_A,
            ]
            .concat(),
            0,
        );
        let next = tx(&[id], vec![address(2), pay(400)], 0, 0);
        let later = tx(&[carried(&next, 1)], vec![long, pay(300)], 0, 0);
        connect(&mut seals, 11, vec![next, later]);
        assert_eq!(
            seals
                .chain(&id)
                .expect("carried on")
                .addresses
                .iter()
                .map(|a| a.port)
                .collect::<Vec<_>>(),
            [2]
        );
    }

    #[test]
    fn a_minter_picks_up_a_users_burn_by_spending_both_outputs_merging_the_burns() {
        let mut seals = Seals::new(0);
        let minter = tx(
            &[],
            vec![burn(144_000, 20, 144), pay(500), key(KEY_A)],
            0,
            1,
        );
        let user = tx(&[], vec![burn(288_000, 20, 144), pay(500)], 0, 2);
        let id = carried(&minter, 1);
        connect(&mut seals, 10, vec![minter, user.clone()]);
        let merge = tx(&[id, carried(&user, 1)], vec![pay(900)], 0, 0);
        connect(&mut seals, 11, vec![merge.clone()]);

        assert_eq!(seals.chains().count(), 1);
        let chain = seals.chain(&id).expect("merged into the first input's");
        assert_eq!(chain.output, carried(&merge, 0));
        assert_eq!(chain.key, Some(KEY_A));
        assert_eq!(chain.power(20), 3_000);
    }

    #[test]
    fn a_partial_burn_completed_by_the_minter_adds_to_its_chain() {
        let (mut seals, id) = one_chain();
        let user_coin = OutPoint::new(Txid::from_byte_array([9; 32]), 0);
        let joint = tx(
            &[user_coin, id],
            vec![burn(144_000, 20, 144), pay(500)],
            0,
            0,
        );
        connect(&mut seals, 11, vec![joint]);
        assert_eq!(seals.chain(&id).expect("same chain").burns.len(), 2);
    }

    #[test]
    fn a_timely_seal_gives_its_block_the_chains_rights_at_its_height() {
        let (mut seals, id) = one_chain();
        idle(&mut seals, 11, 19);
        let sealing = tx(&[id], vec![seal(20, 1), pay(500)], 19, 0);
        connect(&mut seals, 20, vec![sealing]);

        assert_eq!(
            seals.seals(20),
            [Seal {
                chain: id,
                height: 20,
                hash: [1; 32],
                confirmed: 20,
                power: 1_000,
            }]
        );
        assert_eq!(seals.power(20, &[1; 32]), 1_000);
        assert_eq!(seals.weight(20, &[1; 32]), choice::Q);
        assert_eq!(seals.weight(20, &[2; 32]), 0, "another block");
        assert_eq!(seals.weights(), Weights::from([((20, [1; 32]), choice::Q)]));
        assert_eq!(seals.chain(&id).expect("carried on").sealed, Some(20));
    }

    #[test]
    fn a_seal_needs_no_value_a_locktime_from_its_height_less_one_and_an_unfinal_input() {
        let well_formed = |output: TxOut, lock: u32, final_input: bool| {
            let (mut seals, id) = one_chain();
            idle(&mut seals, 11, 20);
            let mut sealing = tx(&[id], vec![output, pay(500)], lock, 0);
            if final_input {
                sealing.input[0].sequence = Sequence::MAX;
            }
            connect(&mut seals, 21, vec![sealing]);
            !seals.seals(21).is_empty()
        };
        assert!(well_formed(seal(21, 1), 20, false));
        assert!(well_formed(seal(21, 1), 21, false), "a later locktime");
        assert!(!well_formed(seal(21, 1), 19, false), "too low");
        assert!(!well_formed(seal(21, 1), 500_000_000, false), "a time");
        assert!(!well_formed(seal(21, 1), 20, true), "every input final");
        assert!(
            !well_formed(record(&seal_payload(21, 1), 1), 20, false),
            "a value"
        );
        let mut extended = seal_payload(21, 1);
        extended.extend([0xee; 35]);
        assert!(well_formed(record(&extended, 0), 20, false), "extended");

        let (mut seals, id) = one_chain();
        connect(
            &mut seals,
            11,
            vec![tx(&[id], vec![seal(0, 1), pay(500)], 0, 0)],
        );
        assert!(seals.seals(0).is_empty(), "height 0");
    }

    #[test]
    fn seals_of_a_transaction_go_in_output_order_each_above_the_last() {
        // The spec's example: last sealed at 99, spent at 102 with locktime 100.
        let mut seals = Seals::new(0);
        let birth = tx(&[], vec![burn(144_000, 90, 144), pay(500)], 0, 1);
        let id = carried(&birth, 1);
        connect(&mut seals, 80, vec![birth]);
        idle(&mut seals, 81, 98);
        let first = tx(&[id], vec![seal(99, 9), pay(500)], 98, 0);
        connect(&mut seals, 99, vec![first.clone()]);
        idle(&mut seals, 100, 101);
        let outputs = vec![
            seal(100, 0xa),
            seal(102, 0xb),
            seal(100, 0xc),
            seal(101, 0xd),
            pay(1),
        ];
        connect(
            &mut seals,
            102,
            vec![tx(&[carried(&first, 1)], outputs, 100, 0)],
        );

        let hashes =
            |height| -> Vec<u8> { seals.seals(height).iter().map(|s| s.hash[0]).collect() };
        assert_eq!(hashes(100), [0xa]);
        assert_eq!(hashes(101), [0xd]);
        assert!(hashes(102).is_empty());
        assert_eq!(seals.chain(&id).expect("carried on").sealed, Some(101));
    }

    /// Chains born at block 10, one of each of `powers` a target from 20 for 144, with genesis at 19, and blocks
    /// through 19. The seals, and each chain's output.
    fn chains_of(powers: &[u64]) -> (Seals, Vec<OutPoint>) {
        let mut seals = Seals::new(19);
        let births: Vec<Transaction> = (1..)
            .zip(powers)
            .map(|(tag, power)| tx(&[], vec![burn(power * 144, 20, 144), pay(500)], 0, tag))
            .collect();
        let outputs = births.iter().map(|birth| carried(birth, 1)).collect();
        connect(&mut seals, 10, births);
        idle(&mut seals, 11, 19);
        (seals, outputs)
    }

    /// Seals `hash` at `height` from the chain of `output`, which moves on.
    fn sealing(output: &mut OutPoint, height: u32, hash: u8) -> Transaction {
        let tx = tx(
            &[*output],
            vec![seal(height, hash), pay(500)],
            height - 1,
            0,
        );
        *output = carried(&tx, 1);
        tx
    }

    #[test]
    fn a_seal_weighs_through_its_deadline_and_a_later_one_only_advances_its_chain() {
        let (mut seals, mut outputs) = chains_of(&[1_000, 1_000]);
        let ids = outputs.clone();
        assert_eq!(seals.deadline(20), Some(25), "six after genesis");
        assert_eq!(seals.deadline(21), None, "20 has not ticked");
        idle(&mut seals, 20, 24);
        connect(&mut seals, 25, vec![sealing(&mut outputs[0], 20, 1)]);
        connect(&mut seals, 26, vec![sealing(&mut outputs[1], 20, 1)]);

        let powers: Vec<u64> = seals.seals(20).iter().map(|seal| seal.power).collect();
        assert_eq!(powers, [1_000, 0]);
        assert_eq!(seals.weight(20, &[1; 32]), choice::Q / 2);
        assert_eq!(seals.chain(&ids[1]).expect("unbroken").sealed, Some(20));
    }

    #[test]
    fn the_clock_ticks_at_a_majority_and_seals_of_the_height_still_weigh() {
        let (mut seals, mut outputs) = chains_of(&[60, 40]);
        connect(&mut seals, 20, vec![sealing(&mut outputs[0], 20, 1)]);
        assert!(seals.majority(20, &[1; 32]));
        assert_eq!(seals.deadline(20), Some(25));
        assert_eq!(seals.deadline(21), Some(26));
        connect(&mut seals, 21, vec![sealing(&mut outputs[1], 20, 2)]);
        assert_eq!(seals.power(20, &[2; 32]), 40);
        assert_eq!(seals.deadline(21), Some(26), "unmoved");
    }

    #[test]
    fn half_or_a_split_or_nothing_scheduled_holds_the_clock_until_the_deadline() {
        // Two thirds of the height, split between two hashes or on one.
        for hashes in [[1, 2], [1, 1]] {
            let (mut seals, mut outputs) = chains_of(&[30, 30, 30]);
            let sealed = vec![
                sealing(&mut outputs[0], 20, hashes[0]),
                sealing(&mut outputs[1], 20, hashes[1]),
            ];
            connect(&mut seals, 20, sealed);
            let majority = hashes[0] == hashes[1];
            assert_eq!(seals.deadline(21), majority.then_some(26));
            idle(&mut seals, 21, 24);
            assert_eq!(seals.deadline(21), majority.then_some(26));
            connect(&mut seals, 25, vec![]);
            assert_eq!(seals.deadline(21), Some(if majority { 26 } else { 31 }));
        }
        let (mut half, mut outputs) = chains_of(&[30, 30]);
        connect(&mut half, 20, vec![sealing(&mut outputs[0], 20, 1)]);
        assert_eq!(half.deadline(21), None, "exactly half");

        let mut nothing = Seals::new(19);
        idle(&mut nothing, 19, 24);
        assert_eq!(nothing.deadline(21), None);
        connect(&mut nothing, 25, vec![]);
        assert_eq!(nothing.deadline(21), Some(31));
    }

    #[test]
    fn a_batch_of_seals_ticks_the_clock_for_every_height_it_gives_a_majority() {
        let (mut seals, mut outputs) = chains_of(&[100]);
        idle(&mut seals, 20, 21);
        let batch = (20..=23)
            .map(|height| sealing(&mut outputs[0], height, 1))
            .collect();
        connect(&mut seals, 23, batch);
        assert_eq!(seals.deadline(20), Some(25));
        assert_eq!(seals.deadline(21), Some(29));
        assert_eq!(seals.deadline(24), Some(29));
        assert_eq!(seals.deadline(25), None, "24 is above Bitcoin");
    }

    #[test]
    fn a_later_heights_majority_waits_for_the_heights_before_it() {
        let (mut seals, mut outputs) = chains_of(&[100]);
        idle(&mut seals, 20, 20);
        connect(&mut seals, 21, vec![sealing(&mut outputs[0], 21, 1)]);
        assert!(seals.majority(21, &[1; 32]));
        assert_eq!(seals.deadline(21), None);
        idle(&mut seals, 22, 25);
        assert_eq!(seals.deadline(21), Some(31), "20 expired at 25");
        assert_eq!(seals.deadline(22), Some(31), "21 ticks with it");
    }

    #[test]
    fn disconnecting_a_block_turns_the_clock_back() {
        let (mut seals, mut outputs) = chains_of(&[100]);
        let hash = connect(&mut seals, 20, vec![sealing(&mut outputs[0], 20, 1)]);
        assert_eq!(seals.deadline(21), Some(26));
        assert!(seals.disconnect(&hash));
        assert_eq!(seals.deadline(21), None);
        assert_eq!(seals.power(20, &[1; 32]), 0);
        idle(&mut seals, 20, 25);
        assert_eq!(seals.deadline(21), Some(31));
    }

    #[test]
    fn a_block_unlocks_at_its_majority_or_its_deadline() {
        let (mut seals, mut outputs) = chains_of(&[51, 49]);
        assert!(!seals.unlocked(20, &[2; 32]), "Bitcoin is below it");
        let sealed = vec![
            sealing(&mut outputs[0], 20, 1),
            sealing(&mut outputs[1], 20, 2),
        ];
        connect(&mut seals, 20, sealed);
        assert!(seals.unlocked(20, &[1; 32]));
        assert!(!seals.unlocked(20, &[2; 32]));
        idle(&mut seals, 21, 25);
        assert!(seals.unlocked(20, &[2; 32]));
        assert!(seals.unlocked(20, &[3; 32]), "an unsealed one too");
        assert!(!seals.unlocked(21, &[3; 32]));
    }

    #[test]
    fn the_specs_example_of_fork_choice() {
        // Offsets from genesis, 19: A and X at 1, A₂ and X₂ at 2.
        const A: u8 = 1;
        const X: u8 = 2;
        const A2: u8 = 3;
        const X2: u8 = 4;
        let header = |hash: u8, parent: u8, height| choice::Header {
            hash: [hash; 32],
            parent: [parent; 32],
            height,
            empty: false,
        };
        let genesis = header(0, 0, 19);
        let headers = [
            header(A, 0, 20),
            header(X, 0, 20),
            header(A2, A, 21),
            header(X2, X, 21),
        ];
        let validated = headers.iter().map(|header| header.hash).collect();
        let tip = |seals: &Seals| {
            choice::tip(
                &genesis,
                &headers,
                &seals.weights(),
                &validated,
                |height, hash| seals.unlocked(height, hash),
            )[0]
        };
        for (at, last) in [(27, A2), (26, X2)] {
            let (mut seals, mut outputs) = chains_of(&[46, 5, 49]);
            let first = vec![
                sealing(&mut outputs[0], 20, A),
                sealing(&mut outputs[1], 20, A),
                sealing(&mut outputs[2], 20, X),
            ];
            connect(&mut seals, 20, first);
            assert_eq!(tip(&seals), A);
            connect(&mut seals, 21, vec![sealing(&mut outputs[0], 21, A2)]);
            assert_eq!(tip(&seals), A, "A₂ has 46%");
            idle(&mut seals, 22, 25);
            assert_eq!(tip(&seals), A, "X qualifies with less");
            idle(&mut seals, 26, at - 1);
            connect(&mut seals, at, vec![sealing(&mut outputs[2], 21, X2)]);
            assert_eq!(tip(&seals), last, "X₂ sealed at {at}");
            assert_eq!(seals.deadline(22), Some(32), "height 2 expired either way");
        }
    }

    #[test]
    fn an_id00_clears_a_chains_key_until_another_id01() {
        let clear = || record(&[NO_IDENTITY.as_slice(), &[0xee; 3]].concat(), 0);
        let (mut seals, id) = one_chain();
        let set = tx(&[id], vec![clear(), key(KEY_A), pay(400)], 0, 0);
        connect(&mut seals, 11, vec![set.clone()]);
        assert_eq!(seals.chain(&id).unwrap().key, Some(KEY_A), "the last wins");
        let cleared = tx(
            &[carried(&set, 2)],
            vec![key(KEY_B), clear(), pay(300)],
            0,
            0,
        );
        connect(&mut seals, 12, vec![cleared.clone()]);
        let chain = seals.chain(&id).unwrap();
        assert_eq!(chain.key, None);
        assert_eq!(chain.power(20), 1_000, "its rights unchanged");
        let again = tx(&[carried(&cleared, 2)], vec![key(KEY_B), pay(200)], 0, 0);
        connect(&mut seals, 13, vec![again]);
        assert_eq!(seals.chain(&id).unwrap().key, Some(KEY_B));
    }

    #[test]
    fn a_merged_chain_takes_the_first_inputs_key_even_if_it_has_none() {
        let mut seals = Seals::new(0);
        let keyless = tx(&[], vec![burn(144_000, 20, 144), pay(500)], 0, 1);
        let keyed = tx(
            &[],
            vec![burn(144_000, 20, 144), pay(500), key(KEY_A), address(1)],
            0,
            2,
        );
        connect(&mut seals, 10, vec![keyless.clone(), keyed.clone()]);
        let merge = tx(
            &[carried(&keyless, 1), carried(&keyed, 1)],
            vec![pay(900)],
            0,
            0,
        );
        connect(&mut seals, 11, vec![merge]);
        let chain = seals.chain(&carried(&keyless, 1)).expect("merged");
        assert_eq!((chain.key, chain.addresses.len()), (None, 0));
    }

    #[test]
    fn a_chain_retires_at_the_deadline_of_its_last_target() {
        let (mut seals, outputs) = chains_of(&[1_000]);
        // The burn's last target is 163, whose deadline the unsealed heights before it put off, six blocks each.
        let last = 19 + 6 * (163 - 19);
        assert_eq!(last, 883);
        idle(&mut seals, 20, last - 1);
        assert_eq!(seals.deadline(163), Some(last));
        assert!(seals.chain(&outputs[0]).is_some());
        let hash = connect(&mut seals, last, vec![]);
        assert!(seals.chain(&outputs[0]).is_none(), "retired");
        assert!(seals.disconnect(&hash));
        assert!(seals.chain(&outputs[0]).is_some(), "back");

        connect(&mut seals, last, vec![]);
        let reborn = tx(&[outputs[0]], vec![burn(144_000, 900, 144), pay(500)], 0, 0);
        connect(&mut seals, last + 1, vec![reborn.clone()]);
        let chain = seals.chain(&carried(&reborn, 1)).expect("a new chain");
        assert_eq!((chain.burns.len(), chain.sealed), (1, None));
    }

    #[test]
    fn a_chain_whose_burns_end_by_genesis_retires_there() {
        let mut seals = Seals::new(200);
        let birth = tx(&[], vec![burn(144_000, 20, 144), pay(500)], 0, 1);
        let id = carried(&birth, 1);
        connect(&mut seals, 10, vec![birth]);
        idle(&mut seals, 11, 199);
        assert!(seals.chain(&id).is_some());
        connect(&mut seals, 200, vec![]);
        assert!(seals.chain(&id).is_none());
    }

    #[test]
    fn a_seal_skipping_heights_forfeits_them_and_a_merge_forfeits_through_the_highest() {
        let mut seals = Seals::new(0);
        let a = tx(&[], vec![burn(144_000, 20, 144), pay(500)], 0, 1);
        let b = tx(&[], vec![burn(288_000, 20, 144), pay(500)], 0, 2);
        connect(&mut seals, 10, vec![a.clone(), b.clone()]);
        idle(&mut seals, 11, 22);
        let skipping = tx(&[carried(&a, 1)], vec![seal(23, 1), pay(500)], 22, 0);
        let back = tx(&[carried(&skipping, 1)], vec![seal(21, 2), pay(500)], 22, 0);
        connect(&mut seals, 23, vec![skipping, back.clone()]);
        assert!(seals.seals(21).is_empty(), "skipped");

        let merge = tx(&[carried(&b, 1), carried(&back, 1)], vec![pay(900)], 0, 0);
        let again = tx(&[carried(&merge, 0)], vec![seal(23, 3), pay(500)], 23, 0);
        let next = tx(&[carried(&again, 1)], vec![seal(24, 4), pay(500)], 23, 0);
        connect(&mut seals, 24, vec![merge, again, next]);
        assert!(
            seals.power(23, &[3; 32]) == 0,
            "through 23, from the other chain"
        );
        assert_eq!(seals.power(24, &[4; 32]), 3_000);
        assert_eq!(
            seals.chain(&carried(&b, 1)).expect("merged").sealed,
            Some(24)
        );
    }

    #[test]
    fn equal_burns_sealing_one_block_weigh_a_full_height_together() {
        let mut seals = Seals::new(0);
        let births: Vec<Transaction> = (1..=3)
            .map(|tag| tx(&[], vec![burn(144_000, 20, 144), pay(500)], 0, tag))
            .collect();
        connect(&mut seals, 10, births.clone());
        idle(&mut seals, 11, 19);
        let sealing: Vec<Transaction> = births
            .iter()
            .map(|birth| tx(&[carried(birth, 1)], vec![seal(20, 1), pay(500)], 19, 0))
            .collect();
        connect(&mut seals, 20, vec![sealing[0].clone()]);
        assert_eq!(seals.weight(20, &[1; 32]), 33_333);
        connect(&mut seals, 21, sealing[1..].to_vec());
        assert_eq!(seals.weight(20, &[1; 32]), choice::Q);
        assert_eq!(seals.weight(21, &[1; 32]), 0, "nothing at 21 for it");
    }

    #[test]
    fn a_chain_spent_with_no_other_output_takes_its_seals_then_ends() {
        let (mut seals, id) = one_chain();
        idle(&mut seals, 11, 19);
        connect(&mut seals, 20, vec![tx(&[id], vec![seal(20, 1)], 19, 0)]);
        assert!(seals.chain(&id).is_none());
        assert_eq!(seals.power(20, &[1; 32]), 1_000);
    }

    #[test]
    fn a_later_burn_keeps_a_chain_live() {
        let mut seals = Seals::new(200);
        let birth = tx(&[], vec![burn(144_000, 20, 144), pay(500)], 0, 1);
        let id = carried(&birth, 1);
        let later = tx(&[id], vec![burn(144_000, 100, 144), pay(500)], 0, 0);
        connect(&mut seals, 10, vec![birth, later]);
        idle(&mut seals, 11, 200);
        assert!(seals.chain(&id).is_some());
    }

    #[test]
    fn members_of_height_h_weigh_the_burns_as_they_stood_at_h_minus_six() {
        let mut seals = Seals::new(0);
        let birth = tx(
            &[],
            vec![burn(144_000, 21, 144), pay(500), key(KEY_A)],
            0,
            1,
        );
        connect(&mut seals, 10, vec![birth.clone()]);
        idle(&mut seals, 11, 19);
        connect(
            &mut seals,
            20,
            vec![tx(
                &[carried(&birth, 1)],
                vec![burn(144_000, 21, 144), pay(500)],
                0,
                0,
            )],
        );
        idle(&mut seals, 21, 26);

        assert_eq!(seals.members(25)[0].power, 1_000);
        assert_eq!(seals.members(26)[0].power, 2_000);
    }

    #[test]
    fn members_of_height_h_take_the_key_as_it_stood_at_h_minus_six() {
        let mut seals = Seals::new(0);
        let birth = tx(
            &[],
            vec![burn(144_000, 20, 144), pay(500), key(KEY_A)],
            0,
            1,
        );
        let rotated = tx(&[carried(&birth, 1)], vec![key(KEY_B), pay(1)], 0, 0);
        let clear = record(NO_IDENTITY, 0);
        let withdrawn = tx(&[carried(&rotated, 1)], vec![clear, pay(1)], 0, 0);
        connect(&mut seals, 14, vec![birth]);
        idle(&mut seals, 15, 19);
        connect(&mut seals, 20, vec![rotated]);
        connect(&mut seals, 21, vec![withdrawn]);
        idle(&mut seals, 22, 28);

        let keys = |height| -> Vec<Key> { seals.members(height).iter().map(|m| m.key).collect() };
        assert!(keys(19).is_empty(), "not born at 13");
        assert_eq!(keys(20), [KEY_A], "born with its key at 14");
        assert_eq!(keys(25), [KEY_A]);
        assert_eq!(keys(26), [KEY_B]);
        assert!(keys(27).is_empty(), "withdrawn at 21");
    }

    #[test]
    fn members_weigh_burns_voting_at_the_height_and_join_chains_of_one_key() {
        let mut seals = Seals::new(0);
        let early = tx(
            &[],
            vec![burn(144_000, 10, 144), pay(500), key(KEY_A)],
            0,
            1,
        );
        let later = tx(
            &[],
            vec![burn(288_000, 30, 144), pay(500), key(KEY_A)],
            0,
            2,
        );
        let keyless = tx(&[], vec![burn(144_000, 10, 144), pay(500)], 0, 3);
        connect(&mut seals, 2, vec![early, later, keyless]);
        idle(&mut seals, 3, 160);

        let power = |height| {
            seals
                .members(height)
                .iter()
                .map(|m| (m.key, m.power))
                .collect::<Vec<_>>()
        };
        assert_eq!(power(20), [(KEY_A, 1_000)]);
        assert_eq!(power(30), [(KEY_A, 3_000)]);
        assert_eq!(power(160), [(KEY_A, 2_000)]);
    }

    #[test]
    fn a_seal_weighs_by_burns_whether_or_not_its_chain_has_a_key() {
        let mut seals = Seals::new(0);
        let keyed = tx(
            &[],
            vec![burn(144_000, 20, 144), pay(500), key(KEY_A)],
            0,
            1,
        );
        let keyless = tx(&[], vec![burn(144_000, 20, 144), pay(500)], 0, 2);
        connect(&mut seals, 10, vec![keyed, keyless.clone()]);
        idle(&mut seals, 11, 19);
        connect(
            &mut seals,
            20,
            vec![tx(
                &[carried(&keyless, 1)],
                vec![seal(20, 1), pay(500)],
                19,
                0,
            )],
        );
        assert_eq!(seals.weight(20, &[1; 32]), choice::Q / 2);
    }

    #[test]
    fn disconnecting_a_block_takes_back_what_it_did() {
        let mut seals = Seals::new(0);
        let a = tx(
            &[],
            vec![burn(144_000, 20, 144), pay(500), key(KEY_A)],
            0,
            1,
        );
        let b = tx(&[], vec![burn(144_000, 20, 144), pay(500)], 0, 2);
        connect(&mut seals, 10, vec![a.clone(), b.clone()]);
        idle(&mut seals, 11, 19);
        let snapshot = |seals: &Seals| {
            let mut chains: Vec<SealChain> = seals.chains().cloned().collect();
            chains.sort_by_key(|chain| chain.id);
            chains
        };
        let before = snapshot(&seals);
        let merge = tx(
            &[carried(&a, 1), carried(&b, 1)],
            vec![pay(900), key(KEY_B)],
            0,
            0,
        );
        let sealed = tx(&[carried(&merge, 0)], vec![seal(20, 1), pay(800)], 19, 0);
        let born = tx(&[], vec![burn(144_000, 20, 144), pay(1)], 0, 3);
        let hash = connect(&mut seals, 20, vec![merge, sealed, born]);
        assert_eq!(seals.scheduled(30), 3_000);

        assert!(!seals.disconnect(&BlockHash::all_zeros()));
        assert!(seals.disconnect(&hash));
        assert_eq!(snapshot(&seals), before);
        assert!(seals.seals(20).is_empty());
        assert_eq!(seals.scheduled(30), 2_000);
        let carry_on = tx(&[carried(&a, 1)], vec![pay(1)], 0, 0);
        connect(&mut seals, 20, vec![carry_on.clone()]);
        assert_eq!(
            seals.chain(&carried(&a, 1)).expect("carried").output,
            carried(&carry_on, 0)
        );
    }
}
