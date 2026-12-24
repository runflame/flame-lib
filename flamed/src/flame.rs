//! The Flame chain as BFT runs it: blocks are `flamestore`'s flamechain blocks, named by their flamechain id, which BFT
//! computes from its own header; transactions are flamevm's; minters sign with starsig.
//!
//! A block is executed against its parent's state as it is validated, on a copy of flamechain's [`Blockchain`] kept
//! per block, with the block, until the chain finalizes past it; `flamestore` takes blocks only once they are final, and a
//! block it has is valid as it stands.

use std::collections::HashMap;
use std::sync::Arc;

use deflagation_bft::chain::Header;
use deflagation_bft::kind::{self, Kind};
use flamechain::{
    Block, BlockHash, BlockHeader, BlockTx, Blockchain, ChainParams, ExecutionKind, Named, Slot,
};

use crate::minters::{Signature, Signer};

/// The Flame chain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flame;

/// A block's contents: the flamechain block, encoded, with its header read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Body {
    /// Its header.
    pub header: BlockHeader,
    /// The block, encoded.
    pub bytes: Arc<[u8]>,
}

impl Body {
    /// The body of the block encoded as `bytes`; `None` if they bear no block header.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        Some(Self {
            header: Block::header_of(&bytes).ok()?,
            bytes: bytes.into(),
        })
    }
}

/// A transaction, as submitted, with its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tx {
    /// Its id.
    pub id: [u8; 32],
    /// The transaction, encoded.
    pub bytes: Arc<[u8]>,
}

/// Takes `N` bytes off `input`.
fn take<const N: usize>(input: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = input.split_first_chunk::<N>()?;
    *input = rest;
    Some(*head)
}

/// Takes bytes of a 4-byte length off `input`.
fn take_sized(input: &mut &[u8]) -> Option<Arc<[u8]>> {
    let length = u32::from_le_bytes(take(input)?) as usize;
    let (bytes, rest) = input.split_at_checked(length)?;
    *input = rest;
    Some(bytes.into())
}

/// Writes `bytes` after their 4-byte length.
fn put_sized(bytes: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&u32::try_from(bytes.len()).expect("bounded").to_le_bytes());
    out.extend_from_slice(bytes);
}

impl Kind for Flame {
    const HASHED: bool = true;

    type Body = Body;
    type TxId = [u8; 32];
    type Tx = Tx;
    type Signature = Signature;
    type Host = Host;

    /// The flamechain id of the block of `header`. A minter number past a flamechain header's is named as the last
    /// one there: no epoch has so many minters, so such a header is never a leader's.
    fn hash(header: &Header) -> [u8; 32] {
        Named {
            height: header.id.height,
            slot: Slot {
                session: header.id.epoch,
                round: header.id.round,
                minter: u32::try_from(header.id.minter).unwrap_or(u32::MAX),
                last: header.last,
            },
            parent: BlockHash::new(header.parent.hash),
            size: header.size,
            time: header.time,
            contents: header.body,
        }
        .id()
        .into_bytes()
    }

    fn commit(body: &Body) -> ([u8; 32], u32) {
        (
            body.header.contents(),
            u32::try_from(body.bytes.len()).unwrap_or(u32::MAX),
        )
    }

    fn tx_id(tx: &Tx) -> [u8; 32] {
        tx.id
    }

    fn tx_size(tx: &Tx) -> u32 {
        u32::try_from(tx.bytes.len()).unwrap_or(u32::MAX)
    }

    fn write_body(body: &Body, out: &mut Vec<u8>) {
        put_sized(&body.bytes, out);
    }

    /// The block, if its own header is the one of `header`: the same id.
    fn read_body(header: &Header, input: &mut &[u8]) -> Option<Body> {
        let bytes = take_sized(input)?;
        let body = Body {
            header: Block::header_of(&bytes).ok()?,
            bytes,
        };
        (body.header.id().into_bytes() == header.id.hash).then_some(body)
    }

    fn write_tx_id(id: [u8; 32], out: &mut Vec<u8>) {
        out.extend_from_slice(&id);
    }

    fn read_tx_id(input: &mut &[u8]) -> Option<[u8; 32]> {
        take(input)
    }

    fn write_tx(tx: &Tx, out: &mut Vec<u8>) {
        out.extend_from_slice(&tx.id);
        put_sized(&tx.bytes, out);
    }

    fn read_tx(input: &mut &[u8]) -> Option<Tx> {
        Some(Tx {
            id: take(input)?,
            bytes: take_sized(input)?,
        })
    }

    fn write_signature(signature: &Signature, out: &mut Vec<u8>) {
        out.extend_from_slice(&signature.0);
    }

