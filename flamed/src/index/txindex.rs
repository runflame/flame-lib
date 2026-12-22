//! Transactions by id, and blocks by height.

use flamechain::BlockHash;
use flamed_rpc::{BlockSummary, BlocksResult, TransactionSummary, TransactionsResult};
use flamevm::TxID;

use super::{Blob, Decoder, Encoder};
use crate::db::{DbError, Read, Table, Write};

/// Each confirmed transaction, by id: its [`TxRecord`] after its place at its height.
const TXS: Table = Table("txs");
/// The confirmed transactions in chain order: `height ‖ n` to the txid, `n` its place among the height's.
const TX_ORDER: Table = Table("tx_order");
/// Each block's [`BlockSummary`], by height.
const BLOCKS: Table = Table("blocks");
/// Each block's height, by its id.
const HEIGHTS: Table = Table("heights");

/// Where a transaction landed, and what it did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxRecord {
    /// The height of the block that carried it.
    pub height: u64,
    /// That block's hash.
    pub block: BlockHash,
    /// That block's time, in Unix seconds, as its header bears it.
    pub time: Option<u64>,
    /// Its effect log, as a `CellEnvelope`.
    pub log: Blob,
    /// Public execution summary.
    pub summary: TransactionSummary,
    /// When this node first admitted it to its mempool, in Unix seconds. `None` for one this node never had pending.
    pub received_at: Option<u64>,
}

fn malformed(what: &str) -> DbError {
    DbError::malformed(what)
}

/// A record's bytes: its place at its height first.
fn record_bytes(n: u32, record: &TxRecord) -> Result<Vec<u8>, DbError> {
    let summary = serde_json::to_vec(&record.summary)
        .map_err(|_| malformed("transaction summary, which would not encode"))?;
    Ok(Encoder::default()
        .u32(n)
        .u64(record.height)
        .bytes32(record.block.as_bytes())
        .option(record.time, Encoder::u64)
        .bytes32(&record.log.0)
        .option(record.received_at, Encoder::u64)
        .sized(&summary)
        .done())
}

fn record_from_bytes(bytes: &[u8]) -> Result<(u32, TxRecord), DbError> {
    let mut d = Decoder(bytes);
    let parts = (|| {
        Some((
            d.u32()?,
            d.u64()?,
            d.bytes32()?,
            d.option(Decoder::u64)?,
            d.bytes32()?,
            d.option(Decoder::u64)?,
            d.sized()?,
        ))
    })();
    let (n, height, block, time, log, received_at, summary) = parts
        .filter(|_| d.0.is_empty())
        .ok_or_else(|| malformed("transaction record"))?;
    let summary = serde_json::from_slice(summary).map_err(|_| malformed("transaction summary"))?;
    Ok((
        n,
        TxRecord {
            height,
            block: BlockHash::new(block),
            time,
            log: Blob(log),
            summary,
            received_at,
        },
    ))
}

fn with_place(read: &impl Read, txid: &TxID) -> Result<Option<(u32, TxRecord)>, DbError> {
    read.get(TXS, &txid.0)?
        .map(|bytes| record_from_bytes(&bytes))
        .transpose()
}

fn order_key(height: u64, n: u32) -> Vec<u8> {
    Encoder::default().u64(height).u32(n).done()
}

fn txid_of(value: &[u8]) -> Result<TxID, DbError> {
    <[u8; 32]>::try_from(value)
        .map(TxID)
        .map_err(|_| malformed("txid"))
}

/// Records one confirmed transaction, `n` its place among its block's executions.
///
/// # Errors
///
/// If the database fails.
pub fn insert(
    write: &mut impl Write,
    txid: TxID,
    n: u32,
    record: &TxRecord,
) -> Result<(), DbError> {
    write.put(TX_ORDER, &order_key(record.height, n), &txid.0)?;
    write.put(TXS, &txid.0, &record_bytes(n, record)?)
}

/// Records when a confirmed transaction was first admitted. A txid that has not confirmed is ignored.
///
/// # Errors
///
/// If the database fails.
pub fn set_received(write: &mut impl Write, txid: &TxID, time: u64) -> Result<(), DbError> {
    if let Some((n, mut record)) = with_place(write, txid)? {
        record.received_at = Some(time);
        write.put(TXS, &txid.0, &record_bytes(n, &record)?)?;
    }
    Ok(())
}

