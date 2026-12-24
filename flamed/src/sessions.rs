//! Sessions from Bitcoin, as flame-spec `seal-chain.md` forms groups: the Bitcoin block of height `H - 2` begins the
//! epoch of the group of height `H`, `G(H)`, numbered `H`, which builds blocks targeting `H` and closes once `H - 1`
//! appears. Its leaders are drawn from that block's hash, its minters are the seal chains' BFT keys with their power
//! (flame-btc's `Seals::members` of `H`).

use std::collections::BTreeMap;

use deflagation_bft::chain::Epoch;

use crate::minters::{Key, Keys};

/// How far ahead of the Bitcoin tip a group builds: `G(H)` builds while Bitcoin is at `H - AHEAD`.
pub const AHEAD: u32 = 2;

/// The height of the group the Bitcoin block of `height` begins.
#[must_use]
pub const fn group(height: u32) -> u32 {
    height + AHEAD
}

/// The epoch of the group of height `group`, begun by the Bitcoin block of `hash`, of `members` and their power,
/// numbered by their place among the keys in order; the keys go into `keys` numbered alike. A key named twice counts
/// its powers together; one of no power is no minter.
pub fn begin(
    keys: &Keys,
    group: u32,
    hash: [u8; 32],
    members: impl IntoIterator<Item = (Key, u64)>,
) -> Epoch {
    let mut powers: BTreeMap<Key, u64> = BTreeMap::new();
    for (key, power) in members {
        *powers.entry(key).or_default() += power;
    }
    powers.retain(|_, power| *power > 0);
    let number = u64::from(group);
    keys.insert(number, powers.keys().copied().collect());
    let (seed, _) = hash.split_first_chunk::<8>().expect("a hash is longer");
    // deflagation's epochs still weigh in floating point.
    #[allow(clippy::cast_precision_loss)]
    let powers = powers
        .into_values()
        .map(|power| power as f64)
        .enumerate()
        .collect();
    Epoch {
        number,
        powers,
        seed: u64::from_le_bytes(*seed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bitcoin_block_of_height_h_minus_two_begins_the_group_of_height_h() {
        assert_eq!(group(10), 12);
    }

    #[test]
    fn a_group_begins_the_epoch_of_its_height_its_minters_numbered_by_key() {
        let keys = Keys::default();
        let mut hash = [0xff; 32];
        hash[..8].copy_from_slice(&42u64.to_le_bytes());
        let epoch = begin(
            &keys,
            7,
            hash,
            [([3; 56], 2), ([1; 56], 4), ([3; 56], 1), ([2; 56], 0)],
        );
        assert_eq!(epoch.number, 7);
        assert_eq!(epoch.seed, 42);
        assert_eq!(epoch.powers, BTreeMap::from([(0, 4.0), (1, 3.0)]));
        assert_eq!(keys.number(7, &[1; 56]), Some(0));
        assert_eq!(keys.number(7, &[3; 56]), Some(1));
        assert_eq!(keys.number(7, &[2; 56]), None, "no power, no minter");
    }
}
