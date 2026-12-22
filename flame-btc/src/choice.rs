//! Fork choice: the selected Flame tip under the seals on Bitcoin (flame-spec `consensus/seal-chain.md`, "Weight
//! arithmetic", "Minimum weight" and "Fork choice"). Pure: the caller hands the headers it accepted, each block's
//! direct weight and which blocks it fully validated.
//!
//! - **Headers.** Those linked to genesis: each names its parent's hash and is one height above it. A header that does
//!   not link is left out, its weight with it. Timestamp checks belong to accepting a header, before it gets here.
//! - **Direct weight** `W(B)`, in units of [`Q`] per height: the timely seals for the block's height and hash, as
//!   [`weight`] of their summed voting power over the height's scheduled total. A weight keyed by another height than
//!   the block's counts for nothing. Genesis weighs nothing.
//! - **Support** `S(B)`: `W(B)` plus the support of every linked child, across all forks, validated or not. A block
//!   qualifies when its support reaches [`MIN_WEIGHT`].
//! - **The tip.** Among blocks whose whole path from genesis is validated, an eligible tip qualifies and has no
//!   qualifying child in that set. Genesis stands in when no successor does. The tip is the eligible one of greatest
//!   score, the sum of direct weights along its path; an equal score goes to the lower tip hash, compared byte by byte
//!   in `SEAL` field order.

use std::collections::{HashMap, HashSet};

/// The weight of one fully sealed height.
pub const Q: u64 = 100_000;

/// The support a block needs to qualify: one full height.
pub const MIN_WEIGHT: u64 = Q;

/// A Flame header, as fork choice sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Its hash.
    pub hash: [u8; 32],
    /// Its parent's hash; not read for genesis.
    pub parent: [u8; 32],
    /// Its target Bitcoin height.
    pub height: u32,
}

/// Each block's direct weight, by its height and hash.
pub type Weights = HashMap<(u32, [u8; 32]), u64>;

/// The direct weight of a block whose timely seals sum to `sealed` voting power at a height whose scheduled total is
/// `scheduled`: `floor(Q × sealed / scheduled)`, zero when nothing is scheduled.
#[must_use]
pub fn weight(sealed: u64, scheduled: u64) -> u64 {
    if scheduled == 0 {
        return 0;
    }
    let units = u128::from(Q) * u128::from(sealed) / u128::from(scheduled);
    u64::try_from(units).unwrap_or(u64::MAX)
}

