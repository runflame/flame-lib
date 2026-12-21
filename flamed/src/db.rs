//! The node's database: tables of raw keys and values, written one transaction at a time.
//!
//! The indexes see only [`Database`], [`Read`] and [`Write`], so the engine can be changed behind them. [`Redb`] is
//! the one the node uses. A [`Write`] dropped without [`Write::commit`] leaves nothing behind, and a committed one is
//! there whole after a crash, so writing each block in one transaction keeps the indexes at a block boundary.

use std::path::Path;

use flamechain::utreexo::{Hash, NodeStore, StoredNode};
use redb::ReadableTable;

/// A table: raw byte keys, in byte order, to raw byte values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table(pub &'static str);

/// What the database failed with, as its engine told it.
#[derive(Debug, thiserror::Error)]
#[error("database: {0}")]
pub struct DbError(String);

impl DbError {
    /// Bytes in the database that are not what this node wrote: `what` names them.
    pub(crate) fn malformed(what: &str) -> Self {
        Self(format!("a malformed {what}"))
    }
}

/// A database of tables.
pub trait Database {
    /// A snapshot to read from.
    type Read<'a>: Read
    where
        Self: 'a;
    /// A transaction to write in; the only one while it lives.
    type Write<'a>: Write
    where
        Self: 'a;

    /// A snapshot of what is committed now.
    ///
    /// # Errors
    ///
    /// If the engine fails.
    fn read(&self) -> Result<Self::Read<'_>, DbError>;

    /// A new write transaction.
    ///
    /// # Errors
    ///
    /// If the engine fails.
    fn write(&self) -> Result<Self::Write<'_>, DbError>;
}

/// Reading tables.
pub trait Read {
    /// The value under `key`, if there is one.
    ///
    /// # Errors
    ///
    /// If the engine fails.
    fn get(&self, table: Table, key: &[u8]) -> Result<Option<Vec<u8>>, DbError>;

    /// Each entry whose key begins with `prefix`, in key order, handed to `each` until it returns false.
    ///
    /// # Errors
    ///
    /// If the engine fails.
    fn scan(
        &self,
        table: Table,
        prefix: &[u8],
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), DbError>;

    /// Each entry whose key begins with `prefix`, and is below `before` if that is given, in descending key order,
    /// handed to `each` until it returns false.
    ///
    /// # Errors
    ///
    /// If the engine fails.
    fn scan_back(
        &self,
        table: Table,
        prefix: &[u8],
        before: Option<&[u8]>,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), DbError>;

    /// Each entry from the key `from` on, in key order, handed to `each` until it returns false.
    ///
    /// # Errors
    ///
    /// If the engine fails.
    fn scan_from(
        &self,
        table: Table,
        from: &[u8],
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), DbError>;

    /// How many entries `table` holds.
    ///
    /// # Errors
    ///
    /// If the engine fails.
    fn count(&self, table: Table) -> Result<u64, DbError>;
}

/// Writing tables. Reads see what this transaction wrote.
pub trait Write: Read {
    /// Puts `value` under `key`, in place of what was there.
    ///
    /// # Errors
    ///
    /// If the engine fails.
    fn put(&mut self, table: Table, key: &[u8], value: &[u8]) -> Result<(), DbError>;

    /// Removes what is under `key`, if anything.
    ///
    /// # Errors
    ///
    /// If the engine fails.
    fn delete(&mut self, table: Table, key: &[u8]) -> Result<(), DbError>;

    /// Makes everything written visible, and durable, at once.
    ///
    /// # Errors
    ///
    /// If the engine fails; then nothing was written.
    fn commit(self) -> Result<(), DbError>;
}

fn failed(error: impl Into<redb::Error>) -> DbError {
    DbError(error.into().to_string())
}

fn definition(table: Table) -> redb::TableDefinition<'static, &'static [u8], &'static [u8]> {
    redb::TableDefinition::new(table.0)
}

/// The database in a redb file.
pub struct Redb(redb::Database);

impl Redb {
    /// Opens the database at `path`, creating it if there is none.
    ///
    /// # Errors
    ///
    /// If the engine fails, or another process has it open.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        redb::Database::create(path).map(Self).map_err(failed)
    }
}

impl Database for Redb {
    type Read<'a> = redb::ReadTransaction;
    type Write<'a> = RedbWrite;

