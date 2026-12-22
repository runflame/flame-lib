//! A stand-in for the mempool: transactions that are a number and a size, announced and pulled as RL-3 has them.
//!
//! A node admits a transaction it made or was brought, unless it holds it already, or knows it from a block of its
//! chain or from having found its pool full, or its pool is full. What it knows that way it forgets after between
//! [`KNOWN_FOR`] and twice as long: by then no peer still announces it, as a transaction spreads in seconds. Every [`TRICKLE`] it announces to all its peers what it admitted
//! since and still holds. Told of a transaction it does not know, it asks the announcer for it, at most
//! [`REQUEST_BYTES`] by the sizes announced and one request to a peer at a time; a transaction asked of one peer is
//! asked of no other until that one answers without it, which drops it from the announcers, or has not answered in
//! [`REASK`], which puts it last among them.
//!
//! It answers a request with the transactions it holds, one answer at a time, and none while its upload is taken by
//! anything, so that the votes behind it wait for one small answer at most; a request it cannot answer is
//! dropped, as nothing in the mesh is queued, and the asker asks again. Blocks go first: a node serving a block
//! answers no request for transactions until the block is out.
//!
//! The peer that brings a transaction new to it brought it first, for the caller to take: a validator gathers the fees
//! of what such peers bring, and every other node gathers the standing of those who bring it.
//!
//! A leader builds its block from its pool, the oldest first, as many as fit. Transactions leave the pool once a block
//! of its tip's chain that it holds carries them; those of a block that lost its height stay, to be minted again.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::mem;
use std::time::Duration;

use crate::chain::{MAX_BLOCK, Message, Out};
use crate::kind::{Host, Kind, Sim, SimNode};

/// A transaction: its number, unique in the cluster, and how many bytes it takes, its signatures among them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Tx {
    /// Its number.
    pub id: u64,
    /// Its size.
    pub size: u32,
}

/// A transaction as an announcement lists it: what it is known by, and its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Listed<I> {
    /// What it is known by.
    pub id: I,
    /// Its size.
    pub size: u32,
}

/// What a block takes beside its transactions: its header and its minter's signature.
pub const BLOCK_BASE: u32 = 250;

/// How often a node announces what it admitted since.
pub const TRICKLE: Duration = Duration::from_secs(1);

/// How long a node waits for an answer to a request for transactions before it asks another announcer.
pub const REASK: Duration = Duration::from_secs(2);

/// The most a request asks for, by the sizes announced: a quarter of a second of a 2 Mbit/s line.
pub const REQUEST_BYTES: u64 = 64 * 1024;

/// The most bytes of transactions a pool holds: one largest block.
pub const POOL_BYTES: u64 = MAX_BLOCK as u64;

/// How long, at the least, a node remembers a transaction it no longer holds or never took, so as not to take it
/// again; at the most twice as long.
pub const KNOWN_FOR: Duration = Duration::from_secs(15);

/// A transaction a node was told of and lacks.
#[derive(Debug)]
struct Want<P> {
    size: u32,
    /// The peers that announced it, the next to ask first.
    announcers: VecDeque<P>,
    /// The peer it is asked of.
    asked: Option<P>,
}

/// A node's mempool, its peers known as `P`, of transactions of the chain of kind `K`.
#[derive(Debug)]
pub struct Mempool<P, K: Kind = Sim> {
    /// What judges the transactions peers bring.
    host: K::Host,
    /// What it holds, in the order it was admitted, by number and admission: one taken out stays until it reaches the
    /// front, or until such entries are as many again as those held.
    queue: VecDeque<(K::TxId, u32)>,
    /// What it holds, by number, and its admission.
    held: HashMap<K::TxId, (K::Tx, u32)>,
    /// The admission the next admitted takes.
    next: u32,
    /// How many bytes it holds.
    bytes: u64,
    /// What it knows and does not hold, heard of since it last turned over.
    known: HashSet<K::TxId>,
    /// What it knows and does not hold, heard of in the turn before.
    older: HashSet<K::TxId>,
    /// What it was told of and lacks.
    wanted: BTreeMap<K::TxId, Want<P>>,
    /// The request to each peer not answered yet, and when to give up on it.
    asks: BTreeMap<P, (Vec<K::TxId>, Duration)>,
    /// What it admitted and has not announced yet.
    fresh: Vec<Listed<K::TxId>>,
    /// When it is to announce them.
    announce_at: Option<Duration>,
    /// Until when its upload is taken.
    upload_until: Duration,
    /// The peers that brought a transaction first, one entry each, for the caller to take.
    firsts: Vec<P>,
    /// The time, as of the last tick.
    now: Duration,
    /// When it last turned over what it knows.
    turned: Duration,
}

