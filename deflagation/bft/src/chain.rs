//! A stand-in for the chain: just enough Simplex to watch proposals, votes and certificates cross the network.
//!
//! Each turn is an epoch: the world tells every node which nodes mint in it and with what power, and keeps every
//! epoch in a [`History`] all nodes read, as each would read it from its own view of Bitcoin. Each epoch is a BFT
//! session, numbered as the epoch, which stands for the Bitcoin height (spec: a session is named by its Bitcoin block).
//! A node believes what it sees: it takes an epoch as begun once it sees its Bitcoin header, which it learns of itself,
//! from its own view of Bitcoin. (Flooding the header, which any node may send, is put aside for now: a peer's header
//! is dropped.) The minters of the next epoch and its seed are known ahead, as the hash is a few Bitcoin blocks back,
//! but a vote of an epoch the node has not seen begin weighs nothing to it, however many signed it.
//!
//! A session goes in rounds from 1, as Simplex in iterations, each with one leader drawn from the epoch's seed and the
//! round alone ([`Epoch::leader`]). A block is known by its serial number, which the spec calls its height, its epoch,
//! round and minter, and names its parent: a round that ends without a block adds none to the chain, so the serial
//! number counts blocks only.
//!
//! - Proposal. The leader of the round a node is in proposes a block on the node's tip, the highest notarized block,
//!   once it holds and validated the tip: it floods the header, signed, announces the block as a holder (RL-2), and
//!   votes for it. Others pass the proposal on at once and pull the block from those that announced it, announcing it
//!   in turn once they hold it.
//! - Validation. A node validates every block it comes to hold with all its ancestors, one after another on its one
//!   processor, its parent first, at its own rate in bytes a second; a leader validated its own block in making it.
//! - Notarization. A minter of the session votes, once a round, for the leader's block of the round on its tip, once
//!   validated, if every round of the session between the tip's and this one was skipped by certificate. If its
//!   timeout passes first, it votes to skip the round, even after a block vote, as Simplex lets a player vote for the
//!   dummy block. Votes spread at once as aggregates, often of one: a node remembers which signers each peer has heard,
//!   from it or by it, and on learning new ones sends each peer those it has not heard. The first node to hold 2/3 of
//!   the epoch's power for a vote floods a certificate, an aggregate signature with the bitmap of its signers, which
//!   every node passes on once; votes of it are no longer spread. A notarized block, or a skip certificate, moves a
//!   node to the next round; a notarized block of a later round, or of a later session it saw begin, moves it there at
//!   once.
//! - Finalization. A minter that sees the block of its round notarized votes to finalize it only if it voted for that
//!   block itself, and so validated it, and did not vote to skip the round. 2/3 of those finalize the block and all
//!   below it.
//!
//! A session ends at its last block, flagged so, which a leader that saw the Bitcoin header of the next epoch
//! proposes, once that block is notarized, as any round ends, finality not awaited; or at the block an end certificate
//! names. A node keeps to the old session for its last block, the header leaving the wait of its round as it was: a
//! minter of it keeps voting in it, its votes binding. A round it entered before the header ends as any round does, by
//! a notarized block or at its timeout by a skip; the round it enters after the header is the round of the last block,
//! or the round it is in already if the leader's proposal it hears in it is marked last, the leader having seen the
//! header first. At the timeout of the round of the last block, or one timeout after a skip of a round entered before
//! the header that no certificate followed, a minter votes to end the session at its tip, even after a skip vote of
//! that round. Nothing of a session builds on its last
//! block: its leaders propose nothing on it, and a node that has not seen the next epoch begin votes nothing on it. A
//! node that saw the next epoch begin enters, once the old session ended, the first round of the latest session it saw
//! begin, on the block the old one ended at: the sessions between ended before it got to them, and are trivial. If the
//! old session has not ended by then, the node ends it at the trivial closing block on its finalized block (flame-spec
//! `seal-chain.md`) and enters the latest session on it, needing no certificate: a quorum that cannot end its session,
//! understaffed, ill-willed or none at all, does not stall the next, and a chain that never had a block leaves its
//! first session so. The trivial block is computed, the same at every node on the same finalized block: of round 0 and
//! no minter, the last of its session, bearing no time, its body its host's, with no transactions. A node takes one from a peer only as its parent makes it, and
//! needs no notarization of it. Each minter of the new session judges for itself: once in the session, by an end it
//! saw or made, it votes for a block of its round on its tip, or on a notarized block of an older session higher than
//! its tip, a trivial one among them, which it then takes as its tip and the session's start.
//!
//! A node's tip is the highest notarized block of the rounds it went through, starting from [`GENESIS`] or from a
//! [`Root`] (a snapshot's finalized block, below which it fetches and serves nothing), whose header
//! it has with those of its ancestors down to blocks it holds. Headers and votes are small and outrun the blocks, so a
//! node may know that the chain moved to a block before it holds it; it then pulls the blocks it lacks below its tip. A
//! node that hears of a block above its tip it cannot place, by a vote or the status of a peer (SY-1), asks that peer
//! for the headers down to its tip (SY-2), each with the bitmap of its notarization, and then for the blocks it lacks
//! (SY-3). Headers it still lacks [`REASK_AFTER`] after it asked, answered or not, it asks again: of another peer that
//! told of a block on them, or failing one, of the same peer. A peer that answers without the blocks asked is asked
//! again on the next news of them.
//! Certificates it missed a node asks for in the same way: told by a peer of a round ahead of its own, in its session or
//! the next, by a vote, a proposal, a certificate or a status on the same tip, or lacking the skip certificates between
//! its tip's round and its own, it asks that peer for the certificates of the rounds between, at most once a position
//! every [`REASK_AFTER`]; a node far behind syncs by headers first. A node answers with the certificates it holds of
//! those rounds, oldest first, and takes those of an answer as its own, passing none on.
//!
//! A node tells its tip whether or not it holds the block, and owes its notarization: a peer that tells of a tip above
//! the node's is asked for the headers down from it, and if its answer lacks the header or the 2/3, it failed to prove
//! its tip. With its tip a node tells the highest block of its tip's chain it holds, and it announces each block once
//! it holds it, so its peers know whom to ask: a node asks for a block it lacks a peer that said it holds it, the least
//! asked, and asks another such peer at once if that one does not serve it; that one it asks again on the next news of
//! the block. A peer that answers a request for blocks without a block it said it holds withheld it; one that never
//! said it holds it only knows less than it tells. The node reports all three as [`Fault`]s for its ranker to weigh,
//! and keeps no other account of them.
//!
//! A node uploads one answer with blocks at a time and queues none: it tells the peer it serves that the blocks are
//! coming, and refuses every other request for blocks until its transport says its upload is free. A peer told they
//! are coming waits [`COMING_FOR`] for them; one refused asks another peer that said it holds them at once, or failing
//! one, asks again after [`RETRY_BUSY`], and reports the refusal as a light [`Fault`]. A block brings the notarization
//! of its parent, as far as its sender knows it.
//!
//! The timeout is each node's own, set by the filter it picked (see [`crate::timeout`]) from the rounds it watched
//! live, by its own clock, in two waits counted from when it entered the round. It waits for the proposal of the
//! round's leader on its tip as long as proposals took to come; once it heard one, it waits for the round's
//! notarization as long as blocks of its size took, no less. A proposal heard is a sample of the first wait, and a
//! round entered and notarized in turn a sample of the second, at the block's size; a round skipped is a censored
//! sample of the first if no proposal came, or of the second at the size heard of, as a node cannot tell a lazy leader
//! from one still lacking its tip's body. A proposal heard before the node entered its round is waited for but no
//! sample. The first round of a session it entered, of new minters, it waits for both waits anticipated, which its
//! filters take nothing of. A block bears the wall clock of its minter, a closing block no earlier than a millisecond
//! after the last closing block before it that bears a time; a node finds no block valid more than [`MAX_AHEAD`] ahead
//! of its own clock, nor a closing block no later than that one (flame-spec `seal-chain.md`). Genesis and trivial
//! closing blocks bear none, and a block of a minter that bears none is not taken. A node votes at no timeout while
//! its tip is genesis: a chain that never had a block has no time to
//! count from. It still ends a session it saw the next of begin at its timeout, at the trivial closing block.
//!
//! What the chain is made of is its [`Kind`]'s: the contents of its blocks, its transactions and its signatures, and
//! its [`Host`] signs, checks signatures, validates blocks and admits transactions. A proposal is signed by its leader
//! and a vote by its minter, each signature checked as it comes; votes travel with one signature for each minter of
//! their bitmap, standing in for an aggregate. A header bears its hash and the commitment to its body, and a block that
//! does not match them is dropped.
//!
//! This is not the wire of the spec. The fields are the stand-in's: a block is its serial number, epoch, round and
//! minter, and its hash where the chain hashes. The simulator's chain ([`Sim`]) hashes nothing: a block is those
//! fields, 32 bytes as a hash would be, and a block answer carries the size of each block, its parent's notarization
//! counted among it, rather than its bytes; signatures, a BLS one of [`SIGNATURE`] bytes alone or aggregate, are left
//! out, and [`wire_size`] tells what each message would weigh with them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::marker::PhantomData;
use std::mem;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use rand::SeedableRng as _;
use rand::rngs::Xoshiro256PlusPlus;

use crate::kind::{Host, Kind, Sim, SimNode};
use crate::mempool::Listed;
use crate::timeout::{self, Clock, Estimator, Filter, SizeEstimator};

/// The channel proposals, votes, certificates, announcements and statuses go on.
pub const CHANNEL: u8 = 1;
/// The channel requests and answers for headers and blocks go on.
pub const BULK: u8 = 3;
/// The longest message, so the longest block answer (NW-1).
pub const MAX_MESSAGE: usize = 4 << 20;
/// The largest block: what a block answer of one block (type, count, header and the length of its parent's bitmap)
/// leaves of a message.
pub const MAX_BLOCK: u32 = 4_194_304 - 83;
/// The most headers a headers answer holds (SY-2).
pub const MAX_HEADERS: u16 = 2000;
/// The bytes of a BLS signature, alone or aggregate, which the stand-in leaves out of the messages that carry one.
pub const SIGNATURE: usize = 96;

const BITCOIN_HEADER: u8 = 1;
const STATUS: u8 = 6;
const HEADERS_REQUEST: u8 = 7;
const HEADERS: u8 = 8;
const BLOCKS_REQUEST: u8 = 9;
const BLOCKS: u8 = 10;
const SERVING: u8 = 11;
const BUSY: u8 = 12;
const ANNOUNCEMENT: u8 = 13;
const TX_ANNOUNCEMENT: u8 = 14;
const TX_REQUEST: u8 = 15;
const TRANSACTIONS: u8 = 16;
const PROPOSAL: u8 = 17;
const VOTES: u8 = 18;
const CERTIFICATE: u8 = 19;
const CERTIFICATES_REQUEST: u8 = 20;
const CERTIFICATES: u8 = 21;

const NOTARIZE: u8 = 0;
const SKIP: u8 = 1;
const END: u8 = 2;
const FINALIZE: u8 = 3;

/// The block every chain starts from.
pub const GENESIS: Id = Id {
    height: 0,
    epoch: 0,
    round: 0,
    minter: usize::MAX,
    hash: [0; 32],
};

/// How far ahead of its clock a block's time may be for a node to find it valid (flame-spec `seal-chain.md`).
pub const MAX_AHEAD: Duration = Duration::from_secs(600);

/// How long a node waits for a block it asked for, with no word that it is coming, before it asks another peer that
/// said it holds it.
pub const REASK_AFTER: Duration = Duration::from_secs(10);

/// How long a node waits for a block a peer said it is sending before it asks another: 4 MiB at 1 Mbit/s.
pub const COMING_FOR: Duration = Duration::from_secs(34);

/// How long a node waits to ask again for a block every peer that said it holds it refused, being busy.
pub const RETRY_BUSY: Duration = Duration::from_secs(2);

/// What a node sets for itself and no other node checks: the filter of its timeout, its clock and its processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Local {
    /// How it sets its timeout.
    pub filter: Filter,
    /// Its wall clock.
    pub clock: Clock,
    /// How many bytes of blocks it validates a second.
    pub cpu: f64,
}

impl Local {
    /// The fixed timeout of [`timeout::START`] on true time, validating in no time.
    pub const DEFAULT: Self = Self {
        filter: Filter::Fixed(timeout::START),
        clock: Clock::EXACT,
        cpu: f64::INFINITY,
    };
}

impl Default for Local {
    /// [`Local::DEFAULT`].
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What a block is known by: its fields, and the hash of its header where the chain hashes ([`Kind::HASHED`]); the
/// simulator's fields alone stand for its hash, 32 bytes as one would be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id {
    /// Its serial number, the spec's height: its parent's plus one.
    pub height: u64,
    /// The epoch, so the session, it was proposed in.
    pub epoch: u64,
    /// The round of the session it was proposed in.
    pub round: u64,
    /// The node that minted it.
    pub minter: usize,
    /// The hash of its header ([`Kind::hash`]); zeros where the chain does not hash.
    pub hash: [u8; 32],
}

/// What a block says of itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The block.
    pub id: Id,
    /// Its parent, one lower.
    pub parent: Id,
    /// How many bytes the block takes.
    pub size: u32,
    /// When it was minted, by its minter's clock, in milliseconds; none for genesis and a trivial closing block,
    /// which no minter minted.
    pub time: Option<u64>,
    /// Whether it is the last block of its session, proposed by a leader that saw the Bitcoin header of the next:
    /// nothing of its session builds on it.
    pub last: bool,
    /// The commitment to its body ([`Kind::commit`]); zeros where the chain does not hash.
    pub body: [u8; 32],
}

/// What a minter signs, alone or aggregated with others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Vote {
    /// For the block of its round.
    Notarize(Id),
    /// To skip a round, its timeout passed: Simplex's vote for the dummy block.
    Skip {
        /// The epoch.
        epoch: u64,
        /// The round.
        round: u64,
    },
    /// To end the session at a block, its timeout passed in a round after the Bitcoin header of the next epoch.
    End {
        /// The epoch.
        epoch: u64,
        /// The round.
        round: u64,
        /// The block the session ends at: the voter's tip.
        at: Id,
    },
    /// To finalize the block notarized in a round, its voter not having voted to skip the round.
    Finalize {
        /// The epoch.
        epoch: u64,
        /// The round.
        round: u64,
    },
}

impl Vote {
    /// The epoch whose minters sign it.
    #[must_use]
    pub const fn epoch(&self) -> u64 {
        match self {
            Self::Notarize(block) => block.epoch,
            Self::Skip { epoch, .. } | Self::End { epoch, .. } | Self::Finalize { epoch, .. } => {
                *epoch
            }
        }
    }
}

/// Votes of the minters of a bitmap, by [`Epoch::bits`] of the vote's epoch, with their signatures in its order: one
/// each, standing in for an aggregate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signed<K: Kind = Sim> {
    /// Who.
    pub signers: Vec<u8>,
    /// Their signatures, in the order of the bitmap.
    pub signatures: Vec<K::Signature>,
}

impl<K: Kind> Default for Signed<K> {
    fn default() -> Self {
        Self {
            signers: Vec::new(),
            signatures: Vec::new(),
        }
    }
}

/// A header, with the minters that notarized its block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proven<K: Kind = Sim> {
    /// The header.
    pub header: Header,
    /// The minters that notarized its block.
    pub signed: Signed<K>,
}

/// A block in a block answer, with the notarization of its parent: the proof a block carries of the chain it builds on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block<K: Kind = Sim> {
    /// Its header.
    pub header: Header,
    /// Its contents.
    pub body: K::Body,
    /// The minters that notarized its parent, as far as the sender knows.
    pub parent: Signed<K>,
}

/// A certificate in a certificates answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Certified<K: Kind = Sim> {
    /// What 2/3 voted.
    pub vote: Vote,
    /// Who.
    pub signed: Signed<K>,
}

/// The minters of an epoch.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Epoch {
    /// Its number, from 1; 0 before the first.
    pub number: u64,
    /// Each minter and its power, above zero.
    pub powers: BTreeMap<usize, f64>,
    /// What its leaders are drawn from, known the epoch before: a Bitcoin block hash a few blocks back in the game.
    pub seed: u64,
}

impl Epoch {
    /// The power of them all.
    #[must_use]
    pub fn total(&self) -> f64 {
        self.powers.values().sum()
    }

    /// The minter that leads `round` in this epoch's session, drawn by power from the seed and the round alone, so that
    /// nodes that entered the session at different rounds agree on it; a minter may lead many rounds, and one with
    /// little power none. `None` if no one mints.
    #[must_use]
    pub fn leader(&self, round: u64) -> Option<usize> {
        let total = self.total();
        if total <= 0.0 {
            return None;
        }
        #[expect(clippy::cast_precision_loss, reason = "53 bits make the fraction")]
        let fraction = (splitmix(self.seed ^ splitmix(round)) >> 11) as f64 / (1u64 << 53) as f64;
        let mut left = fraction * total;
        for (&minter, &power) in &self.powers {
            if left < power {
                return Some(minter);
            }
            left -= power;
        }
        self.powers.keys().next_back().copied()
    }

    /// The bitmap of `signers` among its minters, in their order, a bit each; others are left out.
    #[must_use]
    pub fn bits(&self, signers: impl IntoIterator<Item = usize>) -> Vec<u8> {
        let mut bits = vec![0; self.powers.len().div_ceil(8)];
        for signer in signers {
            if let Some(at) = self.powers.keys().position(|&minter| minter == signer) {
                bits[at / 8] |= 1 << (at % 8);
            }
        }
        bits
    }

    /// The minters a bitmap of [`Self::bits`] names.
    #[must_use]
    pub fn members(&self, bits: &[u8]) -> Vec<usize> {
        self.powers
            .keys()
            .enumerate()
            .filter(|&(at, _)| {
                bits.get(at / 8)
                    .is_some_and(|byte| byte & (1 << (at % 8)) != 0)
            })
            .map(|(_, &minter)| minter)
            .collect()
    }

    /// The share of its power `signers` hold.
    #[must_use]
    pub fn share<'a>(&self, signers: impl IntoIterator<Item = &'a usize>) -> f64 {
        let total = self.total();
        if total <= 0.0 {
            return 0.0;
        }
        signers
            .into_iter()
            .filter_map(|signer| self.powers.get(signer))
            .sum::<f64>()
            / total
    }
}

/// `SplitMix64`'s step: a word mixed into one that looks drawn at random.
const fn splitmix(word: u64) -> u64 {
    let mut z = word.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Every epoch so far, by number: what each node reads of the minters from its own view of Bitcoin, so one store
/// for all of them.
#[derive(Debug, Default)]
pub struct History(RwLock<BTreeMap<u64, Arc<Epoch>>>);

impl History {
    /// Adds `epoch`, or puts it in place of the one of its number.
    pub fn insert(&self, epoch: Arc<Epoch>) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(epoch.number, epoch);
    }

    /// Epoch `number`, if there was one.
    #[must_use]
    pub fn get(&self, number: u64) -> Option<Arc<Epoch>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&number)
            .cloned()
    }
}

/// What nodes tell each other of the chain. A block is `height (8, LE) ‖ epoch (8, LE) ‖ round (8, LE) ‖ minter (8,
/// LE)`, then `hash (32)` where the chain hashes ([`Kind::HASHED`]); a header that block then `parent block ‖ size (4,
/// LE) ‖ time (8, LE) ‖ last (1)`, then `body commitment (32)` where the chain hashes; a bitmap `length (2, LE) ‖
/// bytes`, and signed, followed by a signature for each minter it names, in its order; a vote a tag then `block` to
/// notarize (0), `epoch (8, LE) ‖ round (8, LE)` to skip (1) or to finalize (3), and those then `block` to end the
/// session (2). Bodies, transactions and signatures are written as the chain's [`Kind`] has them: the simulator's
/// take no bytes, and [`wire_size`] weighs them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message<K: Kind = Sim> {
    /// Type 1 (BH-1): a Bitcoin block header, which any node may send, standing in as the number of the epoch the block
    /// begins, `epoch (8, LE)`; [`wire_size`] weighs it as the 80 bytes of a header.
    BitcoinHeader {
        /// The epoch it begins.
        epoch: u64,
    },
    /// Type 6: the node's tip, the highest block of its tip's chain it holds and serves, with all below it, and the
    /// session and round it is in, `tip block ‖ held block ‖ session (8, LE) ‖ round (8, LE)`.
    Status {
        /// The tip.
        tip: Id,
        /// The highest block of the tip's chain it holds.
        held: Id,
        /// The session it is in.
        session: u64,
        /// The round of the session it is in.
        round: u64,
    },
    /// Type 17: a block its leader proposes, `header ‖ signature`, the header signed by the leader.
    Proposal(Header, K::Signature),
    /// Type 13: a block the sender holds, `header`.
    Announcement(Header),
    /// Type 18: votes of the minters of a bitmap, `vote ‖ signed bitmap`: those the receiver has not heard of, as far
    /// as the sender knows.
    Votes {
        /// What they vote.
        vote: Vote,
        /// Who.
        signed: Signed<K>,
    },
    /// Type 19: votes of 2/3 of the power, `vote ‖ signed bitmap`, flooded.
    Certificate {
        /// What they vote.
        vote: Vote,
        /// Who.
        signed: Signed<K>,
    },
    /// Type 20: `epoch (8, LE) ‖ round (8, LE) ‖ epoch (8, LE) ‖ round (8, LE)`, the certificates of the rounds from
    /// `from` up to `to`, not `to` itself.
    CertificatesRequest {
        /// The first round asked for, by epoch.
        from: (u64, u64),
        /// The round after the last asked for, by epoch.
        to: (u64, u64),
    },
    /// Type 21: `count (2, LE) ‖ count × (vote ‖ signed bitmap)`, oldest first.
    Certificates(Vec<Certified<K>>),
    /// Type 7: `block ‖ count (2, LE)`, the headers from `from` back.
    HeadersRequest {
        /// The highest block asked for.
        from: Id,
        /// How many.
        count: u16,
    },
    /// Type 8: `count (2, LE) ‖ count × (header ‖ signed bitmap)`.
    Headers(Vec<Proven<K>>),
    /// Type 9: `count (2, LE) ‖ count × block`.
    BlocksRequest(Vec<Id>),
    /// Type 10: `count (2, LE) ‖ count × (header ‖ signed bitmap of its parent ‖ body)`; the simulator's blocks stand
    /// for blocks of their size, the notarization of the parent among its bytes.
    Blocks(Vec<Block<K>>),
    /// Type 11, of the stand-in: `count (2, LE) ‖ count × block`, the blocks of a request the sender is sending now,
    /// ahead of its answer.
    Serving(Vec<Id>),
    /// Type 12, of the stand-in: `count (2, LE) ‖ count × block`, the blocks of a request the sender refuses, as its
    /// upload is taken; it sends nothing for them.
    Busy(Vec<Id>),
    /// Type 14 (RL-3): `count (2, LE) ‖ count × (txid ‖ size (4, LE))`, transactions the sender admitted to its
    /// mempool.
    TxAnnouncement(Vec<Listed<K::TxId>>),
    /// Type 15 (RL-3): `count (2, LE) ‖ count × txid`.
    TxRequest(Vec<K::TxId>),
    /// Type 16 (RL-3): `count (2, LE) ‖ count × transaction`; the simulator's stand for transactions of their size.
    Transactions(Vec<K::Tx>),
}

impl<K: Kind> Message<K> {
    /// The channel it goes on.
    #[must_use]
    pub const fn channel(&self) -> u8 {
        match self {
            Self::BitcoinHeader { .. }
            | Self::Status { .. }
            | Self::Proposal(..)
            | Self::Announcement(_)
            | Self::Votes { .. }
            | Self::Certificate { .. }
            | Self::Serving(_)
            | Self::Busy(_)
            | Self::TxAnnouncement(_) => CHANNEL,
            Self::HeadersRequest { .. }
            | Self::Headers(_)
            | Self::CertificatesRequest { .. }
            | Self::Certificates(_)
            | Self::BlocksRequest(_)
            | Self::Blocks(_)
            | Self::TxRequest(_)
            | Self::Transactions(_) => BULK,
        }
    }

    /// The message on the wire.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Writer::<K>::new();
        match self {
            Self::BitcoinHeader { epoch } => {
                out.byte(BITCOIN_HEADER);
                out.word(*epoch);
            }
            Self::Status {
                tip,
                held,
                session,
                round,
            } => {
                out.byte(STATUS);
                out.id(*tip);
                out.id(*held);
                out.word(*session);
                out.word(*round);
            }
            Self::CertificatesRequest { from, to } => {
                out.byte(CERTIFICATES_REQUEST);
                out.round(*from);
                out.round(*to);
            }
            Self::Certificates(certified) => out.certificates(certified),
            Self::Proposal(header, signature) => {
                out.byte(PROPOSAL);
                out.header(header);
                K::write_signature(signature, &mut out.bytes);
            }
            Self::Announcement(header) => {
                out.byte(ANNOUNCEMENT);
                out.header(header);
            }
            Self::Votes { vote, signed } | Self::Certificate { vote, signed } => {
                out.byte(if matches!(self, Self::Votes { .. }) {
                    VOTES
                } else {
                    CERTIFICATE
                });
                out.vote(vote);
                out.signed(signed);
            }
            Self::HeadersRequest { from, count } => {
                out.byte(HEADERS_REQUEST);
                out.id(*from);
                out.short(*count);
            }
            Self::Headers(proven) => {
                out.byte(HEADERS);
                out.count(proven.len());
                for Proven { header, signed } in proven {
                    out.header(header);
                    out.signed(signed);
                }
            }
            Self::Serving(ids) | Self::Busy(ids) | Self::BlocksRequest(ids) => {
                out.byte(match self {
                    Self::Serving(_) => SERVING,
                    Self::Busy(_) => BUSY,
                    _ => BLOCKS_REQUEST,
                });
                out.count(ids.len());
                for &id in ids {
                    out.id(id);
                }
            }
            Self::Blocks(blocks) => out.blocks(blocks),
            Self::TxAnnouncement(listed) => {
                out.byte(TX_ANNOUNCEMENT);
                out.count(listed.len());
                for entry in listed {
                    K::write_tx_id(entry.id, &mut out.bytes);
                    out.bytes.extend_from_slice(&entry.size.to_le_bytes());
                }
            }
            Self::Transactions(txs) => {
                out.byte(TRANSACTIONS);
                out.count(txs.len());
                for tx in txs {
                    K::write_tx(tx, &mut out.bytes);
                }
            }
            Self::TxRequest(ids) => {
                out.byte(TX_REQUEST);
                out.count(ids.len());
                for &id in ids {
                    K::write_tx_id(id, &mut out.bytes);
                }
            }
        }
        out.bytes
    }

    /// The message these bytes carry; `None` if they carry none.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Reader::<K>::new(bytes);
        let message = match input.byte()? {
            BITCOIN_HEADER => Self::BitcoinHeader {
                epoch: input.word()?,
            },
            STATUS => Self::Status {
                tip: input.id()?,
                held: input.id()?,
                session: input.word()?,
                round: input.word()?,
            },
            CERTIFICATES_REQUEST => Self::CertificatesRequest {
                from: (input.word()?, input.word()?),
                to: (input.word()?, input.word()?),
            },
            CERTIFICATES => Self::Certificates(
                (0..input.short()?)
                    .map(|_| {
                        Some(Certified {
                            vote: input.vote()?,
                            signed: input.signed()?,
                        })
                    })
                    .collect::<Option<_>>()?,
            ),
            PROPOSAL => Self::Proposal(input.header()?, K::read_signature(&mut input.bytes)?),
            ANNOUNCEMENT => Self::Announcement(input.header()?),
            VOTES => Self::Votes {
                vote: input.vote()?,
                signed: input.signed()?,
            },
            CERTIFICATE => Self::Certificate {
                vote: input.vote()?,
                signed: input.signed()?,
            },
            HEADERS_REQUEST => Self::HeadersRequest {
                from: input.id()?,
                count: input.short()?,
            },
            HEADERS => Self::Headers(
                (0..input.short()?)
                    .map(|_| {
                        Some(Proven {
                            header: input.header()?,
                            signed: input.signed()?,
                        })
                    })
                    .collect::<Option<_>>()?,
            ),
            BLOCKS_REQUEST => Self::BlocksRequest(input.ids()?),
            SERVING => Self::Serving(input.ids()?),
            BUSY => Self::Busy(input.ids()?),
            BLOCKS => Self::Blocks(
                (0..input.short()?)
                    .map(|_| {
                        let header = input.header()?;
                        let parent = input.signed()?;
                        Some(Block {
                            header,
                            body: K::read_body(&header, &mut input.bytes)?,
                            parent,
                        })
                    })
                    .collect::<Option<_>>()?,
            ),
            TX_ANNOUNCEMENT => Self::TxAnnouncement(
                (0..input.short()?)
                    .map(|_| {
                        Some(Listed {
                            id: K::read_tx_id(&mut input.bytes)?,
                            size: u32::from_le_bytes(input.take()?),
                        })
                    })
                    .collect::<Option<_>>()?,
            ),
            TRANSACTIONS => Self::Transactions(
                (0..input.short()?)
                    .map(|_| K::read_tx(&mut input.bytes))
                    .collect::<Option<_>>()?,
            ),
            TX_REQUEST => Self::TxRequest(
                (0..input.short()?)
                    .map(|_| K::read_tx_id(&mut input.bytes))
                    .collect::<Option<_>>()?,
            ),
            _ => return None,
        };
        input.bytes.is_empty().then_some(message)
    }
}

