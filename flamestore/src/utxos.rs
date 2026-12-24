//! Every unspent contract, proven right now.
//!
//! This is the Utreexo bridge. A proof is good for one state of the accumulator only, and a `Catchup` repairs it
//! across exactly one block, so a wallet cannot hold its own proofs unless it follows every block. The node does
//! follow every block. It keeps the forests themselves, of the contracts and of the blocks below the tip, node by
//! node in its database, each update writing the nodes it changed; a proof is read off them when one is asked for.

use flamechain::utreexo::{
    apply_stored, keep_stored, prove_stored, Catchup, Forest, Hash, NodeStore, Proof, UtreexoError,
};
use flamechain::{utreexo_hasher, BlockHash, BlockHeader, BlockLeaf, ContractLeaf};
use flamevm::ContractID;
use readerwriter::{Decodable, Encodable};

use crate::db::{DbError, Nodes, Read, ReadNodes, Table, Write};
use crate::node::NodeError;

/// How many blocks back a coin taken from a peer may be valid at: the catchups a syncing set keeps.
pub const MAX_LIFT: usize = 1_024;

/// Each unspent contract, by id, to the height of the block that created it: none for genesis's.
const UNSPENT: Table = Table("unspent");
/// The forest of the contracts, node by node.
const CONTRACT_NODES: Table = Table("contract_nodes");
/// The forest of the blocks below the tip, node by node.
const BLOCK_NODES: Table = Table("block_nodes");
/// The blocks that created unspent coins, by height: how many of its coins are unspent, then its header.
const ANCESTORS: Table = Table("ancestors");
/// The coins taken from a peer, which no block this node connected created.
const SYNCED: Table = Table("synced");
/// While syncing: `syncing` is there.
const SYNC: Table = Table("sync");
/// Coins spent that a syncing set never had, to the height that spent them.
const SYNC_SPENT: Table = Table("sync_spent");

/// While syncing, each block's catchups by its height, of the contracts and of the blocks below: the first's length
/// in eight bytes, big-endian, then each one's bytes. The newest [`MAX_LIFT`] blocks'.
const CATCHUPS: Table = Table("catchups");

const SYNCING: &[u8] = b"syncing";

/// The catchups of the blocks between two, in order: what lifts a proof from the first to the second.
pub struct Lift(Vec<(Catchup, Catchup)>);

impl Lift {
    /// The proof of contract `id`, lifted.
    ///
    /// # Errors
    ///
    /// If a catchup cannot update it.
    pub fn contract(&self, id: &ContractID, mut proof: Proof) -> Result<Proof, UtreexoError> {
        let hasher = utreexo_hasher::<ContractLeaf>();
        for (catchup, _) in &self.0 {
            proof = catchup.update_proof(&ContractLeaf(*id), proof, &hasher)?;
        }
        Ok(proof)
    }

    /// The proof of block `id` in the accumulator of the blocks below, lifted.
    ///
    /// # Errors
    ///
    /// If a catchup cannot update it.
    pub fn block(&self, id: &BlockHash, mut proof: Proof) -> Result<Proof, UtreexoError> {
        let hasher = utreexo_hasher::<BlockLeaf>();
        for (_, history) in &self.0 {
            proof = history.update_proof(&BlockLeaf(*id), proof, &hasher)?;
        }
        Ok(proof)
    }
}

/// A block's two catchups, as [`UtxoSet::keep_catchup`] keeps them.
fn catchups_from_bytes(bytes: &[u8]) -> Result<(Catchup, Catchup), DbError> {
    let malformed = || DbError::malformed("catchup");
    let (length, rest) = bytes.split_first_chunk::<8>().ok_or_else(malformed)?;
    let length = usize::try_from(u64::from_be_bytes(*length)).map_err(|_| malformed())?;
    let (catchup, history) = rest.split_at_checked(length).ok_or_else(malformed)?;
    let decode = |mut bytes: &[u8]| {
        let catchup = Catchup::decode(&mut bytes).map_err(|_| malformed())?;
        if bytes.is_empty() {
            Ok(catchup)
        } else {
            Err(malformed())
        }
    };
    Ok((decode(catchup)?, decode(history)?))
}

