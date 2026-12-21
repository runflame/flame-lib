//! What a chain is made of beside what Simplex says of it: the contents of its blocks, its transactions, the
//! signatures of its minters, and the checks only the chain can make.
//!
//! The simulator's chain is [`Sim`]: a block is its size, a transaction its number and size, and nothing is signed or
//! hashed; [`crate::chain::wire_size`] weighs the signatures and contents it leaves out. A real chain hashes its
//! headers, commits to its bodies in them, and signs.

use std::fmt::Debug;
use std::hash::Hash;

use crate::chain::Header;
use crate::mempool::Tx;

/// What a chain is made of: a marker type, its functions pure, serving the wire. What needs the chain's state is its
/// [`Host`]'s.
pub trait Kind: Debug + Clone + Copy + PartialEq + Eq + Default + 'static {
    /// Whether a block is known on the wire by its hash beside its fields, and a header carries the commitment of its
    /// body: a real chain's are; the simulator's blocks are known by their fields alone.
    const HASHED: bool;

    /// A block's contents, beside its header: what a block answer carries.
    type Body: Clone + Debug + PartialEq + Eq;
    /// What a transaction is known by.
    type TxId: Copy + Debug + Eq + Ord + Hash;
    /// A transaction.
    type Tx: Clone + Debug + PartialEq + Eq;
    /// A minter's signature of a vote or a proposal.
    type Signature: Clone + Debug + PartialEq + Eq;
    /// What signs, checks signatures, validates blocks and admits transactions, by the chain's state.
    type Host: Host<Self>;

    /// The hash of `header`, its own left out: what [`crate::chain::Id::hash`] must be.
    fn hash(header: &Header) -> [u8; 32];
    /// The commitment to `body` a header carries, and its size.
    fn commit(body: &Self::Body) -> ([u8; 32], u32);
    /// The number of `tx`.
    fn tx_id(tx: &Self::Tx) -> Self::TxId;
    /// The size of `tx`.
    fn tx_size(tx: &Self::Tx) -> u32;

    /// Writes `body` of a block answer.
    fn write_body(body: &Self::Body, out: &mut Vec<u8>);
    /// Reads the body of the block of `header`.
    fn read_body(header: &Header, input: &mut &[u8]) -> Option<Self::Body>;
    /// Writes a transaction's number.
    fn write_tx_id(id: Self::TxId, out: &mut Vec<u8>);
    /// Reads a transaction's number.
    fn read_tx_id(input: &mut &[u8]) -> Option<Self::TxId>;
    /// Writes a transaction.
    fn write_tx(tx: &Self::Tx, out: &mut Vec<u8>);
    /// Reads a transaction.
    fn read_tx(input: &mut &[u8]) -> Option<Self::Tx>;
    /// Writes a signature.
    fn write_signature(signature: &Self::Signature, out: &mut Vec<u8>);
    /// Reads a signature.
    fn read_signature(input: &mut &[u8]) -> Option<Self::Signature>;
}

/// What a node's chain of kind `K` needs of its state: its secret, the keys of the minters, the state a block is
/// executed against.
pub trait Host<K: Kind> {
    /// The hash of the chain's genesis, the block BFT starts from and never hashes; [`crate::chain::GENESIS`] with it
    /// is where a chain starts.
    fn genesis(&self) -> [u8; 32];
    /// The node's number among the minters of epoch `epoch`, if it is one of them.
    fn own(&self, epoch: u64) -> Option<usize>;
    /// Signs `message` as the node.
    fn sign(&mut self, message: &[u8]) -> K::Signature;
    /// Whether `signature` is that of minter `minter` of epoch `epoch` of `message`.
    fn verify(&self, epoch: u64, minter: usize, message: &[u8], signature: &K::Signature) -> bool;
    /// Whether the block of `header`, its ancestors valid, is valid: its contents executed on its parent's state.
    fn validate(&mut self, header: &Header, body: &K::Body) -> bool;
    /// The body of the trivial closing block of `header`, its size, commitment and hash not set yet: no transactions,
    /// on its parent's state. `None` if the host cannot make it, not having validated the parent.
    fn trivial(&mut self, header: &Header) -> Option<K::Body>;
    /// Whether to take `tx`, brought by a peer, into the pool.
    fn admit(&mut self, tx: &K::Tx) -> bool;
}

/// The simulator's chain: a block is its size, a transaction its number and size; nothing is signed or hashed, and
/// all is valid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sim;

/// The host of the simulator's node of number `.0`, the same in every epoch: it signs nothing and finds all valid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SimNode(pub usize);

impl Kind for Sim {
    const HASHED: bool = false;

    type Body = u32;
    type TxId = u64;
    type Tx = Tx;
    type Signature = ();
    type Host = SimNode;

    fn hash(_: &Header) -> [u8; 32] {
        [0; 32]
    }

    fn commit(body: &u32) -> ([u8; 32], u32) {
        ([0; 32], *body)
    }

    fn tx_id(tx: &Tx) -> u64 {
        tx.id
    }

    fn tx_size(tx: &Tx) -> u32 {
        tx.size
    }

    fn write_body(_: &u32, _: &mut Vec<u8>) {}

    fn read_body(header: &Header, _: &mut &[u8]) -> Option<u32> {
        Some(header.size)
    }

    fn write_tx_id(id: u64, out: &mut Vec<u8>) {
        out.extend_from_slice(&id.to_le_bytes());
    }

    fn read_tx_id(input: &mut &[u8]) -> Option<u64> {
        let (head, rest) = input.split_first_chunk::<8>()?;
        *input = rest;
        Some(u64::from_le_bytes(*head))
    }

    fn write_tx(tx: &Tx, out: &mut Vec<u8>) {
        Self::write_tx_id(tx.id, out);
        out.extend_from_slice(&tx.size.to_le_bytes());
    }

    fn read_tx(input: &mut &[u8]) -> Option<Tx> {
        let id = Self::read_tx_id(input)?;
        let (head, rest) = input.split_first_chunk::<4>()?;
        *input = rest;
        Some(Tx {
            id,
            size: u32::from_le_bytes(*head),
        })
    }

    fn write_signature((): &(), _: &mut Vec<u8>) {}

    fn read_signature(_: &mut &[u8]) -> Option<()> {
        Some(())
    }
}

impl Host<Sim> for SimNode {
    fn genesis(&self) -> [u8; 32] {
        [0; 32]
    }

    fn own(&self, _: u64) -> Option<usize> {
        Some(self.0)
    }

    fn sign(&mut self, _: &[u8]) {}

    fn verify(&self, _: u64, _: usize, _: &[u8], (): &()) -> bool {
        true
    }

    fn validate(&mut self, _: &Header, _: &u32) -> bool {
        true
    }

    fn trivial(&mut self, _: &Header) -> Option<u32> {
        Some(0)
    }

    fn admit(&mut self, _: &Tx) -> bool {
        true
    }
}
