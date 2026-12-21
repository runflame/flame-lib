//! Contracts by id, by spend, and by predicate, and each predicate's history.

use flamevm::{ContractID, TxID, POINT_LEN};

use super::{Blob, Decoder, Encoder};
use crate::db::{DbError, Read, Table, Write};

/// Each contract ever seen, by id: its [`OutputRecord`].
const OUTPUTS: Table = Table("outputs");
/// What spent each contract spent: its [`SpendRecord`].
const SPENDS: Table = Table("spends");
/// The contracts under each predicate: `predicate ‖ height ‖ index ‖ n` to the id, `n` counting the transaction's
/// outputs under it in log order.
const BY_PREDICATE: Table = Table("by_predicate");
/// Each predicate's history: `predicate ‖ height ‖ index` to the [`Touch`] there, without its position.
const TOUCHES: Table = Table("touches");
/// What each transaction created and spent: [`TxContracts`].
const BY_TX: Table = Table("by_tx");
/// Of each internal execution that created contracts, the [`Origin`] of the execution that sent its message.
const SENDERS: Table = Table("senders");

/// One contract, as the node archived it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputRecord {
    /// The height that created it.
    pub height: u64,
    /// Its transaction's place among its block's executions.
    pub index: u32,
    /// The transaction that created it.
    pub txid: TxID,
    /// The compressed point of the predicate that locks it.
    pub predicate: [u8; POINT_LEN],
    /// The contract itself, as a `CellEnvelope`.
    pub contract: Blob,
    /// The entry right after the contract's `Output` in its log, if that entry is `Data`, byte for byte: the output's
    /// note, which this node never parses.
    pub note: Option<Blob>,
    /// The time of the block that created it, in Unix seconds, as its header bears it. None for a contract of
    /// genesis.
    pub time: Option<u64>,
    /// What proves the transaction that created it, under the header of its block. None for a contract of genesis.
    pub origin: Option<Origin>,
}

/// A `TxOrigin`, kept as two parts so the log is stored once: it is also the log of the transaction's `TxRecord`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Origin {
    /// `TxOrigin::proof_bytes`.
    pub proof: Blob,
    /// The log, as `TxLog::to_envelope` encodes it.
    pub log: Blob,
}

/// What became of a contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpendRecord {
    /// The height that spent it.
    pub height: u64,
    /// Its transaction's place among its block's executions.
    pub index: u32,
    /// The transaction that spent it.
    pub txid: TxID,
}

/// Where an execution stands in the chain: its height, then its place among that block's executions. Chain order is
/// the order of these.
pub type Position = (u64, u32);

/// One transaction that created or spent contracts under one predicate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Touch {
    /// Where the transaction stands.
    pub position: Position,
    /// The transaction.
    pub txid: TxID,
    /// What it created under the predicate, in log order.
    pub created: Vec<ContractID>,
    /// What it spent from under the predicate, in log order.
    pub spent: Vec<ContractID>,
}

/// What one transaction created and spent, under any predicate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TxContracts {
    /// What it created, in log order.
    pub created: Vec<ContractID>,
    /// What it spent, in log order, including contracts this index never saw created.
    pub spent: Vec<ContractID>,
}

fn malformed(what: &str) -> DbError {
    DbError::malformed(what)
}

