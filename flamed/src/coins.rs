//! Unspent coins handed from a node that has every one to a node opened from a snapshot, which lacks those below it;
//! and kept in its database as it takes them.
//!
//! A coin comes with what proves it unspent, and what proves where it came from:
//!
//! - **Its proof** in the contract accumulator, valid at the block the chunk names.
//! - **The origin of the transaction that created it** ([`TxOrigin`]): its log, and what proves it under the header of
//!   its block. None for a coin of genesis, which the taker's own genesis file names.
//! - **That header**, and its proof in the accumulator of the blocks below the chunk's block; `Transient` if it is that
//!   block.
//! - **Of an internal execution, the origin of the one that sent its message**, in the same block: its `Send` of the
//!   message the execution received proves the execution's parent, and names its actor.
//!
//! So a node that took a coin keeps what it would have kept replaying the block that created it — the transaction,
//! the height, the place among the block's executions and the note, and the transaction's record — for one tracing
//! who sent it. Only a failed delivery's error text, which is not consensus, is left empty. A chunk shares a
//! transaction among its coins, and a block among its transactions.

use std::collections::{BTreeSet, HashMap};

use flamechain::origin::{Execution, TxOrigin};
use flamechain::utreexo::{Forest, Proof};
use flamechain::{utreexo_hasher, BlockHeader, BlockLeaf, Blockchain, ContractLeaf, ExecutionKind};
use flamed_rpc::{ActorId, TransactionSummary, TxId};
use flamevm::{ContractID, TxEntry};

use crate::cells::{contract_from_bytes, proof_bytes, proof_from_bytes};
use crate::db::{Read, Write};
use crate::index::{outputindex, txindex, Blob, Origin, OutputRecord, TxRecord};
use crate::node::{note_after, summarize, NodeError, GENESIS_TXID};
use crate::utxos::UtxoSet;

/// Unspent coins as a node hands them out, in id order, each proven at the block at `height`. `done` if no coin
/// follows the last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coins {
    /// The height of the block the proofs are valid at.
    pub height: u64,
    /// The coins.
    pub coins: Vec<CoinBytes>,
    /// The transactions that created them.
    pub txs: Vec<TxBytes>,
    /// The blocks of those transactions.
    pub blocks: Vec<BlockBytes>,
    /// Whether no coin follows the last.
    pub done: bool,
}

/// A coin: its contract as a `CellEnvelope`, its proof, and the transaction that created it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoinBytes {
    /// The contract, as `contract_bytes` encodes it.
    pub contract: Vec<u8>,
    /// Its proof, as `proof_bytes` encodes it.
    pub proof: Vec<u8>,
    /// The place among the chunk's transactions of the one that created it; none for a coin of genesis.
    pub origin: Option<u32>,
}

/// A transaction that created coins: its block, its origin, and of an internal execution the origin of the one that
/// sent the message it received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxBytes {
    /// The place among the chunk's blocks of its block.
    pub block: u32,
    /// Its origin, as `TxOrigin::to_bytes` encodes it.
    pub origin: Vec<u8>,
    /// Of an internal execution, the origin of the execution that sent its message, in the same block: its log holds
    /// the `Send`, which names the target. None for an external transaction.
    pub sender: Option<Vec<u8>>,
}

/// A block that created coins: its header, and its proof in the accumulator of the blocks below.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockBytes {
    /// Its header, as `BlockHeader::to_bytes` encodes it.
    pub header: Vec<u8>,
    /// Its proof, as `proof_bytes` encodes it: `Transient` for the chunk's block itself.
    pub proof: Vec<u8>,
}

/// What became of [`Coins`] given to [`crate::Node::take_coins`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Their block is above the tip: nothing taken, to be given again once the tip reaches it.
    Ahead,
    /// Taken; `last` the id of their last coin, to ask for those after it.
    Taken {
        /// The id of the last coin.
        last: Option<ContractID>,
    },
}

