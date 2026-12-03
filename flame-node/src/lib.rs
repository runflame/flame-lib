//! A Flame full node prototype: a `flamed` chain whose blocks and transactions cross deflagation links, by
//! announcement and pull (flame-spec `network/spec.md` RL-2, RL-3, SY-3).
//!
//! Not there yet: who mints (one node mints on a timer, as the devnet does), forks and reorganizations, sync by
//! headers and snapshots (SY-1, SY-2, SY-4), Bitcoin, and weights for peers (NW-7).

pub mod exchange;
mod node;
pub mod wire;

pub use node::{FullNode, Settings};