    fn read(&self) -> Result<redb::ReadTransaction, DbError> {
        redb::ReadableDatabase::begin_read(&self.0).map_err(failed)
    }

    fn write(&self) -> Result<RedbWrite, DbError> {
        self.0.begin_write().map(RedbWrite).map_err(failed)
    }
}

/// Entries of `table` from `from` on.
fn scan_table_from(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    from: &[u8],
    each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
) -> Result<(), DbError> {
    for entry in table.range(from..).map_err(failed)? {
        let (key, value) = entry.map_err(failed)?;
        if !each(key.value(), value.value()) {
            break;
        }
    }
    Ok(())
}

/// Entries of `table` from `prefix` on, while they begin with it.
fn scan_table(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    prefix: &[u8],
    each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
) -> Result<(), DbError> {
    for entry in table.range(prefix..).map_err(failed)? {
        let (key, value) = entry.map_err(failed)?;
        if !key.value().starts_with(prefix) || !each(key.value(), value.value()) {
            break;
        }
    }
    Ok(())
}

/// The least key above every key that begins with `prefix`; none if every key above it begins with it.
fn after_prefix(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.pop() {
        if last < u8::MAX {
            end.push(last + 1);
            return Some(end);
        }
    }
    None
}

/// Entries of `table` that begin with `prefix` and are below `before`, from the last down.
fn scan_table_back(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    prefix: &[u8],
    before: Option<&[u8]>,
    each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
) -> Result<(), DbError> {
    use std::ops::Bound::{Excluded, Included, Unbounded};
    let end = after_prefix(prefix);
    let upper = match (before, end.as_deref()) {
        (Some(before), Some(end)) => Excluded(before.min(end)),
        (Some(bound), None) | (None, Some(bound)) => Excluded(bound),
        (None, None) => Unbounded,
    };
    let range: (std::ops::Bound<&[u8]>, std::ops::Bound<&[u8]>) = (Included(prefix), upper);
    for entry in table.range(range).map_err(failed)?.rev() {
        let (key, value) = entry.map_err(failed)?;
        if !key.value().starts_with(prefix) || !each(key.value(), value.value()) {
            break;
        }
    }
    Ok(())
}

impl Read for redb::ReadTransaction {
    fn get(&self, table: Table, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        match self.open_table(definition(table)) {
            Ok(table) => Ok(table
                .get(key)
                .map_err(failed)?
                .map(|value| value.value().to_vec())),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(None),
            Err(error) => Err(failed(error)),
        }
    }

    fn scan(
        &self,
        table: Table,
        prefix: &[u8],
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), DbError> {
        match self.open_table(definition(table)) {
            Ok(table) => scan_table(&table, prefix, each),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(()),
            Err(error) => Err(failed(error)),
        }
    }

    fn scan_back(
        &self,
        table: Table,
        prefix: &[u8],
        before: Option<&[u8]>,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), DbError> {
        match self.open_table(definition(table)) {
            Ok(table) => scan_table_back(&table, prefix, before, each),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(()),
            Err(error) => Err(failed(error)),
        }
    }

    fn scan_from(
        &self,
        table: Table,
        from: &[u8],
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), DbError> {
        match self.open_table(definition(table)) {
            Ok(table) => scan_table_from(&table, from, each),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(()),
            Err(error) => Err(failed(error)),
        }
    }

    fn count(&self, table: Table) -> Result<u64, DbError> {
        match self.open_table(definition(table)) {
            Ok(table) => redb::ReadableTableMetadata::len(&table).map_err(failed),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(0),
            Err(error) => Err(failed(error)),
        }
    }
}

/// A redb write transaction.
pub struct RedbWrite(redb::WriteTransaction);

impl Read for RedbWrite {
    fn get(&self, table: Table, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        let table = self.0.open_table(definition(table)).map_err(failed)?;
        let value = table
            .get(key)
            .map_err(failed)?
            .map(|value| value.value().to_vec());
        Ok(value)
    }

    fn scan(
        &self,
        table: Table,
        prefix: &[u8],
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), DbError> {
        let table = self.0.open_table(definition(table)).map_err(failed)?;
        scan_table(&table, prefix, each)
    }

    fn scan_back(
        &self,
        table: Table,
        prefix: &[u8],
        before: Option<&[u8]>,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), DbError> {
        let table = self.0.open_table(definition(table)).map_err(failed)?;
        scan_table_back(&table, prefix, before, each)
    }