/// The selected tip: among `headers` linked to `genesis`, under `weights`, with only the blocks in `validated` (and
/// genesis) counted as fully validated.
#[must_use]
pub fn tip(
    genesis: &Header,
    headers: &[Header],
    weights: &Weights,
    validated: &HashSet<[u8; 32]>,
) -> [u8; 32] {
    let mut children: HashMap<[u8; 32], Vec<&Header>> = HashMap::new();
    let mut seen = HashSet::from([genesis.hash]);
    for header in headers {
        if seen.insert(header.hash) {
            children.entry(header.parent).or_default().push(header);
        }
    }
    // The linked headers, parents before children, and each one's linked children: heights only grow along a link,
    // so no walk comes back.
    let mut linked = vec![genesis];
    let mut below: HashMap<[u8; 32], Vec<&Header>> = HashMap::new();
    let mut next = 0;
    while let Some(parent) = linked.get(next).copied() {
        next += 1;
        let kids: Vec<&Header> = children
            .get(&parent.hash)
            .into_iter()
            .flatten()
            .copied()
            .filter(|child| parent.height.checked_add(1) == Some(child.height))
            .collect();
        linked.extend(&kids);
        below.insert(parent.hash, kids);
    }
    let direct = |header: &Header| {
        if header.hash == genesis.hash {
            0
        } else {
            weights
                .get(&(header.height, header.hash))
                .copied()
                .unwrap_or(0)
        }
    };

    let mut support: HashMap<[u8; 32], u64> = HashMap::new();
    for header in linked.iter().rev() {
        let descendants: u64 = below[&header.hash]
            .iter()
            .map(|child| support[&child.hash])
            .sum();
        support.insert(header.hash, direct(header).saturating_add(descendants));
    }
    let qualifies = |header: &Header| support[&header.hash] >= MIN_WEIGHT;

    // Down the validated paths from genesis, which stands in as qualifying.
    let mut best = (0, genesis.hash);
    let mut open = vec![(genesis, 0u64)];
    while let Some((header, score)) = open.pop() {
        let mut qualifying_child = false;
        for child in &below[&header.hash] {
            if validated.contains(&child.hash) && qualifies(child) {
                qualifying_child = true;
                open.push((child, score.saturating_add(direct(child))));
            }
        }
        if !qualifying_child && (score > best.0 || (score == best.0 && header.hash < best.1)) {
            best = (score, header.hash);
        }
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u32 = 100;

    fn h(name: &str) -> [u8; 32] {
        let mut hash = [0; 32];
        hash[..name.len()].copy_from_slice(name.as_bytes());
        hash
    }

    fn header(name: &str, parent: &str, height: u32) -> Header {
        Header {
            hash: h(name),
            parent: h(parent),
            height,
        }
    }

    fn genesis() -> Header {
        header("G", "", G)
    }

    /// Picks the tip over `chain`, each `(name, parent, height, percent of the height)`, with the blocks in
    /// `unvalidated` not validated and every other one validated.
    fn pick(chain: &[(&str, &str, u32, u64)], unvalidated: &[&str]) -> [u8; 32] {
        let headers: Vec<_> = chain
            .iter()
            .map(|&(name, parent, height, _)| header(name, parent, height))
            .collect();
        let weights = chain
            .iter()
            .map(|&(name, _, height, percent)| ((height, h(name)), weight(percent, 100)))
            .collect();
        let validated = chain
            .iter()
            .map(|&(name, ..)| name)
            .filter(|name| !unvalidated.contains(name))
            .map(h)
            .collect();
        tip(&genesis(), &headers, &weights, &validated)
    }

    #[test]
    fn a_weight_sums_voting_power_before_rounding_down() {
        assert_eq!(weight(1, 3), 33_333, "one of three equal burns");
        assert_eq!(weight(3, 3), Q, "three equal burns together");
        assert_eq!(weight(23_456, 100_000), 23_456, "units of 0.001%");
        assert_eq!(weight(5, 0), 0, "nothing scheduled");
        assert_eq!(weight(u64::MAX, u64::MAX), Q, "no overflow");
    }

    #[test]
    fn an_unsealed_parent_of_two_half_sealed_children_is_selected() {
        // The spec's "Unsealed tip": B and C stay pending; together they qualify A.
        let chain = [
            ("P", "G", G + 1, 100),
            ("A", "P", G + 2, 0),
            ("B", "A", G + 3, 50),
            ("C", "A", G + 3, 50),
        ];
        assert_eq!(pick(&chain, &[]), h("A"));
    }

    #[test]
    fn competing_tips_go_to_the_greater_score_and_a_new_seal_turns_them() {
        // The spec's "Competing tips".
        let mut chain = vec![
            ("P", "G", G + 1, 100),
            ("A", "P", G + 2, 25),
            ("B", "A", G + 3, 75),
            ("X", "P", G + 2, 75),
            ("Y", "X", G + 3, 25),
        ];
        assert_eq!(pick(&chain, &[]), h("X"), "B and Y pending; X adds 75");
        chain.push(("C", "B", G + 4, 25));
        assert_eq!(pick(&chain, &[]), h("B"), "B qualifies; P → A → B adds 100");
    }

    #[test]
    fn a_parent_stays_the_tip_until_its_qualifying_child_is_validated() {
        let chain = [("P", "G", G + 1, 100), ("A", "P", G + 2, 100)];
        assert_eq!(pick(&chain, &["A"]), h("P"), "A's body missing");
        assert_eq!(pick(&chain, &[]), h("A"));
    }

    #[test]
    fn a_block_qualifies_on_its_descendants_rounded_down_one_by_one() {
        let exactly = [("A", "G", G + 1, 60), ("B", "A", G + 2, 40)];
        assert_eq!(pick(&exactly, &[]), h("A"), "60,000 + 40,000");
        let short = [("A", "G", G + 1, 60), ("B", "A", G + 2, 39)];
        assert_eq!(pick(&short, &[]), h("G"), "99,000: genesis");
    }

    #[test]
    fn with_no_block_qualifying_genesis_is_the_tip() {
        assert_eq!(pick(&[], &[]), h("G"));
        let chain = [("A", "G", G + 1, 99)];
        assert_eq!(pick(&chain, &[]), h("G"));
    }

    #[test]
    fn an_equal_score_goes_to_the_lower_tip_hash() {
        let chain = [("B", "G", G + 1, 100), ("A", "G", G + 1, 100)];
        assert_eq!(pick(&chain, &[]), h("A"));
        let deeper = [
            ("B", "G", G + 1, 100),
            ("A", "G", G + 1, 50),
            ("C", "A", G + 2, 50),
            ("D", "C", G + 3, 50),
        ];
        assert_eq!(
            pick(&deeper, &[]),
            h("B"),
            "B and C both score 100,000; B < C"
        );
    }

    #[test]
    fn a_header_that_does_not_link_counts_for_nothing() {
        let skips = [("A", "G", G + 2, 100)];
        assert_eq!(pick(&skips, &[]), h("G"), "not one height above its parent");
        let orphan = [("A", "Z", G + 1, 100)];
        assert_eq!(pick(&orphan, &[]), h("G"), "an unknown parent");
        let supports = [("A", "G", G + 1, 50), ("B", "A", G + 3, 50)];
        assert_eq!(
            pick(&supports, &[]),
            h("G"),
            "its weight supports no parent"
        );
    }

    #[test]
    fn a_weight_at_another_height_than_the_blocks_counts_for_nothing() {
        let headers = [header("A", "G", G + 1)];
        let weights = Weights::from([((G + 2, h("A")), Q)]);
        let validated = HashSet::from([h("A")]);
        assert_eq!(tip(&genesis(), &headers, &weights, &validated), h("G"));
    }

    #[test]
    fn a_block_under_an_unvalidated_ancestor_is_no_tip() {
        let chain = [
            ("A", "G", G + 1, 100),
            ("B", "A", G + 2, 100),
            ("C", "B", G + 3, 100),
        ];
        assert_eq!(pick(&chain, &["B"]), h("A"), "C validated, its path not");
    }

    #[test]
    fn support_counts_unvalidated_descendants_on_every_fork_once() {
        let twice = [
            ("A", "G", G + 1, 40),
            ("B", "A", G + 2, 30),
            ("C", "A", G + 2, 29),
            ("C", "A", G + 2, 29),
        ];
        assert_eq!(pick(&twice, &["B", "C"]), h("G"), "a header counted once");
        let forks = [
            ("A", "G", G + 1, 40),
            ("B", "A", G + 2, 30),
            ("C", "A", G + 2, 30),
        ];
        assert_eq!(pick(&forks, &["B", "C"]), h("A"));
    }

    #[test]
    fn a_heavier_branch_revealed_later_wins_over_a_tip_still_eligible() {
        let mut chain = vec![("A", "G", G + 1, 100), ("B", "A", G + 2, 100)];
        assert_eq!(pick(&chain, &[]), h("B"));
        chain.extend([
            ("X", "G", G + 1, 100),
            ("Y", "X", G + 2, 100),
            ("Z", "Y", G + 3, 100),
        ]);
        assert_eq!(pick(&chain, &[]), h("Z"));
    }
}
