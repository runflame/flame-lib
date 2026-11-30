use crate::records::BtcBlockRecords;
use crate::{Digest, PublicKey};
use bitcoin::OutPoint;
use btc_integration::watcher::BlockId;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

struct IncludedBurn {
    validator: PublicKey,
    weight: f64,
    active: Range<u64>,
}

pub struct IncludedVote {
    pub block: Digest,
    pub included: u64,
    burns: Vec<usize>,
}

#[derive(Default)]
pub struct Ledger {
    blocks: Vec<BtcBlockRecords>,
    burns: Vec<IncludedBurn>,
    votes: Vec<IncludedVote>,
}

impl Ledger {
    /// `added` are the blocks of one Bitcoin event, oldest first.
    pub fn apply(&mut self, removed: &[BlockId], added: Vec<BtcBlockRecords>) {
        self.blocks.retain(|block| !removed.contains(&block.id));
        self.blocks.extend(added);

        self.burns.clear();
        self.votes.clear();
        // A vote source carries its Burns from one vote to the next.
        let mut sources: BTreeMap<OutPoint, Vec<usize>> = BTreeMap::new();
        for block in &self.blocks {
            for record in &block.burns {
                let burn = &record.burn;
                let start = burn.start_height.max(block.id.height);
                sources.insert(record.source, vec![self.burns.len()]);
                self.burns.push(IncludedBurn {
                    validator: burn.validator.clone(),
                    weight: record.amount.to_sat() as f64 / f64::from(burn.duration),
                    active: start..start + u64::from(burn.duration),
                });
            }
            for record in &block.votes {
                let spent = record.inputs.iter();
                let burns: Vec<usize> = spent
                    .filter_map(|input| sources.remove(input))
                    .flatten()
                    .collect();
                if burns.is_empty() {
                    continue;
                }
                sources.insert(record.source, burns.clone());
                self.votes.push(IncludedVote {
                    block: record.vote.block,
                    included: block.id.height,
                    burns,
                });
            }
        }
    }

    fn active(&self, height: u64) -> impl Iterator<Item = &IncludedBurn> {
        let burns = self.burns.iter();
        burns.filter(move |burn| burn.active.contains(&height))
    }

    pub fn committee(&self, height: u64) -> Vec<PublicKey> {
        let validators: BTreeSet<&PublicKey> =
            self.active(height).map(|burn| &burn.validator).collect();
        validators.into_iter().cloned().collect()
    }

    pub fn has_active_burn(&self, validator: &PublicKey, height: u64) -> bool {
        self.active(height).any(|burn| burn.validator == *validator)
    }

    fn total_voting_weight(&self, height: u64) -> f64 {
        self.active(height).map(|burn| burn.weight).sum()
    }

    pub fn votes(&self) -> &[IncludedVote] {
        &self.votes
    }

    /// The weight of every voted block: the weight of its votes over the
    /// total voting weight at its height. `heights` are the heights of the
    /// Flame blocks the votes may count for.
    pub fn block_weights(&self, heights: &BTreeMap<Digest, u64>) -> BTreeMap<Digest, f64> {
        let mut weights = BTreeMap::new();
        for vote in &self.votes {
            let Some(&height) = heights.get(&vote.block) else {
                continue;
            };
            // A vote included below the height of its block does not count.
            let Some(delay) = vote.included.checked_sub(height) else {
                continue;
            };
            let burns = vote.burns.iter().map(|&burn| &self.burns[burn]);
            let active = burns.filter(|burn| burn.active.contains(&height));
            let weight: f64 = active.map(|burn| burn.weight).sum();
            if weight > 0.0 {
                let share = weight / 2f64.powi(delay as i32) / self.total_voting_weight(height);
                *weights.entry(vote.block).or_default() += share;
            }
        }
        weights
    }
}