/// The unspent set.
///
/// Beside each coin a block created, it keeps that block's header: with the forest of the blocks below the tip, what
/// proves the header a block of this chain, to a peer taking the coin.
///
/// A node opened from a snapshot starts without the coins below it, which it takes from a peer: until it has every
/// one, the set is syncing. Its forests then hold only part of the whole: the nodes each update made, and those of
/// the proofs of the coins it took, which, once it has every coin, make up the whole. It keeps each block's catchups
/// in the database, to lift a coin taken as of an older block to the tip, and the coins spent that it never had, to leave
/// them out.
#[derive(Debug)]
pub struct UtxoSet {
    /// The coins inserted since the last update of the contracts, which it must commit.
    fresh: Vec<ContractID>,
    /// The blocks that created coins since the last update of the blocks below, which it must commit.
    fresh_blocks: Vec<BlockHash>,
    /// Whether it lacks coins, as the database says.
    syncing: bool,
    /// The version the headers it keeps are read with.
    version: u32,
}

/// Where the in-memory part of a set stood, to go back to when a write is dropped.
#[derive(Clone, Copy, Debug)]
pub struct Mark(usize, usize);

/// A proof taken from a peer does not lead to a root of the forest it is to be kept in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotOfTheForest;

fn contract_leaf(id: &ContractID) -> Hash {
    utreexo_hasher::<ContractLeaf>().leaf(&ContractLeaf(*id))
}

fn id_of(key: &[u8]) -> Result<ContractID, DbError> {
    key.try_into()
        .map_err(|_| DbError::malformed("contract id"))
}

fn height_of(bytes: &[u8]) -> Result<u64, DbError> {
    <[u8; 8]>::try_from(bytes)
        .map(u64::from_be_bytes)
        .map_err(|_| DbError::malformed("height"))
}

