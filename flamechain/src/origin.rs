//! What proves the transaction that created a contract to one who trusts the header of the block that ran it.
//!
//! - **The log** of the execution that created it, holding its `Output`. An internal execution's id is the log's own;
//!   an external transaction's body, its program pruned, commits to the log under the transaction's id
//!   ([`flamevm::check_log_proof`]).
//! - **The block's execution records**, pruned to this one's: under the header's effects root, they give its kind, id
//!   and place among the block's executions.
//!
//! That the header is of a block of the chain is the caller's to know: the tip's, or one the state's accumulator of
//! the blocks below holds.

use std::collections::BTreeSet;

use cells::{
    Cell, CellDecode, CellEnvelope, CellError, CellID, CellIndex, CellReader, CellRef, CellSlice,
    GasMeter, Trie,
};
use flamevm::{ContractID, ExternalTx, TxEntry, TxID, TxLog};
use std::sync::Arc;

use crate::block::sequence_cell;
use crate::{BlockHeader, ChainError, ExecutionKind, ExecutionRecord};

/// What proves the transaction that created a contract, under the header of its block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxOrigin {
    /// Its place among the block's executions.
    pub index: u32,
    /// The block's execution records, every cell off the path to this one's pruned: a `CellEnvelope`.
    pub records: Vec<u8>,
    /// Of an external transaction, its body as [`ExternalTx::log_proof`] gives it: a `CellEnvelope`.
    pub body: Option<Vec<u8>>,
    /// Its log, as `TxLog::to_envelope` encodes it.
    pub log: Vec<u8>,
}

/// A block's execution records, to prove each of its executions from.
pub struct Records(Cell);

impl Records {
    /// The records `records`, as the header's effects root commits to them.
    ///
    /// # Errors
    ///
    /// If they do not encode.
    pub fn new(records: &[ExecutionRecord]) -> Result<Self, ChainError> {
        Ok(Self(sequence_cell(records)?))
    }

    /// As [`TxOrigin::new`], of these records.
    ///
    /// # Errors
    ///
    /// If there is no execution at `index`, or a cell does not encode.
    pub fn origin(
        &self,
        index: usize,
        log: Vec<u8>,
        tx: Option<&ExternalTx>,
    ) -> Result<TxOrigin, ChainError> {
        let key = u32::try_from(index).map_err(|_| ChainError::LimitExceeded)?;
        let mut path = Path::default();
        let mut slice = CellSlice::new(&self.0);
        slice.load_u32()?;
        let trie = slice
            .load_ref()
            .map_err(|_| ChainError::CommitmentMismatch)?;
        Trie::lookup(&trie, &key.to_be_bytes(), &mut path)?
            .ok_or(ChainError::CommitmentMismatch)?;
        let pruned = Arc::new(keep_only(&self.0, &path.0)?);
        Ok(TxOrigin {
            index: key,
            records: envelope(pruned)?,
            body: tx
                .map(|tx| envelope(Arc::new(tx.log_proof()?)))
                .transpose()?,
            log,
        })
    }
}

/// An execution of a block, proven under its header.
pub struct Execution {
    /// The transaction.
    pub txid: TxID,
    /// What ran it.
    pub kind: ExecutionKind,
    /// Its place among the block's executions.
    pub index: u32,
    /// Its log.
    pub log: TxLog,
}

impl Execution {
    /// The place in its log of the `Output` of `contract`, if it created it.
    pub fn output(&self, contract: &ContractID) -> Option<usize> {
        self.log.entries().iter().position(
            |entry| matches!(entry, TxEntry::Output(created) if created.id() == *contract),
        )
    }
}

impl TxOrigin {
    /// The origin of the execution at `index` among a block's `records`, its log `log` as `TxLog::to_envelope`
    /// encodes it, and of an external transaction, the transaction `tx`.
    ///
    /// # Errors
    ///
    /// If there is no execution at `index`, or a cell does not encode.
    pub fn new(
        records: &[ExecutionRecord],
        index: usize,
        log: Vec<u8>,
        tx: Option<&ExternalTx>,
    ) -> Result<Self, ChainError> {
        Records::new(records)?.origin(index, log, tx)
    }

