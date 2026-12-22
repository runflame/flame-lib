//! Actor storage leases and the concrete FlameVM actor registry.

mod accounting;

use accounting::RetainedCells;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use cells::{
    Cell, CellBuilder, CellDecode, CellEncode, CellEnvelope, CellError, CellID, CellIndex,
    CellReader, CellRef, CellResolver, CellSlice, MAX_CELL_LEVEL, Trie, project_cell, read_cell,
};

use crate::base::{ActorBase, BaseError, ExpiryBucket};

use flamevm::{ActorID, ActorRegistry, Scalar, StoragePurchase, VMError, Value, empty_state};
#[cfg(test)]
use flamevm::{code_root, state_root};

/// Number of sparks in one Flame.
pub const SPARKS_PER_FLAME: u64 = 100_000_000;
/// Initial storage market parameters. They are immutable consensus inputs to a
/// [`crate::Blockchain`]; changing them requires a versioned activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StorageParams {
    pub unit_bytes: u64,
    pub initial_pool_units: u64,
    pub lease_duration_blocks: u64,
    pub issued_units_per_block: u64,
    pub minimum_lease_units: u64,
    pub minimum_remaining_units: u64,
    pub lease_record_bytes: u64,
    pub initial_price_sparks_per_unit: u64,
}

impl Default for StorageParams {
    fn default() -> Self {
        Self {
            unit_bytes: 1_024,
            initial_pool_units: 128 * 1_024 * 1_024 / 1_024,
            lease_duration_blocks: 52_500,
            issued_units_per_block: 8,
            minimum_lease_units: 1,
            minimum_remaining_units: 1,
            lease_record_bytes: 16,
            initial_price_sparks_per_unit: 10 * SPARKS_PER_FLAME,
        }
    }
}

impl StorageParams {
    pub fn validate(self) -> Result<Self, StorageError> {
        if self.unit_bytes == 0
            || self.initial_pool_units <= self.minimum_remaining_units
            || self.lease_duration_blocks == 0
            || self.minimum_lease_units == 0
            || self.minimum_remaining_units == 0
            || self.initial_price_sparks_per_unit == 0
        {
            return Err(StorageError::InvalidParameters);
        }
        self.price_product()?;
        Ok(self)
    }

    pub fn price_product(self) -> Result<u128, StorageError> {
        u128::from(self.initial_pool_units)
            .checked_mul(u128::from(self.initial_price_sparks_per_unit))
            .ok_or(StorageError::ArithmeticOverflow)
    }
}

#[derive(thiserror::Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageError {
    #[error("invalid storage parameters")]
    InvalidParameters,
    #[error("storage arithmetic overflow")]
    ArithmeticOverflow,
    #[error("storage supply invariant failed")]
    SupplyInvariant,
    #[error("storage expiry index does not match actor leases")]
    ExpiryIndexInvariant,
}

/// One coalesced actor lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lease {
    pub expiry_height: u64,
    pub units: u64,
}

/// Actor content and its exact consensus-owned resident graph.
#[derive(Clone, Debug)]
pub struct StoredActor {
    pub root: CellID,
    pub cells: Arc<CellIndex>,
}

/// A read-only view of an actor's committed content and storage at one height.
#[derive(Clone, Debug)]
pub struct ActorInfo {
    /// Factual root of the combined code/data image, or its whole-root cut.
    pub root: CellID,
    pub frozen: bool,
    /// Frozen images deliberately retain no separate child commitments.
    pub code_root: Option<CellID>,
    pub state_root: Option<CellID>,
    /// Root program payload length; descendants are loaded and metered on demand.
    pub code_size: u64,
    /// Logical state size in encoded cell bytes.
    pub state_size: u64,
    /// Resident code/state bytes plus lease records.
    pub storage_used: u64,
    /// Capacity of leases valid at the snapshot height, in bytes.
    pub storage_capacity: u64,
    /// Root and reachable resident code cells. Descendants may be unavailable.
    pub code: Option<CellEnvelope>,
    /// State root and reachable resident cells. Descendants may still be unloaded.
    /// Absent if even the state root body is unavailable.
    pub state: Option<CellEnvelope>,
}

#[derive(Clone)]
struct LiveActor {
    code: Option<Cell>,
    code_bytes: u64,
    state: Option<Value>,
    state_bytes: u64,
    root: Cell,
    /// Only explicitly retained code/state bodies; transaction resolution never
    /// inserts into this bag. Registry/lease metadata is reconstructed separately.
    retained: RetainedCells,
}

#[derive(Clone, Default)]
struct ActorSlot {
    live: Option<LiveActor>,
    leases: BTreeMap<u64, u64>,
}

impl CellEncode for Lease {
    fn encode(&self, builder: &mut CellBuilder) -> Result<(), CellError> {
        builder
            .store_u64(self.expiry_height)?
            .store_u64(self.units)?;
        Ok(())
    }
}

impl CellDecode for Lease {
    fn decode<R: CellReader + ?Sized>(
        slice: &mut CellSlice<'_>,
        _cells: &mut R,
    ) -> Result<Self, CellError> {
        Ok(Self {
            expiry_height: slice.load_u64()?,
            units: slice.load_u64()?,
        })
    }
}

impl CellEncode for ActorSlot {
    fn encode(&self, builder: &mut CellBuilder) -> Result<(), CellError> {
        builder.store_u8(u8::from(self.live.is_some()))?;
        let mut leases = Trie::new(8)?;
        for (&expiry, &units) in &self.leases {
            leases.insert(&expiry.to_be_bytes(), units.to_cell()?, &mut ())?;
        }
        let mut lease_list = CellBuilder::new();
        lease_list
            .store_u32(u32::try_from(self.leases.len()).map_err(|_| CellError::LimitExceeded)?)?;
        if let Some(root) = leases.into_root() {
            lease_list.store_ref(root)?;
        }
        let leases = CellRef::resident(lease_list.build());
        if let Some(live) = &self.live {
            let mut protocol = CellBuilder::new();
            protocol
                .store_u64(live.code_bytes)?
                .store_u64(live.state_bytes)?
                .store_ref(leases)?;
            builder
                .store_ref(CellRef::resident(live.root.clone()))?
                .store_ref(CellRef::resident(protocol.build()))?;
        } else {
            builder.store_ref(leases)?;
        }
        Ok(())
    }
}

impl ActorSlot {
    /// The slot whose cell is the root of `envelope`, as [`ActorStore::stored_slot`] stored it. Its code and state
    /// are left to be loaded from its retained cells, as after a restore; a frozen actor retains nothing.
    fn from_envelope(envelope: &CellEnvelope) -> Result<Self, CellError> {
        let mut cells = envelope.cells().clone();
        let slot = cells
            .get(&envelope.root())
            .ok_or(CellError::MissingCell(envelope.root()))?;
        let mut slice = CellSlice::new(&slot);
        let (live, leases) = match slice.load_u8()? {
            0 => (None, slice.load_ref()?),
            1 => {
                let root = read_cell(&mut cells, &slice.load_ref()?)?;
                let protocol = read_cell(&mut cells, &slice.load_ref()?)?;
                let mut protocol = CellSlice::new(&protocol);
                let code_bytes = protocol.load_u64()?;
                let state_bytes = protocol.load_u64()?;
                let leases = protocol.load_ref()?;
                protocol.finish()?;
                let mut retained = RetainedCells::default();
                if !root.is_pruned() {
                    retained.replace_root(root.id(), envelope.cells())?;
                }
                let live = LiveActor {
                    code: None,
                    code_bytes,
                    state: None,
                    state_bytes,
                    root: root.detached(),
                    retained,
                };
                (Some(live), leases)
            }
            _ => return Err(CellError::InvalidFormat),
        };
        slice.finish()?;
        let list = read_cell(&mut cells, &leases)?;
        let mut list = CellSlice::new(&list);
        let count = list.load_u32()? as usize;
        let entries = if list.remaining_refs() == 0 {
            Vec::new()
        } else {
            Trie::from_cell(list.load_ref()?, 8)?.entries_exact(count, &mut cells)?
        };
        list.finish()?;
        if entries.len() != count {
            return Err(CellError::InvalidFormat);
        }
        let mut slot = Self {
            live,
            leases: BTreeMap::new(),
        };
        for (key, units) in entries {
            let expiry = u64::from_be_bytes(key.try_into().map_err(|_| CellError::InvalidFormat)?);
            let units = read_cell(&mut cells, &units)?;
            let mut units = CellSlice::new(&units);
            slot.leases.insert(expiry, units.load_u64()?);
            units.finish()?;
        }
        Ok(slot)
    }
}

/// Retain reachable resident bodies and bodies already owned by this actor.
/// External witnesses are deliberately not a source for persistent collection.
fn collect_owned(
    roots: impl IntoIterator<Item = Arc<Cell>>,
    prior: &CellIndex,
) -> Result<CellIndex, CellError> {
    let mut bag = CellIndex::new();
    let mut visited = BTreeSet::new();
    let mut pending: Vec<_> = roots.into_iter().collect();
    while let Some(cell) = pending.pop() {
        if !visited.insert(Arc::as_ptr(&cell)) {
            continue;
        }
        for reference in cell.refs() {
            match reference.as_resident_arc() {
                Some(child) => pending.push(Arc::clone(child)),
                None => {
                    if let Some(child) = prior.get(&reference.id()) {
                        pending.push(child);
                    }
                }
            }
        }
        bag.insert(cell)?;
    }
    Ok(bag)
}

impl LiveActor {
    fn child(&self, index: usize) -> Result<&CellRef, VMError> {
        if self.root.is_pruned() {
            return Err(VMError::ActorFrozen);
        }
        self.root
            .refs()
            .get(index)
            .ok_or(CellError::InvalidFormat.into())
    }

    fn retain_changes(&mut self, root: Cell) -> Result<(), CellError> {
        // Reserve an outer proof level for freezing without losing older cuts.
        if root.level() >= MAX_CELL_LEVEL {
            return Err(CellError::InvalidLevel);
        }
        // Walk attached inputs, including distinct resident views of the same
        // hash, but do not re-walk the prior actor-owned graph.
        let supplied = CellIndex::collect(Arc::new(root.clone()))?;
        self.retained.replace_root(root.id(), &supplied)?;
        self.root = root.detached();
        Ok(())
    }
}

/// The leases ending at one height: each actor's units.
type Bucket = BTreeMap<[u8; 32], u64>;

#[derive(Clone, Default)]
pub(crate) struct RegistryUndo {
    pool: Option<u64>,
    count: Option<u64>,
    actors: BTreeMap<[u8; 32], Option<ActorSlot>>,
    expiries: BTreeMap<u64, Option<Bucket>>,
    pending: Option<BTreeSet<[u8; 32]>>,
    checked_out: Option<BTreeSet<[u8; 32]>>,
}

/// An actor touched since the last checkpoint: its id, and its cells or none if gone.
pub(crate) type Changed = ([u8; 32], Option<CellEnvelope>);

/// What [`ActorStore::changes`] gives.
pub(crate) struct Changes {
    pub(crate) actors: Vec<Changed>,
    /// Each cell of the actor trie not yet written, by id: its record.
    pub(crate) cells: Vec<(CellID, Vec<u8>)>,
    pub(crate) expiries: Vec<(u64, ExpiryBucket)>,
}

/// The trie [`ActorStore::actor_root`] commits to, kept from one call to the next: only the actors touched since are
/// built into it again.
#[derive(Clone, Default)]
struct RootTrie {
    /// Its root, none while there is no actor.
    root: Option<CellRef>,
    /// The actors touched since it was last brought up to date: each one changed, gone, or left as it was.
    stale: BTreeSet<[u8; 32]>,
    /// How many actors the last update built again.
    #[cfg(test)]
    updated: usize,
}

/// What a store's actors read from its base hold: each one's slot, none for one the base does not have. Kept until
/// the next block or the base moves.
#[derive(Default)]
struct Cache(Mutex<BTreeMap<[u8; 32], Option<Arc<ActorSlot>>>>);

