//! The history the chain does not keep.
//!
//! A `Blockchain` keeps roots and an accumulator; it forgets which transaction created which contract, and it never
//! knew which predicate locked it. A wallet needs both. These indexes are that memory, kept in the node's database:
//! each block writes its records in the write that commits the block. Bulky bytes (effect logs, contracts, notes,
//! origins) are kept once each, by their hash, in a table of their own: a [`Blob`] names one.

pub mod outputindex;
pub mod txindex;

use sha2::{Digest, Sha256};

use crate::db::{DbError, Read, Table, Write};

pub use outputindex::{Origin, OutputRecord, Position, SpendRecord, Touch, TxContracts};
pub use txindex::TxRecord;

/// The table of blobs, by their hash.
const BLOBS: Table = Table("blobs");

/// Bytes kept in the database once, by their SHA-256.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blob(pub [u8; 32]);

impl Blob {
    /// Keeps `bytes`, once however often they are put, and names them.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn put(write: &mut impl Write, bytes: &[u8]) -> Result<Blob, DbError> {
        let blob = Blob(Sha256::digest(bytes).into());
        if write.get(BLOBS, &blob.0)?.is_none() {
            write.put(BLOBS, &blob.0, bytes)?;
        }
        Ok(blob)
    }

    /// The bytes it names.
    ///
    /// # Errors
    ///
    /// If the database fails, or has no such bytes, which it never deletes.
    pub fn get(self, read: &impl Read) -> Result<Vec<u8>, DbError> {
        read.get(BLOBS, &self.0)?
            .ok_or_else(|| DbError::malformed("blob name, of bytes the database does not have"))
    }
}

/// A record's bytes, being written.
#[derive(Default)]
pub(crate) struct Encoder(Vec<u8>);

impl Encoder {
    pub(crate) fn u32(mut self, value: u32) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }

    pub(crate) fn u64(mut self, value: u64) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }

    pub(crate) fn bytes32(mut self, value: &[u8; 32]) -> Self {
        self.0.extend_from_slice(value);
        self
    }

    /// A compressed point: a predicate.
    pub(crate) fn point(mut self, value: &[u8; flamevm::POINT_LEN]) -> Self {
        self.0.extend_from_slice(value);
        self
    }

    /// Bytes of any length, after it.
    pub(crate) fn sized(self, value: &[u8]) -> Self {
        let mut this = self.u32(u32::try_from(value.len()).expect("a record part under 4 GiB"));
        this.0.extend_from_slice(value);
        this
    }

    pub(crate) fn option<T>(
        mut self,
        value: Option<T>,
        then: impl FnOnce(Self, T) -> Self,
    ) -> Self {
        match value {
            None => {
                self.0.push(0);
                self
            }
            Some(value) => {
                self.0.push(1);
                then(self, value)
            }
        }
    }

    pub(crate) fn ids(self, ids: &[[u8; 32]]) -> Self {
        let mut this = self.u32(u32::try_from(ids.len()).expect("under 4 Gi ids"));
        for id in ids {
            this = this.bytes32(id);
        }
        this
    }

    pub(crate) fn done(self) -> Vec<u8> {
        self.0
    }
}

/// A record's bytes, being read; each part `None` if they run out or are not what [`Encoder`] wrote.
pub(crate) struct Decoder<'a>(pub(crate) &'a [u8]);

impl<'a> Decoder<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(taken)
    }

    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    pub(crate) fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }

    pub(crate) fn bytes32(&mut self) -> Option<[u8; 32]> {
        self.take(32)?.try_into().ok()
    }

    pub(crate) fn point(&mut self) -> Option<[u8; flamevm::POINT_LEN]> {
        self.take(flamevm::POINT_LEN)?.try_into().ok()
    }

    pub(crate) fn sized(&mut self) -> Option<&'a [u8]> {
        let length = usize::try_from(self.u32()?).ok()?;
        self.take(length)
    }

    pub(crate) fn option<T>(
        &mut self,
        then: impl FnOnce(&mut Self) -> Option<T>,
    ) -> Option<Option<T>> {
        match self.take(1)? {
            [0] => Some(None),
            [1] => then(self).map(Some),
            _ => None,
        }
    }

    pub(crate) fn ids(&mut self) -> Option<Vec<[u8; 32]>> {
        let count = self.u32()?;
        if count as usize > self.0.len() / 32 {
            return None;
        }
        (0..count).map(|_| self.bytes32()).collect()
    }
}