    /// The transaction that created `contract`, as `header` proves it, and the place of its `Output` in its log.
    ///
    /// # Errors
    ///
    /// As [`Self::execution`], and if the log creates no such contract.
    pub fn check(
        &self,
        header: &BlockHeader,
        contract: &ContractID,
    ) -> Result<(Execution, usize), ChainError> {
        let execution = self.execution(header)?;
        let output = execution
            .output(contract)
            .ok_or(ChainError::CommitmentMismatch)?;
        Ok((execution, output))
    }

    /// The execution, as `header` proves it.
    ///
    /// # Errors
    ///
    /// If anything does not decode, or is not what the header commits to.
    pub fn execution(&self, header: &BlockHeader) -> Result<Execution, ChainError> {
        let mut records = decode(&self.records)?;
        let root = records
            .cells()
            .get(&records.root())
            .ok_or(CellError::MissingCell(records.root()))?;
        if root.hash(0)? != header.effects_root {
            return Err(ChainError::CommitmentMismatch);
        }
        let mut slice = CellSlice::new(&root);
        if self.index >= slice.load_u32()? {
            return Err(ChainError::CommitmentMismatch);
        }
        let trie = slice.load_ref()?;
        slice.finish()?;
        let record = Trie::lookup(&trie, &self.index.to_be_bytes(), &mut records)?
            .ok_or(ChainError::CommitmentMismatch)?;
        let mut slice = CellSlice::new(&record);
        let kind = ExecutionKind::from_tag(slice.load_u8()?).ok_or(CellError::InvalidFormat)?;
        let txid = TxID(slice.load_bytes(32)?.try_into().expect("32 bytes"));
        slice.finish()?;

        let mut log_cells = decode(&self.log)?;
        let log_root = log_cells
            .cells()
            .get(&log_cells.root())
            .ok_or(CellError::MissingCell(log_cells.root()))?;
        let log = TxLog::from_cell(&log_root, &mut log_cells)?;
        match (kind, &self.body) {
            (ExecutionKind::External, Some(body)) => {
                let body = decode(body)?;
                let root = body
                    .cells()
                    .get(&body.root())
                    .ok_or(CellError::MissingCell(body.root()))?;
                flamevm::check_log_proof(&txid, &root, &log)
                    .map_err(|_| ChainError::CommitmentMismatch)?;
            }
            (ExecutionKind::Internal | ExecutionKind::InternalFailed, None) => {
                if TxID::from_log(log.entries()) != txid {
                    return Err(ChainError::CommitmentMismatch);
                }
            }
            _ => return Err(ChainError::CommitmentMismatch),
        }
        Ok(Execution {
            txid,
            kind,
            index: self.index,
            log,
        })
    }

