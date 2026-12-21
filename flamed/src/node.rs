//! One node: a chain, a mempool, and the three things the chain forgets.
//!
//! A `Blockchain` keeps roots and an accumulator. It does not keep a proof
//! for anyone, it does not remember which transaction created which
//! contract, and it never knew which predicate locked it. A wallet needs all
//! three, so this node keeps them in its database: `UtxoSet` for the proofs,
//! the transaction and output indexes for the history. Each block is written
//! in one transaction of the database, with the tip it leads to, so the
//! database is always at a block boundary. Every so many blocks the write
//! also checkpoints the chain's own state; opening reads it and replays,
//! through the chain alone, the blocks from `blocks.bin` since.
//!
//! Times come from outside. A block's time is its core block's, which the
//! core indexer reports and remembers; a transaction's admission time is
//! this node's clock, kept in memory only.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::{Arc, Mutex};

use flamechain::base::{ActorBase, BaseError, ExpiryBucket};
use flamechain::utreexo::{Proof, UtreexoError};
use flamechain::{
    utreexo_hasher, Block, BlockHash, BlockTx, Blockchain, ChainError, ChainParams, Checkpoint,
    ContractLeaf, ExecutionKind, Mempool, MempoolError, MempoolPolicy, RebaseReport,
};
use flamed_rpc::{
    ActorCode, ActorId, ActorQueryResult, ActorResult, ActorStateEnvelope, BlockHeader, BlockId,
    BlockResult, BlockSummary, BlockTxEnvelope, BlocksResult, ContractEnvelope, ContractId,
    Counterparty, ExecutionData, HistoryContract, HistoryEntry, HistoryResult, NoteEnvelope,
    PendingTransaction, PendingTransactionsResult, PredicatePoint, ProofBytes, ScanEntry, SpentAt,
    StateCommitment, TipResult, TransactionResult, TransactionSummary, TransactionsResult, TxId,
    UnspentEntry, UnspentResult, ValueEnvelope, MAX_HISTORY_ADDRESSES, MAX_PAGE_SIZE,
    MAX_QUERY_BYTES, MAX_QUERY_GAS,
};
use flamekd::{Network, ReceivingAddress, TrackingAddress};
use flamevm::{
    ActorID, Cell, CellDecode, CellEncode, CellEnvelope, CellError, CellID, CellReader, ContractID,
    Predicate, TxEntry, TxID, VMError, Value, POINT_LEN,
};

use crate::cells::{contract_bytes, contract_from_bytes, log_bytes, proof_bytes};
use crate::coins::{self, Coins, Taken};
use crate::config::{GenesisFile, NodeConfig};
use crate::db::{Database, DbError, Read, Redb, Table, Write};
use crate::genesis::{self, GenesisError};
use crate::history::{self, Cursor, Direction, END_OF_BLOCK};
use crate::index::{
    outputindex, txindex, Blob, Origin, OutputRecord, Position, SpendRecord, Touch, TxRecord,
};
use crate::indexer::{unix_now, CoreError, CoreIndexer, MockIndexer};
use crate::inspect;
use crate::store::{BlockStore, StoreError};
use crate::utxos::UtxoSet;

/// The txid the indexes record for a genesis allocation, which no
/// transaction created.
pub const GENESIS_TXID: TxID = TxID([0; 32]);

/// How many of the newest blocks the chain can still disconnect. This node
/// has no peers and never rewinds, so the number is a margin for a future
/// fork choice, not something anything uses today; what it buys is that the
/// undo records of older blocks, a whole `Forest` each, are not kept for
/// the life of the process.
pub const UNDO_DEPTH: usize = 100;

/// One node, shared by the RPC handlers and the minter.
pub type SharedNode = Arc<Mutex<Node>>;

// A compact shared Cell graph can expand into many Dict values during decoding.
struct QueryDecode<'a> {
    envelope: &'a mut CellEnvelope,
    gas: u64,
}

impl CellReader for QueryDecode<'_> {
    fn read(&mut self, id: CellID, resident: Option<&Arc<Cell>>) -> Result<Arc<Cell>, CellError> {
        let cell = self.envelope.read(id, resident)?;
        self.gas = self
            .gas
            .checked_sub(1 + cell.record_size() as u64 + cell.refs().len() as u64)
            .ok_or(CellError::ResourceExhausted)?;
        Ok(cell)
    }
}

pub use crate::indexer::core_block_hash;

/// An archival node.
pub struct Node {
    params: ChainParams,
    network: Network,
    chain: Blockchain,
    mempool: Mempool,
    utxos: UtxoSet,
    db: Arc<Redb>,
    store: BlockStore,
    /// How many blocks apart the chain's state is checkpointed.
    checkpoint_blocks: u64,
    /// The height of the block this node's chain starts from: 0 for genesis, else that of the snapshot it opened
    /// from. `blocks.bin` holds the blocks above it.
    base: u64,
    // Read again only by the minter; a build without one asks it only
    // while opening.
    #[cfg_attr(not(any(test, feature = "devnet")), allow(dead_code))]
    indexer: Box<dyn CoreIndexer>,
    /// When each pending transaction was first admitted, by txid. A
    /// transaction that leaves the pool by confirming takes its time into
    /// `TxIndex`; one that leaves any other way takes it nowhere.
    received: BTreeMap<[u8; 32], u64>,
    /// The contracts of genesis: of a coin taken from a peer, the ones no transaction created.
    genesis: BTreeSet<ContractID>,
}

// Every call into the node runs on the blocking pool behind a
// `std::sync::Mutex`, which needs this. It holds today — nothing upstream
// uses `Rc` — and this is the tripwire if that changes.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Node>();
};

/// The chain's current tip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TipInfo {
    /// The tip block's hash.
    pub hash: BlockHash,
    /// Its height.
    pub height: u64,
    /// The contract accumulator root at that tip.
    pub contract_root: [u8; 32],
}

/// What the node knows about one contract.
#[derive(Clone, Debug)]
pub enum ProofStatus {
    /// Unspent, with a proof valid at the tip.
    Unspent(Proof),
    /// Spent, here.
    Spent {
        /// The height that spent it.
        height: u64,
        /// The transaction that spent it.
        txid: TxID,
    },
    /// Never seen.
    Unknown,
}

/// Where a transaction is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxStatus {
    /// Neither in the mempool nor in the chain.
    Unknown,
    /// Waiting in this node's mempool.
    Mempool,
    /// In a block.
    Confirmed {
        /// The height of that block.
        height: u64,
        /// Its hash.
        block: BlockHash,
    },
}

impl Node {
    /// Opens a node over the mock core indexer in `cfg.indexer_dir()`.
    pub fn open(genesis: &GenesisFile, cfg: &NodeConfig) -> Result<Node, NodeError> {
        let indexer = MockIndexer::open(&cfg.indexer_dir())?;
        Self::open_with(genesis, cfg, Box::new(indexer))
    }

    /// Opens a node: its chain from genesis or its snapshot, then from the last checkpoint in its database, through
    /// the blocks archived since, and starts with an empty mempool. A data directory with no database yet gets one,
    /// at the chain's first block; blocks archived above the database's tip are connected into it.
    pub fn open_with(
        genesis: &GenesisFile,
        cfg: &NodeConfig,
        indexer: Box<dyn CoreIndexer>,
    ) -> Result<Node, NodeError> {
        fs::create_dir_all(&cfg.data_dir)?;
        let params = genesis.chain.params();

        // Every allocation is checked against its own bytes before it is
        // allowed to be money.
        let allocations = genesis::contracts(genesis)?;
        let ids: Vec<ContractID> = allocations.iter().map(|(id, _)| *id).collect();

        let (mut chain, catchup) = build_chain(params, &ids)?;
        let derived = chain.tip().into_bytes();
        if derived != genesis.genesis_hash.0 {
            return Err(NodeError::GenesisHashMismatch {
                recorded: hex::encode(genesis.genesis_hash.0),
                derived: hex::encode(derived),
            });
        }

        // A node with a snapshot starts from it, its indexes empty: the state keeps the accumulator's roots and no
        // contract, so below it there is nothing to serve but the coins it takes from a peer. The snapshot block,
        // like genesis, is a header here.
        let snapshot = read_snapshot(&cfg.snapshot_path(), params)?;
        let base = snapshot.as_ref().map_or(0, |(header, _)| header.height);
        if let Some((header, state)) = &snapshot {
            chain = Blockchain::from_snapshot(params, header.clone(), state)?;
        }

        let db = Arc::new(Redb::open(&cfg.db_path())?);
        let mut utxos = UtxoSet::open(&db.read()?, params.version)?;
        if read_tip(&db.read()?)?.is_none() {
            let mut write = db.write()?;
            if snapshot.is_some() {
                let header = chain.header();
                txindex::insert_block(
                    &mut write,
                    &block_summary(header, header.time.map(|time| time / 1000), 0, 0, 0, 0),
                )?;
                utxos.start_sync(&mut write)?;
            } else {
                txindex::insert_block(
                    &mut write,
                    &block_summary(chain.header(), None, 0, 0, 0, 0),
                )?;
                for ((id, contract), record) in allocations.iter().zip(&genesis.contracts) {
                    utxos.insert_transient(&mut write, *id)?;
                    let record = OutputRecord {
                        height: 0,
                        index: 0,
                        txid: GENESIS_TXID,
                        predicate: contract.predicate.to_point().to_bytes(),
                        contract: Blob::put(&mut write, &record.bytes.0)?,
                        note: None,
                        time: None,
                        origin: None,
                    };
                    outputindex::insert(&mut write, *id, &record)?;
                }
                if let Some(catchup) = &catchup {
                    utxos.apply_catchup(&mut write, catchup)?;
                }
            }
            write.put(META, TIP, &base.to_be_bytes())?;
            write.commit()?;
        }
        let tip = read_tip(&db.read()?)?.unwrap_or(base);
        if tip < base {
            return Err(NodeError::Database(format!(
                "its tip, {tip}, is below the chain's first block, {base}"
            )));
        }
        if let Some((header, head)) = read_checkpoint(&db.read()?, params)? {
            if header.height > base {
                chain = Blockchain::from_checkpoint(params, header, &head, actor_base(&db))?;
            }
        }

        // An archived block was validated when it was appended, so one that will not decode or connect now means the
        // archive is wrong, not that this block is skippable. One block is decoded at a time, so this needs no more
        // memory than the chain it rebuilds.
        let mut store = BlockStore::open(&cfg.blocks_path())?;
        store.index()?;
        let archived = base + store.len() as u64;
        if archived < tip {
            return Err(NodeError::Database(format!(
                "its tip is block {tip}, and blocks.bin ends at block {archived}"
            )));
        }
        let read_block = |store: &mut BlockStore, height: u64| {
            store
                .block(
                    usize::try_from(height - base - 1).expect("a height in blocks.bin"),
                    params,
                )
                .map_err(|source| NodeError::Replay {
                    height,
                    source: Box::new(source.into()),
                })
        };
        // The blocks the database has, through the chain alone.
        for height in chain.height() + 1..=tip {
            let block = read_block(&mut store, height)?;
            chain
                .connect_with_observer(&block, |_, _, _| Ok(()))
                .map_err(|source| NodeError::Replay {
                    height,
                    source: Box::new(source.into()),
                })?;
            chain.forget_undo_below(UNDO_DEPTH);
        }
        // Those it does not: of a node that stopped between archiving a block and writing it.
        let checkpoint_blocks = cfg.checkpoint_blocks;
        for height in tip + 1..=archived {
            let block = read_block(&mut store, height)?;
            let mut write = db.write()?;
            let checkpointed = connect_block(&mut chain, &mut utxos, &mut write, None, &block)
                .and_then(|_| record_tip(&mut write, &mut chain, checkpoint_blocks))
                .map_err(|source| NodeError::Replay {
                    height,
                    source: Box::new(source),
                })?;
            write.commit()?;
            if checkpointed {
                chain.checkpointed(actor_base(&db));
            }
        }

        let mempool = Mempool::new(&chain, mempool_policy(params, cfg.minimum_fee));

        Ok(Node {
            params,
            network: genesis.chain.network.into(),
            chain,
            mempool,
            utxos,
            db,
            store,
            checkpoint_blocks,
            base,
            indexer,
            received: BTreeMap::new(),
            genesis: ids.into_iter().collect(),
        })
    }

