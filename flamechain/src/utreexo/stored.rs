//! The forest kept whole, node by node, in a store: what a full node proves its leaves from.
//!
//! Each node is kept once, by hash, with its level, its children and its parent. A block's update moves whole
//! subtrees about, but a subtree that moves keeps its nodes: only its top gets a new parent. So an update writes the
//! nodes it made and removes those it spent, about one per changed node per level, however many leaves the forest
//! has. A proof is read off the store when asked for, by walking up from the leaf.
//!
//! The store follows the [`Catchup`] of each update, so the shape of the forest is decided only where consensus
//! decides it.

use std::collections::HashMap;
use std::convert::Infallible;

use merkle::{Hash, Hasher, MerkleItem, Path};

use super::forest::{Catchup, Forest, Proof};

/// One node of a stored forest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredNode {
    /// Its level: 0 for a leaf.
    pub level: u8,
    /// Its children's hashes, left then right; none for a leaf.
    pub children: Option<(Hash, Hash)>,
    /// Its parent's hash; none for a root.
    pub parent: Option<Hash>,
}

/// Where a stored forest keeps its nodes, by hash.
pub trait NodeStore {
    /// What the store fails with.
    type Error;

    /// The node of this hash, if the store has it.
    fn node(&self, hash: &Hash) -> Result<Option<StoredNode>, Self::Error>;

    /// Keeps `node` under `hash`, in place of what was there.
    fn put_node(&mut self, hash: Hash, node: StoredNode) -> Result<(), Self::Error>;

    /// Forgets the node of this hash, if there is one.
    fn remove_node(&mut self, hash: &Hash) -> Result<(), Self::Error>;
}

impl NodeStore for HashMap<Hash, StoredNode> {
    type Error = Infallible;

    fn node(&self, hash: &Hash) -> Result<Option<StoredNode>, Infallible> {
        Ok(self.get(hash).copied())
    }

    fn put_node(&mut self, hash: Hash, node: StoredNode) -> Result<(), Infallible> {
        self.insert(hash, node);
        Ok(())
    }

    fn remove_node(&mut self, hash: &Hash) -> Result<(), Infallible> {
        self.remove(hash);
        Ok(())
    }
}

/// Brings the forest in `store` through one update, of which `catchup` is what normalizing it gave.
///
/// The nodes the update destroyed go: each deleted leaf and every node above it, since each of them hashed the leaf.
/// Then the nodes the update made are kept, and each subtree it kept whole gets its new parent. A store holding part
/// of the forest (a pollard) stays a part of it: whatever it lost goes, and it gains the update's own nodes.
///
/// # Errors
///
/// If the store fails.
pub fn apply<S: NodeStore>(store: &mut S, catchup: &Catchup) -> Result<(), S::Error> {
    for gone in catchup.gone() {
        store.remove_node(gone)?;
    }
    for joined in catchup.joined() {
        let node = match (joined.children, store.node(&joined.hash)?) {
            // A subtree kept whole: its nodes stay, its top moves.
            (None, Some(kept)) => StoredNode {
                parent: joined.parent,
                ..kept
            },
            (children, _) => StoredNode {
                level: joined.level,
                children,
                parent: joined.parent,
            },
        };
        store.put_node(joined.hash, node)?;
    }
    Ok(())
}

/// Keeps in `store` the leaf of `item` and the nodes its `path` in `forest` holds: what a node taking coins from a
/// peer builds its pollard from. False, keeping nothing, if the path does not lead to a root of the forest.
///
/// # Errors
///
/// If the store fails.
pub fn keep<S: NodeStore, M: MerkleItem>(
    store: &mut S,
    forest: &Forest,
    item: &M,
    path: &Path,
    hasher: &Hasher<M>,
) -> Result<bool, S::Error> {
    if forest.verify(item, path, hasher).is_err() {
        return Ok(false);
    }
    let mut at = hasher.leaf(item);
    let mut below = None;
    for (level, (side, neighbor)) in path.iter().enumerate() {
        let (left, right) = side.order(at, *neighbor);
        let parent = hasher.intermediate(&left, &right);
        let level = level as u8;
        let neighbor_children = store.node(neighbor)?.and_then(|node| node.children);
        store.put_node(
            *neighbor,
            StoredNode {
                level,
                children: neighbor_children,
                parent: Some(parent),
            },
        )?;
        store.put_node(
            at,
            StoredNode {
                level,
                children: below,
                parent: Some(parent),
            },
        )?;
        below = Some((left, right));
        at = parent;
    }
    store.put_node(
        at,
        StoredNode {
            level: path.neighbors.len() as u8,
            children: below,
            parent: None,
        },
    )?;
    Ok(true)
}

