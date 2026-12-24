//! `flamed`, the Flame node: its chain store (`flamestore`) run by Simplex BFT (deflagation's `deflagation-bft`) over
//! deflagation links over QUIC, as a daemon (`flamed run`, module `daemon`) that one `flamed.toml` describes (module
//! `config`). It serves wallets the store's JSON-RPC.
//!
//! With the feature `btc-embedded`, on by default, the node follows Bitcoin itself (module `bitcoin`): each Bitcoin
//! block begins a BFT session of the seal chains' minters (module `sessions`), and its blocks carry the entries it
//! dials (module `peering`); the layout of those entries is not settled, so the embedded Bitcoin node takes a reader
//! for them, and the daemon gives it none. Without a Bitcoin node, the node has no sessions and only links.
//!
//! Blocks are flamechain blocks named by their flamechain id, minters sign with starsig (modules `flame`, `minters`);
//! `flamestore` takes a block once it is final.
//!
//! Not there yet: a restart resumes BFT from genesis, Bitcoin reorgs leave the sessions already begun, a block's
//! Bitcoin anchor is not checked, and peers are not weighed by what BFT sees of them (NW-7).

#[cfg(feature = "btc-embedded")]
pub mod bitcoin;
pub mod config;
pub mod daemon;
pub mod flame;
pub mod minters;
mod node;
pub mod peering;
pub mod sessions;
pub mod snapshots;

pub use node::{FullNode, Settings};