impl UtxoSet {
    /// The set in a database, its headers of `version`.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn open(read: &impl Read, version: u32) -> Result<Self, DbError> {
        Ok(Self {
            fresh: Vec::new(),
            fresh_blocks: Vec::new(),
            syncing: read.get(SYNC, SYNCING)?.is_some(),
            version,
        })
    }

    /// Has the set syncing: of a node opened from a snapshot.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn start_sync(&mut self, write: &mut impl Write) -> Result<(), DbError> {
        write.put(SYNC, SYNCING, &[])?;
        self.syncing = true;
        Ok(())
    }

    /// Whether it lacks coins it is to take from a peer.
    pub fn is_syncing(&self) -> bool {
        self.syncing
    }

    /// It has every coin, from the commit of `write` on; [`Self::synced`] says so once it is committed.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn end_sync(&self, write: &mut impl Write) -> Result<(), DbError> {
        write.delete(SYNC, SYNCING)?;
        let mut spent = Vec::new();
        write.scan(SYNC_SPENT, &[], &mut |key, _| {
            spent.push(key.to_vec());
            true
        })?;
        for key in spent {
            write.delete(SYNC_SPENT, &key)?;
        }
        let mut catchups = Vec::new();
        write.scan(CATCHUPS, &[], &mut |key, _| {
            catchups.push(key.to_vec());
            true
        })?;
        for key in catchups {
            write.delete(CATCHUPS, &key)?;
        }
        Ok(())
    }

    /// The write of [`Self::end_sync`] is committed.
    pub fn synced(&mut self) {
        self.syncing = false;
    }

    /// Where its in-memory part stands now.
    pub fn mark(&self) -> Mark {
        Mark(self.fresh.len(), self.fresh_blocks.len())
    }

    /// Goes back to `mark`, of a write that is dropped.
    pub fn rewind(&mut self, Mark(fresh, blocks): Mark) {
        self.fresh.truncate(fresh);
        self.fresh_blocks.truncate(blocks);
    }

    /// Takes in a coin from a peer, its proof valid in `contracts`, the forest at the tip; and but for a coin of
    /// genesis, the header of the block that created it, and its proof in `blocks`, the forest of the blocks below
    /// the tip, or `Transient` for the tip's own.
    ///
    /// # Errors
    ///
    /// If a proof does not lead to a root of its forest: then the caller drops the write.
    pub fn insert_synced(
        &mut self,
        write: &mut impl Write,
        id: ContractID,
        proof: &Proof,
        born: Option<(BlockHeader, &Proof)>,
        contracts: &Forest,
        blocks: &Forest,
    ) -> Result<(), NodeError> {
        const NOT_OF_THE_FOREST: NodeError = NodeError::Coins("a coin proven is not of the forest");
        let path = proof.as_path().ok_or(NOT_OF_THE_FOREST)?;
        if let Some((header, proof)) = &born {
            if let Some(path) = proof.as_path() {
                let hasher = utreexo_hasher::<BlockLeaf>();
                let leaf = BlockLeaf(header.id());
                let mut nodes = Nodes {
                    write: &mut *write,
                    table: BLOCK_NODES,
                };
                if !keep_stored(&mut nodes, blocks, &leaf, path, &hasher)? {
                    return Err(NOT_OF_THE_FOREST);
                }
            } else {
                self.fresh_blocks.push(header.id());
            }
        }
        let hasher = utreexo_hasher::<ContractLeaf>();
        let mut nodes = Nodes {
            write: &mut *write,
            table: CONTRACT_NODES,
        };
        if !keep_stored(&mut nodes, contracts, &ContractLeaf(id), path, &hasher)? {
            return Err(NOT_OF_THE_FOREST);
        }
        write.put(SYNCED, &id, &[])?;
        match born {
            Some((header, _)) => self.enter(write, id, &header)?,
            None => write.put(UNSPENT, &id, &[])?,
        }
        Ok(())
    }

    /// The coins taken from a peer and unspent.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn synced_coins(&self, read: &impl Read) -> Result<Vec<ContractID>, DbError> {
        keys(read, SYNCED, &[], usize::MAX)
    }

    /// The header of the block that created coin `id`, and its proof in `blocks`, the forest of the blocks below the
    /// tip: `Transient` for the tip's own. None for a coin of genesis.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn born(
        &self,
        read: &impl Read,
        id: &ContractID,
        blocks: &Forest,
    ) -> Result<Option<(BlockHeader, Proof)>, DbError> {
        let Some(height) = read.get(UNSPENT, id)? else {
            return Ok(None);
        };
        if height.is_empty() {
            return Ok(None);
        }
        let Some(ancestor) = read.get(ANCESTORS, &height)? else {
            return Err(DbError::malformed("coin, of a block not kept"));
        };
        let header = flamechain::BlockHeader::from_bytes_bounded(
            ancestor.get(8..).unwrap_or_default(),
            self.version,
        )
        .map_err(|_| DbError::malformed("header"))?;
        let leaf = utreexo_hasher::<BlockLeaf>().leaf(&BlockLeaf(header.id()));
        let nodes = ReadNodes {
            read,
            table: BLOCK_NODES,
        };
        let proof = prove_stored(&nodes, blocks, &leaf)?.unwrap_or(Proof::Transient);
        Ok(Some((header, proof)))
    }

    /// Records coin `id` as unspent and created by the block of `header`.
    fn enter(
        &mut self,
        write: &mut impl Write,
        id: ContractID,
        header: &BlockHeader,
    ) -> Result<(), NodeError> {
        let height = header.height.to_be_bytes();
        if write.get(UNSPENT, &id)?.is_some() {
            return Ok(());
        }
        write.put(UNSPENT, &id, &height)?;
        let ancestor = match write.get(ANCESTORS, &height)? {
            Some(mut ancestor) => {
                let coins = height_of(&ancestor[..8.min(ancestor.len())])? + 1;
                ancestor[..8].copy_from_slice(&coins.to_be_bytes());
                ancestor
            }
            None => [&1u64.to_be_bytes()[..], &header.to_bytes()?].concat(),
        };
        write.put(ANCESTORS, &height, &ancestor)?;
        Ok(())
    }

    /// Up to `count` unspent contracts after `after`, in id order.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn ids_after(
        &self,
        read: &impl Read,
        after: Option<&ContractID>,
        count: usize,
    ) -> Result<Vec<ContractID>, DbError> {
        let Some(after) = after else {
            return keys(read, UNSPENT, &[], count);
        };
        // The first key above `after`: `after` itself followed by a zero byte.
        let mut ids = Vec::new();
        let mut failed = None;
        let from = [&after[..], &[0]].concat();
        read.scan_from(UNSPENT, &from, &mut |key, _| {
            if ids.len() == count {
                return false;
            }
            match id_of(key) {
                Ok(id) => ids.push(id),
                Err(error) => failed = Some(error),
            }
            failed.is_none()
        })?;
        failed.map_or(Ok(ids), Err)
    }

    /// Forgets a contract spent at `height`; one it never had, it remembers as spent while syncing.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn spend(
        &mut self,
        write: &mut impl Write,
        id: &ContractID,
        height: u64,
    ) -> Result<(), DbError> {
        write.delete(SYNCED, id)?;
        match write.get(UNSPENT, id)? {
            Some(born) => {
                write.delete(UNSPENT, id)?;
                if !born.is_empty() {
                    if let Some(mut ancestor) = write.get(ANCESTORS, &born)? {
                        let coins = height_of(&ancestor[..8.min(ancestor.len())])?;
                        if coins <= 1 {
                            write.delete(ANCESTORS, &born)?;
                        } else {
                            ancestor[..8].copy_from_slice(&(coins - 1).to_be_bytes());
                            write.put(ANCESTORS, &born, &ancestor)?;
                        }
                    }
                }
            }
            None if self.syncing => write.put(SYNC_SPENT, id, &height.to_be_bytes())?,
            None => {}
        }
        Ok(())
    }

    /// Whether a coin it never had was spent above `height`.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn spent_above(
        &self,
        read: &impl Read,
        id: &ContractID,
        height: u64,
    ) -> Result<bool, DbError> {
        Ok(match read.get(SYNC_SPENT, id)? {
            Some(spent) => height_of(&spent)? > height,
            None => false,
        })
    }

    /// Keeps the catchups of the block at `height`, of the contracts and of the blocks below, in its write, while
    /// syncing: the newest [`MAX_LIFT`] blocks'.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn keep_catchup(
        &self,
        write: &mut impl Write,
        height: u64,
        catchup: &Catchup,
        history: &Catchup,
    ) -> Result<(), DbError> {
        if !self.syncing {
            return Ok(());
        }
        let catchup = catchup.encode_to_vec();
        let mut bytes = (catchup.len() as u64).to_be_bytes().to_vec();
        bytes.extend_from_slice(&catchup);
        bytes.extend_from_slice(&history.encode_to_vec());
        write.put(CATCHUPS, &height.to_be_bytes(), &bytes)?;
        let Some(oldest) = height.checked_sub(MAX_LIFT as u64 - 1) else {
            return Ok(());
        };
        let mut old = Vec::new();
        write.scan(CATCHUPS, &[], &mut |key, _| {
            let below = key < &oldest.to_be_bytes()[..];
            if below {
                old.push(key.to_vec());
            }
            below
        })?;
        for key in old {
            write.delete(CATCHUPS, &key)?;
        }
        Ok(())
    }

    /// The catchups that lift a proof valid as of the block at `from` to the block at `to`. `None` if one between is
    /// not kept.
    ///
    /// # Errors
    ///
    /// If the database fails, or a catchup kept does not decode.
    pub fn lift(&self, read: &impl Read, from: u64, to: u64) -> Result<Option<Lift>, DbError> {
        if to.saturating_sub(from) > MAX_LIFT as u64 {
            return Ok(None);
        }
        let mut catchups = Vec::new();
        for height in from + 1..=to {
            let Some(bytes) = read.get(CATCHUPS, &height.to_be_bytes())? else {
                return Ok(None);
            };
            catchups.push(catchups_from_bytes(&bytes)?);
        }
        Ok(Some(Lift(catchups)))
    }

    /// Records a contract of genesis. It is not in the forest until the genesis catchup, which `apply_catchup` is
    /// what applies.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn insert_transient(
        &mut self,
        write: &mut impl Write,
        id: ContractID,
    ) -> Result<(), DbError> {
        write.put(UNSPENT, &id, &[])?;
        self.fresh.push(id);
        Ok(())
    }

    /// Records a contract the block of `header`, the tip, created. Neither it nor the block is in its forest yet:
    /// `apply_catchup` puts the contract in, and the next block's `apply_history` the block.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn insert_created(
        &mut self,
        write: &mut impl Write,
        id: ContractID,
        header: &BlockHeader,
    ) -> Result<(), NodeError> {
        self.enter(write, id, header)?;
        self.fresh.push(id);
        let block = header.id();
        if !self.fresh_blocks.contains(&block) {
            self.fresh_blocks.push(block);
        }
        Ok(())
    }

    /// The proof of an unspent contract in `contracts`, the forest at the tip.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn get(
        &self,
        read: &impl Read,
        id: &ContractID,
        contracts: &Forest,
    ) -> Result<Option<Proof>, DbError> {
        if read.get(UNSPENT, id)?.is_none() {
            return Ok(None);
        }
        let nodes = ReadNodes {
            read,
            table: CONTRACT_NODES,
        };
        prove_stored(&nodes, contracts, &contract_leaf(id))
    }

    /// Whether contract `id` is unspent.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn contains(&self, read: &impl Read, id: &ContractID) -> Result<bool, DbError> {
        Ok(read.get(UNSPENT, id)?.is_some())
    }

    /// How many contracts are unspent.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn len(&self, read: &impl Read) -> Result<u64, DbError> {
        read.count(UNSPENT)
    }

    /// Brings the forest of the contracts through one block.
    ///
    /// The contracts inserted since must now be in it. `update_proof` does not fail a transient item the block did
    /// not commit, and a forest missing a contract this set holds would serve no proof for it; every one was inserted
    /// by a block or by genesis, so if the accumulator did not commit it, this node is wrong about which contracts
    /// exist. A failure is not recoverable: every caller treats it as fatal.
    ///
    /// # Errors
    ///
    /// If a contract inserted is not in the forest, or the database fails.
    pub fn apply_catchup(
        &mut self,
        write: &mut impl Write,
        catchup: &Catchup,
    ) -> Result<(), NodeError> {
        let mut nodes = Nodes {
            write,
            table: CONTRACT_NODES,
        };
        apply_stored(&mut nodes, catchup)?;
        for id in std::mem::take(&mut self.fresh) {
            if !is_leaf(&nodes, &contract_leaf(&id))? {
                return Err(UtreexoError::InvalidProof.into());
            }
        }
        Ok(())
    }

    /// Brings the forest of the blocks below through one more, which commits the one just below it. Before the coins
    /// this one created come in: the blocks they name are then all below. A failure is as fatal as one of
    /// `apply_catchup`.
    ///
    /// # Errors
    ///
    /// If a block inserted is not in the forest, or the database fails.
    pub fn apply_history(
        &mut self,
        write: &mut impl Write,
        history: &Catchup,
    ) -> Result<(), NodeError> {
        let mut nodes = Nodes {
            write,
            table: BLOCK_NODES,
        };
        apply_stored(&mut nodes, history)?;
        let hasher = utreexo_hasher::<BlockLeaf>();
        for block in std::mem::take(&mut self.fresh_blocks) {
            if !is_leaf(&nodes, &hasher.leaf(&BlockLeaf(block)))? {
                return Err(UtreexoError::InvalidProof.into());
            }
        }
        Ok(())
    }
}

