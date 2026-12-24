//! `flamestore`, the chain store of a Flame node (`flamed`).
//!
//! One archival chain. It opens a chain from a derived genesis, keeps the
//! Utreexo forest that proves every unspent contract, indexes history by
//! contract and by predicate, all in its database, archives every block it
//! accepts, keeps a mempool, and answers wallets over JSON-RPC 2.0. It makes
//! no blocks: `flamed` hands it the blocks consensus finalized.
//!
//! Everything that exists only because minting is not designed yet — genesis
//! allocations — is behind the `devnet` feature. A build without it can open
//! and serve a chain, and holds no funds it did not get from blocks.
//!
//! The devnet items are gated `#[cfg(any(test, feature = "devnet"))]`, not
//! on the feature alone, so this crate's own tests compile them under a
//! plain `cargo test`.

pub mod cells;
pub mod coins;
pub mod config;
pub mod db;
pub mod genesis;
pub mod history;
pub mod index;
pub mod indexer;
mod inspect;
pub mod node;
pub mod rpc;
pub mod store;
pub mod utxos;

pub use coins::{BlockBytes, CoinBytes, Coins, Taken, TxBytes};
pub use config::{ChainParamsFile, GenesisFile, NodeConfig};
pub use indexer::{CoreBlock, CoreError, CoreIndexer, MockIndexer};
pub use node::{Node, NodeError, ProofStatus, SharedNode, TipInfo, TxStatus};
pub use rpc::{serve, FlamedRpc};
pub use store::BlockStore;

#[cfg(test)]
mod tests;