impl Signed<Sim> {
    /// The simulator's votes of the minters of `signers`, which it signs not.
    #[must_use]
    pub fn unsigned(signers: Vec<u8>) -> Self {
        let count = signers.iter().map(|byte| byte.count_ones() as usize).sum();
        Self {
            signers,
            signatures: vec![(); count],
        }
    }
}

/// What a minter signs to vote `vote`.
fn vote_bytes<K: Kind>(vote: &Vote) -> Vec<u8> {
    let mut out = Writer::<K>::new();
    out.byte(VOTES);
    out.vote(vote);
    out.bytes
}

/// What a leader signs to propose `header`.
fn proposal_bytes<K: Kind>(header: &Header) -> Vec<u8> {
    let mut out = Writer::<K>::new();
    out.byte(PROPOSAL);
    out.header(header);
    out.bytes
}

/// What a message of these bytes of the simulator's would weigh on the wire: its length, with the signature a
/// proposal, votes and a certificate carry, and each certificate of a certificates answer and each notarization of a
/// headers answer; for a block answer the blocks too, the bitmap each carries of its parent being among its bytes; for
/// a transactions answer its transactions, each entry among the bytes of its transaction; a Bitcoin header its 80
/// bytes.
#[must_use]
pub fn wire_size(bytes: &[u8]) -> usize {
    let more = match Message::<Sim>::decode(bytes) {
        Some(Message::BitcoinHeader { .. }) => 80 - 8,
        Some(Message::Proposal(..) | Message::Votes { .. } | Message::Certificate { .. }) => {
            SIGNATURE
        }
        Some(Message::Certificates(certified)) => SIGNATURE * certified.len(),
        Some(Message::Headers(proven)) => {
            SIGNATURE
                * proven
                    .iter()
                    .filter(|proven| proven.signed.signers.iter().any(|&byte| byte != 0))
                    .count()
        }
        Some(Message::Blocks(blocks)) => blocks
            .iter()
            .map(|block| (block.header.size as usize).saturating_sub(block.parent.signers.len()))
            .sum(),
        Some(Message::Transactions(txs)) => txs
            .iter()
            .map(|tx| (tx.size as usize).saturating_sub(12))
            .sum(),
        _ => 0,
    };
    bytes.len() + more
}

/// Whether a message of these bytes is a transactions answer.
#[must_use]
pub fn carries_transactions(bytes: &[u8]) -> bool {
    bytes.first() == Some(&TRANSACTIONS)
}

struct Writer<K> {
    bytes: Vec<u8>,
    kind: PhantomData<K>,
}

impl<K: Kind> Writer<K> {
    const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            kind: PhantomData,
        }
    }

    fn byte(&mut self, byte: u8) {
        self.bytes.push(byte);
    }

    fn short(&mut self, short: u16) {
        self.bytes.extend_from_slice(&short.to_le_bytes());
    }

    fn count(&mut self, count: usize) {
        self.short(u16::try_from(count).expect("a count fits in two bytes"));
    }

    fn word(&mut self, word: u64) {
        self.bytes.extend_from_slice(&word.to_le_bytes());
    }

    fn id(&mut self, id: Id) {
        self.word(id.height);
        self.word(id.epoch);
        self.word(id.round);
        self.word(id.minter as u64);
        if K::HASHED {
            self.bytes.extend_from_slice(&id.hash);
        }
    }

    fn header(&mut self, header: &Header) {
        self.id(header.id);
        self.id(header.parent);
        self.bytes.extend_from_slice(&header.size.to_le_bytes());
        match header.time {
            None => self.byte(0),
            Some(time) => {
                self.byte(1);
                self.word(time);
            }
        }
        self.byte(u8::from(header.last));
        if K::HASHED {
            self.bytes.extend_from_slice(&header.body);
        }
    }

    fn signed(&mut self, signed: &Signed<K>) {
        self.count(signed.signers.len());
        self.bytes.extend_from_slice(&signed.signers);
        for signature in &signed.signatures {
            K::write_signature(signature, &mut self.bytes);
        }
    }

    fn round(&mut self, (epoch, round): (u64, u64)) {
        self.word(epoch);
        self.word(round);
    }

    fn certificates(&mut self, certified: &[Certified<K>]) {
        self.byte(CERTIFICATES);
        self.count(certified.len());
        for Certified { vote, signed } in certified {
            self.vote(vote);
            self.signed(signed);
        }
    }

    fn blocks(&mut self, blocks: &[Block<K>]) {
        self.byte(BLOCKS);
        self.count(blocks.len());
        for Block {
            header,
            body,
            parent,
        } in blocks
        {
            self.header(header);
            self.signed(parent);
            K::write_body(body, &mut self.bytes);
        }
    }

    fn vote(&mut self, vote: &Vote) {
        match *vote {
            Vote::Notarize(block) => {
                self.byte(NOTARIZE);
                self.id(block);
            }
            Vote::Skip { epoch, round } => {
                self.byte(SKIP);
                self.word(epoch);
                self.word(round);
            }
            Vote::Finalize { epoch, round } => {
                self.byte(FINALIZE);
                self.word(epoch);
                self.word(round);
            }
            Vote::End { epoch, round, at } => {
                self.byte(END);
                self.word(epoch);
                self.word(round);
                self.id(at);
            }
        }
    }
}

struct Reader<'a, K> {
    bytes: &'a [u8],
    kind: PhantomData<K>,
}

impl<'a, K: Kind> Reader<'a, K> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            kind: PhantomData,
        }
    }

    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.bytes.split_first_chunk::<N>()?;
        self.bytes = rest;
        Some(*head)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take::<1>().map(|[byte]| byte)
    }

    fn short(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }

    fn word(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }

    fn hash(&mut self) -> Option<[u8; 32]> {
        if K::HASHED {
            self.take()
        } else {
            Some([0; 32])
        }
    }

    fn id(&mut self) -> Option<Id> {
        Some(Id {
            height: self.word()?,
            epoch: self.word()?,
            round: self.word()?,
            minter: usize::try_from(self.word()?).ok()?,
            hash: self.hash()?,
        })
    }

    fn ids(&mut self) -> Option<Vec<Id>> {
        (0..self.short()?).map(|_| self.id()).collect()
    }

    fn header(&mut self) -> Option<Header> {
        Some(Header {
            id: self.id()?,
            parent: self.id()?,
            size: self.take().map(u32::from_le_bytes)?,
            time: match self.byte()? {
                0 => None,
                1 => Some(self.word()?),
                _ => return None,
            },
            last: match self.byte()? {
                0 => false,
                1 => true,
                _ => return None,
            },
            body: self.hash()?,
        })
    }

    fn signed(&mut self) -> Option<Signed<K>> {
        let length = usize::from(self.short()?);
        let (signers, rest) = self.bytes.split_at_checked(length)?;
        self.bytes = rest;
        let count: u32 = signers.iter().map(|byte| byte.count_ones()).sum();
        let signatures = (0..count)
            .map(|_| K::read_signature(&mut self.bytes))
            .collect::<Option<_>>()?;
        Some(Signed {
            signers: signers.to_vec(),
            signatures,
        })
    }

    fn vote(&mut self) -> Option<Vote> {
        Some(match self.byte()? {
            NOTARIZE => Vote::Notarize(self.id()?),
            SKIP => Vote::Skip {
                epoch: self.word()?,
                round: self.word()?,
            },
            FINALIZE => Vote::Finalize {
                epoch: self.word()?,
                round: self.word()?,
            },
            END => Vote::End {
                epoch: self.word()?,
                round: self.word()?,
                at: self.id()?,
            },
            _ => return None,
        })
    }
}

/// What a node sends of the chain, to peers known by `P`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out<P, K: Kind = Sim> {
    /// Its own, to every peer.
    Own(Message<K>),
    /// Passed on, to every peer but the one it came from.
    PassOn {
        /// The message.
        message: Message<K>,
        /// The peer it came from.
        from: P,
    },
    /// To one peer: a request, an answer, or votes it has not heard.
    To(P, Message<K>),
}

/// Why a node does not mint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// It does not mint in the session it is in, or has not seen it begin, or saw it end.
    NotMinter,
    /// It does not lead the round it is in, or its tip is the last block of the session.
    NotLeader,
    /// It proposed in this round already, or voted to skip it or to end the session in it.
    Voted {
        /// The round.
        round: u64,
    },
    /// Its tip is this block, which it does not hold, or has not validated, yet.
    Unheld {
        /// The block.
        block: Id,
    },
}

/// What a peer failed to give of what it told of the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// It told of a tip and, asked for the headers down from it, did not show the header or the 2/3 of it.
    Unproven,
    /// It answered a request for blocks without one asked for.
    Unserved,
    /// It answered a request for blocks without one it had said it holds, by announcing it or by its status.
    Withheld,
    /// It refused a request for blocks, its upload being taken: what a node on a home line does now and then.
    Busy,
}

/// How a session ended, to a node that went into the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handover {
    /// The session that ended.
    pub epoch: u64,
    /// The block it ended at.
    pub at: Id,
    /// How.
    pub how: Ending,
    /// How long after the node saw the latest epoch begin it went into the next session.
    pub after: Duration,
}

/// How a session ended, to a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// At its last block, notarized.
    Last,
    /// At the block an end certificate names.
    Certificate,
    /// At the trivial closing block on the node's finalized block, as the session had not ended by its timeout after
    /// the Bitcoin header of the next.
    Trivial,
}

/// What a minter voted in a round of a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Mine {
    /// The block it voted for, or proposed.
    block: Option<Id>,
    /// To skip it.
    skip: bool,
    /// To end the session.
    end: bool,
}

/// A block a chain may start from in place of genesis: a snapshot's, finalized. Nothing below it is fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Root {
    /// Its header.
    pub header: Header,
    /// The time of the last closing block at or below it that bears one: its own if it is the last of its session
    /// and bears one. None if no closing block down to genesis bears a time.
    pub closing_time: Option<u64>,
}

/// What one node knows of the chain, its peers known by `P`, the chain of kind `K`.
#[derive(Debug)]
pub struct Chain<P, K: Kind = Sim> {
    /// Where its chain starts: [`GENESIS`] with its host's hash, or a [`Root`].
    root: Id,
    /// The time of the last closing block at or below its root that bears one: none for genesis.
    root_closing: Option<u64>,
    /// What signs, checks signatures and validates blocks.
    host: K::Host,
    /// The latest epoch it saw begin, by its Bitcoin header.
    epoch: Arc<Epoch>,
    /// When it saw the latest epoch begin.
    seen_at: Duration,
    /// Every epoch, to weigh each vote by the one it lists.
    history: Arc<History>,
    /// The highest notarized block of the rounds it went through.
    tip: Id,
    /// The session it is in.
    session: u64,
    /// The round of the session it is in.
    round: u64,
    /// The block the session started from, if it saw it start.
    start: Option<Id>,
    /// The block the session ended at, and how, while the node has not seen the next epoch begin.
    ended: Option<(Id, Ending)>,
    /// The highest finalized block.
    finalized: Id,
    /// How the sessions it left ended, for the caller to take.
    handovers: Vec<Handover>,
    /// Its peers, to spread votes to.
    peers: BTreeSet<P>,
    /// The headers it has.
    headers: HashMap<Id, Header>,
    /// The headers it has by epoch and round.
    rounds: BTreeMap<(u64, u64), Vec<Id>>,
    /// The blocks it holds with all their ancestors, its genesis among them.
    linked: HashSet<Id>,
    /// The blocks it holds with an ancestor missing.
    unlinked: HashSet<Id>,
    /// The contents of the blocks it holds.
    bodies: HashMap<Id, K::Body>,
    /// When it is done validating each block it holds with all its ancestors.
    ready: HashMap<Id, Duration>,
    /// When validations it is not done with are done.
    validating: BTreeSet<Duration>,
    /// Until when its processor is taken by validation.
    cpu_free: Duration,
    /// How many bytes of blocks it validates a second.
    cpu: f64,
    /// The signers of each vote it knows, with their signatures.
    votes: HashMap<Vote, BTreeMap<usize, K::Signature>>,
    /// The signers each peer has heard of each vote not certified yet, from the node or by the node.
    heard_by: HashMap<(P, Vote), BTreeSet<usize>>,
    /// The rounds it heard skip votes of, by epoch.
    skips: BTreeSet<(u64, u64)>,
    /// The end votes it heard.
    ends: BTreeSet<Vote>,
    /// The rounds it heard finalize votes of, by epoch.
    finalizes: BTreeSet<(u64, u64)>,
    /// The votes it flooded or passed on the certificate of.
    flooded: HashSet<Vote>,
    /// What it voted in each round, by epoch.
    mine: BTreeMap<(u64, u64), Mine>,
    /// The headers it asked for, from the highest, whom, and when to ask again if it still lacks them.
    asked_headers: HashMap<Id, (P, Duration)>,
    /// The blocks it asked for, whom, and when to ask again if they have not come.
    asked_blocks: HashMap<Id, (P, Duration)>,
    /// The blocks every peer asked refused, and when to ask again.
    refused: HashMap<Id, Duration>,
    /// Until when its upload is taken by what it sent: it refuses requests for blocks until then.
    upload_until: Duration,
    /// The tip each peer told of that the node asked it to prove.
    claims: HashMap<P, Id>,
    /// The top of each headers request to each peer not answered yet, in order: answers come in order.
    header_asks: HashMap<P, VecDeque<Id>>,
    /// The blocks of each blocks request to each peer not answered yet, in order.
    block_asks: HashMap<P, VecDeque<Vec<Id>>>,
    /// What peers failed to give, for the caller to take.
    faults: Vec<(P, Fault)>,
    /// Its wait for the proposal of its round.
    header_wait: Estimator,
    /// Its wait for the notarization of its round, by the block's size, once it heard the proposal.
    body_wait: SizeEstimator,
    /// The size of the block the leader proposed in its round on its tip, once it heard it.
    heard: Option<u32>,
    /// Its wall clock, and the draws of its jitter.
    clock: Clock,
    rng: Xoshiro256PlusPlus,
    /// Its clock's reading when it entered its round; none before it first did.
    moved: Option<f64>,
    /// The time, as of the last tick.
    now: Duration,
    /// When it entered its round, or the first tick if it has not; a new epoch it sees begin leaves it as it was.
    entered: Option<Duration>,
    /// Whether the round it is in is the first of a session it entered, which it waits for anticipated.
    first: bool,
    /// Whether it entered the round it is in having seen the next epoch begin: the round of its session's last block.
    after_header: bool,
    /// The peers that announced each block it does not hold, as holders announce (RL-2).
    holders: HashMap<Id, BTreeSet<P>>,
    /// The highest block each peer said it holds, with all below it (SY-1).
    held_by: BTreeMap<P, Id>,
    /// The peer that first proposed or announced each block above the tip not notarized yet.
    announced: HashMap<Id, P>,
    /// The peers that brought news first, validator-sourced and proven, for the caller to take.
    firsts: Vec<P>,
    /// The block it was told to propose before it held and validated its tip, and in which round, until it proposes
    /// it or the order lapses.
    order: Option<(K::Body, (u64, u64))>,
    /// The first round it last asked certificates from, by epoch, and when.
    certificates_asked: Option<((u64, u64), Duration)>,
}

impl<P: Copy + Ord + Hash> Chain<P, Sim> {
    /// The simulator's chain of node `own`, which saw `epoch` begin and reads the others from `history`, keeping its
    /// timeout, clock and processor by `local`, at [`GENESIS`], in the first round of the first session.
    #[must_use]
    pub fn new(own: usize, history: Arc<History>, epoch: Arc<Epoch>, local: Local) -> Self {
        Self::with_host(history, epoch, local, SimNode(own))
    }
}

impl<P: Copy + Ord + Hash, K: Kind> Chain<P, K> {
    /// The chain of the node of `host`, as [`Chain::new`], whose `host` numbers it among the minters, signs, checks
    /// signatures and validates blocks. Its clock's draws are seeded by its number in `epoch`.
    #[must_use]
    pub fn with_host(
        history: Arc<History>,
        epoch: Arc<Epoch>,
        local: Local,
        host: K::Host,
    ) -> Self {
        let seed = host.own(epoch.number).unwrap_or_default() as u64;
        let genesis = Id {
            hash: host.genesis(),
            ..GENESIS
        };
        Self {
            root: genesis,
            root_closing: None,
            host,
            bodies: HashMap::new(),
            header_wait: Estimator::new(local.filter, timeout::START),
            body_wait: SizeEstimator::new(local.filter),
            heard: None,
            clock: local.clock,
            rng: Xoshiro256PlusPlus::seed_from_u64(seed ^ 0x636c_6f63_6b00_0000),
            moved: None,
            now: Duration::ZERO,
            entered: None,
            first: false,
            after_header: false,
            holders: HashMap::new(),
            held_by: BTreeMap::new(),
            announced: HashMap::new(),
            firsts: Vec::new(),
            order: None,
            certificates_asked: None,
            epoch,
            seen_at: Duration::ZERO,
            history,
            tip: genesis,
            session: 1,
            round: 1,
            start: Some(genesis),
            ended: None,
            finalized: genesis,
            handovers: Vec::new(),
            peers: BTreeSet::new(),
            headers: HashMap::new(),
            rounds: BTreeMap::new(),
            linked: HashSet::from([genesis]),
            unlinked: HashSet::new(),
            ready: HashMap::from([(genesis, Duration::ZERO)]),
            validating: BTreeSet::new(),
            cpu_free: Duration::ZERO,
            cpu: local.cpu,
            votes: HashMap::new(),
            heard_by: HashMap::new(),
            skips: BTreeSet::new(),
            ends: BTreeSet::new(),
            finalizes: BTreeSet::new(),
            flooded: HashSet::new(),
            mine: BTreeMap::new(),
            asked_headers: HashMap::new(),
            asked_blocks: HashMap::new(),
            refused: HashMap::new(),
            upload_until: Duration::ZERO,
            claims: HashMap::new(),
            header_asks: HashMap::new(),
            block_asks: HashMap::new(),
            faults: Vec::new(),
        }
    }

    /// The chain of the node of `host`, as [`Chain::with_host`], but started from `root`: its tip, finalized, held and
    /// validated, in the round after it, or in the first round of the next session if it is the last of its own.
    /// Nothing below it is fetched or served.
    #[must_use]
    pub fn from_root(
        history: Arc<History>,
        epoch: Arc<Epoch>,
        local: Local,
        host: K::Host,
        root: Root,
    ) -> Self {
        let mut chain = Self::with_host(history, epoch, local, host);
        let at = root.header.id;
        chain.root = at;
        chain.root_closing = root.closing_time;
        chain.headers.insert(at, root.header);
        chain.tip = at;
        chain.finalized = at;
        chain.linked = HashSet::from([at]);
        chain.ready = HashMap::from([(at, Duration::ZERO)]);
        if root.header.last {
            chain.session = at.epoch + 1;
            chain.round = 1;
            chain.start = Some(at);
        } else {
            chain.session = at.epoch;
            chain.round = at.round + 1;
            chain.start = None;
        }
        chain
    }

    /// Its tip: the highest notarized block of the rounds it went through.
    #[must_use]
    pub const fn tip(&self) -> Id {
        self.tip
    }

    /// The session and the round it is in.
    #[must_use]
    pub const fn position(&self) -> (u64, u64) {
        (self.session, self.round)
    }

    /// The highest block it saw finalized.
    #[must_use]
    pub const fn finalized(&self) -> Id {
        self.finalized
    }

    /// The highest block of the tip's chain it holds with all its ancestors: the tip itself once it has it.
    #[must_use]
    pub fn held(&self) -> Id {
        let mut at = self.tip;
        while !self.linked.contains(&at) {
            match self.headers.get(&at) {
                Some(header) if at.height > 0 => at = header.parent,
                _ => return self.root,
            }
        }
        at
    }

    /// The blocks of the chain from `top` down, above height `above`, the highest first, as far as it has their
    /// headers.
    #[must_use]
    pub fn down(&self, top: Id, above: u64) -> Vec<Id> {
        let mut blocks = Vec::new();
        let mut at = top;
        while at.height > above {
            let Some(header) = self.headers.get(&at) else {
                break;
            };
            blocks.push(at);
            at = header.parent;
        }
        blocks
    }

    /// The latest epoch it saw begin.
    #[must_use]
    pub fn epoch(&self) -> &Epoch {
        &self.epoch
    }

    /// The leader of `round` in the session of epoch `epoch`, if there is one.
    #[must_use]
    pub fn leader_of(&self, epoch: u64, round: u64) -> Option<usize> {
        self.history.get(epoch)?.leader(round)
    }