impl Coins {
    /// Its encoding: `height (8) ‖ done (1) ‖ count (4) ‖ coins ‖ count (4) ‖ txs ‖ count (4) ‖ blocks`, every
    /// integer little-endian. A coin is `contract ‖ proof ‖ flag (1) [‖ origin (4)]`, a transaction `block (4) ‖
    /// origin ‖ flag (1) [‖ sender]`, a block `header ‖ proof`, each part of bytes its length (4) and its bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = self.height.to_le_bytes().to_vec();
        bytes.push(u8::from(self.done));
        put_count(&mut bytes, self.coins.len());
        for coin in &self.coins {
            put(&mut bytes, &coin.contract);
            put(&mut bytes, &coin.proof);
            match coin.origin {
                None => bytes.push(0),
                Some(tx) => {
                    bytes.push(1);
                    bytes.extend_from_slice(&tx.to_le_bytes());
                }
            }
        }
        put_count(&mut bytes, self.txs.len());
        for tx in &self.txs {
            bytes.extend_from_slice(&tx.block.to_le_bytes());
            put(&mut bytes, &tx.origin);
            match &tx.sender {
                None => bytes.push(0),
                Some(sender) => {
                    bytes.push(1);
                    put(&mut bytes, sender);
                }
            }
        }
        put_count(&mut bytes, self.blocks.len());
        for block in &self.blocks {
            put(&mut bytes, &block.header);
            put(&mut bytes, &block.proof);
        }
        bytes
    }

    /// One [`Self::to_bytes`] encoded, and nothing after; none if it is not.
    pub fn from_bytes(mut bytes: &[u8]) -> Option<Self> {
        let input = &mut bytes;
        let height = u64::from_le_bytes(take(input, 8)?.try_into().ok()?);
        let done = match take(input, 1)?[0] {
            0 => false,
            1 => true,
            _ => return None,
        };
        let mut coins = Vec::new();
        for _ in 0..take_count(input, 9)? {
            let contract = take_sized(input)?;
            let proof = take_sized(input)?;
            let origin = match take(input, 1)?[0] {
                0 => None,
                1 => Some(u32::from_le_bytes(take(input, 4)?.try_into().ok()?)),
                _ => return None,
            };
            coins.push(CoinBytes {
                contract,
                proof,
                origin,
            });
        }
        let mut txs = Vec::new();
        for _ in 0..take_count(input, 9)? {
            let block = u32::from_le_bytes(take(input, 4)?.try_into().ok()?);
            let origin = take_sized(input)?;
            let sender = match take(input, 1)?[0] {
                0 => None,
                1 => Some(take_sized(input)?),
                _ => return None,
            };
            txs.push(TxBytes {
                block,
                origin,
                sender,
            });
        }
        let mut blocks = Vec::new();
        for _ in 0..take_count(input, 8)? {
            let header = take_sized(input)?;
            blocks.push(BlockBytes {
                header,
                proof: take_sized(input)?,
            });
        }
        input.is_empty().then_some(Self {
            height,
            coins,
            txs,
            blocks,
            done,
        })
    }
}

fn put(bytes: &mut Vec<u8>, part: &[u8]) {
    bytes.extend_from_slice(&(part.len() as u32).to_le_bytes());
    bytes.extend_from_slice(part);
}

fn put_count(bytes: &mut Vec<u8>, count: usize) {
    bytes.extend_from_slice(&(count as u32).to_le_bytes());
}

fn take<'a>(input: &mut &'a [u8], length: usize) -> Option<&'a [u8]> {
    let (head, rest) = input.split_at_checked(length)?;
    *input = rest;
    Some(head)
}

fn take_sized(input: &mut &[u8]) -> Option<Vec<u8>> {
    let length = u32::from_le_bytes(take(input, 4)?.try_into().ok()?) as usize;
    Some(take(input, length)?.to_vec())
}

/// A count of items of at least `least` bytes each, no more than what is left could hold.
fn take_count(input: &mut &[u8], least: usize) -> Option<usize> {
    let count = u32::from_le_bytes(take(input, 4)?.try_into().ok()?) as usize;
    (count <= input.len() / least).then_some(count)
}

/// How many unspent coins [`gather`] reads at once.
const BATCH: usize = 64;

