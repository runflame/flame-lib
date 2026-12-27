//! Fork choice: the canonical Flame tip under the seals on Bitcoin (flame-spec `consensus/seal-chain.md`, "Weight
//! arithmetic", "Block eligibility" and "Fork choice"). Pure: the caller hands the headers it accepted, each block's
//! direct weight, which blocks it fully validated and which the seals unlock.
//!
//! - **Headers.** Those linked to genesis: each names its parent's hash and is one height above it. Timestamp checks
//!   belong to accepting a header, before it gets here.
//! - **Direct weight** `W(B)`, in units of [`Q`] per height: the timely seals for the block's height and hash, as
//!   [`weight`] of their summed voting power over the height's scheduled total. A weight keyed by another height than
//!   the block's counts for nothing. Genesis weighs nothing.
//! - **Eligible** is genesis, and a block whose parent is, that is validated, and that the seals unlock
//!   ([`crate::Seals::unlocked`]): it has a majority, or its height's deadline has arrived.
//! - **The tip.** Among eligible blocks of some direct weight, the one of greatest score, the sum of direct weights
//!   along its path; an equal score goes to the lower hash, compared byte by byte in `SEAL` field order. Genesis
//!   stands in when there is none. From it, on through eligible empty successors, as far as they go. Other blocks of
//!   no weight are never the tip.
//!
//! The empty successor of a block, the one the spec derives from its state, is the caller's to derive and hand in,
//! marked [`Header::empty`].

use std::collections::{HashMap, HashSet};

/// The weight of one fully sealed height.
pub const Q: u64 = 100_000;

/// A Flame header, as fork choice sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Its hash.
    pub hash: [u8; 32],
    /// Its parent's hash; not read for genesis.
    pub parent: [u8; 32],
    /// Its Flame height, also the earliest Bitcoin height of its seals.
    pub height: u32,
    /// Whether it is its parent's deterministic empty successor.
    pub empty: bool,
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

