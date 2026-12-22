//! Where a chain's actors are kept as of its last checkpoint, read as the chain needs them.
//!
//! A [`crate::Blockchain`] holds in memory only the actors touched since its last checkpoint; it reads any other
//! from its base, and checks what it reads against the actor trie its header commits to. A checkpoint
//! ([`crate::Blockchain::take_checkpoint`]) gives what to write to the base to bring it up to the chain;
//! [`crate::Blockchain::checkpointed`] tells the chain it is written.
//!
//! Clones of a chain share its base. A base must only move to a state every chain still in use descends from: each
//! one holds what it changed since the base it started from, and reads the rest from the base as it is now.

use std::fmt;

/// A base that could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseError(pub String);

impl fmt::Display for BaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the actor base failed: {}", self.0)
    }
}

impl std::error::Error for BaseError {}

/// An actor's leases ending at one height: each actor's id and its units, in order of id.
pub type ExpiryBucket = Vec<([u8; 32], u64)>;

/// The actors as of the last checkpoint written.
pub trait ActorBase: Send + Sync {
    /// The envelope of actor `id`'s cells, as a checkpoint wrote it; none if there is no such actor.
    ///
    /// # Errors
    ///
    /// If the base cannot be read.
    fn actor(&self, id: &[u8; 32]) -> Result<Option<Vec<u8>>, BaseError>;

    /// The record ([`cells::Cell::encode_record`]) of a cell of the actor trie, by its id.
    ///
    /// # Errors
    ///
    /// If the base cannot be read.
    fn cell(&self, id: &[u8; 32]) -> Result<Option<Vec<u8>>, BaseError>;

    /// Each actor in order of id, with its envelope, handed to `visit` until it returns `false`.
    ///
    /// # Errors
    ///
    /// If the base cannot be read.
    fn actors(&self, visit: &mut dyn FnMut([u8; 32], &[u8]) -> bool) -> Result<(), BaseError>;

    /// Each height some lease ends at, in order, with its bucket.
    ///
    /// # Errors
    ///
    /// If the base cannot be read.
    fn expiries(&self) -> Result<Vec<(u64, ExpiryBucket)>, BaseError>;
}

/// The base of a chain that has written no checkpoint: no actor.
#[derive(Clone, Copy, Debug, Default)]
pub struct Empty;

impl ActorBase for Empty {
    fn actor(&self, _: &[u8; 32]) -> Result<Option<Vec<u8>>, BaseError> {
        Ok(None)
    }

    fn cell(&self, _: &[u8; 32]) -> Result<Option<Vec<u8>>, BaseError> {
        Ok(None)
    }

    fn actors(&self, _: &mut dyn FnMut([u8; 32], &[u8]) -> bool) -> Result<(), BaseError> {
        Ok(())
    }

    fn expiries(&self) -> Result<Vec<(u64, ExpiryBucket)>, BaseError> {
        Ok(Vec::new())
    }
}

/// A base in memory, written from checkpoints, counting what is read from it. For tests.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct MemoryBase {
    pub(crate) tables: std::sync::Mutex<Tables>,
}

#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub(crate) struct Tables {
    pub(crate) actors: std::collections::BTreeMap<[u8; 32], Vec<u8>>,
    pub(crate) cells: std::collections::BTreeMap<[u8; 32], Vec<u8>>,
    pub(crate) expiries: std::collections::BTreeMap<u64, ExpiryBucket>,
    /// The ids of the actors read one by one, in the order read.
    pub(crate) read: Vec<[u8; 32]>,
    /// How many times every actor was read.
    pub(crate) scanned: usize,
}

#[cfg(test)]
impl MemoryBase {
    /// Writes `checkpoint` over what it holds.
    pub(crate) fn write(&self, checkpoint: &crate::Checkpoint) {
        let mut tables = self.tables.lock().unwrap();
        for (id, envelope) in &checkpoint.actors {
            match envelope {
                Some(envelope) => tables.actors.insert(*id, envelope.clone()),
                None => tables.actors.remove(id),
            };
        }
        for (id, record) in &checkpoint.cells {
            tables.cells.insert(*id, record.clone());
        }
        for (height, bucket) in &checkpoint.expiries {
            if bucket.is_empty() {
                tables.expiries.remove(height);
            } else {
                tables.expiries.insert(*height, bucket.clone());
            }
        }
    }

    /// The ids read one by one since the last call.
    pub(crate) fn take_read(&self) -> Vec<[u8; 32]> {
        std::mem::take(&mut self.tables.lock().unwrap().read)
    }
}

#[cfg(test)]
impl ActorBase for MemoryBase {
    fn actor(&self, id: &[u8; 32]) -> Result<Option<Vec<u8>>, BaseError> {
        let mut tables = self.tables.lock().unwrap();
        tables.read.push(*id);
        Ok(tables.actors.get(id).cloned())
    }

    fn cell(&self, id: &[u8; 32]) -> Result<Option<Vec<u8>>, BaseError> {
        Ok(self.tables.lock().unwrap().cells.get(id).cloned())
    }

    fn actors(&self, visit: &mut dyn FnMut([u8; 32], &[u8]) -> bool) -> Result<(), BaseError> {
        let tables = {
            let mut tables = self.tables.lock().unwrap();
            tables.scanned += 1;
            tables.actors.clone()
        };
        for (id, envelope) in &tables {
            if !visit(*id, envelope) {
                break;
            }
        }
        Ok(())
    }

    fn expiries(&self) -> Result<Vec<(u64, ExpiryBucket)>, BaseError> {
        Ok(self
            .tables
            .lock()
            .unwrap()
            .expiries
            .iter()
            .map(|(height, bucket)| (*height, bucket.clone()))
            .collect())
    }
}