/// The unspent coins after `after`, in id order, each with its proof in `contracts`, the forest at the block at
/// `height`, whose forest of the blocks below is `blocks_below`: as many as fit in `limit` bytes, and at least one.
pub(crate) fn gather(
    read: &impl Read,
    utxos: &UtxoSet,
    after: Option<&ContractID>,
    contracts: &Forest,
    blocks_below: &Forest,
    height: u64,
    limit: usize,
) -> Result<Coins, NodeError> {
    let mut chunk = Coins {
        height,
        coins: Vec::new(),
        txs: Vec::new(),
        blocks: Vec::new(),
        done: true,
    };
    // A transaction by its place in the chain: one this node took twice it kept twice.
    let mut txs: HashMap<(u64, u32), u32> = HashMap::new();
    let mut blocks: HashMap<u64, u32> = HashMap::new();
    let mut size = 0usize;
    let mut batch = utxos.ids_after(read, after, BATCH)?;
    let mut next = 0;
    loop {
        if next == batch.len() {
            if batch.len() < BATCH {
                break;
            }
            batch = utxos.ids_after(read, batch.last(), BATCH)?;
            next = 0;
            if batch.is_empty() {
                break;
            }
        }
        let id = &batch[next];
        next += 1;
        let proof = utxos
            .get(read, id, contracts)?
            .ok_or(NodeError::Coins("an unspent coin with no proof"))?;
        let record = outputindex::get(read, id)?
            .ok_or(NodeError::Coins("an unspent coin with no record"))?;
        let (from_tx, from_block) = (chunk.txs.len(), chunk.blocks.len());
        let mut new_tx = None;
        let mut new_block = None;
        let origin = match record.origin {
            None => None,
            Some(origin) => Some(match txs.get(&(record.height, record.index)) {
                Some(&tx) => tx,
                None => {
                    let block = match blocks.get(&record.height) {
                        Some(&block) => block,
                        None => {
                            let (header, proof) = utxos
                                .born(read, id, blocks_below)?
                                .ok_or(NodeError::Coins("an unspent coin with no block"))?;
                            chunk.blocks.push(BlockBytes {
                                header: header.to_bytes()?,
                                proof: proof_bytes(&proof),
                            });
                            let block = (chunk.blocks.len() - 1) as u32;
                            new_block = Some((record.height, block));
                            block
                        }
                    };
                    let sender = outputindex::sender_of(read, &record.txid)?
                        .map(|sender| {
                            Ok::<_, NodeError>(
                                TxOrigin::from_proof_bytes(
                                    &sender.proof.get(read)?,
                                    sender.log.get(read)?,
                                )?
                                .to_bytes(),
                            )
                        })
                        .transpose()?;
                    chunk.txs.push(TxBytes {
                        block,
                        origin: TxOrigin::from_proof_bytes(
                            &origin.proof.get(read)?,
                            origin.log.get(read)?,
                        )?
                        .to_bytes(),
                        sender,
                    });
                    let tx = (chunk.txs.len() - 1) as u32;
                    new_tx = Some(((record.height, record.index), tx));
                    tx
                }
            }),
        };
        let coin = CoinBytes {
            contract: record.contract.get(read)?,
            proof: proof_bytes(&proof),
            origin,
        };
        let added = 13
            + coin.contract.len()
            + coin.proof.len()
            + chunk.txs[from_tx..]
                .iter()
                .map(|tx| 9 + tx.origin.len() + tx.sender.as_ref().map_or(0, |s| 4 + s.len()))
                .sum::<usize>()
            + chunk.blocks[from_block..]
                .iter()
                .map(|block| 8 + block.header.len() + block.proof.len())
                .sum::<usize>();
        if !chunk.coins.is_empty() && size.saturating_add(added) > limit {
            chunk.txs.truncate(from_tx);
            chunk.blocks.truncate(from_block);
            chunk.done = false;
            break;
        }
        txs.extend(new_tx);
        blocks.extend(new_block);
        size = size.saturating_add(added);
        chunk.coins.push(coin);
    }
    Ok(chunk)
}

/// A coin proven, to be taken in.
pub(crate) struct Proven {
    id: ContractID,
    proof: Proof,
    contract: Vec<u8>,
    predicate: [u8; flamevm::POINT_LEN],
    /// Where it came from; none for a coin of genesis.
    made: Option<Made>,
}

/// The transaction that created a coin, proven.
struct Made {
    header: BlockHeader,
    /// The header's proof in the accumulator of the blocks below the tip.
    below: Proof,
    /// Its place among the chunk's transactions.
    tx: usize,
    index: u32,
    txid: flamevm::TxID,
    note: Option<Vec<u8>>,
    /// The transaction's summary, as its origin and its sender's prove it.
    summary: TransactionSummary,
}

/// The execution that sent the message `execution` received, proven by `sender`'s origin under `header`, and the
/// message's target.
fn sent_by(
    execution: &Execution,
    sender: &[u8],
    header: &BlockHeader,
) -> Result<(TxId, ActorId), NodeError> {
    let sender = TxOrigin::from_bytes(sender)?
        .execution(header)
        .map_err(|_| NodeError::Coins("a sender is not of its block"))?;
    if sender.index >= execution.index {
        return Err(NodeError::Coins("a sender not before what it sent"));
    }
    let received = execution
        .log
        .entries()
        .iter()
        .find_map(|entry| match entry {
            TxEntry::Receive(id) => Some(*id),
            _ => None,
        })
        .ok_or(NodeError::Coins(
            "an internal execution that received nothing",
        ))?;
    let message = sender
        .log
        .entries()
        .iter()
        .find_map(|entry| match entry {
            TxEntry::Send(message) if message.id().0 == received => Some(message),
            _ => None,
        })
        .ok_or(NodeError::Coins("a sender that sent no such message"))?;
    Ok((TxId(sender.txid.0), ActorId(message.target.to_hash())))
}

