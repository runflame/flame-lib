//! The region (AD-5): the freshest record the node holds per link key, and the graph they form.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::time::Duration;

use rand_core::Rng;

use crate::wire::{Record, State};
use crate::{Addresses, Contact, LinkKey, REGION_AGE, REGION_SIZE, shuffle};

/// With more records than this the region is trimmed at once rather than on the next trim.
const HELD_LIMIT: usize = 4 * REGION_SIZE;

/// Records held, by the link key of the node each describes.
#[derive(Debug, Default)]
pub(crate) struct Region {
    held: BTreeMap<LinkKey, Held>,
}

#[derive(Debug)]
struct Held {
    /// `None` for a punchable node.
    addresses: Addresses,
    state: State,
    peers: Vec<LinkKey>,
    /// Its age when it came.
    age: Duration,
    /// When it came.
    at: Duration,
}

impl Held {
    fn age(&self, now: Duration) -> Duration {
        self.age + now.saturating_sub(self.at)
    }
}

impl Region {
    /// Takes a record that came at `now`, unless an older one than [`REGION_AGE`], or older than the one held; of two
    /// as old, the one that came later is fresher.
    pub(crate) fn merge(&mut self, record: Record, now: Duration) {
        let age = Duration::from_secs(record.age.into());
        if age > REGION_AGE
            || self
                .held
                .get(&record.key)
                .is_some_and(|held| held.age(now) < age)
        {
            return;
        }
        self.held.insert(
            record.key,
            Held {
                addresses: record.addresses,
                state: record.state,
                peers: record.peers,
                age,
                at: now,
            },
        );
    }