/// What the node knows about one transaction.
///
/// # Errors
///
/// If the database fails.
pub fn get(read: &impl Read, txid: &TxID) -> Result<Option<TxRecord>, DbError> {
    Ok(with_place(read, txid)?.map(|(_, record)| record))
}

/// Every transaction confirmed at one height, in block order.
///
/// # Errors
///
/// If the database fails.
pub fn at_height(read: &impl Read, height: u64) -> Result<Vec<TxID>, DbError> {
    let mut ids = Vec::new();
    let mut failed = None;
    read.scan(TX_ORDER, &height.to_be_bytes(), &mut |_, value| {
        match txid_of(value) {
            Ok(id) => ids.push(id),
            Err(error) => failed = Some(error),
        }
        failed.is_none()
    })?;
    failed.map_or(Ok(ids), Err)
}

/// Records a block's summary, once the block is accepted.
///
/// # Errors
///
/// If the database fails.
pub fn insert_block(write: &mut impl Write, block: &BlockSummary) -> Result<(), DbError> {
    let height = block.header.height.to_be_bytes();
    let bytes = serde_json::to_vec(block)
        .map_err(|_| malformed("block summary, which would not encode"))?;
    write.put(HEIGHTS, &block.id.0, &height)?;
    write.put(BLOCKS, &height, &bytes)
}

/// The height of the block with this hash, genesis included.
///
/// # Errors
///
/// If the database fails.
pub fn height_of(read: &impl Read, hash: &[u8; 32]) -> Result<Option<u64>, DbError> {
    read.get(HEIGHTS, hash)?
        .map(|bytes| {
            <[u8; 8]>::try_from(bytes.as_slice())
                .map(u64::from_be_bytes)
                .map_err(|_| malformed("height"))
        })
        .transpose()
}

fn summary_from_bytes(bytes: &[u8]) -> Result<BlockSummary, DbError> {
    serde_json::from_slice(bytes).map_err(|_| malformed("block summary"))
}

/// The summary of the block at a height.
///
/// # Errors
///
/// If the database fails.
pub fn block(read: &impl Read, height: u64) -> Result<Option<BlockSummary>, DbError> {
    read.get(BLOCKS, &height.to_be_bytes())?
        .map(|bytes| summary_from_bytes(&bytes))
        .transpose()
}

/// A page of blocks, newest first and strictly below `before`.
///
/// # Errors
///
/// If the database fails.
pub fn blocks(
    read: &impl Read,
    before: Option<u64>,
    limit: usize,
) -> Result<BlocksResult, DbError> {
    let mut page = Vec::new();
    let mut has_more = false;
    let mut failed = None;
    let before = before.map(u64::to_be_bytes);
    read.scan_back(
        BLOCKS,
        &[],
        before.as_ref().map(|b| &b[..]),
        &mut |_, value| {
            if page.len() == limit {
                has_more = true;
                return false;
            }
            match summary_from_bytes(value) {
                Ok(summary) => page.push(summary),
                Err(error) => failed = Some(error),
            }
            failed.is_none()
        },
    )?;
    failed.map_or(
        Ok(BlocksResult {
            blocks: page,
            has_more,
        }),
        Err,
    )
}

/// A page of executions, newest first, below `before`. `None` if the cursor does not name a confirmed execution.
///
/// # Errors
///
/// If the database fails.
pub fn transactions(
    read: &impl Read,
    before: Option<TxID>,
    limit: usize,
) -> Result<Option<TransactionsResult>, DbError> {
    let bound = match before {
        Some(id) => match with_place(read, &id)? {
            Some((n, record)) => Some(order_key(record.height, n)),
            None => return Ok(None),
        },
        None => None,
    };
    let mut ids = Vec::new();
    let mut has_more = false;
    let mut failed = None;
    read.scan_back(TX_ORDER, &[], bound.as_deref(), &mut |_, value| {
        if ids.len() == limit {
            has_more = true;
            return false;
        }
        match txid_of(value) {
            Ok(id) => ids.push(id),
            Err(error) => failed = Some(error),
        }
        failed.is_none()
    })?;
    if let Some(error) = failed {
        return Err(error);
    }
    let transactions = ids
        .iter()
        .map(|id| {
            get(read, id)?
                .map(|record| record.summary)
                .ok_or_else(|| malformed("transaction order, naming one with no record"))
        })
        .collect::<Result<_, _>>()?;
    Ok(Some(TransactionsResult {
        transactions,
        has_more,
    }))
}