/// Whether `nodes` holds a leaf of hash `leaf`.
fn is_leaf(nodes: &impl NodeStore<Error = DbError>, leaf: &Hash) -> Result<bool, DbError> {
    Ok(nodes.node(leaf)?.is_some_and(|node| node.level == 0))
}

/// Up to `count` contract ids, the keys of `table` under `prefix`.
fn keys(
    read: &impl Read,
    table: Table,
    prefix: &[u8],
    count: usize,
) -> Result<Vec<ContractID>, DbError> {
    let mut ids = Vec::new();
    let mut failed = None;
    read.scan(table, prefix, &mut |key, _| {
        if ids.len() == count {
            return false;
        }
        match id_of(key) {
            Ok(id) => ids.push(id),
            Err(error) => failed = Some(error),
        }
        failed.is_none()
    })?;
    failed.map_or(Ok(ids), Err)
}

/// A table's entries, keys and values, in key order.
#[cfg(test)]
pub(crate) type Entries = Vec<(Vec<u8>, Vec<u8>)>;

/// Each entry of both forests' tables, of the contracts and of the blocks below, as stored.
#[cfg(test)]
pub(crate) fn stored_forests(read: &impl Read) -> Result<[Entries; 2], DbError> {
    let mut forests = [Vec::new(), Vec::new()];
    for (table, entries) in [CONTRACT_NODES, BLOCK_NODES].into_iter().zip(&mut forests) {
        read.scan(table, &[], &mut |key, value| {
            entries.push((key.to_vec(), value.to_vec()));
            true
        })?;
    }
    Ok(forests)
}
