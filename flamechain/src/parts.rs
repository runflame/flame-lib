//! A snapshot's state in parts, to be fetched a part at a time and each part checked as it comes, against what the
//! block header already commits to.
//!
//! - **The head**: the last time, the contract accumulator and that of the blocks below, as [`Blockchain::snapshot`]
//!   begins. Checked whole against the header's accumulator roots and time.
//! - **The cells of the actor trie**, top-down: the actor-root cell the header names, then the trie's nodes, then its
//!   entries. A cell is taken only if one taken before referenced it, its commitment included. An entry's reference
//!   is an actor's root, fetched with the actor and not as a cell.
//! - **The actors**: each one's envelope, taken only if its root and cell index are those its entry names.
//!
//! Whole, the parts give back [`Blockchain::snapshot`]'s bytes, checked once more by [`Blockchain::from_snapshot`].

use std::collections::BTreeMap;
use std::sync::Arc;

use cells::{
    Cell, CellCommitment, CellEnvelope, CellError, CellID, CellIndex, CellSlice, Trie, read_cell,
};
use readerwriter::{Decodable, Reader};

use crate::utreexo::{self, Forest};
use crate::{BlockHeader, BlockLeaf, Blockchain, ChainError, ChainParams, ContractLeaf};

/// An actor's id, as the trie keys it.
pub type ActorKey = [u8; 32];

/// A snapshot's state as its server keeps it, to hand out a part at a time.
#[derive(Debug, Clone)]
pub struct StateParts {
    head: Vec<u8>,
    cells: CellIndex,
    actors: BTreeMap<ActorKey, Vec<u8>>,
}

impl StateParts {
    /// The parts of a state of head `head`, actor-root cell `root`, and actors' envelopes `actors`, encoded.
    pub(crate) fn new(
        head: Vec<u8>,
        root: Cell,
        actors: BTreeMap<ActorKey, Vec<u8>>,
    ) -> Result<Self, CellError> {
        Ok(Self {
            head,
            cells: CellIndex::collect(Arc::new(root))?,
            actors,
        })
    }

    /// The head: the last time, the contract accumulator and that of the blocks below.
    #[must_use]
    pub fn head(&self) -> &[u8] {
        &self.head
    }

    /// The cell of the actor trie of id `id`, as [`Cell::encode_record`] encodes it.
    #[must_use]
    pub fn cell(&self, id: &CellID) -> Option<Vec<u8>> {
        self.cells.get(id).map(|cell| cell.encode_record())
    }

    /// The envelope of actor `id`, encoded.
    #[must_use]
    pub fn actor(&self, id: &ActorKey) -> Option<&[u8]> {
        self.actors.get(id).map(Vec::as_slice)
    }
}

/// What a state being fetched asks for next.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wanted {
    /// Cells of the actor trie, by id.
    pub cells: Vec<CellID>,
    /// Actors' envelopes, by actor.
    pub actors: Vec<ActorKey>,
}

/// What a wanted cell is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The actor-root cell: the count of actors and a reference to the trie, if any.
    Root,
    /// A trie node: a leaf, its one reference an entry; or a branch, its references nodes.
    Node,
    /// An entry: an actor's cell-index id and a reference to its root.
    Entry,
}

/// A state being fetched in parts, at the block of a trusted header.
#[derive(Debug)]
pub struct Restoring {
    params: ChainParams,
    header: BlockHeader,
    head: Vec<u8>,
    /// Cells wanted, by id: what each is, and the commitment the reference to it bears (none for the root, which the
    /// header names by id alone).
    wanted: BTreeMap<CellID, (Kind, Option<CellCommitment>)>,
    cells: CellIndex,
    /// The trie's root reference and the count of actors, once the root cell is taken.
    root: Option<(Option<cells::CellRef>, u64)>,
    /// Each actor's root and cell-index ids, once every cell is taken.
    entries: BTreeMap<ActorKey, (CellID, CellID)>,
    actors: BTreeMap<ActorKey, Vec<u8>>,
}