/// The proof of the leaf of hash `leaf` in `forest`, read from `store`; none if the store does not hold it under one
/// of the forest's roots.
///
/// # Errors
///
/// If the store fails.
pub fn prove<S: NodeStore>(
    store: &S,
    forest: &Forest,
    leaf: &Hash,
) -> Result<Option<Proof>, S::Error> {
    let Some(mut node) = store.node(leaf)? else {
        return Ok(None);
    };
    if node.level != 0 {
        return Ok(None);
    }
    let mut at = *leaf;
    let mut index = 0u64;
    let mut neighbors = Vec::new();
    while let Some(parent) = node.parent {
        let Some(above) = store.node(&parent)? else {
            return Ok(None);
        };
        let Some((left, right)) = above.children else {
            return Ok(None);
        };
        if left == at {
            neighbors.push(right);
        } else if right == at {
            index |= 1 << neighbors.len();
            neighbors.push(left);
        } else {
            return Ok(None);
        }
        at = parent;
        node = above;
    }
    let level = neighbors.len();
    if level > 63 || forest.roots[level] != Some(at) {
        return Ok(None);
    }
    // The trees bigger than this one are to its left.
    let offset = forest.roots[level + 1..]
        .iter()
        .enumerate()
        .filter(|(_, root)| root.is_some())
        .map(|(above, _)| 1u64 << (level + 1 + above))
        .sum::<u64>();
    Ok(Some(Proof::Committed(Path {
        position: offset + index,
        neighbors,
    })))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use merlin::Transcript;

    use super::*;
    use crate::utreexo::utreexo_hasher;

    struct Item(u64);

    impl MerkleItem for Item {
        fn commit(&self, t: &mut Transcript) {
            t.append_u64(b"test_item", self.0);
        }
    }

    /// A small deterministic generator, so a failure replays.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// `catchup` read back from its bytes, which it encodes to again.
    fn round_trip(catchup: &Catchup) -> Catchup {
        use readerwriter::{Decodable, Encodable};
        let bytes = catchup.encode_to_vec();
        let mut rest = &bytes[..];
        let read = Catchup::decode(&mut rest).expect("a catchup's bytes decode");
        assert!(rest.is_empty(), "and nothing is left");
        assert_eq!(read.encode_to_vec(), bytes, "the same bytes again");
        read
    }

    #[test]
    fn a_catchup_cut_short_or_garbled_is_refused_or_read_without_panic() {
        use readerwriter::{Decodable, Encodable};
        let hasher = utreexo_hasher::<Item>();
        let mut work = Forest::new().work_forest();
        for id in 0..13 {
            work.insert(&Item(id), &hasher);
        }
        let (forest, first) = work.normalize(&hasher);
        let proofs: Vec<Proof> = (0..13)
            .map(|id| {
                first
                    .update_proof(&Item(id), Proof::Transient, &hasher)
                    .expect("committed")
            })
            .collect();
        let mut work = forest.work_forest();
        work.delete(&Item(5), proofs[5].clone(), &hasher)
            .expect("deletes");
        work.insert(&Item(13), &hasher);
        let (_, catchup) = work.normalize(&hasher);
        let bytes = catchup.encode_to_vec();
        for end in 0..bytes.len() {
            let mut cut = &bytes[..end];
            assert!(Catchup::decode(&mut cut).is_err(), "cut at {end}");
        }
        let mut rng = Rng(0x5eed);
        for _ in 0..2_000 {
            let mut garbled = bytes.clone();
            let at = rng.below(garbled.len() as u64) as usize;
            garbled[at] ^= 1 << rng.below(8);
            if let Ok(read) = Catchup::decode(&mut &garbled[..]) {
                for (id, proof) in proofs.iter().enumerate() {
                    let _ = read.update_proof(&Item(id as u64), proof.clone(), &hasher);
                }
                let _ = read.joined();
            }
        }
    }

    /// A forest, its live items with their proofs kept up by each catchup, and the same forest stored.
    struct Both {
        hasher: Hasher<Item>,
        forest: Forest,
        proofs: BTreeMap<u64, Proof>,
        store: HashMap<Hash, StoredNode>,
        /// A partial store, once begun, and the live items it is to prove: those it was given, and those made since.
        pollard: Option<HashMap<Hash, StoredNode>>,
        held: BTreeSet<u64>,
        next: u64,
    }

    impl Both {
        fn new() -> Self {
            Self {
                hasher: utreexo_hasher(),
                forest: Forest::new(),
                proofs: BTreeMap::new(),
                store: HashMap::new(),
                pollard: None,
                held: BTreeSet::new(),
                next: 0,
            }
        }

        /// One update: `spend` live items deleted, `make` new ones inserted, and `fleeting` inserted and deleted.
        fn block(&mut self, spend: &[u64], make: u64, fleeting: u64) {
            let mut work = self.forest.work_forest();
            for id in spend {
                let proof = self.proofs.remove(id).expect("a live item");
                work.delete(&Item(*id), proof, &self.hasher)
                    .expect("deletes");
            }
            for _ in 0..make {
                work.insert(&Item(self.next), &self.hasher);
                self.proofs.insert(self.next, Proof::Transient);
                if self.pollard.is_some() {
                    self.held.insert(self.next);
                }
                self.next += 1;
            }
            for _ in 0..fleeting {
                work.insert(&Item(self.next), &self.hasher);
                work.delete(&Item(self.next), Proof::Transient, &self.hasher)
                    .expect("deletes what it just inserted");
                self.next += 1;
            }
            let (forest, catchup) = work.normalize(&self.hasher);
            // Every catchup goes through its bytes, as a node keeping it does, and is used as read back.
            let catchup = round_trip(&catchup);
            for (id, proof) in &mut self.proofs {
                *proof = catchup
                    .update_proof(&Item(*id), proof.clone(), &self.hasher)
                    .expect("catches up");
            }
            apply(&mut self.store, &catchup).expect("a map does not fail");
            if let Some(pollard) = &mut self.pollard {
                apply(pollard, &catchup).expect("a map does not fail");
            }
            self.held.retain(|id| !spend.contains(id));
            self.forest = forest;
        }

        /// That the store proves every live item as the catchups did, and holds nothing else.
        fn check(&self) {
            for (id, proof) in &self.proofs {
                let leaf = self.hasher.leaf(&Item(*id));
                let stored = prove(&self.store, &self.forest, &leaf)
                    .expect("a map does not fail")
                    .expect("a live item is proven");
                assert_eq!(
                    stored.as_path(),
                    proof.as_path(),
                    "item {id}: the proof the catchups kept up"
                );
                self.forest
                    .verify(
                        &Item(*id),
                        stored.as_path().expect("committed"),
                        &self.hasher,
                    )
                    .expect("verifies");
            }
            let whole = self
                .forest
                .roots
                .iter()
                .enumerate()
                .filter(|(_, root)| root.is_some())
                .map(|(level, _)| (1usize << (level + 1)) - 1)
                .sum::<usize>();
            assert_eq!(
                self.store.len(),
                whole,
                "every node of the forest, and only those"
            );
            self.check_pollard();
        }

        /// Gives the pollard, begun if it was not, item `id` from its proof.
        fn give(&mut self, id: u64) {
            let path = self.proofs[&id].as_path().expect("committed").clone();
            let pollard = self.pollard.get_or_insert_with(HashMap::new);
            assert!(
                keep(pollard, &self.forest, &Item(id), &path, &self.hasher)
                    .expect("a map does not fail"),
                "item {id}: a path of the forest"
            );
            self.held.insert(id);
        }

        /// That the pollard proves every item it holds as the whole store does, and holds only nodes of the forest.
        fn check_pollard(&self) {
            let Some(pollard) = &self.pollard else {
                return;
            };
            for id in &self.held {
                let leaf = self.hasher.leaf(&Item(*id));
                let proven = prove(pollard, &self.forest, &leaf)
                    .expect("a map does not fail")
                    .expect("a held item is proven");
                assert_eq!(
                    proven.as_path(),
                    self.proofs[id].as_path(),
                    "item {id}: the pollard's proof"
                );
            }
            for (hash, node) in pollard {
                let whole = self.store.get(hash).expect("a node of the forest");
                assert_eq!((node.level, node.parent), (whole.level, whole.parent));
                assert!(node.children.is_none() || node.children == whole.children);
            }
        }
    }

    #[test]
    fn a_pollard_proves_the_leaves_it_was_given_as_the_whole_forest_does() {
        for seed in 1..=20u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let mut both = Both::new();
            for round in 0..40 {
                if round == 10 {
                    let live: Vec<u64> = both.proofs.keys().copied().collect();
                    for id in live.into_iter().step_by(3) {
                        both.give(id);
                    }
                    both.check();
                }
                let live: Vec<u64> = both.proofs.keys().copied().collect();
                let spend: Vec<u64> = live.into_iter().filter(|_| rng.below(4) == 0).collect();
                both.block(&spend, rng.below(9), rng.below(3));
                both.check();
            }
        }
    }

    #[test]
    fn a_pollard_given_every_leaf_bit_by_bit_is_the_whole_forest() {
        for seed in 1..=20u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
            let mut both = Both::new();
            for _ in 0..10 {
                both.block(&[], rng.below(9), 0);
            }
            both.pollard = Some(HashMap::new());
            let mut round = 0;
            while round < 30 || both.held.len() < both.proofs.len() {
                let missing: Vec<u64> = both
                    .proofs
                    .keys()
                    .filter(|id| !both.held.contains(id))
                    .copied()
                    .collect();
                for id in missing.into_iter().filter(|_| rng.below(3) == 0) {
                    both.give(id);
                }
                let live: Vec<u64> = both.proofs.keys().copied().collect();
                let spend: Vec<u64> = live.into_iter().filter(|_| rng.below(5) == 0).collect();
                both.block(&spend, rng.below(5), rng.below(2));
                both.check();
                round += 1;
            }
            assert_eq!(both.pollard.as_ref(), Some(&both.store), "seed {seed}");
        }
    }

    #[test]
    fn a_path_not_of_the_forest_keeps_nothing() {
        let mut both = Both::new();
        both.block(&[], 8, 0);
        let mut path = both.proofs[&5].as_path().expect("committed").clone();
        let mut pollard = HashMap::new();
        assert!(
            !keep(&mut pollard, &both.forest, &Item(6), &path, &both.hasher)
                .expect("a map does not fail")
        );
        path.neighbors[1] = both.hasher.leaf(&Item(99));
        assert!(
            !keep(&mut pollard, &both.forest, &Item(5), &path, &both.hasher)
                .expect("a map does not fail")
        );
        assert!(pollard.is_empty());
    }

    #[test]
    fn a_stored_forest_proves_every_leaf_as_the_catchups_do() {
        for seed in 1..=20u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let mut both = Both::new();
            for _ in 0..40 {
                let live: Vec<u64> = both.proofs.keys().copied().collect();
                let mut spend = Vec::new();
                for id in live {
                    if rng.below(4) == 0 {
                        spend.push(id);
                    }
                }
                let make = rng.below(9);
                let fleeting = rng.below(3);
                both.block(&spend, make, fleeting);
                both.check();
            }
        }
    }

    #[test]
    fn an_append_only_forest_is_stored_one_leaf_a_block() {
        let mut both = Both::new();
        for _ in 0..70 {
            both.block(&[], 1, 0);
            both.check();
        }
    }

    #[test]
    fn a_spent_leaf_has_no_proof_and_leaves_nothing_behind() {
        let mut both = Both::new();
        both.block(&[], 8, 0);
        both.block(&[3], 0, 0);
        both.check();
        let spent = both.hasher.leaf(&Item(3));
        assert!(
            prove(&both.store, &both.forest, &spent)
                .expect("a map does not fail")
                .is_none()
        );
        both.block(&[0, 1, 2, 4, 5, 6, 7], 0, 0);
        both.check();
        assert!(both.store.is_empty());
    }

    #[test]
    fn a_leaf_spent_in_the_update_that_made_it_is_never_stored() {
        let mut both = Both::new();
        both.block(&[], 0, 3);
        assert!(both.store.is_empty());
        both.block(&[], 2, 2);
        both.check();
    }
}