impl Clone for Cache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Cache {
    fn get(&self, id: &[u8; 32]) -> Option<Option<Arc<ActorSlot>>> {
        self.0.lock().ok()?.get(id).cloned()
    }

    fn put(&self, id: [u8; 32], slot: Option<Arc<ActorSlot>>) {
        if let Ok(mut cache) = self.0.lock() {
            cache.insert(id, slot);
        }
    }

    fn clear(&self) {
        if let Ok(mut cache) = self.0.lock() {
            cache.clear();
        }
    }
}

/// The first failure to read the base, or of what it held to match the actor trie, since it was last taken.
#[derive(Default)]
struct Fault(Mutex<Option<BaseError>>);

impl Clone for Fault {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Fault {
    fn set(&self, error: &BaseError) {
        if let Ok(mut fault) = self.0.lock() {
            fault.get_or_insert_with(|| error.clone());
        }
    }

    fn take(&self) -> Option<BaseError> {
        self.0.lock().ok()?.take()
    }
}

/// The cells of the actor trie a base holds, failures recorded as the store's fault.
struct BaseCells<'a> {
    base: &'a dyn ActorBase,
    fault: &'a Fault,
}

impl BaseCells<'_> {
    fn cell(&self, id: CellID) -> Result<Arc<Cell>, BaseError> {
        let record = self
            .base
            .cell(&id)?
            .ok_or_else(|| BaseError(format!("no cell {} of the actor trie", hex(&id))))?;
        let cell = Cell::decode_record_exact(&record)
            .ok()
            .filter(|cell| cell.id() == id)
            .ok_or_else(|| BaseError(format!("cell {} of the actor trie is not it", hex(&id))))?;
        Ok(Arc::new(cell))
    }
}