/// The coins of `coins` but those `skip` names, each lifted from the block at `coins.height` to `chain`'s tip and
/// proven there, unspent and created where it says: the transaction under its block's header, the header in the
/// accumulator of the blocks below the tip or the tip's own, an internal execution's message by its sender's `Send`,
/// and a coin of no transaction one of `genesis`. Also the id of the last coin.
///
/// # Errors
///
/// If anything does not decode or is not proven, or a proof cannot be lifted to the tip.
pub(crate) fn prove(
    read: &impl Read,
    chain: &Blockchain,
    utxos: &UtxoSet,
    genesis: &BTreeSet<ContractID>,
    coins: &Coins,
    skip: impl Fn(&ContractID) -> Result<bool, NodeError>,
) -> Result<(Vec<Proven>, Option<ContractID>), NodeError> {
    let tip = chain.height();
    // Read once for the whole chunk.
    let lift = utxos
        .lift(read, coins.height, tip)?
        .ok_or(NodeError::Coins("the coins are too far below the tip"))?;
    let block_hasher = utreexo_hasher::<BlockLeaf>();
    let mut blocks = Vec::new();
    for block in &coins.blocks {
        let header = BlockHeader::from_bytes_bounded(&block.header, chain.version())?;
        let id = header.id();
        let proof = proof_from_bytes(&block.proof)
            .map_err(|_| NodeError::Coins("a block's proof does not decode"))?;
        let below = lift
            .block(&id, proof)
            .map_err(|_| NodeError::Coins("a block's proof does not lift"))?;
        let proven = match below.as_path() {
            Some(path) => chain
                .block_forest()
                .verify(&BlockLeaf(id), path, &block_hasher)
                .is_ok(),
            None => id == chain.tip(),
        };
        if !proven {
            return Err(NodeError::Coins("a block is not of the chain"));
        }
        blocks.push((header, below));
    }
    let mut txs: Vec<(Execution, usize, TransactionSummary)> = Vec::new();
    for tx in &coins.txs {
        let block = tx.block as usize;
        let (header, _) = blocks
            .get(block)
            .ok_or(NodeError::Coins("a transaction of no block"))?;
        let execution = TxOrigin::from_bytes(&tx.origin)?
            .execution(header)
            .map_err(|_| NodeError::Coins("a transaction is not of its block"))?;
        let received = match (execution.kind, &tx.sender) {
            (ExecutionKind::External, None) => None,
            (ExecutionKind::Internal | ExecutionKind::InternalFailed, Some(sender)) => {
                Some(sent_by(&execution, sender, header)?)
            }
            _ => {
                return Err(NodeError::Coins(
                    "a sender given for an external transaction, or none for an internal one",
                ))
            }
        };
        // A failed delivery's error text is not consensus: nothing proves it.
        let error = (execution.kind == ExecutionKind::InternalFailed).then_some("");
        let summary = summarize(
            execution.txid,
            execution.kind,
            execution.log.entries(),
            received,
            error,
        )
        .map_err(|_| NodeError::Coins("a transaction that does not summarize"))?;
        txs.push((execution, block, summary));
    }

    let hasher = utreexo_hasher::<ContractLeaf>();
    let mut proven = Vec::new();
    let mut last = None;
    for coin in &coins.coins {
        let contract = contract_from_bytes(&coin.contract)?;
        let id = contract.id();
        last = Some(id);
        if skip(&id)? {
            continue;
        }
        let proof = proof_from_bytes(&coin.proof)
            .map_err(|_| NodeError::Coins("a proof does not decode"))?;
        let proof = lift
            .contract(&id, proof)
            .map_err(|_| NodeError::Coins("a proof does not lift"))?;
        let unspent = proof.as_path().is_some_and(|path| {
            chain
                .contract_forest()
                .verify(&ContractLeaf(id), path, &hasher)
                .is_ok()
        });
        if !unspent {
            return Err(NodeError::Coins("a coin is not proven"));
        }
        let made = match coin.origin {
            None if genesis.contains(&id) => None,
            None => {
                return Err(NodeError::Coins(
                    "a coin of no transaction is not of genesis",
                ))
            }
            Some(tx) => {
                let (execution, block, summary) = txs
                    .get(tx as usize)
                    .ok_or(NodeError::Coins("a coin of no transaction"))?;
                let output = execution
                    .output(&id)
                    .ok_or(NodeError::Coins("a coin its transaction did not create"))?;
                let (header, below) = &blocks[*block];
                Some(Made {
                    header: header.clone(),
                    below: below.clone(),
                    tx: tx as usize,
                    index: execution.index,
                    txid: execution.txid,
                    note: note_after(execution.log.entries(), output),
                    summary: summary.clone(),
                })
            }
        };
        proven.push(Proven {
            id,
            proof,
            contract: coin.contract.clone(),
            predicate: contract.predicate.to_point().to_bytes(),
            made,
        });
    }
    Ok((proven, last))
}