impl Restoring {
    /// Fetching the state after the block of `header`, under `params`, from its head `head`.
    ///
    /// # Errors
    ///
    /// If the head does not decode, or is not the one the header commits to.
    pub fn new(params: ChainParams, header: BlockHeader, head: &[u8]) -> Result<Self, ChainError> {
        let (last_time, contracts, blocks) = Reader::read_all(&mut { head }, |reader| {
            let last_time = match reader.read_u8()? {
                0 => None,
                1 => Some(reader.read_u64()?),
                _ => return Err(readerwriter::ReadError::InvalidFormat),
            };
            Ok((last_time, Forest::decode(reader)?, Forest::decode(reader)?))
        })
        .map_err(|_| CellError::InvalidFormat)?;
        if (header.time.is_some() && last_time != header.time)
            || contracts.root(&utreexo::utreexo_hasher::<ContractLeaf>()) != header.state.contracts
            || blocks.root(&utreexo::utreexo_hasher::<BlockLeaf>()) != header.state.blocks
        {
            return Err(ChainError::CommitmentMismatch);
        }
        let wanted = BTreeMap::from([(header.state.actors, (Kind::Root, None))]);
        Ok(Self {
            params,
            header,
            head: head.to_vec(),
            wanted,
            cells: CellIndex::new(),
            root: None,
            entries: BTreeMap::new(),
            actors: BTreeMap::new(),
        })
    }

    /// The header of the block whose state it fetches.
    #[must_use]
    pub const fn header(&self) -> &BlockHeader {
        &self.header
    }

    /// What it asks for next, at most `most` ids: cells while any is wanted, then the actors it lacks.
    #[must_use]
    pub fn wanted(&self, most: usize) -> Wanted {
        if !self.wanted.is_empty() {
            return Wanted {
                cells: self.wanted.keys().take(most).copied().collect(),
                actors: Vec::new(),
            };
        }
        Wanted {
            cells: Vec::new(),
            actors: self
                .entries
                .keys()
                .filter(|id| !self.actors.contains_key(*id))
                .take(most)
                .copied()
                .collect(),
        }
    }

    /// Whether it has every part.
    #[must_use]
    pub fn is_whole(&self) -> bool {
        self.root.is_some() && self.wanted.is_empty() && self.actors.len() == self.entries.len()
    }

    /// Takes a cell of the actor trie, `record` as [`Cell::encode_record`] encodes it.
    ///
    /// # Errors
    ///
    /// If it does not decode, was not referenced by a cell taken before, or is not of the shape its place needs. A cell
    /// it has already is no error, and changes nothing.
    pub fn add_cell(&mut self, record: &[u8]) -> Result<(), ChainError> {
        let cell = Cell::decode_record_exact(record)?;
        if cell.is_pruned() {
            return Err(CellError::PrunedCell.into());
        }
        if self.cells.contains(&cell.id()) {
            return Ok(());
        }
        let Some(&(kind, ref commitment)) = self.wanted.get(&cell.id()) else {
            return Err(ChainError::CommitmentMismatch);
        };
        if commitment
            .as_ref()
            .is_some_and(|commitment| commitment != cell.commitment())
        {
            return Err(ChainError::CommitmentMismatch);
        }
        let mut below = Vec::new();
        match kind {
            Kind::Root => {
                let mut slice = CellSlice::new(&cell);
                let count = slice.load_u64()?;
                let trie = (count > 0).then(|| slice.load_ref()).transpose()?;
                slice.finish()?;
                below.extend(trie.iter().map(|reference| (reference.clone(), Kind::Node)));
                self.root = Some((trie, count));
            }
            Kind::Node => {
                let leaf = cell.payload().first() == Some(&0);
                if leaf && cell.refs().len() != 1 {
                    return Err(CellError::MalformedTrie.into());
                }
                let next = if leaf { Kind::Entry } else { Kind::Node };
                below.extend(
                    cell.refs()
                        .iter()
                        .map(|reference| (reference.clone(), next)),
                );
            }
            Kind::Entry => {
                if cell.payload().len() != 32 || cell.refs().len() != 1 {
                    return Err(CellError::InvalidFormat.into());
                }
            }
        }
        let count = self.root.as_ref().map_or(0, |&(_, count)| count);
        let most = count.saturating_mul(4).saturating_add(8);
        if (self.cells.len() + self.wanted.len() + below.len()) as u64 > most {
            return Err(ChainError::LimitExceeded);
        }
        self.wanted.remove(&cell.id());
        self.cells.insert(Arc::new(cell))?;
        for (reference, kind) in below {
            if !self.cells.contains(&reference.id()) {
                self.wanted
                    .insert(reference.id(), (kind, Some(reference.commitment().clone())));
            }
        }
        if self.wanted.is_empty() {
            self.read_entries()?;
        }
        Ok(())
    }