    /// Its encoding: `index (4, LE) ‖ records ‖ flag (1) [‖ body] ‖ log`, each part but the index and the flag its
    /// length (4, LE) and its bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = self.proof_bytes();
        put(&mut bytes, &self.log);
        bytes
    }

    /// [`Self::to_bytes`] up to the log: what proves the log, for a store that keeps the log apart.
    pub fn proof_bytes(&self) -> Vec<u8> {
        let mut bytes = self.index.to_le_bytes().to_vec();
        put(&mut bytes, &self.records);
        match &self.body {
            None => bytes.push(0),
            Some(body) => {
                bytes.push(1);
                put(&mut bytes, body);
            }
        }
        bytes
    }

    /// One [`Self::to_bytes`] encoded, and nothing after.
    ///
    /// # Errors
    ///
    /// If it does not decode.
    pub fn from_bytes(mut bytes: &[u8]) -> Result<Self, ChainError> {
        let input = &mut bytes;
        let mut origin = Self::take_proof(input)?;
        origin.log = take_sized(input)?;
        if !input.is_empty() {
            return Err(CellError::TrailingBytes.into());
        }
        Ok(origin)
    }

    /// The origin of one [`Self::proof_bytes`], and nothing after, and the log kept apart from them.
    ///
    /// # Errors
    ///
    /// If they do not decode.
    pub fn from_proof_bytes(mut bytes: &[u8], log: Vec<u8>) -> Result<Self, ChainError> {
        let input = &mut bytes;
        let origin = Self::take_proof(input)?;
        if !input.is_empty() {
            return Err(CellError::TrailingBytes.into());
        }
        Ok(Self { log, ..origin })
    }

    /// One [`Self::proof_bytes`] taken from the front of `input`, with no log.
    fn take_proof(input: &mut &[u8]) -> Result<Self, ChainError> {
        let index = u32::from_le_bytes(take(input, 4)?.try_into().expect("4 bytes"));
        let records = take_sized(input)?;
        let body = match take(input, 1)?[0] {
            0 => None,
            1 => Some(take_sized(input)?),
            _ => return Err(CellError::InvalidFormat.into()),
        };
        Ok(Self {
            index,
            records,
            body,
            log: Vec::new(),
        })
    }
}

fn put(bytes: &mut Vec<u8>, part: &[u8]) {
    bytes.extend_from_slice(&(part.len() as u32).to_le_bytes());
    bytes.extend_from_slice(part);
}

fn take<'a>(input: &mut &'a [u8], length: usize) -> Result<&'a [u8], ChainError> {
    let (head, rest) = input
        .split_at_checked(length)
        .ok_or(CellError::InvalidFormat)?;
    *input = rest;
    Ok(head)
}

fn take_sized(input: &mut &[u8]) -> Result<Vec<u8>, ChainError> {
    let length = u32::from_le_bytes(take(input, 4)?.try_into().expect("4 bytes")) as usize;
    Ok(take(input, length)?.to_vec())
}

fn envelope(root: Arc<Cell>) -> Result<Vec<u8>, CellError> {
    Ok(CellEnvelope::new(root.id(), CellIndex::collect(root)?)?.encode())
}

struct Budget(u64);

impl GasMeter for Budget {
    fn charge(&mut self, amount: u64) -> Result<(), CellError> {
        self.0 = self
            .0
            .checked_sub(amount)
            .ok_or(CellError::ResourceExhausted)?;
        Ok(())
    }
}

fn decode(bytes: &[u8]) -> Result<CellEnvelope, CellError> {
    // Four gas per byte, as for a contract's envelope.
    let mut budget = Budget((bytes.len() as u64).saturating_mul(1024));
    CellEnvelope::decode(bytes, bytes.len(), &mut budget)
}

/// The ids of the cells a lookup reads.
#[derive(Default)]
struct Path(BTreeSet<CellID>);

impl CellReader for Path {
    fn read(&mut self, id: CellID, resident: Option<&Arc<Cell>>) -> Result<Arc<Cell>, CellError> {
        self.0.insert(id);
        resident.cloned().ok_or(CellError::MissingCell(id))
    }
}