/// Takes in the coins [`prove`] proved of `coins`, each with the record replaying its block would have made.
pub(crate) fn insert(
    proven: Vec<Proven>,
    coins: &Coins,
    chain: &Blockchain,
    utxos: &mut UtxoSet,
    write: &mut impl Write,
) -> Result<(), NodeError> {
    let mut origins: HashMap<usize, Origin> = HashMap::new();
    for coin in proven {
        let contract = Blob::put(write, &coin.contract)?;
        let (record, born) = match coin.made {
            None => (
                OutputRecord {
                    height: 0,
                    index: 0,
                    txid: GENESIS_TXID,
                    predicate: coin.predicate,
                    contract,
                    note: None,
                    time: None,
                    origin: None,
                },
                None,
            ),
            Some(made) => {
                let origin = match origins.get(&made.tx) {
                    Some(&origin) => origin,
                    None => {
                        let tx = &coins.txs[made.tx];
                        let origin = TxOrigin::from_bytes(&tx.origin)?;
                        let origin = Origin {
                            proof: Blob::put(write, &origin.proof_bytes())?,
                            log: Blob::put(write, &origin.log)?,
                        };
                        if let Some(sender) = &tx.sender {
                            let sender = TxOrigin::from_bytes(sender)?;
                            let sender = Origin {
                                proof: Blob::put(write, &sender.proof_bytes())?,
                                log: Blob::put(write, &sender.log)?,
                            };
                            outputindex::set_sender(write, &made.txid, sender)?;
                        }
                        // The record a replay would have made, but for what nothing proves.
                        if txindex::get(write, &made.txid)?.is_none() {
                            txindex::insert(
                                write,
                                made.txid,
                                made.index,
                                &TxRecord {
                                    height: made.header.height,
                                    block: made.header.id(),
                                    time: made.header.time.map(|time| time / 1000),
                                    log: origin.log,
                                    summary: made.summary.clone(),
                                    received_at: None,
                                },
                            )?;
                        }
                        origins.insert(made.tx, origin);
                        origin
                    }
                };
                (
                    OutputRecord {
                        height: made.header.height,
                        index: made.index,
                        txid: made.txid,
                        predicate: coin.predicate,
                        contract,
                        note: made.note.map(|note| Blob::put(write, &note)).transpose()?,
                        time: made.header.time.map(|time| time / 1000),
                        origin: Some(origin),
                    },
                    Some((made.header, made.below)),
                )
            }
        };
        outputindex::insert(write, coin.id, &record)?;
        utxos.insert_synced(
            write,
            coin.id,
            &coin.proof,
            born.as_ref().map(|(header, below)| (header.clone(), below)),
            chain.contract_forest(),
            chain.block_forest(),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk() -> Coins {
        Coins {
            height: 7,
            coins: vec![
                CoinBytes {
                    contract: vec![1, 2],
                    proof: vec![3],
                    origin: Some(0),
                },
                CoinBytes {
                    contract: vec![4],
                    proof: Vec::new(),
                    origin: None,
                },
            ],
            txs: vec![
                TxBytes {
                    block: 0,
                    origin: vec![5, 6, 7],
                    sender: None,
                },
                TxBytes {
                    block: 0,
                    origin: vec![11],
                    sender: Some(vec![12, 13]),
                },
            ],
            blocks: vec![BlockBytes {
                header: vec![8],
                proof: vec![9, 10],
            }],
            done: true,
        }
    }

    #[test]
    fn coins_round_trip_and_nothing_else_decodes() {
        let coins = chunk();
        let bytes = coins.to_bytes();
        assert_eq!(Coins::from_bytes(&bytes), Some(coins));
        for cut in 0..bytes.len() {
            assert_eq!(Coins::from_bytes(&bytes[..cut]), None, "cut at {cut}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(Coins::from_bytes(&longer), None);
        let mut huge = 7u64.to_le_bytes().to_vec();
        huge.push(1);
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Coins::from_bytes(&huge), None, "a count past what is left");
    }
}