    /// How long it waits, from when it entered its round, before it votes to skip it, as its filter has it: for the
    /// proposal until it heard it, and then for the round's notarization by the block's size, no less; anticipated in
    /// the first round of a session it entered.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.heard
            .map_or_else(|| self.header_timeout(), |size| self.timeout_of(size))
    }

    /// How long it would wait for the notarization of a block of `size` bytes once it heard its proposal.
    #[must_use]
    pub fn timeout_of(&self, size: u32) -> Duration {
        let body = if self.first {
            self.body_wait.anticipated(size)
        } else {
            self.body_wait.timeout(size)
        };
        self.header_timeout().max(body)
    }

    /// How long it waits for the proposal of its round.
    fn header_timeout(&self) -> Duration {
        if self.first {
            self.header_wait.anticipated()
        } else {
            self.header_wait.timeout()
        }
    }

    /// The filter it sets its timeout by.
    #[must_use]
    pub const fn filter(&self) -> Filter {
        self.header_wait.filter()
    }

    /// Its clock's reading now, in seconds.
    fn wall(&mut self) -> f64 {
        self.clock.read(self.now, &mut self.rng)
    }

    /// What it tells a new peer (SY-1).
    #[must_use]
    pub fn status(&self) -> Message<K> {
        Message::Status {
            tip: self.tip,
            held: self.held(),
            session: self.session,
            round: self.round,
        }
    }

    /// The minters of the bitmap `signers` of `vote`, by the epoch it lists; none if that epoch is unknown.
    #[must_use]
    pub fn signers(&self, vote: &Vote, signers: &[u8]) -> Vec<usize> {
        self.history
            .get(vote.epoch())
            .map_or_else(Vec::new, |epoch| epoch.members(signers))
    }

    /// Tells it who its peers are now, to spread votes to.
    pub fn set_peers(&mut self, peers: impl IntoIterator<Item = P>) {
        self.peers = peers.into_iter().collect();
    }

    /// Moves to a later epoch it learned of itself, from its own view of Bitcoin; returns what to send. The session it
    /// is in goes on to its end, the wait for its round running on as it was: if it ran out already, the node ends the
    /// session at once. An epoch it saw or passed changes nothing.
    pub fn set_epoch(&mut self, epoch: Arc<Epoch>) -> Vec<Out<P, K>> {
        if epoch.number <= self.epoch.number {
            return Vec::new();
        }
        // Epoch change flooding, put aside for now: each node watches Bitcoin itself.
        self.epoch = epoch;
        self.seen_at = self.now;
        let mut out = self.settle();
        out.extend(self.ordered());
        out
    }

    /// Forgets what it asked of peers no longer `linked`, what they hold and have heard; returns what to send: the
    /// blocks it asked of them, asked at once of others that said they hold them.
    pub fn forget_gone(&mut self, linked: impl Fn(&P) -> bool) -> Vec<Out<P, K>> {
        let lost: Vec<Id> = self
            .asked_blocks
            .iter()
            .filter(|(_, (asked, _))| !linked(asked))
            .map(|(&id, _)| id)
            .collect();
        self.peers.retain(|peer| linked(peer));
        self.heard_by.retain(|(peer, _), _| linked(peer));
        self.asked_headers.retain(|_, (asked, _)| linked(asked));
        self.asked_blocks.retain(|_, (asked, _)| linked(asked));
        self.claims.retain(|peer, _| linked(peer));
        self.header_asks.retain(|peer, _| linked(peer));
        self.block_asks.retain(|peer, _| linked(peer));
        self.held_by.retain(|peer, _| linked(peer));
        self.holders.retain(|_, peers| {
            peers.retain(|peer| linked(peer));
            !peers.is_empty()
        });
        let mut out = Vec::new();
        let mut again: Vec<Header> = lost
            .iter()
            .filter(|id| !self.holds(**id))
            .filter_map(|id| self.headers.get(id).copied())
            .collect();
        again.sort_by_key(|header| header.id);
        self.ask_bodies(again, None, None, &mut out);
        out
    }

    /// Asks again what it asked and has not had in time, [`REASK_AFTER`] or, once told it is coming, [`COMING_FOR`]: of
    /// another peer that said it holds it, or failing one, waits for the same peer [`REASK_AFTER`] again; and what
    /// was refused [`RETRY_BUSY`] ago, of any peer that said it holds it. Headers it still lacks it asks again
    /// [`REASK_AFTER`] after it asked: of another peer that told of a block on them, or failing one, of the same peer.
    fn reask(&mut self, out: &mut Vec<Out<P, K>>) {
        let now = self.now;
        let mut lacking: Vec<(Id, P)> = self
            .asked_headers
            .iter()
            .filter(|&(&top, &(_, at))| now >= at && !self.grounded(top))
            .map(|(&top, &(peer, _))| (top, peer))
            .collect();
        lacking.sort_unstable_by_key(|&(top, _)| top);
        for (top, peer) in lacking {
            let source = self.header_source(top, peer).unwrap_or(peer);
            self.ask_headers(source, top, out);
        }
        let mut late: BTreeMap<P, Vec<Header>> = BTreeMap::new();
        for (&id, &(peer, at)) in &self.asked_blocks {
            if now >= at
                && let Some(&header) = self.headers.get(&id)
            {
                late.entry(peer).or_default().push(header);
            }
        }
        for (peer, mut headers) in late {
            headers.sort_by_key(|header| header.id);
            for header in &headers {
                self.asked_blocks.remove(&header.id);
            }
            let ids: Vec<Id> = headers.iter().map(|header| header.id).collect();
            self.ask_bodies(headers, None, Some(peer), out);
            for id in ids {
                self.asked_blocks
                    .entry(id)
                    .or_insert((peer, now + REASK_AFTER));
            }
        }
        let due: Vec<Id> = self
            .refused
            .iter()
            .filter(|&(_, &at)| now >= at)
            .map(|(&id, _)| id)
            .collect();
        let mut again: Vec<Header> = Vec::new();
        for id in due {
            self.refused.remove(&id);
            if !self.holds(id)
                && !self.asked_blocks.contains_key(&id)
                && let Some(&header) = self.headers.get(&id)
            {
                again.push(header);
            }
        }
        again.sort_by_key(|header| header.id);
        self.ask_bodies(again, None, None, out);
    }

    /// Tells it until when its upload is taken by what it sent, as its transport knows; until it is told, an answer
    /// with blocks takes it for good.
    pub fn uploading(&mut self, until: Duration) {
        self.upload_until = until;
    }

    /// The peers that brought news first since the last call, once for each piece, in order: votes of minters it did
    /// not know of, as they come; a certificate; a block proposed or announced, to the first to bring it, once it is
    /// notarized. Answers to its own requests and what peers tell of their tips are not news brought first: the node
    /// chose whom to ask, and a tip is only told of.
    pub fn take_firsts(&mut self) -> Vec<P> {
        mem::take(&mut self.firsts)
    }

    /// What peers failed to give since the last call.
    pub fn take_faults(&mut self) -> Vec<(P, Fault)> {
        mem::take(&mut self.faults)
    }

    /// How the sessions it left since the last call ended.
    pub fn take_handovers(&mut self) -> Vec<Handover> {
        mem::take(&mut self.handovers)
    }

    /// Tells it the time; returns what to send: votes its timeout or a validation done brings, and blocks asked again
    /// that were asked too long ago.
    pub fn tick(&mut self, now: Duration) -> Vec<Out<P, K>> {
        self.now = now;
        self.entered.get_or_insert(now);
        self.validating = self.validating.split_off(&(now + Duration::from_nanos(1)));
        let mut out = self.settle();
        out.extend(self.ordered());
        self.reask(&mut out);
        out
    }

    /// When it is next due a tick: when its round times out, if it would then vote, when a validation is done, or when
    /// a block it asked for is to be asked again, whichever comes first.
    #[must_use]
    pub fn next_due(&self) -> Option<Duration> {
        let timeout = self.due();
        let reask = self
            .asked_blocks
            .values()
            .map(|&(_, due)| due)
            .chain(self.refused.values().copied())
            .chain(
                self.asked_headers
                    .iter()
                    .filter(|&(&top, _)| !self.grounded(top))
                    .map(|(_, &(_, due))| due),
            )
            .min();
        let validated = self.validating.first().copied();
        [timeout, reask, validated].into_iter().flatten().min()
    }

    /// Takes a message from `from`; returns what to send.
    pub fn take(&mut self, from: P, message: Message<K>) -> Vec<Out<P, K>> {
        let mut out = Vec::new();
        let ahead = match &message {
            Message::Proposal(header, _) => Some((header.id.epoch, header.id.round)),
            Message::Votes { vote, .. } | Message::Certificate { vote, .. } => Some(round_of(vote)),
            Message::Status {
                tip,
                session,
                round,
                ..
            } if *tip == self.tip => Some((*session, *round)),
            _ => None,
        };
        match message {
            // Epoch change flooding, put aside for now: each node watches Bitcoin itself, so a peer's header is dropped.
            // Transactions are the mempool's.
            Message::BitcoinHeader { .. }
            | Message::TxAnnouncement(_)
            | Message::TxRequest(_)
            | Message::Transactions(_) => {}
            Message::Status { tip, held, .. } => {
                if held.height > 0 {
                    self.held_by.insert(from, held);
                }
                self.told_tip(from, tip, &mut out);
                self.fetch(None, &mut out);
            }
            Message::Proposal(header, signature) => {
                self.take_proposal(from, header, &signature, &mut out);
            }
            Message::Announcement(header) => {
                if !Self::fits(&header) {
                    return out;
                }
                if !self.headers.contains_key(&header.id) && header.id.height > self.tip.height {
                    self.announced.entry(header.id).or_insert(from);
                }
                self.add_header(header);
                if !self.holds(header.id) {
                    self.holders.entry(header.id).or_default().insert(from);
                }
                self.want(from, header.id, &mut out);
            }
            Message::Votes { vote, signed } => self.take_votes(from, vote, &signed, &mut out),
            Message::Certificate { vote, signed } => {
                self.take_certificate(from, vote, &signed, &mut out);
            }
            Message::CertificatesRequest { from: first, to } => {
                let certified = self.certificates(first, to);
                out.push(Out::To(from, Message::Certificates(certified)));
            }
            Message::Certificates(certified) => {
                for Certified { vote, signed } in certified {
                    self.merge(vote, &signed);
                    if self.certified(&vote) && self.flooded.insert(vote) {
                        self.heard_by.retain(|(_, heard), _| *heard != vote);
                    }
                    if let Vote::Notarize(block) = vote {
                        self.want(from, block, &mut out);
                    }
                }
            }
            Message::HeadersRequest { from: top, count } => {
                let headers = self.headers_back(top, count.min(MAX_HEADERS));
                out.push(Out::To(from, Message::Headers(headers)));
            }
            Message::Headers(proven) => self.take_headers(from, proven, &mut out),
            Message::BlocksRequest(ids) => self.serve(from, ids, &mut out),
            Message::Serving(ids) => {
                let due = self.now + COMING_FOR;
                for id in ids {
                    if let Some((asked, at)) = self.asked_blocks.get_mut(&id)
                        && *asked == from
                    {
                        *at = due;
                    }
                }
            }
            Message::Busy(ids) => self.take_refusal(from, &ids, &mut out),
            Message::Blocks(blocks) => self.take_blocks(from, blocks, &mut out),
        }
        out.extend(self.settle());
        self.credit_announcers();
        out.extend(self.ordered());
        self.ask_certificates(from, ahead, &mut out);
        out
    }

    /// Takes the headers answer `proven` from `from`: a peer that told of a tip it cannot prove is at fault.
    fn take_headers(&mut self, from: P, proven: Vec<Proven<K>>, out: &mut Vec<Out<P, K>>) {
        let asked = next_ask(&mut self.header_asks, &from);
        let top = proven.first().map(|proven| proven.header.id);
        for Proven { header, signed } in proven.into_iter().rev() {
            if Self::fits(&header) {
                self.add_header(header);
                self.merge(Vote::Notarize(header.id), &signed);
            }
        }
        // What `from` was asked is answered, but headers still lacking, which are asked again in time.
        let answered: Vec<Id> = self
            .asked_headers
            .iter()
            .filter(|&(&at, &(asked, _))| asked == from && self.grounded(at))
            .map(|(&at, _)| at)
            .collect();
        for at in answered {
            self.asked_headers.remove(&at);
        }
        if let Some(asked) = asked
            && self.claims.get(&from) == Some(&asked)
        {
            self.claims.remove(&from);
            // A tip of an epoch the node has not seen begin it cannot weigh, so cannot find unproven.
            if !self.notarized(asked) && !self.ahead(asked) {
                self.faults.push((from, Fault::Unproven));
            }
        }
        if let Some(top) = top {
            self.want(from, top, out);
        }
    }

    /// Asks `from` for the certificates it lacks: of the rounds between its tip's and its own that it has no skip
    /// certificate of, and up to the round `ahead` that `from` told of, if that is in its session or the next; at most
    /// once a position every [`REASK_AFTER`].
    fn ask_certificates(&mut self, from: P, ahead: Option<(u64, u64)>, out: &mut Vec<Out<P, K>>) {
        if self.ended.is_some() {
            return;
        }
        let here = (self.session, self.round);
        let to = ahead
            .filter(|&at| at > here && at.0 <= self.session + 1)
            .unwrap_or(here);
        let first = self.missing().unwrap_or(here);
        if first >= to {
            return;
        }
        if self
            .certificates_asked
            .is_some_and(|(asked, at)| asked == first && self.now < at + REASK_AFTER)
        {
            return;
        }
        self.certificates_asked = Some((first, self.now));
        out.push(Out::To(
            from,
            Message::CertificatesRequest { from: first, to },
        ));
    }

    /// The first round between its tip's and its own, by epoch, it lacks the certificate of to vote on its tip.
    fn missing(&self) -> Option<(u64, u64)> {
        if self.tip.epoch == self.session || self.start == Some(self.tip) {
            let from = if self.tip.epoch == self.session {
                self.tip.round
            } else {
                0
            };
            return (from + 1..self.round)
                .find(|&round| {
                    !self.certified(&Vote::Skip {
                        epoch: self.session,
                        round,
                    })
                })
                .map(|round| (self.session, round));
        }
        (!self.ends_session(self.tip)).then_some((self.tip.epoch, self.tip.round + 1))
    }

    /// Whether `block` ended its session, as its last block or as an end certificate names it.
    fn ends_session(&self, block: Id) -> bool {
        self.headers.get(&block).is_some_and(|header| header.last)
            || self.ends.iter().any(|vote| {
                matches!(vote, Vote::End { epoch, at, .. } if *epoch == block.epoch && *at == block)
                    && self.certified(vote)
            })
    }

    /// The certificates it holds of the rounds from `first` up to `to`, not `to` itself, oldest first, at most
    /// [`MAX_HEADERS`].
    fn certificates(&self, first: (u64, u64), to: (u64, u64)) -> Vec<Certified<K>> {
        if first >= to {
            return Vec::new();
        }
        let notarized = self
            .rounds
            .range(first..to)
            .flat_map(|(_, ids)| ids.iter().map(|&id| Vote::Notarize(id)));
        let skipped = self
            .skips
            .range(first..to)
            .map(|&(epoch, round)| Vote::Skip { epoch, round });
        let ended = self
            .ends
            .iter()
            .copied()
            .filter(|vote| (first..to).contains(&round_of(vote)));
        let finalized = self
            .finalizes
            .range(first..to)
            .map(|&(epoch, round)| Vote::Finalize { epoch, round });
        let mut votes: Vec<Vote> = notarized
            .chain(skipped)
            .chain(ended)
            .chain(finalized)
            .filter(|vote| self.certified(vote))
            .collect();
        votes.sort_by_key(|vote| (round_of(vote), *vote));
        votes.truncate(usize::from(MAX_HEADERS));
        votes
            .into_iter()
            .map(|vote| Certified {
                vote,
                signed: self.signed(&vote),
            })
            .collect()
    }

    /// Takes the proposal `header` from `from`: one of the leader of its round, signed by it, new to the node, it
    /// passes on at once. The block it pulls from those that announce it.
    fn take_proposal(
        &mut self,
        from: P,
        header: Header,
        signature: &K::Signature,
        out: &mut Vec<Out<P, K>>,
    ) {
        if self.headers.contains_key(&header.id)
            || header.id.round == 0
            || self.leader_of(header.id.epoch, header.id.round) != Some(header.id.minter)
            || header.id.height != header.parent.height + 1
            || !Self::sound(&header)
            || !self.host.verify(
                header.id.epoch,
                header.id.minter,
                &proposal_bytes::<K>(&header),
                signature,
            )
        {
            return;
        }
        if header.id.height > self.tip.height {
            self.announced.entry(header.id).or_insert(from);
        }
        self.add_header(header);
        out.push(Out::PassOn {
            message: Message::Proposal(header, signature.clone()),
            from,
        });
    }

    /// Whether `header` bears its own hash.
    fn sound(header: &Header) -> bool {
        header.id.hash == K::hash(header)
    }

    /// Whether the node takes `header`: sound, and bearing a time, or if of round 0, the trivial closing block of its
    /// session on its parent, which bears none, but for its body, which validation checks.
    fn fits(header: &Header) -> bool {
        Self::sound(header)
            && (header.id.round != 0 && header.time.is_some()
                || header.id.round == 0
                    && Self::trivial_header(header.parent, header.id.epoch).is_some_and(
                        |trivial| {
                            Header {
                                id: Id {
                                    hash: header.id.hash,
                                    ..trivial.id
                                },
                                size: header.size,
                                body: header.body,
                                ..trivial
                            } == *header
                        },
                    ))
    }

    /// The header of the trivial closing block of session `epoch` on `parent`, but for its body, size and hash: round 0
    /// of no minter, the last of its session, bearing no time. `None` if `parent` is of a later session.
    const fn trivial_header(parent: Id, epoch: u64) -> Option<Header> {
        if parent.epoch > epoch {
            return None;
        }
        Some(Header {
            id: Id {
                height: parent.height + 1,
                epoch,
                round: 0,
                minter: usize::MAX,
                hash: [0; 32],
            },
            parent,
            size: 0,
            time: None,
            last: true,
            body: [0; 32],
        })
    }

    /// The time of the last closing block at or below `block` that bears one, past trivial ones, or as its root gives
    /// it: `Some(None)` if none down to genesis does, `None` if the node lacks a header down to it.
    #[allow(
        clippy::option_option,
        reason = "a header missing is not the same as no closing time"
    )]
    fn closing_time(&self, block: Id) -> Option<Option<u64>> {
        let mut at = block;
        loop {
            if at == self.root {
                return Some(self.root_closing);
            }
            let header = self.headers.get(&at)?;
            if header.last && header.time.is_some() {
                return Some(header.time);
            }
            at = header.parent;
        }
    }

    /// Makes, validates and holds the trivial closing block of its session on its finalized block; its id, or `None`
    /// if its host cannot make it or finds it invalid.
    fn trivial_end(&mut self) -> Option<Id> {
        let parent = self.finalized;
        if !self.validated(parent) {
            return None;
        }
        let mut header = Self::trivial_header(parent, self.session)?;
        let body = self.host.trivial(&header)?;
        (header.body, header.size) = K::commit(&body);
        header.id.hash = K::hash(&header);
        if !self.validated(header.id) {
            if !self.host.validate(&header, &body) {
                return None;
            }
            self.add_header(header);
            self.unlinked.remove(&header.id);
            self.linked.insert(header.id);
            self.bodies.insert(header.id, body);
            self.ready.insert(header.id, self.now);
            self.link();
        }
        Some(header.id)
    }

    /// Takes the votes of `signers` for `vote` from `from`, who has heard them: new signers it spreads at once, or
    /// floods the certificate once they make 2/3.
    fn take_votes(&mut self, from: P, vote: Vote, signed: &Signed<K>, out: &mut Vec<Out<P, K>>) {
        let Some(epoch) = self.history.get(vote.epoch()) else {
            return;
        };
        let Some(signatures) = self.check(&epoch, &vote, signed) else {
            return;
        };
        if !self.flooded.contains(&vote) {
            self.heard_by
                .entry((from, vote))
                .or_default()
                .extend(signatures.iter().map(|&(minter, _)| minter));
        }
        if !self.merge_minters(vote, signatures) {
            return;
        }
        self.firsts.push(from);
        out.extend(self.spread(vote));
        if let Vote::Notarize(block) = vote {
            self.want(from, block, out);
        }
    }

    /// Takes the certificate of `signers` for `vote` from `from`: once, unless it weighs less than 2/3 to the node, it
    /// passes it on; of an epoch the node has not seen begin, it cannot weigh it, and passes it on too.
    fn take_certificate(
        &mut self,
        from: P,
        vote: Vote,
        signed: &Signed<K>,
        out: &mut Vec<Out<P, K>>,
    ) {
        if self.merge(vote, signed).is_none() && self.history.get(vote.epoch()).is_some() {
            return;
        }
        if self.flooded.contains(&vote)
            || (vote.epoch() <= self.epoch.number && !self.certified(&vote))
        {
            return;
        }
        self.flooded.insert(vote);
        self.heard_by.retain(|(_, heard), _| *heard != vote);
        self.firsts.push(from);
        out.push(Out::PassOn {
            message: self.aggregate(vote, true),
            from,
        });
        if let Vote::Notarize(block) = vote {
            self.want(from, block, out);
        }
    }

    /// Spreads what it knows of `vote`: the certificate to all its peers once 2/3 voted it, or to each peer the signers
    /// it has not heard; nothing once the certificate went.
    fn spread(&mut self, vote: Vote) -> Vec<Out<P, K>> {
        if self.flooded.contains(&vote) {
            return Vec::new();
        }
        if self.certified(&vote) {
            self.flooded.insert(vote);
            self.heard_by.retain(|(_, heard), _| *heard != vote);
            return vec![Out::Own(self.aggregate(vote, true))];
        }
        let (Some(epoch), Some(known)) = (self.history.get(vote.epoch()), self.votes.get(&vote))
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &peer in &self.peers {
            let heard = self.heard_by.entry((peer, vote)).or_default();
            let new: Vec<usize> = known
                .keys()
                .filter(|minter| !heard.contains(minter))
                .copied()
                .collect();
            if new.is_empty() {
                continue;
            }
            heard.extend(new.iter().copied());
            out.push(Out::To(
                peer,
                Message::Votes {
                    vote,
                    signed: signed_by(&epoch, known, new),
                },
            ));
        }
        out
    }

    /// The minters of `signed` with their signatures of `vote`, by `epoch`, the vote's: a signature for each bit set,
    /// bits past its minters left out; `None` if the signatures do not match the bits or one is not its minter's. A
    /// signature it knows already it takes as checked.
    fn check(
        &self,
        epoch: &Epoch,
        vote: &Vote,
        signed: &Signed<K>,
    ) -> Option<Vec<(usize, K::Signature)>> {
        let minters: Vec<usize> = epoch.powers.keys().copied().collect();
        let set = signed.signers.iter().enumerate().flat_map(|(at, byte)| {
            (0..8)
                .filter(move |bit| byte & (1 << bit) != 0)
                .map(move |bit| at * 8 + bit)
        });
        let mut signatures = signed.signatures.iter();
        let mut checked = Vec::new();
        let known = self.votes.get(vote);
        let message = vote_bytes::<K>(vote);
        for at in set {
            let signature = signatures.next()?;
            let Some(&minter) = minters.get(at) else {
                continue;
            };
            let holds = known.and_then(|known| known.get(&minter)) == Some(signature)
                || self.host.verify(vote.epoch(), minter, &message, signature);
            if !holds {
                return None;
            }
            checked.push((minter, signature.clone()));
        }
        signatures.next().is_none().then_some(checked)
    }

    /// Adds the minters of `signed`, by the epoch of `vote`, to its signers; returns whether any was new, or `None` if
    /// the epoch is unknown or a signature does not hold.
    fn merge(&mut self, vote: Vote, signed: &Signed<K>) -> Option<bool> {
        let epoch = self.history.get(vote.epoch())?;
        let signatures = self.check(&epoch, &vote, signed)?;
        Some(self.merge_minters(vote, signatures))
    }

    /// Adds `minters`, with their signatures, to the signers of `vote`; returns whether any was new.
    fn merge_minters(
        &mut self,
        vote: Vote,
        minters: impl IntoIterator<Item = (usize, K::Signature)>,
    ) -> bool {
        let known = self.votes.entry(vote).or_default();
        let before = known.len();
        for (minter, signature) in minters {
            known.entry(minter).or_insert(signature);
        }
        if known.len() == before {
            return false;
        }
        match vote {
            Vote::Notarize(_) => {}
            Vote::Skip { epoch, round } => {
                self.skips.insert((epoch, round));
            }
            Vote::End { .. } => {
                self.ends.insert(vote);
            }
            Vote::Finalize { epoch, round } => {
                self.finalizes.insert((epoch, round));
            }
        }
        true
    }

    /// All it knows of `vote`, aggregated: as a certificate if `certificate`.
    fn aggregate(&self, vote: Vote, certificate: bool) -> Message<K> {
        let signed = self.signed(&vote);
        if certificate {
            Message::Certificate { vote, signed }
        } else {
            Message::Votes { vote, signed }
        }
    }

    /// The signers it knows of `vote`, by the epoch it lists, with their signatures.
    fn signed(&self, vote: &Vote) -> Signed<K> {
        match (self.history.get(vote.epoch()), self.votes.get(vote)) {
            (Some(epoch), Some(known)) => signed_by(&epoch, known, known.keys().copied()),
            _ => Signed::default(),
        }
    }

    /// The share of the power of its epoch that voted `vote`; none if that epoch is unknown or one the node has not
    /// seen begin, by its Bitcoin header: that the minters of the next epoch are known ahead does not make it begun.
    #[must_use]
    pub fn share(&self, vote: &Vote) -> f64 {
        if vote.epoch() > self.epoch.number {
            return 0.0;
        }
        let Some(epoch) = self.history.get(vote.epoch()) else {
            return 0.0;
        };
        self.votes
            .get(vote)
            .map_or(0.0, |signers| epoch.share(signers.keys()))
    }

    /// Whether 2/3 of the power of its epoch voted `vote`.
    fn certified(&self, vote: &Vote) -> bool {
        3.0 * self.share(vote) >= 2.0
    }

    /// Answers the request of `from` for the blocks `ids` with those it holds, unless its upload is taken.
    fn serve(&mut self, from: P, ids: Vec<Id>, out: &mut Vec<Out<P, K>>) {
        let held: Vec<Block<K>> = ids
            .iter()
            .filter(|id| self.holds(**id))
            .filter_map(|id| Some((*self.headers.get(id)?, self.bodies.get(id)?.clone())))
            .map(|(header, body)| Block {
                header,
                body,
                parent: self.notarizers(header.parent),
            })
            .collect();
        // One upload at a time: a request that comes while it is taken is refused, not queued.
        if held.is_empty() {
            out.push(Out::To(from, Message::Blocks(held)));
        } else if self.now < self.upload_until {
            out.push(Out::To(from, Message::Busy(ids)));
        } else {
            self.upload_until = Duration::MAX;
            out.push(Out::To(from, Message::Serving(ids)));
            out.push(Out::To(from, Message::Blocks(held)));
        }
    }

    /// The minters it knows notarized `block`, by the epoch it lists.
    fn notarizers(&self, block: Id) -> Signed<K> {
        self.signed(&Vote::Notarize(block))
    }

    /// Takes the refusal of `from` to send `ids`, as its upload is taken: asks other peers that said they hold them at
    /// once, and failing one, asks again after [`RETRY_BUSY`].
    fn take_refusal(&mut self, from: P, ids: &[Id], out: &mut Vec<Out<P, K>>) {
        let Some(queue) = self.block_asks.get_mut(&from) else {
            return;
        };
        let Some(at) = queue.iter().position(|asked| asked == ids) else {
            return;
        };
        queue.remove(at);
        if queue.is_empty() {
            self.block_asks.remove(&from);
        }
        self.faults.push((from, Fault::Busy));
        let mut again: Vec<Header> = Vec::new();
        for id in ids {
            if self
                .asked_blocks
                .get(id)
                .is_some_and(|(asked, _)| *asked == from)
            {
                self.asked_blocks.remove(id);
            }
            if !self.holds(*id)
                && !self.asked_blocks.contains_key(id)
                && let Some(&header) = self.headers.get(id)
            {
                again.push(header);
            }
        }
        again.sort_by_key(|header| header.id);
        self.ask_bodies(again.clone(), None, Some(from), out);
        let retry = self.now + RETRY_BUSY;
        for header in again {
            if !self.asked_blocks.contains_key(&header.id) {
                self.refused.insert(header.id, retry);
            }
        }
    }

    /// Takes the block answer `blocks` from `from`.
    fn take_blocks(&mut self, from: P, blocks: Vec<Block<K>>, out: &mut Vec<Out<P, K>>) {
        self.asked_blocks.retain(|_, (asked, _)| *asked != from);
        let asked = next_ask(&mut self.block_asks, &from).unwrap_or_default();
        let unserved: Vec<Id> = asked
            .into_iter()
            .filter(|id| !blocks.iter().any(|block| block.header.id == *id))
            .collect();
        if unserved.iter().any(|&id| self.claims_hold(from, id)) {
            self.faults.push((from, Fault::Withheld));
        } else if !unserved.is_empty() {
            self.faults.push((from, Fault::Unserved));
        }
        let mut headers = Vec::with_capacity(blocks.len());
        let mut bodies = HashMap::new();
        for Block {
            header,
            body,
            parent,
        } in blocks
        {
            if !Self::sound(&header) || K::commit(&body) != (header.body, header.size) {
                continue;
            }
            self.merge(Vote::Notarize(header.parent), &parent);
            bodies.insert(header.id, body);
            headers.push(header);
        }
        // Parents first, so that a trivial closing block's is there to check it by.
        headers.sort_by_key(|header| header.id.height);
        headers.retain(|header| {
            let fits = Self::fits(header);
            if fits {
                self.add_header(*header);
            }
            fits
        });
        for header in &headers {
            if !self.holds(header.id) {
                if let Some(body) = bodies.remove(&header.id) {
                    self.bodies.insert(header.id, body);
                }
                self.unlinked.insert(header.id);
                out.push(Out::PassOn {
                    message: Message::Announcement(*header),
                    from,
                });
            }
        }
        self.link();
        let (linked, unlinked) = (&self.linked, &self.unlinked);
        self.holders
            .retain(|id, _| !linked.contains(id) && !unlinked.contains(id));
        for header in &headers {
            if self.unlinked.contains(&header.id) {
                self.want(from, header.id, out);
            }
        }
        // What `from` did not give is asked of other holders now; `from` is asked again on the next news of it.
        let mut again: Vec<Header> = unserved
            .iter()
            .filter(|id| !self.holds(**id) && !self.asked_blocks.contains_key(id))
            .filter_map(|id| self.headers.get(id).copied())
            .collect();
        again.sort_by_key(|header| header.id);
        self.ask_bodies(again, None, Some(from), out);
        self.fetch(Some(from), out);
    }

    /// Asks the peers it knows to hold them, but `skip`, for the blocks of its tip's chain it lacks and has not asked
    /// for.
    fn fetch(&mut self, skip: Option<P>, out: &mut Vec<Out<P, K>>) {
        let mut missing = Vec::new();
        let mut at = self.tip;
        while !self.linked.contains(&at) {
            let Some(header) = self.headers.get(&at).copied() else {
                break;
            };
            if !self.holds(at) && !self.asked_blocks.contains_key(&at) {
                missing.push(header);
            }
            at = header.parent;
        }
        missing.reverse();
        self.ask_bodies(missing, None, skip, out);
    }

    /// Asks for the blocks of `missing`, lowest first: each of a peer that said it holds it, the least asked, or
    /// failing that of `default`, never of `skip`; in requests whose answers fit a message.
    fn ask_bodies(
        &mut self,
        missing: Vec<Header>,
        default: Option<P>,
        skip: Option<P>,
        out: &mut Vec<Out<P, K>>,
    ) {
        let mut by_peer: BTreeMap<P, Vec<Header>> = BTreeMap::new();
        for header in missing {
            let peer = self.holder_of(header.id, default, skip).or(default);
            if let Some(peer) = peer.filter(|&peer| Some(peer) != skip) {
                by_peer.entry(peer).or_default().push(header);
            }
        }
        for (peer, headers) in by_peer {
            let mut request: Vec<Id> = Vec::new();
            let mut size = 0;
            for header in headers {
                if !request.is_empty() && size + header.size as usize > MAX_MESSAGE {
                    self.ask_blocks(peer, mem::take(&mut request), out);
                    size = 0;
                }
                size += header.size as usize;
                request.push(header.id);
            }
            if !request.is_empty() {
                self.ask_blocks(peer, request, out);
            }
        }
    }

    /// A peer but `skip` that said it holds `block`: `preferred` if it did, or else the one with the fewest requests
    /// unanswered.
    fn holder_of(&self, block: Id, preferred: Option<P>, skip: Option<P>) -> Option<P> {
        let askable = |peer: &P| Some(*peer) != skip && self.claims_hold(*peer, block);
        if let Some(peer) = preferred.filter(askable) {
            return Some(peer);
        }
        let announced = self.holders.get(&block).into_iter().flatten().copied();
        let by_status = self.held_by.keys().copied();
        announced
            .chain(by_status)
            .filter(askable)
            .min_by_key(|peer| (self.block_asks.get(peer).map_or(0, VecDeque::len), *peer))
    }

    /// Whether `peer` said it holds `block`: by announcing it, or by a status whose held block is it or above it.
    fn claims_hold(&self, peer: P, block: Id) -> bool {
        if self
            .holders
            .get(&block)
            .is_some_and(|peers| peers.contains(&peer))
        {
            return true;
        }
        self.held_by
            .get(&peer)
            .is_some_and(|&held| self.reaches(held, block))
    }

    /// Whether `block` is `from` or below it, by the headers it has.
    fn reaches(&self, from: Id, block: Id) -> bool {
        let mut at = from;
        while at.height > block.height {
            let Some(header) = self.headers.get(&at) else {
                return false;
            };
            at = header.parent;
        }
        at == block
    }

    /// A peer but `skip` expected to have the header of `block`: one that told of it or of a block above it on it, by
    /// a status or an announcement, the one with the fewest headers requests unanswered.
    fn header_source(&self, block: Id, skip: P) -> Option<P> {
        let by_status = self
            .held_by
            .iter()
            .filter(|&(_, &held)| self.reaches(held, block))
            .map(|(&peer, _)| peer);
        let announced = self
            .holders
            .iter()
            .filter(|&(&above, _)| self.reaches(above, block))
            .flat_map(|(_, peers)| peers.iter().copied());
        by_status
            .chain(announced)
            .filter(|&peer| peer != skip)
            .min_by_key(|peer| (self.header_asks.get(peer).map_or(0, VecDeque::len), *peer))
    }

    /// Proposes a block of `body` on the tip, leading the round it is in, and votes for it; returns what to send. Told to propose before it holds and validated its tip, it proposes as soon as it has, unless it left the
    /// round or the round timed out first. A leader of a session older than the latest epoch it saw begin proposes
    /// the session's last block.
    ///
    /// # Errors
    ///
    /// If the node does not mint in the session it is in, does not lead its round or its tip is the last block of the
    /// session, does not hold or has not validated its tip yet, or proposed or voted to skip or end in the round.
    pub fn mint(&mut self, body: K::Body) -> Result<Vec<Out<P, K>>, Refusal> {
        self.order = None;
        let mut header = match self.draft() {
            Ok(header) => header,
            Err(Refusal::Unheld { block }) => {
                self.order = Some((body, (self.session, self.round)));
                return Err(Refusal::Unheld { block });
            }
            Err(refusal) => return Err(refusal),
        };
        (header.body, header.size) = K::commit(&body);
        header.id.hash = K::hash(&header);
        self.add_header(header);
        self.linked.insert(header.id);
        self.bodies.insert(header.id, body);
        self.ready.insert(header.id, self.now);
        let signature = self.host.sign(&proposal_bytes::<K>(&header));
        let mut send = vec![
            Out::Own(Message::Proposal(header, signature)),
            Out::Own(Message::Announcement(header)),
        ];
        send.extend(self.vote(Vote::Notarize(header.id)));
        send.extend(self.settle());
        Ok(send)
    }

    /// Proposes the block it was told to as soon as it holds and validated its tip; drops the order once it left the
    /// round, or the round timed out, as the time to propose in it is over.
    fn ordered(&mut self) -> Vec<Out<P, K>> {
        let Some((_, round)) = self.order else {
            return Vec::new();
        };
        let timed_out = self
            .entered
            .is_some_and(|entered| self.now >= entered + self.timeout());
        if round != (self.session, self.round) || timed_out {
            self.order = None;
            return Vec::new();
        }
        if !self.validated(self.tip) {
            return Vec::new();
        }
        let Some((body, _)) = self.order.take() else {
            return Vec::new();
        };
        self.mint(body).unwrap_or_default()
    }

    /// Whether it mints in the session it is in, having seen it begin and not seen it end.
    fn mints(&self) -> bool {
        self.ended.is_none()
            && self.session <= self.epoch.number
            && self
                .history
                .get(self.session)
                .zip(self.host.own(self.session))
                .is_some_and(|(epoch, own)| epoch.powers.contains_key(&own))
    }

    /// The header of the block it would mint now, but what its body gives: no size, commitment or hash. On an exact
    /// clock, [`Self::mint`] at the same time makes it so, for a chain whose body must know its header.
    ///
    /// # Errors
    ///
    /// As [`Self::mint`]'s, but that it keeps no block to mint later.
    pub fn draft(&mut self) -> Result<Header, Refusal> {
        if !self.mints() {
            return Err(Refusal::NotMinter);
        }
        if !self.leads_next() {
            return Err(Refusal::NotLeader);
        }
        if !self.validated(self.tip) {
            return Err(Refusal::Unheld { block: self.tip });
        }
        if self.voted_in_round() {
            return Err(Refusal::Voted { round: self.round });
        }
        let last = self.closing();
        let mut time = wall_ms(self.wall());
        if last && let Some(Some(closing)) = self.closing_time(self.tip) {
            time = time.max(closing + 1);
        }
        Ok(Header {
            id: Id {
                height: self.tip.height + 1,
                epoch: self.session,
                round: self.round,
                minter: self.host.own(self.session).ok_or(Refusal::NotMinter)?,
                hash: [0; 32],
            },
            parent: self.tip,
            size: 0,
            time: Some(time),
            last,
            body: [0; 32],
        })
    }

    /// Its host.
    #[must_use]
    pub const fn host(&self) -> &K::Host {
        &self.host
    }

    /// Its host, to change: what the chain does not see of it.
    pub const fn host_mut(&mut self) -> &mut K::Host {
        &mut self.host
    }

    /// Whether it leads the round it is in, its session not ended and its tip not the session's last block.
    #[must_use]
    pub fn leads_next(&self) -> bool {
        self.ended.is_none()
            && !self.tip_is_last()
            && self
                .host
                .own(self.session)
                .is_some_and(|own| self.leader_of(self.session, self.round) == Some(own))
    }

    /// Whether its tip is the last block of the session it is in.
    fn tip_is_last(&self) -> bool {
        self.tip.epoch == self.session
            && self
                .headers
                .get(&self.tip)
                .is_some_and(|header| header.last)
    }

    /// Whether the session it is in is older than the latest epoch it saw begin.
    fn closing(&self) -> bool {
        self.session < self.epoch.number
    }

    /// Whether it proposed in its round, or voted in it for a block, to skip it or to end the session.
    fn voted_in_round(&self) -> bool {
        self.mine
            .get(&(self.session, self.round))
            .is_some_and(|mine| mine.block.is_some() || mine.skip || mine.end)
    }

    fn holds(&self, id: Id) -> bool {
        self.linked.contains(&id) || self.unlinked.contains(&id)
    }

    /// Whether it holds `block` with all its ancestors and is done validating it.
    fn validated(&self, block: Id) -> bool {
        self.linked.contains(&block)
            && self
                .ready
                .get(&block)
                .is_some_and(|&ready| ready <= self.now)
    }

    /// Votes `vote`; returns what to send: the vote to each peer, or the certificate if it makes 2/3.
    fn vote(&mut self, vote: Vote) -> Vec<Out<P, K>> {
        let round = match vote {
            Vote::Notarize(block) => Some((block.epoch, block.round)),
            Vote::Skip { epoch, round } | Vote::End { epoch, round, .. } => Some((epoch, round)),
            Vote::Finalize { .. } => None,
        };
        if let Some(round) = round {
            let mine = self.mine.entry(round).or_default();
            match vote {
                Vote::Notarize(block) => mine.block = Some(block),
                Vote::Skip { .. } => mine.skip = true,
                Vote::End { .. } => mine.end = true,
                Vote::Finalize { .. } => {}
            }
        }
        let Some(own) = self.host.own(vote.epoch()) else {
            return Vec::new();
        };
        let signature = self.host.sign(&vote_bytes::<K>(&vote));
        self.merge_minters(vote, [(own, signature)]);
        self.spread(vote)
    }

    /// Whether it votes at timeouts: it mints in the session, holds its tip, and its tip is a block, as genesis bears
    /// no time (a root does); with its tip the last block of the session, only once it saw the next epoch begin.
    fn votes_at_timeout(&self) -> bool {
        self.mints()
            && self.tip.height > 0
            && self.linked.contains(&self.tip)
            && (!self.tip_is_last() || self.closing())
    }

    /// What it voted in the round it is in.
    fn mine_in_round(&self) -> Mine {
        self.mine
            .get(&(self.session, self.round))
            .copied()
            .unwrap_or_default()
    }

    /// Whether the round it is in is the round of its session's last block: it entered it having seen the next epoch
    /// begin, or the leader's proposal of it it heard is marked last, the leader having seen the header first.
    fn last_round(&self) -> bool {
        self.after_header
            || self
                .rounds
                .get(&(self.session, self.round))
                .is_some_and(|ids| {
                    ids.iter().any(|id| {
                        self.leader_of(id.epoch, id.round) == Some(id.minter)
                            && self.headers.get(id).is_some_and(|header| header.last)
                    })
                })
    }

    /// When it is next due to act at a timeout, if it would: to skip its round at its timeout; once it saw the next
    /// epoch begin, to end its session and assume it ended, at the timeout of the round of the last block, or one
    /// timeout after its skip of a round entered before the header.
    fn due(&self) -> Option<Duration> {
        let entered = self.entered?;
        let timeout = self.timeout();
        let votes = self.votes_at_timeout();
        let mine = self.mine_in_round();
        if !self.closing() {
            return (votes && !mine.skip).then_some(entered + timeout);
        }
        let last = self.last_round();
        if !last && votes && !mine.skip {
            return Some(entered + timeout);
        }
        let ends = if last {
            entered + timeout
        } else {
            entered + timeout * 2
        };
        ((votes && !mine.end) || self.may_close()).then_some(ends)
    }

    /// Adds `header`, indexed by its round. The leader's proposal of its round on its tip is the first it hears: once
    /// it entered the round, the time since is a sample of its wait.
    fn add_header(&mut self, header: Header) {
        if self.headers.contains_key(&header.id) {
            return;
        }
        if self.heard.is_none() && self.proposed_on_tip(&header) {
            self.heard = Some(header.size);
            if let Some(moved) = self.moved {
                let wall = self.wall();
                self.header_wait
                    .sample(Duration::from_secs_f64((wall - moved).max(0.0)));
            }
        }
        self.headers.insert(header.id, header);
        self.rounds
            .entry((header.id.epoch, header.id.round))
            .or_default()
            .push(header.id);
    }

    /// Whether `header` is the leader's proposal of the round it is in, on its tip.
    fn proposed_on_tip(&self, header: &Header) -> bool {
        header.id.epoch == self.session
            && header.id.round == self.round
            && header.parent == self.tip
            && self.leader_of(header.id.epoch, header.id.round) == Some(header.id.minter)
    }

    /// Takes `tip`, told by `from`: if it is above the node's and not proven to it yet, asks `from` to prove it with
    /// the headers down from it, and otherwise wants it.
    fn told_tip(&mut self, from: P, tip: Id, out: &mut Vec<Out<P, K>>) {
        if tip.height > self.tip.height
            && !self.notarized(tip)
            && !self.asked_headers.contains_key(&tip)
        {
            self.claims.insert(from, tip);
            self.ask_headers(from, tip, out);
            return;
        }
        self.want(from, tip, out);
    }

    /// Whether it has the header of `block` and its notarization, or it is a trivial closing block, which needs none.
    fn notarized(&self, block: Id) -> bool {
        self.headers.contains_key(&block) && self.proven(block)
    }

    /// Whether `block` is notarized, or of round 0: a trivial closing block, taken only as its parent makes it.
    fn proven(&self, block: Id) -> bool {
        block.round == 0 || self.certified(&Vote::Notarize(block))
    }

    /// Whether `block` lists an epoch the node has not seen begin.
    fn ahead(&self, block: Id) -> bool {
        block.epoch > self.epoch.number
    }

    /// Asks `from` for the headers from `top` down to the tip's height.
    fn ask_headers(&mut self, from: P, top: Id, out: &mut Vec<Out<P, K>>) {
        let count = top.height.saturating_sub(self.tip.height).max(1);
        let count = u16::try_from(count).unwrap_or(MAX_HEADERS).min(MAX_HEADERS);
        self.asked_headers
            .insert(top, (from, self.now + REASK_AFTER));
        self.header_asks.entry(from).or_default().push_back(top);
        out.push(Out::To(from, Message::HeadersRequest { from: top, count }));
    }

    /// Asks `from` for the blocks `ids`.
    fn ask_blocks(&mut self, from: P, ids: Vec<Id>, out: &mut Vec<Out<P, K>>) {
        for &id in &ids {
            self.asked_blocks.insert(id, (from, self.now + REASK_AFTER));
        }
        self.block_asks
            .entry(from)
            .or_default()
            .push_back(ids.clone());
        out.push(Out::To(from, Message::BlocksRequest(ids)));
    }

    /// Asks for what it lacks to place `block`, which `from` told of, if it is above the tip or a block of the tip's
    /// chain it lacks: `from` for the headers down to what it holds, or failing that for the blocks, each of a peer
    /// that said it holds it if `from` did not ([`Self::ask_bodies`]). If it holds the whole chain to `block` but no
    /// block of it more than one above the tip is notarized, it asks for the headers again, for their notarizations.
    fn want(&mut self, from: P, block: Id, out: &mut Vec<Out<P, K>>) {
        if block.height <= self.tip.height
            && (self.linked.contains(&block) || !self.on_tip_chain(block))
        {
            return;
        }
        let mut missing = Vec::new();
        let mut at = block;
        while !self.linked.contains(&at) {
            let Some(header) = self.headers.get(&at).copied() else {
                if !self.asked_headers.contains_key(&at) {
                    self.ask_headers(from, at, out);
                }
                break;
            };
            if !self.holds(at) && !self.asked_blocks.contains_key(&at) {
                missing.push(header);
            }
            at = header.parent;
        }
        missing.reverse();
        self.ask_bodies(missing, Some(from), None, out);
        let unproven = self.linked.contains(&block)
            && block.height > self.tip.height + 1
            && !self.proven_above_tip(block);
        if unproven && !self.asked_headers.contains_key(&block) {
            self.ask_headers(from, block, out);
        }
    }

    /// Whether `block`, at or below the tip, is the tip or one of its ancestors, by the headers it has.
    fn on_tip_chain(&self, block: Id) -> bool {
        let mut at = self.tip;
        while at.height > block.height {
            let Some(header) = self.headers.get(&at) else {
                return false;
            };
            at = header.parent;
        }
        at == block
    }

    /// Whether it has the headers of `block` and its ancestors down to blocks it holds.
    fn grounded(&self, block: Id) -> bool {
        let mut at = block;
        while !self.linked.contains(&at) {
            match self.headers.get(&at) {
                Some(header) if at.height > 0 => at = header.parent,
                _ => return false,
            }
        }
        true
    }

    /// Whether a block of the chain from `block` down to the tip is notarized, so that the tip may move to it.
    fn proven_above_tip(&self, block: Id) -> bool {
        let mut at = block;
        while at.height > self.tip.height {
            if self.proven(at) {
                return true;
            }
            let Some(header) = self.headers.get(&at) else {
                return false;
            };
            at = header.parent;
        }
        false
    }

    /// Up to `count` headers of the chain from `top` back, with their notarizations.
    fn headers_back(&self, top: Id, count: u16) -> Vec<Proven<K>> {
        let mut proven = Vec::new();
        let mut at = top;
        while proven.len() < usize::from(count) {
            let Some(&header) = self.headers.get(&at) else {
                break;
            };
            proven.push(Proven {
                header,
                signed: self.notarizers(at),
            });
            at = header.parent;
        }
        proven
    }

    /// Links what it holds whose ancestors it now holds, and validates it, parents first.
    fn link(&mut self) {
        loop {
            let mut linkable: Vec<Id> = self
                .unlinked
                .iter()
                .filter(|id| {
                    self.headers
                        .get(id)
                        .is_some_and(|header| self.linked.contains(&header.parent))
                })
                .copied()
                .collect();
            if linkable.is_empty() {
                return;
            }
            linkable.sort_unstable();
            for id in linkable {
                self.unlinked.remove(&id);
                self.linked.insert(id);
                self.validate(id);
            }
        }
    }

    /// Validates `block`, held with all its ancestors, on its one processor: after what it is validating already and
    /// after its parent, at its rate. A block its host finds invalid, or whose parent is, is never ready; so is one
    /// more than [`MAX_AHEAD`] ahead of its clock, or a closing block no later than the closing block before it.
    fn validate(&mut self, block: Id) {
        if self.ready.contains_key(&block) {
            return;
        }
        let Some(&header) = self.headers.get(&block) else {
            return;
        };
        let Some(&parent) = self.ready.get(&header.parent) else {
            return;
        };
        if let Some(time) = header.time {
            if time > wall_ms(self.wall() + MAX_AHEAD.as_secs_f64()) {
                return;
            }
            if header.last
                && self
                    .closing_time(header.parent)
                    .is_none_or(|closing| closing.is_some_and(|closing| time <= closing))
            {
                return;
            }
        }
        let valid = match self.bodies.get(&block) {
            Some(body) => self.host.validate(&header, body),
            None => false,
        };
        if !valid {
            return;
        }
        let start = self.now.max(self.cpu_free).max(parent);
        let took =
            Duration::try_from_secs_f64(f64::from(header.size) / self.cpu).unwrap_or_default();
        let ready = start + took;
        self.cpu_free = ready;
        self.ready.insert(block, ready);
        if ready > self.now {
            self.validating.insert(ready);
        }
    }

    /// Counts the first to propose or announce each block now notarized first with it, and forgets those of blocks the
    /// tip has passed without them.
    fn credit_announcers(&mut self) {
        let notarized: Vec<Id> = self
            .announced
            .keys()
            .filter(|&&block| self.certified(&Vote::Notarize(block)))
            .copied()
            .collect();
        for block in notarized {
            if let Some(peer) = self.announced.remove(&block) {
                self.firsts.push(peer);
            }
        }
        let tip = self.tip.height;
        self.announced.retain(|block, _| block.height > tip);
    }

    /// The size of the leader's proposal of the round it is in, on its tip, if it has its header: heard before it
    /// entered the round, it is waited for but no sample.
    fn heard_in_round(&self) -> Option<u32> {
        self.rounds
            .get(&(self.session, self.round))
            .into_iter()
            .flatten()
            .filter_map(|id| self.headers.get(id))
            .filter(|header| self.proposed_on_tip(header))
            .map(|header| header.size)
            .min()
    }

    /// Enters the round it is now in: the wait for it starts.
    fn enter_round(&mut self) {
        self.entered = Some(self.now);
        self.first = false;
        self.after_header = self.closing();
        self.moved = Some(self.wall());
        self.heard = self.heard_in_round();
    }

    /// Takes leaving the round it entered in turn as a sample for its timeout: by a notarized block of `size`, the time
    /// since it entered it; by a skip, censored, for the proposal if it heard none, or for the block at the size it
    /// heard of: a silent leader may be lazy or may still lack its tip's body, and the node cannot tell which.
    fn observe(&mut self, block: Option<u32>) {
        let Some(moved) = self.moved else {
            return;
        };
        let wall = self.wall();
        let took = Duration::from_secs_f64((wall - moved).max(0.0));
        match (block, self.heard) {
            (Some(size), _) => self.body_wait.sample(size, took),
            (None, None) => self.header_wait.censored(),
            (None, Some(size)) => self.body_wait.censored(size),
        }
    }

    /// The highest block notarized in its session at or above its round, or in a later session it saw begin, whose
    /// headers it has down to blocks it holds.
    fn notarized_ahead(&self) -> Option<Id> {
        let to = (self.epoch.number, u64::MAX);
        if (self.session, self.round) > to {
            return None;
        }
        self.rounds
            .range((self.session, self.round)..=to)
            .rev()
            .flat_map(|(_, ids)| ids.iter().copied())
            .find(|&id| self.certified(&Vote::Notarize(id)) && self.grounded(id))
    }

    /// The highest round of its session at or above the one it is in with a skip certificate.
    fn skipped_ahead(&self) -> Option<u64> {
        self.skips
            .range((self.session, self.round)..=(self.session, u64::MAX))
            .rev()
            .map(|&(_, round)| round)
            .find(|&round| {
                self.certified(&Vote::Skip {
                    epoch: self.session,
                    round,
                })
            })
    }

    /// Where its session ended, if it did, and whether at its last block: the tip, once the last block of the session,
    /// notarized as the tip is, or the block an end certificate of the session names.
    fn session_end(&self) -> Option<(Id, Ending)> {
        if self.tip_is_last() {
            return Some((self.tip, Ending::Last));
        }
        let from = Vote::End {
            epoch: self.session,
            round: 0,
            at: Id {
                height: 0,
                epoch: 0,
                round: 0,
                minter: 0,
                hash: [0; 32],
            },
        };
        self.ends
            .range(from..)
            .take_while(|vote| vote.epoch() == self.session)
            .find(|vote| self.certified(vote))
            .and_then(|vote| match *vote {
                Vote::End { at, .. } => Some((at, Ending::Certificate)),
                _ => None,
            })
    }

    /// Moves its finalized block up to the block of the highest round it saw finalized and has the notarized header of.
    fn finalize(&mut self) {
        let from = (self.finalized.epoch, self.finalized.round + 1);
        let found = self
            .finalizes
            .range(from..)
            .rev()
            .filter(|&&(epoch, round)| self.certified(&Vote::Finalize { epoch, round }))
            .find_map(|round| {
                self.rounds
                    .get(round)
                    .into_iter()
                    .flatten()
                    .copied()
                    .find(|&id| self.certified(&Vote::Notarize(id)))
            });
        if let Some(block) = found {
            self.finalized = block;
        }
    }

    /// Whether the rounds of its session between its tip's and the one it is in were all skipped by certificate, from
    /// the session's start if its tip is that, so that a block of its round may build on the tip.
    fn skipped_since_tip(&self) -> bool {
        let from = if self.tip.epoch == self.session {
            self.tip.round
        } else if self.start == Some(self.tip)
            || (self.tip.epoch + 1 == self.session && self.ends_session(self.tip))
        {
            0
        } else {
            return false;
        };
        (from + 1..self.round).all(|round| {
            self.certified(&Vote::Skip {
                epoch: self.session,
                round,
            })
        })
    }

    /// The leader's block of its round on its tip, validated, if it may vote for it.
    fn votable(&self) -> Option<Id> {
        if !self.mints() || self.tip_is_last() || self.voted_in_round() || !self.skipped_since_tip()
        {
            return None;
        }
        let leader = self.leader_of(self.session, self.round)?;
        self.rounds
            .get(&(self.session, self.round))?
            .iter()
            .copied()
            .filter(|id| id.minter == leader)
            .filter(|id| {
                self.headers.get(id).is_some_and(|header| {
                    header.parent == self.tip || self.higher_start(header.parent)
                })
            })
            .find(|&id| self.validated(id))
    }

    /// Goes through what it now knows: into the next session once its own ended and it saw the next begin, to the
    /// rounds certificates move it to, voting to finalize the round it was in, for the leader's block, and at its
    /// timeout to skip the round or to end the session; returns the votes to send.
    fn settle(&mut self) -> Vec<Out<P, K>> {
        self.link();
        let mut send = Vec::new();
        loop {
            self.finalize();
            if let Some((at, how)) = self.ended.or_else(|| self.session_end()) {
                if self.session < self.epoch.number {
                    self.enter_latest(at, how);
                    continue;
                }
                self.ended = Some((at, how));
                return send;
            }
            if let Some(block) = self.notarized_ahead() {
                if block.epoch == self.session && block.round == self.round {
                    let size = self.headers.get(&block).map_or(0, |header| header.size);
                    self.observe(Some(size));
                    // It finalizes only what it committed to, and so checked: the block it voted for, not skipped.
                    let committed = self
                        .mine
                        .get(&(self.session, self.round))
                        .is_some_and(|mine| mine.block == Some(block) && !mine.skip && !mine.end);
                    if self.mints() && committed {
                        send.extend(self.vote(Vote::Finalize {
                            epoch: self.session,
                            round: self.round,
                        }));
                    }
                }
                if block.epoch > self.session {
                    self.session = block.epoch;
                    self.start = None;
                }
                self.tip = block;
                self.round = block.round + 1;
                self.enter_round();
                continue;
            }
            if let Some(round) = self.skipped_ahead() {
                if round == self.round {
                    self.observe(None);
                }
                self.round = round + 1;
                self.enter_round();
                continue;
            }
            if let Some(block) = self.votable() {
                let parent = self
                    .headers
                    .get(&block)
                    .map_or(self.tip, |header| header.parent);
                if parent != self.tip {
                    self.tip = parent;
                    self.start = Some(parent);
                }
                send.extend(self.vote(Vote::Notarize(block)));
                continue;
            }
            if self.due().is_some_and(|due| self.now >= due) {
                let (votes, mine, closing) = (
                    self.votes_at_timeout(),
                    self.mine_in_round(),
                    self.closing(),
                );
                if votes && !mine.skip && !(closing && self.last_round()) {
                    send.extend(self.vote(Vote::Skip {
                        epoch: self.session,
                        round: self.round,
                    }));
                    continue;
                }
                if closing && votes && !mine.end {
                    send.extend(self.vote(Vote::End {
                        epoch: self.session,
                        round: self.round,
                        at: self.tip,
                    }));
                    continue;
                }
                if self.may_close()
                    && let Some(at) = self.trivial_end()
                {
                    self.enter_latest(at, Ending::Trivial);
                    continue;
                }
            }
            return send;
        }
    }

    /// Leaves its session, ended at `at` as `how` has it, for the first round of the latest session it saw begin, on
    /// `at`: the sessions between are trivial.
    fn enter_latest(&mut self, at: Id, how: Ending) {
        self.handovers.push(Handover {
            epoch: self.session,
            at,
            how,
            after: self.now.saturating_sub(self.seen_at),
        });
        self.session = self.epoch.number;
        self.round = 1;
        self.start = Some(at);
        self.ended = None;
        if self.grounded(at) {
            self.tip = at;
        }
        self.enter_round();
        self.first = true;
    }

    /// Whether it would end its session, at its timeout, at the trivial closing block on its finalized block: it saw a
    /// later epoch begin and validated its finalized block.
    fn may_close(&self) -> bool {
        self.closing() && self.validated(self.finalized)
    }

    /// Whether `parent`, of a proposal of its round, is a notarized block of an older session higher than its tip, its
    /// tip still a block of an older session: a minter that entered the session on a lower block takes it up.
    fn higher_start(&self, parent: Id) -> bool {
        self.tip.epoch < self.session
            && parent.epoch < self.session
            && parent.height > self.tip.height
            && self.notarized(parent)
    }
}