impl OutputRecord {
    fn to_bytes(&self) -> Vec<u8> {
        Encoder::default()
            .u64(self.height)
            .u32(self.index)
            .bytes32(&self.txid.0)
            .point(&self.predicate)
            .bytes32(&self.contract.0)
            .option(self.note, |e, note| e.bytes32(&note.0))
            .option(self.time, Encoder::u64)
            .option(self.origin, |e, origin| {
                e.bytes32(&origin.proof.0).bytes32(&origin.log.0)
            })
            .done()
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, DbError> {
        let mut d = Decoder(bytes);
        let record = (|| {
            Some(OutputRecord {
                height: d.u64()?,
                index: d.u32()?,
                txid: TxID(d.bytes32()?),
                predicate: d.point()?,
                contract: Blob(d.bytes32()?),
                note: d.option(|d| d.bytes32().map(Blob))?,
                time: d.option(Decoder::u64)?,
                origin: d.option(|d| {
                    Some(Origin {
                        proof: Blob(d.bytes32()?),
                        log: Blob(d.bytes32()?),
                    })
                })?,
            })
        })();
        record
            .filter(|_| d.0.is_empty())
            .ok_or_else(|| malformed("output record"))
    }
}

impl SpendRecord {
    fn to_bytes(self) -> Vec<u8> {
        Encoder::default()
            .u64(self.height)
            .u32(self.index)
            .bytes32(&self.txid.0)
            .done()
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, DbError> {
        let mut d = Decoder(bytes);
        let record = (|| {
            Some(SpendRecord {
                height: d.u64()?,
                index: d.u32()?,
                txid: TxID(d.bytes32()?),
            })
        })();
        record
            .filter(|_| d.0.is_empty())
            .ok_or_else(|| malformed("spend record"))
    }
}

/// `predicate ‖ height ‖ index`.
fn at(predicate: &[u8; POINT_LEN], (height, index): Position) -> Vec<u8> {
    Encoder::default()
        .point(predicate)
        .u64(height)
        .u32(index)
        .done()
}

/// The created and spent lists of a [`Touch`] or [`TxContracts`].
fn lists_to_bytes(txid: Option<&TxID>, created: &[ContractID], spent: &[ContractID]) -> Vec<u8> {
    let mut encoder = Encoder::default();
    if let Some(txid) = txid {
        encoder = encoder.bytes32(&txid.0);
    }
    encoder.ids(created).ids(spent).done()
}

/// A transaction, if read with it, and what it created and spent.
type Lists = (Option<TxID>, Vec<ContractID>, Vec<ContractID>);

fn lists_from_bytes(bytes: &[u8], with_txid: bool) -> Result<Lists, DbError> {
    let mut d = Decoder(bytes);
    let lists = (|| {
        let txid = if with_txid {
            Some(TxID(d.bytes32()?))
        } else {
            None
        };
        Some((txid, d.ids()?, d.ids()?))
    })();
    lists
        .filter(|_| d.0.is_empty())
        .ok_or_else(|| malformed("list of contracts"))
}

fn of_tx_in(read: &impl Read, txid: &TxID) -> Result<Option<TxContracts>, DbError> {
    read.get(BY_TX, &txid.0)?
        .map(|bytes| {
            let (_, created, spent) = lists_from_bytes(&bytes, false)?;
            Ok(TxContracts { created, spent })
        })
        .transpose()
}

fn put_of_tx(write: &mut impl Write, txid: &TxID, tx: &TxContracts) -> Result<(), DbError> {
    write.put(
        BY_TX,
        &txid.0,
        &lists_to_bytes(None, &tx.created, &tx.spent),
    )
}

/// The entry for one transaction in one predicate's history, made on its first contract, changed by `change`.
fn touch(
    write: &mut impl Write,
    predicate: &[u8; POINT_LEN],
    position: Position,
    txid: TxID,
    change: impl FnOnce(&mut Touch),
) -> Result<(), DbError> {
    let key = at(predicate, position);
    let mut touch = match write.get(TOUCHES, &key)? {
        Some(bytes) => {
            let (txid, created, spent) = lists_from_bytes(&bytes, true)?;
            Touch {
                position,
                txid: txid.expect("read with its txid"),
                created,
                spent,
            }
        }
        None => Touch {
            position,
            txid,
            created: Vec::new(),
            spent: Vec::new(),
        },
    };
    change(&mut touch);
    write.put(
        TOUCHES,
        &key,
        &lists_to_bytes(Some(&touch.txid), &touch.created, &touch.spent),
    )
}

/// Records a created contract.
///
/// The by-predicate list grows only on a first sighting: a contract id commits its predicate, so a repeat is the same
/// contract twice.
///
/// # Errors
///
/// If the database fails.
pub fn insert(
    write: &mut impl Write,
    id: ContractID,
    record: &OutputRecord,
) -> Result<(), DbError> {
    if write.get(OUTPUTS, &id)?.is_some() {
        return Ok(());
    }
    write.put(OUTPUTS, &id, &record.to_bytes())?;
    let position = (record.height, record.index);
    let prefix = at(&record.predicate, position);
    let mut n = 0u32;
    write.scan(BY_PREDICATE, &prefix, &mut |_, _| {
        n += 1;
        true
    })?;
    write.put(BY_PREDICATE, &[&prefix[..], &n.to_be_bytes()].concat(), &id)?;
    touch(write, &record.predicate, position, record.txid, |touch| {
        touch.created.push(id)
    })?;
    let mut tx = of_tx_in(write, &record.txid)?.unwrap_or_default();
    tx.created.push(id);
    put_of_tx(write, &record.txid, &tx)
}

/// Records a spend. A contract this index never saw created has no predicate to file the spend under, so it is in no
/// history.
///
/// # Errors
///
/// If the database fails.
pub fn spend(write: &mut impl Write, id: ContractID, record: SpendRecord) -> Result<(), DbError> {
    write.put(SPENDS, &id, &record.to_bytes())?;
    let mut tx = of_tx_in(write, &record.txid)?.unwrap_or_default();
    tx.spent.push(id);
    put_of_tx(write, &record.txid, &tx)?;
    if let Some(output) = get(write, &id)? {
        touch(
            write,
            &output.predicate,
            (record.height, record.index),
            record.txid,
            |touch| touch.spent.push(id),
        )?;
    }
    Ok(())
}

/// One entry of [`TOUCHES`].
fn touch_from(key: &[u8], value: &[u8]) -> Result<Touch, DbError> {
    let mut d = Decoder(key.get(POINT_LEN..).unwrap_or_default());
    let position = (|| Some((d.u64()?, d.u32()?)))()
        .filter(|_| d.0.is_empty())
        .ok_or_else(|| malformed("history key"))?;
    let (txid, created, spent) = lists_from_bytes(value, true)?;
    Ok(Touch {
        position,
        txid: txid.expect("read with its txid"),
        created,
        spent,
    })
}

/// Reads touches with `scan`, each taken while `keep` says so and `count` are not yet read.
fn collect_touches(
    count: usize,
    scan: impl FnOnce(&mut dyn FnMut(&[u8], &[u8]) -> bool) -> Result<(), DbError>,
    keep: impl Fn(&[u8]) -> Option<bool>,
) -> Result<Vec<Touch>, DbError> {
    let mut touches = Vec::new();
    let mut failed = None;
    if count == 0 {
        return Ok(touches);
    }
    scan(&mut |key, value| {
        match keep(key) {
            None => return false,
            Some(false) => return true,
            Some(true) => {}
        }
        match touch_from(key, value) {
            Ok(touch) => touches.push(touch),
            Err(error) => failed = Some(error),
        }
        failed.is_none() && touches.len() < count
    })?;
    failed.map_or(Ok(touches), Err)
}

/// Every transaction that touched one predicate, in chain order: what [`history_from`] cuts.
///
/// # Errors
///
/// If the database fails.
#[cfg(test)]
pub fn history(read: &impl Read, predicate: &[u8; POINT_LEN]) -> Result<Vec<Touch>, DbError> {
    collect_touches(
        usize::MAX,
        |each| read.scan(TOUCHES, predicate, each),
        |_| Some(true),
    )
}

/// Up to `count` transactions that touched one predicate, next to `after` and in chain order: the newest before it
/// if `older`, else the oldest after it; from the newest or the oldest if there is no `after`. Reads only those.
///
/// # Errors
///
/// If the database fails.
pub fn history_from(
    read: &impl Read,
    predicate: &[u8; POINT_LEN],
    older: bool,
    after: Option<Position>,
    count: usize,
) -> Result<Vec<Touch>, DbError> {
    let bound = after.map(|position| at(predicate, position));
    if older {
        let mut touches = collect_touches(
            count,
            |each| read.scan_back(TOUCHES, predicate, bound.as_deref(), each),
            |_| Some(true),
        )?;
        touches.reverse();
        Ok(touches)
    } else {
        let from = bound.clone().unwrap_or_else(|| predicate.to_vec());
        collect_touches(
            count,
            |each| read.scan_from(TOUCHES, &from, each),
            // Past the cursor itself, and within the predicate's keys.
            |key| {
                if !key.starts_with(predicate) {
                    None
                } else {
                    Some(bound.as_deref() != Some(key))
                }
            },
        )
    }
}

/// One contract.
///
/// # Errors
///
/// If the database fails.
pub fn get(read: &impl Read, id: &ContractID) -> Result<Option<OutputRecord>, DbError> {
    read.get(OUTPUTS, id)?
        .map(|bytes| OutputRecord::from_bytes(&bytes))
        .transpose()
}

/// What spent one contract, if anything has.
///
/// # Errors
///
/// If the database fails.
pub fn spend_of(read: &impl Read, id: &ContractID) -> Result<Option<SpendRecord>, DbError> {
    read.get(SPENDS, id)?
        .map(|bytes| SpendRecord::from_bytes(&bytes))
        .transpose()
}

/// Every contract created under one predicate, in chain order.
///
/// # Errors
///
/// If the database fails.
pub fn under(read: &impl Read, predicate: &[u8; POINT_LEN]) -> Result<Vec<ContractID>, DbError> {
    let mut ids = Vec::new();
    let mut failed = false;
    read.scan(BY_PREDICATE, predicate, &mut |_, value| {
        match <[u8; 32]>::try_from(value) {
            Ok(id) => ids.push(id),
            Err(_) => failed = true,
        }
        !failed
    })?;
    if failed {
        return Err(malformed("contract id"));
    }
    Ok(ids)
}

/// What one confirmed transaction created and spent, if anything.
///
/// # Errors
///
/// If the database fails.
pub fn of_tx(read: &impl Read, txid: &TxID) -> Result<Option<TxContracts>, DbError> {
    of_tx_in(read, txid)
}

/// Records the origin of the execution that sent the message an internal execution received.
///
/// # Errors
///
/// If the database fails.
pub fn set_sender(write: &mut impl Write, txid: &TxID, sender: Origin) -> Result<(), DbError> {
    write.put(
        SENDERS,
        &txid.0,
        &Encoder::default()
            .bytes32(&sender.proof.0)
            .bytes32(&sender.log.0)
            .done(),
    )
}

/// The origin of the execution that sent the message an internal execution received, if it created contracts.
///
/// # Errors
///
/// If the database fails.
pub fn sender_of(read: &impl Read, txid: &TxID) -> Result<Option<Origin>, DbError> {
    read.get(SENDERS, &txid.0)?
        .map(|bytes| {
            let mut d = Decoder(&bytes);
            (|| {
                Some(Origin {
                    proof: Blob(d.bytes32()?),
                    log: Blob(d.bytes32()?),
                })
            })()
            .filter(|_| d.0.is_empty())
            .ok_or_else(|| malformed("sender"))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::db::{Database, Redb};

    fn record(predicate: u8, (height, index): Position, n: u8) -> OutputRecord {
        OutputRecord {
            height,
            index,
            txid: TxID([height as u8 * 16 + index as u8; 32]),
            predicate: [predicate; POINT_LEN],
            contract: Blob([n; 32]),
            note: None,
            time: None,
            origin: None,
        }
    }

    #[test]
    fn a_history_read_from_a_cursor_is_the_whole_one_cut_there() {
        let dir = TempDir::new().expect("temp dir");
        let db = Redb::open(&dir.path().join("db.redb")).expect("opens");
        let mut write = db.write().expect("a write");
        let positions = [(0, 0), (1, 0), (1, 3), (2, 1), (4, 0), (4, 2), (9, 0)];
        let mut n = 0u8;
        for &position in &positions {
            // Each a neighbour's too, so a read must keep to its own predicate's keys.
            for predicate in [1, 2, 3] {
                n += 1;
                insert(&mut write, [n; 32], &record(predicate, position, n)).expect("inserts");
            }
        }
        write.commit().expect("commits");
        let read = db.read().expect("a read");

        let whole = history(&read, &[2; POINT_LEN]).expect("reads");
        assert_eq!(whole.len(), positions.len());
        let cursors = positions
            .iter()
            .copied()
            .chain([(1, 1), (5, 0), (9, u32::MAX)])
            .map(Some)
            .chain([None]);
        for after in cursors {
            for count in 0..=positions.len() + 1 {
                let older: Vec<_> = whole
                    .iter()
                    .filter(|touch| after.is_none_or(|at| touch.position < at))
                    .cloned()
                    .collect();
                let older = older[older.len().saturating_sub(count)..].to_vec();
                let newer: Vec<_> = whole
                    .iter()
                    .filter(|touch| after.is_none_or(|at| touch.position > at))
                    .take(count)
                    .cloned()
                    .collect();
                assert_eq!(
                    history_from(&read, &[2; POINT_LEN], true, after, count).expect("reads"),
                    older,
                    "older than {after:?}, {count}"
                );
                assert_eq!(
                    history_from(&read, &[2; POINT_LEN], false, after, count).expect("reads"),
                    newer,
                    "newer than {after:?}, {count}"
                );
            }
        }
    }
}