    fn scan_from(
        &self,
        table: Table,
        from: &[u8],
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), DbError> {
        let table = self.0.open_table(definition(table)).map_err(failed)?;
        scan_table_from(&table, from, each)
    }

    fn count(&self, table: Table) -> Result<u64, DbError> {
        let table = self.0.open_table(definition(table)).map_err(failed)?;
        redb::ReadableTableMetadata::len(&table).map_err(failed)
    }
}

impl Write for RedbWrite {
    fn put(&mut self, table: Table, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        let mut table = self.0.open_table(definition(table)).map_err(failed)?;
        table.insert(key, value).map_err(failed)?;
        Ok(())
    }

    fn delete(&mut self, table: Table, key: &[u8]) -> Result<(), DbError> {
        let mut table = self.0.open_table(definition(table)).map_err(failed)?;
        table.remove(key).map_err(failed)?;
        Ok(())
    }

    fn commit(self) -> Result<(), DbError> {
        self.0.commit().map_err(failed)
    }
}

/// The nodes of a stored Utreexo forest in one table of a write transaction.
pub struct Nodes<'w, W> {
    /// The transaction.
    pub write: &'w mut W,
    /// The table of the nodes.
    pub table: Table,
}

/// A node's bytes: `level (1) ‖ flags (1) [‖ left ‖ right] [‖ parent]`, flag bit 0 for children and bit 1 for a
/// parent.
fn node_bytes(node: &StoredNode) -> Vec<u8> {
    let mut bytes = vec![
        node.level,
        u8::from(node.children.is_some()) | u8::from(node.parent.is_some()) << 1,
    ];
    if let Some((left, right)) = node.children {
        bytes.extend_from_slice(&left.0);
        bytes.extend_from_slice(&right.0);
    }
    if let Some(parent) = node.parent {
        bytes.extend_from_slice(&parent.0);
    }
    bytes
}

fn node_from_bytes(bytes: &[u8]) -> Result<StoredNode, DbError> {
    let malformed = || DbError("a malformed forest node".to_owned());
    let (&[level, flags], mut rest) = bytes.split_first_chunk::<2>().ok_or_else(malformed)?;
    if flags > 3 {
        return Err(malformed());
    }
    let mut hash = || -> Result<Hash, DbError> {
        let (hash, after) = rest.split_first_chunk::<32>().ok_or_else(malformed)?;
        rest = after;
        Ok(Hash(*hash))
    };
    let children = if flags & 1 != 0 {
        Some((hash()?, hash()?))
    } else {
        None
    };
    let parent = if flags & 2 != 0 { Some(hash()?) } else { None };
    if !rest.is_empty() {
        return Err(malformed());
    }
    Ok(StoredNode {
        level,
        children,
        parent,
    })
}

impl<W: Write> NodeStore for Nodes<'_, W> {
    type Error = DbError;

    fn node(&self, hash: &Hash) -> Result<Option<StoredNode>, DbError> {
        self.write
            .get(self.table, &hash.0)?
            .map(|bytes| node_from_bytes(&bytes))
            .transpose()
    }

    fn put_node(&mut self, hash: Hash, node: StoredNode) -> Result<(), DbError> {
        self.write.put(self.table, &hash.0, &node_bytes(&node))
    }

    fn remove_node(&mut self, hash: &Hash) -> Result<(), DbError> {
        self.write.delete(self.table, &hash.0)
    }
}

/// The nodes of a stored Utreexo forest in one table, to read: what proves a leaf. Writing them fails.
pub struct ReadNodes<'r, R> {
    /// What it reads from.
    pub read: &'r R,
    /// The table of the nodes.
    pub table: Table,
}