/// The signers of `who` among `known`, by `epoch`, with their signatures.
fn signed_by<K: Kind>(
    epoch: &Epoch,
    known: &BTreeMap<usize, K::Signature>,
    who: impl IntoIterator<Item = usize>,
) -> Signed<K> {
    let signers = epoch.bits(who);
    let signatures = epoch
        .members(&signers)
        .iter()
        .filter_map(|minter| known.get(minter).cloned())
        .collect();
    Signed {
        signers,
        signatures,
    }
}

/// The round `vote` is of, by epoch.
const fn round_of(vote: &Vote) -> (u64, u64) {
    match *vote {
        Vote::Notarize(block) => (block.epoch, block.round),
        Vote::Skip { epoch, round }
        | Vote::End { epoch, round, .. }
        | Vote::Finalize { epoch, round } => (epoch, round),
    }
}

/// A reading of a clock in whole milliseconds, as a block bears it; none before the epoch of clocks.
fn wall_ms(secs: f64) -> u64 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "clamped to what fits"
    )]
    let ms = (secs * 1000.0).clamp(0.0, u64::MAX as f64) as u64;
    ms
}

/// The oldest request to `peer` in `asks` not answered yet, now answered.
fn next_ask<P: Eq + Hash, T>(asks: &mut HashMap<P, VecDeque<T>>, peer: &P) -> Option<T> {
    let queue = asks.get_mut(peer)?;
    let ask = queue.pop_front();
    if queue.is_empty() {
        asks.remove(peer);
    }
    ask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mempool::Tx;

    const THREE: [(usize, f64); 3] = [(0, 1.0), (1, 1.0), (2, 1.0)];
    const FOUR: [(usize, f64); 4] = [(0, 1.0), (1, 1.0), (2, 1.0), (3, 1.0)];
    /// A peer.
    const PEER: usize = 7;
    /// Another peer.
    const OTHER: usize = 8;
    /// A third peer.
    const THIRD: usize = 10;
    /// [`RULES`]'s timeout.
    const MINUTE: Duration = Duration::from_secs(60);

    type Node = Chain<usize>;

    /// A fixed timeout of the minute the tests of the timeout were written to, on true time, validating in no time.
    const RULES: Local = Local {
        filter: Filter::Fixed(MINUTE),
        clock: Clock::EXACT,
        cpu: f64::INFINITY,
    };

    const fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn epoch(powers: &[(usize, f64)]) -> Arc<Epoch> {
        Arc::new(Epoch {
            number: 1,
            powers: powers.iter().copied().collect(),
            seed: 0,
        })
    }

    /// Epoch 2, of `powers`.
    fn later(powers: &[(usize, f64)]) -> Arc<Epoch> {
        Arc::new(Epoch {
            number: 2,
            powers: powers.iter().copied().collect(),
            seed: 0,
        })
    }

    /// Epoch `number`, of `powers`, with the first seed whose leaders of rounds 1 on are `leaders`.
    fn led(number: u64, powers: &[(usize, f64)], leaders: &[usize]) -> Arc<Epoch> {
        let epoch = (0..1 << 20)
            .map(|seed| Epoch {
                number,
                powers: powers.iter().copied().collect(),
                seed,
            })
            .find(|epoch| {
                (1..)
                    .zip(leaders)
                    .all(|(round, &leader)| epoch.leader(round) == Some(leader))
            })
            .expect("some seed leads so");
        Arc::new(epoch)
    }

    /// The chain of node `own`, in `current`, which knows of `epochs` too, with peers `PEER` and `OTHER`, by `local`.
    fn among_by(own: usize, current: &Arc<Epoch>, epochs: &[&Arc<Epoch>], local: Local) -> Node {
        let history = Arc::new(History::default());
        for &epoch in epochs {
            history.insert(Arc::clone(epoch));
        }
        history.insert(Arc::clone(current));
        let mut chain = Chain::new(own, history, Arc::clone(current), local);
        chain.set_peers([PEER, OTHER]);
        chain
    }

    /// The chain of node `own`, in `current`, which knows of `epochs` too, with peers `PEER` and `OTHER`.
    fn among(own: usize, current: &Arc<Epoch>, epochs: &[&Arc<Epoch>]) -> Node {
        among_by(own, current, epochs, RULES)
    }

    /// The chain of node `own`, which knows of `epoch` alone, with peers `PEER` and `OTHER`.
    fn node(own: usize, epoch: Arc<Epoch>) -> Node {
        let history = Arc::new(History::default());
        history.insert(Arc::clone(&epoch));
        let mut chain = Chain::new(own, history, epoch, RULES);
        chain.set_peers([PEER, OTHER]);
        chain
    }

    /// Block `height` of epoch 1, proposed in round `height`.
    const fn id(height: u64, minter: usize) -> Id {
        Id {
            height,
            epoch: 1,
            round: height,
            minter,
            hash: [0; 32],
        }
    }

    /// Block `height` of `epoch`, proposed in `round`.
    const fn at(height: u64, epoch: u64, round: u64, minter: usize) -> Id {
        Id {
            height,
            epoch,
            round,
            minter,
            hash: [0; 32],
        }
    }

    /// A block of 1000 bytes of epoch 1 at `height`, in round `height`, on the block of `parent` below it, or on genesis
    /// at height 1.
    const fn header(height: u64, minter: usize, parent: usize) -> Header {
        Header {
            id: id(height, minter),
            parent: if height == 1 {
                GENESIS
            } else {
                id(height - 1, parent)
            },
            size: 1000,
            time: Some(0),
            last: false,
            body: [0; 32],
        }
    }

    /// A block of 1000 bytes, `block`, on `parent`.
    const fn on(block: Id, parent: Id) -> Header {
        Header {
            id: block,
            parent,
            size: 1000,
            time: Some(0),
            last: false,
            body: [0; 32],
        }
    }

    /// The trivial closing block of session `epoch` at `height`, on the finalized block below it.
    const fn trivial(height: u64, epoch: u64) -> Id {
        Id {
            height,
            epoch,
            round: 0,
            minter: usize::MAX,
            hash: [0; 32],
        }
    }

    /// The header of the trivial closing block of session `epoch` on `parent`, which bears no time.
    const fn trivial_on(parent: Id, epoch: u64) -> Header {
        Header {
            id: trivial(parent.height + 1, epoch),
            parent,
            size: 0,
            time: None,
            last: true,
            body: [0; 32],
        }
    }

    /// [`header`], the last of its session, at time 1.
    const fn last(height: u64, minter: usize, parent: usize) -> Header {
        Header {
            time: Some(1),
            last: true,
            ..header(height, minter, parent)
        }
    }

    /// The bitmap of `signers` among the minters of [`THREE`], or of [`FOUR`].
    fn bits(signers: &[usize]) -> Vec<u8> {
        epoch(&FOUR).bits(signers.iter().copied())
    }

    /// The votes of `signers` among the minters of [`THREE`], or of [`FOUR`], unsigned as the simulator's are.
    fn signed(signers: &[usize]) -> Signed {
        Signed::unsigned(bits(signers))
    }

    /// Votes of `signers` for `vote`.
    fn votes(vote: Vote, signers: &[usize]) -> Message {
        Message::Votes {
            vote,
            signed: signed(signers),
        }
    }

    /// The certificate of `signers` for `vote`.
    fn certificate(vote: Vote, signers: &[usize]) -> Message {
        Message::Certificate {
            vote,
            signed: signed(signers),
        }
    }

    const fn notarize(block: Id) -> Vote {
        Vote::Notarize(block)
    }

    const fn skip(epoch: u64, round: u64) -> Vote {
        Vote::Skip { epoch, round }
    }

    const fn finalize(epoch: u64, round: u64) -> Vote {
        Vote::Finalize { epoch, round }
    }

    /// Hands `chain` the block of `header` from `PEER` as if it had announced it and answered for it.
    fn hold(chain: &mut Node, header: Header) -> Vec<Out<usize>> {
        let mut out = chain.take(PEER, Message::Announcement(header));
        out.extend(chain.take(PEER, blocks(&[header])));
        out
    }

    /// Hands `chain` the certificate of 2/3 of [`THREE`] notarizing `block`.
    fn notarized(chain: &mut Node, block: Id) -> Vec<Out<usize>> {
        chain.take(PEER, certificate(notarize(block), &[0, 1]))
    }

    /// A block answer of the blocks of `headers`, carrying no notarizations.
    fn blocks(headers: &[Header]) -> Message {
        Message::Blocks(
            headers
                .iter()
                .map(|&header| Block {
                    header,
                    body: header.size,
                    parent: Signed::default(),
                })
                .collect(),
        )
    }

    /// The messages in `out` that are its own, to all its peers.
    fn own(out: &[Out<usize>]) -> Vec<Message> {
        out.iter()
            .filter_map(|out| match out {
                Out::Own(message) => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    /// The votes `out` spreads or certifies, each once, in order.
    fn voted(out: &[Out<usize>]) -> Vec<Vote> {
        let mut voted: Vec<Vote> = Vec::new();
        for out in out {
            if let Out::To(_, Message::Votes { vote, .. })
            | Out::Own(Message::Votes { vote, .. } | Message::Certificate { vote, .. }) = out
                && !voted.contains(vote)
            {
                voted.push(*vote);
            }
        }
        voted
    }

    fn tx(id: u64, size: u32) -> Tx {
        Tx { id, size }
    }

    fn listed(id: u64, size: u32) -> Listed<u64> {
        Listed { id, size }
    }

    #[test]
    fn messages_come_back_as_they_went() {
        for message in [
            Message::BitcoinHeader { epoch: 4 },
            Message::Status {
                tip: id(3, 1),
                held: GENESIS,
                session: 1,
                round: 1,
            },
            Message::Proposal(header(7, 3, 2), ()),
            Message::Announcement(Header {
                time: Some(1_234_567),
                last: true,
                ..header(7, 3, 2)
            }),
            votes(notarize(id(9, 4)), &[0, 2]),
            votes(skip(2, 5), &[1]),
            votes(
                Vote::End {
                    epoch: 2,
                    round: 5,
                    at: id(4, 1),
                },
                &[1],
            ),
            certificate(finalize(3, 6), &[0, 1]),
            Message::Status {
                tip: id(3, 1),
                held: id(2, 1),
                session: 4,
                round: 9,
            },
            Message::CertificatesRequest {
                from: (1, 7),
                to: (2, 3),
            },
            Message::Certificates(vec![
                Certified {
                    vote: skip(1, 7),
                    signed: signed(&[0, 1]),
                },
                Certified {
                    vote: notarize(id(8, 2)),
                    signed: signed(&[1, 2]),
                },
            ]),
            Message::HeadersRequest {
                from: id(5, 2),
                count: 4,
            },
            Message::Headers(vec![
                Proven {
                    header: header(5, 2, 1),
                    signed: signed(&[0, 2]),
                },
                Proven {
                    header: header(4, 1, 1),
                    signed: Signed::default(),
                },
            ]),
            Message::BlocksRequest(vec![id(4, 1), id(5, 2)]),
            Message::Serving(vec![id(4, 1), id(5, 2)]),
            Message::Busy(vec![id(4, 1)]),
            blocks(&[header(4, 1, 1)]),
            Message::Blocks(vec![Block {
                header: header(5, 2, 1),
                body: header(5, 2, 1).size,
                parent: signed(&[1, 2]),
            }]),
            Message::TxAnnouncement(vec![listed(1, 300), listed(u64::MAX, 120)]),
            Message::TxRequest(vec![1, u64::MAX]),
            Message::Transactions(vec![tx(7, 250)]),
            Message::Transactions(vec![]),
        ] {
            assert_eq!(Message::<Sim>::decode(&message.encode()), Some(message));
        }
        assert_eq!(Message::<Sim>::decode(&[VOTES, 9]), None, "no such vote");
        let mut flagged = Message::<Sim>::Announcement(header(7, 3, 2)).encode();
        *flagged.last_mut().expect("a header") = 2;
        assert_eq!(Message::<Sim>::decode(&flagged), None);
        assert_eq!(Message::<Sim>::decode(&[99; 25]), None);
        let mut long = votes(skip(1, 1), &[0]).encode();
        long.push(0);
        assert_eq!(Message::<Sim>::decode(&long), None);
    }

    #[test]
    fn a_block_answer_weighs_its_blocks_and_signed_messages_their_signatures() {
        let answer = blocks(&[
            header(1, 0, usize::MAX),
            Header {
                size: 5,
                ..header(2, 0, 0)
            },
        ])
        .encode();
        assert_eq!(wire_size(&answer), answer.len() + 1005);
        let largest = blocks(&[Header {
            size: MAX_BLOCK,
            ..header(1, 0, usize::MAX)
        }]);
        assert_eq!(wire_size(&largest.encode()), MAX_MESSAGE);
        let carried = Message::Blocks(vec![Block {
            header: header(2, 0, 1),
            body: header(2, 0, 1).size,
            parent: signed(&[0, 1]),
        }])
        .encode();
        assert_eq!(wire_size(&carried), carried.len() - 1 + 1000);
        for signed in [
            Message::Proposal(header(1, 0, usize::MAX), ()),
            votes(skip(1, 1), &[0]),
            certificate(skip(1, 1), &[0, 1]),
        ] {
            let bytes = signed.encode();
            assert_eq!(wire_size(&bytes), bytes.len() + SIGNATURE);
        }
        let headers = Message::Headers(vec![
            Proven {
                header: header(2, 0, 1),
                signed: signed(&[0, 1]),
            },
            Proven {
                header: header(1, 1, 1),
                signed: Signed::default(),
            },
        ])
        .encode();
        assert_eq!(wire_size(&headers), headers.len() + SIGNATURE);
        let request = Message::<Sim>::BlocksRequest(vec![id(1, 0)]).encode();
        assert_eq!(wire_size(&request), request.len());
        let certificates = Message::Certificates(vec![
            Certified {
                vote: skip(1, 1),
                signed: signed(&[0, 1]),
            },
            Certified {
                vote: skip(1, 2),
                signed: signed(&[0, 1]),
            },
        ])
        .encode();
        assert_eq!(wire_size(&certificates), certificates.len() + 2 * SIGNATURE);
        let bitcoin = Message::<Sim>::BitcoinHeader { epoch: 2 }.encode();
        assert_eq!(wire_size(&bitcoin), 1 + 80);
    }

    #[test]
    fn a_transactions_answer_weighs_its_transactions_and_an_announcement_its_bytes() {
        let answer = Message::<Sim>::Transactions(vec![tx(1, 300), tx(2, 120)]).encode();
        assert_eq!(wire_size(&answer), 1 + 2 + 300 + 120);
        let announcement = Message::<Sim>::TxAnnouncement(vec![listed(1, 300)]).encode();
        assert_eq!(wire_size(&announcement), announcement.len());
        assert_eq!(announcement.len(), 1 + 2 + 12);
    }

    #[test]
    fn transactions_are_announced_on_the_control_channel_and_pulled_on_bulk() {
        assert_eq!(Message::<Sim>::TxAnnouncement(vec![]).channel(), CHANNEL);
        assert_eq!(Message::<Sim>::TxRequest(vec![]).channel(), BULK);
        assert_eq!(Message::<Sim>::Transactions(vec![]).channel(), BULK);
    }

    #[test]
    fn proposals_votes_certificates_statuses_and_announcements_go_on_the_control_channel_and_the_rest_on_bulk()
     {
        for control in [
            Message::Status {
                tip: GENESIS,
                held: GENESIS,
                session: 1,
                round: 1,
            },
            Message::Proposal(header(1, 0, 0), ()),
            Message::Announcement(header(1, 0, 0)),
            votes(skip(1, 1), &[0]),
            certificate(skip(1, 1), &[0, 1]),
            Message::BitcoinHeader { epoch: 2 },
            Message::Serving(vec![]),
            Message::Busy(vec![]),
        ] {
            assert_eq!(control.channel(), CHANNEL, "{control:?}");
        }
        assert_eq!(blocks(&[]).channel(), BULK);
        assert_eq!(Message::<Sim>::Headers(vec![]).channel(), BULK);
    }

    #[test]
    fn a_bitmap_names_minters_by_their_order_in_the_epoch() {
        let epoch = Epoch {
            number: 1,
            powers: [(3, 1.0), (5, 2.0), (9, 1.0)].into_iter().collect(),
            seed: 0,
        };
        assert_eq!(epoch.bits([9, 3, 4]), [0b101]);
        assert_eq!(epoch.members(&[0b101]), [3, 9]);
        assert_eq!(epoch.members(&[]), Vec::<usize>::new());
        assert!((epoch.share(&[5, 9]) - 0.75).abs() < 1e-9);
        let nine = Epoch {
            number: 1,
            powers: (0..9).map(|minter| (minter, 1.0)).collect(),
            seed: 0,
        };
        assert_eq!(nine.bits([8]), [0, 1]);
    }

    #[test]
    fn leaders_are_drawn_by_power_from_the_seed_and_the_round_alone() {
        let epoch = Epoch {
            number: 1,
            powers: [(0, 1.0), (1, 1.0), (2, 2.0)].into_iter().collect(),
            seed: 7,
        };
        let leaders: Vec<usize> = (1..=10_000)
            .map(|round| epoch.leader(round).expect("someone mints"))
            .collect();
        let share = |minter| {
            let led = leaders.iter().filter(|&&leader| leader == minter).count();
            #[expect(clippy::cast_precision_loss, reason = "small counts")]
            let share = led as f64 / leaders.len() as f64;
            share
        };
        assert!((share(0) - 0.25).abs() < 0.02);
        assert!((share(2) - 0.5).abs() < 0.02);
        assert_eq!(epoch.leader(42), Some(leaders[41]));
        let other = Epoch {
            seed: 8,
            ..epoch.clone()
        };
        assert!((1..=100).any(|round| other.leader(round) != epoch.leader(round)));
        assert_eq!(Epoch::default().leader(1), None);
    }

    // Proposal.

    #[test]
    fn a_lone_minter_notarizes_and_finalizes_its_own_blocks() {
        let mut chain = node(0, epoch(&[(0, 1.0)]));
        let first = header(1, 0, usize::MAX);
        assert_eq!(
            chain.mint(1000),
            Ok(vec![
                Out::Own(Message::Proposal(first, ())),
                Out::Own(Message::Announcement(first)),
                Out::Own(Message::Certificate {
                    vote: notarize(first.id),
                    signed: Signed::unsigned(vec![1]),
                }),
                Out::Own(Message::Certificate {
                    vote: finalize(1, 1),
                    signed: Signed::unsigned(vec![1]),
                }),
            ])
        );
        assert_eq!(chain.tip(), id(1, 0));
        assert_eq!(chain.finalized(), id(1, 0));
        assert_eq!(chain.position(), (1, 2));
        chain.mint(1000).expect("mints");
        assert_eq!(chain.tip(), id(2, 0));
    }

    #[test]
    fn the_blocks_of_a_chain_are_listed_down_from_its_top_above_a_height() {
        let mut chain = node(0, epoch(&[(0, 1.0)]));
        for _ in 0..3 {
            chain.mint(1000).expect("mints");
        }
        assert_eq!(chain.down(id(3, 0), 1), [id(3, 0), id(2, 0)]);
        assert_eq!(chain.down(id(3, 0), 3), []);
        assert_eq!(chain.down(id(9, 0), 0), []);
    }

    #[test]
    fn only_the_leader_of_the_round_proposes() {
        let leading = led(1, &THREE, &[0]);
        let mut follower = node(1, Arc::clone(&leading));
        assert_eq!(follower.mint(1000), Err(Refusal::NotLeader));
        let mut leader = node(0, leading);
        assert!(leader.mint(1000).is_ok());
        let mut outsider = node(9, epoch(&THREE));
        assert_eq!(outsider.mint(1000), Err(Refusal::NotMinter));
    }

    #[test]
    fn a_leader_proposes_again_only_once_its_block_is_notarized() {
        let mut chain = node(0, led(1, &THREE, &[0, 0]));
        chain.mint(1000).expect("mints");
        assert_eq!(chain.mint(1000), Err(Refusal::Voted { round: 1 }));
        chain.take(PEER, votes(notarize(id(1, 0)), &[1]));
        assert_eq!(chain.tip(), id(1, 0));
        assert_eq!(
            chain.mint(1000).expect("mints")[0],
            Out::Own(Message::Proposal(header(2, 0, 0), ()))
        );
    }

    #[test]
    fn power_not_heads_notarizes_a_block() {
        let mut chain = node(0, led(1, &[(0, 1.0), (1, 1.0), (2, 5.0)], &[0]));
        chain.mint(1000).expect("mints");
        chain.take(PEER, votes(notarize(id(1, 0)), &[1]));
        assert_eq!(chain.tip(), GENESIS);
        chain.take(PEER, votes(notarize(id(1, 0)), &[2]));
        assert_eq!(chain.tip(), id(1, 0));
    }

    #[test]
    fn the_proposal_of_the_leader_of_its_round_is_passed_on_at_once_and_another_dropped() {
        let mut chain = node(5, led(1, &THREE, &[0]));
        let proposal = Message::Proposal(header(1, 0, usize::MAX), ());
        assert_eq!(
            chain.take(PEER, proposal.clone()),
            [Out::PassOn {
                message: proposal.clone(),
                from: PEER
            }]
        );
        assert_eq!(chain.take(OTHER, proposal), []);
        assert_eq!(
            chain.take(PEER, Message::Proposal(header(1, 1, usize::MAX), ())),
            []
        );
    }

    #[test]
    fn the_serial_number_counts_blocks_not_rounds() {
        let mut chain = node(0, led(1, &THREE, &[1, 0]));
        chain.take(PEER, certificate(skip(1, 1), &[1, 2]));
        assert_eq!(chain.position(), (1, 2));
        assert_eq!(chain.tip(), GENESIS);
        assert_eq!(
            chain.mint(1000).expect("leads round 2")[0],
            Out::Own(Message::Proposal(on(at(1, 1, 2, 0), GENESIS), ()))
        );
    }

    #[test]
    fn a_minted_block_bears_the_time_of_its_minter_in_milliseconds() {
        let mut chain = node(0, led(1, &THREE, &[0]));
        chain.tick(Duration::from_micros(1_234_567));
        let out = chain.mint(1000).expect("mints");
        let Out::Own(Message::Proposal(header, ())) = &out[0] else {
            panic!("proposes first: {out:?}");
        };
        assert_eq!(header.time, Some(1234));
    }

    #[test]
    fn a_minted_block_bears_the_wall_clock_of_its_minter() {
        let late = Clock {
            shift_secs: -0.25,
            jitter_secs: 0.0,
        };
        let leading = led(1, &THREE, &[0]);
        let mut chain = among_by(
            0,
            &leading,
            &[],
            Local {
                clock: late,
                ..RULES
            },
        );
        chain.tick(Duration::from_micros(1_234_567));
        let out = chain.mint(1000).expect("mints");
        let Out::Own(Message::Proposal(header, ())) = &out[0] else {
            panic!("proposes first: {out:?}");
        };
        assert_eq!(header.time, Some(984));
    }

    // Validation.

    #[test]
    fn a_block_more_than_ten_minutes_ahead_of_the_clock_is_invalid() {
        for (time, valid) in [(600_000, true), (600_001, false)] {
            let mut chain = node(5, epoch(&THREE));
            hold(
                &mut chain,
                Header {
                    time: Some(time),
                    ..header(1, 0, usize::MAX)
                },
            );
            assert_eq!(chain.validated(id(1, 0)), valid, "at {time} ms");
        }
    }

    #[test]
    fn a_block_bearing_no_time_is_not_taken_but_a_trivial_one() {
        let mut chain = node(5, epoch(&THREE));
        let block = Header {
            time: None,
            ..header(1, 0, usize::MAX)
        };
        assert_eq!(chain.take(PEER, Message::Announcement(block)), []);
        hold(&mut chain, block);
        assert!(!chain.validated(block.id));
    }

    #[test]
    fn a_closing_block_no_later_than_the_last_closing_block_is_invalid() {
        for (time, valid) in [(9001, true), (9000, false)] {
            let mut chain = node(5, epoch(&THREE));
            hold(
                &mut chain,
                Header {
                    time: Some(9000),
                    ..last(1, 0, usize::MAX)
                },
            );
            hold(
                &mut chain,
                Header {
                    time: Some(time),
                    ..last(2, 0, 0)
                },
            );
            assert!(chain.validated(id(1, 0)));
            assert_eq!(chain.validated(id(2, 0)), valid, "at {time} ms");
        }
    }

    #[test]
    fn a_closing_block_counts_from_no_ordinary_block_nor_genesis() {
        let mut chain = node(5, epoch(&THREE));
        hold(
            &mut chain,
            Header {
                time: Some(9000),
                ..header(1, 0, usize::MAX)
            },
        );
        hold(
            &mut chain,
            Header {
                time: Some(0),
                ..last(2, 0, 0)
            },
        );
        assert!(chain.validated(id(2, 0)));
    }

    /// A root that is a trivial closing block bears no time: a closing block on it counts from the last closing
    /// block below that bears one, which the root gives.
    #[test]
    fn a_closing_block_counts_past_trivial_ones_from_the_last_that_bears_a_time() {
        for (time, valid) in [(7001, true), (7000, false)] {
            let root = Root {
                header: trivial_on(at(4, 3, 1, 1), 3),
                closing_time: Some(7000),
            };
            let mut chain = rooted(1, led(4, &THREE, &[0]), root);
            let block = Header {
                time: Some(time),
                last: true,
                ..on(at(6, 4, 1, 0), root.header.id)
            };
            hold(&mut chain, block);
            assert_eq!(chain.validated(block.id), valid, "at {time} ms");
        }
    }

    #[test]
    fn an_announced_block_is_pulled_from_its_announcer_and_voted_for_once_held_and_validated() {
        let mut chain = node(1, led(1, &THREE, &[0]));
        let block = header(1, 0, usize::MAX);
        assert_eq!(
            chain.take(PEER, Message::Announcement(block)),
            [Out::To(PEER, Message::BlocksRequest(vec![block.id]))]
        );
        assert_eq!(
            chain.take(PEER, blocks(&[block])),
            [
                Out::PassOn {
                    message: Message::Announcement(block),
                    from: PEER
                },
                Out::To(PEER, votes(notarize(block.id), &[1])),
                Out::To(OTHER, votes(notarize(block.id), &[1])),
            ]
        );
    }

    /// A node validating a thousand bytes a second.
    fn slow(own: usize, epoch: &Arc<Epoch>) -> Node {
        among_by(
            own,
            epoch,
            &[],
            Local {
                cpu: 1000.0,
                ..RULES
            },
        )
    }

    #[test]
    fn a_minter_votes_for_a_block_only_once_it_validated_it() {
        let mut chain = slow(1, &led(1, &THREE, &[0]));
        chain.tick(Duration::ZERO);
        assert_eq!(voted(&hold(&mut chain, header(1, 0, usize::MAX))), []);
        assert_eq!(chain.next_due(), Some(secs(1)));
        assert_eq!(
            voted(&chain.tick(secs(1))),
            [notarize(id(1, 0))],
            "a thousand bytes take it a second"
        );
    }

    #[test]
    fn a_node_validates_one_block_after_another_its_parent_first() {
        let mut chain = slow(5, &epoch(&THREE));
        chain.tick(Duration::ZERO);
        hold(&mut chain, header(2, 1, 0));
        assert_eq!(chain.next_due(), Some(REASK_AFTER), "it lacks the parent");
        hold(&mut chain, header(1, 0, usize::MAX));
        assert_eq!(chain.next_due(), Some(secs(1)));
        chain.tick(secs(1));
        assert_eq!(chain.next_due(), Some(secs(2)));
        chain.tick(secs(2));
        assert_eq!(chain.next_due(), None);
    }

    #[test]
    fn a_leader_proposes_on_its_tip_only_once_it_validated_it() {
        let mut chain = slow(1, &led(1, &THREE, &[0, 1]));
        chain.tick(Duration::ZERO);
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        assert_eq!(chain.mint(1000), Err(Refusal::Unheld { block: id(1, 0) }));
        let out = chain.tick(secs(1));
        let minted = Header {
            time: Some(1000),
            ..header(2, 1, 0)
        };
        assert_eq!(own(&out)[0], Message::Proposal(minted, ()), "at its clock");
    }

    #[test]
    fn a_minter_votes_only_for_the_block_of_the_leader_of_its_round_on_its_tip() {
        let mut chain = node(1, led(1, &THREE, &[0]));
        assert_eq!(voted(&hold(&mut chain, header(1, 2, usize::MAX))), []);
        assert_eq!(
            voted(&hold(&mut chain, header(1, 0, usize::MAX))),
            [notarize(id(1, 0))]
        );
    }

    // Notarization: votes and certificates.

    /// Node 9, outside [`FOUR`], with peers `PEER`, `OTHER` and `THIRD`.
    fn gossip() -> Node {
        let mut chain = node(9, epoch(&FOUR));
        chain.set_peers([PEER, OTHER, THIRD]);
        chain
    }

    #[test]
    fn votes_spread_at_once_as_the_signers_each_peer_has_not_heard() {
        let mut chain = gossip();
        assert_eq!(
            chain.take(PEER, votes(skip(1, 1), &[0])),
            [
                Out::To(OTHER, votes(skip(1, 1), &[0])),
                Out::To(THIRD, votes(skip(1, 1), &[0])),
            ]
        );
        assert_eq!(
            chain.take(OTHER, votes(skip(1, 1), &[0, 1])),
            [
                Out::To(PEER, votes(skip(1, 1), &[1])),
                Out::To(THIRD, votes(skip(1, 1), &[1])),
            ]
        );
        assert_eq!(chain.take(THIRD, votes(skip(1, 1), &[1])), []);
        assert_eq!(chain.take_firsts(), [PEER, OTHER]);
    }

    #[test]
    fn two_thirds_make_a_certificate_flooded_once_and_its_votes_spread_no_further() {
        let mut chain = gossip();
        chain.take(PEER, votes(skip(1, 1), &[0, 1]));
        assert_eq!(
            chain.take(THIRD, votes(skip(1, 1), &[2])),
            [Out::Own(certificate(skip(1, 1), &[0, 1, 2]))]
        );
        assert_eq!(chain.take(PEER, votes(skip(1, 1), &[3])), []);
        assert_eq!(chain.take(OTHER, certificate(skip(1, 1), &[0, 1, 2])), []);
    }

    #[test]
    fn a_certificate_is_passed_on_once_unless_short_of_two_thirds() {
        let mut chain = gossip();
        assert_eq!(
            chain.take(PEER, certificate(skip(1, 1), &[0, 1, 2])),
            [Out::PassOn {
                message: certificate(skip(1, 1), &[0, 1, 2]),
                from: PEER
            }]
        );
        assert_eq!(chain.take(OTHER, certificate(skip(1, 1), &[0, 1, 2])), []);
        assert_eq!(chain.take(PEER, certificate(skip(1, 2), &[0])), []);
    }

    #[test]
    fn votes_for_a_block_it_has_no_header_of_make_the_node_ask_for_the_headers_and_certificates_and_move_no_tip()
     {
        let mut chain = node(5, epoch(&THREE));
        assert_eq!(
            chain.take(PEER, votes(notarize(id(5, 0)), &[0])),
            [
                Out::To(OTHER, votes(notarize(id(5, 0)), &[0])),
                Out::To(
                    PEER,
                    Message::HeadersRequest {
                        from: id(5, 0),
                        count: 5
                    }
                ),
                Out::To(
                    PEER,
                    Message::CertificatesRequest {
                        from: (1, 1),
                        to: (1, 5)
                    }
                ),
            ]
        );
        chain.take(OTHER, votes(notarize(id(5, 0)), &[2]));
        assert_eq!(chain.tip(), GENESIS);
    }

    #[test]
    fn the_peer_that_brings_new_votes_first_was_first() {
        let mut chain = node(5, epoch(&THREE));
        chain.take(PEER, votes(skip(1, 1), &[0]));
        assert_eq!(chain.take_firsts(), [PEER]);
        chain.take(OTHER, votes(skip(1, 1), &[0]));
        assert_eq!(chain.take_firsts(), [], "no news");
    }

    #[test]
    fn the_first_to_propose_a_block_was_first_once_it_is_notarized() {
        let mut chain = node(5, led(1, &THREE, &[0]));
        let proposal = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Proposal(proposal, ()));
        chain.take(OTHER, Message::Proposal(proposal, ()));
        assert_eq!(chain.take_firsts(), []);
        chain.take(OTHER, votes(notarize(proposal.id), &[0]));
        assert_eq!(chain.take_firsts(), [OTHER]);
        chain.take(OTHER, votes(notarize(proposal.id), &[1]));
        assert_eq!(chain.take_firsts(), [OTHER, PEER]);
    }

    #[test]
    fn a_notarized_block_moves_the_node_to_the_next_round_and_its_tip_to_it() {
        let mut chain = node(5, epoch(&THREE));
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        assert_eq!(chain.tip(), id(1, 0));
        assert_eq!(chain.position(), (1, 2));
    }

    #[test]
    fn a_skip_certificate_moves_the_node_to_the_next_round_and_adds_no_block() {
        let mut chain = node(5, epoch(&THREE));
        chain.take(PEER, certificate(skip(1, 1), &[0, 1]));
        assert_eq!(chain.position(), (1, 2));
        assert_eq!(chain.tip(), GENESIS);
    }

    #[test]
    fn a_notarized_block_of_a_later_round_moves_the_node_there_at_once() {
        let mut chain = node(5, epoch(&THREE));
        let block = on(at(1, 1, 3, 2), GENESIS);
        hold(&mut chain, block);
        notarized(&mut chain, block.id);
        assert_eq!(chain.position(), (1, 4));
        assert_eq!(chain.tip(), block.id);
    }

    /// The leader of round 2 proposes on genesis, round 1 having gone without a block: a minter votes for it only
    /// once round 1 is skipped by certificate.
    #[test]
    fn a_minter_votes_for_a_block_over_rounds_only_once_they_are_skipped_by_certificate() {
        let mut chain = node(1, led(1, &THREE, &[2, 0]));
        let block = on(at(1, 1, 2, 0), GENESIS);
        assert_eq!(voted(&hold(&mut chain, block)), []);
        assert_eq!(
            voted(&chain.take(OTHER, certificate(skip(1, 1), &[0, 2]))),
            [notarize(block.id)]
        );
    }

    /// Node 2 in round 2 of epoch 1, whose leaders are 0 and 1, on (1, 0) notarized at second 0.
    fn in_round_two() -> Node {
        let mut chain = node(2, led(1, &THREE, &[0, 1]));
        chain.tick(Duration::ZERO);
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        assert_eq!(chain.position(), (1, 2));
        chain
    }

    #[test]
    fn a_minter_votes_to_skip_its_round_at_its_timeout_even_after_a_block_vote() {
        let mut chain = in_round_two();
        assert_eq!(
            voted(&hold(&mut chain, header(2, 1, 0))),
            [notarize(id(2, 1))]
        );
        assert_eq!(chain.next_due(), Some(MINUTE));
        assert_eq!(chain.tick(secs(59)), []);
        assert_eq!(voted(&chain.tick(MINUTE)), [skip(1, 2)]);
        assert_eq!(chain.next_due(), None, "voted to skip once");
        assert_eq!(chain.mint(1000), Err(Refusal::NotLeader));
    }

    #[test]
    fn a_minter_times_out_only_once_its_tip_is_a_block() {
        let mut chain = node(2, led(1, &THREE, &[0, 1]));
        chain.tick(Duration::ZERO);
        assert_eq!(chain.next_due(), None);
        assert_eq!(chain.tick(secs(3600)), []);
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        assert_eq!(chain.next_due(), Some(secs(3600) + MINUTE));
    }

    #[test]
    fn a_minter_does_not_time_out_on_a_tip_it_lacks_or_outside_the_epoch() {
        let mut lacking = node(2, epoch(&THREE));
        lacking.take(PEER, Message::Announcement(header(1, 0, usize::MAX)));
        notarized(&mut lacking, id(1, 0));
        assert_eq!(lacking.tip(), id(1, 0));
        assert_eq!(lacking.tick(secs(3600)), []);
        // Due only to wait again for the block it asked for, PEER the only one that said it holds it.
        assert_eq!(lacking.next_due(), Some(secs(3600) + REASK_AFTER));
        let mut outsider = node(5, epoch(&THREE));
        hold(&mut outsider, header(1, 0, usize::MAX));
        notarized(&mut outsider, id(1, 0));
        assert_eq!(outsider.tick(secs(3600)), []);
        assert_eq!(outsider.next_due(), None);
    }

    #[test]
    fn a_silent_leader_leaves_its_round_to_a_skip_and_the_next_to_its_leader() {
        let leading = led(1, &THREE, &[0, 1, 2]);
        let mut next = node(2, Arc::clone(&leading));
        let mut other = node(1, leading);
        for chain in [&mut next, &mut other] {
            chain.tick(Duration::ZERO);
            hold(chain, header(1, 0, usize::MAX));
            notarized(chain, id(1, 0));
            chain.take(PEER, certificate(skip(1, 2), &[0, 1]));
            assert_eq!(chain.position(), (1, 3));
        }
        assert_eq!(other.mint(1000), Err(Refusal::NotLeader));
        assert_eq!(
            next.mint(1000).expect("leads round 3")[0],
            Out::Own(Message::Proposal(on(at(2, 1, 3, 2), id(1, 0)), ()))
        );
    }

    // Finalization.

    #[test]
    fn a_minter_that_saw_its_round_notarized_without_voting_to_skip_it_votes_to_finalize_it() {
        let mut chain = node(2, led(1, &THREE, &[0]));
        hold(&mut chain, header(1, 0, usize::MAX));
        assert!(voted(&notarized(&mut chain, id(1, 0))).contains(&finalize(1, 1)));
    }

    #[test]
    fn a_minter_finalizes_only_the_block_it_voted_for() {
        let mut chain = node(2, led(1, &THREE, &[0]));
        chain.take(PEER, Message::Announcement(header(1, 0, usize::MAX)));
        assert!(!voted(&notarized(&mut chain, id(1, 0))).contains(&finalize(1, 1)));
    }

    #[test]
    fn a_minter_that_voted_to_skip_its_round_does_not_finalize_it() {
        let mut chain = in_round_two();
        hold(&mut chain, header(2, 1, 0));
        chain.tick(MINUTE);
        assert!(!voted(&notarized(&mut chain, id(2, 1))).contains(&finalize(1, 2)));
        assert_eq!(chain.position(), (1, 3));
    }

    #[test]
    fn two_thirds_finalizing_a_round_finalize_its_block_and_all_below() {
        let mut chain = node(5, epoch(&THREE));
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        hold(&mut chain, header(2, 1, 0));
        notarized(&mut chain, id(2, 1));
        assert_eq!(chain.finalized(), GENESIS);
        chain.take(PEER, certificate(finalize(1, 2), &[0, 1]));
        assert_eq!(chain.finalized(), id(2, 1));
    }

    // Sync and transport.

    #[test]
    fn a_node_serves_a_block_with_the_notarization_of_its_parent() {
        let mut chain = node(0, led(1, &THREE, &[2, 1]));
        hold(&mut chain, header(1, 2, usize::MAX));
        chain.take(PEER, certificate(notarize(id(1, 2)), &[1, 2]));
        hold(&mut chain, header(2, 1, 2));
        assert_eq!(
            chain.take(OTHER, Message::BlocksRequest(vec![id(2, 1), id(1, 2)])),
            [
                Out::To(OTHER, Message::Serving(vec![id(2, 1), id(1, 2)])),
                Out::To(
                    OTHER,
                    Message::Blocks(vec![
                        Block {
                            header: header(2, 1, 2),
                            body: header(2, 1, 2).size,
                            parent: signed(&[0, 1, 2]),
                        },
                        Block {
                            header: header(1, 2, usize::MAX),
                            body: header(1, 2, usize::MAX).size,
                            parent: Signed::default(),
                        },
                    ])
                ),
            ]
        );
    }

    #[test]
    fn a_block_brings_the_notarization_of_its_parent() {
        let mut chain = node(5, epoch(&THREE));
        hold(&mut chain, header(1, 2, usize::MAX));
        let child = header(2, 1, 2);
        chain.take(PEER, Message::Announcement(child));
        chain.take(
            PEER,
            Message::Blocks(vec![Block {
                header: child,
                body: child.size,
                parent: signed(&[1, 2]),
            }]),
        );
        assert_eq!(chain.tip(), id(1, 2));
    }

    /// A chain of node 5 that holds the block (1, 0), as PEER brought it.
    fn holding() -> (Node, Header) {
        let mut chain = node(5, epoch(&THREE));
        let block = header(1, 0, usize::MAX);
        hold(&mut chain, block);
        (chain, block)
    }

    #[test]
    fn a_node_serves_one_peer_at_a_time_and_refuses_the_others_until_its_pipe_is_free() {
        let (mut chain, block) = holding();
        assert_eq!(
            chain.take(OTHER, Message::BlocksRequest(vec![block.id])),
            [
                Out::To(OTHER, Message::Serving(vec![block.id])),
                Out::To(OTHER, blocks(&[block])),
            ]
        );
        // Until the transport tells when the answer leaves, the node is uploading.
        assert_eq!(
            chain.take(PEER, Message::BlocksRequest(vec![block.id])),
            [Out::To(PEER, Message::Busy(vec![block.id]))]
        );
        chain.uploading(secs(5));
        chain.tick(secs(4));
        assert_eq!(
            chain.take(PEER, Message::BlocksRequest(vec![block.id])),
            [Out::To(PEER, Message::Busy(vec![block.id]))]
        );
        chain.tick(secs(5));
        assert_eq!(
            chain.take(PEER, Message::BlocksRequest(vec![block.id])),
            [
                Out::To(PEER, Message::Serving(vec![block.id])),
                Out::To(PEER, blocks(&[block])),
            ]
        );
    }

    #[test]
    fn a_node_uploading_still_answers_for_headers_and_for_blocks_it_lacks() {
        let (mut chain, block) = holding();
        chain.take(OTHER, Message::BlocksRequest(vec![block.id]));
        assert_eq!(
            chain.take(PEER, Message::BlocksRequest(vec![id(2, 0)])),
            [Out::To(PEER, blocks(&[]))]
        );
        assert!(matches!(
            chain
                .take(
                    PEER,
                    Message::HeadersRequest {
                        from: block.id,
                        count: 1
                    }
                )
                .as_slice(),
            [Out::To(PEER, Message::Headers(_))]
        ));
    }

    #[test]
    fn a_refused_block_is_asked_at_once_of_another_that_announced_it_and_the_refusal_is_a_fault() {
        let mut chain = node(5, epoch(&THREE));
        let block = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(block));
        chain.take(OTHER, Message::Announcement(block));
        assert_eq!(
            chain.take(PEER, Message::Busy(vec![block.id])),
            [Out::To(OTHER, Message::BlocksRequest(vec![block.id]))]
        );
        assert_eq!(chain.take_faults(), [(PEER, Fault::Busy)]);
        // The refusal answered the request: a later answer of PEER answers nothing asked.
        assert_eq!(
            chain.take(OTHER, blocks(&[block])),
            [Out::PassOn {
                message: Message::Announcement(block),
                from: OTHER
            }]
        );
        assert_eq!(chain.take_faults(), []);
    }

    #[test]
    fn a_block_refused_by_the_only_peer_that_announced_it_is_asked_of_it_again_a_little_later() {
        let mut chain = node(5, epoch(&THREE));
        chain.tick(secs(3));
        let block = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(block));
        assert_eq!(chain.take(PEER, Message::Busy(vec![block.id])), []);
        assert_eq!(chain.next_due(), Some(secs(3) + RETRY_BUSY));
        assert_eq!(
            chain.tick(secs(3) + RETRY_BUSY),
            [Out::To(PEER, Message::BlocksRequest(vec![block.id]))]
        );
        assert_eq!(chain.next_due(), Some(secs(3) + RETRY_BUSY + REASK_AFTER));
    }

    #[test]
    fn a_block_a_peer_said_it_is_sending_is_waited_for_longer_before_asking_another() {
        let mut chain = node(5, epoch(&THREE));
        chain.tick(secs(3));
        let block = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(block));
        chain.take(OTHER, Message::Announcement(block));
        chain.tick(secs(4));
        assert_eq!(chain.take(PEER, Message::Serving(vec![block.id])), []);
        assert_eq!(chain.next_due(), Some(secs(4) + COMING_FOR));
        assert_eq!(chain.tick(secs(3) + REASK_AFTER), []);
        assert_eq!(
            chain.tick(secs(4) + COMING_FOR),
            [Out::To(OTHER, Message::BlocksRequest(vec![block.id]))]
        );
    }

    #[test]
    fn a_word_of_sending_from_a_peer_not_asked_changes_nothing() {
        let mut chain = node(5, epoch(&THREE));
        let block = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(block));
        chain.take(OTHER, Message::Serving(vec![block.id]));
        assert_eq!(chain.next_due(), Some(REASK_AFTER));
    }

    #[test]
    fn a_block_is_asked_of_one_peer_until_it_answers() {
        let mut chain = node(5, epoch(&THREE));
        let block = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(block));
        assert_eq!(chain.take(OTHER, Message::Announcement(block)), []);
        assert_eq!(chain.take(OTHER, Message::Announcement(block)), []);
    }

    #[test]
    fn what_was_asked_of_a_peer_gone_is_asked_of_another() {
        let mut chain = node(5, epoch(&THREE));
        let block = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(block));
        assert_eq!(chain.forget_gone(|&peer| peer != PEER), []);
        assert_eq!(
            chain.take(OTHER, Message::Announcement(block)),
            [Out::To(OTHER, Message::BlocksRequest(vec![block.id]))]
        );
    }

    #[test]
    fn what_was_asked_of_a_peer_gone_is_asked_at_once_of_another_that_announced_it() {
        let mut chain = node(5, epoch(&THREE));
        let block = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(block));
        chain.take(OTHER, Message::Announcement(block));
        assert_eq!(
            chain.forget_gone(|&peer| peer != PEER),
            [Out::To(OTHER, Message::BlocksRequest(vec![block.id]))]
        );
    }

    #[test]
    fn a_block_asked_of_a_peer_that_does_not_answer_in_time_is_asked_of_another_that_announced_it()
    {
        let mut chain = node(5, epoch(&THREE));
        let asked = secs(3);
        chain.tick(asked);
        let block = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(block));
        chain.take(OTHER, Message::Announcement(block));
        assert_eq!(chain.next_due(), Some(asked + REASK_AFTER));
        assert_eq!(
            chain.tick(asked + REASK_AFTER.saturating_sub(Duration::from_millis(1))),
            []
        );
        assert_eq!(
            chain.tick(asked + REASK_AFTER),
            [Out::To(OTHER, Message::BlocksRequest(vec![block.id]))]
        );
        assert_eq!(chain.next_due(), Some(asked + 2 * REASK_AFTER));
    }

    #[test]
    fn a_block_asked_of_the_only_peer_that_announced_it_is_waited_for_again_when_it_does_not_answer_in_time()
     {
        let mut chain = node(5, epoch(&THREE));
        let block = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(block));
        assert_eq!(chain.tick(REASK_AFTER), []);
        assert_eq!(chain.next_due(), Some(2 * REASK_AFTER));
        assert_eq!(
            chain.take(PEER, blocks(&[block])),
            [Out::PassOn {
                message: Message::Announcement(block),
                from: PEER
            }]
        );
        assert_eq!(chain.next_due(), None);
    }

    #[test]
    fn a_node_serves_only_the_blocks_it_holds() {
        let mut chain = node(5, epoch(&THREE));
        chain.take(PEER, Message::Announcement(header(1, 0, usize::MAX)));
        assert_eq!(
            chain.take(OTHER, Message::BlocksRequest(vec![id(1, 0)])),
            [Out::To(OTHER, blocks(&[]))]
        );
    }

    #[test]
    fn what_a_node_has_had_it_does_not_pass_on() {
        let mut chain = node(5, epoch(&THREE));
        hold(&mut chain, header(1, 0, usize::MAX));
        assert_eq!(chain.take(OTHER, blocks(&[header(1, 0, usize::MAX)])), []);
    }

    #[test]
    fn a_node_behind_a_peer_takes_the_headers_with_their_notarizations_then_the_blocks() {
        let leading = led(1, &THREE, &[0, 0]);
        let mut ahead = node(0, Arc::clone(&leading));
        for height in 1..=2 {
            ahead.mint(1000).expect("mints");
            ahead.take(PEER, votes(notarize(id(height, 0)), &[1]));
        }
        assert_eq!(ahead.tip(), id(2, 0));
        let (behind_id, ahead_id) = (2, 0);
        let mut behind = node(2, leading);
        let asked = behind.take(ahead_id, ahead.status());
        assert_eq!(
            asked,
            [Out::To(
                ahead_id,
                Message::HeadersRequest {
                    from: id(2, 0),
                    count: 2
                }
            )]
        );
        let [Out::To(_, request)] = &asked[..] else {
            unreachable!()
        };
        let answer = ahead.take(behind_id, request.clone());
        let [Out::To(_, Message::Headers(headers))] = &answer[..] else {
            panic!("answered {answer:?}");
        };
        assert_eq!(headers.len(), 2);
        assert!(
            headers
                .iter()
                .all(|proven| proven.signed.signers == bits(&[0, 1]))
        );
        let asked = behind.take(ahead_id, Message::Headers(headers.clone()));
        assert_eq!(
            asked,
            [Out::To(
                ahead_id,
                Message::BlocksRequest(vec![id(1, 0), id(2, 0)])
            )]
        );
        assert_eq!(behind.tip(), id(2, 0), "the headers prove the tip");
        assert_eq!(behind.take_faults(), []);
        let [Out::To(_, request)] = &asked[..] else {
            unreachable!()
        };
        let [Out::To(_, serving), Out::To(_, blocks)] = &ahead.take(behind_id, request.clone())[..]
        else {
            panic!("no blocks");
        };
        assert_eq!(behind.take(ahead_id, serving.clone()), []);
        let out = behind.take(ahead_id, blocks.clone());
        assert_eq!(behind.tip(), id(2, 0));
        assert_eq!(own(&out), []);
    }

    #[test]
    fn blocks_are_asked_for_in_requests_whose_answers_fit_a_message() {
        let mut chain = node(5, epoch(&THREE));
        let big = |height, parent| Header {
            size: MAX_BLOCK,
            ..header(height, 0, parent)
        };
        let proven = |header: Header| Proven {
            header,
            signed: signed(&[0, 1, 2]),
        };
        let out = chain.take(
            PEER,
            Message::Headers(vec![
                proven(big(3, 0)),
                proven(big(2, 0)),
                proven(big(1, usize::MAX)),
            ]),
        );
        assert_eq!(
            out,
            [
                Out::To(PEER, Message::BlocksRequest(vec![id(1, 0)])),
                Out::To(PEER, Message::BlocksRequest(vec![id(2, 0)])),
                Out::To(PEER, Message::BlocksRequest(vec![id(3, 0)])),
            ]
        );
    }

    #[test]
    fn a_block_whose_parent_is_missing_waits_for_it() {
        let mut chain = node(5, epoch(&THREE));
        hold(&mut chain, header(2, 1, 0));
        assert_eq!(chain.held(), GENESIS);
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        chain.take(PEER, certificate(notarize(id(2, 1)), &[0, 1]));
        assert_eq!(chain.held(), id(2, 1));
    }

    #[test]
    fn a_node_that_voted_for_the_losing_block_asks_for_the_proof_of_the_winning_branch() {
        let mut chain = node(5, epoch(&THREE));
        hold(&mut chain, header(1, 1, usize::MAX));
        hold(&mut chain, header(1, 2, usize::MAX));
        // (1, 2) was notarized and (2, 1) proposed on it, but those votes never reached this node.
        hold(&mut chain, header(2, 1, 2));
        let out = chain.take(
            PEER,
            Message::Status {
                tip: id(2, 1),
                held: GENESIS,
                session: 1,
                round: 1,
            },
        );
        assert_eq!(chain.tip(), GENESIS);
        assert!(
            matches!(
                out.as_slice(),
                [Out::To(PEER, Message::HeadersRequest { from, count: 2 })] if *from == id(2, 1)
            ),
            "{out:?}"
        );
        chain.take(
            PEER,
            Message::Headers(vec![
                Proven {
                    header: header(2, 1, 2),
                    signed: signed(&[1, 2]),
                },
                Proven {
                    header: header(1, 2, usize::MAX),
                    signed: signed(&[1, 2]),
                },
            ]),
        );
        assert_eq!(chain.tip(), id(2, 1));
    }

    #[test]
    fn a_peer_that_tells_of_a_tip_it_cannot_prove_is_at_fault() {
        let mut chain = node(2, epoch(&THREE));
        assert_eq!(
            chain.take(
                PEER,
                Message::Status {
                    tip: id(1, 0),
                    held: GENESIS,
                    session: 1,
                    round: 1,
                }
            ),
            [Out::To(
                PEER,
                Message::HeadersRequest {
                    from: id(1, 0),
                    count: 1
                }
            )]
        );
        chain.take(
            PEER,
            Message::Headers(vec![Proven {
                header: header(1, 0, usize::MAX),
                signed: signed(&[0]),
            }]),
        );
        assert_eq!(chain.tip(), GENESIS);
        assert_eq!(chain.take_faults(), [(PEER, Fault::Unproven)]);
        chain.take(
            OTHER,
            Message::Status {
                tip: id(1, 0),
                held: GENESIS,
                session: 1,
                round: 1,
            },
        );
        chain.take(OTHER, Message::Headers(vec![]));
        assert_eq!(
            chain.take_faults(),
            [(OTHER, Fault::Unproven)],
            "nor its header"
        );
    }

    #[test]
    fn a_peer_that_answers_without_a_block_asked_for_is_at_fault_the_more_if_it_said_it_holds_it() {
        let mut chain = node(2, epoch(&THREE));
        // Told of (1, 0) only by a vote, PEER is asked for it, not having said it holds it.
        chain.take(PEER, votes(notarize(id(1, 0)), &[0]));
        chain.take(
            PEER,
            Message::Headers(vec![Proven {
                header: header(1, 0, usize::MAX),
                signed: signed(&[0]),
            }]),
        );
        chain.take(PEER, blocks(&[]));
        assert_eq!(chain.take_faults(), [(PEER, Fault::Unserved)]);
        chain.take(OTHER, Message::Announcement(header(1, 1, usize::MAX)));
        chain.take(OTHER, blocks(&[]));
        assert_eq!(chain.take_faults(), [(OTHER, Fault::Withheld)]);
        chain.take(PEER, Message::Announcement(header(1, 2, usize::MAX)));
        chain.take(PEER, blocks(&[header(1, 2, usize::MAX)]));
        assert_eq!(chain.take_faults(), []);
    }

    #[test]
    fn a_block_of_the_tip_chain_is_asked_of_a_peer_whose_status_says_it_holds_it() {
        let mut chain = node(2, epoch(&THREE));
        chain.take(
            PEER,
            Message::Headers(vec![Proven {
                header: header(1, 0, usize::MAX),
                signed: signed(&[0, 1]),
            }]),
        );
        assert_eq!(chain.tip(), id(1, 0));
        chain.take(PEER, blocks(&[]));
        assert_eq!(
            chain.take(
                OTHER,
                Message::Status {
                    tip: id(1, 0),
                    held: id(1, 0),
                    session: 1,
                    round: 1,
                }
            ),
            [Out::To(OTHER, Message::BlocksRequest(vec![id(1, 0)]))]
        );
        chain.take(OTHER, blocks(&[]));
        assert_eq!(
            chain.take_faults(),
            [(PEER, Fault::Unserved), (OTHER, Fault::Withheld)]
        );
    }

    #[test]
    fn a_header_not_had_in_time_is_asked_again_of_a_peer_that_told_of_a_block_on_it() {
        let mut chain = slow(5, &epoch(&THREE));
        chain.tick(Duration::ZERO);
        hold(&mut chain, header(2, 1, 0));
        chain.take(
            OTHER,
            Message::Status {
                tip: GENESIS,
                held: id(2, 1),
                session: 1,
                round: 1,
            },
        );
        assert_eq!(
            chain.tick(REASK_AFTER),
            [Out::To(
                OTHER,
                Message::HeadersRequest {
                    from: id(1, 0),
                    count: 1
                }
            )]
        );
    }

    #[test]
    fn a_header_not_had_in_time_is_asked_again_of_the_same_peer_failing_another() {
        let mut chain = slow(5, &epoch(&THREE));
        chain.tick(Duration::ZERO);
        hold(&mut chain, header(2, 1, 0));
        assert_eq!(
            chain.tick(REASK_AFTER),
            [Out::To(
                PEER,
                Message::HeadersRequest {
                    from: id(1, 0),
                    count: 1
                }
            )]
        );
    }

    #[test]
    fn a_peer_that_withheld_a_block_is_asked_for_it_again_when_it_claims_it_again() {
        let mut chain = node(2, epoch(&THREE));
        let status = Message::Status {
            tip: id(1, 0),
            held: id(1, 0),
            session: 1,
            round: 1,
        };
        chain.take(PEER, status.clone());
        let asked = chain.take(
            PEER,
            Message::Headers(vec![Proven {
                header: header(1, 0, usize::MAX),
                signed: signed(&[0, 1]),
            }]),
        );
        assert_eq!(
            asked,
            [Out::To(PEER, Message::BlocksRequest(vec![id(1, 0)]))]
        );
        // No other peer said it holds it, so nothing is asked now: not of PEER again at once.
        assert_eq!(chain.take(PEER, blocks(&[])), []);
        assert_eq!(chain.take_faults(), [(PEER, Fault::Withheld)]);
        assert_eq!(
            chain.take(PEER, status),
            [Out::To(PEER, Message::BlocksRequest(vec![id(1, 0)]))]
        );
    }

    #[test]
    fn a_block_not_served_is_asked_at_once_of_another_peer_that_announced_it() {
        let mut chain = node(2, epoch(&THREE));
        let block = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(block));
        assert_eq!(chain.take(OTHER, Message::Announcement(block)), []);
        assert_eq!(
            chain.take(PEER, blocks(&[])),
            [Out::To(OTHER, Message::BlocksRequest(vec![block.id]))]
        );
    }

    /// PEER announced the block and did not serve it; on the next news, from OTHER, which never said it holds it,
    /// PEER is asked again, as it is the one that said it does.
    #[test]
    fn a_block_of_the_tip_chain_not_served_is_asked_again_on_its_next_news() {
        let mut chain = node(5, epoch(&THREE));
        let lacked = header(1, 0, usize::MAX);
        chain.take(PEER, Message::Announcement(lacked));
        notarized(&mut chain, id(1, 0));
        assert_eq!(chain.tip(), id(1, 0));
        chain.take(PEER, blocks(&[]));
        assert_eq!(
            chain.take(
                OTHER,
                Message::Status {
                    tip: id(1, 0),
                    held: GENESIS,
                    session: 1,
                    round: 1,
                }
            ),
            [Out::To(PEER, Message::BlocksRequest(vec![id(1, 0)]))]
        );
    }

    /// Minter 2 holding (1, 0), with (2, 1) on it notarized and announced by `PEER` but not held, the node entering
    /// round 3, which it leads, at `at`; and the block it lacks.
    fn lacking(at: Duration) -> (Node, Header) {
        let mut chain = node(2, led(1, &THREE, &[0, 1, 2, 0]));
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        let lacked = header(2, 1, 0);
        chain.take(PEER, Message::Announcement(lacked));
        chain.tick(at);
        chain.take(OTHER, certificate(notarize(id(2, 1)), &[0, 1]));
        assert_eq!(chain.tip(), id(2, 1));
        assert_eq!(chain.position(), (1, 3));
        (chain, lacked)
    }

    #[test]
    fn a_leader_told_to_propose_on_a_tip_it_lacks_proposes_as_soon_as_it_holds_it() {
        let (mut chain, lacked) = lacking(Duration::ZERO);
        assert_eq!(chain.mint(1000), Err(Refusal::Unheld { block: id(2, 1) }));
        let out = chain.take(PEER, blocks(&[lacked]));
        assert_eq!(own(&out)[0], Message::Proposal(header(3, 2, 1), ()));
        assert_eq!(chain.mint(1000), Err(Refusal::Voted { round: 3 }));
    }

    #[test]
    fn a_leader_that_waited_for_its_tip_until_the_timeout_proposes_nothing_on_it() {
        let (mut chain, lacked) = lacking(Duration::ZERO);
        assert!(chain.mint(1000).is_err());
        chain.tick(MINUTE);
        let out = chain.take(PEER, blocks(&[lacked]));
        assert!(
            own(&out)
                .iter()
                .all(|message| !matches!(message, Message::Proposal(_, ()))),
            "{out:?}"
        );
    }

    #[test]
    fn a_leader_that_left_its_round_while_it_waited_proposes_nothing() {
        let (mut chain, lacked) = lacking(Duration::ZERO);
        assert!(chain.mint(1000).is_err());
        chain.take(OTHER, certificate(skip(1, 3), &[0, 1]));
        let out = chain.take(PEER, blocks(&[lacked]));
        assert!(
            own(&out)
                .iter()
                .all(|message| !matches!(message, Message::Proposal(_, ()))),
            "{out:?}"
        );
    }

    // Timeouts.

    /// The filter of the filtered observer.
    fn box16() -> Filter {
        timeout::named("box16").expect("listed")
    }

    /// Node `own` in epoch 1, whose leaders of rounds 1 to 4 are 0, 1, 2 and 0, epoch 2 known, by filter `box16` and a
    /// clock a second ahead, moved to round 2 on (1, 0) at second 10.
    fn filtered_as(own: usize) -> Node {
        let ahead = Clock {
            shift_secs: 1.0,
            jitter_secs: 0.0,
        };
        let first = led(1, &THREE, &[0, 1, 2, 0]);
        let mut chain = among_by(
            own,
            &first,
            &[&later(&THREE)],
            Local {
                filter: box16(),
                clock: ahead,
                cpu: f64::INFINITY,
            },
        );
        moves(&mut chain, secs(10), header(1, 0, usize::MAX));
        chain
    }

    /// Observer 9, as [`filtered_as`] has it.
    fn filtered() -> Node {
        filtered_as(9)
    }

    /// What the estimators of a node by `box16` start at: for the proposal, and for the notarization.
    fn expected() -> (Estimator, SizeEstimator) {
        (
            Estimator::new(box16(), timeout::START),
            SizeEstimator::new(box16()),
        )
    }

    /// The timeout once the proposal of a block of `size` was heard, by these estimators.
    fn waiting(header: &Estimator, body: &SizeEstimator, size: u32) -> Duration {
        header.timeout().max(body.timeout(size))
    }

    /// Hands `chain` the block of `header` at `at`, and its notarization.
    fn moves(chain: &mut Node, at: Duration, header: Header) {
        chain.tick(at);
        hold(chain, header);
        notarized(chain, header.id);
        assert_eq!(chain.tip(), header.id);
    }

    /// Hands `chain` the skip certificate of round `round` of epoch 1 at `at`.
    fn skips(chain: &mut Node, at: Duration, round: u64) {
        chain.tick(at);
        chain.take(PEER, certificate(skip(1, round), &[0, 1]));
        assert_eq!(chain.position(), (1, round + 1));
    }

    const MB: u32 = 1_000_000;

    /// A block of 4 MB, whose wait outlasts the proposal wait once a proposal or two came quickly.
    const fn big(height: u64, minter: usize, parent: usize) -> Header {
        Header {
            size: 4 * MB,
            ..header(height, minter, parent)
        }
    }

    #[test]
    fn a_round_entered_and_notarized_in_turn_samples_the_wait_for_its_proposal_and_for_its_block_by_size()
     {
        let mut chain = filtered();
        let (mut header_wait, mut body) = expected();
        assert_eq!(chain.timeout(), header_wait.timeout(), "the first is none");
        // The proposal of (2, 1) comes at second 13, and its notarization with it.
        moves(&mut chain, secs(13), header(2, 1, 0));
        header_wait.sample(secs(3));
        body.sample(1000, secs(3));
        assert_eq!(chain.timeout(), header_wait.timeout());
        assert_eq!(
            chain.timeout_of(4 * MB),
            waiting(&header_wait, &body, 4 * MB)
        );
    }

    #[test]
    fn once_the_proposal_of_its_round_is_heard_the_node_waits_for_a_block_of_its_size() {
        let mut chain = filtered();
        let (mut header_wait, body) = expected();
        chain.tick(secs(14));
        chain.take(PEER, Message::Announcement(big(2, 1, 0)));
        header_wait.sample(secs(4));
        assert_eq!(chain.timeout(), waiting(&header_wait, &body, 4 * MB));
        assert!(chain.timeout() > header_wait.timeout());
    }

    #[test]
    fn a_proposal_of_another_than_the_leader_or_on_another_parent_is_not_waited_for() {
        let mut chain = filtered();
        let (header_wait, _) = expected();
        chain.tick(secs(14));
        chain.take(PEER, Message::Announcement(big(2, 2, 0)));
        chain.take(PEER, Message::Announcement(big(2, 1, 2)));
        assert_eq!(chain.timeout(), header_wait.timeout());
    }

    #[test]
    fn a_proposal_heard_before_the_node_entered_its_round_is_waited_for_but_no_sample() {
        let mut chain = filtered();
        let (mut header_wait, mut body) = expected();
        chain.tick(secs(12));
        chain.take(PEER, Message::Announcement(big(3, 2, 1)));
        moves(&mut chain, secs(13), header(2, 1, 0));
        header_wait.sample(secs(3));
        body.sample(1000, secs(3));
        assert_eq!(chain.timeout(), waiting(&header_wait, &body, 4 * MB));
    }

    #[test]
    fn a_minter_that_hears_no_proposal_votes_to_skip_at_its_proposal_timeout() {
        let mut chain = filtered_as(2);
        let (header_wait, _) = expected();
        let due = secs(10) + header_wait.timeout();
        assert_eq!(chain.next_due(), Some(due));
        assert_eq!(voted(&chain.tick(due)), [skip(1, 2)]);
    }

    #[test]
    fn a_minter_that_heard_the_proposal_waits_for_its_notarization_by_its_size() {
        let mut chain = filtered_as(2);
        let (mut header_wait, body) = expected();
        chain.tick(secs(15));
        assert_eq!(
            voted(&hold(&mut chain, big(2, 1, 0))),
            [notarize(id(2, 1))],
            "the leader's block on its tip it votes for, and still waits for 2/3"
        );
        header_wait.sample(secs(5));
        let due = secs(10) + waiting(&header_wait, &body, 4 * MB);
        assert_eq!(chain.next_due(), Some(due));
        assert_eq!(voted(&chain.tick(secs(10) + header_wait.timeout())), []);
        assert_eq!(voted(&chain.tick(due)), [skip(1, 2)]);
    }

    #[test]
    fn rounds_jumped_are_no_sample_but_the_next_one_counts_from_where_it_jumped() {
        let mut chain = filtered();
        chain.tick(secs(40));
        let proven = |header| Proven {
            header,
            signed: signed(&[0, 1, 2]),
        };
        chain.take(
            PEER,
            Message::Headers(vec![proven(header(3, 2, 1)), proven(header(2, 1, 0))]),
        );
        hold(&mut chain, header(2, 1, 0));
        hold(&mut chain, header(3, 2, 1));
        assert_eq!(chain.tip(), id(3, 2));
        let (mut header_wait, mut body) = expected();
        // The headers answer brought the proposal of round 2 on the tip, 30 s after the node entered the round.
        header_wait.sample(secs(30));
        assert_eq!(chain.timeout(), header_wait.timeout());
        moves(&mut chain, secs(42), header(4, 0, 2));
        header_wait.sample(secs(2));
        body.sample(1000, secs(2));
        assert_eq!(chain.timeout(), header_wait.timeout());
        assert_eq!(chain.timeout_of(MB), waiting(&header_wait, &body, MB));
    }

    /// A silent leader may be lazy, or may still lack the body of its tip, as slow as the network: a node cannot
    /// tell, so it takes a skipped round as censored, the wait for the proposal if it heard none, and the wait for the
    /// block at its size if it did.
    #[test]
    fn a_skipped_round_is_a_censored_wait_for_the_proposal_or_for_the_block_heard_of() {
        let mut heard = filtered();
        heard.tick(secs(12));
        heard.take(PEER, Message::Announcement(big(2, 1, 0)));
        skips(&mut heard, secs(30), 2);
        let (mut header_wait, mut body) = expected();
        header_wait.sample(secs(2));
        body.censored(4 * MB);
        assert_eq!(heard.timeout(), header_wait.timeout());
        assert_eq!(
            heard.timeout_of(4 * MB),
            waiting(&header_wait, &body, 4 * MB)
        );

        let mut silent = filtered();
        skips(&mut silent, secs(30), 2);
        let (mut header_wait, body) = expected();
        header_wait.censored();
        assert_eq!(silent.timeout(), header_wait.timeout());
        assert_eq!(
            silent.timeout_of(4 * MB),
            waiting(&header_wait, &body, 4 * MB)
        );
    }

    /// The Bitcoin header of the next epoch leaves the waits of the old session as they were.
    #[test]
    fn a_new_epoch_leaves_the_waits_of_the_old_session_as_they_were() {
        let mut chain = filtered();
        chain.set_epoch(later(&THREE));
        let (header_wait, body) = expected();
        assert_eq!(chain.timeout(), header_wait.timeout());
        assert_eq!(
            chain.timeout_of(4 * MB),
            waiting(&header_wait, &body, 4 * MB)
        );
    }

    /// The first round of a session it entered, of new minters at other distances, a node waits for anticipated, both
    /// for the proposal and for the block by its size; its filters take nothing of that.
    #[test]
    fn the_first_round_of_a_session_entered_is_waited_for_anticipated() {
        let mut chain = filtered();
        chain.set_epoch(later(&THREE));
        chain.tick(secs(130));
        assert_eq!(chain.position(), (2, 1));
        let (header_wait, body) = expected();
        assert_eq!(chain.timeout(), header_wait.anticipated());
        assert_eq!(
            chain.timeout_of(4 * MB),
            header_wait.anticipated().max(body.anticipated(4 * MB))
        );
    }

    /// A first round of a session skipped is censored at the wait the filter gives, not at the anticipated one it
    /// waited, and the next round is waited for as the filter has it.
    #[test]
    fn a_first_round_of_a_session_skipped_is_censored_without_anticipation() {
        let mut chain = filtered();
        chain.set_epoch(later(&THREE));
        chain.tick(secs(130));
        chain.tick(secs(160));
        chain.take(PEER, certificate(skip(2, 1), &[0, 1]));
        assert_eq!(chain.position(), (2, 2));
        let (mut header_wait, body) = expected();
        header_wait.censored();
        assert_eq!(chain.timeout(), header_wait.timeout());
        assert_eq!(
            chain.timeout_of(4 * MB),
            waiting(&header_wait, &body, 4 * MB)
        );
    }

    // Epochs.

    /// Each node watches Bitcoin itself: a peer's Bitcoin header moves it to no epoch and is not passed on.
    #[test]
    fn a_bitcoin_header_from_a_peer_moves_nothing_and_is_not_relayed() {
        let first = epoch(&THREE);
        let second = later(&[(5, 1.0)]);
        let mut chain = among(1, &first, &[&second]);
        assert_eq!(chain.take(PEER, Message::BitcoinHeader { epoch: 2 }), []);
        assert_eq!(chain.epoch().number, 1);
    }

    #[test]
    fn a_node_that_learns_of_the_new_epoch_itself_floods_nothing() {
        let first = epoch(&THREE);
        let second = later(&[(5, 1.0)]);
        let mut chain = among(1, &first, &[&second]);
        let out = chain.set_epoch(second);
        assert!(
            !out.iter().any(|out| matches!(
                out,
                Out::Own(Message::BitcoinHeader { .. }) | Out::PassOn { .. }
            )),
            "{out:?}"
        );
        assert_eq!(chain.epoch().number, 2);
    }

    /// The next epoch's minters are known ahead, but a node takes it as begun only on its Bitcoin header: a block of
    /// it, even notarized by all its power, is not enough.
    #[test]
    fn a_block_of_an_epoch_whose_bitcoin_header_the_node_has_not_seen_moves_nothing() {
        let first = epoch(&THREE);
        let second = led(2, &[(5, 1.0)], &[5]);
        let mut chain = among(1, &first, &[&second]);
        let ahead = on(at(1, 2, 1, 5), GENESIS);
        chain.take(
            PEER,
            Message::Headers(vec![Proven {
                header: ahead,
                signed: Signed::unsigned(second.bits([5])),
            }]),
        );
        chain.take(PEER, blocks(&[ahead]));
        assert_eq!(chain.tip(), GENESIS);
        assert_eq!(chain.epoch().number, 1);
    }

    #[test]
    fn a_node_born_in_a_later_epoch_takes_a_chain_notarized_in_an_earlier_one() {
        let first = header(1, 0, usize::MAX);
        let second = later(&[(5, 1.0), (6, 1.0)]);
        let mut born = among(9, &second, &[&epoch(&THREE)]);
        born.take(
            PEER,
            Message::Headers(vec![Proven {
                header: first,
                signed: signed(&[0, 1, 2]),
            }]),
        );
        born.take(PEER, blocks(&[first]));
        assert_eq!(born.tip(), first.id);
    }

    /// Seeing the Bitcoin header of the next epoch, a minter of the old session keeps to it until it ends: a block of
    /// it by the leader of its round it still votes for.
    #[test]
    fn after_the_bitcoin_header_of_the_next_epoch_a_minter_still_votes_in_the_old_session() {
        let first = led(1, &THREE, &[0]);
        let second = led(2, &[(1, 1.0), (5, 1.0)], &[5]);
        let mut chain = among(1, &first, &[&second]);
        chain.set_epoch(second);
        assert_eq!(
            voted(&hold(&mut chain, header(1, 0, usize::MAX))),
            [notarize(id(1, 0))]
        );
    }

    /// Node `own`, in epoch `first` and knowing `second`, in round 2 on (1, 0), notarized by all at second 0.
    fn on_first(own: usize, first: &Arc<Epoch>, second: &Arc<Epoch>) -> Node {
        let mut chain = among(own, first, &[second]);
        chain.tick(Duration::ZERO);
        hold(&mut chain, header(1, 0, usize::MAX));
        chain.take(PEER, certificate(notarize(id(1, 0)), &[0, 1, 2]));
        assert_eq!(chain.tip(), id(1, 0));
        assert_eq!(chain.position(), (1, 2));
        chain
    }

    #[test]
    fn a_leader_of_the_old_session_that_saw_the_next_epoch_begin_proposes_its_last_block() {
        let (first, second) = (led(1, &THREE, &[0, 0]), led(2, &THREE, &[1, 1]));
        let mut unaware = on_first(0, &first, &second);
        let mut aware = on_first(0, &first, &second);
        aware.set_epoch(second);
        assert_eq!(
            unaware.mint(1000).expect("mints")[0],
            Out::Own(Message::Proposal(header(2, 0, 0), ()))
        );
        assert_eq!(
            aware.mint(1000).expect("mints")[0],
            Out::Own(Message::Proposal(
                Header {
                    last: true,
                    ..header(2, 0, 0)
                },
                ()
            )),
            "the last closing block, at its clock's 0: no closing block below bears a time"
        );
    }

    /// The leader of round 1 of epoch 2 waits while the old session goes on, and proposes on its last block once it
    /// is notarized, not waiting for it to be final.
    #[test]
    fn a_leader_of_the_new_session_proposes_on_the_last_block_of_the_old_one_once_notarized() {
        let first = led(1, &THREE, &[0, 0]);
        let second = led(2, &[(1, 1.0), (5, 1.0)], &[5]);
        let mut chain = on_first(5, &first, &second);
        chain.set_epoch(Arc::clone(&second));
        assert!(!chain.leads_next());
        assert!(chain.mint(1000).is_err());
        hold(&mut chain, last(2, 0, 0));
        notarized(&mut chain, id(2, 0));
        assert_eq!(chain.tip(), id(2, 0));
        assert_eq!(chain.finalized(), GENESIS);
        assert_eq!(chain.position(), (2, 1));
        assert!(chain.leads_next());
        assert_eq!(
            chain.mint(1000).expect("proposes on the last block")[0],
            Out::Own(Message::Proposal(on(at(3, 2, 1, 5), id(2, 0)), ()))
        );
        assert_eq!(
            chain.take_handovers(),
            [Handover {
                epoch: 1,
                at: id(2, 0),
                how: Ending::Last,
                after: Duration::ZERO,
            }]
        );
    }

    /// A node that has not seen the Bitcoin header of the next epoch still votes for a last block of its session,
    /// and then neither proposes on it nor votes at a timeout: its session is over, and the next has not begun to it.
    #[test]
    fn a_node_that_has_not_seen_the_next_epoch_votes_for_a_last_block_and_nothing_on_it() {
        let first = led(1, &THREE, &[0, 1]);
        let second = later(&THREE);
        let mut chain = among(1, &first, &[&second]);
        chain.tick(Duration::ZERO);
        assert_eq!(
            voted(&hold(&mut chain, last(1, 0, usize::MAX))),
            [notarize(id(1, 0))]
        );
        notarized(&mut chain, id(1, 0));
        assert_eq!(chain.tip(), id(1, 0));
        assert!(chain.mint(1000).is_err());
        assert_eq!(chain.next_due(), None);
        assert_eq!(chain.tick(secs(3600)), []);
    }

    /// The round the header found it in was entered before, its leader not bound to propose the last block: at its
    /// timeout the minter votes to skip it, and stays for the last block. No certificate coming, it votes to end the
    /// session one timeout later and ends it at the trivial closing block on its finalized block, genesis.
    #[test]
    fn a_minter_that_saw_the_next_epoch_begin_skips_a_round_entered_before_and_ends_the_session_a_timeout_later()
     {
        let (first, second) = (led(1, &THREE, &[0, 0]), later(&THREE));
        let mut chain = on_first(2, &first, &second);
        chain.set_epoch(second);
        assert_eq!(voted(&chain.tick(MINUTE)), [skip(1, 2)]);
        assert_eq!(chain.position(), (1, 2));
        assert_eq!(chain.next_due(), Some(2 * MINUTE));
        assert_eq!(
            voted(&chain.tick(2 * MINUTE)),
            [Vote::End {
                epoch: 1,
                round: 2,
                at: id(1, 0)
            }]
        );
        assert_eq!(chain.position(), (2, 1));
        assert_eq!(chain.tip(), trivial(1, 1));
        assert_eq!(
            chain.next_due(),
            Some(3 * MINUTE),
            "the wait for round 1 of epoch 2"
        );
    }

    /// A skip certificate of the round the header found it in takes the minter to a round entered after the header,
    /// whose leader proposes the last block: it votes for it, and its notarization ends the session.
    #[test]
    fn a_skip_after_the_header_leads_to_the_last_block_which_ends_the_session() {
        let (first, second) = (led(1, &THREE, &[0, 0, 1]), later(&THREE));
        let mut chain = on_first(2, &first, &second);
        chain.set_epoch(second);
        chain.tick(MINUTE);
        chain.tick(secs(61));
        chain.take(PEER, certificate(skip(1, 2), &[0, 1]));
        assert_eq!(chain.position(), (1, 3));
        let block = Header {
            time: Some(1),
            last: true,
            ..on(at(2, 1, 3, 1), id(1, 0))
        };
        assert_eq!(voted(&hold(&mut chain, block)), [notarize(block.id)]);
        notarized(&mut chain, block.id);
        assert_eq!(chain.position(), (2, 1));
        let [handover] = chain.take_handovers()[..] else {
            panic!("one handover");
        };
        assert_eq!(handover.how, Ending::Last);
    }

    /// A round entered after the header is the one for the last block: at its timeout the minter votes to end the
    /// session and assumes it ended.
    #[test]
    fn a_round_entered_after_the_header_ends_the_session_at_its_timeout() {
        let (first, second) = (led(1, &THREE, &[0, 0, 1]), later(&THREE));
        let mut chain = on_first(2, &first, &second);
        chain.set_epoch(second);
        chain.tick(MINUTE);
        chain.tick(secs(61));
        chain.take(PEER, certificate(skip(1, 2), &[0, 1]));
        assert_eq!(chain.next_due(), Some(secs(121)));
        assert_eq!(
            voted(&chain.tick(secs(121))),
            [Vote::End {
                epoch: 1,
                round: 3,
                at: id(1, 0)
            }]
        );
        assert_eq!(chain.position(), (2, 1));
    }

    /// The first proposal it hears after the header is the last block, its leader having seen the header before the
    /// node: that round is the one for the last block, a turn sooner, and at its timeout the minter ends the session.
    #[test]
    fn a_last_block_proposed_in_the_round_the_header_found_makes_it_the_last_round() {
        let (first, second) = (led(1, &THREE, &[0, 0]), later(&THREE));
        let mut chain = on_first(2, &first, &second);
        chain.set_epoch(second);
        assert_eq!(
            voted(&hold(&mut chain, last(2, 0, 0))),
            [notarize(id(2, 0))]
        );
        assert_eq!(
            voted(&chain.tick(MINUTE)),
            [Vote::End {
                epoch: 1,
                round: 2,
                at: id(1, 0)
            }]
        );
        assert_eq!(chain.position(), (2, 1));
    }

    /// Votes are the session's: a skip voted before the Bitcoin header still binds, and the header does not start the
    /// wait again: the minter votes to end the session one timeout after its skip, not after the header.
    #[test]
    fn a_minter_that_skipped_before_the_bitcoin_header_ends_its_session_a_timeout_after_its_skip() {
        let (first, second) = (led(1, &THREE, &[0, 0]), later(&THREE));
        let mut chain = on_first(2, &first, &second);
        assert_eq!(voted(&chain.tick(MINUTE)), [skip(1, 2)]);
        chain.tick(secs(70));
        assert_eq!(voted(&chain.set_epoch(second)), []);
        assert_eq!(chain.position(), (1, 2));
        assert_eq!(chain.next_due(), Some(2 * MINUTE));
        assert_eq!(
            voted(&chain.tick(2 * MINUTE)),
            [Vote::End {
                epoch: 1,
                round: 2,
                at: id(1, 0)
            }]
        );
        assert_eq!(chain.position(), (2, 1));
        assert_eq!(
            chain.take_handovers(),
            [Handover {
                epoch: 1,
                at: trivial(1, 1),
                how: Ending::Trivial,
                after: secs(50),
            }]
        );
    }

    /// The wait of the round the node is in runs from when it entered the round, whatever headers come meanwhile.
    #[test]
    fn a_bitcoin_header_does_not_start_the_wait_of_the_old_session_again() {
        let (first, second) = (led(1, &THREE, &[0, 0]), later(&THREE));
        let mut chain = on_first(2, &first, &second);
        chain.tick(secs(30));
        chain.set_epoch(second);
        assert_eq!(chain.next_due(), Some(MINUTE));
        assert_eq!(chain.tick(secs(59)), []);
        assert_eq!(voted(&chain.tick(MINUTE)), [skip(1, 2)]);
        assert_eq!(chain.next_due(), Some(2 * MINUTE));
        chain.tick(2 * MINUTE);
        assert_eq!(chain.position(), (2, 1));
    }

    /// Headers of epochs 2 and 3 come before the round of session 1 times out: the node skips the round at its
    /// timeout and ends the session one timeout later, not held there by each header, and goes straight into epoch 3.
    #[test]
    fn headers_coming_faster_than_the_timeout_hold_no_node_in_an_old_session() {
        let first = led(1, &THREE, &[0, 0]);
        let (second, third) = (later(&THREE), led(3, &THREE, &[1]));
        let mut chain = among(2, &first, &[&second, &third]);
        chain.tick(Duration::ZERO);
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        chain.tick(secs(20));
        chain.set_epoch(second);
        chain.tick(secs(40));
        chain.set_epoch(third);
        assert_eq!(chain.next_due(), Some(MINUTE));
        chain.tick(MINUTE);
        assert_eq!(chain.next_due(), Some(2 * MINUTE));
        chain.tick(2 * MINUTE);
        assert_eq!(chain.position(), (3, 1));
    }

    /// No minter of epoch 2 is left: node 2 ended session 1 at the trivial block on genesis and waits in round 1 of
    /// epoch 2, which no one leads or votes in. The header of epoch 3 comes before even that round times out: the node
    /// waits it out and one more, as any round entered before the header, then ends session 2 at its own trivial block
    /// on genesis and, leading round 1 of epoch 3, proposes on it.
    #[test]
    fn a_session_nobody_mints_in_ends_at_the_trivial_block_a_double_timeout_after_it_was_entered() {
        let first = led(1, &THREE, &[0, 0]);
        let (second, third) = (later(&[(5, 1.0), (6, 1.0)]), led(3, &THREE, &[2]));
        let mut chain = among(2, &first, &[&second, &third]);
        chain.tick(Duration::ZERO);
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        chain.set_epoch(second);
        chain.tick(2 * MINUTE);
        assert_eq!(chain.position(), (2, 1));
        chain.take_handovers();
        chain.tick(secs(130));
        chain.set_epoch(third);
        assert_eq!(chain.position(), (2, 1));
        assert_eq!(chain.next_due(), Some(4 * MINUTE));
        chain.tick(4 * MINUTE);
        assert_eq!(chain.position(), (3, 1));
        assert_eq!(
            chain.take_handovers(),
            [Handover {
                epoch: 2,
                at: trivial(1, 2),
                how: Ending::Trivial,
                after: secs(110),
            }]
        );
        assert!(chain.leads_next());
        assert_eq!(
            chain.mint(1000).expect("leads round 1 of epoch 3")[0],
            Out::Own(Message::Proposal(
                Header {
                    time: Some(240_000),
                    ..on(at(2, 3, 1, 2), trivial(1, 2))
                },
                ()
            ))
        );
    }

    /// A session with a block of its own is not passed through on the next header: the node waits there for its last
    /// block.
    #[test]
    fn a_session_with_a_block_of_its_own_waits_for_its_last_block() {
        let (first, second) = (led(1, &THREE, &[0, 0]), later(&THREE));
        let mut chain = on_first(2, &first, &second);
        chain.set_epoch(second);
        assert_eq!(chain.position(), (1, 2));
        assert_eq!(chain.next_due(), Some(MINUTE));
    }

    #[test]
    fn an_end_certificate_ends_the_session_at_the_block_it_names_and_the_next_leader_proposes_on_it()
     {
        let first = led(1, &THREE, &[0, 0]);
        let second = led(2, &[(5, 1.0)], &[5]);
        let mut chain = on_first(5, &first, &second);
        chain.set_epoch(Arc::clone(&second));
        chain.take(
            PEER,
            certificate(
                Vote::End {
                    epoch: 1,
                    round: 2,
                    at: id(1, 0),
                },
                &[0, 1],
            ),
        );
        assert_eq!(chain.position(), (2, 1));
        assert_eq!(
            chain
                .mint(1000)
                .expect("proposes on the block the certificate names")[0],
            Out::Own(Message::Proposal(on(at(2, 2, 1, 5), id(1, 0)), ()))
        );
        let [handover] = chain.take_handovers()[..] else {
            panic!("one handover");
        };
        assert_eq!(handover.how, Ending::Certificate);
    }

    #[test]
    fn an_end_certificate_ends_the_session_after_a_skip_of_its_round() {
        let (first, second) = (led(1, &THREE, &[0, 0]), later(&THREE));
        let mut chain = on_first(5, &first, &second);
        chain.set_epoch(second);
        chain.take(PEER, certificate(skip(1, 2), &[0, 1]));
        assert_eq!(chain.position(), (1, 3));
        chain.take(
            PEER,
            certificate(
                Vote::End {
                    epoch: 1,
                    round: 2,
                    at: id(1, 0),
                },
                &[0, 1],
            ),
        );
        assert_eq!(chain.position(), (2, 1));
    }

    /// On (1, 0), notarized by all, nodes 0 and 1 have not seen the Bitcoin header of epoch 2, 2 and 3 have, the
    /// minters the same in both. The session of epoch 1 goes on to its last block, which the first of its leaders that
    /// saw the header proposes, and epoch 2 starts on that once it is notarized.
    #[test]
    fn an_epoch_change_seen_by_half_the_minters_leaves_one_chain() {
        let (first, second) = (led(1, &FOUR, &[0, 0, 2]), led(2, &FOUR, &[3]));
        let mut nodes: Vec<Node> = (0..4)
            .map(|own| {
                let mut chain = among(own, &first, &[&second]);
                if own >= 2 {
                    chain.set_epoch(Arc::clone(&second));
                }
                chain
            })
            .collect();
        let settle = |nodes: &mut Vec<Node>, header: Header| {
            for chain in nodes.iter_mut() {
                hold(chain, header);
                chain.take(PEER, certificate(notarize(header.id), &[0, 1, 2, 3]));
                assert_eq!(chain.tip(), header.id);
            }
        };
        settle(&mut nodes, header(1, 0, usize::MAX));
        assert!(nodes[3].mint(1000).is_err(), "epoch 1 is not over");
        assert_eq!(
            nodes[0].mint(1000).expect("leads round 2 of epoch 1")[0],
            Out::Own(Message::Proposal(header(2, 0, 0), ()))
        );
        settle(&mut nodes, header(2, 0, 0));
        assert!(nodes[3].mint(1000).is_err(), "epoch 1 is not over");
        assert_eq!(
            nodes[2].mint(1000).expect("leads round 3 of epoch 1")[0],
            Out::Own(Message::Proposal(
                Header {
                    last: true,
                    ..header(3, 2, 0)
                },
                ()
            ))
        );
        settle(&mut nodes, last(3, 2, 0));
        assert!(nodes[..3].iter_mut().all(|chain| chain.mint(1000).is_err()));
        assert_eq!(nodes[3].position(), (2, 1));
        assert_eq!(
            nodes[3].mint(1000).expect("leads round 1 of epoch 2")[0],
            Out::Own(Message::Proposal(on(at(4, 2, 1, 3), id(3, 2)), ()))
        );
    }

    // Certificates asked for.

    #[test]
    fn a_node_answers_for_the_certificates_it_holds_of_past_rounds_oldest_first() {
        let mut chain = node(5, epoch(&THREE));
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        chain.take(PEER, certificate(finalize(1, 1), &[0, 1]));
        chain.take(PEER, certificate(skip(1, 2), &[0, 1]));
        chain.take(PEER, votes(skip(1, 3), &[0]));
        let certified = |vote| Certified {
            vote,
            signed: signed(&[0, 1]),
        };
        assert_eq!(
            chain.take(
                OTHER,
                Message::CertificatesRequest {
                    from: (1, 1),
                    to: (1, 4)
                }
            ),
            [Out::To(
                OTHER,
                Message::Certificates(vec![
                    certified(notarize(id(1, 0))),
                    certified(finalize(1, 1)),
                    certified(skip(1, 2)),
                ])
            )]
        );
        assert_eq!(
            chain.take(
                OTHER,
                Message::CertificatesRequest {
                    from: (1, 2),
                    to: (1, 3)
                }
            ),
            [Out::To(
                OTHER,
                Message::Certificates(vec![certified(skip(1, 2))])
            )]
        );
    }

    /// A request for certificates: to whom, from which round and up to which, by epoch.
    type Asked = (usize, (u64, u64), (u64, u64));

    /// The requests for certificates a node sent in `out`.
    fn asked(out: &[Out<usize>]) -> Vec<Asked> {
        out.iter()
            .filter_map(|out| match out {
                Out::To(peer, Message::CertificatesRequest { from, to }) => {
                    Some((*peer, *from, *to))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_vote_of_a_later_round_makes_the_node_ask_its_sender_for_the_certificates_between() {
        let mut chain = in_round_two();
        assert_eq!(
            asked(&chain.take(OTHER, votes(skip(1, 4), &[0]))),
            [(OTHER, (1, 2), (1, 4))]
        );
        assert_eq!(
            asked(&chain.take(PEER, votes(skip(1, 4), &[1]))),
            [],
            "asked already"
        );
        chain.tick(REASK_AFTER);
        assert_eq!(
            asked(&chain.take(PEER, votes(skip(1, 5), &[1]))),
            [(PEER, (1, 2), (1, 5))]
        );
    }

    #[test]
    fn a_status_on_the_same_tip_a_round_ahead_makes_the_node_ask_for_the_certificates_between() {
        let mut chain = in_round_two();
        let status = |tip| Message::Status {
            tip,
            held: tip,
            session: 1,
            round: 4,
        };
        assert_eq!(asked(&chain.take(OTHER, status(id(5, 0)))), []);
        assert_eq!(
            asked(&chain.take(OTHER, status(id(1, 0)))),
            [(OTHER, (1, 2), (1, 4))]
        );
    }

    #[test]
    fn a_node_far_behind_asks_for_no_certificates_before_it_syncs_by_headers() {
        let mut chain = node(9, epoch(&THREE));
        assert_eq!(asked(&chain.take(PEER, votes(skip(3, 1), &[0]))), []);
    }

    /// Minter 1 missed the skip certificate of round 2: the proposal of round 3 tells it it is behind, it asks, and
    /// once the certificate comes it votes for the proposal.
    #[test]
    fn a_minter_that_missed_a_skip_certificate_catches_up_from_the_certificates_it_asks_for() {
        let mut chain = node(1, led(1, &THREE, &[0, 2, 0]));
        chain.tick(Duration::ZERO);
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        let block = on(at(2, 1, 3, 0), id(1, 0));
        assert_eq!(
            asked(&chain.take(PEER, Message::Proposal(block, ()))),
            [(PEER, (1, 2), (1, 3))]
        );
        assert_eq!(voted(&hold(&mut chain, block)), []);
        let out = chain.take(
            PEER,
            Message::Certificates(vec![Certified {
                vote: skip(1, 2),
                signed: signed(&[0, 2]),
            }]),
        );
        assert_eq!(chain.position(), (1, 3));
        assert_eq!(voted(&out), [notarize(block.id)]);
    }

    /// Minter 2 missed the end certificate of session 1: the proposal of round 1 of epoch 2 tells it it is behind, it
    /// asks, and once the certificate comes it goes into the session and votes for the proposal.
    #[test]
    fn a_minter_that_missed_the_end_of_its_session_catches_up_from_the_certificates_it_asks_for() {
        let (first, second) = (led(1, &THREE, &[0, 0]), led(2, &THREE, &[1]));
        let mut chain = on_first(2, &first, &second);
        chain.set_epoch(Arc::clone(&second));
        let block = on(at(2, 2, 1, 1), id(1, 0));
        assert_eq!(
            asked(&chain.take(PEER, Message::Proposal(block, ()))),
            [(PEER, (1, 2), (2, 1))]
        );
        assert_eq!(voted(&hold(&mut chain, block)), []);
        let end = Vote::End {
            epoch: 1,
            round: 2,
            at: id(1, 0),
        };
        let out = chain.take(
            PEER,
            Message::Certificates(vec![Certified {
                vote: end,
                signed: signed(&[0, 1]),
            }]),
        );
        assert_eq!(chain.position(), (2, 1));
        assert_eq!(voted(&out), [notarize(block.id)]);
    }

    // Sessions that do not end.

    /// Node 5, of epoch 2 alone, found by the header in a round of session 1 entered before it, waits that round's
    /// timeout and one more for session 1 to end, then ends it at the trivial closing block on its finalized block,
    /// genesis, below its tip, and, leading round 1 of epoch 2, proposes on it.
    #[test]
    fn a_node_whose_session_does_not_end_by_its_timeout_ends_it_at_the_trivial_block_on_its_finalized_one()
     {
        let first = led(1, &THREE, &[0, 0]);
        let second = led(2, &[(5, 1.0), (6, 1.0)], &[5]);
        let mut chain = on_first(5, &first, &second);
        chain.set_epoch(Arc::clone(&second));
        assert_eq!(chain.next_due(), Some(2 * MINUTE));
        chain.tick(secs(119));
        assert_eq!(chain.position(), (1, 2));
        chain.tick(2 * MINUTE);
        assert_eq!(chain.position(), (2, 1));
        assert_eq!(
            chain.take_handovers(),
            [Handover {
                epoch: 1,
                at: trivial(1, 1),
                how: Ending::Trivial,
                after: 2 * MINUTE,
            }]
        );
        assert_eq!(
            chain.mint(1000).expect("leads round 1 of epoch 2")[0],
            Out::Own(Message::Proposal(
                Header {
                    time: Some(120_000),
                    ..on(at(2, 2, 1, 5), trivial(1, 1))
                },
                ()
            ))
        );
    }

    /// A chain that never had a block starts in session 1 of epoch 0, which has no minters. It sees epoch 2 begin,
    /// waits a double timeout, ends session 1 at the trivial closing block on genesis, and, leading round 1 of epoch 2,
    /// proposes on it.
    #[test]
    fn a_chain_with_no_block_ends_its_first_session_at_the_trivial_block_on_genesis() {
        let second = later(&[(5, 1.0)]);
        let mut chain = among(5, &Arc::new(Epoch::default()), &[&second]);
        chain.tick(Duration::ZERO);
        chain.set_epoch(Arc::clone(&second));
        assert_eq!(chain.next_due(), Some(2 * MINUTE));
        chain.tick(2 * MINUTE);
        assert_eq!(chain.position(), (2, 1));
        assert_eq!(chain.tip(), trivial(1, 1));
        assert_eq!(
            chain.take_handovers(),
            [Handover {
                epoch: 1,
                at: trivial(1, 1),
                how: Ending::Trivial,
                after: 2 * MINUTE,
            }]
        );
        assert_eq!(
            chain.mint(1000).expect("leads round 1 of epoch 2")[0],
            Out::Own(Message::Proposal(
                Header {
                    time: Some(120_000),
                    ..on(at(2, 2, 1, 5), trivial(1, 1))
                },
                ()
            ))
        );
    }

    /// The trivial closing block is on the finalized block, (1, 0) here, and bears no time; the node holds it and
    /// serves it as any block.
    #[test]
    fn the_trivial_block_bears_no_time_and_is_served() {
        let first = led(1, &THREE, &[0, 0]);
        let second = led(2, &[(5, 1.0)], &[5]);
        let mut chain = among(5, &first, &[&second]);
        chain.tick(Duration::ZERO);
        let block = Header {
            time: Some(5000),
            ..header(1, 0, usize::MAX)
        };
        hold(&mut chain, block);
        notarized(&mut chain, block.id);
        chain.take(PEER, certificate(finalize(1, 1), &[0, 1]));
        assert_eq!(chain.finalized(), id(1, 0));
        chain.set_epoch(Arc::clone(&second));
        chain.tick(2 * MINUTE);
        assert_eq!(chain.tip(), trivial(2, 1));
        let served: Vec<Header> = chain
            .take(PEER, Message::BlocksRequest(vec![trivial(2, 1)]))
            .into_iter()
            .filter_map(|out| match out {
                Out::To(PEER, Message::Blocks(blocks)) => Some(blocks),
                _ => None,
            })
            .flatten()
            .map(|block| block.header)
            .collect();
        assert_eq!(served, [trivial_on(id(1, 0), 1)]);
    }

    /// Node 5 ended session 1 at the trivial block on genesis, its finalized block. Node 6 saw (1, 0) finalized, ended
    /// at the trivial block on it, and proposes on that. Node 5 takes that trivial block from a peer as (1, 0) makes
    /// it, a higher block of the old session, and votes for the proposal; one bearing a time it does not take.
    #[test]
    fn a_trivial_block_from_a_peer_is_taken_only_as_its_parent_makes_it() {
        for (time, votes) in [(None, true), (Some(1), false)] {
            let first = led(1, &THREE, &[0, 0]);
            let second = led(2, &[(5, 1.0), (6, 1.0)], &[6]);
            let mut chain = on_first(5, &first, &second);
            chain.set_epoch(Arc::clone(&second));
            chain.tick(2 * MINUTE);
            assert_eq!(chain.tip(), trivial(1, 1));
            let theirs = Header {
                time,
                ..trivial_on(id(1, 0), 1)
            };
            chain.take(PEER, blocks(&[theirs]));
            let block = on(at(3, 2, 1, 6), theirs.id);
            let expected = if votes {
                vec![notarize(block.id)]
            } else {
                vec![]
            };
            assert_eq!(voted(&hold(&mut chain, block)), expected, "time {time:?}");
        }
    }

    /// Node 5 sees the headers of epochs 2 and 3 before session 1 ends: once it ends, session 2 is over already, and
    /// the node goes straight into epoch 3.
    #[test]
    fn sessions_that_ended_before_the_node_got_to_them_are_trivial() {
        let first = led(1, &THREE, &[0, 0]);
        let second = later(&THREE);
        let third = led(3, &[(5, 1.0)], &[5]);
        let mut chain = among(5, &first, &[&second, &third]);
        chain.tick(Duration::ZERO);
        hold(&mut chain, header(1, 0, usize::MAX));
        notarized(&mut chain, id(1, 0));
        chain.set_epoch(Arc::clone(&second));
        chain.set_epoch(Arc::clone(&third));
        chain.take(
            PEER,
            certificate(
                Vote::End {
                    epoch: 1,
                    round: 2,
                    at: id(1, 0),
                },
                &[0, 1],
            ),
        );
        assert_eq!(chain.position(), (3, 1));
        assert_eq!(
            chain.mint(1000).expect("leads round 1 of epoch 3")[0],
            Out::Own(Message::Proposal(on(at(2, 3, 1, 5), id(1, 0)), ()))
        );
    }

    /// Node 5 of epoch 2 has the proposal of round 1 of epoch 2 by node 6 on the trivial block on genesis before its own
    /// timeout: it votes for it only once it has ended session 1 itself, at that trivial block.
    #[test]
    fn a_minter_of_the_new_session_votes_only_once_it_entered_the_session_itself() {
        let first = led(1, &THREE, &[0, 0]);
        let second = led(2, &[(5, 1.0), (6, 1.0)], &[6]);
        let mut chain = on_first(5, &first, &second);
        chain.set_epoch(Arc::clone(&second));
        let block = on(at(2, 2, 1, 6), trivial(1, 1));
        chain.tick(secs(10));
        assert_eq!(voted(&hold(&mut chain, block)), []);
        assert_eq!(voted(&chain.tick(2 * MINUTE)), [notarize(block.id)]);
    }

    /// Node 5 ended session 1 at the trivial block on genesis; the leader of round 1 of epoch 2 saw (2, 0) notarized and
    /// proposes on it: node 5 takes it up and votes.
    #[test]
    fn a_minter_that_ended_trivially_votes_for_a_proposal_on_a_higher_notarized_block_of_the_old_session()
     {
        let first = led(1, &THREE, &[0, 0]);
        let second = led(2, &[(5, 1.0), (6, 1.0)], &[6]);
        let mut chain = on_first(5, &first, &second);
        chain.set_epoch(Arc::clone(&second));
        chain.tick(2 * MINUTE);
        assert_eq!(chain.position(), (2, 1));
        hold(&mut chain, header(2, 0, 0));
        notarized(&mut chain, id(2, 0));
        assert_eq!(
            chain.tip(),
            trivial(1, 1),
            "a block of an older session moves no tip"
        );
        let block = on(at(3, 2, 1, 6), id(2, 0));
        assert_eq!(voted(&hold(&mut chain, block)), [notarize(block.id)]);
        assert_eq!(chain.tip(), id(2, 0));
        let lower = on(at(2, 2, 1, 6), id(1, 0));
        assert_eq!(voted(&hold(&mut chain, lower)), [], "voted in the round");
    }

    // A chain from a root.

    /// A root of epoch 3, round 2, at time 7000: the last block of its session, its own the last closing time, or
    /// an ordinary block whose last closing block below bears 8000.
    fn root(last: bool) -> Root {
        Root {
            header: Header {
                id: at(5, 3, 2, 0),
                parent: at(4, 3, 1, 1),
                size: 1000,
                time: Some(7000),
                last,
                body: [0; 32],
            },
            closing_time: Some(if last { 7000 } else { 8000 }),
        }
    }

    /// The chain of node `own`, which knows of `epoch` alone, started from `root`, with peers `PEER` and `OTHER`.
    fn rooted(own: usize, epoch: Arc<Epoch>, root: Root) -> Node {
        let history = Arc::new(History::default());
        history.insert(Arc::clone(&epoch));
        let mut chain = Chain::from_root(history, epoch, RULES, SimNode(own), root);
        chain.set_peers([PEER, OTHER]);
        chain
    }

    #[test]
    fn a_chain_from_a_root_starts_there_finalized_held_and_validated_in_the_round_after_it() {
        let chain = rooted(1, led(3, &THREE, &[0]), root(false));
        let at = root(false).header.id;
        assert_eq!(chain.tip(), at);
        assert_eq!(chain.finalized(), at);
        assert_eq!(chain.held(), at);
        assert!(chain.validated(at));
        assert_eq!(chain.position(), (3, 3));
    }

    #[test]
    fn a_chain_from_the_last_block_of_a_session_starts_in_the_next() {
        let chain = rooted(1, led(4, &THREE, &[0]), root(true));
        assert_eq!(chain.position(), (4, 1));
    }

    #[test]
    fn a_chain_from_a_root_takes_a_block_on_it_asking_for_nothing_below_it() {
        let mut chain = rooted(1, led(3, &THREE, &[0, 0, 0]), root(false));
        let block = on(at(6, 3, 3, 0), root(false).header.id);
        let out = hold(&mut chain, block);
        let asked: Vec<&Message> = out
            .iter()
            .filter_map(|out| match out {
                Out::To(
                    _,
                    message @ (Message::HeadersRequest { .. } | Message::BlocksRequest(_)),
                ) => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(
            asked,
            [&Message::BlocksRequest(vec![block.id])],
            "the block announced alone"
        );
        assert!(chain.validated(block.id));
        assert_eq!(voted(&out), [notarize(block.id)]);
    }

    #[test]
    fn a_chain_from_a_root_serves_the_root_s_header() {
        let mut chain = rooted(1, led(3, &THREE, &[0]), root(false));
        let at = root(false).header.id;
        let out = chain.take(PEER, Message::HeadersRequest { from: at, count: 1 });
        let [Out::To(PEER, Message::Headers(headers))] = &out[..] else {
            panic!("one answer: {out:?}");
        };
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].header, root(false).header);
    }

    #[test]
    fn a_minter_on_a_root_votes_at_its_timeout_as_the_root_bears_a_time() {
        let mut chain = rooted(1, led(3, &THREE, &[0, 0, 0]), root(false));
        chain.tick(Duration::ZERO);
        assert!(voted(&chain.tick(MINUTE)).contains(&skip(3, 3)));
    }

    // A chain that hashes and signs.

    /// A chain that hashes its headers and signs, with toy functions: a body is its bytes, and one starting with 0 is
    /// invalid.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    struct Signing;

    /// The host of the node of key `key` of a [`Signing`] chain: its number in epoch `e` is `key + shift · e`, a
    /// signature is the message's mix with the signer's key, and its genesis hash is `genesis`.
    #[derive(Debug)]
    struct Signer {
        key: usize,
        shift: usize,
        genesis: [u8; 32],
    }

    /// The host of the node of key `key`, numbered by it in every epoch.
    const fn signer(key: usize) -> Signer {
        Signer {
            key,
            shift: 0,
            genesis: [0; 32],
        }
    }

    /// FNV-1a of `bytes`.
    fn mix(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
    }

    /// `word` spread over 32 bytes.
    fn spread(word: u64) -> [u8; 32] {
        let mut bytes = [1; 32];
        bytes[..8].copy_from_slice(&word.to_le_bytes());
        bytes
    }

    impl Kind for Signing {
        const HASHED: bool = true;

        type Body = Vec<u8>;
        type TxId = u64;
        type Tx = Tx;
        type Signature = u64;
        type Host = Signer;

        fn hash(header: &Header) -> [u8; 32] {
            let mut unhashed = *header;
            unhashed.id.hash = [0; 32];
            spread(mix(&proposal_bytes::<Self>(&unhashed)))
        }

        fn commit(body: &Vec<u8>) -> ([u8; 32], u32) {
            (spread(mix(body)), u32::try_from(body.len()).expect("small"))
        }

        fn tx_id(tx: &Tx) -> u64 {
            Sim::tx_id(tx)
        }

        fn tx_size(tx: &Tx) -> u32 {
            Sim::tx_size(tx)
        }

        fn write_body(body: &Vec<u8>, out: &mut Vec<u8>) {
            out.extend_from_slice(&u32::try_from(body.len()).expect("small").to_le_bytes());
            out.extend_from_slice(body);
        }

        fn read_body(_: &Header, input: &mut &[u8]) -> Option<Vec<u8>> {
            let (length, rest) = input.split_first_chunk::<4>()?;
            let (body, rest) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
            *input = rest;
            Some(body.to_vec())
        }

        fn write_tx_id(id: u64, out: &mut Vec<u8>) {
            Sim::write_tx_id(id, out);
        }

        fn read_tx_id(input: &mut &[u8]) -> Option<u64> {
            Sim::read_tx_id(input)
        }

        fn write_tx(tx: &Tx, out: &mut Vec<u8>) {
            Sim::write_tx(tx, out);
        }

        fn read_tx(input: &mut &[u8]) -> Option<Tx> {
            Sim::read_tx(input)
        }

        fn write_signature(signature: &u64, out: &mut Vec<u8>) {
            out.extend_from_slice(&signature.to_le_bytes());
        }

        fn read_signature(input: &mut &[u8]) -> Option<u64> {
            let (word, rest) = input.split_first_chunk::<8>()?;
            *input = rest;
            Some(u64::from_le_bytes(*word))
        }
    }

    impl Host<Signing> for Signer {
        fn genesis(&self) -> [u8; 32] {
            self.genesis
        }

        fn own(&self, epoch: u64) -> Option<usize> {
            Some(self.key + self.shift * usize::try_from(epoch).expect("small"))
        }

        fn sign(&mut self, message: &[u8]) -> u64 {
            mix(message) ^ self.key as u64
        }

        fn verify(&self, epoch: u64, minter: usize, message: &[u8], signature: &u64) -> bool {
            minter
                .checked_sub(self.shift * usize::try_from(epoch).expect("small"))
                .is_some_and(|key| *signature == mix(message) ^ key as u64)
        }

        fn validate(&mut self, _: &Header, body: &Vec<u8>) -> bool {
            body.first() != Some(&0)
        }

        fn trivial(&mut self, _: &Header) -> Option<Vec<u8>> {
            Some(Vec::new())
        }

        fn admit(&mut self, _: &Tx) -> bool {
            true
        }
    }

    /// The [`Signing`] chain of node `own`, which knows of `epoch` alone, with peers `PEER` and `OTHER`.
    fn signing(own: usize, epoch: Arc<Epoch>) -> Chain<usize, Signing> {
        signing_as(signer(own), epoch)
    }

    /// The [`Signing`] chain of the node of `host`, which knows of `epoch` alone, with peers `PEER` and `OTHER`.
    fn signing_as(host: Signer, epoch: Arc<Epoch>) -> Chain<usize, Signing> {
        let history = Arc::new(History::default());
        history.insert(Arc::clone(&epoch));
        let mut chain = Chain::with_host(history, epoch, RULES, host);
        chain.set_peers([PEER, OTHER]);
        chain
    }

    /// The block of `body` that `minter` proposes in round 1 of epoch 1 on genesis, and its signature of it.
    fn minted(minter: usize, body: &[u8]) -> (Header, u64) {
        let (commitment, size) = Signing::commit(&body.to_vec());
        let mut header = Header {
            id: id(1, minter),
            parent: GENESIS,
            size,
            time: Some(0),
            last: false,
            body: commitment,
        };
        header.id.hash = Signing::hash(&header);
        let signature = signer(minter).sign(&proposal_bytes::<Signing>(&header));
        (header, signature)
    }

    /// Votes of `signers`, in order, for `vote`, each signed by its signer.
    fn signed_votes(vote: Vote, signers: &[usize]) -> Message<Signing> {
        let message = vote_bytes::<Signing>(&vote);
        Message::Votes {
            vote,
            signed: Signed {
                signers: bits(signers),
                signatures: signers
                    .iter()
                    .map(|&minter| signer(minter).sign(&message))
                    .collect(),
            },
        }
    }

    /// A block answer of the block of `header` and `body`.
    fn answer(header: Header, body: &[u8]) -> Message<Signing> {
        Message::Blocks(vec![Block {
            header,
            body: body.to_vec(),
            parent: Signed::default(),
        }])
    }

    /// Whether `out` holds the node's vote for `block`.
    fn votes_for(out: &[Out<usize, Signing>], block: Id) -> bool {
        out.iter().any(|out| {
            matches!(out, Out::To(_, Message::Votes { vote, .. }) if *vote == notarize(block))
        })
    }

    #[test]
    fn messages_of_a_hashing_chain_come_back_as_they_went() {
        let (header, signature) = minted(0, b"block");
        for message in [
            Message::Proposal(header, signature),
            Message::Announcement(header),
            signed_votes(notarize(header.id), &[0, 2]),
            answer(header, b"block"),
            Message::Headers(vec![Proven {
                header,
                signed: Signed::default(),
            }]),
            Message::Status {
                tip: header.id,
                held: GENESIS,
                session: 1,
                round: 2,
            },
        ] {
            assert_eq!(Message::decode(&message.encode()), Some(message));
        }
    }

    #[test]
    fn a_proposal_not_signed_by_its_leader_is_dropped() {
        let mut chain = signing(5, led(1, &THREE, &[0]));
        let (header, signature) = minted(0, b"block");
        assert_eq!(
            chain.take(PEER, Message::Proposal(header, signature ^ 1)),
            []
        );
        let proposal = Message::Proposal(header, signature);
        assert_eq!(
            chain.take(PEER, proposal.clone()),
            [Out::PassOn {
                message: proposal,
                from: PEER
            }]
        );
    }

    #[test]
    fn votes_with_a_signature_not_their_minters_count_for_none() {
        let mut chain = signing(2, epoch(&THREE));
        let vote = skip(1, 1);
        let mut forged = signed_votes(vote, &[0, 1]);
        if let Message::Votes { signed, .. } = &mut forged {
            signed.signatures[1] ^= 1;
        }
        assert_eq!(chain.take(PEER, forged), []);
        assert!(chain.share(&vote) < f64::EPSILON);
        chain.take(PEER, signed_votes(vote, &[0]));
        assert!((chain.share(&vote) - 1.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn a_header_not_bearing_its_hash_is_dropped() {
        let mut chain = signing(1, led(1, &THREE, &[0]));
        let (mut header, _) = minted(0, b"block");
        header.time = Some(1);
        assert_eq!(chain.take(PEER, Message::Announcement(header)), []);
    }

    #[test]
    fn a_block_whose_body_is_not_the_one_its_header_commits_to_is_dropped() {
        let mut chain = signing(1, led(1, &THREE, &[0]));
        let (header, _) = minted(0, b"block");
        chain.take(PEER, Message::Announcement(header));
        assert!(!votes_for(
            &chain.take(PEER, answer(header, b"other")),
            header.id
        ));
        assert!(votes_for(
            &chain.take(PEER, answer(header, b"block")),
            header.id
        ));
    }

    #[test]
    fn a_block_its_host_finds_invalid_is_never_voted_for() {
        let mut chain = signing(1, led(1, &THREE, &[0]));
        let (header, _) = minted(0, &[0, 1]);
        chain.take(PEER, Message::Announcement(header));
        assert!(!votes_for(
            &chain.take(PEER, answer(header, &[0, 1])),
            header.id
        ));
        assert!(!votes_for(&chain.tick(MINUTE), header.id));
    }

    #[test]
    fn a_leader_signs_its_proposal_and_its_minters_their_votes() {
        let mut chain = signing(0, led(1, &THREE, &[0]));
        let out = chain.mint(b"block".to_vec()).expect("leads");
        let Some(Out::Own(Message::Proposal(header, signature))) = out.first() else {
            panic!("proposed {out:?}");
        };
        assert_eq!(header.id.hash, Signing::hash(header));
        assert_eq!(header.body, Signing::commit(&b"block".to_vec()).0);
        assert!(signer(1).verify(1, 0, &proposal_bytes::<Signing>(header), signature));
        let vote = out.iter().find_map(|out| match out {
            Out::To(_, Message::Votes { vote, signed }) => Some((*vote, signed.clone())),
            _ => None,
        });
        let (vote, signed) = vote.expect("voted for it");
        assert_eq!(signed.signers, bits(&[0]));
        assert!(signer(1).verify(1, 0, &vote_bytes::<Signing>(&vote), &signed.signatures[0]));
    }

    #[test]
    fn a_leader_mints_and_votes_under_its_number_of_the_session() {
        let numbers = [(10, 1.0), (11, 1.0), (12, 1.0)];
        let mut chain = signing_as(
            Signer {
                key: 0,
                shift: 10,
                genesis: [0; 32],
            },
            led(1, &numbers, &[10]),
        );
        let out = chain.mint(b"block".to_vec()).expect("leads");
        let Some(Out::Own(Message::Proposal(header, signature))) = out.first() else {
            panic!("proposed {out:?}");
        };
        assert_eq!(header.id.minter, 10);
        assert!(signer(1).verify(1, 0, &proposal_bytes::<Signing>(header), signature));
        let signed = out.iter().find_map(|out| match out {
            Out::To(_, Message::Votes { signed, .. }) => Some(signed.clone()),
            _ => None,
        });
        assert_eq!(
            signed.expect("voted for it").signers,
            epoch(&numbers).bits([10])
        );
    }

    #[test]
    fn a_vote_is_checked_against_the_minter_of_its_epoch() {
        let numbers = [(10, 1.0), (11, 1.0), (12, 1.0)];
        let mut chain = signing_as(
            Signer {
                key: 5,
                shift: 10,
                genesis: [0; 32],
            },
            epoch(&numbers),
        );
        let vote = skip(1, 1);
        let by = |key: u64| Message::Votes {
            vote,
            signed: Signed {
                signers: epoch(&numbers).bits([11]),
                signatures: vec![mix(&vote_bytes::<Signing>(&vote)) ^ key],
            },
        };
        assert_eq!(chain.take(PEER, by(11)), []);
        assert!(chain.share(&vote) < f64::EPSILON);
        chain.take(PEER, by(1));
        assert!((chain.share(&vote) - 1.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn a_chain_starts_at_its_hosts_genesis() {
        let host = Signer {
            key: 1,
            shift: 0,
            genesis: [7; 32],
        };
        let genesis = Id {
            hash: [7; 32],
            ..GENESIS
        };
        let mut chain = signing_as(host, led(1, &THREE, &[0]));
        assert_eq!(chain.tip(), genesis);
        assert_eq!(chain.finalized(), genesis);

        let (orphan, _) = minted(0, b"block");
        chain.take(PEER, Message::Announcement(orphan));
        assert!(!votes_for(
            &chain.take(PEER, answer(orphan, b"block")),
            orphan.id
        ));

        let mut header = orphan;
        header.parent = genesis;
        header.id.hash = Signing::hash(&header);
        chain.take(PEER, Message::Announcement(header));
        assert!(votes_for(
            &chain.take(PEER, answer(header, b"block")),
            header.id
        ));
    }

    #[test]
    fn a_draft_is_the_header_a_mint_proposes_but_what_its_body_gives() {
        let mut chain = signing(1, led(1, &THREE, &[0]));
        assert_eq!(chain.draft(), Err(Refusal::NotLeader));
        let mut chain = signing(0, led(1, &THREE, &[0]));
        let draft = chain.draft().expect("leads");
        assert_eq!(
            (draft.size, draft.body, draft.id.hash),
            (0, [0; 32], [0; 32])
        );
        let out = chain.mint(b"block".to_vec()).expect("leads");
        let Some(Out::Own(Message::Proposal(header, _))) = out.first() else {
            panic!("proposed {out:?}");
        };
        let (body, size) = Signing::commit(&b"block".to_vec());
        assert_eq!(
            *header,
            Header {
                id: Id {
                    hash: header.id.hash,
                    ..draft.id
                },
                size,
                body,
                ..draft
            }
        );
        assert_eq!(chain.draft(), Err(Refusal::Voted { round: 1 }));
    }
}