    fn read_signature(input: &mut &[u8]) -> Option<Signature> {
        take(input).map(Signature)
    }
}

/// What admits a transaction a peer brought: its id if taken.
pub type Admit = Box<dyn FnMut(&[u8]) -> Option<[u8; 32]> + Send>;

/// What tells whether `flamestore` has a block, final.
pub type Connected = Box<dyn Fn(&[u8; 32]) -> bool + Send>;

/// A block validated, and the state it leaves.
struct Validated {
    state: Blockchain,
    /// The block, encoded; empty for the finalized block it started from.
    bytes: Arc<[u8]>,
    /// The ids of the transactions it carries.
    txs: Vec<[u8; 32]>,
}

/// A node's Flame chain beside BFT: its signer, and each block it validated above the finalized one with the state
/// it leaves.
pub struct Host {
    signer: Signer,
    genesis: [u8; 32],
    params: ChainParams,
    validated: HashMap<[u8; 32], Validated>,
    admit: Admit,
    connected: Connected,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Host")
            .field("signer", &self.signer)
            .field("validated", &self.validated.len())
            .finish_non_exhaustive()
    }
}

impl Host {
    /// The host of `signer` on the chain of genesis `genesis` and `params`, whose `flamestore` holds `finalized` and the
    /// blocks `connected` says it has, taking transactions by `admit`.
    #[must_use]
    pub fn new(
        signer: Signer,
        genesis: [u8; 32],
        params: ChainParams,
        finalized: Blockchain,
        admit: Admit,
        connected: Connected,
    ) -> Self {
        let start = Validated {
            state: finalized,
            bytes: Arc::from(&[][..]),
            txs: Vec::new(),
        };
        Self {
            signer,
            genesis,
            params,
            validated: HashMap::from([(start.state.tip().into_bytes(), start)]),
            admit,
            connected,
        }
    }

    /// Its BFT key.
    #[must_use]
    pub const fn key(&self) -> crate::minters::Key {
        self.signer.key()
    }

    /// The state after block `id`, if it validated it and has not left it behind.
    #[must_use]
    pub fn state(&self, id: &[u8; 32]) -> Option<&Blockchain> {
        self.validated.get(id).map(|validated| &validated.state)
    }

    /// Block `id`, encoded, if it validated it and has not left it behind.
    #[must_use]
    pub fn block(&self, id: &[u8; 32]) -> Option<Arc<[u8]>> {
        self.validated
            .get(id)
            .map(|validated| Arc::clone(&validated.bytes))
    }

    /// The ids of the transactions of block `id`, if it validated it and has not left it behind.
    #[must_use]
    pub fn txs(&self, id: &[u8; 32]) -> Option<&[[u8; 32]]> {
        self.validated.get(id).map(|validated| &*validated.txs)
    }

    /// A host for the pool beside its chain, signing as this one: it only admits, by `admit`, and has validated
    /// nothing.
    #[must_use]
    pub fn pool(&self, admit: Admit) -> Self {
        Self {
            signer: self.signer.clone(),
            genesis: self.genesis,
            params: self.params,
            validated: HashMap::new(),
            admit,
            connected: Box::new(|_| false),
        }
    }

    /// Leaves behind the blocks below block `id`, finalized: no block builds on them any more.
    pub fn finalized(&mut self, id: &[u8; 32]) {
        let Some(height) = self.state(id).map(Blockchain::height) else {
            return;
        };
        self.validated
            .retain(|kept, validated| validated.state.height() > height || kept == id);
    }

    /// The block of `slot` at `time`, if any, on block `tip`, anchored to Bitcoin block `core`, of `txs` in order: all of them
    /// if they build together, else each that builds on those before it. `None` if it has not validated `tip`, or
    /// `time` is before its parent's.
    #[must_use]
    pub fn build(
        &self,
        tip: &[u8; 32],
        core: [u8; 32],
        slot: Slot,
        time: Option<u64>,
        txs: &[Tx],
    ) -> Option<Body> {
        let parent = self.state(tip)?;
        let decoded: Vec<&[u8]> = txs
            .iter()
            .map(|tx| &*tx.bytes)
            .filter(|bytes| self.decode(bytes).is_some())
            .collect();
        let build = |taken: &[&[u8]]| {
            let transactions = taken
                .iter()
                .filter_map(|bytes| self.decode(bytes))
                .collect();
            parent
                .clone()
                .build_block_at(core, slot, time, transactions)
                .ok()
        };
        let block = build(&decoded).or_else(|| {
            let mut taken = Vec::new();
            for bytes in decoded {
                taken.push(bytes);
                if build(&taken).is_none() {
                    taken.pop();
                }
            }
            build(&taken)
        })?;
        Body::new(block.to_bytes().ok()?)
    }