    /// How many records it holds.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.held.len()
    }

    /// Whether it holds so many records that it must be trimmed at once.
    pub(crate) fn too_large(&self) -> bool {
        self.held.len() > HELD_LIMIT
    }

    /// The nodes whose records say they are open and accept links.
    pub(crate) fn open(&self) -> impl Iterator<Item = Contact> + '_ {
        self.held
            .iter()
            .filter(|(_, held)| held.state == State::Open)
            .filter_map(|(&key, held)| {
                (!held.addresses.is_empty()).then_some(Contact {
                    addresses: held.addresses,
                    key,
                })
            })
    }

    /// Forgets the records older than [`REGION_AGE`] at `now`.
    pub(crate) fn expire(&mut self, now: Duration) {
        self.held.retain(|_, held| held.age(now) <= REGION_AGE);
    }

    /// When the oldest record is first older than [`REGION_AGE`], if it holds any.
    pub(crate) fn expires(&self) -> Option<Duration> {
        self.held
            .values()
            .map(|held| held.at + REGION_AGE.saturating_sub(held.age) + Duration::from_nanos(1))
            .min()
    }

    /// The records of the nodes reachable from `own`, linked to `peers`, with their distance in links, nearest first,
    /// as of `now`; those as near as each other in an order drawn from `rng`, so that no key ranks first.
    pub(crate) fn nearest(
        &self,
        own: &LinkKey,
        peers: &[LinkKey],
        now: Duration,
        rng: &mut (impl Rng + ?Sized),
    ) -> Vec<(usize, Record)> {
        let mut edges: BTreeMap<LinkKey, BTreeSet<LinkKey>> = BTreeMap::new();
        let mut link = |a: LinkKey, b: LinkKey| {
            edges.entry(a).or_default().insert(b);
            edges.entry(b).or_default().insert(a);
        };
        for (&key, held) in &self.held {
            held.peers.iter().for_each(|&peer| link(key, peer));
        }
        let mut distance: BTreeMap<LinkKey, usize> = BTreeMap::new();
        let mut queue = VecDeque::new();
        for &peer in peers {
            if peer != *own && distance.insert(peer, 1).is_none() {
                queue.push_back(peer);
            }
        }
        while let Some(key) = queue.pop_front() {
            let next = distance[&key] + 1;
            for &neighbour in edges.get(&key).into_iter().flatten() {
                if neighbour != *own && !distance.contains_key(&neighbour) {
                    distance.insert(neighbour, next);
                    queue.push_back(neighbour);
                }
            }
        }
        let mut nearest: Vec<(usize, Record)> = self
            .held
            .iter()
            .filter_map(|(&key, held)| {
                let age = u16::try_from(held.age(now).as_secs()).unwrap_or(u16::MAX);
                let record = Record {
                    key,
                    addresses: held.addresses,
                    state: held.state,
                    age,
                    peers: held.peers.clone(),
                };
                Some((*distance.get(&key)?, record))
            })
            .collect();
        shuffle(&mut nearest, rng);
        nearest.sort_by_key(|(distance, _)| *distance);
        nearest
    }

    /// Keeps the [`REGION_SIZE`] nearest records, if there are more; among those as near as each other at the cut,
    /// those drawn from `rng`.
    pub(crate) fn cap(
        &mut self,
        own: &LinkKey,
        peers: &[LinkKey],
        now: Duration,
        rng: &mut (impl Rng + ?Sized),
    ) {
        if self.held.len() > REGION_SIZE {
            let keep: BTreeSet<LinkKey> = self
                .nearest(own, peers, now, rng)
                .into_iter()
                .take(REGION_SIZE)
                .map(|(_, record)| record.key)
                .collect();
            self.held.retain(|key, _| keep.contains(key));
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::collections::BTreeSet;
    use alloc::vec;
    use core::net::SocketAddr;

    use rand::SeedableRng;
    use rand::rngs::StdRng;

    use super::*;

    fn key(i: u8) -> LinkKey {
        [i; 32]
    }

    fn address(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    /// Node `i` at port `i`.
    fn record(i: u8, state: State, age: u16, peers: &[u8]) -> Record {
        Record {
            key: key(i),
            addresses: Addresses::from(address(i.into())),
            state,
            age,
            peers: peers.iter().map(|&p| key(p)).collect(),
        }
    }

    fn states(region: &Region, peers: &[u8], now: Duration) -> Vec<(u8, usize, State)> {
        let peers: Vec<LinkKey> = peers.iter().map(|&p| key(p)).collect();
        region
            .nearest(&key(0), &peers, now, &mut StdRng::seed_from_u64(0))
            .iter()
            .map(|(d, r)| (r.key[0], *d, r.state))
            .collect()
    }

    #[test]
    fn records_older_than_region_age_are_forgotten() {
        let mut region = Region::default();
        region.merge(record(1, State::Open, 50, &[]), Duration::ZERO);
        region.expire(Duration::from_secs(10));
        assert_eq!(
            states(&region, &[1], Duration::from_secs(10)),
            [(1, 1, State::Open)]
        );
        region.expire(Duration::from_secs(11));
        assert_eq!(states(&region, &[1], Duration::from_secs(11)), []);
    }

    #[test]
    fn the_freshest_record_wins() {
        let mut region = Region::default();
        region.merge(record(1, State::Open, 10, &[]), Duration::ZERO);
        region.merge(record(1, State::Closed, 20, &[]), Duration::ZERO);
        assert_eq!(states(&region, &[1], Duration::ZERO), [(1, 1, State::Open)]);
        region.merge(record(1, State::Closed, 5, &[]), Duration::ZERO);
        assert_eq!(
            states(&region, &[1], Duration::ZERO),
            [(1, 1, State::Closed)]
        );
        region.merge(record(1, State::Burdened, 5, &[]), Duration::ZERO);
        assert_eq!(
            states(&region, &[1], Duration::ZERO),
            [(1, 1, State::Burdened)]
        );
    }

    #[test]
    fn a_node_that_moved_is_known_by_its_key_at_its_new_address() {
        let mut region = Region::default();
        region.merge(record(1, State::Open, 5, &[]), Duration::ZERO);
        region.merge(
            Record {
                addresses: Addresses::from(address(7)),
                ..record(1, State::Open, 0, &[])
            },
            Duration::ZERO,
        );
        let open: Vec<Contact> = region.open().collect();
        assert_eq!(
            open,
            [Contact {
                addresses: Addresses::from(address(7)),
                key: key(1)
            }]
        );
    }

    #[test]
    fn a_node_with_no_address_is_not_dialed_from_the_region() {
        let mut region = Region::default();
        region.merge(
            Record {
                addresses: Addresses::NONE,
                ..record(1, State::Open, 0, &[])
            },
            Duration::ZERO,
        );
        assert_eq!(region.open().count(), 0);
    }

    #[test]
    fn nearer_records_come_first_and_unreachable_ones_not_at_all() {
        let mut region = Region::default();
        region.merge(record(3, State::Open, 0, &[2]), Duration::ZERO);
        region.merge(record(1, State::Closed, 0, &[0, 2]), Duration::ZERO);
        region.merge(record(2, State::Closed, 0, &[1, 3]), Duration::ZERO);
        region.merge(record(9, State::Open, 0, &[8]), Duration::ZERO);
        let expected = vec![
            (1, 1, State::Closed),
            (2, 2, State::Closed),
            (3, 3, State::Open),
        ];
        assert_eq!(states(&region, &[1], Duration::ZERO), expected);
    }

    #[test]
    fn records_as_near_as_each_other_come_in_an_order_drawn_at_random_after_nearer_ones() {
        let mut region = Region::default();
        for i in 1..=8 {
            region.merge(record(i, State::Open, 0, &[]), Duration::ZERO);
        }
        region.merge(record(9, State::Open, 0, &[1]), Duration::ZERO);
        let peers: Vec<LinkKey> = (1..=8).map(key).collect();
        let mut first = BTreeSet::new();
        for seed in 0..64 {
            let nearest = region.nearest(
                &key(0),
                &peers,
                Duration::ZERO,
                &mut StdRng::seed_from_u64(seed),
            );
            first.insert(nearest[0].1.key[0]);
            assert_eq!(nearest.last().map(|(d, r)| (*d, r.key[0])), Some((2, 9)));
        }
        assert!(first.contains(&1) && first.contains(&8), "{first:?}");
    }

    #[test]
    fn the_records_cut_at_region_size_among_equally_near_ones_are_drawn_at_random() {
        let wide = |i: usize| {
            let mut key = [0; 32];
            key[..8].copy_from_slice(&(i as u64).to_be_bytes());
            key
        };
        let all: Vec<LinkKey> = (1..=REGION_SIZE + 1).map(wide).collect();
        let mut cut: BTreeSet<LinkKey> = BTreeSet::new();
        for seed in 0..64 {
            let mut region = Region::default();
            for &key in &all {
                region.merge(
                    Record {
                        key,
                        ..record(1, State::Open, 0, &[])
                    },
                    Duration::ZERO,
                );
            }
            region.cap(
                &key(0),
                &all,
                Duration::ZERO,
                &mut StdRng::seed_from_u64(seed),
            );
            let kept: Vec<LinkKey> = region.open().map(|contact| contact.key).collect();
            assert_eq!(kept.len(), REGION_SIZE);
            cut.extend(all.iter().filter(|key| !kept.contains(key)));
        }
        // Cut by key, it would be the same record every time.
        assert!(cut.len() > 1, "{cut:?}");
    }
}