    /// Has the node in `cfg.data_dir` open from now on from the block of `header` and its state, `state` as
    /// [`Blockchain::snapshot`] encodes it, instead of from genesis. Refused unless the header commits to the state,
    /// and in a data directory with a chain or a snapshot already.
    ///
    /// A database there is one opened at genesis, with no block yet: never ahead of `blocks.bin`, which is empty. It
    /// goes first, so a node stopped before the snapshot is in place opens at genesis again.
    ///
    /// Nothing here links the header to genesis: that it is a block of this chain is the caller's to know.
    pub fn install_snapshot(
        genesis: &GenesisFile,
        cfg: &NodeConfig,
        header: &flamechain::BlockHeader,
        state: &[u8],
    ) -> Result<(), NodeError> {
        let path = cfg.snapshot_path();
        let blocks = cfg.blocks_path();
        for taken in [&path, &blocks] {
            if fs::metadata(taken).is_ok_and(|metadata| metadata.len() > 0) {
                return Err(NodeError::NotEmpty(taken.display().to_string()));
            }
        }
        Blockchain::from_snapshot(genesis.chain.params(), header.clone(), state)?;

        fs::create_dir_all(&cfg.data_dir)?;
        match fs::remove_file(cfg.db_path()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        // Written whole and synced under another name first, so a node never opens from half a snapshot.
        let bytes = snapshot_bytes(header, state)?;
        let partial = path.with_extension("partial");
        let mut file = fs::File::create(&partial)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()?;
        fs::rename(&partial, &path)?;
        Ok(())
    }

    /// Offers a transaction to the mempool.
    ///
    /// The admission time is kept from the first admission: a transaction
    /// the minter takes out and puts back is the same pending transaction.
    pub fn submit(&mut self, block_tx_bytes: &[u8]) -> Result<TxID, NodeError> {
        let block_tx =
            BlockTx::from_bytes_bounded(block_tx_bytes, self.params.version, self.params.limits)
                .map_err(NodeError::Decode)?;
        let txid = self.mempool.admit(block_tx)?.txid();
        self.received.entry(txid.0).or_insert_with(unix_now);
        Ok(txid)
    }

    /// The current tip.
    pub fn tip(&self) -> TipInfo {
        TipInfo {
            hash: self.chain.tip(),
            height: self.chain.height(),
            contract_root: self.chain.state_commitment().contracts.0,
        }
    }

    /// What the node knows about one contract.
    pub fn proof(&self, id: &ContractID) -> Result<ProofStatus, NodeError> {
        self.proof_in(&self.db.read()?, id)
    }

    fn proof_in(&self, read: &impl Read, id: &ContractID) -> Result<ProofStatus, NodeError> {
        if let Some(proof) = self.utxos.get(read, id, self.chain.contract_forest())? {
            return Ok(ProofStatus::Unspent(proof));
        }
        if let Some(spend) = outputindex::spend_of(read, id)? {
            return Ok(ProofStatus::Spent {
                height: spend.height,
                txid: spend.txid,
            });
        }
        Ok(ProofStatus::Unknown)
    }

    /// Both forests' tables as stored: of the contracts and of the blocks below.
    #[cfg(test)]
    pub(crate) fn stored_forests(&self) -> Result<[crate::utxos::Entries; 2], NodeError> {
        Ok(crate::utxos::stored_forests(&self.db.read()?)?)
    }

    /// Takes actor `id`'s row out of the database, as if the database had lost it.
    #[cfg(test)]
    pub(crate) fn lose_actor(&self, id: &[u8; 32]) -> Result<(), NodeError> {
        let mut write = self.db.write()?;
        write.delete(ACTORS, id)?;
        Ok(write.commit()?)
    }

    /// The same question for several contracts.
    pub fn proofs(&self, ids: &[ContractID]) -> Result<Vec<(ContractID, ProofStatus)>, NodeError> {
        let read = self.db.read()?;
        ids.iter()
            .map(|id| Ok((*id, self.proof_in(&read, id)?)))
            .collect()
    }

    /// One contract as the node archived it. Its bytes are blobs, which [`Self::read_blob`] fetches.
    pub fn contract(&self, id: &ContractID) -> Result<Option<OutputRecord>, NodeError> {
        Ok(outputindex::get(&self.db.read()?, id)?)
    }

    /// A confirmed transaction as the node archived it.
    pub fn tx_record(&self, txid: &TxID) -> Result<Option<TxRecord>, NodeError> {
        Ok(txindex::get(&self.db.read()?, txid)?)
    }

    /// Bytes an index record keeps as a blob.
    pub fn read_blob(&self, blob: Blob) -> Result<Vec<u8>, NodeError> {
        Ok(blob.get(&self.db.read()?)?)
    }

    /// A note an index record keeps, if it has one.
    fn read_note(read: &impl Read, note: Option<Blob>) -> Result<Option<NoteEnvelope>, NodeError> {
        note.map(|blob| Ok(NoteEnvelope(blob.get(read)?)))
            .transpose()
    }

    /// A page of blocks, newest first.
    pub fn blocks(&self, before: Option<u64>, limit: u32) -> Result<BlocksResult, NodeError> {
        Ok(txindex::blocks(
            &self.db.read()?,
            before,
            page_limit(limit)?,
        )?)
    }

    /// A block header and its execution counts.
    pub fn block_summary(&self, height: u64) -> Result<BlockSummary, NodeError> {
        txindex::block(&self.db.read()?, height)?
            .ok_or_else(|| NodeError::NotFound(format!("block {height}")))
    }

    /// A header and its executions, including internal deliveries.
    pub fn block(&self, height: u64) -> Result<BlockResult, NodeError> {
        let read = self.db.read()?;
        let summary = txindex::block(&read, height)?
            .ok_or_else(|| NodeError::NotFound(format!("block {height}")))?;
        let executions = txindex::at_height(&read, height)?
            .iter()
            .filter_map(|id| txindex::get(&read, id).transpose())
            .map(|record| record.map(|record| record.summary))
            .collect::<Result<_, _>>()?;
        Ok(BlockResult {
            summary,
            executions,
        })
    }

    /// Current actor code, state, and storage availability.
    pub fn actor(&self, id: ActorId) -> Result<ActorResult, NodeError> {
        let info = self
            .chain
            .actor_info(&ActorID::from(id.0))
            .map_err(|error| match error {
                ChainError::Vm(VMError::ActorNotFound) => {
                    NodeError::NotFound(format!("actor {id}"))
                }
                other => NodeError::Chain(other),
            })?;

        let tip = self.tip();

        Ok(ActorResult {
            id,
            height: tip.height,
            block: BlockId(tip.hash.into_bytes()),
            root_hash: flamed_rpc::CellId(info.root),
            frozen: info.frozen,
            code_hash: info.code_root.map(flamed_rpc::CellId),
            state_hash: info.state_root.map(flamed_rpc::CellId),
            code_size: info.code_size,
            state_size: info.state_size,
            storage_used: info.storage_used,
            storage_capacity: info.storage_capacity,
            code: info.code.map(|code| ActorCode(code.encode())),
            state: info.state.map(|state| ActorStateEnvelope(state.encode())),
            decoded_state: None,
            state_error: None,
            instructions: Vec::new(),
            code_error: None,
        })
    }

    /// Executes a getter with no authenticated caller and no write permission.
    /// An expected tip pins multi-hop lookups: callers restart if the tip changes.
    pub fn query_actor(
        &mut self,
        id: ActorId,
        argument: ValueEnvelope,
        gas_limit: u64,
        expected_block: Option<BlockId>,
    ) -> Result<ActorQueryResult, NodeError> {
        if gas_limit == 0 || gas_limit > MAX_QUERY_GAS {
            return Err(NodeError::QueryGasLimit(gas_limit));
        }
        if argument.0.len() > MAX_QUERY_BYTES {
            return Err(NodeError::Limit {
                max: MAX_QUERY_BYTES,
                got: argument.0.len(),
            });
        }
        let tip = self.tip();
        let block = BlockId(tip.hash.into_bytes());
        if expected_block.is_some_and(|expected| expected != block) {
            return Err(NodeError::StaleBlock);
        }
        let mut decode_gas = MAX_QUERY_GAS;
        let mut envelope = CellEnvelope::decode(&argument.0, MAX_QUERY_BYTES, &mut decode_gas)
            .map_err(NodeError::QueryDecode)?;
        let root = envelope
            .cells()
            .get(&envelope.root())
            .ok_or_else(|| NodeError::QueryDecode(CellError::MissingCell(envelope.root())))?;
        // Dict leaves receive the same recursive data checks inside the VM.
        if !matches!(root.payload().first(), Some(0 | 2 | 3 | 13)) {
            return Err(NodeError::QueryDecode(CellError::InvalidFormat));
        }
        let argument = Value::from_cell(
            &root,
            &mut QueryDecode {
                envelope: &mut envelope,
                gas: decode_gas,
            },
        )
        .map_err(NodeError::QueryDecode)?;
        let result = self
            .chain
            .query_actor(
                ActorID::from(id.0),
                argument,
                gas_limit,
                Arc::new(envelope.into_parts().1),
            )
            .map_err(|error| match error {
                VMError::ActorNotFound => NodeError::NotFound(format!("actor {id}")),
                other => NodeError::Query(other),
            })?;
        let value = result.value.to_envelope()?.encode();
        if value.len() > MAX_QUERY_BYTES {
            return Err(NodeError::Limit {
                max: MAX_QUERY_BYTES,
                got: value.len(),
            });
        }
        Ok(ActorQueryResult {
            block,
            height: tip.height,
            value: ValueEnvelope(value),
            gas_used: result.gas_used,
        })
    }

    /// Confirmed external or internal execution details.
    pub fn transaction(
        &self,
        id: TxId,
        decode_effects: bool,
    ) -> Result<TransactionResult, NodeError> {
        let read = self.db.read()?;
        let record = txindex::get(&read, &TxID(id.0))?
            .ok_or_else(|| NodeError::NotFound(format!("transaction {id}")))?;
        let log = record.log.get(&read)?;

        Ok(TransactionResult {
            summary: record.summary,
            height: record.height,
            block: BlockId(record.block.into_bytes()),
            block_time: record.time,
            received_at: record.received_at,
            effects: if decode_effects {
                Some(inspect::effects(&log)?)
            } else {
                None
            },
            log,
        })
    }

    /// Confirmed executions, newest first.
    pub fn transactions(
        &self,
        before: Option<TxId>,
        limit: u32,
    ) -> Result<TransactionsResult, NodeError> {
        txindex::transactions(
            &self.db.read()?,
            before.map(|id| TxID(id.0)),
            page_limit(limit)?,
        )?
        .ok_or_else(|| NodeError::NotFound("transaction cursor".into()))
    }

    /// The first pending transactions in mempool admission order.
    pub fn pending_transactions(&self, limit: u32) -> Result<PendingTransactionsResult, NodeError> {
        let limit = page_limit(limit)?;
        Ok(PendingTransactionsResult {
            transactions: self
                .mempool
                .entries()
                .take(limit)
                .map(|entry| {
                    Ok(PendingTransaction {
                        id: TxId(entry.txid().0),
                        block_tx: BlockTxEnvelope(entry.transaction().to_bytes()?),
                        fee_sparks: entry.fee().to_string(),
                        witness_bytes: entry.witness_bytes() as u64,
                        received_at: self
                            .received
                            .get(&entry.txid().0)
                            .copied()
                            .unwrap_or_default(),
                        locktime: entry.transaction().tx.header.locktime,
                    })
                })
                .collect::<Result<_, CellError>>()?,
            total: self.mempool.len() as u64,
        })
    }

    /// Where a transaction is.
    pub fn tx_status(&self, txid: &TxID) -> Result<TxStatus, NodeError> {
        if self.mempool.entries().any(|entry| entry.txid() == *txid) {
            return Ok(TxStatus::Mempool);
        }
        Ok(match txindex::get(&self.db.read()?, txid)? {
            Some(record) => TxStatus::Confirmed {
                height: record.height,
                block: record.block,
            },
            None => TxStatus::Unknown,
        })
    }

    /// Every contract created at `since_height` or later under one of these
    /// predicates, in height order, each with the note that followed it.
    pub fn scan(
        &self,
        predicates: &[[u8; POINT_LEN]],
        since_height: u64,
    ) -> Result<Vec<ScanEntry>, NodeError> {
        let read = self.db.read()?;
        let unique: BTreeSet<[u8; POINT_LEN]> = predicates.iter().copied().collect();
        let mut hits = Vec::new();
        for predicate in unique {
            for id in outputindex::under(&read, &predicate)? {
                let Some(record) = outputindex::get(&read, &id)? else {
                    continue;
                };
                if record.height < since_height {
                    continue;
                }
                hits.push(ScanEntry {
                    id: ContractId(id),
                    height: record.height,
                    txid: TxId(record.txid.0),
                    predicate: PredicatePoint(record.predicate),
                    bytes: ContractEnvelope(record.contract.get(&read)?),
                    time: record.time,
                    note: Self::read_note(&read, record.note)?,
                    spent: outputindex::spend_of(&read, &id)?.map(|spend| SpentAt {
                        height: spend.height,
                        txid: TxId(spend.txid.0),
                    }),
                });
            }
        }
        // Stable, so contracts created in one block keep their order.
        hits.sort_by_key(|hit| hit.height);
        Ok(hits)
    }

    /// Every unspent contract locked to one address, each with its proof at
    /// the tip, in creation order.
    ///
    /// With `with_pending`, the mempool is applied on top in admission
    /// order: what it spends is left out, and what it creates follows the
    /// confirmed contracts without a height or a proof. A contract one
    /// pending transaction creates and a later one spends is in neither.
    pub fn unspent(&self, address: &str, with_pending: bool) -> Result<UnspentResult, NodeError> {
        let predicate = address_predicate(address, self.network)?;

        let mut spent = BTreeSet::new();
        let mut pending = Vec::new();
        if with_pending {
            for entry in self.mempool.entries() {
                let entries = entry.log().entries();
                for (index, effect) in entries.iter().enumerate() {
                    match effect {
                        TxEntry::Input(id) => {
                            spent.insert(*id);
                        }
                        TxEntry::Output(contract)
                            if contract.predicate.to_point().to_bytes() == predicate =>
                        {
                            pending.push(UnspentEntry {
                                id: ContractId(contract.id()),
                                txid: TxId(entry.txid().0),
                                bytes: ContractEnvelope(contract_bytes(contract)?),
                                note: note_after(entries, index).map(NoteEnvelope),
                                height: None,
                                time: None,
                                received_at: self.received.get(&entry.txid().0).copied(),
                                proof: None,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }

        let read = self.db.read()?;
        let mut outputs = Vec::new();
        for id in outputindex::under(&read, &predicate)? {
            if spent.contains(&id) {
                continue;
            }
            let (Some(proof), Some(record)) = (
                self.utxos.get(&read, &id, self.chain.contract_forest())?,
                outputindex::get(&read, &id)?,
            ) else {
                continue;
            };
            outputs.push(UnspentEntry {
                id: ContractId(id),
                txid: TxId(record.txid.0),
                bytes: ContractEnvelope(record.contract.get(&read)?),
                note: Self::read_note(&read, record.note)?,
                height: Some(record.height),
                time: record.time,
                received_at: None,
                proof: Some(ProofBytes(proof_bytes(&proof))),
            });
        }
        outputs.extend(
            pending
                .into_iter()
                .filter(|output| !spent.contains(&output.id.0)),
        );

        let tip = self.tip();
        Ok(UnspentResult {
            tip: TipResult {
                hash: BlockId(tip.hash.into_bytes()),
                height: tip.height,
                contract_root: tip.contract_root,
            },
            predicate: PredicatePoint(predicate),
            outputs,
        })
    }

    /// A page of what happened to a set of addresses; the RPC method
    /// `history` says what each argument and field means.
    pub fn history(
        &self,
        addresses: &[String],
        cursor: Option<&str>,
        limit: u32,
        with_pending: bool,
    ) -> Result<HistoryResult, NodeError> {
        let limit = page_limit(limit)?;
        if addresses.is_empty() || addresses.len() > MAX_HISTORY_ADDRESSES {
            return Err(NodeError::Limit {
                got: addresses.len(),
                max: MAX_HISTORY_ADDRESSES,
            });
        }
        let listed = addresses
            .iter()
            .map(|address| address_predicate(address, self.network))
            .collect::<Result<Vec<_>, _>>()?;
        let predicates: BTreeSet<[u8; POINT_LEN]> = listed.iter().copied().collect();
        let set = history::address_set(&predicates);
        let read = self.db.read()?;
        let cursor = cursor
            .map(|text| Self::read_cursor(&read, text, set))
            .transpose()?;
        let direction = cursor.map_or(Direction::Older, |cursor| cursor.direction);

        // Each address's history read only from the cursor on, one more than a page: all `page` needs.
        let after = cursor.map(|cursor| cursor.position);
        let histories = predicates
            .iter()
            .map(|predicate| {
                outputindex::history_from(
                    &read,
                    predicate,
                    direction == Direction::Older,
                    after,
                    limit.saturating_add(1),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (touches, more) =
            history::page(histories.iter().map(Vec::as_slice), direction, after, limit);
        let entries = touches
            .iter()
            .map(|touch| self.history_entry(&read, touch, &predicates))
            .collect::<Result<_, _>>()?;

        let tip = self.tip();
        let at = |direction, position: Position| -> Result<String, NodeError> {
            Ok(Cursor {
                direction,
                position,
                block: Self::block_id(&read, position.0)?,
                set,
            }
            .to_string())
        };
        let last = touches.last().map(|touch| touch.position);
        // Everything up to the tip has been read once a page reaches it.
        let at_tip = at(Direction::Newer, (tip.height, END_OF_BLOCK))?;
        let (older, newer, has_newer) = match (direction, cursor) {
            (Direction::Older, first) => (
                last.filter(|_| more)
                    .map(|position| at(Direction::Older, position))
                    .transpose()?,
                first.is_none().then_some(at_tip),
                false,
            ),
            (Direction::Newer, _) => match last.filter(|_| more) {
                Some(position) => (None, Some(at(Direction::Newer, position)?), true),
                None => (None, Some(at_tip), false),
            },
        };

        let (pending, pending_truncated) = match (with_pending, direction, cursor) {
            (true, Direction::Newer, _) | (true, _, None) => {
                let (pending, truncated) = self.pending_history(&read, &predicates)?;
                (Some(pending), truncated)
            }
            _ => (None, false),
        };

        Ok(HistoryResult {
            tip: TipResult {
                hash: BlockId(tip.hash.into_bytes()),
                height: tip.height,
                contract_root: tip.contract_root,
            },
            predicates: listed.into_iter().map(PredicatePoint).collect(),
            entries,
            older,
            newer,
            has_newer,
            pending,
            pending_truncated,
        })
    }

    /// A cursor this node wrote, for these addresses, on a block still in
    /// the chain.
    fn read_cursor(read: &impl Read, text: &str, set: [u8; 8]) -> Result<Cursor, NodeError> {
        let cursor = Cursor::parse(text)
            .ok_or_else(|| NodeError::Cursor(format!("{text:?} is not a history cursor")))?;
        if cursor.set != set {
            return Err(NodeError::Cursor(
                "the cursor was made for other addresses".into(),
            ));
        }
        let height = cursor.position.0;
        if Self::known_block_id(read, height)? != Some(cursor.block) {
            return Err(NodeError::StaleCursor { height });
        }
        Ok(cursor)
    }

    /// The id of the block at a height this node has, or below a snapshot, of a transaction it took there.
    fn known_block_id(read: &impl Read, height: u64) -> Result<Option<[u8; 32]>, NodeError> {
        if let Some(block) = txindex::block(read, height)? {
            return Ok(Some(block.id.0));
        }
        Ok(match txindex::at_height(read, height)?.first() {
            Some(txid) => txindex::get(read, txid)?.map(|record| record.block.into_bytes()),
            None => None,
        })
    }

    /// [`Self::known_block_id`] of a height a history names.
    fn block_id(read: &impl Read, height: u64) -> Result<[u8; 32], NodeError> {
        Self::known_block_id(read, height)?
            .ok_or_else(|| NodeError::Database(format!("no block {height}, which it names")))
    }

    /// One confirmed transaction in a history.
    fn history_entry(
        &self,
        read: &impl Read,
        touch: &Touch,
        predicates: &BTreeSet<[u8; POINT_LEN]>,
    ) -> Result<HistoryEntry, NodeError> {
        let record = txindex::get(read, &touch.txid)?;
        let tx = outputindex::of_tx(read, &touch.txid)?.unwrap_or_default();
        let predicates_of = |ids: &[ContractID]| -> Result<Vec<[u8; POINT_LEN]>, NodeError> {
            let mut found = Vec::new();
            for id in ids {
                found.extend(outputindex::get(read, id)?.map(|output| output.predicate));
            }
            Ok(found)
        };
        let (height, _) = touch.position;
        Ok(HistoryEntry {
            txid: TxId(touch.txid.0),
            height: Some(height),
            time: match &record {
                Some(record) => record.time,
                None => block_time_in(read, height)?,
            },
            received_at: record.as_ref().and_then(|record| record.received_at),
            // The genesis allocation is in no block's executions, and
            // paid no fee.
            fee_sparks: record.map_or_else(|| "0".into(), |record| record.summary.fee_sparks),
            created: Self::history_contracts(read, &touch.created)?,
            spent: Self::history_contracts(read, &touch.spent)?,
            others_spent: self.counterparties(predicates_of(&tx.spent)?, predicates),
            others_created: self.counterparties(predicates_of(&tx.created)?, predicates),
        })
    }

    /// The predicates in `seen` that are not among `predicates`, each once
    /// in the order first seen, with their tracking addresses.
    fn counterparties(
        &self,
        seen: impl IntoIterator<Item = [u8; POINT_LEN]>,
        predicates: &BTreeSet<[u8; POINT_LEN]>,
    ) -> Vec<Counterparty> {
        let mut others: Vec<[u8; POINT_LEN]> = Vec::new();
        for predicate in seen {
            if !predicates.contains(&predicate) && !others.contains(&predicate) {
                others.push(predicate);
            }
        }
        others
            .into_iter()
            .map(|predicate| Counterparty {
                predicate: PredicatePoint(predicate),
                address: TrackingAddress::from_bytes(&predicate)
                    .ok()
                    .map(|address| address.to_bech32(self.network)),
            })
            .collect()
    }

    /// A contract as a history shows it, as it was created, if this node
    /// saw it created.
    fn history_contract(
        read: &impl Read,
        id: &ContractID,
    ) -> Result<Option<HistoryContract>, NodeError> {
        let Some(output) = outputindex::get(read, id)? else {
            return Ok(None);
        };
        Ok(Some(HistoryContract {
            id: ContractId(*id),
            predicate: PredicatePoint(output.predicate),
            bytes: ContractEnvelope(output.contract.get(read)?),
            note: Self::read_note(read, output.note)?,
        }))
    }

    /// [`Self::history_contract`] for each of `ids` this node saw created.
    fn history_contracts(
        read: &impl Read,
        ids: &[ContractID],
    ) -> Result<Vec<HistoryContract>, NodeError> {
        ids.iter()
            .filter_map(|id| Self::history_contract(read, id).transpose())
            .collect()
    }

    /// The pending transactions that touch `predicates`, in admission
    /// order, and whether the list was cut at `MAX_PAGE_SIZE`.
    ///
    /// A pending transaction can spend what an earlier pending one created,
    /// so the contracts the pool creates are kept as they go by: whole for
    /// these addresses, by predicate for the others.
    fn pending_history(
        &self,
        read: &impl Read,
        predicates: &BTreeSet<[u8; POINT_LEN]>,
    ) -> Result<(Vec<HistoryEntry>, bool), NodeError> {
        let mut created_here = BTreeMap::new();
        let mut pool_predicates = BTreeMap::new();
        let mut entries = Vec::new();
        for entry in self.mempool.entries() {
            let log = entry.log().entries();
            let (mut created, mut spent, mut fee) = (Vec::new(), Vec::new(), 0u128);
            let (mut all_spent, mut all_created) = (Vec::new(), Vec::new());
            for (index, effect) in log.iter().enumerate() {
                match effect {
                    TxEntry::Input(id) => {
                        let confirmed = outputindex::get(read, id)?.map(|output| output.predicate);
                        all_spent.extend(pool_predicates.remove(id).or(confirmed));
                        let ours = match created_here.remove(id) {
                            Some(contract) => Some(contract),
                            // Read only when it is one of these addresses'.
                            None if confirmed
                                .is_some_and(|predicate| predicates.contains(&predicate)) =>
                            {
                                Self::history_contract(read, id)?
                            }
                            None => None,
                        };
                        spent.extend(ours);
                    }
                    TxEntry::Output(contract) => {
                        let predicate = contract.predicate.to_point().to_bytes();
                        pool_predicates.insert(contract.id(), predicate);
                        all_created.push(predicate);
                        if predicates.contains(&predicate) {
                            let ours = HistoryContract {
                                id: ContractId(contract.id()),
                                predicate: PredicatePoint(predicate),
                                bytes: ContractEnvelope(contract_bytes(contract)?),
                                note: note_after(log, index).map(NoteEnvelope),
                            };
                            created_here.insert(contract.id(), ours.clone());
                            created.push(ours);
                        }
                    }
                    TxEntry::Fee(q) => fee += u128::from(*q),
                    _ => {}
                }
            }
            if created.is_empty() && spent.is_empty() {
                continue;
            }
            if entries.len() == MAX_PAGE_SIZE as usize {
                return Ok((entries, true));
            }
            entries.push(HistoryEntry {
                txid: TxId(entry.txid().0),
                height: None,
                time: None,
                received_at: self.received.get(&entry.txid().0).copied(),
                fee_sparks: fee.to_string(),
                created,
                spent,
                others_spent: self.counterparties(all_spent, predicates),
                others_created: self.counterparties(all_created, predicates),
            });
        }
        Ok((entries, false))
    }

    /// The time of the block at `height`, if the indexer knew it.
    pub fn block_time(&self, height: u64) -> Result<Option<u64>, NodeError> {
        block_time_in(&self.db.read()?, height)
    }

    /// Whether a proof really proves membership at this tip.
    ///
    /// A `Transient` proof never does: it is a promise that a block is about
    /// to insert the leaf, not evidence that one has.
    pub fn verify_proof(&self, id: &ContractID, proof: &Proof) -> bool {
        let Some(path) = proof.as_path() else {
            return false;
        };
        self.chain
            .contract_forest()
            .verify(&ContractLeaf(*id), path, &utreexo_hasher::<ContractLeaf>())
            .is_ok()
    }

    /// How many transactions are waiting.
    pub fn mempool_len(&self) -> usize {
        self.mempool.len()
    }

    /// Whether it has every unspent coin: opened from genesis, or every coin below its snapshot taken from a peer.
    pub fn has_coins(&self) -> bool {
        !self.utxos.is_syncing()
    }

    /// Its unspent coins with ids after `after`, at its tip: as many as fit in `limit` bytes of contracts and proofs,
    /// and at least one. `None` if it lacks some.
    pub fn coins_after(
        &self,
        after: Option<&ContractID>,
        limit: usize,
    ) -> Result<Option<Coins>, NodeError> {
        if !self.has_coins() {
            return Ok(None);
        }
        coins::gather(
            &self.db.read()?,
            &self.utxos,
            after,
            self.chain.contract_forest(),
            self.chain.block_forest(),
            self.chain.height(),
            limit,
        )
        .map(Some)
    }

    /// Takes coins from a peer, while it lacks some: each lifted from their block to the tip and proven there, and
    /// where it came from proven, those it has or that were spent since left out. Each goes in with the record
    /// replaying the block that created it would have made, in one write of the database.
    ///
    /// # Errors
    ///
    /// If a coin, or where it came from, does not decode or is not proven, or their block is too far below the tip to
    /// lift them: then none is taken.
    pub fn take_coins(&mut self, coins: &Coins) -> Result<Taken, NodeError> {
        let tip = self.chain.height();
        if coins.height > tip {
            return Ok(Taken::Ahead);
        }
        if !self.utxos.is_syncing() {
            let last = coins
                .coins
                .last()
                .map(|coin| contract_from_bytes(&coin.contract).map(|contract| contract.id()))
                .transpose()?;
            return Ok(Taken::Taken { last });
        }
        let (proven, last) = {
            let read = self.db.read()?;
            let utxos = &self.utxos;
            coins::prove(&read, &self.chain, utxos, &self.genesis, coins, |id| {
                Ok(utxos.contains(&read, id)? || utxos.spent_above(&read, id, coins.height)?)
            })?
        };
        let mark = self.utxos.mark();
        let taken = (|| {
            let mut write = self.db.write()?;
            coins::insert(proven, coins, &self.chain, &mut self.utxos, &mut write)?;
            let every = self.utxos.len(&write)? == self.chain.contract_forest().count();
            if every {
                self.utxos.end_sync(&mut write)?;
            }
            write.commit()?;
            Ok(every)
        })();
        match taken {
            Ok(every) => {
                if every {
                    self.utxos.synced();
                }
                Ok(Taken::Taken { last })
            }
            // The write is dropped: the set is as it was.
            Err(error) => {
                self.utxos.rewind(mark);
                Err(error)
            }
        }
    }

    /// How many contracts are unspent.
    pub fn utxo_count(&self) -> Result<u64, NodeError> {
        Ok(self.utxos.len(&self.db.read()?)?)
    }

    /// How many blocks are archived.
    pub fn block_count(&self) -> usize {
        self.store.len()
    }

    /// The chain parameters, from `genesis.json`: what a block from
    /// elsewhere is decoded under.
    pub fn params(&self) -> ChainParams {
        self.params
    }

    /// The chain's state at its tip: what blocks above it are executed on.
    pub fn blockchain(&self) -> &Blockchain {
        &self.chain
    }

    /// The height of the block with `hash` in this node's chain, genesis
    /// included.
    pub fn height_of(&self, hash: &BlockHash) -> Result<Option<u64>, NodeError> {
        Ok(txindex::height_of(&self.db.read()?, hash.as_bytes())?)
    }

    /// A block of this node's chain, as it was archived. `None` for a block
    /// it does not have, and for genesis, which every node derives and
    /// nobody sends.
    pub fn block_bytes(&mut self, hash: &BlockHash) -> Result<Option<Vec<u8>>, NodeError> {
        match self.height_of(hash)? {
            None => Ok(None),
            Some(height) if height <= self.base => Ok(None),
            Some(height) => {
                let index = usize::try_from(height - self.base - 1)
                    .map_err(|_| NodeError::NotFound(format!("block {height}")))?;
                Ok(self.store.read(index)?)
            }
        }
    }

    /// Connects a block another node made on top of this node's tip, and
    /// archives it.
    ///
    /// Memory before disk, the other way round from [`Node::mint_block`]: a
    /// block from elsewhere may be invalid, and an archived block must be one
    /// that replays. The chain refuses an invalid block before anything is
    /// recorded, so that costs nothing. Then the block is archived, and only
    /// then its write of the database committed, so the database is never
    /// ahead of the archive. A block that connects but cannot be archived or
    /// committed leaves memory ahead of disk, which is an `Archive` error the
    /// node cannot carry on from.
    pub fn accept_block(&mut self, block: &Block) -> Result<BlockHash, NodeError> {
        let height = block.header.height;
        let mut write = self.db.write()?;
        let (hash, _rebase) = connect_block(
            &mut self.chain,
            &mut self.utxos,
            &mut write,
            Some(&mut self.mempool),
            block,
        )?;
        let checkpointed = record_tip(&mut write, &mut self.chain, self.checkpoint_blocks)
            .and_then(|checkpointed| {
                self.store.append(block)?;
                write.commit()?;
                Ok(checkpointed)
            })
            .map_err(|source| NodeError::Archive {
                height,
                source: Box::new(source),
            })?;
        if checkpointed {
            self.chain.checkpointed(actor_base(&self.db));
        }
        // The rebase drops what the block spent, but a transaction that
        // spends nothing stays valid, so the block's own transactions are
        // taken out by id: the pool must not offer them again.
        let confirmed: BTreeSet<[u8; 32]> = txindex::at_height(&self.db.read()?, height)?
            .iter()
            .map(|txid| txid.0)
            .collect();
        if self
            .mempool
            .entries()
            .any(|entry| confirmed.contains(&entry.txid().0))
        {
            let rest: Vec<(TxID, Vec<u8>)> = self
                .mempool
                .entries()
                .filter(|entry| !confirmed.contains(&entry.txid().0))
                .map(|entry| Ok((entry.txid(), entry.transaction().to_bytes()?)))
                .collect::<Result<_, CellError>>()?;
            self.mempool.clear();
            self.readmit(&rest);
        }
        self.settle_received()?;
        Ok(hash)
    }

    /// The ids of the transactions waiting in the mempool.
    pub fn pending_txids(&self) -> Vec<TxID> {
        self.mempool.entries().map(|entry| entry.txid()).collect()
    }

    /// A transaction waiting in the mempool, as it would be submitted.
    pub fn pending_tx(&self, txid: &TxID) -> Result<Option<Vec<u8>>, NodeError> {
        self.mempool
            .entries()
            .find(|entry| entry.txid() == *txid)
            .map(|entry| entry.transaction().to_bytes())
            .transpose()
            .map_err(NodeError::Cell)
    }

    /// Mints the next block from whatever the mempool holds.
    ///
    /// The order below is the whole of this method's correctness, and the
    /// two places it is unusual are called out where they happen.
    #[cfg(any(test, feature = "devnet"))]
    pub fn mint_block(&mut self) -> Result<BlockHash, NodeError> {
        // 0. Ask the indexer first: if it cannot answer, nothing has been
        //    touched yet and the next tick tries again.
        let height = self.chain.height().saturating_add(1);
        let anchor = self.indexer.anchor(height)?;
        let core = anchor.hash;

        // 1. Write every candidate down before draining the pool. `BlockTx`
        //    is not `Clone` and `build_block` consumes what it is given, so
        //    bytes are the only form that survives a retry — and a candidate
        //    this node cannot write down is one it could not put back.
        let candidates: Vec<(TxID, Vec<u8>)> = self
            .mempool
            .entries()
            .map(|entry| Ok((entry.txid(), entry.transaction().to_bytes()?)))
            .collect::<Result<_, CellError>>()
            .map_err(NodeError::Cell)?;
        let _ = self.mempool.take_all();

        // The pool is already drained, so an error here would take every
        // candidate with it — and the minter treats a failed build as
        // recoverable and keeps ticking. Put them all back first.
        // The time of the core block, as the indexer first gave it, so a retry
        // stamps the same; never before the last time below, which the chain refuses.
        // The indexer counts seconds, a header milliseconds.
        let time = anchor
            .time
            .saturating_mul(1000)
            .max(self.chain.last_time().unwrap_or(0));
        let (block, taken, mut dropped) = match self.build_next(core, time, height, &candidates) {
            Ok(built) => built,
            Err(error) => {
                let restored = self.readmit(&candidates);
                eprintln!(
                    "no block at height {height}: {error}; kept {restored} of {} transaction(s)",
                    candidates.len()
                );
                return Err(error);
            }
        };

        // 2. The leftovers go back now, while the tip is still the one they
        //    were built against. The cost is known and accepted: a
        //    transaction spending a contract this very block creates is
        //    refused here rather than deferred, and its sender resubmits.
        dropped += candidates.len() - taken - self.readmit(&candidates[taken..]);

        // 3. Disk before memory, always.
        self.store
            .append(&block)
            .map_err(|source| NodeError::Archive {
                height,
                source: Box::new(source.into()),
            })?;

        let ((hash, rebase), checkpointed) = self
            .db
            .write()
            .map_err(NodeError::from)
            .and_then(|mut write| {
                let connected = connect_block(
                    &mut self.chain,
                    &mut self.utxos,
                    &mut write,
                    Some(&mut self.mempool),
                    &block,
                )?;
                let checkpointed = record_tip(&mut write, &mut self.chain, self.checkpoint_blocks)?;
                write.commit()?;
                Ok((connected, checkpointed))
            })
            .map_err(|source| NodeError::Archive {
                height,
                source: Box::new(source),
            })?;
        if checkpointed {
            self.chain.checkpointed(actor_base(&self.db));
        }
        self.settle_received()?;

        dropped += rebase.dropped;
        println!(
            "block {height} {} txs={} dropped={dropped}",
            hex::encode(hash.as_bytes()),
            block.transactions.len()
        );
        Ok(hash)
    }

    /// Hands each confirmed transaction its admission time, and forgets the
    /// times of transactions that left the pool without confirming.
    fn settle_received(&mut self) -> Result<(), NodeError> {
        let pending: BTreeSet<[u8; 32]> =
            self.mempool.entries().map(|entry| entry.txid().0).collect();
        let (waiting, left): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut self.received)
            .into_iter()
            .partition(|(txid, _)| pending.contains(txid));
        self.received = waiting;
        if !left.is_empty() {
            let mut write = self.db.write()?;
            for (txid, time) in left {
                txindex::set_received(&mut write, &TxID(txid), time)?;
            }
            write.commit()?;
        }
        Ok(())
    }

    /// Builds the largest prefix of `candidates` that fits in a block.
    ///
    /// Returns the block, how many candidates it accounted for, and how many
    /// of those were dropped outright.
    #[cfg(any(test, feature = "devnet"))]
    fn build_next(
        &mut self,
        core: [u8; 32],
        time: u64,
        height: u64,
        candidates: &[(TxID, Vec<u8>)],
    ) -> Result<(Block, usize, usize), NodeError> {
        let mut take = candidates.len();
        loop {
            let transactions = self.decode_batch(&candidates[..take])?;
            match self.chain.build_block_at(
                core,
                flamechain::Slot::default(),
                Some(time),
                transactions,
            ) {
                Ok(block) => return Ok((block, take, 0)),
                // Too much for one block: halve and try again. The rest are
                // put back by the caller. Both shapes have to be caught —
                // `check_header` counts transactions and witness bytes
                // itself and says `LimitExceeded`, but it finishes by
                // re-decoding the whole encoded block, and that bound comes
                // back as a `CellError`. A block that is merely too big
                // must never look like a bad transaction.
                Err(error) if take > 1 && is_too_big(&error) => take /= 2,
                // Anything else is one bad transaction somewhere in the
                // batch, and one bad transaction must never halt minting.
                Err(error) => {
                    let block = self.chain.build_block_at(
                        core,
                        flamechain::Slot::default(),
                        Some(time),
                        Vec::new(),
                    )?;
                    // Said only once the empty block is a fact.
                    for (txid, _) in &candidates[..take] {
                        eprintln!(
                            "dropping tx {} at height {height}: {error}",
                            hex::encode(txid.0)
                        );
                    }
                    return Ok((block, take, take));
                }
            }
        }
    }

    /// Offers a slice of the byte snapshot back to the mempool, and says
    /// how many it took. Anything refused is gone, and says so.
    fn readmit(&mut self, candidates: &[(TxID, Vec<u8>)]) -> usize {
        let height = self.chain.height().saturating_add(1);
        candidates
            .iter()
            .filter(|(txid, bytes)| match self.submit(bytes) {
                Ok(_) => true,
                Err(error) => {
                    eprintln!(
                        "dropping tx {} at height {height}: {error}",
                        hex::encode(txid.0)
                    );
                    false
                }
            })
            .count()
    }

    /// Decodes a slice of the byte snapshot back into transactions.
    #[cfg(any(test, feature = "devnet"))]
    fn decode_batch(&self, candidates: &[(TxID, Vec<u8>)]) -> Result<Vec<BlockTx>, NodeError> {
        candidates
            .iter()
            .map(|(_, bytes)| {
                BlockTx::from_bytes_bounded(bytes, self.params.version, self.params.limits)
                    .map_err(NodeError::Decode)
            })
            .collect()
    }
}

/// The predicate payments to a receiving or tracking address are locked
/// by: `Predicate::opaque(S)`, the rule `flamepayments` builds outputs with.
fn address_predicate(text: &str, network: Network) -> Result<[u8; POINT_LEN], NodeError> {
    predicate_of(text, network).map_err(|error| {
        // `flamekd` reports a foreign network as a bad encoding; an address
        // that decodes for the other network is well formed, just not ours.
        let other = match network {
            Network::Mainnet => Network::Testnet,
            Network::Testnet => Network::Mainnet,
        };
        match predicate_of(text, other) {
            Ok(_) => NodeError::WrongNetwork {
                address: other,
                node: network,
            },
            Err(_) => NodeError::Address(error),
        }
    })
}

/// [`address_predicate`] for one network, with `flamekd`'s own error.
fn predicate_of(text: &str, network: Network) -> Result<[u8; POINT_LEN], flamekd::Error> {
    // A receiving address is a tracking address with an encryption key
    // appended, so length alone says which one was meant, and the error
    // names the right one.
    let spending = if text.len() > TRACKING_ADDRESS_CHARS {
        *ReceivingAddress::from_bech32(text, network)?.spending_key()
    } else {
        *TrackingAddress::from_bech32(text, network)?.spending_key()
    };
    Ok(Predicate::opaque(spending.compress()).to_point().to_bytes())
}

/// The length of a tracking address on either network.
const TRACKING_ADDRESS_CHARS: usize = 98;

/// An output's note: the entry right after it in its log, when that entry
/// is `Data`, byte for byte.
pub(crate) fn note_after(entries: &[TxEntry], index: usize) -> Option<Vec<u8>> {
    match entries.get(index + 1) {
        Some(TxEntry::Data(note)) => Some(note.clone()),
        _ => None,
    }
}

fn page_limit(limit: u32) -> Result<usize, NodeError> {
    if limit == 0 || limit > MAX_PAGE_SIZE {
        return Err(NodeError::Limit {
            got: limit as usize,
            max: MAX_PAGE_SIZE as usize,
        });
    }
    Ok(limit as usize)
}

/// Whether a build failure means the block was too large rather than that
/// something in it was wrong.
#[cfg(any(test, feature = "devnet"))]
fn is_too_big(error: &ChainError) -> bool {
    matches!(
        error,
        ChainError::LimitExceeded | ChainError::Cells(CellError::LimitExceeded)
    )
}

/// This node's mempool policy for a chain with these parameters.
///
/// The per-transaction caps are taken from consensus, not from
/// `MempoolPolicy::default()`, which pins them to the *default* block
/// limits: a network that raises `max_transaction_gas` in
/// `chainparams.toml` would otherwise have every node silently refuse to
/// relay what the chain itself accepts. The two capacity fields are
/// genuinely local — they bound this pool, not one block — and keep their
/// defaults.
fn mempool_policy(params: ChainParams, minimum_fee: u64) -> MempoolPolicy {
    MempoolPolicy {
        max_transaction_gas: params.limits.max_transaction_gas,
        max_gas_credit: params.limits.max_gas_credit,
        max_script_bytes: params.limits.max_transaction_script_bytes,
        max_multiplications: params.limits.max_multiplications_per_transaction,
        max_proofs_per_transaction: params.limits.max_proofs_per_transaction,
        max_proof_depth: params.limits.max_proof_depth,
        minimum_fee,
        ..Default::default()
    }
}

/// The snapshot at `path`, `snapshot.bin`: a `u64` little-endian length, the block header's bytes, then the state
/// as [`Blockchain::snapshot`] encodes it. `None` if there is none.
fn read_snapshot(
    path: &std::path::Path,
    params: ChainParams,
) -> Result<Option<(flamechain::BlockHeader, Vec<u8>)>, NodeError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    snapshot_from_bytes(&bytes, params).map(Some)
}

/// A header and the state at its block, as `snapshot.bin` and a checkpoint keep them.
fn snapshot_from_bytes(
    bytes: &[u8],
    params: ChainParams,
) -> Result<(flamechain::BlockHeader, Vec<u8>), NodeError> {
    let malformed = || NodeError::Cell(CellError::InvalidFormat);
    let (length, rest) = bytes.split_first_chunk::<8>().ok_or_else(malformed)?;
    let length = usize::try_from(u64::from_le_bytes(*length)).map_err(|_| malformed())?;
    if length > rest.len() {
        return Err(malformed());
    }
    let (header, state) = rest.split_at(length);
    let header = flamechain::BlockHeader::from_bytes_bounded(header, params.version)?;
    Ok((header, state.to_vec()))
}

/// The bytes [`snapshot_from_bytes`] reads: a `u64` little-endian length, the header's bytes, then the state.
fn snapshot_bytes(header: &flamechain::BlockHeader, state: &[u8]) -> Result<Vec<u8>, NodeError> {
    let header = header.to_bytes()?;
    let mut bytes = Vec::with_capacity(8 + header.len() + state.len());
    bytes.extend_from_slice(&(header.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(state);
    Ok(bytes)
}

/// The table of what the database is at: its tip and its checkpoint.
const META: Table = Table("meta");
/// The height of the block the database is at, big-endian.
const TIP: &[u8] = b"tip";
/// The last checkpoint of the chain's state: its header and the head of its state, as [`snapshot_bytes`] puts them.
const CHECKPOINT: &[u8] = b"checkpoint";
/// Each actor as of the last checkpoint, by id: the envelope of its cells. A checkpoint writes the actors touched
/// since the one before, and takes out those gone.
pub(crate) const ACTORS: Table = Table("actors");
/// The cells of the actor trie the checkpoints wrote, by id: each one's record. Kept once written: a trie written
/// later shares those it did not change.
const ACTOR_TRIE: Table = Table("actor_trie");
/// The leases as of the last checkpoint, by the height they end at (big-endian): each actor's id and its units
/// (big-endian), in order of id.
const EXPIRIES: Table = Table("expiries");

/// The height of the block the database is at; none for a database not set up yet.
fn read_tip(read: &impl Read) -> Result<Option<u64>, NodeError> {
    read.get(META, TIP)?
        .map(|bytes| {
            <[u8; 8]>::try_from(bytes.as_slice())
                .map(u64::from_be_bytes)
                .map_err(|_| NodeError::Database("a malformed tip".into()))
        })
        .transpose()
}

/// The actors as the checkpoints in a database left them, read as the chain needs them.
pub(crate) struct DbActors(pub(crate) Arc<Redb>);

/// The base of a chain whose checkpoints `db` holds.
fn actor_base(db: &Arc<Redb>) -> Arc<dyn ActorBase> {
    Arc::new(DbActors(Arc::clone(db)))
}

fn base_error(error: impl std::fmt::Display) -> BaseError {
    BaseError(error.to_string())
}

impl ActorBase for DbActors {
    fn actor(&self, id: &[u8; 32]) -> Result<Option<Vec<u8>>, BaseError> {
        self.0
            .read()
            .and_then(|read| read.get(ACTORS, id))
            .map_err(base_error)
    }

    fn cell(&self, id: &[u8; 32]) -> Result<Option<Vec<u8>>, BaseError> {
        self.0
            .read()
            .and_then(|read| read.get(ACTOR_TRIE, id))
            .map_err(base_error)
    }

    fn actors(&self, visit: &mut dyn FnMut([u8; 32], &[u8]) -> bool) -> Result<(), BaseError> {
        let read = self.0.read().map_err(base_error)?;
        let mut malformed = false;
        read.scan(
            ACTORS,
            &[],
            &mut |key, value| match <[u8; 32]>::try_from(key) {
                Ok(id) => visit(id, value),
                Err(_) => {
                    malformed = true;
                    false
                }
            },
        )
        .map_err(base_error)?;
        if malformed {
            return Err(base_error("a malformed actor id"));
        }
        Ok(())
    }

    fn expiries(&self) -> Result<Vec<(u64, ExpiryBucket)>, BaseError> {
        let read = self.0.read().map_err(base_error)?;
        let mut expiries = Vec::new();
        let mut malformed = false;
        read.scan(EXPIRIES, &[], &mut |key, value| {
            let height = <[u8; 8]>::try_from(key).map(u64::from_be_bytes);
            let (entries, rest) = value.as_chunks::<40>();
            match (height, rest.is_empty()) {
                (Ok(height), true) => {
                    let bucket = entries
                        .iter()
                        .map(|entry| {
                            let (id, units) = entry.split_at(32);
                            (
                                id.try_into().expect("32 bytes"),
                                u64::from_be_bytes(units.try_into().expect("8 bytes")),
                            )
                        })
                        .collect();
                    expiries.push((height, bucket));
                    true
                }
                _ => {
                    malformed = true;
                    false
                }
            }
        })
        .map_err(base_error)?;
        if malformed {
            return Err(base_error("a malformed lease entry"));
        }
        Ok(expiries)
    }
}

/// The last checkpoint of the chain's state: its header and the head of the state, if there is one.
fn read_checkpoint(
    read: &impl Read,
    params: ChainParams,
) -> Result<Option<(flamechain::BlockHeader, Vec<u8>)>, NodeError> {
    read.get(META, CHECKPOINT)?
        .map(|bytes| snapshot_from_bytes(&bytes, params))
        .transpose()
}

/// Records `chain`'s tip as the database's, in the write of its block; and its state as the checkpoint, at a height
/// `every` divides: the head, and what changed in the actors since the last checkpoint. Whether it did: once the write
/// is committed, the chain is told ([`Blockchain::checkpointed`]).
fn record_tip(
    write: &mut impl Write,
    chain: &mut Blockchain,
    every: u64,
) -> Result<bool, NodeError> {
    let height = chain.height();
    write.put(META, TIP, &height.to_be_bytes())?;
    if !height.is_multiple_of(every) {
        return Ok(false);
    }
    let checkpoint = chain.take_checkpoint()?;
    write_checkpoint(write, chain.header(), &checkpoint)?;
    Ok(true)
}

/// Writes `checkpoint`, of the block of `header`, over the last: its head with the header, each actor touched and
/// none of an actor gone, the new cells of the actor trie, and the leases of each height that changed.
pub(crate) fn write_checkpoint(
    write: &mut impl Write,
    header: &flamechain::BlockHeader,
    checkpoint: &Checkpoint,
) -> Result<(), NodeError> {
    for (id, envelope) in &checkpoint.actors {
        match envelope {
            Some(envelope) => write.put(ACTORS, id, envelope)?,
            None => write.delete(ACTORS, id)?,
        }
    }
    for (id, record) in &checkpoint.cells {
        write.put(ACTOR_TRIE, id, record)?;
    }
    for (height, bucket) in &checkpoint.expiries {
        if bucket.is_empty() {
            write.delete(EXPIRIES, &height.to_be_bytes())?;
        } else {
            let entries: Vec<u8> = bucket
                .iter()
                .flat_map(|(id, units)| id.iter().copied().chain(units.to_be_bytes()))
                .collect();
            write.put(EXPIRIES, &height.to_be_bytes(), &entries)?;
        }
    }
    write.put(META, CHECKPOINT, &snapshot_bytes(header, &checkpoint.head)?)?;
    Ok(())
}

/// The time of the block at `height`, if the indexer knew it.
fn block_time_in(read: &impl Read, height: u64) -> Result<Option<u64>, NodeError> {
    Ok(txindex::block(read, height)?.and_then(|block| block.time))
}

/// The chain a genesis file describes.
///
/// Seeded with the allocations on a devnet build; empty otherwise, because
/// contracts enter a public chain by minting and nothing else.
#[cfg(any(test, feature = "devnet"))]
fn build_chain(
    params: ChainParams,
    ids: &[ContractID],
) -> Result<(Blockchain, Option<flamechain::utreexo::Catchup>), NodeError> {
    let (chain, catchup) = Blockchain::devnet_genesis(params, ids)?;
    Ok((chain, Some(catchup)))
}

#[cfg(not(any(test, feature = "devnet")))]
fn build_chain(
    params: ChainParams,
    ids: &[ContractID],
) -> Result<(Blockchain, Option<flamechain::utreexo::Catchup>), NodeError> {
    if !ids.is_empty() {
        return Err(NodeError::DevnetRequired);
    }
    Ok((Blockchain::new(params)?, None))
}

/// The summary of an execution of `kind`, its log's entries `entries`: of an internal one, `received` the
/// execution that sent its message and the message's target, and `error` why it failed if it did.
///
/// # Errors
///
/// If the kind, the message and the error do not agree.
pub(crate) fn summarize(
    txid: TxID,
    kind: ExecutionKind,
    entries: &[TxEntry],
    received: Option<(TxId, ActorId)>,
    error: Option<&str>,
) -> Result<TransactionSummary, ChainError> {
    let locktime = match entries.first() {
        Some(TxEntry::Header(header)) => header.locktime,
        _ => 0,
    };
    let (mut inputs, mut outputs, mut messages, mut fees) = (0, 0, 0, 0u128);
    for entry in entries {
        match entry {
            TxEntry::Input(_) => inputs += 1,
            TxEntry::Output(_) => outputs += 1,
            TxEntry::Fee(q) => fees += u128::from(*q),
            TxEntry::Send(_) => messages += 1,
            _ => {}
        }
    }
    let execution = match (kind, received, error) {
        (ExecutionKind::External, None, None) => ExecutionData::External,
        (ExecutionKind::Internal, Some((parent, actor)), None) => {
            ExecutionData::Internal { parent, actor }
        }
        (ExecutionKind::InternalFailed, Some((parent, actor)), Some(error)) => {
            ExecutionData::InternalFailed {
                parent,
                actor,
                error: error.to_owned(),
            }
        }
        _ => return Err(ChainError::InvalidEffectLog),
    };
    Ok(TransactionSummary {
        id: TxId(txid.0),
        execution,
        fee_sparks: fees.to_string(),
        inputs,
        outputs,
        messages,
        locktime,
    })
}

/// Applies one block to the chain and to everything the chain forgets.
///
/// One function for minting and for replay, so an archived chain and a live
/// one cannot drift apart. `mempool` is `None` during replay, where no pool
/// exists yet. `time` is the core block's, as the indexer reported it.
fn connect_block(
    chain: &mut Blockchain,
    utxos: &mut UtxoSet,
    write: &mut impl Write,
    mempool: Option<&mut Mempool>,
    block: &Block,
) -> Result<(BlockHash, RebaseReport), NodeError> {
    // 1. `connect` reports only `ExecutionRecord { kind, txid }`, so the
    //    effects are read through an observer during block validation.
    //    A log decoded from this node's own archive would be the archive
    //    checking itself.
    let height = block.header.height;
    let block_id = block.header.id();
    let size_bytes = block.to_bytes()?.len() as u64;
    let mut messages = BTreeMap::new();
    let mut staged: Vec<StagedTx> = Vec::new();
    let mut externals = 0;

    // 2. Nothing is recorded before the chain has accepted the block.
    let applied = chain.connect_with_observer(block, |record, log, error| {
        let txid = record.txid;

        let mut changes = Vec::new();
        let mut received = None;
        let mut sender = None;

        // 3. In log order, not inputs then outputs: a contract created and
        //    spent inside one block has to end up spent, and two passes
        //    would leave it unspent and spent at once. An output keeps the
        //    entry after it when that entry is `Data`: the output's note,
        //    kept byte for byte and never parsed here.
        let entries = log.entries();
        for (index, entry) in entries.iter().enumerate() {
            match entry {
                TxEntry::Input(id) => {
                    changes.push(UtxoEffect::Input(*id));
                }
                TxEntry::Output(contract) => {
                    let id = contract.id();
                    changes.push(UtxoEffect::Output {
                        id,
                        predicate: contract.predicate.to_point().to_bytes(),
                        contract: contract_bytes(contract)?,
                        note: note_after(entries, index),
                    });
                }
                TxEntry::Send(m) => {
                    let target = ActorId(m.target.to_hash());
                    messages.insert(m.id().0, (TxId(txid.0), target, staged.len()));
                }
                TxEntry::Receive(id) => {
                    let (parent, actor, at) =
                        messages.remove(id).ok_or(ChainError::InvalidEffectLog)?;
                    received = Some((parent, actor));
                    sender = Some(at);
                }
                _ => {}
            }
        }

        let external = (record.kind == ExecutionKind::External).then(|| {
            externals += 1;
            externals - 1
        });
        let summary = summarize(txid, record.kind, entries, received, error)?;

        // 4. The log itself, for anyone who asks what this transaction did.
        staged.push(StagedTx {
            txid,
            log: log_bytes(log)?,
            summary,
            changes,
            external,
            sender,
        });
        Ok(())
    })?;
    chain.forget_undo_below(UNDO_DEPTH);

    // 5. Every execution the chain ran that was not one of these external
    //    transactions produced effects this node can now see through
    //    `connect_with_observer`. It is reachable
    //    today, without a single actor existing — a `send` in an external
    //    transaction finds no actor, bounces, and the bounce mints a
    //    refund contract under the sender's refund predicate. That
    //    contract is real and in the accumulator, and this node can serve
    //    both a proof and a record for it.
    //    The records go into the block's write only now that the block is
    //    accepted. A failure drops the write, and leaves the chain ahead of
    //    the database, which the caller treats like any other failure after
    //    a connect: as fatal.
    //    `index` is each execution's place among the block's, the order
    //    `staged`, and so `TxIndex::at_height`, keeps.
    //    The blocks below gain this one's parent first, while every block
    //    they keep is below it.
    utxos.apply_history(write, &applied.history)?;
    let records = flamechain::origin::Records::new(&applied.records)?;
    // Each execution's log, and its place among the block's transactions if it is one: a sender's, for the origin
    // of the execution it sent a message to.
    let mut done: Vec<(Blob, Option<usize>)> = Vec::new();
    for (index, staged) in staged.into_iter().enumerate() {
        let StagedTx {
            txid,
            log,
            summary,
            changes,
            external,
            sender,
        } = staged;
        let log_at = Blob::put(write, &log)?;
        // What proves this transaction created its outputs, to a peer
        // taking one of them from this node.
        let origin = if changes
            .iter()
            .any(|change| matches!(change, UtxoEffect::Output { .. }))
        {
            let tx = external.map(|external| &block.transactions[external].tx);
            // And what proves where an internal execution's message came from: the sender's origin, its log kept
            // once.
            if let Some(at) = sender {
                let (sender_log, sender_external) = done[at];
                let tx = sender_external.map(|external| &block.transactions[external].tx);
                let proof = Blob::put(write, &records.origin(at, Vec::new(), tx)?.proof_bytes())?;
                outputindex::set_sender(
                    write,
                    &txid,
                    Origin {
                        proof,
                        log: sender_log,
                    },
                )?;
            }
            Some(Origin {
                proof: Blob::put(write, &records.origin(index, log, tx)?.proof_bytes())?,
                log: log_at,
            })
        } else {
            None
        };
        done.push((log_at, external));
        for change in changes {
            match change {
                UtxoEffect::Input(id) => {
                    utxos.spend(write, &id, height)?;
                    outputindex::spend(
                        write,
                        id,
                        SpendRecord {
                            height,
                            index: index as u32,
                            txid,
                        },
                    )?;
                }
                UtxoEffect::Output {
                    id,
                    predicate,
                    contract,
                    note,
                } => {
                    let output = OutputRecord {
                        height,
                        index: index as u32,
                        txid,
                        predicate,
                        contract: Blob::put(write, &contract)?,
                        note: note.map(|note| Blob::put(write, &note)).transpose()?,
                        // Seconds, as the indexer gave them; the header counts milliseconds.
                        time: block.header.time.map(|time| time / 1000),
                        origin,
                    };
                    utxos.insert_created(write, id, &block.header)?;
                    outputindex::insert(write, id, &output)?;
                }
            }
        }
        txindex::insert(
            write,
            txid,
            index as u32,
            &TxRecord {
                height,
                block: block_id,
                // Seconds, as the indexer gave them; the header counts milliseconds.
                time: block.header.time.map(|time| time / 1000),
                log: log_at,
                summary,
                received_at: None,
            },
        )?;
    }

    let internal = applied
        .records
        .iter()
        .filter(|r| r.kind != ExecutionKind::External)
        .count() as u32;
    let failed = applied
        .records
        .iter()
        .filter(|r| r.kind == ExecutionKind::InternalFailed)
        .count() as u32;

    txindex::insert_block(
        write,
        &block_summary(
            &block.header,
            // Seconds, as the indexer gave them; the header counts milliseconds.
            block.header.time.map(|time| time / 1000),
            block.transactions.len() as u32,
            internal,
            failed,
            size_bytes,
        ),
    )?;

    // 6. Every surviving proof moves to the new tip, and the ids this block
    //    inserted turn from `Transient` into `Committed`. After the removals,
    //    because a deleted leaf has no proof to lift; after the inserts,
    //    because a new id has to be in the map to be promoted.
    utxos.apply_catchup(write, &applied.catchup)?;
    utxos.keep_catchup(write, height, &applied.catchup, &applied.history)?;

    // 7. Whatever the mempool still holds is replayed on the new tip.
    let rebase = match mempool {
        Some(mempool) => {
            let report = mempool.rebase(chain, Some(&applied.catchup));
            if report.dropped != 0 {
                eprintln!(
                    "mempool dropped {} transaction(s) rebasing onto height {height}",
                    report.dropped
                );
            }
            report
        }
        None => RebaseReport {
            kept: 0,
            dropped: 0,
        },
    };

    Ok((applied.id, rebase))
}

/// One execution as the observer saw it, before its bytes have a place in
/// the database.
struct StagedTx {
    txid: TxID,
    log: Vec<u8>,
    summary: TransactionSummary,
    changes: Vec<UtxoEffect>,
    /// Its place among the block's transactions, if it is one.
    external: Option<usize>,
    /// Of an internal execution, the place among the block's executions of the one that sent its message.
    sender: Option<usize>,
}

enum UtxoEffect {
    Input(ContractID),
    Output {
        id: ContractID,
        predicate: [u8; POINT_LEN],
        contract: Vec<u8>,
        note: Option<Vec<u8>>,
    },
}

fn block_summary(
    header: &flamechain::BlockHeader,
    time: Option<u64>,
    transactions: u32,
    internal: u32,
    failed: u32,
    size_bytes: u64,
) -> BlockSummary {
    BlockSummary {
        id: BlockId(header.id().into_bytes()),
        header: BlockHeader {
            version: header.version,
            height: header.height,
            core_block_hash: header.core_block_hash,
            parent: BlockId(header.parent.into_bytes()),
            witness_root: header.witness_root,
            effects_root: header.effects_root,
            state: StateCommitment {
                contracts: header.state.contracts.0,
                actors: header.state.actors,
                available_storage_units: header.state.available_storage_units,
                blocks: header.state.blocks.0,
            },
        },
        time,
        transactions,
        internal,
        failed,
        size_bytes,
    }
}

/// Something the node could not do.
#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    /// The node has no such contract.
    #[error("no contract {0}")]
    UnknownContract(String),
    /// A requested actor, block, or confirmed execution is absent.
    #[error("not found: {0}")]
    NotFound(String),
    /// A request named more items than the method allows.
    #[error("{got} items, at most {max}")]
    Limit {
        /// The bound.
        max: usize,
        /// What was asked for.
        got: usize,
    },
    /// Inbound bytes that this chain will not read as a transaction —
    /// malformed, or well formed and past one of this chain's limits. The
    /// `CellError` says which.
    #[error("the submitted bytes do not decode as a transaction under this chain's limits: {0}")]
    Decode(CellError),
    /// A query argument is not a bounded, data-only Value envelope.
    #[error("invalid actor query argument: {0}")]
    QueryDecode(CellError),
    /// Query execution gas must be positive and fit the node's bound.
    #[error("actor query gas must be 1..={MAX_QUERY_GAS}, got {0}")]
    QueryGasLimit(u64),
    /// A history cursor's block is no longer in the chain.
    #[error("the block at height {height} that the cursor stands on is no longer in the chain")]
    StaleCursor { height: u64 },
    /// A history cursor this node did not write, or wrote for other
    /// addresses.
    #[error("invalid cursor: {0}")]
    Cursor(String),
    /// A lookup's pinned block is no longer the current tip.
    #[error("the expected query block is not the current tip")]
    StaleBlock,
    /// A getter failed without committing effects.
    #[error("actor query failed: {0}")]
    Query(VMError),
    /// An address that does not decode for this node's network.
    #[error("invalid address: {0}")]
    Address(flamekd::Error),
    /// A well-formed address for the other network.
    #[error("invalid address: it is a {address:?} address, and this node is on {node:?}")]
    WrongNetwork { address: Network, node: Network },
    /// The mempool refused a transaction.
    #[error(transparent)]
    Mempool(#[from] MempoolError),
    /// The recorded genesis hash is not the one this node derives.
    #[error("genesis.json records {recorded} but this node derives {derived}")]
    GenesisHashMismatch {
        /// What the file says.
        recorded: String,
        /// What the parameters and allocations give.
        derived: String,
    },
    /// A genesis file that cannot be believed.
    #[error(transparent)]
    Genesis(#[from] GenesisError),
    /// An archived block that will not replay.
    #[error("the block archived at height {height} does not replay: {source}")]
    Replay {
        /// Which height.
        height: u64,
        /// Why.
        source: Box<NodeError>,
    },
    /// A snapshot offered to a data directory that has a chain or a snapshot already, at this path.
    #[error("{0} is there already: a snapshot goes into an empty data directory")]
    NotEmpty(String),
    /// A genesis file with allocations, on a build that cannot have them.
    #[error("this build has no genesis allocations; rebuild with --features devnet")]
    DevnetRequired,
    /// Disk and memory may no longer agree.
    #[error("the archive and memory may disagree at height {height}: {source}")]
    Archive {
        /// Which height.
        height: u64,
        /// Why.
        source: Box<NodeError>,
    },
    /// The chain refused something.
    #[error(transparent)]
    Chain(#[from] ChainError),
    /// A transaction did not verify.
    #[error(transparent)]
    Vm(#[from] VMError),
    /// A proof could not be lifted.
    #[error(transparent)]
    Utreexo(#[from] UtreexoError),
    /// This node's own encoding failed.
    #[error(transparent)]
    Cell(#[from] CellError),

    #[error("coins: {0}")]
    Coins(&'static str),
    /// The archive.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The database.
    #[error(transparent)]
    Db(#[from] DbError),
    /// The database is not what this node wrote.
    #[error("the database: {0}")]
    Database(String),
    /// The core indexer.
    #[error("core indexer: {0}")]
    Indexer(#[from] CoreError),
    /// The filesystem.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
