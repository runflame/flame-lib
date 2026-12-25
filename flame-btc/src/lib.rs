//! The Bitcoin node a Flame full node embeds: it follows the Bitcoin chain over P2P and keeps its unspent outputs.
//!
//! What it checks, and what it takes on trust:
//!
//! - **Headers** ([`chain`]): each links to a known parent, carries the target Bitcoin requires there (retargets
//!   included), and meets it. The tip is the header with the most work.
//! - **Blocks** ([`node`]): the Merkle root and the witness commitment match the transactions, and every input spends
//!   an unspent output ([`utxo`]). Blocks are connected along the most-work chain, and disconnected on a reorg, each
//!   with its undo data: the outputs it spent, which compact filters are built from.
//! - **Not checked:** scripts and signatures, amounts, sigop and weight limits, median time, and testnet's special
//!   difficulty rules (BIP94). Flame relies on Bitcoin's own validation (consensus/spec.md IN-5), so this node takes
//!   the chain with the most work as valid in these respects.
//!
//! Everything lives in memory for now: headers, the blocks of the active chain, their undo data, and the unspent
//! outputs. [`p2p`] carries the node over one TCP peer; the node itself does no I/O.
//!
//! [`seal`] reads Flame's seal chains from the blocks the node connects: burns, seals of Flame blocks, BFT keys and
//! peer addresses, the deadline of each height, the weight each Flame block gets, and the minters of each height.
//! [`choice`] picks the Flame tip from those weights.

pub mod chain;
pub mod choice;
#[cfg(feature = "generator")]
pub mod generator;
pub mod node;
pub mod p2p;
pub mod seal;
pub mod utxo;

pub use bitcoin;

pub use chain::{HeaderChain, HeaderError};
pub use node::{BtcNode, Event};
pub use seal::Seals;
pub use utxo::{Coin, Undo, UtxoError, Utxos};