/// The canonical tip: among `headers` linked to `genesis`, under `weights`, with only the blocks in `validated` (and
/// genesis) counted as fully validated, and only those `unlocked` tells so by height and hash as unlocked.
#[must_use]
pub fn tip(
    genesis: &Header,
    headers: &[Header],
    weights: &Weights,
    validated: &HashSet<[u8; 32]>,
    unlocked: impl Fn(u32, &[u8; 32]) -> bool,
) -> [u8; 32] {
    let mut children: HashMap<[u8; 32], Vec<&Header>> = HashMap::new();
    let mut seen = HashSet::from([genesis.hash]);
    for header in headers {
        if seen.insert(header.hash) {
            children.entry(header.parent).or_default().push(header);
        }
    }
    // The eligible children of an eligible block: heights only grow along a link, so no walk comes back.
    let eligible = |parent: &Header| -> Vec<&Header> {
        children
            .get(&parent.hash)
            .into_iter()
            .flatten()
            .copied()
            .filter(|child| {
                parent.height.checked_add(1) == Some(child.height)
                    && validated.contains(&child.hash)
                    && unlocked(child.height, &child.hash)
            })
            .collect()
    };

    let mut best = (0, genesis);
    let mut open = vec![(genesis, 0u64)];
    while let Some((parent, score)) = open.pop() {
        for child in eligible(parent) {
            let direct = weights
                .get(&(child.height, child.hash))
                .copied()
                .unwrap_or(0);
            let score = score.saturating_add(direct);
            if direct > 0 && (score > best.0 || (score == best.0 && child.hash < best.1.hash)) {
                best = (score, child);
            }
            open.push((child, score));
        }
    }

    let mut tip = best.1;
    while let Some(next) = eligible(tip).into_iter().find(|child| child.empty) {
        tip = next;
    }
    tip.hash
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

    /// A header; one whose name starts with `0` is its parent's empty successor.
    fn header(name: &str, parent: &str, height: u32) -> Header {
        Header {
            hash: h(name),
            parent: h(parent),
            height,
            empty: name.starts_with('0'),
        }
    }

    fn genesis() -> Header {
        header("G", "", G)
    }

    /// Picks the tip over `chain`, each `(name, parent, height, percent of the height)`, with the deadlines of the
    /// heights through `expired` arrived, the blocks in `unvalidated` not validated and every other one validated.
    fn pick(chain: &[(&str, &str, u32, u64)], expired: u32, unvalidated: &[&str]) -> [u8; 32] {
        let headers: Vec<_> = chain
            .iter()
            .map(|&(name, parent, height, _)| header(name, parent, height))
            .collect();
        let weights: Weights = chain
            .iter()
            .map(|&(name, _, height, percent)| ((height, h(name)), weight(percent, 100)))
            .collect();
        let validated = chain
            .iter()
            .map(|&(name, ..)| name)
            .filter(|name| !unvalidated.contains(name))
            .map(h)
            .collect();
        tip(
            &genesis(),
            &headers,
            &weights,
            &validated,
            |height, hash| height <= expired || weights[&(height, *hash)] > Q / 2,
        )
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
    fn a_block_waits_for_its_majority_or_its_deadline() {
        let half = [("A", "G", G + 1, 50)];
        assert_eq!(pick(&half, G, &[]), h("G"), "exactly half");
        assert_eq!(pick(&half, G + 1, &[]), h("A"), "expired");
        let majority = [("A", "G", G + 1, 51)];
        assert_eq!(pick(&majority, G, &[]), h("A"));
    }

    #[test]
    fn a_majority_waits_for_its_parent_to_be_eligible() {
        let chain = [("A", "G", G + 1, 40), ("B", "A", G + 2, 100)];
        assert_eq!(pick(&chain, G, &[]), h("G"));
        assert_eq!(pick(&chain, G + 1, &[]), h("B"));
    }

    #[test]
    fn the_greatest_score_wins_through_unsealed_blocks_too() {
        let chain = [
            ("A", "G", G + 1, 60),
            ("X", "G", G + 1, 0),
            ("Y", "X", G + 2, 70),
        ];
        assert_eq!(pick(&chain, G, &[]), h("A"), "X waits, and Y on it");
        assert_eq!(pick(&chain, G + 1, &[]), h("Y"));
    }

    #[test]
    fn a_heavier_path_can_be_shorter() {
        let chain = [
            ("A", "G", G + 1, 90),
            ("X", "G", G + 1, 10),
            ("Y", "X", G + 2, 60),
        ];
        assert_eq!(pick(&chain, G + 2, &[]), h("A"));
    }

    #[test]
    fn an_equal_score_goes_to_the_lower_hash() {
        let chain = [("B", "G", G + 1, 50), ("A", "G", G + 1, 50)];
        assert_eq!(pick(&chain, G + 1, &[]), h("A"));
    }

    #[test]
    fn an_unsealed_block_is_no_tip_unless_empty() {
        let chain = [("A", "G", G + 1, 100), ("B", "A", G + 2, 0)];
        assert_eq!(pick(&chain, G + 2, &[]), h("A"));
        let empty = [
            ("A", "G", G + 1, 100),
            ("B", "A", G + 2, 0),
            ("0a", "A", G + 2, 0),
            ("0b", "0a", G + 3, 0),
            ("0c", "0b", G + 4, 0),
        ];
        assert_eq!(
            pick(&empty, G + 3, &[]),
            h("0b"),
            "to the first pending height"
        );
    }

    #[test]
    fn with_nothing_sealed_empty_blocks_follow_genesis() {
        assert_eq!(pick(&[], G, &[]), h("G"));
        assert_eq!(pick(&[("0a", "G", G + 1, 0)], G + 1, &[]), h("0a"));
    }

    #[test]
    fn a_block_that_is_not_validated_holds_back_all_above_it() {
        let chain = [
            ("A", "G", G + 1, 100),
            ("B", "A", G + 2, 100),
            ("C", "B", G + 3, 100),
        ];
        assert_eq!(pick(&chain, G + 3, &["B"]), h("A"));
        assert_eq!(pick(&chain, G + 3, &[]), h("C"));
    }

    #[test]
    fn a_header_that_does_not_link_counts_for_nothing() {
        let skips = [("A", "G", G + 2, 100)];
        assert_eq!(pick(&skips, G + 2, &[]), h("G"), "not one height above");
        let orphan = [("A", "Z", G + 1, 100)];
        assert_eq!(pick(&orphan, G + 1, &[]), h("G"), "an unknown parent");
    }

    #[test]
    fn a_weight_at_another_height_than_the_blocks_counts_for_nothing() {
        let headers = [header("A", "G", G + 1)];
        let weights = Weights::from([((G + 2, h("A")), Q)]);
        let validated = HashSet::from([h("A")]);
        assert_eq!(
            tip(&genesis(), &headers, &weights, &validated, |_, _| true),
            h("G")
        );
    }
}