    /// The transaction encoded as `bytes`.
    fn decode(&self, bytes: &[u8]) -> Option<BlockTx> {
        BlockTx::from_bytes_bounded(bytes, self.params.version, self.params.limits).ok()
    }
}

impl kind::Host<Flame> for Host {
    fn genesis(&self) -> [u8; 32] {
        self.genesis
    }

    fn own(&self, epoch: u64) -> Option<usize> {
        self.signer.own(epoch)
    }

    fn sign(&mut self, message: &[u8]) -> Signature {
        self.signer.sign(message)
    }

    fn verify(&self, epoch: u64, minter: usize, message: &[u8], signature: &Signature) -> bool {
        self.signer.verify(epoch, minter, message, signature)
    }

    /// Executes the block on its parent's state, keeping the state it leaves; a block `flamestore` has is valid as it
    /// stands. A trivial closing block, of round 0, must be empty and anchored where its parent is.
    fn validate(&mut self, header: &Header, body: &Body) -> bool {
        if (self.connected)(&header.id.hash) {
            return true;
        }
        let Some(parent) = self.state(&header.parent.hash) else {
            return false;
        };
        let Ok(block) = Block::from_bytes_bounded(&body.bytes, self.params) else {
            return false;
        };
        if header.id.round == 0
            && (!block.transactions.is_empty()
                || block.header.core_block_hash != parent.header().core_block_hash)
        {
            return false;
        }
        let mut state = parent.clone();
        let Ok(applied) = state.connect(&block) else {
            return false;
        };
        let txs = applied
            .records
            .iter()
            .filter(|record| record.kind == ExecutionKind::External)
            .map(|record| record.txid.0)
            .collect();
        self.validated.insert(
            header.id.hash,
            Validated {
                state,
                bytes: Arc::clone(&body.bytes),
                txs,
            },
        );
        true
    }

    /// An empty block on its parent's state, in its slot, bearing no time, anchored where its parent is: the same at every
    /// node.
    fn trivial(&mut self, header: &Header) -> Option<Body> {
        let parent = self.state(&header.parent.hash)?;
        let slot = Slot {
            session: header.id.epoch,
            round: header.id.round,
            minter: u32::try_from(header.id.minter).unwrap_or(u32::MAX),
            last: header.last,
        };
        let core = parent.header().core_block_hash;
        let block = parent
            .clone()
            .build_block_at(core, slot, header.time, Vec::new())
            .ok()?;
        Body::new(block.to_bytes().ok()?)
    }

    fn admit(&mut self, tx: &Tx) -> bool {
        (self.admit)(&tx.bytes) == Some(tx.id)
    }
}

#[cfg(test)]
mod tests {
    use deflagation_bft::chain::{GENESIS, Id};
    use deflagation_bft::kind::Host as _;

    use super::*;
    use crate::minters::Keys;

    /// A slot of its own for each `round`.
    const fn slot(round: u64) -> Slot {
        Slot {
            session: 1,
            round,
            minter: 0,
            last: false,
        }
    }

    /// The block `state` builds in `slot` at `time`, empty.
    fn built(state: &mut Blockchain, slot: Slot, time: u64) -> Block {
        state
            .build_block_at([0x11; 32], slot, Some(time), Vec::new())
            .expect("an empty block builds")
    }

    /// The BFT header of `block`, its parent `parent`.
    fn bft(block: &Block, parent: Id) -> Header {
        let header = &block.header;
        Header {
            id: Id {
                height: header.height,
                epoch: header.slot.session,
                round: header.slot.round,
                minter: header.slot.minter as usize,
                hash: header.id().into_bytes(),
            },
            parent,
            size: header.size,
            time: header.time,
            last: header.slot.last,
            body: header.contents(),
        }
    }

    /// The body of `block`.
    fn body(block: &Block) -> Body {
        Body::new(block.to_bytes().expect("encodes")).expect("a block")
    }

    /// The host of a fresh chain, its genesis finalized, admitting what `admit` does, whose `flamestore` has nothing more.
    fn host(admit: Admit) -> (Host, Id) {
        let chain = Blockchain::new(ChainParams::default()).expect("a chain");
        let genesis = chain.tip().into_bytes();
        let signer = Signer::new([1; 56], Arc::new(Keys::default()));
        let host = Host::new(
            signer,
            genesis,
            ChainParams::default(),
            chain,
            admit,
            Box::new(|_| false),
        );
        (
            host,
            Id {
                hash: genesis,
                ..GENESIS
            },
        )
    }

