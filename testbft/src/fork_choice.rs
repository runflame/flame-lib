use crate::Digest;
use crate::chain::Chain;
use std::collections::BTreeMap;

fn first_of_height(chain: &Chain, block: Digest, height: u64) -> Digest {
    let down = chain.ancestors(block);
    let same_height = down.take_while(|(_, under)| under.height == height);
    let (first, _) = same_height.last().expect("the block itself");
    first
}

/// The canonical block by the votes: the node builds on it or on a block on
/// top of it.
///
/// Only the greatest height that has votes is looked at. Its voted blocks
/// fall into branches by the first block of that height they stand on. The
/// heaviest branch wins: its votes at this height plus the votes for every
/// block under it. Within the branch the canonical block is the latest one
/// that has at least half of the branch's votes on it or on top of it.
///
/// `weights` are the weights of linked blocks. A tie goes to the smaller
/// hash.
pub fn canonical_block(chain: &Chain, weights: &BTreeMap<Digest, f64>) -> Option<Digest> {
    let height_of = |block: &Digest| chain.get(block).expect("a linked block").height;
    let height = weights.keys().map(height_of).max()?;

    let mut branches: BTreeMap<Digest, Vec<(Digest, f64)>> = BTreeMap::new();
    for (&block, &weight) in weights {
        if height_of(&block) == height {
            let first = first_of_height(chain, block, height);
            branches.entry(first).or_default().push((block, weight));
        }
    }

    let mut heaviest: Option<(f64, f64, Digest)> = None;
    for (&first, votes) in &branches {
        let at_height: f64 = votes.iter().map(|(_, weight)| weight).sum();
        let under = chain.ancestors(first).skip(1);
        let total = under.fold(at_height, |total, (block, _)| {
            total + weights.get(&block).copied().unwrap_or(0.0)
        });
        if heaviest.is_none_or(|(most, ..)| total > most) {
            heaviest = Some((total, at_height, first));
        }
    }
    let (_, at_height, first) = heaviest?;

    // A vote supports its block and every block of this height under it.
    let mut support: BTreeMap<Digest, f64> = BTreeMap::new();
    for &(voted, weight) in &branches[&first] {
        let supported = chain.ancestors(voted);
        for (block, _) in supported.take_while(|(_, under)| under.height == height) {
            *support.entry(block).or_default() += weight;
        }
    }
    // The sums are floats added in different orders.
    let half = at_height / 2.0 - 1e-12;
    let serial_of = |block: &Digest| chain.get(block).expect("a linked block").serial;
    let mut canonical: Option<Digest> = None;
    for (&block, &support) in &support {
        let later = canonical.is_none_or(|latest| serial_of(&block) > serial_of(&latest));
        if support >= half && later {
            canonical = Some(block);
        }
    }
    canonical
}
