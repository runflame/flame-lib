//! Implementation of a utxo accumulator inspired by Tadge Dryja's Utreexo design,
//! with small differences in normalization algorithm.
mod forest;
mod heap;
mod stored;

#[cfg(test)]
mod tests;

// Public API
pub use self::forest::{Catchup, Forest, Proof, UtreexoError, WorkForest};
pub use self::stored::{
    NodeStore, StoredNode, apply as apply_stored, keep as keep_stored, prove as prove_stored,
};
pub use merkle::{Hash, Hasher};

/// Utreexo-labeled hasher for the merkle tree nodes.
pub fn utreexo_hasher<T: merkle::MerkleItem>() -> Hasher<T> {
    Hasher::new(b"flamechain.utreexo")
}