impl CellResolver for BaseCells<'_> {
    fn resolve(&mut self, id: CellID) -> Result<Arc<Cell>, CellError> {
        self.cell(id).map_err(|error| {
            self.fault.set(&error);
            CellError::MissingCell(id)
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A slot held in memory, or read from the base.
enum SlotRef<'a> {
    Held(&'a ActorSlot),
    Read(Arc<ActorSlot>),
}

impl std::ops::Deref for SlotRef<'_> {
    type Target = ActorSlot;

    fn deref(&self) -> &ActorSlot {
        match self {
            Self::Held(slot) => slot,
            Self::Read(slot) => slot,
        }
    }
}

impl From<BaseError> for VMError {
    fn from(_: BaseError) -> Self {
        Self::RegistryUnavailable
    }
}

impl From<BaseError> for CellError {
    fn from(_: BaseError) -> Self {
        Self::InvalidFormat
    }
}

/// Concrete actor registry with Cell commitments and explicit body availability.
///
/// With no base, every actor is held in memory. On a base, only those touched since it was written are: each other
/// one is read from it when needed, checked against its entry in the trie.
#[derive(Clone)]
pub(crate) struct ActorStore {
    params: StorageParams,
    /// The actors held in memory: every one with no base, else those touched since the base was written.
    actors: BTreeMap<[u8; 32], ActorSlot>,
    /// Where the other actors are, as of the last checkpoint written; none if none was.
    base: Option<Arc<dyn ActorBase>>,
    /// The actors of the base gone since.
    gone: BTreeSet<[u8; 32]>,
    /// How many actors there are, held or not.
    count: u64,
    cache: Cache,
    fault: Fault,
    expiries: BTreeMap<u64, Bucket>,
    available_units: u64,
    pending_destruction: BTreeSet<[u8; 32]>,
    checked_out: BTreeSet<[u8; 32]>,
    checkpoints: Vec<RegistryUndo>,
    /// The actors touched since the state was last checkpointed: each one changed, gone, or left as it was.
    changed: BTreeSet<[u8; 32]>,
    /// The heights whose leases changed since the state was last checkpointed.
    changed_expiries: BTreeSet<u64>,
    /// Whether nothing changed since the last checkpoint was taken.
    taken: bool,
    root: RootTrie,
}

impl ActorStore {
    pub(crate) fn new(params: StorageParams) -> Result<Self, StorageError> {
        let params = params.validate()?;
        Ok(Self {
            available_units: params.initial_pool_units,
            params,
            actors: BTreeMap::new(),
            base: None,
            gone: BTreeSet::new(),
            count: 0,
            cache: Cache::default(),
            fault: Fault::default(),
            expiries: BTreeMap::new(),
            pending_destruction: BTreeSet::new(),
            checked_out: BTreeSet::new(),
            checkpoints: Vec::new(),
            changed: BTreeSet::new(),
            changed_expiries: BTreeSet::new(),
            taken: false,
            root: RootTrie::default(),
        })
    }

    /// The first failure of the base since the last call, if any.
    pub(crate) fn take_fault(&self) -> Option<BaseError> {
        self.fault.take()
    }

    /// The slot of actor `id`, held or read from the base.
    fn slot(&self, id: &[u8; 32]) -> Result<Option<SlotRef<'_>>, BaseError> {
        if let Some(slot) = self.actors.get(id) {
            return Ok(Some(SlotRef::Held(slot)));
        }
        if self.gone.contains(id) {
            return Ok(None);
        }
        Ok(self.read_base(id)?.map(SlotRef::Read))
    }

    /// The slot of actor `id`, held from now on to be changed.
    fn slot_mut(&mut self, id: &[u8; 32]) -> Result<Option<&mut ActorSlot>, BaseError> {
        if !self.actors.contains_key(id) {
            if self.gone.contains(id) {
                return Ok(None);
            }
            match self.read_base(id)? {
                Some(slot) => {
                    self.actors.insert(*id, slot.as_ref().clone());
                }
                None => return Ok(None),
            }
        }
        Ok(self.actors.get_mut(id))
    }

    /// The live part of actor `id`, held from now on to be changed.
    fn live_mut(&mut self, id: &[u8; 32]) -> Result<&mut LiveActor, VMError> {
        self.slot_mut(id)?
            .and_then(|slot| slot.live.as_mut())
            .ok_or(VMError::ActorNotFound)
    }

    /// Holds `slot` as actor `id`'s.
    fn hold(&mut self, id: [u8; 32], slot: ActorSlot) {
        self.gone.remove(&id);
        self.actors.insert(id, slot);
    }

    /// Takes actor `id`, held, away.
    fn drop_actor(&mut self, id: &[u8; 32]) {
        self.actors.remove(id);
        if self.base.is_some() {
            self.gone.insert(*id);
        }
    }

    /// Actor `id` as the base holds it, checked against its entry in the trie; none if neither has it.
    fn read_base(&self, id: &[u8; 32]) -> Result<Option<Arc<ActorSlot>>, BaseError> {
        let Some(base) = &self.base else {
            return Ok(None);
        };
        if let Some(slot) = self.cache.get(id) {
            return Ok(slot);
        }
        let read = self.load_base(base.as_ref(), id, None);
        match &read {
            Ok(slot) => self.cache.put(*id, slot.clone()),
            Err(error) => self.fault.set(error),
        }
        read
    }

    /// Actor `id` from `base`, or from `bytes` if given, checked against its entry in the kept trie: untouched since
    /// the base was written, its entry there is the one the base's trie holds.
    fn load_base(
        &self,
        base: &dyn ActorBase,
        id: &[u8; 32],
        bytes: Option<&[u8]>,
    ) -> Result<Option<Arc<ActorSlot>>, BaseError> {
        let bytes = match bytes {
            Some(bytes) => Some(bytes.to_vec()),
            None => base.actor(id)?,
        };
        let mismatch = || BaseError(format!("actor {} is not as the actor trie has it", hex(id)));
        let entry = match &self.root.root {
            Some(root) => {
                let mut cells = BaseCells {
                    base,
                    fault: &self.fault,
                };
                Trie::from_cell(root.clone(), 32)
                    .and_then(|trie| trie.get(id, &mut cells))
                    .map_err(|_| self.fault.take().unwrap_or_else(mismatch))?
            }
            None => None,
        };
        match (bytes, entry) {
            (None, None) => Ok(None),
            (Some(bytes), Some(entry)) => {
                let mut gas = (bytes.len() as u64).saturating_mul(1024);
                let slot = CellEnvelope::decode(&bytes, bytes.len(), &mut gas)
                    .and_then(|envelope| ActorSlot::from_envelope(&envelope))
                    .map_err(|_| mismatch())?;
                if Self::entry(&slot).map_err(|_| mismatch())?.id() != entry.id() {
                    return Err(mismatch());
                }
                Ok(Some(Arc::new(slot)))
            }
            _ => Err(mismatch()),
        }
    }

    pub(crate) fn available_units(&self) -> u64 {
        self.available_units
    }

    pub(crate) fn push_outer_checkpoint(&mut self) {
        self.push_checkpoint();
    }

    pub(crate) fn take_outer_checkpoint(&mut self) -> RegistryUndo {
        self.checkpoints.pop().expect("outer checkpoint is open")
    }

    pub(crate) fn rollback_outer_checkpoint(&mut self) {
        let undo = self.checkpoints.pop().expect("outer checkpoint is open");
        self.apply_undo(undo);
    }

    pub(crate) fn apply_undo(&mut self, undo: RegistryUndo) {
        if let Some(pool) = undo.pool {
            self.available_units = pool;
        }
        if let Some(count) = undo.count {
            self.count = count;
        }
        if let Some(pending) = undo.pending {
            self.pending_destruction = pending;
        }
        if let Some(checked_out) = undo.checked_out {
            self.checked_out = checked_out;
        }
        for (height, prior) in undo.expiries {
            self.changed_expiries.insert(height);
            self.taken = false;
            match prior {
                Some(bucket) => {
                    self.expiries.insert(height, bucket);
                }
                None => {
                    self.expiries.remove(&height);
                }
            }
        }
        for (id, prior) in undo.actors {
            self.touch(id);
            match prior {
                Some(actor) => self.hold(id, actor),
                None => self.drop_actor(&id),
            }
        }
    }

    /// Counts an actor as touched, for the next checkpoint and the next root.
    fn touch(&mut self, id: [u8; 32]) {
        self.changed.insert(id);
        self.root.stale.insert(id);
        self.taken = false;
    }

    fn record_pool(&mut self) {
        if let Some(undo) = self.checkpoints.last_mut() {
            undo.pool.get_or_insert(self.available_units);
        }
    }

    fn record_count(&mut self) {
        if let Some(undo) = self.checkpoints.last_mut() {
            undo.count.get_or_insert(self.count);
        }
    }

    fn record_pending(&mut self) {
        if let Some(undo) = self.checkpoints.last_mut() {
            undo.pending
                .get_or_insert_with(|| self.pending_destruction.clone());
        }
    }

    fn record_checked_out(&mut self) {
        if let Some(undo) = self.checkpoints.last_mut() {
            undo.checked_out
                .get_or_insert_with(|| self.checked_out.clone());
        }
    }

    fn record_actor(&mut self, id: [u8; 32]) -> Result<(), BaseError> {
        self.touch(id);
        if self
            .checkpoints
            .last()
            .is_some_and(|undo| !undo.actors.contains_key(&id))
        {
            let prior = self.slot(&id)?.map(|slot| slot.clone());
            if let Some(undo) = self.checkpoints.last_mut() {
                undo.actors.insert(id, prior);
            }
        }
        Ok(())
    }

    fn record_expiry(&mut self, height: u64) {
        self.changed_expiries.insert(height);
        self.taken = false;
        let Self {
            expiries,
            checkpoints,
            ..
        } = self;
        if let Some(undo) = checkpoints.last_mut() {
            undo.expiries
                .entry(height)
                .or_insert_with(|| expiries.get(&height).cloned());
        }
    }

    pub(crate) fn begin_block(&mut self, height: u64) -> Result<(), VMError> {
        if !self.pending_destruction.is_empty() || !self.checked_out.is_empty() {
            return Err(VMError::ActorPendingDestruction);
        }

        self.cache.clear();
        self.record_expiry(height);
        let expired = self.expiries.remove(&height).unwrap_or_default();
        let mut recycled = 0u64;
        let mut empty_tombstones = Vec::new();
        let mut newly_pending = BTreeSet::new();
        for id in expired.into_keys() {
            self.record_actor(id)?;
            let remove_tombstone = {
                let slot = self
                    .slot_mut(&id)?
                    .ok_or(VMError::StorageArithmeticOverflow)?;
                recycled = recycled
                    .checked_add(
                        slot.leases
                            .remove(&height)
                            .ok_or(VMError::StorageArithmeticOverflow)?,
                    )
                    .ok_or(VMError::StorageArithmeticOverflow)?;
                slot.live.is_none() && slot.leases.is_empty()
            };
            if remove_tombstone {
                empty_tombstones.push(id);
            } else if self.actors[&id].live.is_some()
                && self.usage_slot(&self.actors[&id])?
                    > self.capacity_slot(&self.actors[&id], height)?
            {
                newly_pending.insert(id);
            }
        }
        if !empty_tombstones.is_empty() {
            self.record_count();
        }
        for id in empty_tombstones {
            self.drop_actor(&id);
            self.count -= 1;
        }

        self.record_pool();
        self.available_units = self
            .available_units
            .checked_add(recycled)
            .and_then(|v| v.checked_add(self.params.issued_units_per_block))
            .ok_or(VMError::StorageArithmeticOverflow)?;

        if !newly_pending.is_empty() {
            self.record_pending();
            self.pending_destruction = newly_pending;
        }
        Ok(())
    }

    pub(crate) fn freeze_expired_actors(&mut self) -> Result<(), VMError> {
        if self.pending_destruction.is_empty() {
            return Ok(());
        }
        self.record_pending();
        let ids = std::mem::take(&mut self.pending_destruction);
        for id in ids {
            self.record_actor(id)?;
            if let Some(slot) = self.slot_mut(&id)? {
                let live = slot.live.as_mut().ok_or(VMError::ActorNotFound)?;
                if !live.root.is_pruned() {
                    live.root = live.root.prune(live.root.level() + 1)?;
                }
                // The whole-image commitment continues to own all hidden assets.
                live.code = None;
                live.state = None;
                live.retained = RetainedCells::default();
            }
        }
        Ok(())
    }

    pub(crate) fn assert_supply(&self, height: u64) -> Result<(), StorageError> {
        let issued = height
            .checked_mul(self.params.issued_units_per_block)
            .and_then(|v| v.checked_add(self.params.initial_pool_units))
            .ok_or(StorageError::ArithmeticOverflow)?;
        // The index against the leases of the actors held: every one with no base.
        let mut expected = BTreeMap::<u64, Bucket>::new();
        for (&id, slot) in &self.actors {
            for (&expiry, &units) in &slot.leases {
                expected.entry(expiry).or_default().insert(id, units);
            }
        }
        let held: BTreeMap<u64, Bucket> = self
            .expiries
            .iter()
            .map(|(&expiry, bucket)| {
                let bucket: Bucket = bucket
                    .iter()
                    .filter(|(id, _)| {
                        self.base.is_none()
                            || self.actors.contains_key(*id)
                            || self.gone.contains(*id)
                    })
                    .map(|(id, units)| (*id, *units))
                    .collect();
                (expiry, bucket)
            })
            .filter(|(_, bucket)| !bucket.is_empty())
            .collect();
        if expected != held || self.expiries.values().any(BTreeMap::is_empty) {
            return Err(StorageError::ExpiryIndexInvariant);
        }

        let leased = self
            .expiries
            .values()
            .flat_map(BTreeMap::values)
            .try_fold(0u64, |sum, units| sum.checked_add(*units))
            .ok_or(StorageError::ArithmeticOverflow)?;
        if self.available_units.checked_add(leased) != Some(issued) {
            return Err(StorageError::SupplyInvariant);
        }
        if !self.checked_out.is_empty() || !self.pending_destruction.is_empty() {
            return Err(StorageError::SupplyInvariant);
        }
        Ok(())
    }

    fn require_live(&self, id: [u8; 32]) -> Result<SlotRef<'_>, VMError> {
        if self.pending_destruction.contains(&id) {
            return Err(VMError::ActorPendingDestruction);
        }
        let slot = self.slot(&id)?.ok_or(VMError::ActorNotFound)?;
        if slot.live.is_none() {
            return Err(VMError::ActorNotFound);
        }
        Ok(slot)
    }

    fn state_bytes(state: &Value) -> Result<u64, VMError> {
        CellIndex::collect(Arc::new(state.to_cell()?))?
            .iter()
            .try_fold(0u64, |size, (_, cell)| {
                size.checked_add(cell.record_size() as u64)
                    .ok_or(VMError::StorageArithmeticOverflow)
            })
    }

    fn usage_slot(&self, slot: &ActorSlot) -> Result<u64, VMError> {
        let live = slot.live.as_ref().ok_or(VMError::ActorNotFound)?;
        live.retained
            .bytes
            .checked_add({
                (slot.leases.len() as u64)
                    .checked_mul(self.params.lease_record_bytes)
                    .ok_or(VMError::StorageArithmeticOverflow)?
            })
            .ok_or(VMError::StorageArithmeticOverflow)
    }

    fn capacity_slot(&self, slot: &ActorSlot, height: u64) -> Result<u64, VMError> {
        let Some(first_valid_expiry) = height.checked_add(1) else {
            return Ok(0);
        };
        let units = slot
            .leases
            .range(first_valid_expiry..)
            .try_fold(0u64, |sum, (_, units)| sum.checked_add(*units))
            .ok_or(VMError::StorageArithmeticOverflow)?;
        units
            .checked_mul(self.params.unit_bytes)
            .ok_or(VMError::StorageArithmeticOverflow)
    }

    fn quote(
        &self,
        actor: &ActorID,
        bytes: u64,
        height: u64,
    ) -> Result<Option<StoragePurchase>, VMError> {
        let slot = self.require_live(actor.to_hash())?;
        if !bytes.is_multiple_of(self.params.unit_bytes) {
            return Ok(None);
        }
        let units = bytes / self.params.unit_bytes;
        if units < self.params.minimum_lease_units {
            return Ok(None);
        }
        let Some(after) = self.available_units.checked_sub(units) else {
            return Ok(None);
        };
        if after < self.params.minimum_remaining_units {
            return Ok(None);
        }
        let expiry_height = height
            .checked_add(self.params.lease_duration_blocks)
            .ok_or(VMError::StorageArithmeticOverflow)?;
        if slot
            .leases
            .get(&expiry_height)
            .copied()
            .unwrap_or(0)
            .checked_add(units)
            .is_none()
        {
            return Ok(None);
        }
        let product = self
            .params
            .price_product()
            .map_err(|_| VMError::StorageArithmeticOverflow)?;
        let numerator = u128::from(units)
            .checked_mul(product)
            .ok_or(VMError::StorageArithmeticOverflow)?;
        let divisor = u128::from(after);
        let fee = numerator / divisor + u128::from(numerator % divisor != 0);
        if fee == 0 {
            return Err(VMError::StorageArithmeticOverflow);
        }
        Ok(Some(StoragePurchase {
            fee_sparks: Scalar::from(fee),
            expiry_height,
        }))
    }

    pub(crate) fn stored_actor(&self, actor: &ActorID) -> Result<StoredActor, VMError> {
        let slot = self.require_live(actor.to_hash())?;
        Self::stored_slot(&slot).map_err(Into::into)
    }

    pub(crate) fn actor_info(&self, actor: &ActorID, height: u64) -> Result<ActorInfo, VMError> {
        let slot = self.require_live(actor.to_hash())?;
        let live = slot.live.as_ref().ok_or(VMError::ActorNotFound)?;

        // Read only committed public cells, never cached values or private witnesses.
        // In particular, load_state would check out the actor for execution.
        let mut cells = live.retained.cells.as_ref().clone();
        let code = match self.load_code_with_cells(actor, &mut cells) {
            Ok(code) => Some(CellEnvelope::new(
                code.id(),
                collect_owned([Arc::new(code)], &live.retained.cells)?,
            )?),
            Err(VMError::ActorFrozen | VMError::Cell(CellError::MissingCell(_))) => None,
            Err(error) => return Err(error),
        };

        let code_root = live.root.refs().first().map(CellRef::id);
        let state_root = live.root.refs().get(1).map(CellRef::id);
        let state = state_root
            .and_then(|id| live.retained.cells.get(&id))
            .map(|root| CellEnvelope::new(root.id(), collect_owned([root], &live.retained.cells)?))
            .transpose()?;

        Ok(ActorInfo {
            root: live.root.id(),
            frozen: live.root.is_pruned(),
            code_root,
            state_root,
            code_size: live.code_bytes,
            state_size: live.state_bytes,
            storage_used: self.usage_slot(&slot)?,
            storage_capacity: self.capacity_slot(&slot, height)?,
            code,
            state,
        })
    }

    fn stored_slot(slot: &ActorSlot) -> Result<StoredActor, CellError> {
        let root = Arc::new(slot.to_cell()?);
        let empty = CellIndex::new();
        let prior = slot
            .live
            .as_ref()
            .map_or(&empty, |live| live.retained.cells.as_ref());
        let cells = Arc::new(collect_owned([Arc::clone(&root)], prior)?);
        Ok(StoredActor {
            root: root.id(),
            cells,
        })
    }

    /// The actor root, keeping the trie it is built from for the next call.
    pub(crate) fn actor_root(&mut self) -> Result<CellID, CellError> {
        let trie = self.updated_trie()?;
        #[cfg(test)]
        {
            self.root.updated = self.root.stale.len();
        }
        self.root.stale.clear();
        self.root.root = trie;
        Ok(self.root_cell(self.root.root.clone())?.id())
    }

    /// An actor's entry in the trie: the id of its cell index and an unloaded reference to its root.
    fn entry(slot: &ActorSlot) -> Result<Cell, CellError> {
        let graph = Self::stored_slot(slot)?;
        let mut entry = CellBuilder::new();
        entry.store_bytes(&graph.cells.id()?)?.store_ref(
            CellRef::resident(
                graph
                    .cells
                    .get(&graph.root)
                    .ok_or(CellError::MissingCell(graph.root))?,
            )
            .to_unloaded(),
        )?;
        Ok(entry.build())
    }

    /// The root cell: the count of actors and the trie's root.
    fn root_cell(&self, trie: Option<CellRef>) -> Result<Cell, CellError> {
        let mut root = CellBuilder::new();
        root.store_u64(self.count)?;
        if let Some(reference) = trie {
            root.store_ref(reference)?;
        }
        Ok(root.build())
    }

    /// What resolves the cells of the kept trie the base holds.
    fn base_cells(&self) -> BaseCells<'_> {
        BaseCells {
            base: self.base.as_deref().unwrap_or(&crate::base::Empty),
            fault: &self.fault,
        }
    }

    /// The kept trie with the actors touched since built into it again: its root, none while there is no actor.
    fn updated_trie(&self) -> Result<Option<CellRef>, CellError> {
        let mut trie = match &self.root.root {
            Some(root) => Trie::from_cell(root.clone(), 32)?,
            None => Trie::new(32)?,
        };
        let mut cells = self.base_cells();
        for id in &self.root.stale {
            match self.slot(id)? {
                Some(slot) => {
                    trie.insert(id, Self::entry(&slot)?, &mut cells)?;
                }
                None => {
                    trie.remove(id, &mut cells)?;
                }
            }
        }
        Ok(trie.into_root())
    }

    /// The cell [`Self::actor_root`] names: the count of actors and the trie of their entries (see [`Self::entry`]).
    /// Built from the kept trie, which it leaves as it is.
    pub(crate) fn actor_root_cell(&self) -> Result<Cell, CellError> {
        self.root_cell(self.updated_trie()?)
    }

    /// The actor root built from every actor, as [`Self::actor_root`] was before it kept its trie. Of a store with
    /// no base.
    #[cfg(test)]
    pub(crate) fn rebuilt_actor_root(&self) -> Result<CellID, CellError> {
        let mut trie = Trie::new(32)?;
        for (id, slot) in &self.actors {
            trie.insert(id, Self::entry(slot)?, &mut ())?;
        }
        Ok(self.root_cell(trie.into_root())?.id())
    }

    /// The envelope of the cells `slot`'s entry in [`Self::actor_root`] commits to.
    fn envelope(slot: &ActorSlot) -> Result<CellEnvelope, CellError> {
        let stored = Self::stored_slot(slot)?;
        CellEnvelope::new(stored.root, stored.cells.as_ref().clone())
    }

    /// Each actor, in order, with the cells its entry in [`Self::actor_root`] commits to: what a snapshot carries.
    /// Those of the base are read whole, each checked against the trie.
    pub(crate) fn snapshot(&self) -> Result<Vec<([u8; 32], CellEnvelope)>, CellError> {
        let mut actors = BTreeMap::new();
        for (id, slot) in &self.actors {
            actors.insert(*id, Self::envelope(slot)?);
        }
        if let Some(base) = &self.base {
            let mut failed = None;
            let scanned = base.actors(&mut |id, bytes| {
                if self.actors.contains_key(&id) || self.gone.contains(&id) {
                    return true;
                }
                let read = self
                    .load_base(base.as_ref(), &id, Some(bytes))
                    .and_then(|slot| {
                        let slot = slot.ok_or_else(|| BaseError("an actor not read".into()))?;
                        Self::envelope(&slot).map_err(|_| BaseError("an actor's cells".into()))
                    });
                match read {
                    Ok(envelope) => {
                        actors.insert(id, envelope);
                        true
                    }
                    Err(error) => {
                        failed = Some(error);
                        false
                    }
                }
            });
            if let Some(error) = scanned.err().or(failed) {
                self.fault.set(&error);
                return Err(error.into());
            }
        }
        if actors.len() as u64 != self.count {
            let error = BaseError(format!(
                "{} actors where the actor trie has {}",
                actors.len(),
                self.count
            ));
            self.fault.set(&error);
            return Err(error.into());
        }
        Ok(actors.into_iter().collect())
    }

    /// This empty store, filled with `actors` as [`Self::snapshot`] gave them in order, at a block boundary with
    /// `available_units` in the pool. Only the shape is checked here: the caller checks [`Self::actor_root`] and the
    /// supply against the block's header.
    pub(crate) fn restored(
        mut self,
        available_units: u64,
        actors: Vec<([u8; 32], CellEnvelope)>,
    ) -> Result<Self, CellError> {
        self.available_units = available_units;
        for (id, envelope) in actors {
            if self
                .actors
                .last_key_value()
                .is_some_and(|(last, _)| *last >= id)
            {
                return Err(CellError::InvalidFormat);
            }
            let slot = ActorSlot::from_envelope(&envelope)?;
            for (&expiry, &units) in &slot.leases {
                self.expiries.entry(expiry).or_default().insert(id, units);
                self.changed_expiries.insert(expiry);
            }
            self.hold(id, slot);
            self.count += 1;
            self.touch(id);
        }
        Ok(self)
    }

    /// This empty store on `base`, at a block boundary with `available_units` in the pool and the actor root `root`:
    /// the root's cell, and the index of the leases, are read from the base; no actor is.
    pub(crate) fn on_base(
        mut self,
        available_units: u64,
        root: CellID,
        base: Arc<dyn ActorBase>,
    ) -> Result<Self, BaseError> {
        self.available_units = available_units;
        let cell = BaseCells {
            base: base.as_ref(),
            fault: &self.fault,
        }
        .cell(root)?;
        let malformed = || BaseError("the actor root is malformed".into());
        let mut slice = CellSlice::new(&cell);
        let count = slice.load_u64().map_err(|_| malformed())?;
        let trie = if slice.remaining_refs() == 0 {
            None
        } else {
            Some(slice.load_ref().map_err(|_| malformed())?)
        };
        slice.finish().map_err(|_| malformed())?;
        if (count == 0) != trie.is_none() {
            return Err(malformed());
        }
        for (expiry, bucket) in base.expiries()? {
            let held = bucket.len();
            let bucket: Bucket = bucket.into_iter().collect();
            if bucket.len() != held || held == 0 || self.expiries.insert(expiry, bucket).is_some() {
                return Err(BaseError(format!("the leases ending at {expiry}")));
            }
        }
        self.count = count;
        self.root.root = trie;
        self.base = Some(base);
        Ok(self)
    }

    /// What a checkpoint writes over the last to bring a base up to this store: each actor touched since, in order,
    /// with the cells its entry in [`Self::actor_root`] commits to, none for one gone; the cells of the trie and its
    /// root not yet written; and each height whose leases changed, with them, none left for one with none. An actor
    /// [`Self::restored`] counts as touched. Until [`Self::checkpointed`], the next call gives it all again.
    pub(crate) fn changes(&mut self) -> Result<Changes, CellError> {
        self.actor_root()?;
        let root = Arc::new(self.root_cell(self.root.root.clone())?);
        let actors = self
            .changed
            .iter()
            .map(|id| {
                let envelope = self
                    .slot(id)?
                    .map(|slot| Self::envelope(&slot))
                    .transpose()?;
                Ok((*id, envelope))
            })
            .collect::<Result<_, CellError>>()?;
        let mut cells = BTreeMap::new();
        let mut pending = vec![root];
        while let Some(cell) = pending.pop() {
            if cells.insert(cell.id(), cell.encode_record()).is_some() {
                continue;
            }
            pending.extend(
                cell.refs()
                    .iter()
                    .filter_map(CellRef::as_resident_arc)
                    .cloned(),
            );
        }
        let expiries = self
            .changed_expiries
            .iter()
            .map(|expiry| {
                let bucket = self.expiries.get(expiry).into_iter().flatten();
                (*expiry, bucket.map(|(id, units)| (*id, *units)).collect())
            })
            .collect();
        self.taken = true;
        Ok(Changes {
            actors,
            cells: cells.into_iter().collect(),
            expiries,
        })
    }

    /// The store on `base`, which holds what the last [`Self::changes`] gave: those it held for it are let go,
    /// unless they changed since.
    pub(crate) fn checkpointed(&mut self, base: Arc<dyn ActorBase>) {
        self.base = Some(base);
        self.cache.clear();
        if self.taken && self.checkpoints.is_empty() {
            self.actors.clear();
            self.gone.clear();
            self.changed.clear();
            self.changed_expiries.clear();
            self.root.root = self.root.root.as_ref().map(CellRef::to_unloaded);
        }
    }

    pub(crate) fn replay_deploy(&mut self, actor: ActorID, code: Cell) -> Result<(), VMError> {
        self.deploy(actor, code, empty_state())
    }

    pub(crate) fn replay_save(
        &mut self,
        actor: &ActorID,
        state: Value,
        height: u64,
    ) -> Result<(), VMError> {
        if !state.is_portable() {
            return Err(VMError::NonPortableInState);
        }
        let key = actor.to_hash();
        let slot = self.require_live(key)?;
        let image = Cell::new(
            Vec::new(),
            vec![
                slot.live.as_ref().unwrap().child(0)?.clone(),
                CellRef::resident(state.to_cell()?),
            ],
        )?;
        drop(slot);
        if image.level() >= MAX_CELL_LEVEL {
            return Err(CellError::InvalidLevel.into());
        }
        let state_bytes = Self::state_bytes(&state)?;
        self.record_actor(key)?;
        let live = self.live_mut(&key)?;
        live.state = Some(state);
        live.state_bytes = state_bytes;
        live.retain_changes(image)?;
        self.validate_actor_storage(actor, height)
    }

    pub(crate) fn replay_set_code(
        &mut self,
        actor: &ActorID,
        code: Cell,
        height: u64,
    ) -> Result<(), VMError> {
        self.set_code(actor, code)?;
        self.validate_actor_storage(actor, height)
    }

    pub(crate) fn replay_destroy(&mut self, actor: &ActorID) -> Result<(), VMError> {
        let key = actor.to_hash();
        self.record_actor(key)?;
        let slot = self.slot_mut(&key)?.ok_or(VMError::ActorNotFound)?;
        slot.live.take().ok_or(VMError::ActorNotFound)?;
        let remove_slot = slot.leases.is_empty();
        if remove_slot {
            self.record_count();
            self.drop_actor(&key);
            self.count -= 1;
        }
        if self.pending_destruction.contains(&key) {
            self.record_pending();
            self.pending_destruction.remove(&key);
        }
        Ok(())
    }
}