impl<R: Read> NodeStore for ReadNodes<'_, R> {
    type Error = DbError;

    fn node(&self, hash: &Hash) -> Result<Option<StoredNode>, DbError> {
        self.read
            .get(self.table, &hash.0)?
            .map(|bytes| node_from_bytes(&bytes))
            .transpose()
    }

    fn put_node(&mut self, _: Hash, _: StoredNode) -> Result<(), DbError> {
        Err(DbError("a forest read is not written".to_owned()))
    }

    fn remove_node(&mut self, _: &Hash) -> Result<(), DbError> {
        Err(DbError("a forest read is not written".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use flamechain::utreexo::{apply_stored, prove_stored, utreexo_hasher, Forest, Proof};
    use flamechain::ContractLeaf;
    use tempfile::TempDir;

    use super::*;

    const T: Table = Table("t");
    const NODES: Table = Table("nodes");

    fn all(read: &impl Read, table: Table, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut found = Vec::new();
        read.scan(table, prefix, &mut |key, value| {
            found.push((key.to_vec(), value.to_vec()));
            true
        })
        .expect("scans");
        found
    }

    #[test]
    fn a_write_is_seen_by_readers_once_committed_and_by_itself_at_once() {
        let dir = TempDir::new().expect("temp dir");
        let db = Redb::open(&dir.path().join("db")).expect("opens");
        assert_eq!(
            db.read().unwrap().get(T, b"k").unwrap(),
            None,
            "no table yet"
        );

        let mut write = db.write().unwrap();
        write.put(T, b"k", b"v").unwrap();
        assert_eq!(write.get(T, b"k").unwrap(), Some(b"v".to_vec()));
        let before = db.read().unwrap();
        write.commit().unwrap();
        assert_eq!(
            before.get(T, b"k").unwrap(),
            None,
            "a snapshot stays as it was"
        );
        assert_eq!(
            db.read().unwrap().get(T, b"k").unwrap(),
            Some(b"v".to_vec())
        );
    }

    #[test]
    fn a_write_dropped_uncommitted_leaves_nothing() {
        let dir = TempDir::new().expect("temp dir");
        let db = Redb::open(&dir.path().join("db")).expect("opens");
        let mut write = db.write().unwrap();
        write.put(T, b"k", b"v").unwrap();
        drop(write);
        assert_eq!(db.read().unwrap().get(T, b"k").unwrap(), None);
    }

    #[test]
    fn a_scan_gives_the_keys_under_a_prefix_in_order_until_told_to_stop() {
        let dir = TempDir::new().expect("temp dir");
        let db = Redb::open(&dir.path().join("db")).expect("opens");
        let mut write = db.write().unwrap();
        for key in [&b"b2"[..], b"a1", b"b1", b"c", b"b3", b"b"] {
            write.put(T, key, b"x").unwrap();
        }
        write.delete(T, b"b3").unwrap();
        let mut keys = Vec::new();
        write
            .scan(T, b"b", &mut |key, _| {
                keys.push(key.to_vec());
                keys.len() < 2
            })
            .unwrap();
        assert_eq!(
            keys,
            [b"b".to_vec(), b"b1".to_vec()],
            "in order, and it stops when told"
        );
        write.commit().unwrap();
        let read = db.read().unwrap();
        assert_eq!(
            all(&read, T, b"b"),
            [
                (b"b".to_vec(), b"x".to_vec()),
                (b"b1".to_vec(), b"x".to_vec()),
                (b"b2".to_vec(), b"x".to_vec())
            ]
        );
        assert_eq!(all(&read, Table("none"), b""), []);
    }

    fn all_back(
        read: &impl Read,
        table: Table,
        prefix: &[u8],
        before: Option<&[u8]>,
    ) -> Vec<Vec<u8>> {
        let mut found = Vec::new();
        read.scan_back(table, prefix, before, &mut |key, _| {
            found.push(key.to_vec());
            true
        })
        .expect("scans");
        found
    }

    #[test]
    fn a_scan_back_gives_a_prefix_from_the_last_key_down_below_a_bound() {
        let dir = TempDir::new().expect("temp dir");
        let db = Redb::open(&dir.path().join("db")).expect("opens");
        let mut write = db.write().unwrap();
        for key in [
            &b"a"[..],
            b"b\x00",
            b"b\x01",
            b"b\xff",
            b"b\xff\xff",
            b"c",
            b"\xff\xff",
        ] {
            write.put(T, key, b"").unwrap();
        }
        let keys = |keys: &[&[u8]]| keys.iter().map(|key| key.to_vec()).collect::<Vec<_>>();
        let b = keys(&[b"b\xff\xff", b"b\xff", b"b\x01", b"b\x00"]);
        assert_eq!(all_back(&write, T, b"b", None), b, "in the write");
        write.commit().unwrap();
        let read = db.read().unwrap();
        assert_eq!(all_back(&read, T, b"b", None), b);
        assert_eq!(
            all_back(&read, T, b"b", Some(b"b\xff")),
            keys(&[b"b\x01", b"b\x00"])
        );
        assert_eq!(
            all_back(&read, T, b"b", Some(b"z")),
            b,
            "a bound above the prefix"
        );
        assert_eq!(all_back(&read, T, b"\xff", None), keys(&[b"\xff\xff"]));
        assert_eq!(all_back(&read, T, b"", Some(b"b")), keys(&[b"a"]));
        assert_eq!(
            all_back(&read, Table("none"), b"", None),
            Vec::<Vec<u8>>::new()
        );

        let mut first = Vec::new();
        read.scan_back(T, b"", None, &mut |key, _| {
            first.push(key.to_vec());
            false
        })
        .unwrap();
        assert_eq!(first, keys(&[b"\xff\xff"]), "it stops when told");
        assert_eq!(read.count(T).unwrap(), 7);
        assert_eq!(read.count(Table("none")).unwrap(), 0);
    }

    #[test]
    fn what_is_committed_is_there_after_reopening() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("db");
        let db = Redb::open(&path).expect("opens");
        let mut write = db.write().unwrap();
        write.put(T, b"k", b"v").unwrap();
        write.commit().unwrap();
        drop(db);
        let db = Redb::open(&path).expect("reopens");
        assert_eq!(
            db.read().unwrap().get(T, b"k").unwrap(),
            Some(b"v".to_vec())
        );
    }

    #[test]
    fn a_forest_stored_in_the_database_is_the_one_stored_in_memory() {
        let dir = TempDir::new().expect("temp dir");
        let db = Redb::open(&dir.path().join("db")).expect("opens");
        let hasher = utreexo_hasher::<ContractLeaf>();
        let mut memory: HashMap<Hash, StoredNode> = HashMap::new();
        let mut forest = Forest::new();
        let mut live: Vec<[u8; 32]> = Vec::new();
        for block in 0u8..6 {
            let mut work = forest.work_forest();
            if block > 1 {
                for id in [live.remove(0), live.remove(live.len() / 2)] {
                    let proof = prove_stored(&memory, &forest, &hasher.leaf(&ContractLeaf(id)))
                        .unwrap()
                        .expect("a live leaf");
                    work.delete(&ContractLeaf(id), proof, &hasher)
                        .expect("deletes");
                }
            }
            for n in 0..5u8 {
                let id = [block * 10 + n; 32];
                work.insert(&ContractLeaf(id), &hasher);
                live.push(id);
            }
            let (next, catchup) = work.normalize(&hasher);
            forest = next;
            apply_stored(&mut memory, &catchup).unwrap();
            let mut write = db.write().unwrap();
            apply_stored(
                &mut Nodes {
                    write: &mut write,
                    table: NODES,
                },
                &catchup,
            )
            .unwrap();
            write.commit().unwrap();
        }

        let read = db.read().unwrap();
        let stored = all(&read, NODES, b"");
        assert_eq!(stored.len(), memory.len(), "the same nodes");
        for (key, value) in stored {
            let hash = Hash(key.try_into().expect("a hash"));
            assert_eq!(
                Some(node_from_bytes(&value).unwrap()),
                memory.get(&hash).copied()
            );
        }
        let mut write = db.write().unwrap();
        let nodes = Nodes {
            write: &mut write,
            table: NODES,
        };
        for id in &live {
            let leaf = hasher.leaf(&ContractLeaf(*id));
            let proof = prove_stored(&nodes, &forest, &leaf)
                .unwrap()
                .expect("proven");
            let Proof::Committed(path) = proof else {
                panic!("a stored leaf is committed")
            };
            forest
                .verify(&ContractLeaf(*id), &path, &hasher)
                .expect("verifies");
        }
    }

    #[test]
    fn a_node_round_trips_its_bytes_and_nothing_else_decodes() {
        let nodes = [
            StoredNode {
                level: 0,
                children: None,
                parent: None,
            },
            StoredNode {
                level: 3,
                children: Some((Hash([1; 32]), Hash([2; 32]))),
                parent: Some(Hash([3; 32])),
            },
            StoredNode {
                level: 0,
                children: None,
                parent: Some(Hash([4; 32])),
            },
        ];
        for node in nodes {
            let bytes = node_bytes(&node);
            assert_eq!(node_from_bytes(&bytes).unwrap(), node);
            let mut longer = bytes.clone();
            longer.push(0);
            assert!(node_from_bytes(&longer).is_err());
            assert!(node_from_bytes(&bytes[..bytes.len() - 1]).is_err());
        }
        assert!(node_from_bytes(&[0, 4]).is_err());
    }
}