    #[test]
    fn bft_names_a_block_by_its_flamechain_id() {
        let mut chain = Blockchain::new(ChainParams::default()).expect("a chain");
        let block = built(&mut chain, slot(4), 9);
        let genesis = Id {
            hash: chain.tip().into_bytes(),
            ..GENESIS
        };
        let header = bft(&block, genesis);
        assert_eq!(Flame::hash(&header), block.header.id().into_bytes());
        assert_eq!(
            Flame::commit(&body(&block)),
            (header.body, header.size),
            "the body is the one its header commits to"
        );
        let mut other = header;
        other.last = true;
        assert_ne!(Flame::hash(&other), Flame::hash(&header));
    }

    #[test]
    fn a_body_whose_block_is_not_the_headers_is_not_read() {
        let mut chain = Blockchain::new(ChainParams::default()).expect("a chain");
        let genesis = Id {
            hash: chain.tip().into_bytes(),
            ..GENESIS
        };
        let block = built(&mut chain, slot(1), 0);
        let other = built(&mut chain, slot(2), 0);
        let header = bft(&block, genesis);
        let mut wire = Vec::new();
        Flame::write_body(&body(&block), &mut wire);
        assert_eq!(
            Flame::read_body(&header, &mut wire.as_slice()),
            Some(body(&block))
        );
        let mut wire = Vec::new();
        Flame::write_body(&body(&other), &mut wire);
        assert_eq!(Flame::read_body(&header, &mut wire.as_slice()), None);
    }

    #[test]
    fn transactions_and_signatures_come_back_as_they_went() {
        let tx = Tx {
            id: [3; 32],
            bytes: Arc::from(&b"transaction"[..]),
        };
        let mut wire = Vec::new();
        Flame::write_tx(&tx, &mut wire);
        Flame::write_signature(&Signature([5; 112]), &mut wire);
        let mut input = wire.as_slice();
        assert_eq!(Flame::read_tx(&mut input), Some(tx));
        assert_eq!(Flame::read_signature(&mut input), Some(Signature([5; 112])));
        assert!(input.is_empty());
    }

    #[test]
    fn a_block_is_valid_on_its_parents_state_alone() {
        let (mut host, genesis) = host(Box::new(|_| None));
        let mut chain = host.state(&genesis.hash).expect("genesis").clone();
        let first = built(&mut chain, slot(1), 10);
        let first_header = bft(&first, genesis);
        assert!(host.validate(&first_header, &body(&first)));

        chain.connect(&first).expect("connects");
        let second = built(&mut chain, slot(2), 20);
        let second_header = bft(&second, first_header.id);
        assert!(host.validate(&second_header, &body(&second)));
        assert!(
            !host.validate(&bft(&second, genesis), &body(&second)),
            "not on genesis"
        );

        let mut early = chain.clone();
        let mut late = built(&mut early, slot(3), 30);
        late.header.time = Some(5);
        assert!(
            !host.validate(&bft(&late, second_header.id), &body(&late)),
            "before its parent's time"
        );
    }

    #[test]
    fn states_below_the_finalized_block_are_left_behind() {
        let (mut host, genesis) = host(Box::new(|_| None));
        let mut chain = host.state(&genesis.hash).expect("genesis").clone();
        let first = built(&mut chain, slot(1), 10);
        let first_header = bft(&first, genesis);
        assert!(host.validate(&first_header, &body(&first)));
        assert_eq!(
            host.block(&first_header.id.hash),
            Some(body(&first).bytes),
            "kept to be connected once final"
        );
        assert_eq!(host.txs(&first_header.id.hash), Some(&[][..]));
        host.finalized(&first_header.id.hash);
        assert!(host.state(&genesis.hash).is_none());
        assert!(host.state(&first_header.id.hash).is_some());
    }

    #[test]
    fn a_block_flamed_has_is_valid_as_it_stands() {
        let chain = Blockchain::new(ChainParams::default()).expect("a chain");
        let mut other = chain.clone();
        let genesis = Id {
            hash: chain.tip().into_bytes(),
            ..GENESIS
        };
        let first = built(&mut other, slot(1), 10);
        let header = bft(&first, genesis);
        let mut known = header;
        known.parent.hash = [9; 32];
        let id = header.id.hash;
        let mut host = Host::new(
            Signer::new([1; 56], Arc::new(Keys::default())),
            genesis.hash,
            ChainParams::default(),
            chain,
            Box::new(|_| None),
            Box::new(move |hash| *hash == id),
        );
        assert!(
            host.validate(&known, &body(&first)),
            "though its parent is unknown"
        );
    }