impl<P> Default for Mempool<P, Sim> {
    fn default() -> Self {
        Self::with_host(SimNode::default())
    }
}

impl<P: Copy + Ord + Hash> Mempool<P, Sim> {
    /// An empty pool of the simulator's transactions.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl<P, K: Kind> Mempool<P, K> {
    /// An empty pool, whose `host` judges the transactions peers bring.
    #[must_use]
    pub fn with_host(host: K::Host) -> Self {
        Self {
            host,
            queue: VecDeque::new(),
            held: HashMap::new(),
            next: 0,
            bytes: 0,
            known: HashSet::new(),
            older: HashSet::new(),
            wanted: BTreeMap::new(),
            asks: BTreeMap::new(),
            fresh: Vec::new(),
            announce_at: None,
            upload_until: Duration::ZERO,
            firsts: Vec::new(),
            now: Duration::ZERO,
            turned: Duration::ZERO,
        }
    }
}

impl<P: Copy + Ord + Hash, K: Kind> Mempool<P, K> {
    /// How many transactions it holds, and how many bytes.
    #[must_use]
    pub fn held(&self) -> (usize, u64) {
        (self.held.len(), self.bytes)
    }

    /// Whether it holds transaction `id`.
    #[must_use]
    pub fn holds(&self, id: K::TxId) -> bool {
        self.held.contains_key(&id)
    }

    /// Whether it holds or knows transaction `id`.
    fn knows(&self, id: K::TxId) -> bool {
        self.holds(id) || self.known.contains(&id) || self.older.contains(&id)
    }

    /// Remembers transaction `id`, which it does not hold, from now on.
    fn remember(&mut self, id: K::TxId) {
        self.known.insert(id);
    }

    /// The transaction it holds of number `id`.
    fn tx(&self, id: K::TxId) -> Option<K::Tx> {
        self.held.get(&id).map(|(tx, _)| tx.clone())
    }

