//! Deterministic Flame block transition and reversible active chain.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use cells::{
    Cell, CellBuilder, CellDecode, CellEncode, CellEnvelope, CellError, CellID, CellIndex,
    CellReader, CellRef, CellSlice, GasMeter, Trie, read_cell,
};

#[cfg(test)]
use flamevm::ActorAddress;
use flamevm::{
    ActorID, ActorRegistry, BlockContext, Contract, ContractID, ExternalTx, Limits, Message,
    TxEntry, TxHeader, TxID, TxLog, VMError,
};
use merkle::{Hash, MerkleItem};
use merlin::Transcript;

use crate::storage::{
    ActorInfo, ActorStore, RegistryUndo, StorageError, StorageParams, StoredActor,
};
use crate::utreexo::{self, Catchup, Forest, Proof, UtreexoError};
use crate::{BlockHash, BlockTip, CoreFlameHeight};

/// Consensus resource bounds. Networks can select smaller values through
/// [`ChainParams`] without changing the transition algorithm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockLimits {
    pub max_transactions: usize,
    pub max_witness_bytes: usize,
    pub max_transaction_script_bytes: usize,
    pub max_script_bytes: usize,
    pub max_transaction_gas: u64,
    pub max_gas_credit: u64,
    pub max_external_gas: u64,
    pub max_internal_gas: u64,
    pub max_multiplications_per_transaction: usize,
    pub max_multiplications: usize,
    pub max_messages: usize,
    pub max_proofs_per_transaction: usize,
    pub max_proof_depth: usize,
}