    #[test]
    fn a_leader_builds_on_its_tips_state_a_block_bft_names_as_flamechain_does() {
        let (mut host, genesis) = host(Box::new(|_| None));
        let txs = [Tx {
            id: [3; 32],
            bytes: Arc::from(&b"no transaction"[..]),
        }];
        assert_eq!(
            host.build(&[9; 32], [0x11; 32], slot(1), Some(10), &txs),
            None,
            "not on a block it has not validated"
        );
        let body = host
            .build(&genesis.hash, [0x11; 32], slot(1), Some(10), &txs)
            .expect("builds, leaving out what is no transaction");
        assert_eq!(body.header.slot, slot(1));
        assert_eq!(body.header.time, Some(10));
        assert_eq!(body.header.core_block_hash, [0x11; 32]);
        let block =
            Block::from_bytes_bounded(&body.bytes, ChainParams::default()).expect("a block");
        assert!(block.transactions.is_empty());
        let header = bft(&block, genesis);
        assert_eq!(Flame::hash(&header), header.id.hash);
        assert!(host.validate(&header, &body));
        assert_eq!(
            host.build(&header.id.hash, [0x11; 32], slot(2), Some(9), &[]),
            None,
            "not before its parent's time"
        );
    }

    /// The trivial closing block of session 1 on `parent`, which bears no time, but for its body.
    fn trivial(parent: Id) -> Header {
        Header {
            id: Id {
                height: parent.height + 1,
                epoch: 1,
                round: 0,
                minter: usize::MAX,
                hash: [0; 32],
            },
            parent,
            size: 0,
            time: None,
            last: true,
            body: [0; 32],
        }
    }

    #[test]
    fn a_trivial_block_is_empty_on_its_parents_state_anchored_where_its_parent_is_the_same_each_time()
     {
        let (mut host, genesis) = host(Box::new(|_| None));
        let parent = host
            .build(&genesis.hash, [0x11; 32], slot(1), Some(10), &[])
            .expect("builds");
        let parent_block =
            Block::from_bytes_bounded(&parent.bytes, ChainParams::default()).expect("a block");
        let parent = bft(&parent_block, genesis);
        assert!(host.validate(&parent, &body(&parent_block)));
        let mut header = trivial(parent.id);
        assert_eq!(
            host.trivial(&trivial(genesis))
                .map(|body| body.header.height),
            Some(1)
        );
        let made = host.trivial(&header).expect("on a validated parent");
        assert_eq!(host.trivial(&header), Some(made.clone()));
        let block =
            Block::from_bytes_bounded(&made.bytes, ChainParams::default()).expect("a block");
        assert!(block.transactions.is_empty());
        assert_eq!(block.header.core_block_hash, [0x11; 32]);
        assert_eq!(block.header.time, None);
        (header.body, header.size) = Flame::commit(&made);
        header.id.hash = Flame::hash(&header);
        assert_eq!(header.id.hash, block.header.id().into_bytes());
        assert!(host.validate(&header, &made));
        assert_eq!(
            host.trivial(&trivial(Id {
                hash: [9; 32],
                ..parent.id
            })),
            None
        );
    }

    #[test]
    fn a_trivial_block_anchored_elsewhere_than_its_parent_is_invalid() {
        let (mut host, genesis) = host(Box::new(|_| None));
        let slot = Slot {
            session: 1,
            round: 0,
            minter: u32::MAX,
            last: true,
        };
        let mut state = host.state(&genesis.hash).expect("genesis").clone();
        let block = state
            .build_block_at([0x22; 32], slot, None, Vec::new())
            .expect("an empty block builds");
        let header = bft(&block, genesis);
        assert_eq!(header.id.round, 0);
        assert!(!host.validate(&header, &body(&block)));
    }

    #[test]
    fn the_pools_host_admits_as_told_and_validates_nothing() {
        let (host, genesis) = host(Box::new(|_| None));
        let mut pool = host.pool(Box::new(|_| Some([3; 32])));
        assert!(pool.admit(&Tx {
            id: [3; 32],
            bytes: Arc::from(&b"tx"[..]),
        }));
        assert!(pool.state(&genesis.hash).is_none());
    }

    #[test]
    fn a_transaction_is_taken_if_admitted_under_its_id() {
        let (mut host, _) = host(Box::new(|bytes| (bytes == b"good").then_some([3; 32])));
        let tx = |id, bytes: &[u8]| Tx {
            id,
            bytes: Arc::from(bytes),
        };
        assert!(host.admit(&tx([3; 32], b"good")));
        assert!(!host.admit(&tx([4; 32], b"good")));
        assert!(!host.admit(&tx([3; 32], b"bad")));
    }
}