    /// Reads each actor's root and cell-index ids off the whole trie.
    fn read_entries(&mut self) -> Result<(), ChainError> {
        let (trie, count) = self.root.clone().expect("the root is taken first");
        let Some(trie) = trie else {
            return Ok(());
        };
        let count = usize::try_from(count).map_err(|_| ChainError::LimitExceeded)?;
        let entries = Trie::from_cell(trie, 32)?.entries_exact(count, &mut self.cells)?;
        for (key, entry) in entries {
            let entry = read_cell(&mut self.cells, &entry)?;
            let key: ActorKey = key.try_into().map_err(|_| CellError::InvalidFormat)?;
            let index: CellID = entry
                .payload()
                .try_into()
                .map_err(|_| CellError::InvalidFormat)?;
            self.entries.insert(key, (entry.refs()[0].id(), index));
        }
        Ok(())
    }

    /// Takes actor `id`'s envelope, `bytes` encoded.
    ///
    /// # Errors
    ///
    /// If the trie has no entry for it yet, or the envelope does not decode or is not the one the entry names. An actor
    /// it has already is no error, and changes nothing.
    pub fn add_actor(&mut self, id: ActorKey, bytes: &[u8]) -> Result<(), ChainError> {
        let Some(&(root, index)) = self.entries.get(&id) else {
            return Err(ChainError::CommitmentMismatch);
        };
        if self.actors.contains_key(&id) {
            return Ok(());
        }
        // Four gas per byte, as for a contract's envelope.
        let mut gas = (bytes.len() as u64).saturating_mul(1024);
        let envelope = CellEnvelope::decode(bytes, bytes.len(), &mut gas)?;
        if envelope.root() != root || envelope.cells().id()? != index {
            return Err(ChainError::CommitmentMismatch);
        }
        self.actors.insert(id, bytes.to_vec());
        Ok(())
    }

    /// The state's [`Blockchain::snapshot`] bytes, checked by [`Blockchain::from_snapshot`].
    ///
    /// # Errors
    ///
    /// If it is not whole, or the state is not the one the header commits to.
    pub fn finish(self) -> Result<Vec<u8>, ChainError> {
        if !self.is_whole() {
            return Err(ChainError::CommitmentMismatch);
        }
        let mut bytes = self.head;
        let count = u32::try_from(self.actors.len()).map_err(|_| ChainError::LimitExceeded)?;
        bytes.extend_from_slice(&count.to_le_bytes());
        for (id, envelope) in &self.actors {
            let length = u32::try_from(envelope.len()).map_err(|_| ChainError::LimitExceeded)?;
            bytes.extend_from_slice(id);
            bytes.extend_from_slice(&length.to_le_bytes());
            bytes.extend_from_slice(envelope);
        }
        Blockchain::from_snapshot(self.params, self.header, &bytes)?;
        Ok(bytes)
    }
}