impl Default for BlockLimits {
    fn default() -> Self {
        Self {
            max_transactions: 10_000,
            max_witness_bytes: 16 * 1024 * 1024,
            max_transaction_script_bytes: 1024 * 1024,
            max_script_bytes: 4 * 1024 * 1024,
            max_transaction_gas: 35_000_000,
            max_gas_credit: 10_000_000,
            max_external_gas: 100_000_000,
            max_internal_gas: 25_000_000,
            max_multiplications_per_transaction: 1_024,
            max_multiplications: 100_000,
            max_messages: 100_000,
            max_proofs_per_transaction: 100_000,
            max_proof_depth: 63,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainParams {
    pub version: u32,
    pub storage: StorageParams,
    pub limits: BlockLimits,
}

impl Default for ChainParams {
    fn default() -> Self {
        Self {
            version: 1,
            storage: StorageParams::default(),
            limits: BlockLimits::default(),
        }
    }
}

/// An external transaction plus declared gas and one Utreexo proof per Input.
/// Its two child Cells contain the ExternalTx and an ordered proof Trie.
pub struct BlockTx {
    pub tx: ExternalTx,
    pub limits: Limits,
    pub proofs: Vec<Proof>,
}

impl BlockTx {
    pub fn witness_hash(&self) -> Result<CellID, CellError> {
        Ok(self.to_cell()?.id())
    }

    /// Exact transport size, including the typed root and its complete Cell hierarchy.
    pub fn witness_size(&self) -> Option<usize> {
        self.to_bytes().ok().map(|bytes| bytes.len())
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, CellError> {
        encode_envelope(self)
    }

    fn decode_bounded<R: CellReader + ?Sized>(
        slice: &mut CellSlice<'_>,
        cells: &mut R,
        version: u32,
        limits: BlockLimits,
    ) -> Result<Self, CellError> {
        let gas = slice.load_u64()?;
        if gas > limits.max_transaction_gas {
            return Err(CellError::InvalidFormat);
        }
        let tx_cell = read_cell(cells, &slice.load_ref()?)?;
        let tx = ExternalTx::from_cell_bounded(
            &tx_cell,
            cells,
            version,
            limits.max_transaction_script_bytes,
            limits.max_witness_bytes,
        )?;
        if tx.to_cell()?.id() != tx_cell.id() {
            return Err(CellError::InvalidFormat);
        }
        if version != 1
            || tx.header().version != version
            || tx.script().len() > limits.max_transaction_script_bytes
        {
            return Err(CellError::InvalidFormat);
        }
        let proof_cell = read_cell(cells, &slice.load_ref()?)?;
        let proofs = decode_sequence(
            &proof_cell,
            cells,
            limits.max_proofs_per_transaction,
            decode_proof_cell,
        )?;
        if proofs.iter().any(|proof| {
            proof
                .as_path()
                .is_some_and(|path| path.neighbors.len() > limits.max_proof_depth)
        }) {
            return Err(CellError::InvalidFormat);
        }
        Ok(Self {
            tx,
            limits: Limits { gas },
            proofs,
        })
    }

    pub fn from_bytes_bounded(
        bytes: &[u8],
        version: u32,
        limits: BlockLimits,
    ) -> Result<Self, CellError> {
        let mut envelope = decode_envelope(bytes, limits.max_witness_bytes)?;
        let root = envelope
            .cells()
            .get(&envelope.root())
            .expect("validated envelope root");
        let mut slice = CellSlice::new(&root);
        let value = Self::decode_bounded(
            &mut slice,
            &mut TypedDecode::new(&mut envelope, limits.max_witness_bytes)?,
            version,
            limits,
        )?;
        slice.finish()?;
        if value.to_bytes()? != bytes {
            return Err(CellError::InvalidFormat);
        }
        Ok(value)
    }
}

impl CellEncode for BlockTx {
    fn encode(&self, builder: &mut CellBuilder) -> Result<(), CellError> {
        builder
            .store_u64(self.limits.gas)?
            .store_ref(CellRef::resident(self.tx.to_cell()?))?
            .store_ref(CellRef::resident(sequence_cell_with(
                &self.proofs,
                proof_cell,
            )?))?;
        Ok(())
    }
}

impl CellDecode for BlockTx {
    fn decode<R: CellReader + ?Sized>(
        slice: &mut CellSlice<'_>,
        cells: &mut R,
    ) -> Result<Self, CellError> {
        Self::decode_bounded(slice, cells, 1, BlockLimits::default())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StateCommitment {
    /// Specialized Utreexo accumulator commitment.
    pub contracts: Hash,
    /// Cell Trie commitment to actor content and persistent availability.
    pub actors: CellID,
    pub available_storage_units: u64,
    /// Utreexo accumulator of the ids of the blocks below: each block adds its parent's.
    pub blocks: Hash,
}

impl CellEncode for StateCommitment {
    fn encode(&self, builder: &mut CellBuilder) -> Result<(), CellError> {
        builder
            .store_bytes(&self.contracts.0)?
            .store_bytes(&self.actors)?
            .store_u64(self.available_storage_units)?
            .store_bytes(&self.blocks.0)?;
        Ok(())
    }
}

impl CellDecode for StateCommitment {
    fn decode<R: CellReader + ?Sized>(
        slice: &mut CellSlice<'_>,
        cells: &mut R,
    ) -> Result<Self, CellError> {
        Ok(Self {
            contracts: Hash(<[u8; 32]>::decode(slice, cells)?),
            actors: <[u8; 32]>::decode(slice, cells)?,
            available_storage_units: slice.load_u64()?,
            blocks: Hash(<[u8; 32]>::decode(slice, cells)?),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreBlockHeader {
    pub height: CoreFlameHeight,
    pub target_btc_height: u32,
}

impl CellEncode for CoreBlockHeader {
    fn encode(&self, builder: &mut CellBuilder) -> Result<(), CellError> {
        builder
            .store_u32(self.height.as_u32())?
            .store_u32(self.target_btc_height)?;
        Ok(())
    }
}

impl CellDecode for CoreBlockHeader {
    fn decode<R: CellReader + ?Sized>(
        slice: &mut CellSlice<'_>,
        _cells: &mut R,
    ) -> Result<Self, CellError> {
        Ok(Self {
            height: CoreFlameHeight::from(slice.load_u32()?),
            target_btc_height: slice.load_u32()?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockHeader {
    pub version: u32,
    pub height: u64,
    pub core_block: Option<CoreBlockHeader>,
    /// Opaque authenticated Bitcoin/core-block identity supplied by the caller.
    pub core_block_hash: [u8; 32],
    pub parent: BlockHash,
    pub witness_root: CellID,
    pub effects_root: CellID,
    pub state: StateCommitment,
    /// Unix milliseconds, as the minter tells it: never before that of the last block below that bears one. Genesis and
    /// BFT's trivial closing blocks, which every node computes alike, bear none.
    pub time: Option<u64>,
    /// Where BFT placed it.
    pub slot: Slot,
    /// How many bytes the block takes encoded.
    pub size: u32,
}

/// Where BFT placed a block: the session and round it was proposed in, its minter, and whether it is its session's
/// last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Slot {
    /// The session, the epoch of a Bitcoin block.
    pub session: u64,
    /// The round of its session.
    pub round: u64,
    /// Its minter, by number among the session's.
    pub minter: u32,
    /// Whether nothing of its session builds on it.
    pub last: bool,
}

/// What BFT names a block by: these fields of its header and a commitment to the rest, hashed into its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Named {
    pub height: u64,
    pub slot: Slot,
    pub parent: BlockHash,
    pub size: u32,
    pub time: Option<u64>,
    /// The commitment to the rest of the header: [`BlockHeader::contents`].
    pub contents: [u8; 32],
}

impl Named {
    /// The id of the block so named.
    pub fn id(&self) -> BlockHash {
        BlockHash::new(self.to_cell().expect("bounded block name").id())
    }
}

impl CellEncode for Named {
    fn encode(&self, builder: &mut CellBuilder) -> Result<(), CellError> {
        builder
            .store_u64(self.height)?
            .store_u64(self.slot.session)?
            .store_u64(self.slot.round)?
            .store_u32(self.slot.minter)?
            .store_u8(u8::from(self.slot.last))?
            .store_bytes(self.parent.as_bytes())?
            .store_u32(self.size)?;
        store_time(builder, self.time)?;
        builder.store_bytes(&self.contents)?;
        Ok(())
    }
}

/// The fields of a header BFT does not read.
struct Contents<'a>(&'a BlockHeader);

impl CellEncode for Contents<'_> {
    fn encode(&self, builder: &mut CellBuilder) -> Result<(), CellError> {
        let header = self.0;
        builder.store_u32(header.version)?;
        match &header.core_block {
            None => {
                builder.store_u8(0)?;
            }
            Some(core_block) => {
                builder.store_u8(1)?.store(core_block)?;
            }
        }
        builder
            .store_bytes(&header.core_block_hash)?
            .store_bytes(&header.witness_root)?
            .store_bytes(&header.effects_root)?
            .store_bytes(&header.state.contracts.0)?
            .store_bytes(&header.state.actors)?
            .store_u64(header.state.available_storage_units)?
            .store_bytes(&header.state.blocks.0)?;
        Ok(())
    }
}

/// A time, or none: a flag byte, then the time if there is one.
fn store_time(builder: &mut CellBuilder, time: Option<u64>) -> Result<(), CellError> {
    match time {
        None => {
            builder.store_u8(0)?;
        }
        Some(time) => {
            builder.store_u8(1)?.store_u64(time)?;
        }
    }
    Ok(())
}

impl BlockHeader {
    // The envelope of the largest header: its cell, with a core block and a time, and its state's.
    const MAX_ENCODED_SIZE: usize = 297;

    /// Its id: the hash of what BFT names it by, [`Self::named`].
    pub fn id(&self) -> BlockHash {
        self.named().id()
    }

    /// What BFT names it by.
    pub fn named(&self) -> Named {
        Named {
            height: self.height,
            slot: self.slot,
            parent: self.parent,
            size: self.size,
            time: self.time,
            contents: self.contents(),
        }
    }

    /// The commitment to the fields BFT does not read: version, core block, roots and state.
    pub fn contents(&self) -> [u8; 32] {
        Contents(self)
            .to_cell()
            .expect("bounded header contents")
            .id()
    }

    pub fn block_tip(&self) -> BlockTip {
        BlockTip {
            hash: self.id(),
            height: self.height.into(),
        }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, CellError> {
        encode_envelope(self)
    }

    pub fn from_bytes_bounded(bytes: &[u8], expected_version: u32) -> Result<Self, CellError> {
        if expected_version != 1 {
            return Err(CellError::InvalidFormat);
        }
        let mut envelope = decode_envelope(bytes, Self::MAX_ENCODED_SIZE)?;
        let root = envelope
            .cells()
            .get(&envelope.root())
            .expect("validated envelope root");
        let header = Self::from_cell(
            &root,
            &mut TypedDecode::new(&mut envelope, Self::MAX_ENCODED_SIZE)?,
        )?;
        if header.version != expected_version {
            return Err(CellError::InvalidFormat);
        }
        if header.to_bytes()? != bytes {
            return Err(CellError::InvalidFormat);
        }
        Ok(header)
    }
}

impl CellEncode for BlockHeader {
    fn encode(&self, builder: &mut CellBuilder) -> Result<(), CellError> {
        builder.store_u32(self.version)?.store_u64(self.height)?;
        match &self.core_block {
            None => {
                builder.store_u8(0)?;
            }
            Some(core_block) => {
                builder.store_u8(1)?.store(core_block)?;
            }
        }
        builder
            .store_bytes(&self.core_block_hash)?
            .store_bytes(self.parent.as_bytes())?
            .store_bytes(&self.witness_root)?
            .store_bytes(&self.effects_root)?
            .store_ref(CellRef::resident(self.state.to_cell()?))?;
        store_time(builder, self.time)?;
        builder
            .store_u64(self.slot.session)?
            .store_u64(self.slot.round)?
            .store_u32(self.slot.minter)?
            .store_u8(u8::from(self.slot.last))?
            .store_u32(self.size)?;
        Ok(())
    }
}

impl CellDecode for BlockHeader {
    fn decode<R: CellReader + ?Sized>(
        slice: &mut CellSlice<'_>,
        cells: &mut R,
    ) -> Result<Self, CellError> {
        Ok(Self {
            version: slice.load_u32()?,
            height: slice.load_u64()?,
            core_block: match slice.load_u8()? {
                0 => None,
                1 => Some(CoreBlockHeader::decode(slice, cells)?),
                _ => return Err(CellError::InvalidFormat),
            },
            core_block_hash: <[u8; 32]>::decode(slice, cells)?,
            parent: BlockHash::new(<[u8; 32]>::decode(slice, cells)?),
            witness_root: <[u8; 32]>::decode(slice, cells)?,
            effects_root: <[u8; 32]>::decode(slice, cells)?,
            state: {
                let state = read_cell(cells, &slice.load_ref()?)?;
                let mut state_slice = CellSlice::new(&state);
                let decoded = StateCommitment::decode(&mut state_slice, cells)?;
                state_slice.finish()?;
                decoded
            },
            time: match slice.load_u8()? {
                0 => None,
                1 => Some(slice.load_u64()?),
                _ => return Err(CellError::InvalidFormat),
            },
            slot: Slot {
                session: slice.load_u64()?,
                round: slice.load_u64()?,
                minter: slice.load_u32()?,
                last: match slice.load_u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(CellError::InvalidFormat),
                },
            },
            size: slice.load_u32()?,
        })
    }
}

pub struct Block {
    pub header: BlockHeader,
    pub transactions: Vec<BlockTx>,
}

impl Block {
    pub fn witness_root(&self) -> Result<CellID, CellError> {
        Ok(sequence_cell(&self.transactions)?.id())
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, CellError> {
        encode_envelope(self)
    }

    fn decode_bounded<R: CellReader + ?Sized>(
        slice: &mut CellSlice<'_>,
        cells: &mut R,
        params: ChainParams,
    ) -> Result<Self, CellError> {
        let header_cell = read_cell(cells, &slice.load_ref()?)?;
        let header = BlockHeader::from_cell(&header_cell, cells)?;
        if params.version != 1 || header.version != params.version {
            return Err(CellError::InvalidFormat);
        }
        let txs = read_cell(cells, &slice.load_ref()?)?;
        let mut witness_bytes = 0usize;
        let transactions = decode_sequence(
            &txs,
            cells,
            params.limits.max_transactions,
            |cell, cells| {
                let mut slice = CellSlice::new(cell);
                let tx = BlockTx::decode_bounded(&mut slice, cells, params.version, params.limits)?;
                slice.finish()?;
                witness_bytes = witness_bytes
                    .checked_add(tx.witness_size().ok_or(CellError::LimitExceeded)?)
                    .ok_or(CellError::LimitExceeded)?;
                if witness_bytes > params.limits.max_witness_bytes {
                    return Err(CellError::LimitExceeded);
                }
                Ok(tx)
            },
        )?;
        Ok(Self {
            header,
            transactions,
        })
    }

    /// The header of the block encoded as `bytes`, read without its
    /// transactions or the chain's parameters; [`Self::from_bytes_bounded`]
    /// reads the whole.
    pub fn header_of(bytes: &[u8]) -> Result<BlockHeader, CellError> {
        let mut envelope = decode_envelope(bytes, bytes.len())?;
        let root = envelope
            .cells()
            .get(&envelope.root())
            .expect("validated envelope root");
        let mut slice = CellSlice::new(&root);
        let mut cells = TypedDecode::new(&mut envelope, bytes.len())?;
        let header = read_cell(&mut cells, &slice.load_ref()?)?;
        BlockHeader::from_cell(&header, &mut cells)
    }

    /// Decodes a typed Cell graph without sharing one transaction's execution
    /// witness set with another. Each ExternalTx retains its own nested Cell hierarchy.
    pub fn from_bytes_bounded(bytes: &[u8], params: ChainParams) -> Result<Self, CellError> {
        let mut envelope = decode_envelope(bytes, params.limits.max_witness_bytes)?;
        let root = envelope
            .cells()
            .get(&envelope.root())
            .expect("validated envelope root");
        let mut slice = CellSlice::new(&root);
        let block = Self::decode_bounded(
            &mut slice,
            &mut TypedDecode::new(&mut envelope, params.limits.max_witness_bytes)?,
            params,
        )?;
        slice.finish()?;
        // Unused bodies belong in the explicitly committed execution Cell hierarchy,
        // not in a malleable outer transport graph.
        if block.to_bytes()? != bytes {
            return Err(CellError::InvalidFormat);
        }
        Ok(block)
    }
}

impl CellEncode for Block {
    fn encode(&self, builder: &mut CellBuilder) -> Result<(), CellError> {
        builder
            .store_ref(CellRef::resident(self.header.to_cell()?))?
            .store_ref(CellRef::resident(sequence_cell(&self.transactions)?))?;
        Ok(())
    }
}

impl CellDecode for Block {
    fn decode<R: CellReader + ?Sized>(
        slice: &mut CellSlice<'_>,
        cells: &mut R,
    ) -> Result<Self, CellError> {
        Self::decode_bounded(slice, cells, ChainParams::default())
    }
}

/// Fixed-width, ordered u32 keys keep list commitments independent of insertion order.
pub(crate) fn sequence_cell<T: CellEncode>(items: &[T]) -> Result<Cell, CellError> {
    sequence_cell_with(items, CellEncode::to_cell)
}

fn sequence_cell_with<T>(
    items: &[T],
    mut encode: impl FnMut(&T) -> Result<Cell, CellError>,
) -> Result<Cell, CellError> {
    let count = u32::try_from(items.len()).map_err(|_| CellError::LimitExceeded)?;
    let mut trie = Trie::new(4)?;
    for (index, item) in items.iter().enumerate() {
        trie.insert(&(index as u32).to_be_bytes(), encode(item)?, &mut ())?;
    }
    let mut builder = CellBuilder::new();
    builder.store_u32(count)?;
    if let Some(root) = trie.into_root() {
        builder.store_ref(root)?;
    }
    Ok(builder.build())
}

/// Utreexo keeps its existing codec as a reference-free Cell payload.
fn proof_cell(proof: &Proof) -> Result<Cell, CellError> {
    Cell::new(readerwriter::Encodable::encode_to_vec(proof), vec![])
}

fn decode_proof_cell<R: CellReader + ?Sized>(
    cell: &Cell,
    _cells: &mut R,
) -> Result<Proof, CellError> {
    let mut slice = CellSlice::new(cell);
    if slice.remaining_bytes() > 1 + 8 + 4 + 32 * 63 {
        return Err(CellError::LimitExceeded);
    }
    let mut bytes = slice.load_bytes(slice.remaining_bytes())?;
    slice.finish()?;
    readerwriter::Reader::read_all(&mut bytes, <Proof as readerwriter::Decodable>::decode).map_err(
        |error| match error {
            readerwriter::ReadError::InsufficientBytes => CellError::InsufficientBytes,
            readerwriter::ReadError::TrailingBytes => CellError::TrailingBytes,
            _ => CellError::InvalidFormat,
        },
    )
}

fn decode_sequence<T, R: CellReader + ?Sized>(
    cell: &Cell,
    cells: &mut R,
    limit: usize,
    mut decode: impl FnMut(&Cell, &mut R) -> Result<T, CellError>,
) -> Result<Vec<T>, CellError> {
    let mut slice = CellSlice::new(cell);
    let count = slice.load_u32()? as usize;
    if count > limit {
        return Err(CellError::LimitExceeded);
    }
    let trie = if count == 0 {
        Trie::new(4)?
    } else {
        Trie::from_cell(slice.load_ref()?, 4)?
    };
    slice.finish()?;
    trie.entries_exact(count, cells)?
        .into_iter()
        .enumerate()
        .map(|(index, (key, reference))| {
            if key != (index as u32).to_be_bytes() {
                return Err(CellError::InvalidFormat);
            }
            let cell = read_cell(cells, &reference)?;
            decode(&cell, cells)
        })
        .collect()
}

fn empty_sequence_id() -> CellID {
    sequence_cell::<u8>(&[]).expect("empty sequence").id()
}

fn encode_envelope(value: &impl CellEncode) -> Result<Vec<u8>, CellError> {
    let root = Arc::new(value.to_cell()?);
    Ok(CellEnvelope::new(root.id(), CellIndex::collect(root)?)?.encode())
}

struct DecodeBudget(u64);

impl GasMeter for DecodeBudget {
    fn charge(&mut self, amount: u64) -> Result<(), CellError> {
        self.0 = self
            .0
            .checked_sub(amount)
            .ok_or(CellError::ResourceExhausted)?;
        Ok(())
    }
}

/// A small physical DAG may expand into many typed values. Bound logical
/// traversal separately from record parsing, charging before leaf allocation.
struct TypedDecode<'a> {
    envelope: &'a mut CellEnvelope,
    budget: DecodeBudget,
}

impl<'a> TypedDecode<'a> {
    fn new(envelope: &'a mut CellEnvelope, witness_limit: usize) -> Result<Self, CellError> {
        Ok(Self {
            envelope,
            budget: DecodeBudget(
                u64::try_from(witness_limit)
                    .map_err(|_| CellError::LimitExceeded)?
                    .checked_mul(4)
                    .ok_or(CellError::LimitExceeded)?,
            ),
        })
    }
}

impl CellReader for TypedDecode<'_> {
    fn read(&mut self, id: CellID, resident: Option<&Arc<Cell>>) -> Result<Arc<Cell>, CellError> {
        self.budget.charge(1)?;
        let cell = self.envelope.read(id, resident)?;
        self.budget
            .charge(cell.record_size() as u64 + cell.refs().len() as u64)?;
        Ok(cell)
    }
}

fn decode_envelope(bytes: &[u8], limit: usize) -> Result<CellEnvelope, CellError> {
    // The record parser's work is linear in canonical bytes, including refs.
    let budget = u64::try_from(bytes.len())
        .map_err(|_| CellError::LimitExceeded)?
        .checked_mul(1024)
        .ok_or(CellError::LimitExceeded)?;
    CellEnvelope::decode(bytes, limit, &mut DecodeBudget(budget))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionKind {
    External,
    Internal,
    InternalFailed,
}

impl ExecutionKind {
    fn tag(self) -> u8 {
        match self {
            Self::External => 0,
            Self::Internal => 1,
            Self::InternalFailed => 2,
        }
    }

    pub(crate) fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::External),
            1 => Some(Self::Internal),
            2 => Some(Self::InternalFailed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionRecord {
    pub kind: ExecutionKind,
    pub txid: TxID,
}

impl CellEncode for ExecutionRecord {
    fn encode(&self, builder: &mut CellBuilder) -> Result<(), CellError> {
        builder
            .store_u8(self.kind.tag())?
            .store_bytes(self.txid.as_bytes())?;
        Ok(())
    }
}

pub struct AppliedBlock {
    pub id: BlockHash,
    pub catchup: Catchup,
    /// Lifts proofs of blocks below across this one, and commits its parent.
    pub history: Catchup,
    pub records: Vec<ExecutionRecord>,
}

pub struct ReorgOutcome {
    pub detached: Vec<BlockHash>,
    pub attached: Vec<AppliedBlock>,
}

#[derive(Clone)]
struct BlockUndo {
    header: BlockHeader,
    last_time: Option<u64>,
    contracts: Forest,
    blocks: Forest,
    actors: RegistryUndo,
}

struct Transition {
    contracts: Forest,
    catchup: Catchup,
    blocks: Forest,
    history: Catchup,
    records: Vec<ExecutionRecord>,
    state: StateCommitment,
    effects_root: CellID,
}

/// What [`Blockchain::take_checkpoint`] gives: the head of the state, and what changed in the actors since the last
/// one was written, to be written over it in a base ([`crate::base`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// The last time and both accumulators, as [`Blockchain::snapshot`] starts.
    pub head: Vec<u8>,
    /// Each actor touched, in order: the envelope of its cells, or none for one gone.
    pub actors: Vec<([u8; 32], Option<Vec<u8>>)>,
    /// Each cell of the actor trie not yet written, by id, with its record ([`cells::Cell::encode_record`]). The
    /// header's actor root is one of them, or was written before.
    pub cells: Vec<(CellID, Vec<u8>)>,
    /// Each height whose leases changed, with those now ending there: none left for one to delete.
    pub expiries: Vec<(u64, crate::base::ExpiryBucket)>,
}

/// The head of a snapshot: the last time, the contract accumulator, then that of the blocks below.
fn read_head(
    reader: &mut impl readerwriter::Reader,
) -> Result<(Option<u64>, Forest, Forest), readerwriter::ReadError> {
    use readerwriter::Decodable;

    let last_time = match reader.read_u8()? {
        0 => None,
        1 => Some(reader.read_u64()?),
        _ => return Err(readerwriter::ReadError::InvalidFormat),
    };
    Ok((last_time, Forest::decode(reader)?, Forest::decode(reader)?))
}

/// Active Flame state. Bitcoin header tracking and fork choice live outside;
/// callers provide an authenticated core-block identity and selected branch.
#[derive(Clone)]
pub struct Blockchain {
    params: ChainParams,
    header: BlockHeader,
    /// The time of the last block at or below the tip that bears one, past blank ones: none if only genesis.
    last_time: Option<u64>,
    contracts: Forest,
    /// The ids of the blocks below the tip.
    blocks: Forest,
    actors: ActorStore,
    active: Vec<BlockHash>,
    undo: BTreeMap<BlockHash, BlockUndo>,
}

impl Blockchain {
    /// A chain with an empty contract accumulator.
    pub fn new(params: ChainParams) -> Result<Self, ChainError> {
        Self::at_genesis(params, Forest::new())
    }

    /// DEVNET ONLY. A chain whose contract accumulator already holds `ids`,
    /// so a private test network has something to spend. Contracts enter a
    /// public chain only by minting; this constructor is removed before any
    /// public release. Returns the catchup that turns `Proof::Transient`
    /// into `Proof::Committed` for each id. Duplicate ids are rejected with
    /// [`ChainError::DuplicateContract`]: the accumulator stores ids, and two
    /// equal leaves would leave one of them unspendable. Leaves are inserted
    /// in sorted order, so `ids` is a set: any permutation of it yields the
    /// same genesis, and two nodes cannot fork on seed ordering alone.
    #[cfg(any(test, feature = "devnet"))]
    pub fn devnet_genesis(
        params: ChainParams,
        ids: &[ContractID],
    ) -> Result<(Self, Catchup), ChainError> {
        if params.version != 1 {
            return Err(ChainError::UnsupportedVersion);
        }
        let mut seeded = BTreeSet::new();
        for id in ids {
            if !seeded.insert(*id) {
                return Err(ChainError::DuplicateContract);
            }
        }
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = Forest::new().work_forest();
        for id in &seeded {
            work.insert(&ContractLeaf(*id), &hasher);
        }
        let (contracts, catchup) = work.normalize(&hasher);
        Ok((Self::at_genesis(params, contracts)?, catchup))
    }

    /// The genesis header over `contracts`. Shared by [`Self::new`] and the
    /// devnet constructor.
    fn at_genesis(params: ChainParams, contracts: Forest) -> Result<Self, ChainError> {
        if params.version != 1 {
            return Err(ChainError::UnsupportedVersion);
        }
        let mut actors = ActorStore::new(params.storage)?;
        let contract_root = contracts.root(&utreexo::utreexo_hasher::<ContractLeaf>());
        let header = BlockHeader {
            version: params.version,
            height: 0,
            core_block: None,
            core_block_hash: [0; 32],
            parent: BlockHash::new([0; 32]),
            witness_root: empty_sequence_id(),
            effects_root: empty_sequence_id(),
            state: StateCommitment {
                contracts: contract_root,
                actors: actors.actor_root()?,
                available_storage_units: actors.available_units(),
                blocks: Forest::new().root(&utreexo::utreexo_hasher::<BlockLeaf>()),
            },
            time: None,
            slot: Slot::default(),
            size: 0,
        };
        let genesis = header.id();
        Ok(Self {
            params,
            header,
            last_time: None,
            contracts,
            blocks: Forest::new(),
            actors,
            active: vec![genesis],
            undo: BTreeMap::new(),
        })
    }

    /// The state at the tip as a snapshot carries it: the last time at or below the tip (a flag byte, then the time
    /// in `u64` little-endian if there is one), the contract accumulator, that of the blocks below, then the number of actors and, for each in
    /// order, its id and the length and bytes of the envelope of the cells its entry commits to. With the tip's header
    /// it is all [`Self::from_snapshot`] needs.
    ///
    /// The header does not commit to the last time: of a blank tip, it is the snapshot's word alone.
    pub fn snapshot(&self) -> Result<Vec<u8>, ChainError> {
        let mut bytes = self.snapshot_head();
        let actors = self.faulted(self.actors.snapshot())?;
        let count = u32::try_from(actors.len()).map_err(|_| ChainError::LimitExceeded)?;
        bytes.extend_from_slice(&count.to_le_bytes());
        for (id, envelope) in actors {
            let envelope = envelope.encode();
            let length = u32::try_from(envelope.len()).map_err(|_| ChainError::LimitExceeded)?;
            bytes.extend_from_slice(&id);
            bytes.extend_from_slice(&length.to_le_bytes());
            bytes.extend_from_slice(&envelope);
        }
        Ok(bytes)
    }

    /// The start of [`Self::snapshot`]: the last time, the contract accumulator, then that of the blocks below.
    fn snapshot_head(&self) -> Vec<u8> {
        let mut bytes = match self.last_time {
            None => vec![0],
            Some(time) => [&[1][..], &time.to_le_bytes()].concat(),
        };
        bytes.extend(readerwriter::Encodable::encode_to_vec(&self.contracts));
        bytes.extend(readerwriter::Encodable::encode_to_vec(&self.blocks));
        bytes
    }

    /// The state as [`Self::snapshot`] holds it, split to be fetched in parts: its head, the cells of the actor trie,
    /// and each actor's envelope.
    pub fn state_parts(&self) -> Result<crate::parts::StateParts, ChainError> {
        let root = self.faulted(self.actors.actor_root_cell())?;
        let actors = self
            .faulted(self.actors.snapshot())?
            .into_iter()
            .map(|(id, envelope)| (id, envelope.encode()))
            .collect();
        Ok(crate::parts::StateParts::new(
            self.snapshot_head(),
            root,
            actors,
        )?)
    }

    /// The state as a checkpoint writes it over the last: the head of [`Self::snapshot`] (the last time and both
    /// accumulators), then each actor touched since the last checkpoint, in order, with the envelope of the cells its
    /// entry commits to, or none for one gone. A chain from [`Self::from_snapshot`] counts every actor as touched,
    /// one from [`Self::from_checkpoint`] none.
    ///
    /// The actors stay held, and the next call gives them again, until [`Self::checkpointed`].
    pub fn take_checkpoint(&mut self) -> Result<Checkpoint, ChainError> {
        let changes = self.actors.changes();
        let changes = self.faulted(changes)?;
        Ok(Checkpoint {
            head: self.snapshot_head(),
            actors: changes
                .actors
                .into_iter()
                .map(|(id, envelope)| (id, envelope.map(|envelope| envelope.encode())))
                .collect(),
            cells: changes.cells,
            expiries: changes.expiries,
        })
    }

    /// The chain on `base`, which now holds what the last [`Self::take_checkpoint`] gave: the actors it held for it
    /// are read from `base` from now on, unless they changed since. Its clones share it.
    pub fn checkpointed(&mut self, base: Arc<dyn crate::base::ActorBase>) {
        self.actors.checkpointed(base);
    }

    /// `result`, or the base's failure if the actors failed to read it on the way.
    fn faulted<T, E: Into<ChainError>>(&self, result: Result<T, E>) -> Result<T, ChainError> {
        match self.actors.take_fault() {
            Some(error) => Err(error.into()),
            None => result.map_err(Into::into),
        }
    }

    /// The chain at the block of `header`, from the [`Self::snapshot`] of its state, in place of genesis and every
    /// block since. The state must be the one the header commits to. Nothing below the header can be rewound to.
    pub fn from_snapshot(
        params: ChainParams,
        header: BlockHeader,
        bytes: &[u8],
    ) -> Result<Self, ChainError> {
        use readerwriter::Reader;

        let (head, actors) = Reader::read_all(&mut { bytes }, |reader| {
            let head = read_head(reader)?;
            let count = reader.read_u32()?;
            let mut actors = Vec::new();
            for _ in 0..count {
                let id = reader.read_u8x32()?;
                let length = reader.read_u32()? as usize;
                actors.push((id, reader.read_bytes(length)?));
            }
            Ok::<_, readerwriter::ReadError>((head, actors))
        })
        .map_err(|_| CellError::InvalidFormat)?;
        Self::restored(params, header, head, actors)
    }

    /// The chain at the block of `header`, from the head a [`Self::take_checkpoint`] there gave and `base`, which
    /// holds what the checkpoints up to it wrote. No actor is read: each one is when needed, and checked then.
    pub fn from_checkpoint(
        params: ChainParams,
        header: BlockHeader,
        head: &[u8],
        base: Arc<dyn crate::base::ActorBase>,
    ) -> Result<Self, ChainError> {
        use readerwriter::Reader;

        let (last_time, contracts, blocks) =
            Reader::read_all(&mut { head }, read_head).map_err(|_| CellError::InvalidFormat)?;
        Self::check_head(params, &header, last_time, &contracts, &blocks)?;
        let actors = ActorStore::new(params.storage)?.on_base(
            header.state.available_storage_units,
            header.state.actors,
            base,
        )?;
        actors.assert_supply(header.height)?;
        let tip = header.id();
        Ok(Self {
            params,
            header,
            last_time,
            contracts,
            blocks,
            actors,
            active: vec![tip],
            undo: BTreeMap::new(),
        })
    }

    /// Whether the head of a state is that of the block of `header`.
    fn check_head(
        params: ChainParams,
        header: &BlockHeader,
        last_time: Option<u64>,
        contracts: &Forest,
        blocks: &Forest,
    ) -> Result<(), ChainError> {
        if params.version != 1 || header.version != params.version {
            return Err(ChainError::UnsupportedVersion);
        }
        if header.time.is_some() && last_time != header.time {
            return Err(CellError::InvalidFormat.into());
        }
        if contracts.root(&utreexo::utreexo_hasher::<ContractLeaf>()) != header.state.contracts
            || blocks.root(&utreexo::utreexo_hasher::<BlockLeaf>()) != header.state.blocks
        {
            return Err(ChainError::CommitmentMismatch);
        }
        Ok(())
    }

    /// The chain at the block of `header` from its state's parts, checked against what the header commits to.
    fn restored(
        params: ChainParams,
        header: BlockHeader,
        (last_time, contracts, blocks): (Option<u64>, Forest, Forest),
        actors: Vec<([u8; 32], Vec<u8>)>,
    ) -> Result<Self, ChainError> {
        Self::check_head(params, &header, last_time, &contracts, &blocks)?;
        let actors = actors
            .into_iter()
            .map(|(id, envelope)| {
                // Four gas per byte, as for a contract's envelope.
                let mut gas = (envelope.len() as u64).saturating_mul(1024);
                Ok((
                    id,
                    CellEnvelope::decode(&envelope, envelope.len(), &mut gas)?,
                ))
            })
            .collect::<Result<Vec<_>, CellError>>()?;
        let mut actors = ActorStore::new(params.storage)?
            .restored(header.state.available_storage_units, actors)?;
        if actors.actor_root()? != header.state.actors {
            return Err(ChainError::CommitmentMismatch);
        }
        actors.assert_supply(header.height)?;
        let tip = header.id();
        Ok(Self {
            params,
            header,
            last_time,
            contracts,
            blocks,
            actors,
            active: vec![tip],
            undo: BTreeMap::new(),
        })
    }

    /// The time of the last block at or below the tip that bears one, past blank ones; none if only genesis.
    pub const fn last_time(&self) -> Option<u64> {
        self.last_time
    }

    pub fn tip(&self) -> BlockHash {
        self.header.id()
    }

    pub fn height(&self) -> u64 {
        self.header.height
    }

    pub fn version(&self) -> u32 {
        self.header.version
    }

    pub fn limits(&self) -> BlockLimits {
        self.params.limits
    }

    pub fn state_commitment(&self) -> StateCommitment {
        self.header.state
    }

    /// The current committed header, including genesis.
    pub fn header(&self) -> &BlockHeader {
        &self.header
    }

    pub fn available_storage_bytes(&self) -> Result<u64, ChainError> {
        self.actors
            .available_units()
            .checked_mul(self.params.storage.unit_bytes)
            .ok_or(ChainError::LimitExceeded)
    }

    pub fn actor_usage(&self, actor: &ActorID) -> Result<u64, ChainError> {
        Ok(self.actors.actor_usage(actor)?)
    }

    /// Snapshot content and exact body availability for archives/witness creation.
    pub fn actor_storage(&self, actor: &ActorID) -> Result<StoredActor, ChainError> {
        Ok(self.actors.stored_actor(actor)?)
    }

    /// Current actor code, state, and storage availability.
    pub fn actor_info(&self, actor: &ActorID) -> Result<ActorInfo, ChainError> {
        Ok(self.actors.actor_info(actor, self.height())?)
    }

    /// Runs a data-only actor getter at the current committed height.
    /// The VM restores the registry on success and failure; no chain state changes.
    pub fn query_actor(
        &mut self,
        actor: ActorID,
        argument: flamevm::Value,
        gas_limit: u64,
        cells: Arc<CellIndex>,
    ) -> Result<flamevm::QueryResult, VMError> {
        let block = BlockContext {
            height: self.height(),
        };
        flamevm::query_actor(actor, argument, gas_limit, &mut self.actors, &block, cells)
    }

    pub fn actor_capacity(&self, actor: &ActorID, height: u64) -> Result<u64, ChainError> {
        if height < self.height() {
            return Err(VMError::StorageHeightInPast.into());
        }
        Ok(self.actors.actor_capacity(actor, height)?)
    }

    /// The committed contract accumulator at the tip. Callers verify
    /// membership proofs against it before building a spend.
    pub fn contract_forest(&self) -> &Forest {
        &self.contracts
    }

    /// The accumulator of the ids of the blocks below the tip, which its state commits to.
    pub fn block_forest(&self) -> &Forest {
        &self.blocks
    }

    /// Builds a candidate by running the same transition as validation, then
    /// rolling it back. Its time is the last one below and its slot the default;
    /// [`Self::build_block_at`] takes them.
    pub fn build_block(
        &mut self,
        core_block_hash: [u8; 32],
        transactions: Vec<BlockTx>,
    ) -> Result<Block, ChainError> {
        self.build_block_at(
            core_block_hash,
            Slot::default(),
            self.last_time,
            transactions,
        )
    }

    /// Builds a candidate in `slot` at `time`, Unix milliseconds or none, as
    /// [`Self::build_block`] does, its size that of its encoding. A time
    /// before the last one below is refused.
    pub fn build_block_at(
        &mut self,
        core_block_hash: [u8; 32],
        slot: Slot,
        time: Option<u64>,
        transactions: Vec<BlockTx>,
    ) -> Result<Block, ChainError> {
        let height = self
            .header
            .height
            .checked_add(1)
            .ok_or(ChainError::LimitExceeded)?;
        let mut block = Block {
            header: BlockHeader {
                version: self.params.version,
                height,
                core_block: None,
                core_block_hash,
                parent: self.tip(),
                witness_root: empty_sequence_id(),
                effects_root: empty_sequence_id(),
                state: self.header.state,
                time,
                slot,
                size: 0,
            },
            transactions,
        };
        block.header.witness_root = block.witness_root()?;
        self.check_header(&block)?;

        self.actors.push_outer_checkpoint();
        let transition = self.execute_body(&block, &mut |_, _, _| Ok(()));
        self.actors.rollback_outer_checkpoint();
        let transition = transition?;
        block.header.state = transition.state;
        block.header.effects_root = transition.effects_root;
        block.header.size =
            u32::try_from(block.to_bytes()?.len()).map_err(|_| ChainError::LimitExceeded)?;
        Block::from_bytes_bounded(&block.to_bytes()?, self.params)?;
        Ok(block)
    }

    pub fn connect(&mut self, block: &Block) -> Result<AppliedBlock, ChainError> {
        self.connect_with_observer(block, |_, _, _| Ok(()))
    }

    /// Connects a block and exposes each `TxLog` before `apply_log` consumes its linear values.
    /// The observer can read the log without a clone or a decode step.
    ///
    /// The observer runs in execution order before the block passes all checks.
    /// The caller can publish observations only after this method returns `Ok`.
    /// Errors from the observer or block checks roll back the chain, but not observer side effects.
    pub fn connect_with_observer<F>(
        &mut self,
        block: &Block,
        mut observe: F,
    ) -> Result<AppliedBlock, ChainError>
    where
        F: FnMut(ExecutionRecord, &TxLog, Option<&str>) -> Result<(), ChainError>,
    {
        self.check_header(block)?;
        self.actors.push_outer_checkpoint();
        let old_header = self.header.clone();
        let old_contracts = self.contracts.clone();
        let old_blocks = self.blocks.clone();

        let transition = match self.execute_body(block, &mut observe) {
            Ok(transition)
                if transition.state == block.header.state
                    && transition.effects_root == block.header.effects_root =>
            {
                transition
            }
            Ok(_) => {
                self.actors.rollback_outer_checkpoint();
                return Err(ChainError::CommitmentMismatch);
            }
            Err(error) => {
                self.actors.rollback_outer_checkpoint();
                return Err(error);
            }
        };

        self.contracts = transition.contracts;
        self.blocks = transition.blocks;
        self.header = block.header.clone();
        let old_time = self.last_time;
        self.last_time = block.header.time.or(old_time);
        let id = self.header.id();
        let actors = self.actors.take_outer_checkpoint();
        self.undo.insert(
            id,
            BlockUndo {
                header: old_header,
                last_time: old_time,
                contracts: old_contracts,
                blocks: old_blocks,
                actors,
            },
        );
        self.active.push(id);
        Ok(AppliedBlock {
            id,
            catchup: transition.catchup,
            history: transition.history,
            records: transition.records,
        })
    }

    /// [`Self::execute_block`], failed by the base if it failed on the way: a message whose actor could not be read
    /// fails the block, not the message.
    fn execute_body<F>(&mut self, block: &Block, observe: &mut F) -> Result<Transition, ChainError>
    where
        F: FnMut(ExecutionRecord, &TxLog, Option<&str>) -> Result<(), ChainError>,
    {
        self.actors.take_fault();
        let transition = self.execute_block(block, observe);
        self.faulted(transition)
    }

    fn execute_block<F>(&mut self, block: &Block, observe: &mut F) -> Result<Transition, ChainError>
    where
        F: FnMut(ExecutionRecord, &TxLog, Option<&str>) -> Result<(), ChainError>,
    {
        self.actors.begin_block(block.header.height)?;
        let mut work = self.contracts.work_forest();
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut records = Vec::new();
        let mut sends = VecDeque::new();
        let mut seen_outputs = BTreeSet::new();
        let mut external_gas = 0u64;
        let mut internal_gas = 0u64;
        let mut multiplications = 0usize;
        let mut message_count = 0usize;

        for block_tx in &block.transactions {
            let (log, metrics) = block_tx.tx.verify_with_metrics(block_tx.limits)?;
            let direct_send_gas = log.direct_send_gas().ok_or(ChainError::LimitExceeded)?;
            let gas_credit = metrics
                .gas_used
                .checked_sub(direct_send_gas)
                .ok_or(ChainError::LimitExceeded)?;
            if gas_credit > self.params.limits.max_gas_credit
                || metrics.multiplications > self.params.limits.max_multiplications_per_transaction
            {
                return Err(ChainError::LimitExceeded);
            }
            external_gas = external_gas
                .checked_add(gas_credit)
                .ok_or(ChainError::LimitExceeded)?;
            internal_gas = internal_gas
                .checked_add(direct_send_gas)
                .ok_or(ChainError::LimitExceeded)?;
            multiplications = multiplications
                .checked_add(metrics.multiplications)
                .ok_or(ChainError::LimitExceeded)?;
            if external_gas > self.params.limits.max_external_gas
                || internal_gas > self.params.limits.max_internal_gas
                || multiplications > self.params.limits.max_multiplications
            {
                return Err(ChainError::LimitExceeded);
            }
            let txid = block_tx.tx.txid;

            let record = ExecutionRecord {
                kind: ExecutionKind::External,
                txid,
            };

            observe(record, &log, None)?;

            let execution_cells = block_tx.tx.execution_cells()?;
            let mut replay_cells = execution_cells.as_ref().clone();
            self.apply_log_with_cells(
                &mut work,
                &hasher,
                ExecutionKind::External,
                log,
                &block_tx.proofs,
                &mut sends,
                &mut seen_outputs,
                block.header.height,
                &mut replay_cells,
            )?;
            records.push(record);
            // Finish this external transaction's complete FIFO message closure
            // before advancing; every descendant sees only this execution Cell hierarchy.
            while let Some(message) = sends.pop_front() {
                if message_count >= self.params.limits.max_messages {
                    return Err(ChainError::LimitExceeded);
                }
                message_count += 1;
                let context = BlockContext {
                    height: block.header.height,
                };
                let failed_message = message.clone();
                self.actors.push_checkpoint();
                let staged = match message.execute_tx_with_cells(
                    &mut self.actors,
                    &context,
                    Arc::clone(&execution_cells),
                ) {
                    Ok(result) => self
                        .actors
                        .actor_root()
                        .map(|root| {
                            (
                                ExecutionKind::Internal,
                                result.into_log(),
                                Some((root, self.actors.available_units())),
                                None,
                            )
                        })
                        .map_err(ChainError::from),
                    Err(error) => Self::bounce_log(failed_message).map(|log| {
                        (
                            ExecutionKind::InternalFailed,
                            log,
                            None,
                            Some(error.to_string()),
                        )
                    }),
                };
                self.actors.pop_checkpoint_rollback();
                let (kind, log, executed_actor_state, error) = staged?;
                let txid = TxID::from_log(log.entries());

                let record = ExecutionRecord { kind, txid };
                observe(record, &log, error.as_deref())?;

                let mut replay_cells = execution_cells.as_ref().clone();
                self.apply_log_with_cells(
                    &mut work,
                    &hasher,
                    kind,
                    log,
                    &[],
                    &mut sends,
                    &mut seen_outputs,
                    block.header.height,
                    &mut replay_cells,
                )?;
                if let Some(expected) = executed_actor_state {
                    let replayed = (self.actors.actor_root()?, self.actors.available_units());
                    if replayed != expected {
                        return Err(ChainError::CommitmentMismatch);
                    }
                }
                records.push(record);
            }
        }

        self.actors.freeze_expired_actors()?;

        let (contracts, catchup) = work.normalize(&hasher);
        let block_hasher = utreexo::utreexo_hasher::<BlockLeaf>();
        let mut below = self.blocks.work_forest();
        below.insert(&BlockLeaf(block.header.parent), &block_hasher);
        let (blocks, history) = below.normalize(&block_hasher);
        let state = StateCommitment {
            contracts: contracts.root(&hasher),
            actors: self.actors.actor_root()?,
            available_storage_units: self.actors.available_units(),
            blocks: blocks.root(&block_hasher),
        };
        let effects_root = sequence_cell(&records)?.id();
        self.actors.assert_supply(block.header.height)?;
        Ok(Transition {
            contracts,
            catchup,
            blocks,
            history,
            records,
            state,
            effects_root,
        })
    }

    fn bounce_log(message: Message) -> Result<TxLog, ChainError> {
        let receive = *message.id().as_bytes();
        let (anchor, _) = message.anchor.split();
        let refund_predicate = message.refund_predicate.clone();
        let payload = message.into_payload();
        Ok(TxLog::from(vec![
            TxEntry::Header(TxHeader {
                version: 1,
                locktime: 0,
            }),
            TxEntry::Receive(receive),
            TxEntry::Output(Contract::new(refund_predicate, anchor, payload)?),
        ]))
    }

    // Keep the separately journaled state lanes explicit at this replay boundary.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn apply_log(
        &mut self,
        work: &mut utreexo::WorkForest,
        hasher: &merkle::Hasher<ContractLeaf>,
        kind: ExecutionKind,
        log: TxLog,
        proofs: &[Proof],
        sends: &mut VecDeque<Message>,
        seen_outputs: &mut BTreeSet<ContractID>,
        height: u64,
    ) -> Result<(), ChainError> {
        self.apply_log_with_cells(
            work,
            hasher,
            kind,
            log,
            proofs,
            sends,
            seen_outputs,
            height,
            &mut (),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_log_with_cells(
        &mut self,
        work: &mut utreexo::WorkForest,
        hasher: &merkle::Hasher<ContractLeaf>,
        kind: ExecutionKind,
        log: TxLog,
        proofs: &[Proof],
        sends: &mut VecDeque<Message>,
        seen_outputs: &mut BTreeSet<ContractID>,
        height: u64,
        cells: &mut dyn CellReader,
    ) -> Result<(), ChainError> {
        Self::validate_log_shape(kind, &log, height)?;
        let expected = log
            .iter()
            .filter(|entry| matches!(entry, TxEntry::Input(_)))
            .count();
        if expected != proofs.len() {
            return Err(ChainError::ProofCount);
        }

        let mut proofs = proofs.iter();
        let mut new_outputs = BTreeSet::new();
        let mut new_sends = Vec::new();
        let mut new_actors = Vec::new();
        self.actors.push_checkpoint();
        let result = work.batch(|work| {
            for entry in log.into_entries() {
                match entry {
                    TxEntry::Input(id) => {
                        work.delete(&ContractLeaf(id), proofs.next().unwrap(), hasher)?;
                    }
                    TxEntry::Output(contract) => {
                        let id = contract.id();
                        if seen_outputs.contains(&id) || !new_outputs.insert(id) {
                            return Err(ChainError::DuplicateContract);
                        }
                        work.insert(&ContractLeaf(id), hasher);
                    }
                    TxEntry::Send(message) => new_sends.push(message),
                    TxEntry::ActorDeploy { actor, code } => {
                        let actor = Self::canonical_effect_actor(&actor)?;
                        if code.id() != actor.to_hash() {
                            return Err(ChainError::InvalidEffectLog);
                        }
                        self.actors.replay_deploy(actor.clone(), code)?;
                        new_actors.push(actor);
                    }
                    TxEntry::ActorSave { actor, state } => {
                        let actor = Self::canonical_effect_actor(&actor)?;
                        self.actors.replay_save(&actor, state, height)?;
                    }
                    TxEntry::ActorRestore { actor, state } => {
                        self.actors
                            .restore_with_cells(&actor, &state.into(), cells)?;
                        new_actors.push(actor);
                    }
                    TxEntry::SetCode { actor, code } => {
                        let actor = Self::canonical_effect_actor(&actor)?;
                        self.actors.replay_set_code(&actor, code, height)?;
                    }
                    TxEntry::StoragePurchase {
                        actor,
                        bytes,
                        expiry_height,
                        fee_sparks,
                    } => {
                        let actor = Self::canonical_effect_actor(&actor)?;
                        let actual = self
                            .actors
                            .purchase_storage(&actor, bytes, height)?
                            .ok_or(ChainError::InvalidEffectLog)?;
                        if actual.expiry_height != expiry_height || actual.fee_sparks != fee_sparks
                        {
                            return Err(ChainError::InvalidEffectLog);
                        }
                    }
                    TxEntry::ActorDestroy { actor } => {
                        let actor = Self::canonical_effect_actor(&actor)?;
                        self.actors.replay_destroy(&actor)?;
                    }
                    _ => {}
                }
            }
            for actor in &new_actors {
                if self.actors.exists(actor) {
                    self.actors.validate_actor_storage(actor, height)?;
                }
            }
            Ok::<_, ChainError>(())
        });
        match result {
            Ok(_) => {
                self.actors.pop_checkpoint_commit();
                seen_outputs.extend(new_outputs);
                sends.extend(new_sends);
                Ok(())
            }
            Err(error) => {
                self.actors.pop_checkpoint_rollback();
                Err(error)
            }
        }
    }

    fn canonical_effect_actor(actor: &ActorID) -> Result<ActorID, ChainError> {
        Ok(*actor)
    }

    fn validate_log_shape(
        kind: ExecutionKind,
        log: &TxLog,
        _height: u64,
    ) -> Result<(), ChainError> {
        let entries = log.entries();
        let Some(TxEntry::Header(header)) = entries.first() else {
            return Err(ChainError::InvalidEffectLog);
        };
        if entries[1..]
            .iter()
            .any(|entry| matches!(entry, TxEntry::Header(_)))
        {
            return Err(ChainError::InvalidEffectLog);
        }

        match kind {
            ExecutionKind::External => {
                if entries[1..].iter().any(|entry| {
                    matches!(
                        entry,
                        TxEntry::Receive(_)
                            | TxEntry::ActorDeploy { .. }
                            | TxEntry::IssuePub(..)
                            | TxEntry::ActorSave { .. }
                            | TxEntry::ActorRestore { .. }
                            | TxEntry::SetCode { .. }
                            | TxEntry::StoragePurchase { .. }
                            | TxEntry::ActorDestroy { .. }
                    )
                }) {
                    return Err(ChainError::InvalidEffectLog);
                }
            }
            ExecutionKind::Internal => {
                if header.version != 1
                    || header.locktime != 0
                    || !matches!(entries.get(1), Some(TxEntry::Receive(_)))
                {
                    return Err(ChainError::InvalidEffectLog);
                }
                let mut destroying = false;
                for entry in entries.iter().skip(2) {
                    if destroying && !matches!(entry, TxEntry::ActorDestroy { .. }) {
                        return Err(ChainError::InvalidEffectLog);
                    }
                    match entry {
                        TxEntry::Receive(_)
                        | TxEntry::Input(_)
                        | TxEntry::IssuePriv(..)
                        | TxEntry::Fee(_) => return Err(ChainError::InvalidEffectLog),
                        TxEntry::ActorDestroy { .. } => destroying = true,
                        _ => {}
                    }
                }
            }
            ExecutionKind::InternalFailed => {
                if header.version != 1
                    || header.locktime != 0
                    || entries.len() != 3
                    || !matches!(entries[1], TxEntry::Receive(_))
                    || !matches!(entries[2], TxEntry::Output(_))
                {
                    return Err(ChainError::InvalidEffectLog);
                }
            }
        }
        Ok(())
    }

    fn check_header(&self, block: &Block) -> Result<(), ChainError> {
        let expected_height = self
            .header
            .height
            .checked_add(1)
            .ok_or(ChainError::LimitExceeded)?;
        if block.header.version != self.params.version
            || block.header.height != expected_height
            || block.header.parent != self.tip()
            || block
                .header
                .time
                .zip(self.last_time)
                .is_some_and(|(time, last)| time < last)
        {
            return Err(ChainError::InvalidHeader);
        }
        if block.transactions.len() > self.params.limits.max_transactions {
            return Err(ChainError::LimitExceeded);
        }

        let mut witness_bytes = 0usize;
        let mut script_bytes = 0usize;
        for tx in &block.transactions {
            if tx.tx.header().version != self.params.version
                || tx.tx.script().len() > self.params.limits.max_transaction_script_bytes
                || tx.limits.gas > self.params.limits.max_transaction_gas
                || tx.proofs.len() > self.params.limits.max_proofs_per_transaction
                || tx.proofs.iter().any(|proof| {
                    proof.as_path().is_some_and(|path| {
                        path.neighbors.len() > self.params.limits.max_proof_depth
                    })
                })
            {
                return Err(ChainError::InvalidTransactionEnvelope);
            }
            witness_bytes = witness_bytes
                .checked_add(tx.witness_size().ok_or(ChainError::LimitExceeded)?)
                .ok_or(ChainError::LimitExceeded)?;
            script_bytes = script_bytes
                .checked_add(tx.tx.script().len())
                .ok_or(ChainError::LimitExceeded)?;
        }
        if witness_bytes > self.params.limits.max_witness_bytes
            || script_bytes > self.params.limits.max_script_bytes
        {
            return Err(ChainError::LimitExceeded);
        }
        // In-memory builders must obey the same logical expansion bound as
        // network admission, not bypass it by skipping Cell decoding.
        Block::from_bytes_bounded(&block.to_bytes()?, self.params)?;
        if block.witness_root()? != block.header.witness_root {
            return Err(ChainError::InvalidHeader);
        }
        Ok(())
    }

    /// Keeps the undo records of the newest `depth` blocks and drops the
    /// rest, so the chain can be rewound by at most `depth` blocks:
    /// [`Self::disconnect_tip`] and [`Self::reorganize`] then refuse with
    /// [`ChainError::UndoUnavailable`] there. Each record holds a whole
    /// `Forest`, so a chain that is never rewound otherwise grows by one on
    /// every block for as long as it runs.
    ///
    /// Cheap to call after every connect: it walks down from the newest
    /// prunable block and stops at the first one already pruned.
    pub fn forget_undo_below(&mut self, depth: usize) {
        let Some(end) = self.active.len().checked_sub(depth) else {
            return;
        };
        for id in self.active[..end].iter().rev() {
            if self.undo.remove(id).is_none() {
                break;
            }
        }
    }

    pub fn disconnect_tip(&mut self, expected: BlockHash) -> Result<(), ChainError> {
        if self.tip() != expected || self.header.height == 0 {
            return Err(ChainError::NotActiveTip);
        }
        let undo = self
            .undo
            .remove(&expected)
            .ok_or(ChainError::UndoUnavailable)?;
        self.actors.apply_undo(undo.actors);
        self.contracts = undo.contracts;
        self.blocks = undo.blocks;
        self.header = undo.header;
        self.last_time = undo.last_time;
        self.active.pop();
        Ok(())
    }

    /// Atomically detaches to `ancestor` and attaches the caller-selected
    /// branch. Fork choice and Bitcoin validation remain outside this type.
    pub fn reorganize<'a>(
        &mut self,
        ancestor: BlockHash,
        replacement: impl IntoIterator<Item = &'a Block>,
    ) -> Result<ReorgOutcome, ChainError> {
        let ancestor_pos = self
            .active
            .iter()
            .position(|id| *id == ancestor)
            .ok_or(ChainError::UnknownAncestor)?;
        let replacement: Vec<_> = replacement.into_iter().collect();
        let mut expected_parent = ancestor;
        let mut expected_height = ancestor_pos as u64 + 1;
        for block in &replacement {
            if block.header.parent != expected_parent || block.header.height != expected_height {
                return Err(ChainError::InvalidHeader);
            }
            expected_parent = block.header.id();
            expected_height = expected_height
                .checked_add(1)
                .ok_or(ChainError::LimitExceeded)?;
        }

        // ponytail: one full snapshot makes a rare failed reorg obviously
        // atomic; replace with retained forward blocks/deltas if profiling
        // shows reorg-time cloning matters.
        let snapshot = (
            self.header.clone(),
            self.last_time,
            self.contracts.clone(),
            self.actors.clone(),
            self.active.clone(),
            self.undo.clone(),
            self.blocks.clone(),
        );

        let result = (|| {
            let mut detached = Vec::new();
            while self.active.len() > ancestor_pos + 1 {
                let tip = self.tip();
                self.disconnect_tip(tip)?;
                detached.push(tip);
            }
            let mut attached = Vec::new();
            for block in replacement {
                attached.push(self.connect(block)?);
            }
            Ok(ReorgOutcome { detached, attached })
        })();

        if result.is_err() {
            self.header = snapshot.0;
            self.last_time = snapshot.1;
            self.contracts = snapshot.2;
            self.actors = snapshot.3;
            self.active = snapshot.4;
            self.undo = snapshot.5;
            self.blocks = snapshot.6;
        }
        result
    }
}

/// Utreexo leaf for a contract id. Public so callers outside the crate can
/// verify and refresh their own membership proofs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ContractLeaf(pub ContractID);

impl MerkleItem for ContractLeaf {
    fn commit(&self, t: &mut Transcript) {
        t.append_message(b"contract.id", &self.0);
    }
}

/// Utreexo leaf for the id of a block below the tip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BlockLeaf(pub BlockHash);

impl MerkleItem for BlockLeaf {
    fn commit(&self, t: &mut Transcript) {
        t.append_message(b"block.id", self.0.as_bytes());
    }
}

#[derive(thiserror::Error, Debug)]
pub enum ChainError {
    #[error("unsupported Flame protocol version")]
    UnsupportedVersion,
    #[error("invalid block header")]
    InvalidHeader,
    #[error("invalid external transaction envelope")]
    InvalidTransactionEnvelope,
    #[error("block resource limit exceeded")]
    LimitExceeded,
    #[error("missing or trailing Utreexo proof")]
    ProofCount,
    #[error("duplicate contract id in one block")]
    DuplicateContract,
    #[error("invalid transaction effect log")]
    InvalidEffectLog,
    #[error("block commitment mismatch")]
    CommitmentMismatch,
    #[error("requested block is not the active tip")]
    NotActiveTip,
    #[error("reorg ancestor is not on the retained active chain")]
    UnknownAncestor,
    #[error("undo data is unavailable")]
    UndoUnavailable,
    #[error(transparent)]
    Vm(#[from] VMError),
    #[error(transparent)]
    Utreexo(#[from] UtreexoError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Cells(#[from] CellError),
    #[error(transparent)]
    Base(#[from] crate::base::BaseError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::{ActorBase, MemoryBase, Tables};
    use flamevm::{
        Anchor, ClearToken, Dict, FLAME_FLAVOR, Predicate, Scalar, ScriptBuilder, Token, Value,
        empty_state, state_root,
    };

    fn refund_predicate() -> Predicate {
        Predicate::opaque(Predicate::unspendable_key())
    }

    fn message(target: impl Into<ActorAddress>, payload: Value, gas: u64, anchor: u8) -> Message {
        Message::new(
            target,
            None,
            Anchor([anchor; 32]),
            payload,
            gas,
            refund_predicate(),
        )
        .expect("test payload is portable")
    }

    fn external_tx(program: ScriptBuilder, locktime: u32) -> BlockTx {
        let limits = Limits { gas: 100_000 };
        BlockTx {
            tx: program
                .build_tx(
                    TxHeader {
                        version: 1,
                        locktime,
                    },
                    limits,
                )
                .expect("build external transaction")
                .without_signature()
                .expect("program has no signtx authorization"),
            limits,
            proofs: Vec::new(),
        }
    }

    fn external_txs(count: u32, program: impl Fn() -> ScriptBuilder) -> Vec<BlockTx> {
        (0..count)
            .map(|locktime| external_tx(program(), locktime))
            .collect()
    }

    fn assert_bounce_matches(log: &TxLog, original: &Message) {
        assert_eq!(log.entries().len(), 3);
        assert!(matches!(
            log.entries()[0],
            TxEntry::Header(TxHeader {
                version: 1,
                locktime: 0
            })
        ));
        assert!(matches!(
            log.entries()[1],
            TxEntry::Receive(id) if id == *original.id().as_bytes()
        ));
        let TxEntry::Output(contract) = &log.entries()[2] else {
            panic!("bounce must contain exactly one output");
        };
        assert_eq!(contract.anchor, original.anchor.split().0);
        assert_eq!(
            contract.predicate.verification_key(),
            original.refund_predicate.verification_key()
        );
        assert_eq!(
            state_root(contract.payload()),
            state_root(original.payload())
        );
    }

    #[test]
    fn aggregate_limits_reject_many_individually_valid_transactions() {
        let single = external_tx(ScriptBuilder::new().nop(), 0);
        let (_, metrics) = single
            .tx
            .verify_with_metrics(single.limits)
            .expect("single transaction is valid");
        let witness_bytes = single.witness_size().unwrap();

        let mut gas_params = ChainParams::default();
        gas_params.limits.max_gas_credit = metrics.gas_used;
        gas_params.limits.max_external_gas = metrics.gas_used * 2;
        let mut chain = Blockchain::new(gas_params).unwrap();
        assert!(matches!(
            chain.build_block([1; 32], external_txs(3, || ScriptBuilder::new().nop())),
            Err(ChainError::LimitExceeded)
        ));

        let mut script_params = ChainParams::default();
        script_params.limits.max_transaction_script_bytes = 1;
        script_params.limits.max_script_bytes = 2;
        let mut chain = Blockchain::new(script_params).unwrap();
        assert!(matches!(
            chain.build_block([2; 32], external_txs(3, || ScriptBuilder::new().nop())),
            Err(ChainError::LimitExceeded)
        ));
        let mut lenient = Blockchain::new(ChainParams::default()).unwrap();
        let oversized = lenient
            .build_block([2; 32], external_txs(3, || ScriptBuilder::new().nop()))
            .unwrap();
        assert!(matches!(
            chain.connect(&oversized),
            Err(ChainError::LimitExceeded)
        ));

        let mut witness_params = ChainParams::default();
        witness_params.limits.max_witness_bytes = witness_bytes * 2;
        let mut chain = Blockchain::new(witness_params).unwrap();
        assert!(matches!(
            chain.build_block([3; 32], external_txs(3, || ScriptBuilder::new().nop())),
            Err(ChainError::LimitExceeded)
        ));

        let constrained = || {
            ScriptBuilder::new()
                .alloc(Some(Scalar::ONE))
                .drop_()
                .alloc(Some(Scalar::ONE))
                .drop_()
        };
        let single = external_tx(constrained(), 0);
        assert_eq!(
            single
                .tx
                .verify_with_metrics(single.limits)
                .unwrap()
                .1
                .multiplications,
            1
        );
        let mut multiplication_params = ChainParams::default();
        multiplication_params
            .limits
            .max_multiplications_per_transaction = 1;
        multiplication_params.limits.max_multiplications = 2;
        let mut chain = Blockchain::new(multiplication_params).unwrap();
        assert!(matches!(
            chain.build_block([4; 32], external_txs(3, constrained)),
            Err(ChainError::LimitExceeded)
        ));
    }

    #[test]
    fn observer_failure_rolls_back_and_does_not_change_commitments() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let block = chain
            .build_block([0x31; 32], external_txs(2, || ScriptBuilder::new().nop()))
            .unwrap();
        let before = (chain.tip(), chain.state_commitment());
        let mut seen = 0;
        let rejected = chain.connect_with_observer(&block, |record, log, error| {
            seen += 1;
            assert_eq!(record.kind, ExecutionKind::External);
            assert_eq!(record.txid, block.transactions[0].tx.txid);
            assert_eq!(log.effect_id(), block.transactions[0].tx.effect_id());
            assert!(error.is_none());
            Err(ChainError::InvalidEffectLog)
        });
        assert!(matches!(rejected, Err(ChainError::InvalidEffectLog)));
        assert_eq!(seen, 1);
        assert_eq!((chain.tip(), chain.state_commitment()), before);
        let mut observed = Vec::new();
        let applied = chain
            .connect_with_observer(&block, |record, _, _| {
                observed.push(record);
                Ok(())
            })
            .unwrap();
        assert_eq!(applied.records, observed);
        assert_eq!(chain.state_commitment(), block.header.state);
        let mut plain = Blockchain::new(ChainParams::default()).unwrap();
        assert_eq!(plain.connect(&block).unwrap().id, applied.id);
        assert_eq!(plain.state_commitment(), chain.state_commitment());
    }

    #[test]
    fn canonical_block_vector_and_bounded_decoders() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let block = chain.build_block([0x11; 32], Vec::new()).unwrap();
        let bytes = block.to_bytes().unwrap();
        let header_cell = block.header.to_cell().unwrap();
        assert_eq!(
            header_cell.payload().len(),
            167,
            "on genesis, bearing no time"
        );
        assert_eq!(header_cell.refs().len(), 1, "the state");
        assert_eq!(
            header_cell.refs()[0].id(),
            block.header.state.to_cell().unwrap().id()
        );
        assert_eq!(
            &header_cell.payload()[..12],
            &[1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(block.header.id(), block.header.named().id());
        assert_eq!(block.header.witness_root, empty_sequence_id());
        assert_eq!(block.header.effects_root, empty_sequence_id());
        assert_eq!(
            hex::encode(block.header.state.contracts.0),
            "4ef24bb0e331b2a6fb5de8c786cd2f1ee3853690086b1b7cccefd750ea22a538"
        );
        let decoded = Block::from_bytes_bounded(&bytes, ChainParams::default()).unwrap();
        assert_eq!(decoded.to_bytes().unwrap(), bytes);
        let envelope = decode_envelope(&bytes, bytes.len()).unwrap();
        let mut extra = envelope.cells().clone();
        extra
            .insert(Arc::new(Cell::new(vec![0xfe], vec![]).unwrap()))
            .unwrap();
        assert!(matches!(
            CellEnvelope::new(envelope.root(), extra),
            Err(CellError::InvalidFormat)
        ));
        let header_wire = block.header.to_bytes().unwrap();
        assert_eq!(
            BlockHeader::from_bytes_bounded(&header_wire, 1).unwrap(),
            block.header
        );
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(matches!(
            Block::from_bytes_bounded(&trailing, ChainParams::default()),
            Err(CellError::TrailingBytes)
        ));
        let mut wrong_version = block;
        wrong_version.header.version = 2;
        assert!(matches!(
            Block::from_bytes_bounded(&wrong_version.to_bytes().unwrap(), ChainParams::default()),
            Err(CellError::InvalidFormat)
        ));

        let tx = external_tx(ScriptBuilder::new().nop(), 0);
        let tx_bytes = tx.to_bytes().unwrap();
        let decoded = BlockTx::from_bytes_bounded(&tx_bytes, 1, BlockLimits::default()).unwrap();
        assert_eq!(decoded.to_bytes().unwrap(), tx_bytes);
        let limits = BlockLimits {
            max_transaction_gas: 99_999,
            ..BlockLimits::default()
        };
        assert!(matches!(
            BlockTx::from_bytes_bounded(&tx_bytes, 1, limits),
            Err(CellError::InvalidFormat)
        ));
    }

    const DEVNET_IDS: [ContractID; 3] = [[0x11; 32], [0x22; 32], [0x33; 32]];

    #[test]
    fn devnet_genesis_matches_a_hand_built_forest() {
        let (chain, _) = Blockchain::devnet_genesis(ChainParams::default(), &DEVNET_IDS)
            .expect("devnet genesis");

        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = Forest::new().work_forest();
        let mut sorted = DEVNET_IDS;
        sorted.sort();
        for id in &sorted {
            work.insert(&ContractLeaf(*id), &hasher);
        }
        let (expected, _) = work.normalize(&hasher);

        assert_eq!(
            chain.contract_forest().root(&hasher),
            expected.root(&hasher)
        );
        assert_eq!(chain.state_commitment().contracts, expected.root(&hasher));
        assert_eq!(chain.contract_forest().count(), DEVNET_IDS.len() as u64);
        assert_eq!(chain.height(), 0);
    }

    #[test]
    fn devnet_genesis_catchup_yields_committed_proofs() {
        let (chain, catchup) = Blockchain::devnet_genesis(ChainParams::default(), &DEVNET_IDS)
            .expect("devnet genesis");
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();

        for id in &DEVNET_IDS {
            let leaf = ContractLeaf(*id);
            let proof = catchup
                .update_proof(&leaf, Proof::Transient, &hasher)
                .expect("transient proof catches up");
            let Proof::Committed(path) = proof else {
                panic!("a seeded contract must become Committed");
            };
            chain
                .contract_forest()
                .verify(&leaf, &path, &hasher)
                .expect("committed proof verifies against the genesis forest");
        }
    }

    #[test]
    fn devnet_genesis_ignores_id_order() {
        let mut reversed = DEVNET_IDS;
        reversed.reverse();
        let (forward, _) = Blockchain::devnet_genesis(ChainParams::default(), &DEVNET_IDS)
            .expect("devnet genesis");
        let (backward, catchup) =
            Blockchain::devnet_genesis(ChainParams::default(), &reversed).expect("devnet genesis");

        // Utreexo leaf positions follow insertion order, so an unsorted seed
        // list would fork two devnet nodes at height 0.
        assert_eq!(forward.tip(), backward.tip());
        assert_eq!(forward.state_commitment(), backward.state_commitment());

        // The catchup from either ordering still resolves every id.
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        for id in &DEVNET_IDS {
            let leaf = ContractLeaf(*id);
            let Proof::Committed(path) = catchup
                .update_proof(&leaf, Proof::Transient, &hasher)
                .expect("transient proof catches up")
            else {
                panic!("a seeded contract must become Committed");
            };
            forward
                .contract_forest()
                .verify(&leaf, &path, &hasher)
                .expect("either ordering commits the same forest");
        }
    }

    #[test]
    fn devnet_genesis_rejects_duplicate_ids() {
        assert!(matches!(
            Blockchain::devnet_genesis(ChainParams::default(), &[[7; 32], [7; 32]]),
            Err(ChainError::DuplicateContract)
        ));
    }

    #[test]
    fn devnet_genesis_rejects_unsupported_version() {
        let params = ChainParams {
            version: 2,
            ..ChainParams::default()
        };
        assert!(matches!(
            Blockchain::new(params),
            Err(ChainError::UnsupportedVersion)
        ));
        // Duplicate ids would fail too; the version check must come first.
        assert!(matches!(
            Blockchain::devnet_genesis(params, &[[7; 32], [7; 32]]),
            Err(ChainError::UnsupportedVersion)
        ));
    }

    #[test]
    fn empty_devnet_genesis_matches_new() {
        let params = ChainParams::default();
        let plain = Blockchain::new(params).expect("new");
        let (seeded, _) = Blockchain::devnet_genesis(params, &[]).expect("devnet genesis");
        assert_eq!(plain.tip(), seeded.tip());
        assert_eq!(plain.state_commitment(), seeded.state_commitment());
    }

    #[test]
    fn block_tip_preserves_full_u64_height() {
        let mut header = Blockchain::new(ChainParams::default()).unwrap().header;
        for height in [0, u64::from(u32::MAX) + 1, u64::MAX] {
            header.height = height;
            let decoded = BlockHeader::from_bytes_bounded(&header.to_bytes().unwrap(), 1).unwrap();
            let tip = decoded.block_tip();
            assert_eq!(tip.hash, header.id());
            assert_eq!(tip.height.as_u64(), height);
            assert_eq!(u64::from(tip.height), height);
        }
    }

    #[test]
    fn core_block_header_round_trips_and_commits_both_heights() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let mut block = chain.build_block([0x11; 32], Vec::new()).unwrap();
        // The largest header: a core block and a time.
        block.header.time = Some(u64::MAX);
        let regular_id = block.header.id();
        let mut core_ids = BTreeSet::new();

        for (height, target_btc_height) in [(0, 0), (1, 0), (0, 1), (u32::MAX, u32::MAX)] {
            block.header.core_block = Some(CoreBlockHeader {
                height: CoreFlameHeight::from(height),
                target_btc_height,
            });
            let cell = block.header.to_cell().unwrap();
            assert_eq!(cell.payload().len(), 183);
            assert_eq!(cell.payload()[12], 1);
            assert_eq!(&cell.payload()[13..17], &height.to_le_bytes());
            assert_eq!(&cell.payload()[17..21], &target_btc_height.to_le_bytes());
            assert_eq!(cell.refs().len(), 1);
            assert_ne!(block.header.id(), regular_id);
            assert!(core_ids.insert(block.header.id()));

            let header_bytes = block.header.to_bytes().unwrap();
            assert_eq!(header_bytes.len(), 297);
            assert!(header_bytes.len() <= BlockHeader::MAX_ENCODED_SIZE);
            assert_eq!(
                BlockHeader::from_bytes_bounded(&header_bytes, 1).unwrap(),
                block.header,
            );
            let bytes = block.to_bytes().unwrap();
            let decoded = Block::from_bytes_bounded(&bytes, ChainParams::default()).unwrap();
            assert_eq!(decoded.header, block.header);
            assert_eq!(decoded.to_bytes().unwrap(), bytes);
        }
    }

    #[test]
    fn block_time_is_committed_and_never_before_the_parent() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        assert_eq!(chain.header.time, None, "genesis bears no time");
        let block = chain
            .build_block_at([0x11; 32], Slot::default(), Some(1_700_000_000), Vec::new())
            .unwrap();
        assert_eq!(block.header.time, Some(1_700_000_000));
        let mut later = block.header.clone();
        later.time = Some(1_700_000_001);
        assert_ne!(later.id(), block.header.id());
        let bytes = block.to_bytes().unwrap();
        let decoded = Block::from_bytes_bounded(&bytes, ChainParams::default()).unwrap();
        assert_eq!(decoded.header, block.header);
        chain.connect(&block).unwrap();

        assert!(matches!(
            chain.build_block_at([0x12; 32], Slot::default(), Some(1_699_999_999), Vec::new()),
            Err(ChainError::InvalidHeader)
        ));
        let same = chain
            .build_block_at([0x12; 32], Slot::default(), Some(1_700_000_000), Vec::new())
            .unwrap();
        assert_eq!(
            chain
                .build_block([0x12; 32], Vec::new())
                .unwrap()
                .header
                .time,
            Some(1_700_000_000),
            "without a time, a block keeps its parent's",
        );
        let mut early = same;
        early.header.time = Some(5);
        assert!(matches!(
            chain.connect(&early),
            Err(ChainError::InvalidHeader)
        ));
    }

    #[test]
    fn a_blank_block_bears_no_time_and_one_on_it_is_held_to_the_last_time_below() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        assert_eq!(chain.last_time(), None);
        let timed = chain
            .build_block_at([0x11; 32], Slot::default(), Some(1_700_000_000), Vec::new())
            .unwrap();
        chain.connect(&timed).unwrap();

        let blank = chain
            .build_block_at([0x12; 32], Slot::default(), None, Vec::new())
            .unwrap();
        assert_eq!(blank.header.time, None);
        let mut at_zero = blank.header.clone();
        at_zero.time = Some(0);
        assert_ne!(at_zero.id(), blank.header.id(), "no time is not time 0");
        let bytes = blank.to_bytes().unwrap();
        let decoded = Block::from_bytes_bounded(&bytes, ChainParams::default()).unwrap();
        assert_eq!(decoded.header, blank.header);
        assert_eq!(decoded.to_bytes().unwrap(), bytes);
        chain.connect(&blank).unwrap();
        assert_eq!(
            chain.last_time(),
            Some(1_700_000_000),
            "past the blank block"
        );

        assert!(matches!(
            chain.build_block_at([0x13; 32], Slot::default(), Some(1_699_999_999), Vec::new()),
            Err(ChainError::InvalidHeader)
        ));
        assert_eq!(
            chain
                .build_block([0x13; 32], Vec::new())
                .unwrap()
                .header
                .time,
            Some(1_700_000_000),
            "without a time, a block keeps the last one below"
        );
        let next = chain
            .build_block_at([0x13; 32], Slot::default(), Some(1_700_000_000), Vec::new())
            .unwrap();
        chain.connect(&next).unwrap();

        chain.disconnect_tip(next.header.id()).unwrap();
        chain.disconnect_tip(blank.header.id()).unwrap();
        chain.disconnect_tip(timed.header.id()).unwrap();
        assert_eq!(chain.last_time(), None, "rewound with the blocks");
    }

    #[test]
    fn the_id_is_what_bft_names_the_block_by_and_commits_to_the_rest() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let slot = Slot {
            session: 3,
            round: 4,
            minter: 5,
            last: false,
        };
        let header = chain
            .build_block_at([0x11; 32], slot, Some(7), Vec::new())
            .unwrap()
            .header;
        let named = Named {
            height: 1,
            slot,
            parent: chain.tip(),
            size: header.size,
            time: Some(7),
            contents: header.contents(),
        };
        assert_eq!(header.named(), named);
        assert_eq!(header.id(), named.id());

        let mut ids = BTreeSet::from([header.id()]);
        let changes: [fn(&mut BlockHeader); 12] = [
            |header| header.height += 1,
            |header| header.slot.session += 1,
            |header| header.slot.round += 1,
            |header| header.slot.minter += 1,
            |header| header.slot.last = true,
            |header| header.parent = BlockHash::new([9; 32]),
            |header| header.size += 1,
            |header| header.time = Some(8),
            |header| header.time = None,
            |header| header.core_block_hash = [9; 32],
            |header| header.witness_root = [9; 32],
            |header| header.state.available_storage_units += 1,
        ];
        for change in changes {
            let mut changed = header.clone();
            change(&mut changed);
            assert!(ids.insert(changed.id()), "{changed:?}");
        }
        let mut changed = header.clone();
        changed.version += 1;
        assert_ne!(changed.contents(), header.contents());
    }

    #[test]
    fn a_built_block_is_placed_in_its_slot_and_sized_by_its_encoding() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let slot = Slot {
            session: 1,
            round: 2,
            minter: 3,
            last: true,
        };
        let block = chain
            .build_block_at([0x11; 32], slot, Some(0), Vec::new())
            .unwrap();
        assert_eq!(block.header.slot, slot);
        assert_eq!(block.header.size as usize, block.to_bytes().unwrap().len());
        let decoded =
            Block::from_bytes_bounded(&block.to_bytes().unwrap(), ChainParams::default()).unwrap();
        assert_eq!(decoded.header, block.header);
        chain.connect(&block).unwrap();
        assert_eq!(chain.tip(), block.header.id());
    }

    #[test]
    fn the_header_of_an_encoded_block_is_read_alone() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let block = chain.build_block([0x11; 32], Vec::new()).unwrap();
        let bytes = block.to_bytes().unwrap();
        assert_eq!(Block::header_of(&bytes).unwrap(), block.header);
        assert!(Block::header_of(&bytes[..bytes.len() - 1]).is_err());
        assert!(Block::header_of(&[]).is_err());
    }

    #[test]
    fn block_header_rejects_invalid_or_truncated_core_metadata() {
        let header = Blockchain::new(ChainParams::default()).unwrap().header;
        let cell = header.to_cell().unwrap();
        assert_eq!(cell.payload()[12], 0);
        for tag in [2, u8::MAX] {
            let mut payload = cell.payload().to_vec();
            payload[12] = tag;
            let invalid = Cell::new(payload, vec![]).unwrap();
            assert_eq!(
                BlockHeader::from_cell(&invalid, &mut ()),
                Err(CellError::InvalidFormat),
            );
        }

        let mut payload = cell.payload()[..13].to_vec();
        payload[12] = 1;
        let truncated = Cell::new(payload, vec![]).unwrap();
        assert_eq!(
            BlockHeader::from_cell(&truncated, &mut ()),
            Err(CellError::InsufficientBytes),
        );
    }

    #[test]
    fn canonical_single_contract_root_vector() {
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = Forest::new().work_forest();
        work.insert(&ContractLeaf([0x42; 32]), &hasher);
        let (forest, _) = work.normalize(&hasher);
        assert_eq!(
            hex::encode(forest.root(&hasher).0),
            "5836e5e33bc7a3d77ed86cb4e23717d995cd4bb7d57f6d26f5c98cafae40a01a"
        );
    }

    #[test]
    fn block_tx_witness_commits_gas_proofs_and_execution_bag() {
        let mut tx = external_tx(ScriptBuilder::new().nop(), 0);
        let original = tx.witness_hash().unwrap();
        let bytes = tx.to_bytes().unwrap();
        let decoded = BlockTx::from_bytes_bounded(&bytes, 1, BlockLimits::default()).unwrap();
        assert_eq!(decoded.witness_hash().unwrap(), original);
        assert_eq!(decoded.to_bytes().unwrap(), bytes);
        tx.limits.gas -= 1;
        assert_ne!(tx.witness_hash().unwrap(), original);
        tx.limits.gas += 1;
        tx.proofs.push(Proof::Transient);
        assert_ne!(tx.witness_hash().unwrap(), original);
        tx.proofs.clear();
        let witness = Arc::new(Cell::new(vec![42], vec![]).unwrap());
        Arc::make_mut(&mut tx.tx.witnesses)
            .insert(witness.clone())
            .unwrap();
        assert!(matches!(tx.witness_hash(), Err(CellError::InvalidFormat)));
        let mut cells = CellIndex::new();
        cells.insert(witness).unwrap();
        tx.tx = external_tx(ScriptBuilder::new().with_cells(cells).nop(), 0).tx;
        assert_ne!(tx.witness_hash().unwrap(), original);
    }

    #[test]
    fn proof_transport_preserves_legacy_bytes_and_exact_consumption() {
        for proof in [
            Proof::Transient,
            Proof::Committed(merkle::Path {
                position: 2,
                neighbors: vec![Hash([1; 32]), Hash([2; 32])],
            }),
            Proof::Committed(merkle::Path {
                position: 0,
                neighbors: vec![Hash([7; 32]); 63],
            }),
        ] {
            let bytes = readerwriter::Encodable::encode_to_vec(&proof);
            let cell = proof_cell(&proof).unwrap();
            assert_eq!(cell.payload(), bytes);
            assert!(cell.refs().is_empty());
            let restored = decode_proof_cell(&cell, &mut ()).unwrap();
            assert_eq!(readerwriter::Encodable::encode_to_vec(&restored), bytes);
        }
        let mut trailing = CellBuilder::new();
        trailing.store_bytes(&[0, 1]).unwrap();
        assert!(matches!(
            decode_proof_cell(&trailing.build(), &mut ()),
            Err(CellError::TrailingBytes)
        ));
        let mut extra_ref = CellBuilder::new();
        extra_ref
            .store_bytes(&[0])
            .unwrap()
            .store_ref(CellRef::resident(Cell::new(vec![], vec![]).unwrap()))
            .unwrap();
        assert!(matches!(
            decode_proof_cell(&extra_ref.build(), &mut ()),
            Err(CellError::TrailingReferences)
        ));
        let oversized = proof_cell(&Proof::Committed(merkle::Path {
            position: 0,
            neighbors: vec![Hash([7; 32]); 64],
        }))
        .unwrap();
        assert!(matches!(
            decode_proof_cell(&oversized, &mut ()),
            Err(CellError::LimitExceeded)
        ));
        let pruned = proof_cell(&Proof::Transient).unwrap().prune(1).unwrap();
        assert!(matches!(
            decode_proof_cell(&pruned, &mut ()),
            Err(CellError::PrunedCell)
        ));
    }

    #[test]
    fn bounded_admission_rejects_shared_dag_expansion() {
        fn wire(cell: &Cell) -> Vec<u8> {
            CellEnvelope::new(
                cell.id(),
                CellIndex::collect(Arc::new(cell.clone())).unwrap(),
            )
            .unwrap()
            .encode()
        }
        let tx = external_tx(ScriptBuilder::new().nop(), 0);
        let proof = proof_cell(&Proof::Committed(merkle::Path {
            position: 0,
            neighbors: vec![Hash([7; 32]); 63],
        }))
        .unwrap();
        let mut root =
            CellRef::resident(Cell::new(vec![0, 0, 0], vec![CellRef::resident(proof)]).unwrap());
        // Four shared radix-4 levels encode keys 0..256 using only five
        // distinct Trie bodies. Expanding the repeated proof would allocate
        // over 500 KiB from an envelope smaller than 4 KiB.
        for level in 0..4 {
            let payload = if level == 3 {
                vec![15, 0, 12, 0, 0, 0]
            } else {
                vec![15, 0, 0]
            };
            root = CellRef::resident(Cell::new(payload, vec![root; 4]).unwrap());
        }
        let mut proofs = CellBuilder::new();
        proofs.store_u32(256).unwrap().store_ref(root).unwrap();
        let mut block_tx = CellBuilder::new();
        block_tx
            .store_u64(tx.limits.gas)
            .unwrap()
            .store_ref(CellRef::resident(tx.tx.to_cell().unwrap()))
            .unwrap()
            .store_ref(CellRef::resident(proofs.build()))
            .unwrap();
        let block_tx = block_tx.build();
        let bytes = wire(&block_tx);
        assert!(bytes.len() < 4_096);
        let limits = BlockLimits {
            max_witness_bytes: 16_384,
            ..BlockLimits::default()
        };
        assert!(matches!(
            BlockTx::from_bytes_bounded(&bytes, 1, limits),
            Err(CellError::ResourceExhausted)
        ));
        // The graph is otherwise canonical, not merely malformed. Builders
        // holding the expanded values must obey the same configured bound.
        let expanded = BlockTx::from_bytes_bounded(&bytes, 1, BlockLimits::default()).unwrap();
        assert_eq!(expanded.proofs.len(), 256);
        let params = ChainParams {
            limits,
            ..ChainParams::default()
        };
        let mut chain = Blockchain::new(params).unwrap();
        let previous_tip = chain.tip();
        assert!(matches!(
            chain.build_block([0; 32], vec![expanded]),
            Err(ChainError::Cells(CellError::ResourceExhausted))
        ));
        assert_eq!(chain.tip(), previous_tip);

        let header = Blockchain::new(ChainParams::default()).unwrap().header;
        let mut transactions = Trie::new(4).unwrap();
        transactions.insert(&[0; 4], block_tx, &mut ()).unwrap();
        let mut transaction_list = CellBuilder::new();
        transaction_list
            .store_u32(1)
            .unwrap()
            .store_ref(transactions.into_root().unwrap())
            .unwrap();
        let mut block = CellBuilder::new();
        block
            .store_ref(CellRef::resident(header.to_cell().unwrap()))
            .unwrap()
            .store_ref(CellRef::resident(transaction_list.build()))
            .unwrap();
        let bytes = wire(&block.build());
        assert!(matches!(
            Block::from_bytes_bounded(&bytes, params),
            Err(CellError::ResourceExhausted)
        ));
    }

    #[test]
    fn address_cannot_restore_frozen_actors_even_with_transaction_witnesses() {
        let mut params = ChainParams::default();
        params.storage.lease_duration_blocks = 1;
        let mut chain = Blockchain::new(params).unwrap();
        let actor = deploy_actor(
            &mut chain.actors,
            61,
            ScriptBuilder::new().nop().to_bytecode(),
        );
        let tree = flamevm::PredicateTree::scripts_only(
            vec![ScriptBuilder::new().drop_().drop_().to_bytecode()],
            [3; 32],
        )
        .unwrap();
        let opening = tree.opening_for(0).unwrap();
        let inputs = [70, 71].map(|anchor| {
            Contract::new(
                Predicate::tree(tree.clone()),
                Anchor([anchor; 32]),
                empty_state(),
            )
            .unwrap()
        });
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = chain.contracts.work_forest();
        for input in &inputs {
            work.insert(&ContractLeaf(input.id()), &hasher);
        }
        let (forest, catchup) = work.normalize(&hasher);
        chain.contracts = forest;
        let archive = chain.actor_storage(&actor).unwrap().cells;
        let expiry = chain.build_block([1; 32], vec![]).unwrap();
        chain.connect(&expiry).unwrap();
        let frozen = chain.actor_storage(&actor).unwrap().cells.id().unwrap();

        let send = |input: &Contract| {
            ScriptBuilder::new()
                .push_literal(flamevm::CellValue::contract(input.clone()).unwrap())
                .input()
                .push_point(*opening.internal_key.as_bytes())
                .push_cell(opening.root.clone())
                .push_int(20_000u64)
                .push_int(0u64)
                .open()
                .verify()
                .drop_()
                .push_int(0u64)
                .push_literal(
                    flamevm::CellValue::from_bytes(
                        refund_predicate().to_point().as_bytes().to_vec(),
                    )
                    .unwrap(),
                )
                .push_int(20_000u64)
                .push_literal(flamevm::CellValue::from(
                    ActorAddress::from(actor).to_cell().unwrap(),
                ))
                .send()
        };
        let mut first = external_tx(send(&inputs[0]), 0);
        let mut second = external_tx(send(&inputs[1]).with_cells(archive.as_ref().clone()), 1);
        first.proofs.push(
            catchup
                .update_proof(&ContractLeaf(inputs[0].id()), Proof::Transient, &hasher)
                .unwrap(),
        );
        second.proofs.push(
            catchup
                .update_proof(&ContractLeaf(inputs[1].id()), Proof::Transient, &hasher)
                .unwrap(),
        );
        let block = chain.build_block([2; 32], vec![first, second]).unwrap();
        // Decode through the shared transport graph, which must not turn the
        // second transaction's private availability set into a global witness pool.
        let decoded = Block::from_bytes_bounded(&block.to_bytes().unwrap(), params).unwrap();
        let applied = chain.connect(&decoded).unwrap();
        assert_eq!(
            applied
                .records
                .iter()
                .map(|record| record.kind)
                .collect::<Vec<_>>(),
            [
                ExecutionKind::External,
                ExecutionKind::InternalFailed,
                ExecutionKind::External,
                ExecutionKind::InternalFailed
            ]
        );
        assert_eq!(
            chain.actor_storage(&actor).unwrap().cells.id().unwrap(),
            frozen
        );
    }

    #[test]
    fn frozen_actor_restore_executes_and_replays_with_its_initiating_cell_graph() {
        let mut params = ChainParams::default();
        params.storage.lease_duration_blocks = 1;
        let mut chain = Blockchain::new(params).unwrap();
        let code = ScriptBuilder::new()
            .drop_()
            .load()
            .push_int(1_024u64)
            .addstorage()
            .verify()
            .merge()
            .verify()
            .save()
            .to_cell()
            .unwrap();
        let actor = ActorID::from(code.id());
        chain
            .actors
            .deploy(
                actor,
                code,
                Value::ClearToken(ClearToken::new(
                    Scalar::from(1_000_000_000_000u64),
                    FLAME_FLAVOR,
                )),
            )
            .unwrap();
        chain
            .actors
            .purchase_storage(&actor, 1_024, 0)
            .unwrap()
            .unwrap();
        let archive = chain.actor_storage(&actor).unwrap();
        let slot = archive.cells.get(&archive.root).unwrap();
        let image = read_cell(&mut archive.cells.as_ref().clone(), &slot.refs()[0]).unwrap();
        let proof = Cell::new(
            Vec::new(),
            image.refs().iter().map(CellRef::to_unloaded).collect(),
        )
        .unwrap();

        let tree = flamevm::PredicateTree::scripts_only(
            vec![ScriptBuilder::new().drop_().drop_().to_bytecode()],
            [0x81; 32],
        )
        .unwrap();
        let opening = tree.opening_for(0).unwrap();
        let input =
            Contract::new(Predicate::tree(tree), Anchor([0x82; 32]), empty_state()).unwrap();
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = chain.contracts.work_forest();
        work.insert(&ContractLeaf(input.id()), &hasher);
        let (forest, catchup) = work.normalize(&hasher);
        chain.contracts = forest;
        let expiry = chain.build_block([0x83; 32], vec![]).unwrap();
        chain.connect(&expiry).unwrap();
        assert!(chain.actor_info(&actor).unwrap().frozen);
        let frozen_root = chain.state_commitment();

        let address = ActorAddress::Restore {
            addr: actor,
            state: proof.into(),
        };
        let script = ScriptBuilder::new()
            .push_cell(flamevm::CellValue::contract(input.clone()).unwrap())
            .input()
            .push_point(*opening.internal_key.as_bytes())
            .push_cell(opening.root)
            .push_int(20_000u64)
            .push_int(0u64)
            .open()
            .verify()
            .drop_()
            .push_int(0u64)
            .push_literal(
                flamevm::CellValue::from_bytes(refund_predicate().to_point().as_bytes().to_vec())
                    .unwrap(),
            )
            .push_int(20_000u64)
            .push_cell(address.to_cell().unwrap())
            .send()
            .with_cells(archive.cells.as_ref().clone());
        let mut tx = external_tx(script, 0);
        tx.proofs.push(
            catchup
                .update_proof(&ContractLeaf(input.id()), Proof::Transient, &hasher)
                .unwrap(),
        );
        let block = chain.build_block([0x84; 32], vec![tx]).unwrap();
        let decoded = Block::from_bytes_bounded(&block.to_bytes().unwrap(), params).unwrap();
        let mut restoration_logged = false;
        let applied = chain.connect_with_observer(&decoded, |_, log, _| {
            restoration_logged |= log.iter().any(|entry| matches!(entry, TxEntry::ActorRestore { actor: id, .. } if id == &actor));
            Ok(())
        }).unwrap();
        assert!(restoration_logged);
        assert_eq!(
            applied.records.iter().map(|r| r.kind).collect::<Vec<_>>(),
            [ExecutionKind::External, ExecutionKind::Internal]
        );
        assert!(!chain.actor_info(&actor).unwrap().frozen);
        assert_eq!(chain.actor_info(&actor).unwrap().storage_capacity, 1_024);
        chain.disconnect_tip(applied.id).unwrap();
        assert_eq!(chain.state_commitment(), frozen_root);
        assert!(chain.actor_info(&actor).unwrap().frozen);
    }

    #[test]
    fn sequence_decoder_rejects_wrong_count_sparse_keys_and_extra_refs() {
        let mut trie = Trie::new(4).unwrap();
        trie.insert(&1u32.to_be_bytes(), 7u64.to_cell().unwrap(), &mut ())
            .unwrap();
        let mut sparse = CellBuilder::new();
        sparse
            .store_u32(1)
            .unwrap()
            .store_ref(trie.into_root().unwrap())
            .unwrap();
        assert!(matches!(
            decode_sequence(&sparse.build(), &mut (), 1, u64::from_cell),
            Err(CellError::InvalidFormat)
        ));
        let mut empty = CellBuilder::new();
        empty
            .store_u32(0)
            .unwrap()
            .store_ref(CellRef::resident(Cell::new(vec![1], vec![]).unwrap()))
            .unwrap();
        assert!(matches!(
            decode_sequence(&empty.build(), &mut (), 1, u64::from_cell),
            Err(CellError::TrailingReferences)
        ));
        assert!(matches!(
            decode_sequence(&2u32.to_cell().unwrap(), &mut (), 1, u64::from_cell),
            Err(CellError::LimitExceeded)
        ));
    }

    fn fail_and_bounce(store: &mut ActorStore, original: Message, height: u64) -> (VMError, TxLog) {
        let escrow = original.clone();
        let error = match original.execute_tx(store, &BlockContext { height }) {
            Ok(_) => panic!("delivery must fail"),
            Err(error) => error,
        };
        let log = Blockchain::bounce_log(escrow.clone()).expect("admitted payload must bounce");
        assert_bounce_matches(&log, &escrow);
        (error, log)
    }

    fn deploy_actor(store: &mut ActorStore, id: u8, code: Vec<u8>) -> ActorID {
        let actor = ActorID::from([id; 32]);
        store
            .deploy(
                actor.clone(),
                flamevm::code_cell(&code).unwrap(),
                empty_state(),
            )
            .expect("deploy test actor");
        store
            .purchase_storage(&actor, 1_024, 0)
            .expect("quote storage")
            .expect("storage available");
        actor
    }

    #[test]
    fn failed_delivery_matrix_returns_one_exact_bounce() {
        let payload = || Value::ClearToken(ClearToken::new(Scalar::from(7u64), FLAME_FLAVOR));

        let mut missing = ActorStore::new(StorageParams::default()).unwrap();
        let (error, _) = fail_and_bounce(
            &mut missing,
            message(ActorID::from([1; 32]), payload(), 1_000_000, 1),
            0,
        );
        assert!(matches!(error, VMError::ActorNotFound));

        let mut malformed = ActorStore::new(StorageParams::default()).unwrap();
        let actor = deploy_actor(&mut malformed, 2, vec![0xff]);
        let (error, _) =
            fail_and_bounce(&mut malformed, message(actor, payload(), 1_000_000, 2), 0);
        assert!(matches!(error, VMError::UnknownOpcode(0xff)));

        let mut failing = ActorStore::new(StorageParams::default()).unwrap();
        let actor = deploy_actor(
            &mut failing,
            3,
            ScriptBuilder::new().push_int(0u64).verify().to_bytecode(),
        );
        let (error, _) = fail_and_bounce(&mut failing, message(actor, payload(), 1_000_000, 3), 0);
        assert!(matches!(error, VMError::VerifyFailed));

        let mut dirty = ActorStore::new(StorageParams::default()).unwrap();
        let actor = deploy_actor(
            &mut dirty,
            4,
            ScriptBuilder::new().push_int(1u64).to_bytecode(),
        );
        let (error, _) = fail_and_bounce(&mut dirty, message(actor, payload(), 1_000_000, 4), 0);
        assert!(matches!(error, VMError::StackNotClean));

        let mut out_of_gas = ActorStore::new(StorageParams::default()).unwrap();
        let actor = deploy_actor(&mut out_of_gas, 5, ScriptBuilder::new().nop().to_bytecode());
        let (error, _) = fail_and_bounce(&mut out_of_gas, message(actor, payload(), 0, 5), 0);
        assert!(matches!(error, VMError::OutOfGas));

        let mut checked_out = ActorStore::new(StorageParams::default()).unwrap();
        let actor = deploy_actor(
            &mut checked_out,
            6,
            ScriptBuilder::new().nop().to_bytecode(),
        );
        checked_out.load_state(&actor).unwrap();
        let (error, _) =
            fail_and_bounce(&mut checked_out, message(actor, payload(), 1_000_000, 6), 0);
        assert!(matches!(error, VMError::ActorEmpty));

        let mut pending = ActorStore::new(StorageParams::default()).unwrap();
        let actor = deploy_actor(&mut pending, 7, ScriptBuilder::new().nop().to_bytecode());
        let expiry = StorageParams::default().lease_duration_blocks;
        pending.begin_block(expiry).unwrap();
        let (error, _) = fail_and_bounce(
            &mut pending,
            message(actor, payload(), 1_000_000, 7),
            expiry,
        );
        assert!(matches!(error, VMError::ActorPendingDestruction));
    }

    #[test]
    fn failed_constructor_rolls_back_actor_storage_and_effects() {
        let code = ScriptBuilder::new()
            .push_int(5u64)
            .push_literal(flamevm::CellValue::from_bytes(b"mint".to_vec()).unwrap())
            .issuepub()
            .retire()
            .push_int(1_024u64)
            .addstorage()
            .drop_()
            .merge()
            .drop_()
            .drop_()
            .push_int(0u64)
            .verify()
            .to_bytecode();
        let target = ActorAddress::Init {
            ctor: flamevm::code_cell(&code).unwrap().into(),
        };
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        let mut quote_store = store.clone();
        quote_store
            .deploy(
                target.to_actor_id(),
                flamevm::code_cell(&code).unwrap(),
                empty_state(),
            )
            .unwrap();
        let fee = quote_store
            .quote_storage(&target.to_actor_id(), 1_024, 0)
            .unwrap()
            .unwrap()
            .fee_sparks;
        let original = message(
            target.clone(),
            Value::ClearToken(ClearToken::new(fee, FLAME_FLAVOR)),
            10_000_000,
            8,
        );
        let pool = store.available_units();
        let actors = store.actor_root().unwrap();

        let (error, bounce) = fail_and_bounce(&mut store, original, 0);

        assert!(matches!(error, VMError::VerifyFailed));
        assert!(!store.exists(&target.to_actor_id()));
        assert_eq!(store.available_units(), pool);
        assert_eq!(store.actor_root().unwrap(), actors);
        store.assert_supply(0).unwrap();
        assert!(!bounce.iter().any(|entry| matches!(
            entry,
            TxEntry::IssuePub(..)
                | TxEntry::Retire(..)
                | TxEntry::ActorDeploy { .. }
                | TxEntry::StoragePurchase { .. }
                | TxEntry::ActorSave { .. }
        )));
    }

    #[test]
    fn actor_effect_replay_matches_direct_execution() {
        let mut state = Dict::new();
        state.insert(
            Scalar::ZERO,
            Value::Token(
                Token::cleartext(Scalar::from(11u64), FLAME_FLAVOR).expect("quantity is in range"),
            ),
        );
        let expected_state = Value::Dict(state);
        let replacement_code = ScriptBuilder::new().nop().to_bytecode();
        let constructor_code = ScriptBuilder::new()
            .push_int(1u64)
            .get()
            .roll_k(2)
            .push_int(0u64)
            .get()
            .roll_k(2)
            .drop_()
            .roll_k(1)
            .drop_()
            .roll_k(2)
            .drop_()
            .roll_k(1)
            .push_int(1_024u64)
            .addstorage()
            .drop_()
            .merge()
            .drop_()
            .drop_()
            .push_literal(flamevm::CellValue::from_bytes(replacement_code.clone()).unwrap())
            .setcode()
            .load()
            .drop_()
            .save()
            .to_bytecode();
        let target = ActorAddress::Init {
            ctor: flamevm::code_cell(&constructor_code).unwrap().into(),
        };
        let actor = ActorID::from(target.to_hash());
        let baseline = ActorStore::new(StorageParams::default()).unwrap();
        let mut quote_store = baseline.clone();
        quote_store
            .deploy(
                target.to_actor_id(),
                flamevm::code_cell(&constructor_code).unwrap(),
                empty_state(),
            )
            .unwrap();
        let fee = quote_store
            .quote_storage(&target.to_actor_id(), 1_024, 0)
            .unwrap()
            .unwrap()
            .fee_sparks;
        let delivery = message(
            target,
            Value::Dict(Dict::from_values(vec![
                expected_state.clone(),
                Value::ClearToken(ClearToken::new(fee, FLAME_FLAVOR)),
            ])),
            10_000_000,
            70,
        );

        let mut executed = baseline.clone();
        let log = delivery
            .execute_tx(&mut executed, &BlockContext { height: 0 })
            .expect("constructor execution succeeds")
            .into_log();
        assert!(matches!(
            log.entries().get(2),
            Some(TxEntry::ActorDeploy { actor: deployed, code })
                if deployed == &actor && !code.payload().is_empty()
        ));
        assert!(
            log.iter()
                .any(|entry| matches!(entry, TxEntry::StoragePurchase { .. }))
        );
        assert!(
            log.iter()
                .any(|entry| matches!(entry, TxEntry::SetCode { .. }))
        );
        assert!(
            log.iter()
                .any(|entry| matches!(entry, TxEntry::ActorSave { .. }))
        );
        let expected_commitment = (executed.actor_root().unwrap(), executed.available_units());

        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        chain.actors = baseline;
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = chain.contracts.work_forest();
        let mut sends = VecDeque::new();
        let mut seen_outputs = BTreeSet::new();
        chain
            .apply_log(
                &mut work,
                &hasher,
                ExecutionKind::Internal,
                log,
                &[],
                &mut sends,
                &mut seen_outputs,
                0,
            )
            .expect("committed effects replay");

        assert_eq!(
            (
                chain.actors.actor_root().unwrap(),
                chain.actors.available_units()
            ),
            expected_commitment
        );
        assert!(sends.is_empty());
        assert_eq!(work.normalize(&hasher).0.count(), 0);
        chain.actors.assert_supply(0).unwrap();
        assert_eq!(
            chain.actors.load_code(&actor).unwrap().id(),
            flamevm::code_cell(&replacement_code).unwrap().id()
        );
        let replayed_state = chain.actors.load_state(&actor).unwrap();
        assert_eq!(state_root(&replayed_state), state_root(&expected_state));
    }

    #[test]
    fn invalid_effect_shape_rolls_back_every_lane() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let actor_root = chain.actors.actor_root().unwrap();
        let pool = chain.actors.available_units();
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = chain.contracts.work_forest();
        let mut sends = VecDeque::new();
        let mut seen_outputs = BTreeSet::new();
        let code = ScriptBuilder::new().nop().to_bytecode();
        let actor = ActorID::from(flamevm::code_cell(&code).unwrap().id());
        let invalid = TxLog::from(vec![
            TxEntry::Header(TxHeader {
                version: 1,
                locktime: 0,
            }),
            TxEntry::Receive([1; 32]),
            TxEntry::Receive([3; 32]),
            TxEntry::ActorDeploy {
                actor,
                code: flamevm::code_cell(&code).unwrap(),
            },
        ]);

        assert!(matches!(
            chain.apply_log(
                &mut work,
                &hasher,
                ExecutionKind::Internal,
                invalid,
                &[],
                &mut sends,
                &mut seen_outputs,
                0,
            ),
            Err(ChainError::InvalidEffectLog)
        ));
        assert_eq!(chain.actors.actor_root().unwrap(), actor_root);
        assert_eq!(chain.actors.available_units(), pool);
        assert_eq!(work.normalize(&hasher).0.count(), 0);
        assert!(sends.is_empty());
        assert!(seen_outputs.is_empty());

        let code = ScriptBuilder::new().nop().to_bytecode();
        let actor = ActorID::from(flamevm::code_cell(&code).unwrap().id());
        let underfunded = TxLog::from(vec![
            TxEntry::Header(TxHeader {
                version: 1,
                locktime: 0,
            }),
            TxEntry::Receive([2; 32]),
            TxEntry::ActorDeploy {
                actor,
                code: flamevm::code_cell(&code).unwrap(),
            },
        ]);
        let mut work = chain.contracts.work_forest();
        assert!(matches!(
            chain.apply_log(
                &mut work,
                &hasher,
                ExecutionKind::Internal,
                underfunded,
                &[],
                &mut sends,
                &mut seen_outputs,
                0,
            ),
            Err(ChainError::Vm(VMError::StorageCapacityExceeded))
        ));
        assert_eq!(chain.actors.actor_root().unwrap(), actor_root);
        assert_eq!(chain.actors.available_units(), pool);
        assert_eq!(work.normalize(&hasher).0.count(), 0);
    }

    #[test]
    fn nested_call_effects_replay_in_order() {
        let mut baseline = ActorStore::new(StorageParams::default()).unwrap();
        let child_code = ScriptBuilder::new()
            .drop_()
            .load()
            .drop_()
            .push_int(2u64)
            .save()
            .to_bytecode();
        let child = deploy_actor(&mut baseline, 81, child_code);
        let parent_code = ScriptBuilder::new()
            .drop_()
            .load()
            .drop_()
            .push_int(1u64)
            .save()
            .push_int(0u64)
            .push_int(100_000u64)
            .push_literal(flamevm::CellValue::from(
                ActorAddress::from(child).to_cell().unwrap(),
            ))
            .call()
            .drop_()
            .drop_()
            .to_bytecode();
        let parent = deploy_actor(&mut baseline, 80, parent_code);
        let delivery = message(parent.clone(), Value::Scalar(Scalar::ZERO), 1_000_000, 80);

        let mut executed = baseline.clone();
        let log = delivery
            .execute_tx(&mut executed, &BlockContext { height: 0 })
            .expect("nested call succeeds")
            .into_log();
        let saves: Vec<_> = log
            .iter()
            .filter_map(|entry| match entry {
                TxEntry::ActorSave { actor, .. } => Some(actor.to_hash()),
                _ => None,
            })
            .collect();
        assert_eq!(saves, vec![parent.to_hash(), child.to_hash()]);
        let expected = (executed.actor_root().unwrap(), executed.available_units());

        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        chain.actors = baseline;
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = chain.contracts.work_forest();
        chain
            .apply_log(
                &mut work,
                &hasher,
                ExecutionKind::Internal,
                log,
                &[],
                &mut VecDeque::new(),
                &mut BTreeSet::new(),
                0,
            )
            .expect("nested effects replay");
        assert_eq!(
            (
                chain.actors.actor_root().unwrap(),
                chain.actors.available_units()
            ),
            expected
        );
        assert_eq!(
            state_root(&chain.actors.load_state(&parent).unwrap()),
            state_root(&Value::Scalar(Scalar::ONE))
        );
        assert_eq!(
            state_root(&chain.actors.load_state(&child).unwrap()),
            state_root(&Value::Scalar(Scalar::from(2u64)))
        );
    }

    #[test]
    fn onchain_query_effects_replay_without_saving_target() {
        let mut baseline = ActorStore::new(StorageParams::default()).unwrap();
        let target = deploy_actor(
            &mut baseline,
            84,
            ScriptBuilder::new()
                .drop_()
                .load()
                .push_int(0u64)
                .get_dup()
                .verify()
                .roll_k(1)
                .save()
                .return_()
                .to_bytecode(),
        );
        let target_state = Value::Dict(Dict::from_values(vec![
            Value::Scalar(Scalar::from(42u64)),
            Value::ClearToken(ClearToken::new(Scalar::from(7u64), FLAME_FLAVOR)),
        ]));
        baseline.load_state(&target).unwrap();
        baseline.save_state(&target, target_state.clone()).unwrap();
        let target_root = baseline.actor_info(&target, 0).unwrap().root;
        let reader = deploy_actor(
            &mut baseline,
            85,
            ScriptBuilder::new()
                .drop_()
                .push_int(0u64)
                .push_int(100_000u64)
                .push_literal(ActorAddress::from(target.clone()).to_cell().unwrap().into())
                .query()
                .verify()
                .load()
                .drop_()
                .save()
                .to_bytecode(),
        );

        let mut executed = baseline.clone();
        let log = message(reader.clone(), Value::Scalar(Scalar::ZERO), 1_000_000, 85)
            .execute_tx(&mut executed, &BlockContext { height: 0 })
            .expect("internal actor reads target and saves the result")
            .into_log();
        let saves: Vec<_> = log
            .iter()
            .filter_map(|entry| match entry {
                TxEntry::ActorSave { actor, .. } => Some(actor.to_hash()),
                _ => None,
            })
            .collect();
        assert_eq!(saves, vec![reader.to_hash()]);
        assert_eq!(executed.actor_info(&target, 0).unwrap().root, target_root);
        let expected = (executed.actor_root().unwrap(), executed.available_units());

        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        chain.actors = baseline;
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = chain.contracts.work_forest();
        chain
            .apply_log(
                &mut work,
                &hasher,
                ExecutionKind::Internal,
                log,
                &[],
                &mut VecDeque::new(),
                &mut BTreeSet::new(),
                0,
            )
            .expect("query-derived write replays with no target save");
        assert_eq!(
            (
                chain.actors.actor_root().unwrap(),
                chain.actors.available_units()
            ),
            expected
        );
        assert_eq!(
            chain.actors.actor_info(&target, 0).unwrap().root,
            target_root
        );
        assert_eq!(
            state_root(&chain.actors.load_state(&reader).unwrap()),
            state_root(&Value::Scalar(Scalar::from(42u64)))
        );
        assert_eq!(
            state_root(&chain.actors.load_state(&target).unwrap()),
            state_root(&target_state)
        );
    }

    #[test]
    fn explicit_actor_destruction_replays() {
        let mut baseline = ActorStore::new(StorageParams::default()).unwrap();
        let actor = deploy_actor(
            &mut baseline,
            82,
            ScriptBuilder::new().drop_().load().drop_().to_bytecode(),
        );
        let delivery = message(actor.clone(), Value::Scalar(Scalar::ZERO), 1_000_000, 82);

        let mut executed = baseline.clone();
        let log = delivery
            .execute_tx(&mut executed, &BlockContext { height: 0 })
            .expect("dismantling actor succeeds")
            .into_log();
        assert!(matches!(
            log.entries().last(),
            Some(TxEntry::ActorDestroy { actor: destroyed }) if destroyed == &actor
        ));
        let expected = (executed.actor_root().unwrap(), executed.available_units());

        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        chain.actors = baseline;
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = chain.contracts.work_forest();
        chain
            .apply_log(
                &mut work,
                &hasher,
                ExecutionKind::Internal,
                log,
                &[],
                &mut VecDeque::new(),
                &mut BTreeSet::new(),
                0,
            )
            .expect("destruction effects replay");

        assert_eq!(
            (
                chain.actors.actor_root().unwrap(),
                chain.actors.available_units()
            ),
            expected
        );
        assert!(!chain.actors.exists(&actor));
        chain.actors.assert_supply(0).unwrap();
    }

    #[test]
    fn output_and_send_effects_move_into_chain_lanes() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = chain.contracts.work_forest();
        let output = Contract::new(
            refund_predicate(),
            Anchor([91; 32]),
            Value::Scalar(Scalar::ONE),
        )
        .unwrap();
        let output_id = output.id();
        let outbound = message(
            ActorID::from([92; 32]),
            Value::Scalar(Scalar::ZERO),
            1_000,
            92,
        );
        let outbound_id = *outbound.id().as_bytes();
        let log = TxLog::from(vec![
            TxEntry::Header(TxHeader {
                version: 1,
                locktime: 0,
            }),
            TxEntry::Receive([90; 32]),
            TxEntry::Output(output),
            TxEntry::Send(outbound),
        ]);
        let mut sends = VecDeque::new();
        let mut seen_outputs = BTreeSet::new();

        chain
            .apply_log(
                &mut work,
                &hasher,
                ExecutionKind::Internal,
                log,
                &[],
                &mut sends,
                &mut seen_outputs,
                0,
            )
            .unwrap();

        assert_eq!(work.normalize(&hasher).0.count(), 1);
        assert_eq!(seen_outputs, BTreeSet::from([output_id]));
        assert_eq!(sends.len(), 1);
        assert_eq!(*sends.front().unwrap().id().as_bytes(), outbound_id);
    }

    #[test]
    fn portable_bearers_are_delivered_or_recovered_without_duplication() {
        let mut dict = Dict::new();
        dict.insert(
            Scalar::ZERO,
            Value::Token(
                Token::cleartext(Scalar::from(11u64), FLAME_FLAVOR).expect("quantity is in range"),
            ),
        );
        let values = vec![
            Value::ClearToken(ClearToken::new(Scalar::from(7u64), FLAME_FLAVOR)),
            Value::Token(
                Token::cleartext(Scalar::from(9u64), FLAME_FLAVOR).expect("quantity is in range"),
            ),
            Value::Dict(dict),
        ];

        for (index, value) in values.into_iter().enumerate() {
            let mut delivered = ActorStore::new(StorageParams::default()).unwrap();
            let actor = deploy_actor(
                &mut delivered,
                20 + index as u8,
                ScriptBuilder::new().load().drop_().save().to_bytecode(),
            );
            let result = message(actor.clone(), value.clone(), 1_000_000, 20 + index as u8)
                .execute_tx(&mut delivered, &BlockContext { height: 0 })
                .expect("delivery succeeds");
            assert!(
                result
                    .log()
                    .iter()
                    .any(|entry| matches!(entry, TxEntry::ActorSave { .. }))
            );
            assert!(
                !result
                    .log()
                    .iter()
                    .any(|entry| matches!(entry, TxEntry::Output(_)))
            );
            let stored = delivered.load_state(&actor).unwrap();
            assert_eq!(state_root(&stored), state_root(&value));

            let mut recovered = ActorStore::new(StorageParams::default()).unwrap();
            let original = message(
                ActorID::from([40 + index as u8; 32]),
                value,
                1_000_000,
                40 + index as u8,
            );
            let (_, bounce) = fail_and_bounce(&mut recovered, original, 0);
            assert_eq!(
                bounce
                    .iter()
                    .filter(|entry| matches!(entry, TxEntry::Output(_)))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn native_and_wire_decoded_message_records_execute_identically() {
        let mut baseline = ActorStore::new(StorageParams::default()).unwrap();
        let actor = deploy_actor(
            &mut baseline,
            49,
            ScriptBuilder::new()
                .push_int(4u64)
                .get()
                .roll_k(1)
                .drop_()
                .roll_k(1)
                .drop_()
                .load()
                .drop_()
                .save()
                .to_bytecode(),
        );
        let mut record = Dict::new();
        record.insert(Scalar::from(4u64), Value::Scalar(Scalar::from(9u64)));
        let native = message(actor, Value::Dict(record), 1_000_000, 49);
        let decoded = Message::from_cell(&native.to_cell().unwrap(), &mut ()).unwrap();
        assert_eq!(native.id(), decoded.id());

        let mut native_store = baseline.clone();
        let native_result = native
            .execute_tx(&mut native_store, &BlockContext { height: 0 })
            .unwrap();
        let mut decoded_store = baseline;
        let decoded_result = decoded
            .execute_tx(&mut decoded_store, &BlockContext { height: 0 })
            .unwrap();
        assert_eq!(native_result.metrics(), decoded_result.metrics());
        assert_eq!(
            native_result.log().effect_id(),
            decoded_result.log().effect_id()
        );
        assert_eq!(
            native_store.actor_root().unwrap(),
            decoded_store.actor_root().unwrap()
        );
    }

    #[test]
    fn bounce_collisions_reject_atomically() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let hasher = utreexo::utreexo_hasher::<ContractLeaf>();
        let mut work = chain.contracts.work_forest();
        let mut sends = VecDeque::new();
        let mut seen_outputs = BTreeSet::new();
        let original = message(
            ActorID::from([50; 32]),
            Value::Scalar(Scalar::ZERO),
            1_000,
            50,
        );
        let bounce = Blockchain::bounce_log(original).unwrap();
        let bounce_id = bounce
            .iter()
            .find_map(|entry| match entry {
                TxEntry::Output(contract) => Some(contract.id()),
                _ => None,
            })
            .unwrap();
        seen_outputs.insert(bounce_id);
        assert!(matches!(
            chain.apply_log(
                &mut work,
                &hasher,
                ExecutionKind::InternalFailed,
                bounce,
                &[],
                &mut sends,
                &mut seen_outputs,
                0,
            ),
            Err(ChainError::DuplicateContract)
        ));
        assert_eq!(work.normalize(&hasher).0.count(), 0);
    }

    #[test]
    fn expiry_freezes_tokens_without_retirement_and_disconnect_restores_bodies() {
        let actor = ActorID::from([9; 32]);
        let state = Value::ClearToken(ClearToken::new(Scalar::from(7u64), FLAME_FLAVOR));
        let mut params = ChainParams::default();
        params.storage.lease_duration_blocks = 1;
        let mut chain = Blockchain::new(params).unwrap();
        chain
            .actors
            .deploy(
                actor.clone(),
                ScriptBuilder::new().nop().to_cell().unwrap(),
                state.clone(),
            )
            .unwrap();
        chain
            .actors
            .purchase_storage(&actor, 1_024, 0)
            .unwrap()
            .unwrap();
        let before = chain.actor_storage(&actor).unwrap();
        let before_root = chain.actors.actor_root().unwrap();
        let block = chain.build_block([10; 32], Vec::new()).unwrap();
        let applied = chain.connect(&block).unwrap();
        assert!(applied.records.is_empty());
        assert!(chain.actors.exists(&actor));
        assert!(chain.actors.load_state(&actor).is_err());
        let frozen = chain.actor_storage(&actor).unwrap();
        assert_ne!(before.cells.id().unwrap(), frozen.cells.id().unwrap());
        assert_eq!(chain.actors.actor_usage(&actor).unwrap(), 0);
        chain.actors.assert_supply(1).unwrap();

        chain.actors.push_checkpoint();
        let mut witnesses = before.cells.as_ref().clone();
        let slot = before.cells.get(&before.root).unwrap();
        chain
            .actors
            .restore_with_cells(&actor, &slot.refs()[0], &mut witnesses)
            .unwrap();
        let restored = chain
            .actors
            .load_state_with_cells(&actor, &mut witnesses)
            .unwrap();
        assert_eq!(state_root(&restored), state_root(&state));
        chain.actors.pop_checkpoint_rollback();
        assert_eq!(
            chain.actor_storage(&actor).unwrap().cells.id().unwrap(),
            frozen.cells.id().unwrap()
        );

        chain.disconnect_tip(applied.id).unwrap();
        assert_eq!(chain.actors.actor_root().unwrap(), before_root);
        assert_eq!(
            chain.actor_storage(&actor).unwrap().cells.id().unwrap(),
            before.cells.id().unwrap()
        );
    }

    #[test]
    fn empty_blocks_disconnect_and_failed_reorg_is_atomic() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let genesis = chain.tip();
        let initial_pool = chain.state_commitment().available_storage_units;

        let block1 = chain.build_block([1; 32], vec![]).unwrap();
        let applied1 = chain.connect(&block1).unwrap();
        let ancestor = applied1.id;
        assert_eq!(chain.height(), 1);
        assert_eq!(
            chain.state_commitment().available_storage_units,
            initial_pool + StorageParams::default().issued_units_per_block
        );

        let block2a = chain.build_block([2; 32], vec![]).unwrap();
        let tip2a = chain.connect(&block2a).unwrap().id;
        let mut block3a = chain.build_block([3; 32], vec![]).unwrap();
        block3a.header.state.available_storage_units += 1;

        chain.disconnect_tip(tip2a).unwrap();
        assert_eq!(chain.tip(), ancestor);
        let block2b = chain.build_block([4; 32], vec![]).unwrap();
        let tip2b = chain.connect(&block2b).unwrap().id;
        assert_ne!(tip2a, tip2b);

        let before = (chain.tip(), chain.height(), chain.state_commitment());
        let error = match chain.reorganize(ancestor, [&block2a, &block3a]) {
            Ok(_) => panic!("invalid replacement unexpectedly connected"),
            Err(error) => error,
        };
        assert!(matches!(error, ChainError::CommitmentMismatch));
        assert_eq!(
            (chain.tip(), chain.height(), chain.state_commitment()),
            before
        );

        let outcome = chain.reorganize(ancestor, [&block2a]).unwrap();
        assert_eq!(outcome.detached, vec![tip2b]);
        assert_eq!(chain.tip(), tip2a);
        chain.disconnect_tip(tip2a).unwrap();
        chain.disconnect_tip(ancestor).unwrap();
        assert_eq!(chain.tip(), genesis);
        assert_eq!(
            chain.state_commitment().available_storage_units,
            initial_pool
        );
    }

    #[test]
    fn forgotten_undo_bounds_how_far_the_chain_rewinds() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let mut tips = Vec::new();
        for core in 1..=5u8 {
            let block = chain.build_block([core; 32], vec![]).unwrap();
            tips.push(chain.connect(&block).unwrap().id);
        }

        chain.forget_undo_below(2);
        assert_eq!(chain.undo.len(), 2);
        // Again, and after one more block: only the newly deep one goes.
        chain.forget_undo_below(2);
        let block = chain.build_block([6; 32], vec![]).unwrap();
        tips.push(chain.connect(&block).unwrap().id);
        chain.forget_undo_below(2);
        assert_eq!(chain.undo.len(), 2);

        chain.disconnect_tip(tips[5]).unwrap();
        chain.disconnect_tip(tips[4]).unwrap();
        assert!(matches!(
            chain.disconnect_tip(tips[3]),
            Err(ChainError::UndoUnavailable)
        ));
        assert_eq!(chain.tip(), tips[3]);
    }

    #[test]
    fn the_state_commits_to_every_block_below_it() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let hasher = utreexo::utreexo_hasher::<BlockLeaf>();
        assert_eq!(chain.block_forest().count(), 0);
        assert_eq!(chain.header().state.blocks, Forest::new().root(&hasher));

        let mut below = vec![(chain.tip(), Proof::Transient)];
        for core in 1..=5u8 {
            let block = chain.build_block([core; 32], vec![]).unwrap();
            let applied = chain.connect(&block).unwrap();
            for (id, proof) in &mut below {
                let stale = std::mem::replace(proof, Proof::Transient);
                *proof = applied
                    .history
                    .update_proof(&BlockLeaf(*id), stale, &hasher)
                    .unwrap();
            }
            assert_eq!(chain.block_forest().count(), u64::from(core));
            assert_eq!(
                chain.header().state.blocks,
                chain.block_forest().root(&hasher)
            );
            for (id, proof) in &below {
                chain
                    .block_forest()
                    .verify(&BlockLeaf(*id), proof.as_path().unwrap(), &hasher)
                    .unwrap();
            }
            assert!(
                chain
                    .block_forest()
                    .verify(
                        &BlockLeaf(applied.id),
                        below[0].1.as_path().unwrap(),
                        &hasher
                    )
                    .is_err()
            );
            below.push((applied.id, Proof::Transient));
        }
    }

    #[test]
    fn a_block_must_commit_to_the_blocks_below_it() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let block = chain.build_block([1; 32], vec![]).unwrap();
        chain.connect(&block).unwrap();
        let mut block = chain.build_block([2; 32], vec![]).unwrap();
        let decoded =
            BlockHeader::from_bytes_bounded(&block.header.to_bytes().unwrap(), 1).unwrap();
        assert_eq!(decoded.state.blocks, block.header.state.blocks);
        let id = block.header.id();
        block.header.state.blocks = Hash([0; 32]);
        assert_ne!(block.header.id(), id);
        assert!(matches!(
            chain.connect(&block),
            Err(ChainError::CommitmentMismatch)
        ));
    }

    #[test]
    fn a_disconnected_block_leaves_the_blocks_below_as_they_were() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let block = chain.build_block([1; 32], vec![]).unwrap();
        chain.connect(&block).unwrap();
        let hasher = utreexo::utreexo_hasher::<BlockLeaf>();
        let before = chain.block_forest().root(&hasher);
        let block = chain.build_block([2; 32], vec![]).unwrap();
        let tip = chain.connect(&block).unwrap().id;
        chain.disconnect_tip(tip).unwrap();
        assert_eq!(chain.block_forest().root(&hasher), before);
        assert_eq!(
            chain.build_block([2; 32], vec![]).unwrap().header,
            block.header
        );
    }

    /// A chain at height 3 over two contracts, with an actor frozen at its lease's end and one live, and a lease
    /// running out at height 5.
    fn snapshotted() -> (ChainParams, Blockchain, [ActorID; 2]) {
        let mut params = ChainParams::default();
        params.storage.lease_duration_blocks = 3;
        let ids = [ContractID::from([1; 32]), ContractID::from([2; 32])];
        let (mut chain, _) = Blockchain::devnet_genesis(params, &ids).unwrap();
        let actors = [ActorID::from([9; 32]), ActorID::from([8; 32])];
        let state = Value::ClearToken(ClearToken::new(Scalar::from(7u64), FLAME_FLAVOR));
        let code = ScriptBuilder::new().nop().to_cell().unwrap();
        chain
            .actors
            .deploy(actors[0], code.clone(), state.clone())
            .unwrap();
        chain
            .actors
            .purchase_storage(&actors[0], 1_024, 0)
            .unwrap()
            .unwrap();
        for core in 1..=3u8 {
            if core == 3 {
                chain
                    .actors
                    .deploy(actors[1], code.clone(), state.clone())
                    .unwrap();
                chain
                    .actors
                    .purchase_storage(&actors[1], 1_024, 2)
                    .unwrap()
                    .unwrap();
            }
            let block = chain.build_block([core; 32], vec![]).unwrap();
            chain.connect(&block).unwrap();
        }
        assert!(chain.actors.is_frozen(&actors[0]).unwrap());
        assert!(!chain.actors.is_frozen(&actors[1]).unwrap());
        (params, chain, actors)
    }

    #[test]
    fn a_snapshot_rebuilds_the_state_its_header_commits_to() {
        let (params, mut chain, actors) = snapshotted();
        let bytes = chain.snapshot().unwrap();
        let mut restored =
            Blockchain::from_snapshot(params, chain.header().clone(), &bytes).unwrap();
        assert_eq!(restored.tip(), chain.tip());
        assert_eq!(restored.height(), 3);
        assert_eq!(
            restored.actors.actor_root().unwrap(),
            chain.actors.actor_root().unwrap()
        );
        for actor in &actors {
            assert_eq!(
                restored.actor_storage(actor).unwrap().cells.id().unwrap(),
                chain.actor_storage(actor).unwrap().cells.id().unwrap()
            );
            assert_eq!(
                restored.actor_usage(actor).unwrap(),
                chain.actor_usage(actor).unwrap()
            );
        }
        restored.actors.assert_supply(3).unwrap();
        assert_eq!(restored.snapshot().unwrap(), bytes);
        assert_eq!(
            state_root(&restored.actors.load_state(&actors[1]).unwrap()),
            state_root(&chain.actors.load_state(&actors[1]).unwrap())
        );
    }

    #[test]
    fn a_chain_from_a_snapshot_goes_on_as_the_chain_it_was_taken_of() {
        let (params, mut chain, actors) = snapshotted();
        let bytes = chain.snapshot().unwrap();
        let mut restored =
            Blockchain::from_snapshot(params, chain.header().clone(), &bytes).unwrap();
        for core in 4..=6u8 {
            let block = chain.build_block([core; 32], vec![]).unwrap();
            assert_eq!(
                restored.build_block([core; 32], vec![]).unwrap().header,
                block.header
            );
            chain.connect(&block).unwrap();
            restored.connect(&block).unwrap();
        }
        assert!(restored.actors.is_frozen(&actors[1]).unwrap());
        assert_eq!(restored.tip(), chain.tip());
    }

    #[test]
    fn a_snapshot_its_header_does_not_commit_to_is_refused() {
        let (params, chain, _) = snapshotted();
        let bytes = chain.snapshot().unwrap();
        let mut header = chain.header().clone();
        header.state.actors = empty_sequence_id();
        assert!(matches!(
            Blockchain::from_snapshot(params, header, &bytes),
            Err(ChainError::CommitmentMismatch)
        ));
        let mut header = chain.header().clone();
        header.state.contracts = Hash([0; 32]);
        assert!(matches!(
            Blockchain::from_snapshot(params, header, &bytes),
            Err(ChainError::CommitmentMismatch)
        ));
        let mut header = chain.header().clone();
        header.state.blocks = Hash([0; 32]);
        assert!(matches!(
            Blockchain::from_snapshot(params, header, &bytes),
            Err(ChainError::CommitmentMismatch)
        ));
        let mut header = chain.header().clone();
        header.state.available_storage_units += 1;
        assert!(Blockchain::from_snapshot(params, header, &bytes).is_err());
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(Blockchain::from_snapshot(params, chain.header().clone(), &longer).is_err());
        assert!(
            Blockchain::from_snapshot(params, chain.header().clone(), &bytes[..bytes.len() - 1])
                .is_err()
        );
    }

    /// Takes `chain`'s checkpoint, writes it to `base` and tells `chain` it is written.
    fn checkpointed(chain: &mut Blockchain, base: &Arc<MemoryBase>) -> Checkpoint {
        let checkpoint = chain.take_checkpoint().unwrap();
        base.write(&checkpoint);
        chain.checkpointed(Arc::clone(base) as Arc<dyn ActorBase>);
        checkpoint
    }

    /// The ids of the actors `checkpoint` writes or deletes.
    fn ids(checkpoint: &Checkpoint) -> BTreeSet<[u8; 32]> {
        checkpoint.actors.iter().map(|(id, _)| *id).collect()
    }

    /// The rows `base` holds, one an actor.
    fn rows(base: &MemoryBase) -> BTreeMap<[u8; 32], Vec<u8>> {
        base.tables.lock().unwrap().actors.clone()
    }

    /// The rows a checkpoint of all of `chain` would hold.
    fn every_row(chain: &Blockchain) -> BTreeMap<[u8; 32], Vec<u8>> {
        chain
            .actors
            .snapshot()
            .unwrap()
            .into_iter()
            .map(|(id, envelope)| (id, envelope.encode()))
            .collect()
    }

    #[test]
    fn a_checkpoint_carries_the_actors_changed_since_the_last_one() {
        let (params, minted, actors) = snapshotted();
        let mut chain =
            Blockchain::from_snapshot(params, minted.header().clone(), &minted.snapshot().unwrap())
                .unwrap();
        let base = Arc::new(MemoryBase::default());

        let both = BTreeSet::from([actors[0].to_hash(), actors[1].to_hash()]);
        assert_eq!(
            ids(&chain.take_checkpoint().unwrap()),
            both,
            "a chain from a snapshot has written none of its actors anywhere"
        );
        assert_eq!(
            ids(&checkpointed(&mut chain, &base)),
            both,
            "nor has it until told the checkpoint is written"
        );
        assert_eq!(rows(&base), every_row(&chain));
        assert!(
            ids(&checkpointed(&mut chain, &base)).is_empty(),
            "nothing changed since"
        );

        // Blocks it only connects: building one rolls back what it executed, which marks it all again.
        let mut builder = chain.clone();
        for core in 4..=6u8 {
            let block = builder.build_block([core; 32], vec![]).unwrap();
            builder.connect(&block).unwrap();
            chain.connect(&block).unwrap();
        }
        let checkpoint = checkpointed(&mut chain, &base);
        assert_eq!(
            ids(&checkpoint),
            BTreeSet::from([actors[1].to_hash()]),
            "only the actor whose lease ran out at 5"
        );
        assert!(
            checkpoint.expiries.contains(&(5, Vec::new()))
                && checkpoint
                    .expiries
                    .iter()
                    .all(|(_, bucket)| bucket.is_empty()),
            "no lease left ending at 5"
        );
        assert_eq!(rows(&base), every_row(&chain));
        let mut rebuilt = Blockchain::from_checkpoint(
            params,
            chain.header().clone(),
            &checkpoint.head,
            Arc::clone(&base) as Arc<dyn ActorBase>,
        )
        .unwrap();
        assert_eq!(rebuilt.snapshot().unwrap(), chain.snapshot().unwrap());
        assert!(
            rebuilt.take_checkpoint().unwrap().actors.is_empty(),
            "a chain from a checkpoint has its actors written there"
        );

        // A block taken back is a change like one connected.
        chain.disconnect_tip(chain.tip()).unwrap();
        chain.disconnect_tip(chain.tip()).unwrap();
        let checkpoint = checkpointed(&mut chain, &base);
        assert_eq!(ids(&checkpoint), BTreeSet::from([actors[1].to_hash()]));
        assert_eq!(rows(&base), every_row(&chain));
        let rebuilt = Blockchain::from_checkpoint(
            params,
            chain.header().clone(),
            &checkpoint.head,
            Arc::clone(&base) as Arc<dyn ActorBase>,
        )
        .unwrap();
        assert_eq!(rebuilt.snapshot().unwrap(), chain.snapshot().unwrap());

        // An actor gone leaves no row.
        chain.actors.replay_destroy(&actors[0]).unwrap();
        let checkpoint = checkpointed(&mut chain, &base);
        assert_eq!(
            checkpoint.actors,
            [(actors[0].to_hash(), None)],
            "frozen with no lease left, it is gone whole"
        );
        assert_eq!(rows(&base), every_row(&chain));
    }

    #[test]
    fn a_chain_on_its_checkpoint_reads_only_the_actors_it_needs() {
        let (params, minted, actors) = snapshotted();
        let mut chain =
            Blockchain::from_snapshot(params, minted.header().clone(), &minted.snapshot().unwrap())
                .unwrap();
        let base = Arc::new(MemoryBase::default());
        let checkpoint = checkpointed(&mut chain, &base);
        let at_three = chain.snapshot().unwrap();
        base.take_read();
        base.tables.lock().unwrap().scanned = 0;

        let mut opened = Blockchain::from_checkpoint(
            params,
            chain.header().clone(),
            &checkpoint.head,
            Arc::clone(&base) as Arc<dyn ActorBase>,
        )
        .unwrap();
        assert!(base.take_read().is_empty(), "opening reads no actor");

        // `minted` holds every actor in memory: what the chain on its base must do as well.
        let mut kept = minted;
        for core in 4..=6u8 {
            let block = kept.build_block([core; 32], vec![]).unwrap();
            assert_eq!(
                opened.build_block([core; 32], vec![]).unwrap().header,
                block.header
            );
            kept.connect(&block).unwrap();
            opened.connect(&block).unwrap();
        }
        assert_eq!(
            base.take_read().into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from([actors[1].to_hash()]),
            "only the actor whose lease ran out at 5"
        );
        assert_eq!(base.tables.lock().unwrap().scanned, 0);
        assert_eq!(opened.snapshot().unwrap(), kept.snapshot().unwrap());

        // A clone ahead of a checkpoint goes on once the base has moved to it.
        let mut ahead = opened.clone();
        let block = kept.build_block([7; 32], vec![]).unwrap();
        ahead.connect(&block).unwrap();
        kept.connect(&block).unwrap();
        checkpointed(&mut opened, &base);
        let block = kept.build_block([8; 32], vec![]).unwrap();
        ahead.connect(&block).unwrap();
        kept.connect(&block).unwrap();
        assert_eq!(ahead.snapshot().unwrap(), kept.snapshot().unwrap());

        // A chain the base moved past reads what it no longer has.
        assert!(matches!(chain.snapshot(), Err(ChainError::Base(_))));

        // Blocks taken back below the checkpoint.
        for _ in 0..3 {
            opened.disconnect_tip(opened.tip()).unwrap();
        }
        let mut below =
            Blockchain::from_snapshot(params, chain.header().clone(), &at_three).unwrap();
        assert_eq!(opened.snapshot().unwrap(), below.snapshot().unwrap());
        assert_eq!(
            opened.actors.actor_root().unwrap(),
            below.actors.actor_root().unwrap()
        );
    }

    #[test]
    fn an_actor_its_base_lost_or_changed_is_refused_when_read() {
        let (params, minted, actors) = snapshotted();
        let mut chain =
            Blockchain::from_snapshot(params, minted.header().clone(), &minted.snapshot().unwrap())
                .unwrap();
        let base = Arc::new(MemoryBase::default());
        let checkpoint = checkpointed(&mut chain, &base);
        let header = chain.header().clone();
        let tables = base.tables.lock().unwrap().clone();
        let mut kept = minted;
        let blocks: Vec<_> = (4..=5u8)
            .map(|core| {
                let block = kept.build_block([core; 32], vec![]).unwrap();
                kept.connect(&block).unwrap();
                block
            })
            .collect();
        let open = |tables: Tables| {
            Blockchain::from_checkpoint(
                params,
                header.clone(),
                &checkpoint.head,
                Arc::new(MemoryBase {
                    tables: std::sync::Mutex::new(tables),
                }) as Arc<dyn ActorBase>,
            )
        };

        let mut whole = open(tables.clone()).unwrap();
        for block in &blocks {
            whole.connect(block).unwrap();
        }

        let mut lost = tables.clone();
        lost.actors.remove(&actors[1].to_hash());
        let mut swapped = tables.clone();
        let other = swapped.actors[&actors[0].to_hash()].clone();
        swapped.actors.insert(actors[1].to_hash(), other);
        for (what, tables) in [("lost", lost), ("swapped", swapped)] {
            let mut opened = open(tables).unwrap();
            opened.connect(&blocks[0]).unwrap();
            assert!(
                matches!(opened.connect(&blocks[1]), Err(ChainError::Base(_))),
                "{what}: its lease running out at 5 reads it"
            );
            assert!(opened.snapshot().is_err(), "{what}");
        }

        let mut extra = tables.clone();
        extra
            .actors
            .insert([3; 32], tables.actors[&actors[0].to_hash()].clone());
        assert!(
            open(extra).unwrap().snapshot().is_err(),
            "an actor the trie does not have"
        );
        let mut rootless = tables.clone();
        rootless.cells.remove(&header.state.actors);
        assert!(open(rootless).is_err(), "no root to start from");
        let mut longer = checkpoint.head.clone();
        longer.push(0);
        assert!(
            Blockchain::from_checkpoint(
                params,
                header.clone(),
                &longer,
                Arc::clone(&base) as Arc<dyn ActorBase>
            )
            .is_err()
        );
    }

    #[test]
    fn a_snapshot_at_a_blank_block_keeps_the_last_time_below_it() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let timed = chain
            .build_block_at([0x11; 32], Slot::default(), Some(1_700_000_000), Vec::new())
            .unwrap();
        chain.connect(&timed).unwrap();
        let blank = chain
            .build_block_at([0x12; 32], Slot::default(), None, Vec::new())
            .unwrap();
        chain.connect(&blank).unwrap();

        let bytes = chain.snapshot().unwrap();
        let mut restored =
            Blockchain::from_snapshot(ChainParams::default(), blank.header.clone(), &bytes)
                .unwrap();
        assert_eq!(restored.last_time(), Some(1_700_000_000));
        assert!(matches!(
            restored.build_block_at([0x13; 32], Slot::default(), Some(5), Vec::new()),
            Err(ChainError::InvalidHeader)
        ));

        // A timed block is the last time at or below itself: a snapshot that says otherwise is refused.
        let mut at_timed = Blockchain::new(ChainParams::default()).unwrap();
        at_timed.connect(&timed).unwrap();
        let mut forged = at_timed.snapshot().unwrap();
        forged[1] ^= 1;
        assert!(
            Blockchain::from_snapshot(ChainParams::default(), timed.header.clone(), &forged)
                .is_err()
        );
    }

    /// Fetches `restoring` whole from `parts`, at most `most` ids asked for a time; how many rounds it took.
    fn fetch(
        restoring: &mut crate::parts::Restoring,
        parts: &crate::parts::StateParts,
        most: usize,
    ) -> usize {
        let mut rounds = 0;
        while !restoring.is_whole() {
            let wanted = restoring.wanted(most);
            assert!(
                !wanted.cells.is_empty() || !wanted.actors.is_empty(),
                "something wanted"
            );
            for id in &wanted.cells {
                restoring
                    .add_cell(&parts.cell(id).expect("served"))
                    .unwrap();
            }
            for id in &wanted.actors {
                restoring
                    .add_actor(*id, parts.actor(id).expect("served"))
                    .unwrap();
            }
            rounds += 1;
        }
        rounds
    }

    #[test]
    fn a_state_fetched_in_parts_rebuilds_its_snapshot() {
        let (params, chain, _) = snapshotted();
        let parts = chain.state_parts().unwrap();
        let mut restoring =
            crate::parts::Restoring::new(params, chain.header().clone(), parts.head()).unwrap();
        let rounds = fetch(&mut restoring, &parts, 1);
        assert!(
            rounds > 4,
            "cells top-down, then actors one by one: {rounds}"
        );
        assert_eq!(restoring.finish().unwrap(), chain.snapshot().unwrap());
    }

    #[test]
    fn a_state_with_no_actors_is_whole_with_its_root_cell() {
        let chain = Blockchain::new(ChainParams::default()).unwrap();
        let parts = chain.state_parts().unwrap();
        let mut restoring = crate::parts::Restoring::new(
            ChainParams::default(),
            chain.header().clone(),
            parts.head(),
        )
        .unwrap();
        assert_eq!(fetch(&mut restoring, &parts, 64), 1);
        assert_eq!(restoring.finish().unwrap(), chain.snapshot().unwrap());
    }

    #[test]
    fn a_head_its_header_does_not_commit_to_is_refused() {
        let (params, chain, _) = snapshotted();
        let parts = chain.state_parts().unwrap();
        let mut header = chain.header().clone();
        header.state.contracts = Hash([0; 32]);
        assert!(crate::parts::Restoring::new(params, header, parts.head()).is_err());
        let mut header = chain.header().clone();
        header.state.blocks = Hash([0; 32]);
        assert!(crate::parts::Restoring::new(params, header, parts.head()).is_err());
        let mut longer = parts.head().to_vec();
        longer.push(0);
        assert!(crate::parts::Restoring::new(params, chain.header().clone(), &longer).is_err());
        let mut timed = Blockchain::new(ChainParams::default()).unwrap();
        let block = timed
            .build_block_at([0x11; 32], Slot::default(), Some(1_700_000_000), Vec::new())
            .unwrap();
        timed.connect(&block).unwrap();
        let mut header = block.header.clone();
        header.time = Some(1_700_000_001);
        assert!(
            crate::parts::Restoring::new(
                ChainParams::default(),
                header,
                timed.state_parts().unwrap().head()
            )
            .is_err(),
            "another last time"
        );
    }

    #[test]
    fn a_part_not_referenced_yet_is_refused() {
        let (params, chain, actors) = snapshotted();
        let parts = chain.state_parts().unwrap();
        let fresh =
            || crate::parts::Restoring::new(params, chain.header().clone(), parts.head()).unwrap();
        let mut restoring = fresh();
        let root = restoring.wanted(64).cells;
        assert_eq!(root, [chain.header().state.actors]);
        let record = parts.cell(&root[0]).unwrap();
        restoring.add_cell(&record).unwrap();
        restoring.add_cell(&record).unwrap();
        assert_eq!(
            restoring.wanted(64).cells.len(),
            1,
            "the same cell twice changes nothing"
        );

        let mut restoring = fresh();
        restoring.add_cell(&record).unwrap();
        let below = restoring.wanted(64).cells;
        restoring.add_cell(&parts.cell(&below[0]).unwrap()).unwrap();
        let deeper = restoring.wanted(64).cells;
        let mut fresh_one = fresh();
        fresh_one.add_cell(&record).unwrap();
        assert!(
            fresh_one
                .add_cell(&parts.cell(&deeper[0]).unwrap())
                .is_err(),
            "a cell below one not taken yet"
        );

        let mut restoring = fresh();
        assert!(
            restoring
                .add_actor(actors[0].0, parts.actor(&actors[0].0).unwrap())
                .is_err(),
            "an actor before its entry"
        );
    }

    #[test]
    fn an_actor_its_entry_does_not_commit_to_is_refused() {
        let (params, chain, actors) = snapshotted();
        let parts = chain.state_parts().unwrap();
        let mut restoring =
            crate::parts::Restoring::new(params, chain.header().clone(), parts.head()).unwrap();
        while !restoring.wanted(64).cells.is_empty() {
            for id in restoring.wanted(64).cells {
                restoring.add_cell(&parts.cell(&id).unwrap()).unwrap();
            }
        }
        let [a, b] = actors.map(|actor| actor.0);
        assert!(restoring.add_actor(a, parts.actor(&b).unwrap()).is_err());
        restoring.add_actor(a, parts.actor(&a).unwrap()).unwrap();
        restoring.add_actor(a, parts.actor(&a).unwrap()).unwrap();
        assert!(!restoring.is_whole());
        restoring.add_actor(b, parts.actor(&b).unwrap()).unwrap();
        assert!(restoring.is_whole());
    }

    #[test]
    fn a_chain_from_a_snapshot_cannot_rewind_below_it() {
        let (params, chain, _) = snapshotted();
        let bytes = chain.snapshot().unwrap();
        let mut restored =
            Blockchain::from_snapshot(params, chain.header().clone(), &bytes).unwrap();
        assert!(matches!(
            restored.disconnect_tip(chain.tip()),
            Err(ChainError::UndoUnavailable)
        ));
    }
}