    /// What it holds, the oldest first.
    fn oldest_first(&self) -> impl Iterator<Item = &K::Tx> + '_ {
        self.queue.iter().filter_map(|&(id, admission)| {
            self.held
                .get(&id)
                .filter(|&&(_, admitted)| admitted == admission)
                .map(|(tx, _)| tx)
        })
    }

    /// Drops from the queue what it no longer holds: at the front, and all once they are as many as those held.
    fn trim(&mut self) {
        let held = &self.held;
        let current = |&(id, admission): &(K::TxId, u32)| {
            held.get(&id)
                .is_some_and(|&(_, admitted)| admitted == admission)
        };
        while self.queue.front().is_some_and(|entry| !current(entry)) {
            self.queue.pop_front();
        }
        if self.queue.len() > 2 * self.held.len() + 64 {
            self.queue.retain(current);
        }
    }

    /// Admits a transaction the node made.
    pub fn make(&mut self, tx: K::Tx) {
        self.admit(tx);
    }

    /// Admits `tx` unless it knows it or the pool is full; whether it did.
    fn admit(&mut self, tx: K::Tx) -> bool {
        let (id, size) = (K::tx_id(&tx), K::tx_size(&tx));
        if self.knows(id) {
            if !self.holds(id) {
                self.remember(id);
            }
            return false;
        }
        self.wanted.remove(&id);
        if self.bytes + u64::from(size) > POOL_BYTES {
            self.remember(id);
            return false;
        }
        self.queue.push_back((id, self.next));
        self.held.insert(id, (tx, self.next));
        self.next = self.next.wrapping_add(1);
        self.bytes += u64::from(size);
        self.fresh.push(Listed { id, size });
        self.announce_at.get_or_insert(self.now + TRICKLE);
        true
    }

    /// Learns from its transport until when its upload is taken.
    pub const fn uploading(&mut self, until: Duration) {
        self.upload_until = until;
    }

    /// The peers that brought a transaction first since last asked, one entry for each transaction.
    pub fn take_firsts(&mut self) -> Vec<P> {
        mem::take(&mut self.firsts)
    }

    /// Takes a message from `from`; returns what to send. Messages of the chain it leaves alone, and transactions its
    /// host does not admit.
    pub fn take(&mut self, from: P, message: Message<K>) -> Vec<Out<P, K>> {
        let mut out = Vec::new();
        match message {
            Message::TxAnnouncement(txs) => {
                for tx in txs {
                    if self.knows(tx.id) {
                        continue;
                    }
                    let want = self.wanted.entry(tx.id).or_insert_with(|| Want {
                        size: tx.size,
                        announcers: VecDeque::new(),
                        asked: None,
                    });
                    if !want.announcers.contains(&from) {
                        want.announcers.push_back(from);
                    }
                }
            }
            Message::TxRequest(ids) => {
                if self.upload_until > self.now {
                    return out;
                }
                let txs = ids.iter().filter_map(|&id| self.tx(id)).collect();
                out.push(Out::To(from, Message::Transactions(txs)));
                // Taken until its transport tells for how long.
                self.upload_until = Duration::MAX;
                return out;
            }
            Message::Transactions(txs) => {
                let asked = self.asks.remove(&from).map(|(ids, _)| ids);
                let ids: HashSet<K::TxId> = txs.iter().map(K::tx_id).collect();
                for tx in txs {
                    if self.host.admit(&tx) && self.admit(tx) {
                        self.firsts.push(from);
                    }
                }
                for id in asked.into_iter().flatten() {
                    if ids.contains(&id) {
                        continue;
                    }
                    if let Some(want) = self.wanted.get_mut(&id) {
                        want.asked = None;
                        want.announcers.retain(|&peer| peer != from);
                    }
                }
            }
            _ => return out,
        }
        self.fetch(&mut out);
        out
    }

    /// Asks for what it lacks: of each peer not asked already, what it announced and no one is asked for, up to
    /// [`REQUEST_BYTES`]. Forgets what no peer announced any longer.
    fn fetch(&mut self, out: &mut Vec<Out<P, K>>) {
        self.wanted.retain(|_, want| !want.announcers.is_empty());
        let mut batches: BTreeMap<P, (Vec<K::TxId>, u64)> = BTreeMap::new();
        for (&id, want) in &mut self.wanted {
            if want.asked.is_some() {
                continue;
            }
            let peer = want.announcers.iter().copied().find(|peer| {
                !self.asks.contains_key(peer)
                    && batches
                        .get(peer)
                        .is_none_or(|(_, bytes)| bytes + u64::from(want.size) <= REQUEST_BYTES)
            });
            if let Some(peer) = peer {
                let (ids, bytes) = batches.entry(peer).or_default();
                ids.push(id);
                *bytes += u64::from(want.size);
                want.asked = Some(peer);
            }
        }
        for (peer, (ids, _)) in batches {
            self.asks.insert(peer, (ids.clone(), self.now + REASK));
            out.push(Out::To(peer, Message::TxRequest(ids)));
        }
    }

    /// Moves to `now`: asks another announcer for what was asked of a peer that has not answered in time, announces
    /// what it admitted once [`TRICKLE`] is up, and forgets what it knew long enough.
    pub fn tick(&mut self, now: Duration) -> Vec<Out<P, K>> {
        self.now = now;
        let mut out = Vec::new();
        let late: Vec<P> = self
            .asks
            .iter()
            .filter(|(_, (_, due))| *due <= now)
            .map(|(&peer, _)| peer)
            .collect();
        for peer in late {
            self.give_up(peer, true);
        }
        self.fetch(&mut out);
        if self.announce_at.is_some_and(|at| at <= now) {
            self.announce_at = None;
            let held = &self.held;
            let fresh: Vec<Listed<K::TxId>> = self
                .fresh
                .drain(..)
                .filter(|tx| held.contains_key(&tx.id))
                .collect();
            for txs in fresh.chunks(usize::from(u16::MAX)) {
                out.push(Out::Own(Message::TxAnnouncement(txs.to_vec())));
            }
        }
        if now >= self.turned + KNOWN_FOR {
            if now >= self.turned + KNOWN_FOR * 2 {
                self.known.clear();
            }
            self.older = mem::take(&mut self.known);
            self.turned = now;
        }
        out
    }

    /// Gives up on the request to `peer`: what it asked for is to be asked of another announcer, `peer` last if
    /// `again`, or never.
    fn give_up(&mut self, peer: P, again: bool) {
        let Some((ids, _)) = self.asks.remove(&peer) else {
            return;
        };
        for id in ids {
            if let Some(want) = self.wanted.get_mut(&id) {
                want.asked = None;
                want.announcers.retain(|&announcer| announcer != peer);
                if again {
                    want.announcers.push_back(peer);
                }
            }
        }
    }

    /// When it is next due a tick: to announce, or to give up on a request.
    #[must_use]
    pub fn next_due(&self) -> Option<Duration> {
        self.asks
            .values()
            .map(|&(_, due)| due)
            .chain(self.announce_at)
            .min()
    }

    /// Forgets the peers no longer `linked`: what was asked of them is asked of another announcer at once.
    pub fn forget_gone(&mut self, linked: impl Fn(&P) -> bool) -> Vec<Out<P, K>> {
        let gone: Vec<P> = self
            .asks
            .keys()
            .copied()
            .filter(|peer| !linked(peer))
            .collect();
        for peer in gone {
            self.give_up(peer, false);
        }
        for want in self.wanted.values_mut() {
            want.announcers.retain(|peer| linked(peer));
        }
        let mut out = Vec::new();
        self.fetch(&mut out);
        out
    }

    /// The transactions of a block of at most `room` bytes: the oldest first, as many as fit.
    #[must_use]
    pub fn build(&self, room: u64) -> Vec<K::Tx> {
        let mut left = room;
        self.oldest_first()
            .filter(|tx| {
                let size = u64::from(K::tx_size(tx));
                let fits = size <= left;
                if fits {
                    left -= size;
                }
                fits
            })
            .cloned()
            .collect()
    }

    /// Takes `txs` out of the pool, a block of its tip's chain carrying them, and keeps them known.
    pub fn included(&mut self, txs: &[K::Tx]) {
        for tx in txs {
            let id = K::tx_id(tx);
            self.remember(id);
            self.wanted.remove(&id);
            if let Some((held, _)) = self.held.remove(&id) {
                self.bytes -= u64::from(K::tx_size(&held));
            }
        }
        self.trim();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn tx(id: u64, size: u32) -> Tx {
        Tx { id, size }
    }

    fn listed(txs: Vec<Tx>) -> Vec<Listed<u64>> {
        txs.into_iter()
            .map(|tx| Listed {
                id: tx.id,
                size: tx.size,
            })
            .collect()
    }

    fn at(secs: f64) -> Duration {
        Duration::from_secs_f64(secs)
    }

    fn requests(out: &[Out<usize>]) -> Vec<(usize, Vec<u64>)> {
        out.iter()
            .filter_map(|out| match out {
                Out::To(peer, Message::TxRequest(ids)) => Some((*peer, ids.clone())),
                _ => None,
            })
            .collect()
    }

    fn announced(out: &[Out<usize>]) -> Vec<Tx> {
        out.iter()
            .flat_map(|out| match out {
                Out::Own(Message::TxAnnouncement(txs)) => {
                    txs.iter().map(|entry| tx(entry.id, entry.size)).collect()
                }
                _ => Vec::new(),
            })
            .collect()
    }

    #[test]
    fn what_a_node_makes_it_announces_to_all_once_the_trickle_is_up_and_once_only() {
        let mut pool = Mempool::<usize>::new();
        pool.tick(at(0.5));
        pool.make(tx(1, 300));
        pool.make(tx(2, 200));
        assert_eq!(pool.next_due(), Some(at(1.5)));
        assert_eq!(announced(&pool.tick(at(1.4))), [] as [Tx; 0]);
        assert_eq!(announced(&pool.tick(at(1.5))), [tx(1, 300), tx(2, 200)]);
        assert_eq!(announced(&pool.tick(at(3.0))), [] as [Tx; 0]);
        assert_eq!(pool.next_due(), None);
    }

    #[test]
    fn a_transaction_announced_is_asked_of_one_announcer_and_one_known_of_none() {
        let mut pool = Mempool::<usize>::new();
        pool.make(tx(1, 300));
        let out = pool.take(
            7,
            Message::TxAnnouncement(listed(vec![tx(1, 300), tx(2, 200)])),
        );
        assert_eq!(requests(&out), [(7, vec![2])]);
        let out = pool.take(8, Message::TxAnnouncement(listed(vec![tx(2, 200)])));
        assert_eq!(requests(&out), [] as [(usize, Vec<u64>); 0]);
        assert_eq!(pool.next_due(), Some(REASK.min(TRICKLE)));
    }

    #[test]
    fn a_peer_is_asked_once_at_a_time_and_for_at_most_a_request_of_bytes() {
        let mut pool = Mempool::<usize>::new();
        let big = u32::try_from(REQUEST_BYTES / 2).expect("small");
        let txs = vec![tx(1, big), tx(2, big), tx(3, big)];
        let out = pool.take(7, Message::TxAnnouncement(listed(txs.clone())));
        assert_eq!(requests(&out), [(7, vec![1, 2])]);
        // Another announcer of all three is asked for the one left.
        let out = pool.take(8, Message::TxAnnouncement(listed(txs)));
        assert_eq!(requests(&out), [(8, vec![3])]);
        let out = pool.take(7, Message::Transactions(vec![tx(1, big), tx(2, big)]));
        assert_eq!(requests(&out), [] as [(usize, Vec<u64>); 0]);
        assert_eq!(pool.held().0, 2);
    }

    #[test]
    fn a_request_is_answered_with_what_the_node_holds_one_answer_at_a_time_and_none_while_uploading()
     {
        let mut pool = Mempool::<usize>::new();
        pool.make(tx(1, 300));
        pool.make(tx(2, 200));
        let out = pool.take(7, Message::TxRequest(vec![2, 9]));
        assert_eq!(out, [Out::To(7, Message::Transactions(vec![tx(2, 200)]))]);
        // The answer takes the upload until the transport tells for how long.
        assert_eq!(
            pool.take(8, Message::TxRequest(vec![1])),
            [] as [Out<usize>; 0]
        );
        pool.uploading(at(1.0));
        pool.tick(at(0.5));
        assert_eq!(
            pool.take(8, Message::TxRequest(vec![1])),
            [] as [Out<usize>; 0]
        );
        pool.tick(at(1.0));
        assert_eq!(
            pool.take(8, Message::TxRequest(vec![1])),
            [Out::To(8, Message::Transactions(vec![tx(1, 300)]))]
        );
    }

    #[test]
    fn what_a_peer_brings_new_is_admitted_announced_and_the_peer_was_first_with_it() {
        let mut pool = Mempool::<usize>::new();
        pool.make(tx(1, 300));
        pool.tick(at(1.0));
        pool.take(7, Message::TxAnnouncement(listed(vec![tx(2, 200)])));
        pool.take(7, Message::Transactions(vec![tx(1, 300), tx(2, 200)]));
        pool.take(8, Message::Transactions(vec![tx(2, 200), tx(3, 100)]));
        assert_eq!(pool.take_firsts(), [7, 8]);
        assert_eq!(pool.take_firsts(), [] as [usize; 0]);
        assert_eq!(announced(&pool.tick(at(2.0))), [tx(2, 200), tx(3, 100)]);
    }

    #[test]
    fn what_a_peer_did_not_answer_in_time_is_asked_of_the_next_announcer() {
        let mut pool = Mempool::<usize>::new();
        pool.take(7, Message::TxAnnouncement(listed(vec![tx(1, 300)])));
        pool.take(8, Message::TxAnnouncement(listed(vec![tx(1, 300)])));
        assert_eq!(requests(&pool.tick(at(1.9))), [] as [(usize, Vec<u64>); 0]);
        assert_eq!(requests(&pool.tick(REASK)), [(8, vec![1])]);
        // The first is asked again after the second.
        assert_eq!(requests(&pool.tick(REASK * 2)), [(7, vec![1])]);
    }

    #[test]
    fn what_an_answer_lacks_is_asked_of_another_announcer_at_once_and_never_again_of_that_peer() {
        let mut pool = Mempool::<usize>::new();
        pool.take(7, Message::TxAnnouncement(listed(vec![tx(1, 300)])));
        pool.take(8, Message::TxAnnouncement(listed(vec![tx(1, 300)])));
        let out = pool.take(7, Message::Transactions(vec![]));
        assert_eq!(requests(&out), [(8, vec![1])]);
        let out = pool.take(8, Message::Transactions(vec![]));
        assert_eq!(requests(&out), [] as [(usize, Vec<u64>); 0]);
        assert_eq!(
            requests(&pool.tick(REASK * 3)),
            [] as [(usize, Vec<u64>); 0]
        );
    }

    #[test]
    fn what_was_asked_of_a_peer_gone_is_asked_of_another_at_once() {
        let mut pool = Mempool::<usize>::new();
        pool.take(7, Message::TxAnnouncement(listed(vec![tx(1, 300)])));
        pool.take(8, Message::TxAnnouncement(listed(vec![tx(1, 300)])));
        assert_eq!(
            requests(&pool.forget_gone(|&peer| peer != 7)),
            [(8, vec![1])]
        );
    }

    #[test]
    fn a_block_takes_the_oldest_first_as_many_as_fit() {
        let mut pool = Mempool::<usize>::new();
        pool.make(tx(5, 300));
        pool.make(tx(3, 500));
        pool.make(tx(4, 100));
        assert_eq!(pool.build(450), [tx(5, 300), tx(4, 100)]);
        assert_eq!(pool.build(10_000), [tx(5, 300), tx(3, 500), tx(4, 100)]);
        assert_eq!(pool.build(50), [] as [Tx; 0]);
    }

    #[test]
    fn what_a_block_carried_leaves_the_pool_and_is_neither_asked_for_nor_taken_again() {
        let mut pool = Mempool::<usize>::new();
        pool.make(tx(1, 300));
        pool.take(7, Message::TxAnnouncement(listed(vec![tx(2, 200)])));
        pool.included(&[tx(1, 300), tx(2, 200)]);
        assert_eq!(pool.held(), (0, 0));
        assert_eq!(announced(&pool.tick(at(1.0))), [] as [Tx; 0]);
        assert_eq!(
            requests(&pool.take(8, Message::TxAnnouncement(listed(vec![tx(2, 200)])))),
            [] as [(usize, Vec<u64>); 0]
        );
        pool.take(8, Message::Transactions(vec![tx(1, 300)]));
        assert_eq!(pool.held(), (0, 0));
        assert_eq!(pool.take_firsts(), [] as [usize; 0]);
    }

    #[test]
    fn a_full_pool_admits_nothing_more() {
        let mut pool = Mempool::<usize>::new();
        let half = u32::try_from(POOL_BYTES / 2).expect("small");
        pool.make(tx(1, half));
        pool.make(tx(2, half));
        pool.make(tx(3, half));
        assert_eq!(pool.held(), (2, 2 * u64::from(half)));
    }

    #[test]
    fn what_it_no_longer_holds_it_forgets_in_time_and_may_take_again() {
        let mut pool = Mempool::<usize>::new();
        pool.make(tx(1, 300));
        pool.included(&[tx(1, 300)]);
        pool.tick(KNOWN_FOR / 2);
        pool.make(tx(1, 300));
        assert_eq!(pool.held().0, 0);
        pool.tick(KNOWN_FOR * 2);
        pool.make(tx(1, 300));
        assert_eq!(pool.held().0, 1);
        assert_eq!(pool.build(10_000), [tx(1, 300)]);
    }

    #[test]
    fn what_it_heard_of_once_it_forgets_between_the_window_and_twice_the_window() {
        let mut pool = Mempool::<usize>::new();
        pool.included(&[tx(1, 300)]);
        pool.tick(KNOWN_FOR);
        pool.included(&[tx(2, 300)]);
        pool.tick(KNOWN_FOR * 2);
        pool.make(tx(1, 300));
        pool.make(tx(2, 300));
        assert_eq!(pool.build(10_000), [tx(1, 300)]);
    }

    #[test]
    fn a_transaction_taken_out_and_admitted_again_is_built_once_in_its_new_place() {
        let mut pool = Mempool::<usize>::new();
        pool.make(tx(1, 300));
        pool.make(tx(2, 200));
        pool.included(&[tx(1, 300)]);
        pool.tick(KNOWN_FOR * 2);
        pool.make(tx(1, 300));
        assert_eq!(pool.build(10_000), [tx(2, 200), tx(1, 300)]);
        assert_eq!(pool.held(), (2, 500));
    }
}