impl ActorRegistry for ActorStore {
    fn is_frozen(&self, actor: &ActorID) -> Result<bool, VMError> {
        Ok(self
            .require_live(actor.to_hash())?
            .live
            .as_ref()
            .unwrap()
            .root
            .is_pruned())
    }

    fn restore_with_cells(
        &mut self,
        actor: &ActorID,
        state: &CellRef,
        reader: &mut dyn CellReader,
    ) -> Result<(), VMError> {
        let key = actor.to_hash();
        let slot = self.require_live(key)?;
        let live = slot.live.as_ref().unwrap();
        if self.checked_out.contains(&key) {
            return Err(VMError::ActorEmpty);
        }
        let expected = &live.root;
        let cap = if expected.is_pruned() {
            expected.level() - 1
        } else {
            expected.level()
        };
        let proof = read_cell(reader, state)?;
        if proof.is_pruned() {
            return Err(CellError::PrunedCell.into());
        }
        if !proof.payload().is_empty() || proof.refs().len() != 2 {
            return Err(CellError::InvalidFormat.into());
        }
        if proof.level() > cap + 1 {
            return Err(CellError::InvalidLevel.into());
        }
        let root = project_cell(&proof, cap)?;
        let mask = expected.level_mask() & ((1u16 << cap) - 1);
        if root.level_mask() != mask
            || (0..=cap).any(|level| {
                root.hash(level) != expected.hash(level)
                    || root.depth(level) != expected.depth(level)
            })
        {
            return Err(CellError::CellCommitmentMismatch(expected.hash(cap)?).into());
        }

        let mut restored = CellIndex::new();
        let mut seen = BTreeSet::new();
        let mut pending = vec![proof];
        while let Some(cell) = pending.pop() {
            if !seen.insert(cell.id()) {
                continue;
            }
            // A fresh outer cut hides a record, not the original stored cut.
            if cell.is_pruned() && cell.level() > cap {
                continue;
            }
            restored.insert(Arc::new(project_cell(&cell, cap)?))?;
            for reference in cell.refs() {
                match read_cell(reader, reference) {
                    Ok(body) => pending.push(body),
                    Err(CellError::MissingCell(_)) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        let mut retained = live.retained.clone();
        retained.replace_root(root.id(), &restored)?;
        drop(slot);
        self.record_actor(key)?;
        let live = self.live_mut(&key)?;
        live.root = root;
        live.code = None;
        live.state = None;
        live.retained = retained;
        Ok(())
    }

    fn load_state(&mut self, id: &ActorID) -> Result<Value, VMError> {
        let mut cells = self.actor_cells(id)?.as_ref().clone();
        self.load_state_with_cells(id, &mut cells)
    }

    fn load_state_with_cells(
        &mut self,
        id: &ActorID,
        cells: &mut dyn CellReader,
    ) -> Result<Value, VMError> {
        let key = id.to_hash();
        let slot = self.require_live(key)?;
        if self.checked_out.contains(&key) {
            return Err(VMError::ActorEmpty);
        }
        let cell = read_cell(cells, slot.live.as_ref().unwrap().child(1)?)?;
        drop(slot);
        // Canonical storage reads never inherit private witnesses or loaded
        // Dict branches from an in-memory cache left by an earlier transaction.
        let state = Value::from_trusted_cell(&cell, cells)?;
        self.record_actor(key)?;
        self.live_mut(&key)?.state = None;
        self.record_checked_out();
        self.checked_out.insert(key);
        Ok(state)
    }

    fn save_state(&mut self, id: &ActorID, state: Value) -> Result<(), VMError> {
        if !state.is_portable() {
            return Err(VMError::NonPortableInState);
        }
        let key = id.to_hash();
        self.require_live(key)?;
        if !self.checked_out.contains(&key) {
            return Err(VMError::SaveWithoutLoad);
        }
        let slot = self.require_live(key)?;
        let image = Cell::new(
            Vec::new(),
            vec![
                slot.live.as_ref().unwrap().child(0)?.clone(),
                CellRef::resident(state.to_cell()?),
            ],
        )?;
        drop(slot);
        if image.level() >= MAX_CELL_LEVEL {
            return Err(CellError::InvalidLevel.into());
        }
        let state_bytes = Self::state_bytes(&state)?;
        self.record_actor(key)?;
        let live = self.live_mut(&key)?;
        live.state = Some(state);
        live.state_bytes = state_bytes;
        live.retain_changes(image)?;
        self.record_checked_out();
        self.checked_out.remove(&key);
        Ok(())
    }

    fn load_code(&self, actor: &ActorID) -> Result<Cell, VMError> {
        let mut cells = self.actor_cells(actor)?.as_ref().clone();
        self.load_code_with_cells(actor, &mut cells)
    }

    fn load_code_with_cells(
        &self,
        actor: &ActorID,
        cells: &mut dyn CellReader,
    ) -> Result<Cell, VMError> {
        let slot = self.require_live(actor.to_hash())?;
        let live = slot.live.as_ref().unwrap();
        if self.checked_out.contains(&actor.to_hash()) {
            return Err(VMError::ActorEmpty);
        }
        let cell = read_cell(cells, live.child(0)?)?;
        if cell.is_pruned() {
            return Err(CellError::PrunedCell.into());
        }
        if cell.payload().len() as u64 != live.code_bytes {
            return Err(CellError::InvalidFormat.into());
        }
        Ok(cell.as_ref().clone())
    }

    fn load_program_with_cells(
        &self,
        actor: &ActorID,
        cells: &mut dyn CellReader,
    ) -> Result<Cell, VMError> {
        self.load_code_with_cells(actor, cells)
    }

    fn actor_cells(&self, actor: &ActorID) -> Result<Arc<CellIndex>, VMError> {
        // Refreshed by the VM at instruction boundaries, including after a
        // nested call returns. Reuse the committed code/state body set: the
        // registry's actor/lease metadata is not an execution witness source.
        let slot = self.require_live(actor.to_hash())?;
        Ok(Arc::clone(&slot.live.as_ref().unwrap().retained.cells))
    }

    fn actor_code_bytes(&self, actor: &ActorID) -> Result<u64, VMError> {
        let slot = self.require_live(actor.to_hash())?;
        let live = slot.live.as_ref().unwrap();
        live.child(0)?;
        if self.checked_out.contains(&actor.to_hash()) {
            return Err(VMError::ActorEmpty);
        }
        Ok(live.code_bytes)
    }

    fn actor_state_bytes(&self, actor: &ActorID) -> Result<u64, VMError> {
        let slot = self.require_live(actor.to_hash())?;
        let live = slot.live.as_ref().unwrap();
        live.child(1)?;
        if self.checked_out.contains(&actor.to_hash()) {
            return Err(VMError::ActorEmpty);
        }
        Ok(live.state_bytes)
    }

    fn set_code(&mut self, actor: &ActorID, code: Cell) -> Result<(), VMError> {
        if code.is_pruned() {
            return Err(CellError::PrunedCell.into());
        }
        let key = actor.to_hash();
        let slot = self.require_live(key)?;
        let image = Cell::new(
            Vec::new(),
            vec![
                CellRef::resident(code.clone()),
                slot.live.as_ref().unwrap().child(1)?.clone(),
            ],
        )?;
        drop(slot);
        if image.level() >= MAX_CELL_LEVEL {
            return Err(CellError::InvalidLevel.into());
        }
        self.record_actor(key)?;
        let live = self.live_mut(&key)?;
        live.code_bytes = code.payload().len() as u64;
        live.code = Some(code);
        live.retain_changes(image)?;
        Ok(())
    }

    fn actor_usage(&self, actor: &ActorID) -> Result<u64, VMError> {
        self.usage_slot(&*self.require_live(actor.to_hash())?)
    }

    fn actor_capacity(&self, actor: &ActorID, height: u64) -> Result<u64, VMError> {
        self.capacity_slot(&*self.require_live(actor.to_hash())?, height)
    }

    fn quote_storage(
        &self,
        actor: &ActorID,
        bytes: u64,
        current_height: u64,
    ) -> Result<Option<StoragePurchase>, VMError> {
        self.quote(actor, bytes, current_height)
    }

    fn purchase_storage(
        &mut self,
        actor: &ActorID,
        bytes: u64,
        current_height: u64,
    ) -> Result<Option<StoragePurchase>, VMError> {
        let Some(purchase) = self.quote(actor, bytes, current_height)? else {
            return Ok(None);
        };
        let units = bytes / self.params.unit_bytes;
        let key = actor.to_hash();
        self.record_pool();
        self.record_actor(key)?;
        self.record_expiry(purchase.expiry_height);
        self.available_units = self
            .available_units
            .checked_sub(units)
            .ok_or(VMError::StorageArithmeticOverflow)?;
        let leases = &mut self.slot_mut(&key)?.ok_or(VMError::ActorNotFound)?.leases;
        let total = leases
            .get(&purchase.expiry_height)
            .copied()
            .unwrap_or(0)
            .checked_add(units)
            .ok_or(VMError::StorageArithmeticOverflow)?;
        leases.insert(purchase.expiry_height, total);
        self.expiries
            .entry(purchase.expiry_height)
            .or_default()
            .insert(key, total);
        Ok(Some(purchase))
    }

    fn validate_actor_storage(&self, actor: &ActorID, height: u64) -> Result<(), VMError> {
        let slot = self.require_live(actor.to_hash())?;
        if self.usage_slot(&slot)? <= self.capacity_slot(&slot, height)? {
            Ok(())
        } else {
            Err(VMError::StorageCapacityExceeded)
        }
    }

    fn exists(&self, actor: &ActorID) -> bool {
        // A base that fails is the store's fault, which fails the block.
        self.slot(&actor.to_hash())
            .ok()
            .flatten()
            .is_some_and(|slot| slot.live.is_some())
    }

    fn push_checkpoint(&mut self) {
        self.checkpoints.push(RegistryUndo::default());
    }

    fn pop_checkpoint_commit(&mut self) {
        let Some(child) = self.checkpoints.pop() else {
            return;
        };
        let Some(parent) = self.checkpoints.last_mut() else {
            return;
        };
        if parent.pool.is_none() {
            parent.pool = child.pool;
        }
        if parent.count.is_none() {
            parent.count = child.count;
        }
        if parent.pending.is_none() {
            parent.pending = child.pending;
        }
        if parent.checked_out.is_none() {
            parent.checked_out = child.checked_out;
        }
        for (id, prior) in child.actors {
            parent.actors.entry(id).or_insert(prior);
        }
        for (height, prior) in child.expiries {
            parent.expiries.entry(height).or_insert(prior);
        }
    }

    fn pop_checkpoint_rollback(&mut self) {
        if let Some(undo) = self.checkpoints.pop() {
            self.apply_undo(undo);
        }
    }

    fn commit_tx_destructions(&mut self) -> Vec<ActorID> {
        self.record_checked_out();
        let ids: Vec<_> = std::mem::take(&mut self.checked_out).into_iter().collect();
        for id in &ids {
            // A checked-out actor was read to be checked out, and is held.
            let _ = self.record_actor(*id);
            let slot = self.actors.get_mut(id).unwrap();
            slot.live = None;
            if slot.leases.is_empty() {
                self.record_count();
                self.drop_actor(id);
                self.count -= 1;
            }
        }
        ids.into_iter().map(ActorID::from).collect()
    }

    fn deploy(&mut self, id: ActorID, code: Cell, state: Value) -> Result<(), VMError> {
        if code.is_pruned() {
            return Err(CellError::PrunedCell.into());
        }
        if !state.is_portable() {
            return Err(VMError::NonPortableInState);
        }
        let key = id.to_hash();
        if self.slot(&key)?.is_some() {
            return Err(VMError::ActorAlreadyExists);
        }
        let state_bytes = Self::state_bytes(&state)?;
        let root = Cell::new(
            Vec::new(),
            vec![
                CellRef::resident(code.clone()),
                CellRef::resident(state.to_cell()?),
            ],
        )?;
        let mut live = LiveActor {
            root: root.clone(),
            code_bytes: code.payload().len() as u64,
            code: Some(code),
            state: Some(state),
            state_bytes,
            retained: RetainedCells::default(),
        };
        live.retain_changes(root)?;
        self.record_actor(key)?;
        self.hold(
            key,
            ActorSlot {
                live: Some(live),
                leases: BTreeMap::new(),
            },
        );
        self.record_count();
        self.count += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flamevm::{ActorRegistry, ClearToken, Dict, FLAME_FLAVOR, Scalar, Value, empty_state};

    fn actor() -> ActorID {
        ActorID::from([7; 32])
    }

    fn image(store: &ActorStore) -> Cell {
        store.actors[&actor().to_hash()]
            .live
            .as_ref()
            .unwrap()
            .root
            .clone()
    }

    fn freeze(store: &mut ActorStore) {
        store.pending_destruction.insert(actor().to_hash());
        store.freeze_expired_actors().unwrap();
    }

    fn assert_accounted_graph(store: &ActorStore, expected: &CellIndex) {
        let live = store.actors[&actor().to_hash()].live.as_ref().unwrap();
        assert_eq!(live.retained.cells.id().unwrap(), expected.id().unwrap());
        let bytes: u64 = expected
            .iter()
            .map(|(_, cell)| cell.record_size() as u64)
            .sum();
        assert_eq!(live.retained.bytes, bytes);
        let lease_bytes =
            store.actors[&actor().to_hash()].leases.len() as u64 * store.params.lease_record_bytes;
        assert_eq!(store.actor_usage(&actor()).unwrap(), bytes + lease_bytes);
    }

    #[test]
    fn incremental_accounting_survives_code_state_changes_freezing_and_undo() {
        let leaf = Cell::new(vec![12; 80], vec![]).unwrap();
        let shared = Cell::new(vec![11; 200], vec![leaf.clone().into()]).unwrap();
        let code = Cell::new(vec![0], vec![shared.clone().into()]).unwrap();
        let state = Value::Cell(shared.clone().into());
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store.deploy(actor(), code.clone(), state.clone()).unwrap();
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        let original = image(&store);
        let all = store.actor_cells(&actor()).unwrap();
        let before = store.actor_root().unwrap();
        let complete = proof(
            original.id(),
            &all,
            &all.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        );

        store.push_checkpoint();
        let new_code = Cell::new(vec![1], vec![]).unwrap();
        store.set_code(&actor(), new_code.clone()).unwrap();
        let expected = Cell::new(
            vec![],
            vec![new_code.clone().into(), state.to_cell().unwrap().into()],
        )
        .unwrap();
        let expected = collect_owned([Arc::new(expected)], &all).unwrap();
        assert_accounted_graph(&store, &expected);
        assert!(store.actor_cells(&actor()).unwrap().contains(&shared.id()));

        store.push_checkpoint();
        store.load_state(&actor()).unwrap();
        let new_state = Value::Scalar(Scalar::ONE);
        store.save_state(&actor(), new_state.clone()).unwrap();
        let expected = Cell::new(
            vec![],
            vec![new_code.into(), new_state.to_cell().unwrap().into()],
        )
        .unwrap();
        let expected = collect_owned([Arc::new(expected)], &all).unwrap();
        assert_accounted_graph(&store, &expected);
        assert!(!store.actor_cells(&actor()).unwrap().contains(&shared.id()));
        assert!(!store.actor_cells(&actor()).unwrap().contains(&leaf.id()));
        store.pop_checkpoint_commit();
        store.pop_checkpoint_rollback();
        assert_eq!(store.actor_root().unwrap(), before);
        assert_accounted_graph(&store, &all);
        assert!(Arc::ptr_eq(&store.actor_cells(&actor()).unwrap(), &all));

        // A mutation after undo exercises the restored reference counts too.
        store.load_state(&actor()).unwrap();
        store
            .save_state(&actor(), Value::Scalar(Scalar::ONE))
            .unwrap();
        assert!(store.actor_cells(&actor()).unwrap().contains(&shared.id()));
        store
            .set_code(&actor(), Cell::new(vec![1], vec![]).unwrap())
            .unwrap();
        assert!(!store.actor_cells(&actor()).unwrap().contains(&shared.id()));

        // Freeze, restore, and rollback must carry bytes and ownership together.
        let mut restored = ActorStore::new(StorageParams::default()).unwrap();
        restored.deploy(actor(), code, state).unwrap();
        restored
            .purchase_storage(&actor(), 1_024, 0)
            .unwrap()
            .unwrap();
        restored.push_checkpoint();
        restored
            .begin_block(restored.params.lease_duration_blocks)
            .unwrap();
        restored.freeze_expired_actors().unwrap();
        assert_accounted_graph(&restored, &CellIndex::new());
        restored
            .restore_with_cells(&actor(), &complete.into(), &mut ())
            .unwrap();
        assert_accounted_graph(&restored, &all);
        restored.pop_checkpoint_rollback();
        assert_accounted_graph(&restored, &all);
    }

    fn proof(root: CellID, source: &CellIndex, ids: &[CellID]) -> Cell {
        let mut selected = CellIndex::new();
        for id in ids {
            selected.insert(source.get(id).unwrap()).unwrap();
        }
        let envelope = CellEnvelope::new(root, selected).unwrap();
        envelope.transport_root().refs()[0]
            .as_resident()
            .unwrap()
            .clone()
    }

    #[test]
    fn freezing_prunes_one_complete_image_and_restore_does_not_duplicate_assets() {
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        let token = Value::ClearToken(ClearToken::new(Scalar::from(7u64), FLAME_FLAVOR));
        store
            .deploy(actor(), flamevm::code_cell(&[0]).unwrap(), token)
            .unwrap();
        let original = image(&store);
        let slot = &store.actors[&actor().to_hash()];
        let total = slot.to_cell().unwrap();
        assert_eq!(total.payload(), &[1]);
        assert_eq!(total.refs().len(), 2);
        assert_eq!(total.refs()[0].id(), original.id());
        let protocol = total.refs()[1].as_resident().unwrap();
        let mut fields = CellSlice::new(protocol);
        assert_eq!(fields.load_u64().unwrap(), 1);
        assert_eq!(
            fields.load_u64().unwrap(),
            slot.live.as_ref().unwrap().state_bytes
        );
        assert_eq!(
            fields.load_ref().unwrap().as_resident().unwrap().payload(),
            &[0; 4]
        );
        fields.finish().unwrap();
        let original_cells = store.actor_cells(&actor()).unwrap();
        let complete = proof(
            original.id(),
            &original_cells,
            &original_cells.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        );
        freeze(&mut store);
        let frozen = image(&store);
        assert!(frozen.is_pruned());
        assert!(frozen.refs().is_empty());
        let frozen_total = store.actors[&actor().to_hash()].to_cell().unwrap();
        assert_eq!(frozen_total.payload(), &[1]);
        assert_eq!(frozen_total.refs().len(), 2);
        assert_eq!(frozen_total.refs()[0].id(), frozen.id());
        assert_eq!(frozen_total.refs()[1].id(), protocol.id());
        assert_eq!(frozen.hash(0).unwrap(), original.id());
        assert_eq!(frozen.depth(0).unwrap(), original.depth(0).unwrap());
        assert!(store.actor_cells(&actor()).unwrap().is_empty());
        assert!(matches!(
            store.load_code(&actor()),
            Err(VMError::ActorFrozen)
        ));
        let info = store.actor_info(&actor(), 0).unwrap();
        assert!(info.frozen);
        assert_eq!(info.root, frozen.id());
        assert_eq!(info.code_root, None);
        assert_eq!(info.state_root, None);

        store
            .restore_with_cells(&actor(), &complete.clone().into(), &mut ())
            .unwrap();
        assert!(!store.is_frozen(&actor()).unwrap());
        assert_eq!(image(&store).id(), original.id());
        assert!(matches!(
            store.validate_actor_storage(&actor(), 0),
            Err(VMError::StorageCapacityExceeded)
        ));
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        store.validate_actor_storage(&actor(), 0).unwrap();
        let owned = store.load_state(&actor()).unwrap();
        assert!(matches!(&owned, Value::ClearToken(t) if t.qty() == Scalar::from(7u64)));
        assert!(matches!(
            store.load_state(&actor()),
            Err(VMError::ActorEmpty)
        ));
        assert!(matches!(
            store.restore_with_cells(&actor(), &complete.into(), &mut ()),
            Err(VMError::ActorEmpty)
        ));
        store.save_state(&actor(), owned).unwrap();
    }

    #[test]
    fn successive_partial_restores_merge_without_erasing_resident_branches() {
        let left = Cell::new(vec![1; 10], vec![]).unwrap();
        let right = Cell::new(vec![2; 10], vec![]).unwrap();
        let data = Cell::new(vec![], vec![left.clone().into(), right.clone().into()]).unwrap();
        let value = Value::Cell(data.clone().into());
        let value_root = value.to_cell().unwrap();
        let code = flamevm::code_cell(&[0]).unwrap();
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store.deploy(actor(), code.clone(), value).unwrap();
        let root = image(&store);
        let all = store.actor_cells(&actor()).unwrap();
        let left_proof = proof(
            root.id(),
            &all,
            &[root.id(), code.id(), value_root.id(), data.id(), left.id()],
        );
        let right_proof = proof(
            root.id(),
            &all,
            &[root.id(), code.id(), value_root.id(), data.id(), right.id()],
        );
        freeze(&mut store);

        store.push_checkpoint();
        store
            .restore_with_cells(&actor(), &left_proof.clone().into(), &mut ())
            .unwrap();
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        store.validate_actor_storage(&actor(), 0).unwrap();
        store.pop_checkpoint_commit();
        assert_eq!(image(&store).id(), root.id());
        let mut first = store.actor_cells(&actor()).unwrap().as_ref().clone();
        assert_accounted_graph(&store, &first);
        let first_usage = store.actor_usage(&actor()).unwrap();
        assert!(read_cell(&mut first, &data.refs()[0]).is_ok());
        assert!(
            matches!(read_cell(&mut first, &data.refs()[1].to_unloaded()),
            Err(CellError::MissingCell(id)) if id == right.id())
        );

        store
            .restore_with_cells(&actor(), &right_proof.into(), &mut ())
            .unwrap();
        store
            .restore_with_cells(&actor(), &left_proof.into(), &mut ())
            .unwrap();
        let mut merged = store.actor_cells(&actor()).unwrap().as_ref().clone();
        assert!(read_cell(&mut merged, &data.refs()[0].to_unloaded()).is_ok());
        assert!(read_cell(&mut merged, &data.refs()[1].to_unloaded()).is_ok());
        assert_eq!(merged.id().unwrap(), all.id().unwrap());
        assert_eq!(image(&store).id(), root.id());
        assert_accounted_graph(&store, &all);
        assert_eq!(
            store.actor_usage(&actor()).unwrap(),
            first_usage + right.record_size() as u64
        );
    }

    #[test]
    fn restore_preserves_older_pruning_and_refreeze_reuses_its_boundary() {
        let old_cut = Cell::new(vec![42], vec![]).unwrap().prune(1).unwrap();
        let code = Cell::new(vec![0], vec![old_cut.clone().into()]).unwrap();
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(actor(), code, Value::Scalar(Scalar::ONE))
            .unwrap();
        let root = image(&store);
        assert_eq!(root.level(), 1);
        assert_ne!(root.hash(0).unwrap(), root.id());
        let all = store.actor_cells(&actor()).unwrap();
        let complete = proof(
            root.id(),
            &all,
            &all.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        );
        freeze(&mut store);
        let frozen = image(&store);
        assert_eq!(frozen.level(), 2);
        assert_eq!(frozen.hash(1).unwrap(), root.id());
        store
            .restore_with_cells(&actor(), &complete.into(), &mut ())
            .unwrap();
        assert_eq!(image(&store).commitment(), root.commitment());
        let stored_cut = store
            .actor_cells(&actor())
            .unwrap()
            .get(&old_cut.id())
            .unwrap();
        assert_eq!(stored_cut.commitment(), old_cut.commitment());
        assert!(stored_cut.is_pruned());
        freeze(&mut store);
        assert_eq!(image(&store).commitment(), frozen.commitment());
    }

    #[test]
    fn restore_authenticates_the_factual_snapshot_not_only_its_semantic_hash() {
        let leaf = Cell::new(vec![42], vec![]).unwrap();
        let cut = leaf.prune(1).unwrap();
        let code = Cell::new(vec![0], vec![cut.into()]).unwrap();
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(actor(), code, Value::Scalar(Scalar::ONE))
            .unwrap();
        let original = image(&store);
        let replacement = Cell::new(
            vec![],
            vec![
                Cell::new(vec![0], vec![leaf.into()]).unwrap().into(),
                Value::Scalar(Scalar::ONE).to_cell().unwrap().into(),
            ],
        )
        .unwrap();
        assert_eq!(replacement.hash(0).unwrap(), original.hash(0).unwrap());
        assert_ne!(replacement.id(), original.id());
        freeze(&mut store);
        let before = store.actor_root().unwrap();
        assert!(matches!(
            store.restore_with_cells(&actor(), &replacement.into(), &mut ()),
            Err(VMError::Cell(CellError::CellCommitmentMismatch(_)))
        ));
        assert_eq!(store.actor_root().unwrap(), before);
        assert!(store.is_frozen(&actor()).unwrap());
    }

    #[test]
    fn failed_restore_and_outer_rollback_preserve_whole_image_and_storage() {
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&[0]).unwrap(),
                Value::Scalar(Scalar::ONE),
            )
            .unwrap();
        let original = image(&store);
        let all = store.actor_cells(&actor()).unwrap();
        let complete = proof(
            original.id(),
            &all,
            &all.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        );
        freeze(&mut store);
        let before = store.actor_root().unwrap();
        let pool = store.available_units();
        let forged = Cell::new(
            vec![],
            vec![
                flamevm::code_cell(&[0]).unwrap().into(),
                Value::Scalar(Scalar::from(2u64)).to_cell().unwrap().into(),
            ],
        )
        .unwrap();
        assert!(matches!(
            store.restore_with_cells(&actor(), &forged.into(), &mut ()),
            Err(VMError::Cell(CellError::CellCommitmentMismatch(_)))
        ));
        assert_eq!(store.actor_root().unwrap(), before);
        assert!(matches!(
            store.restore_with_cells(&ActorID::from([8; 32]), &complete.clone().into(), &mut ()),
            Err(VMError::ActorNotFound)
        ));
        store.push_checkpoint();
        store.push_checkpoint();
        store
            .restore_with_cells(&actor(), &complete.into(), &mut ())
            .unwrap();
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        store.pop_checkpoint_commit();
        store.pop_checkpoint_rollback();
        assert_eq!(store.actor_root().unwrap(), before);
        assert_eq!(store.available_units(), pool);
        assert!(store.is_frozen(&actor()).unwrap());
        assert!(store.actor_cells(&actor()).unwrap().is_empty());
    }

    #[test]
    fn stale_restore_or_midway_reader_failure_has_no_effect() {
        struct FailingReader(usize);
        impl CellReader for FailingReader {
            fn read(
                &mut self,
                id: CellID,
                resident: Option<&Arc<Cell>>,
            ) -> Result<Arc<Cell>, CellError> {
                if self.0 == 0 {
                    return Err(CellError::ResourceExhausted);
                }
                self.0 -= 1;
                ().read(id, resident)
            }
        }
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&[0]).unwrap(),
                Value::Scalar(Scalar::ONE),
            )
            .unwrap();
        let original = image(&store);
        let all = store.actor_cells(&actor()).unwrap();
        let complete = proof(
            original.id(),
            &all,
            &all.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        );
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        store.load_state(&actor()).unwrap();
        store
            .save_state(&actor(), Value::Scalar(Scalar::from(2u64)))
            .unwrap();
        let newer = store.actor_root().unwrap();
        assert!(matches!(
            store.restore_with_cells(&actor(), &complete.clone().into(), &mut ()),
            Err(VMError::Cell(CellError::CellCommitmentMismatch(_)))
        ));
        assert_eq!(store.actor_root().unwrap(), newer);

        let all = store.actor_cells(&actor()).unwrap();
        let root = image(&store);
        let complete = proof(
            root.id(),
            &all,
            &all.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        );
        freeze(&mut store);
        let before = store.actor_root().unwrap();
        assert!(matches!(
            store.restore_with_cells(&actor(), &complete.into(), &mut FailingReader(2)),
            Err(VMError::Cell(CellError::ResourceExhausted))
        ));
        assert_eq!(store.actor_root().unwrap(), before);
        assert!(store.is_frozen(&actor()).unwrap());
    }