/// `cell`, every cell below it but those of `keep` pruned.
fn keep_only(cell: &Cell, keep: &BTreeSet<CellID>) -> Result<Cell, CellError> {
    let refs = cell
        .refs()
        .iter()
        .map(|reference| {
            let child = reference
                .as_resident()
                .ok_or(CellError::MissingCell(reference.id()))?;
            Ok(if keep.contains(&reference.id()) {
                CellRef::from(keep_only(child, keep)?)
            } else {
                CellRef::from(child.prune(1)?)
            })
        })
        .collect::<Result<Vec<_>, CellError>>()?;
    Cell::new(cell.payload().to_vec(), refs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Blockchain, ChainParams};
    use cells::CellEncode;
    use flamevm::{Anchor, Contract, Limits, Predicate, Scalar, ScriptBuilder, TxHeader, Value};

    fn log_bytes(log: &TxLog) -> Vec<u8> {
        log.to_envelope().unwrap().encode()
    }

    /// An external transaction, of locktime `locktime`.
    fn external(locktime: u32) -> crate::BlockTx {
        let limits = Limits { gas: 100_000 };
        crate::BlockTx {
            tx: ScriptBuilder::new()
                .nop()
                .build_tx(
                    TxHeader {
                        version: 1,
                        locktime,
                    },
                    limits,
                )
                .unwrap()
                .without_signature()
                .unwrap(),
            limits,
            proofs: Vec::new(),
        }
    }

    /// A header committing to `records` as its block's executions.
    fn header_of(records: &[ExecutionRecord]) -> BlockHeader {
        let mut header = Blockchain::new(ChainParams::default())
            .unwrap()
            .header()
            .clone();
        header.effects_root = sequence_cell(records).unwrap().id();
        header
    }

    /// A log creating one contract, of anchor `anchor`: a bounce's.
    fn bounce(anchor: u8) -> (TxLog, ContractID) {
        let contract = Contract::new(
            Predicate::opaque(Predicate::unspendable_key()),
            Anchor([anchor; 32]),
            Value::Scalar(Scalar::ONE),
        )
        .unwrap();
        let id = contract.id();
        let log = TxLog::from(vec![
            TxEntry::Header(TxHeader {
                version: 1,
                locktime: 0,
            }),
            TxEntry::Receive([anchor; 32]),
            TxEntry::Output(contract),
        ]);
        (log, id)
    }

    #[test]
    fn an_external_transaction_is_proven_under_the_header_of_its_block() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let block = chain
            .build_block([1; 32], vec![external(0), external(1), external(2)])
            .unwrap();
        let applied = chain.connect(&block).unwrap();
        let tx = &block.transactions[1];
        let log = tx.tx.verify(tx.limits).unwrap();

        let origin = TxOrigin::new(&applied.records, 1, log_bytes(&log), Some(&tx.tx)).unwrap();
        let origin = TxOrigin::from_bytes(&origin.to_bytes()).unwrap();
        let proven = origin.execution(&block.header).unwrap();
        assert_eq!(proven.txid, tx.tx.txid);
        assert_eq!(proven.kind, ExecutionKind::External);
        assert_eq!(proven.index, 1);
        assert_eq!(log_bytes(&proven.log), log_bytes(&log));
    }

    #[test]
    fn an_origin_is_kept_apart_from_its_log_and_put_back_whole() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let block = chain.build_block([1; 32], vec![external(0)]).unwrap();
        let applied = chain.connect(&block).unwrap();
        let tx = &block.transactions[0];
        let log = log_bytes(&tx.tx.verify(tx.limits).unwrap());

        let origin = TxOrigin::new(&applied.records, 0, log.clone(), Some(&tx.tx)).unwrap();
        let proof = origin.proof_bytes();
        assert_eq!(
            proof.len() + 4 + log.len(),
            origin.to_bytes().len(),
            "the log is not in it"
        );
        assert_eq!(TxOrigin::from_proof_bytes(&proof, log).unwrap(), origin);
        let mut longer = proof.clone();
        longer.push(0);
        assert!(TxOrigin::from_proof_bytes(&longer, Vec::new()).is_err());
    }

    #[test]
    fn a_contract_is_traced_to_the_internal_execution_that_created_it() {
        let (log, id) = bounce(5);
        let txid = TxID::from_log(log.entries());
        let records = [
            ExecutionRecord {
                kind: ExecutionKind::External,
                txid: TxID([1; 32]),
            },
            ExecutionRecord {
                kind: ExecutionKind::InternalFailed,
                txid,
            },
        ];
        let header = header_of(&records);
        let origin = TxOrigin::new(&records, 1, log_bytes(&log), None).unwrap();
        let (proven, output) = origin.check(&header, &id).unwrap();
        assert_eq!(proven.txid, txid);
        assert_eq!(proven.kind, ExecutionKind::InternalFailed);
        assert_eq!(proven.index, 1);
        assert_eq!(output, 2);
        let pruned = decode(&origin.records).unwrap();
        assert!(
            pruned.cells().iter().any(|(_, cell)| cell.is_pruned()),
            "the record of the other execution is left out"
        );
        assert!(
            origin.check(&header, &bounce(6).1).is_err(),
            "a contract its log does not create"
        );
    }

    #[test]
    fn an_origin_its_header_does_not_commit_to_is_refused() {
        let mut chain = Blockchain::new(ChainParams::default()).unwrap();
        let block = chain
            .build_block([1; 32], vec![external(0), external(1)])
            .unwrap();
        let txs = &block.transactions;
        let applied = chain.connect(&block).unwrap();
        let logs: Vec<_> = txs
            .iter()
            .map(|tx| tx.tx.verify(tx.limits).unwrap())
            .collect();
        let origin =
            TxOrigin::new(&applied.records, 1, log_bytes(&logs[1]), Some(&txs[1].tx)).unwrap();
        origin.execution(&block.header).unwrap();

        let other = chain.build_block([2; 32], vec![external(3)]).unwrap();
        assert!(origin.execution(&other.header).is_err(), "another block");
        let mut elsewhere = origin.clone();
        elsewhere.index = 0;
        assert!(elsewhere.execution(&block.header).is_err(), "another place");
        let mut swapped = origin.clone();
        swapped.log = log_bytes(&bounce(5).0);
        assert!(
            swapped.execution(&block.header).is_err(),
            "the log of another transaction"
        );
        let mut bare = origin.clone();
        bare.body = None;
        assert!(bare.execution(&block.header).is_err(), "no body");
        let mut beyond =
            TxOrigin::new(&applied.records, 0, log_bytes(&logs[0]), Some(&txs[0].tx)).unwrap();
        beyond.index = 2;
        assert!(beyond.execution(&block.header).is_err(), "past the last");
        assert!(TxOrigin::new(&applied.records, 2, log_bytes(&logs[1]), None).is_err());
        let mut longer = origin.to_bytes();
        longer.push(0);
        assert!(TxOrigin::from_bytes(&longer).is_err());

        let (log, _) = bounce(5);
        let records = [ExecutionRecord {
            kind: ExecutionKind::Internal,
            txid: TxID::from_log(log.entries()),
        }];
        let mut bodied = TxOrigin::new(&records, 0, log_bytes(&log), None).unwrap();
        bodied.body = origin.body.clone();
        assert!(
            bodied.execution(&header_of(&records)).is_err(),
            "an internal execution with a body"
        );
    }

    #[test]
    fn the_records_of_an_origin_hold_only_its_path() {
        let records: Vec<_> = (0..64u8)
            .map(|n| ExecutionRecord {
                kind: ExecutionKind::External,
                txid: TxID([n; 32]),
            })
            .collect();
        let origin = TxOrigin::new(&records, 37, Vec::new(), None).unwrap();
        let full = sequence_cell(&records).unwrap();
        let whole = envelope(Arc::new(full)).unwrap();
        assert!(origin.records.len() * 4 < whole.len());
        let mut pruned = decode(&origin.records).unwrap();
        let root = pruned.cells().get(&pruned.root()).unwrap();
        let mut slice = CellSlice::new(&root);
        slice.load_u32().unwrap();
        let trie = slice.load_ref().unwrap();
        assert!(Trie::lookup(&trie, &36u32.to_be_bytes(), &mut pruned).is_err());
        let record = Trie::lookup(&trie, &37u32.to_be_bytes(), &mut pruned)
            .unwrap()
            .unwrap();
        assert_eq!(&record.payload()[1..], &[37; 32]);
    }
}