    #[test]
    fn native_code_graph_survives_snapshots_and_upgrade_rollback() {
        let child = Cell::new(vec![0x1d], vec![]).unwrap();
        let pruned = Cell::new(vec![7; 80], vec![]).unwrap().prune(1).unwrap();
        let code = Cell::new(
            vec![0xa6, 0xa7],
            vec![child.clone().into(), pruned.clone().into()],
        )
        .unwrap();
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store.deploy(actor(), code.clone(), empty_state()).unwrap();
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        let before = store.actor_root().unwrap();
        let info = store.actor_info(&actor(), 0).unwrap();
        assert_eq!(info.code_size, code.payload().len() as u64);
        let bytes = info.code.unwrap().encode();
        let mut gas = u64::MAX;
        let mut envelope = CellEnvelope::decode(&bytes, bytes.len(), &mut gas).unwrap();
        assert_eq!(envelope.root(), code.id());
        assert!(envelope.cells().contains(&child.id()));
        assert!(envelope.cells().contains(&pruned.id()));
        let recovered = envelope
            .cells()
            .get(&code.id())
            .unwrap()
            .load_graph(&mut envelope)
            .unwrap();
        let recovered_pruned = recovered.refs()[1].as_resident().unwrap();
        assert!(recovered_pruned.is_pruned());
        assert_eq!(recovered_pruned.commitment(), pruned.commitment());
        store.push_checkpoint();
        store.set_code(&actor(), child).unwrap();
        assert_ne!(store.actor_root().unwrap(), before);
        store.pop_checkpoint_rollback();
        assert_eq!(store.actor_root().unwrap(), before);
        assert_eq!(store.load_code(&actor()).unwrap().id(), recovered.id());
    }

    #[test]
    fn canonical_actor_root_vector() {
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0x1d]).unwrap(),
                Value::Scalar(Scalar::from(42u64)),
            )
            .unwrap();
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        let graph = store.stored_actor(&actor()).unwrap();
        let root = graph.cells.get(&graph.root).unwrap();
        assert_eq!(root.payload(), &[1]);
        assert_eq!(root.refs().len(), 2);
        let protocol = graph.cells.get(&root.refs()[1].id()).unwrap();
        assert_eq!(
            protocol.payload(),
            [&1u64.to_le_bytes()[..], &59u64.to_le_bytes()[..]].concat()
        );
        assert_eq!(protocol.refs().len(), 1);
        let leases = graph.cells.get(&protocol.refs()[0].id()).unwrap();
        assert_eq!(leases.payload(), &1u32.to_le_bytes());
        assert_eq!(leases.refs().len(), 1);
        let image = graph.cells.get(&root.refs()[0].id()).unwrap();
        assert!(image.payload().is_empty());
        assert_eq!(image.refs().len(), 2);
        assert_eq!(image.refs()[0].id(), code_root(&[0x1d]));
        assert_eq!(
            image.refs()[1].id(),
            state_root(&Value::Scalar(Scalar::from(42u64)))
        );
        let before = store.actor_root().unwrap();
        store.purchase_storage(&actor(), 1_024, 1).unwrap().unwrap();
        assert_ne!(before, store.actor_root().unwrap());
    }

    #[test]
    fn actor_admission_reserves_a_level_for_whole_image_freezing() {
        let dict = Dict::from_values(vec![Value::Scalar(Scalar::from(7u64))]);
        let root = dict.to_cell().unwrap();
        let trie = read_cell(&mut (), &root.refs()[0]).unwrap();
        let root = Cell::new(
            root.payload().to_vec(),
            vec![trie.prune(15).unwrap().into()],
        )
        .unwrap();
        let state = Value::Dict(Dict::from_trusted_cell(&root, &mut ()).unwrap());
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        assert!(matches!(
            store.deploy(actor(), flamevm::code_cell(&vec![0]).unwrap(), state),
            Err(VMError::Cell(CellError::InvalidLevel))
        ));
        assert!(!store.exists(&actor()));
    }

    #[test]
    fn last_content_level_freezes_and_level_exhaustion_rejects_mutations_atomically() {
        let cut = Cell::new(vec![7], vec![]).unwrap().prune(14).unwrap();
        let code = Cell::new(vec![0], vec![cut.into()]).unwrap();
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(actor(), code, Value::Scalar(Scalar::ONE))
            .unwrap();
        let original = image(&store);
        assert_eq!(original.level(), 14);
        let all = store.actor_cells(&actor()).unwrap();
        let complete = proof(
            original.id(),
            &all,
            &all.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        );
        freeze(&mut store);
        let frozen = image(&store);
        assert_eq!(frozen.level(), 15);
        assert_eq!(frozen.hash(14).unwrap(), original.id());
        store
            .restore_with_cells(&actor(), &complete.into(), &mut ())
            .unwrap();
        freeze(&mut store);
        assert_eq!(image(&store).commitment(), frozen.commitment());

        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&[0]).unwrap(),
                Value::Scalar(Scalar::ONE),
            )
            .unwrap();
        let forbidden = Cell::new(vec![8], vec![]).unwrap().prune(15).unwrap();
        let code = Cell::new(vec![0], vec![forbidden.clone().into()]).unwrap();
        let before = store.actor_root().unwrap();
        assert!(matches!(
            store.set_code(&actor(), code),
            Err(VMError::Cell(CellError::InvalidLevel))
        ));
        assert_eq!(store.actor_root().unwrap(), before);
        let state = Value::Cell(forbidden.into());
        assert!(matches!(
            store.replay_save(&actor(), state.clone(), 0),
            Err(VMError::Cell(CellError::InvalidLevel))
        ));
        assert_eq!(store.actor_root().unwrap(), before);
        store.load_state(&actor()).unwrap();
        assert!(matches!(
            store.save_state(&actor(), state),
            Err(VMError::Cell(CellError::InvalidLevel))
        ));
        assert_eq!(store.actor_root().unwrap(), before);
        assert!(matches!(
            store.load_state(&actor()),
            Err(VMError::ActorEmpty)
        ));
    }

    #[test]
    fn execution_body_scope_is_shared_and_rollback_restores_it() {
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                Value::Scalar(Scalar::from(42u64)),
            )
            .unwrap();
        let before = store.actor_cells(&actor()).unwrap();
        assert!(Arc::ptr_eq(&before, &store.actor_cells(&actor()).unwrap()));
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        assert!(Arc::ptr_eq(&before, &store.actor_cells(&actor()).unwrap()));
        let archive = store.stored_actor(&actor()).unwrap();
        assert!(archive.cells.get(&archive.root).is_some());
        assert!(before.get(&archive.root).is_none());

        store.push_checkpoint();
        store.load_state(&actor()).unwrap();
        store
            .save_state(&actor(), Value::Scalar(Scalar::from(43u64)))
            .unwrap();
        let after = store.actor_cells(&actor()).unwrap();
        assert!(!Arc::ptr_eq(&before, &after));
        assert!(
            after
                .get(&state_root(&Value::Scalar(Scalar::from(43u64))))
                .is_some()
        );
        store.pop_checkpoint_rollback();
        assert!(Arc::ptr_eq(&before, &store.actor_cells(&actor()).unwrap()));
    }

    #[test]
    fn warm_and_cold_storage_reads_have_identical_public_values() {
        let token = flamevm::Token::cleartext(Scalar::from(7u64), FLAME_FLAVOR).unwrap();
        assert!(token.qty().assignment().is_some());
        let mut warm = ActorStore::new(StorageParams::default()).unwrap();
        warm.deploy(
            actor(),
            flamevm::code_cell(&vec![0]).unwrap(),
            Value::Token(token),
        )
        .unwrap();
        let mut cold = warm.clone();
        let live = cold
            .actors
            .get_mut(&actor().to_hash())
            .unwrap()
            .live
            .as_mut()
            .unwrap();
        live.code = None;
        live.state = None;
        assert_eq!(warm.actor_root().unwrap(), cold.actor_root().unwrap());
        let warm_state = warm.load_state(&actor()).unwrap();
        let cold_state = cold.load_state(&actor()).unwrap();
        assert_eq!(state_root(&warm_state), state_root(&cold_state));
        for state in [warm_state, cold_state] {
            let Value::Token(token) = state else {
                panic!("expected token");
            };
            assert_eq!(token.qty().assignment(), None);
            assert_eq!(token.flv().assignment(), None);
        }
        assert!(matches!(
            warm.load_state(&actor()),
            Err(VMError::ActorEmpty)
        ));
        assert!(matches!(
            cold.load_state(&actor()),
            Err(VMError::ActorEmpty)
        ));
    }

    #[test]
    fn actor_info_reads_public_cells_without_checkout_or_cached_witnesses() {
        let token = flamevm::Token::cleartext(Scalar::from(7u64), FLAME_FLAVOR).unwrap();
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                Value::Token(token),
            )
            .unwrap();
        let root_before = store.actor_root().unwrap();
        for _ in 0..2 {
            let info = store.actor_info(&actor(), 0).unwrap();
            assert_eq!(
                info.code.as_ref().map(CellEnvelope::root),
                Some(code_root(&[0]))
            );
            let mut envelope = info.state.unwrap();
            let root = envelope.cells().get(&envelope.root()).unwrap();
            let Value::Token(token) = Value::from_cell(&root, &mut envelope).unwrap() else {
                panic!("expected a public token");
            };
            assert_eq!(token.qty().assignment(), None);
            assert_eq!(token.flv().assignment(), None);
        }
        assert_eq!(store.actor_root().unwrap(), root_before);
        assert!(store.checked_out.is_empty());

        // Cached code/state must not substitute for absent committed bodies.
        let live = store
            .actors
            .get_mut(&actor().to_hash())
            .unwrap()
            .live
            .as_mut()
            .unwrap();
        assert!(live.code.is_some() && live.state.is_some());
        live.retained.cells = Arc::new(CellIndex::new());
        let info = store.actor_info(&actor(), 0).unwrap();
        assert!(info.code.is_none() && info.state.is_none());
    }

    #[test]
    fn actor_info_preserves_unloaded_state_references() {
        let mut state = Dict::new();
        state.insert(Scalar::ZERO, Value::Scalar(Scalar::ONE));
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                Value::Dict(state),
            )
            .unwrap();
        let live = store
            .actors
            .get_mut(&actor().to_hash())
            .unwrap()
            .live
            .as_mut()
            .unwrap();
        let mut resident = CellIndex::new();
        resident
            .insert(
                live.retained
                    .cells
                    .get(&live.child(0).unwrap().id())
                    .unwrap(),
            )
            .unwrap();
        resident
            .insert(
                live.retained
                    .cells
                    .get(&live.child(1).unwrap().id())
                    .unwrap(),
            )
            .unwrap();
        live.retained.cells = Arc::new(resident);
        let info = store.actor_info(&actor(), 0).unwrap();
        assert_eq!(
            info.code.as_ref().map(CellEnvelope::root),
            Some(code_root(&[0]))
        );
        let mut envelope = info.state.unwrap();
        assert_eq!(Some(envelope.root()), info.state_root);
        assert_eq!(envelope.cells().len(), 1);
        let root = envelope.cells().get(&envelope.root()).unwrap();
        assert!(matches!(
            Value::from_cell(&root, &mut envelope),
            Err(CellError::MissingCell(_))
        ));
    }

    fn small_params() -> StorageParams {
        StorageParams {
            unit_bytes: 128,
            initial_pool_units: 10,
            lease_duration_blocks: 2,
            issued_units_per_block: 1,
            minimum_lease_units: 1,
            minimum_remaining_units: 1,
            lease_record_bytes: 2,
            initial_price_sparks_per_unit: 3,
        }
    }

    fn nested_nonportable_state() -> Value {
        let mut inner = Dict::new();
        inner.insert(
            Scalar::ZERO,
            Value::ClearToken(ClearToken::new(Scalar::from(-1i64), FLAME_FLAVOR)),
        );
        let mut outer = Dict::new();
        outer.insert(Scalar::ZERO, Value::Dict(inner));
        Value::Dict(outer)
    }

    #[test]
    fn actor_state_boundaries_reject_nested_nonportable_dicts() {
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        assert!(matches!(
            store.deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                nested_nonportable_state()
            ),
            Err(VMError::NonPortableInState)
        ));

        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                empty_state(),
            )
            .unwrap();
        store.load_state(&actor()).unwrap();
        assert!(matches!(
            store.save_state(&actor(), nested_nonportable_state()),
            Err(VMError::NonPortableInState)
        ));
        assert!(matches!(
            store.load_state(&actor()),
            Err(VMError::ActorEmpty)
        ));
    }

    #[test]
    fn quote_rounding_and_pool_boundaries_are_exact() {
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                empty_state(),
            )
            .unwrap();
        let quote = store.quote_storage(&actor(), 1_024, 10).unwrap().unwrap();
        assert_eq!(quote.fee_sparks, Scalar::from(1_000_007_630u64));
        assert_eq!(quote.expiry_height, 52_510);
        let params = StorageParams::default();
        let largest =
            (params.initial_pool_units - params.minimum_remaining_units) * params.unit_bytes;
        assert_eq!(largest, 134_216_704);
        assert_eq!(
            store
                .quote_storage(&actor(), largest, 0)
                .unwrap()
                .unwrap()
                .fee_sparks,
            Scalar::from(17_179_738_112_000_000_000u64)
        );
        assert_eq!(
            store
                .quote_storage(&actor(), params.initial_pool_units * params.unit_bytes, 0,)
                .unwrap(),
            None
        );

        let params = small_params();
        let mut store = ActorStore::new(params).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                empty_state(),
            )
            .unwrap();
        assert_eq!(store.quote_storage(&actor(), 0, 0).unwrap(), None);
        assert_eq!(store.quote_storage(&actor(), 63, 0).unwrap(), None);
        assert_eq!(
            store
                .quote_storage(&actor(), 9 * params.unit_bytes, 0)
                .unwrap()
                .unwrap()
                .fee_sparks,
            Scalar::from(270u64)
        );
        assert_eq!(
            store
                .quote_storage(&actor(), 10 * params.unit_bytes, 0)
                .unwrap(),
            None
        );
        store
            .purchase_storage(&actor(), 9 * params.unit_bytes, 0)
            .unwrap()
            .unwrap();
        assert_eq!(store.available_units(), 1);
        assert_eq!(
            store.quote_storage(&actor(), params.unit_bytes, 0).unwrap(),
            None
        );
        store.assert_supply(0).unwrap();
    }

    #[test]
    fn leases_coalesce_expire_and_freeze_at_exact_heights() {
        // Units of 256 bytes: one unit has to hold the actor alone, a 56-byte
        // scalar state included.
        let params = StorageParams {
            unit_bytes: 256,
            ..small_params()
        };
        let state = Value::Scalar(Scalar::from(7u64));
        let mut store = ActorStore::new(params).unwrap();
        store
            .deploy(actor(), flamevm::code_cell(&vec![0]).unwrap(), state)
            .unwrap();
        let base_usage = store.actor_usage(&actor()).unwrap();

        let first = store
            .purchase_storage(&actor(), params.unit_bytes, 0)
            .unwrap()
            .unwrap();
        let second = store
            .purchase_storage(&actor(), 2 * params.unit_bytes, 0)
            .unwrap()
            .unwrap();
        assert_eq!(
            (first.fee_sparks, first.expiry_height),
            (Scalar::from(4u64), 2)
        );
        assert_eq!(
            (second.fee_sparks, second.expiry_height),
            (Scalar::from(9u64), 2)
        );
        assert_eq!(
            store.actors[&actor().to_hash()].leases,
            BTreeMap::from([(2, 3)])
        );
        assert_eq!(store.actor_usage(&actor()).unwrap(), base_usage + 2);
        assert_eq!(store.actor_capacity(&actor(), 1).unwrap(), 768);
        assert_eq!(store.actor_capacity(&actor(), 2).unwrap(), 0);

        let third = store
            .purchase_storage(&actor(), params.unit_bytes, 1)
            .unwrap()
            .unwrap();
        assert_eq!(
            (third.fee_sparks, third.expiry_height),
            (Scalar::from(5u64), 3)
        );
        assert_eq!(
            store.actors[&actor().to_hash()].leases,
            BTreeMap::from([(2, 3), (3, 1)])
        );
        assert_eq!(store.actor_usage(&actor()).unwrap(), base_usage + 4);
        assert_eq!(store.actor_capacity(&actor(), 2).unwrap(), 256);

        store.begin_block(1).unwrap();
        store.begin_block(2).unwrap();
        assert_eq!(store.available_units(), 11);
        assert_eq!(
            store.actors[&actor().to_hash()].leases,
            BTreeMap::from([(3, 1)])
        );
        assert_eq!(store.actor_capacity(&actor(), 2).unwrap(), 256);
        store.assert_supply(2).unwrap();

        store.begin_block(3).unwrap();
        assert!(matches!(
            store.actor_capacity(&actor(), 3),
            Err(VMError::ActorPendingDestruction)
        ));
        store.freeze_expired_actors().unwrap();
        assert!(store.exists(&actor()));
        assert_eq!(
            store.actors[&actor().to_hash()]
                .live
                .as_ref()
                .unwrap()
                .root
                .is_pruned(),
            true
        );
        assert_eq!(store.actor_usage(&actor()).unwrap(), 0);
        assert!(store.load_state(&actor()).is_err());
        assert_eq!(store.available_units(), 13);
        store.assert_supply(3).unwrap();
    }

    #[test]
    fn nested_purchase_commit_is_undone_by_outer_rollback() {
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        let other = ActorID::from([8; 32]);
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                empty_state(),
            )
            .unwrap();
        store
            .deploy(
                other.clone(),
                flamevm::code_cell(&vec![0]).unwrap(),
                empty_state(),
            )
            .unwrap();
        let before_pool = store.available_units();
        let before_root = store.actor_root().unwrap();

        store.push_checkpoint();
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        store.push_checkpoint();
        store.purchase_storage(&other, 2_048, 0).unwrap().unwrap();
        store.pop_checkpoint_commit();
        assert_eq!(store.available_units(), before_pool - 3);

        store.pop_checkpoint_rollback();
        assert_eq!(store.available_units(), before_pool);
        assert_eq!(store.actor_root().unwrap(), before_root);
        assert_eq!(store.actor_capacity(&actor(), 0).unwrap(), 0);
        assert_eq!(store.actor_capacity(&other, 0).unwrap(), 0);
        store.assert_supply(0).unwrap();
    }

    #[test]
    fn nested_expiry_and_freezing_commit_is_undone_by_outer_rollback() {
        let params = small_params();
        let mut store = ActorStore::new(params).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                empty_state(),
            )
            .unwrap();
        store
            .purchase_storage(&actor(), params.unit_bytes, 0)
            .unwrap()
            .unwrap();
        let before_pool = store.available_units();
        let before_root = store.actor_root().unwrap();
        let before_expiries = store.expiries.clone();

        store.push_checkpoint();
        store.begin_block(1).unwrap();
        store.begin_block(2).unwrap();
        store.push_checkpoint();
        store.freeze_expired_actors().unwrap();
        store.pop_checkpoint_commit();
        assert!(store.exists(&actor()));
        assert!(store.load_state(&actor()).is_err());

        store.pop_checkpoint_rollback();
        assert!(store.exists(&actor()));
        assert_eq!(store.available_units(), before_pool);
        assert_eq!(store.actor_root().unwrap(), before_root);
        assert_eq!(store.expiries, before_expiries);
        assert_eq!(
            store.actor_capacity(&actor(), 0).unwrap(),
            params.unit_bytes
        );
        store.assert_supply(0).unwrap();
    }

    #[test]
    fn expiry_recycles_without_redeploying_tombstone() {
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                empty_state(),
            )
            .unwrap();
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        store.load_state(&actor()).unwrap();
        assert_eq!(store.commit_tx_destructions(), vec![actor()]);
        assert!(matches!(
            store.deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                empty_state()
            ),
            Err(VMError::ActorAlreadyExists)
        ));
        store
            .begin_block(StorageParams::default().lease_duration_blocks)
            .unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                empty_state(),
            )
            .unwrap();
    }

    #[test]
    fn expiry_index_is_checked_against_committed_leases() {
        let mut store = ActorStore::new(StorageParams::default()).unwrap();
        store
            .deploy(
                actor(),
                flamevm::code_cell(&vec![0]).unwrap(),
                empty_state(),
            )
            .unwrap();
        store.purchase_storage(&actor(), 1_024, 0).unwrap().unwrap();
        store.expiries.clear();
        assert_eq!(
            store.assert_supply(0),
            Err(StorageError::ExpiryIndexInvariant)
        );
    }

    #[test]
    fn the_actor_root_is_kept_from_the_actors_touched_only() {
        let params = small_params();
        let mut store = ActorStore::new(params).unwrap();
        // The root equals one built from every actor, and only the actors touched since the last were built again.
        let check = |store: &mut ActorStore, touched: usize, what: &str| {
            let root = store.actor_root().unwrap();
            assert_eq!(root, store.rebuilt_actor_root().unwrap(), "{what}");
            assert_eq!(store.root.updated, touched, "{what}: entries built");
            root
        };
        let ids: Vec<_> = (1..=6u8).map(|n| ActorID::from([n; 32])).collect();
        let code = || flamevm::code_cell(&vec![0]).unwrap();
        for id in &ids {
            store.deploy(id.clone(), code(), empty_state()).unwrap();
        }
        check(&mut store, 6, "deployed");
        check(&mut store, 0, "nothing since");

        store
            .purchase_storage(&ids[0], params.unit_bytes, 0)
            .unwrap()
            .unwrap();
        check(&mut store, 1, "a lease bought");
        store.load_state(&ids[1]).unwrap();
        store
            .save_state(&ids[1], Value::Scalar(Scalar::from(7u64)))
            .unwrap();
        let before = check(&mut store, 1, "a state saved");

        store.push_checkpoint();
        store
            .purchase_storage(&ids[2], params.unit_bytes, 0)
            .unwrap()
            .unwrap();
        store.push_checkpoint();
        store
            .purchase_storage(&ids[3], params.unit_bytes, 0)
            .unwrap()
            .unwrap();
        store.pop_checkpoint_commit();
        check(&mut store, 2, "two leases bought");
        store.pop_checkpoint_rollback();
        assert_eq!(check(&mut store, 2, "rolled back"), before);

        store.begin_block(1).unwrap();
        store.begin_block(2).unwrap();
        check(&mut store, 1, "a lease run out");
        store.freeze_expired_actors().unwrap();
        check(&mut store, 1, "frozen");

        store.load_state(&ids[4]).unwrap();
        assert_eq!(store.commit_tx_destructions(), vec![ids[4].clone()]);
        check(&mut store, 1, "destroyed");
        store.replay_destroy(&ids[5]).unwrap();
        let before = check(&mut store, 1, "destroyed in replay");
        assert_eq!(store.actors.len(), 4);

        store.push_outer_checkpoint();
        let new = ActorID::from([9; 32]);
        store.deploy(new, code(), empty_state()).unwrap();
        let undo = store.take_outer_checkpoint();
        check(&mut store, 1, "deployed in a block");
        store.apply_undo(undo);
        assert_eq!(check(&mut store, 1, "the block undone"), before);
    }
}
