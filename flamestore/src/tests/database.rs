//! The node's database: what it holds is the node's state, so opening reads it instead of replaying the archive.

use flamekd::util::RECEIVING;
use tempfile::TempDir;

use super::snapshot::{address, b_pays_a, every_coin, opened_from, three_blocks, three_blocks_in};
use super::*;
use crate::coins::Taken;
use crate::store::BlockStore;

/// What a wallet and an explorer read from `node`, for A's and B's first receiving addresses.
fn served(node: &Node) -> impl PartialEq + std::fmt::Debug {
    let addresses = [
        address(&account(&SEED_A), RECEIVING, 0),
        address(&account(&SEED_B), RECEIVING, 0),
    ];
    (
        node.tip(),
        addresses
            .iter()
            .map(|address| node.unspent(address, false).expect("unspent"))
            .collect::<Vec<_>>(),
        node.history(&addresses, None, 100, false).expect("history"),
        node.transactions(None, 100).expect("transactions"),
        node.blocks(None, 100).expect("blocks"),
    )
}

/// Breaks the first block in `blocks.bin` at `path`: its last byte, so it no longer decodes, while the length in
/// front of it still finds the next.
fn break_first_block(path: &std::path::Path) {
    let mut bytes = std::fs::read(path).expect("blocks.bin reads");
    let length = u64::from_le_bytes(bytes[..8].try_into().expect("8 bytes")) as usize;
    bytes[8 + length - 1] ^= 0xff;
    std::fs::write(path, bytes).expect("blocks.bin writes");
}

#[test]
fn a_node_reopens_from_its_database_replaying_only_the_blocks_since_its_last_checkpoint() {
    let mut rng = rng(90);
    let dir = TempDir::new().expect("temp dir");
    let (genesis, mut cfg) = devnet(dir.path(), &account(&SEED_A));
    cfg.checkpoint_blocks = 2;
    let (mut node, _) = three_blocks_in(&genesis, &cfg, &mut rng);
    node.mint_block().expect("block 4");
    node.mint_block().expect("block 5");
    let before = served(&node);
    drop(node);

    // Block 1, below the checkpoint at block 4, is never read again.
    break_first_block(&cfg.blocks_path());
    let mut node = Node::open(&genesis, &cfg).expect("reopens without block 1");
    assert_eq!(served(&node), before);
    node.mint_block()
        .expect("block 6 on the state it reopened with");
    assert_eq!(node.tip().height, 6);
}

#[test]
fn a_block_archived_but_not_in_the_database_is_connected_on_reopening() {
    let mut rng = rng(91);
    let dir = TempDir::new().expect("temp dir");
    let (minter, minter_cfg, _) = three_blocks(dir.path(), &mut rng);
    let blocks = BlockStore::open(&minter_cfg.blocks_path())
        .expect("opens")
        .replay(minter.params())
        .expect("replays");
    let other = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(other.path(), &account(&SEED_A));
    let mut node = Node::open(&genesis, &cfg).expect("opens");
    for block in &blocks[..2] {
        node.accept_block(block).expect("connects");
    }
    drop(node);

    // As a node that stopped between archiving block 3 and committing it to its database.
    BlockStore::open(&cfg.blocks_path())
        .expect("opens")
        .append(&blocks[2])
        .expect("appends");
    let node = Node::open(&genesis, &cfg).expect("reopens");

    // The minter alone knows when it admitted its transactions; one that accepted the three blocks does not.
    let third = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(third.path(), &account(&SEED_A));
    let mut accepted = Node::open(&genesis, &cfg).expect("opens");
    for block in &blocks {
        accepted.accept_block(block).expect("connects");
    }
    assert_eq!(served(&node), served(&accepted));
}

#[test]
fn coins_taken_before_reopening_are_kept_and_the_rest_taken_after() {
    let mut rng = rng(92);
    let dir = TempDir::new().expect("temp dir");
    let (mut minter, _, b_id) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, genesis, cfg) = opened_from(&minter, other.path());

    let first = minter
        .coins_after(None, 1)
        .expect("reads")
        .expect("it has every coin");
    assert!(!first.done, "more than one chunk");
    let Taken::Taken { last } = node.take_coins(&first).expect("taken") else {
        panic!("the chunk is not above the node's tip");
    };
    let taken = node.utxo_count().expect("reads");
    assert!(taken > 0);
    drop(node);

    let mut node = Node::open(&genesis, &cfg).expect("reopens");
    assert_eq!(
        node.utxo_count().expect("reads"),
        taken,
        "what it took is still there"
    );
    assert!(!node.has_coins());
    let (block, _) = b_pays_a(&mut minter, &b_id, &mut rng);
    node.accept_block(&block).expect("block 4 connects");
    let rest = minter
        .coins_after(last.as_ref(), usize::MAX)
        .expect("reads")
        .expect("it has every coin");
    node.take_coins(&rest).expect("taken");
    assert!(node.has_coins());
    assert_eq!(every_coin(&node), every_coin(&minter));

    for gone in ["cold.bin", "coins.bin"] {
        assert!(!other.path().join(gone).exists(), "no {gone}");
    }
}

#[test]
fn a_node_with_no_block_yet_takes_a_snapshot_in_place_of_its_genesis_database() {
    let mut rng = rng(93);
    let dir = TempDir::new().expect("temp dir");
    let (minter, _, _) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(other.path(), &account(&SEED_A));
    // Still open, as a node that runs from genesis until it fetches a snapshot.
    let at_genesis = Node::open(&genesis, &cfg).expect("opens at genesis");
    assert!(at_genesis.has_coins());

    let chain = minter.blockchain();
    let state = chain.snapshot().expect("a snapshot");
    Node::install_snapshot(&genesis, &cfg, chain.header(), &state).expect("installs");
    let node = Node::open(&genesis, &cfg).expect("opens from the snapshot");
    drop(at_genesis);
    assert_eq!(node.tip(), minter.tip());
    assert!(
        !node.has_coins(),
        "it takes the coins below the snapshot from a peer"
    );
}

#[test]
fn a_syncing_node_lifts_coins_from_blocks_below_its_last_reopening() {
    let mut rng = rng(94);
    let dir = TempDir::new().expect("temp dir");
    let (mut minter, _, b_id) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (node, genesis, mut cfg) = opened_from(&minter, other.path());
    drop(node);
    // A checkpoint at every block: opening replays none, so nothing it lifts with is rebuilt by a replay.
    cfg.checkpoint_blocks = 1;
    let mut node = Node::open(&genesis, &cfg).expect("reopens");
    let at_three = every_coin(&minter);
    let (block, _) = b_pays_a(&mut minter, &b_id, &mut rng);
    node.accept_block(&block).expect("block 4 connects");
    minter.mint_block().expect("block 5");
    let bytes = minter
        .block_bytes(&minter.tip().hash)
        .expect("reads")
        .expect("archived");
    node.accept_block(
        &flamechain::Block::from_bytes_bounded(&bytes, minter.params()).expect("decodes"),
    )
    .expect("block 5 connects");
    drop(node);

    let mut node = Node::open(&genesis, &cfg).expect("reopens");
    node.take_coins(&at_three)
        .expect("lifted from block 3 to block 5");
    assert!(node.has_coins());
    assert_eq!(every_coin(&node), every_coin(&minter));
}

/// Has `node` accept the block `minter` made last.
fn follow(node: &mut Node, minter: &mut Node) {
    let bytes = minter
        .block_bytes(&minter.tip().hash)
        .expect("reads")
        .expect("archived");
    node.accept_block(
        &flamechain::Block::from_bytes_bounded(&bytes, minter.params()).expect("decodes"),
    )
    .expect("connects");
}

#[test]
fn a_node_reopens_with_the_actors_each_checkpoint_wrote_as_they_changed() {
    let dir = TempDir::new().expect("temp dir");
    let a = account(&SEED_A);
    let (_, cfg) = devnet(dir.path(), &a);
    // A lease that runs out at block 4: the actor freezes with no transaction.
    let mut params = chainparams(&a);
    params.storage.lease_duration_blocks = Some(3);
    let path = cfg.genesis.as_ref().expect("a genesis path");
    crate::genesis::write(&params, path).expect("writes");
    let genesis = GenesisFile::load(path).expect("loads");
    let mut minter = Node::open(&genesis, &cfg).expect("opens");
    // A node that only accepts blocks: one that mints executes each block twice.
    let other = TempDir::new().expect("temp dir");
    let (_, mut cfg) = devnet(other.path(), &account(&SEED_A));
    cfg.checkpoint_blocks = 2;
    let mut node = Node::open(&genesis, &cfg).expect("opens");
    let (actor, change) = super::block::deploy(&mut minter, &genesis);
    follow(&mut node, &mut minter);
    super::block::send_messages(&mut minter, actor, change, &[1_000_000]);
    minter
        .mint_block()
        .expect("block 2, the actor counting, a checkpoint");
    follow(&mut node, &mut minter);
    minter.mint_block().expect("block 3");
    follow(&mut node, &mut minter);
    assert!(!minter.actor(actor).expect("the actor").frozen, "the setup");
    // Each message is executed, rolled back and executed again, and the rollback marks its actor too: the checkpoint
    // at block 4 has only the freeze to write it for.
    minter.mint_block().expect("block 4, a checkpoint");
    follow(&mut node, &mut minter);
    assert!(minter.actor(actor).expect("the actor").frozen, "the setup");
    minter.mint_block().expect("block 5");
    follow(&mut node, &mut minter);
    drop(node);

    // Block 1, below the checkpoint at block 4, is never read again.
    break_first_block(&cfg.blocks_path());
    let mut node = Node::open(&genesis, &cfg).expect("reopens from block 4");
    assert_eq!(
        node.blockchain().snapshot().expect("a snapshot"),
        minter.blockchain().snapshot().expect("a snapshot")
    );
    assert_eq!(
        node.actor(actor).expect("the actor"),
        minter.actor(actor).expect("the actor")
    );
    node.mint_block()
        .expect("block 6 on the state it reopened with");
}

#[test]
fn a_node_checkpointing_each_block_runs_its_actor_from_the_database() {
    let dir = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(dir.path(), &account(&SEED_A));
    let mut minter = Node::open(&genesis, &cfg).expect("opens");
    let other = TempDir::new().expect("temp dir");
    let (_, mut cfg) = devnet(other.path(), &account(&SEED_A));
    cfg.checkpoint_blocks = 1;
    let mut node = Node::open(&genesis, &cfg).expect("opens");
    let (actor, mut change) = super::block::deploy(&mut minter, &genesis);
    follow(&mut node, &mut minter);
    // Each block's messages execute on the actor as the checkpoint of the block below left it in the database.
    for _ in 0..2 {
        change = super::block::send_messages(&mut minter, actor, change, &[1_000_000, 1_000_000]);
        minter.mint_block().expect("a block of messages");
        follow(&mut node, &mut minter);
    }
    assert_eq!(
        node.actor(actor).expect("the actor"),
        minter.actor(actor).expect("the actor")
    );
    assert_eq!(
        node.blockchain().snapshot().expect("a snapshot"),
        minter.blockchain().snapshot().expect("a snapshot")
    );
    // Checkpointed, it is no longer held: taken out of the database, it is missed. A block first, past what the
    // comparisons above read.
    minter.mint_block().expect("an empty block");
    follow(&mut node, &mut minter);
    node.lose_actor(&actor.0).expect("taken out");
    assert!(node.actor(actor).is_err(), "read from the database");
    drop(node);

    // Opening reads no actor: one taken out of the database is missed only when read.
    let mut node = Node::open(&genesis, &cfg).expect("reopens with no actor read");
    assert!(node.actor(actor).is_err(), "missed when read");
    assert!(node.blockchain().snapshot().is_err());
    node.mint_block().expect("a block that reads no actor");
}

#[test]
fn a_node_from_a_snapshot_checkpoints_every_actor_it_started_with() {
    let dir = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(dir.path(), &account(&SEED_A));
    let mut minter = Node::open(&genesis, &cfg).expect("opens");
    let (actor, _) = super::block::deploy(&mut minter, &genesis);
    let other = TempDir::new().expect("temp dir");
    let (node, genesis, mut cfg) = opened_from(&minter, other.path());
    drop(node);
    cfg.checkpoint_blocks = 1;
    let mut node = Node::open(&genesis, &cfg).expect("reopens");
    minter
        .mint_block()
        .expect("block 2, which changes no actor");
    let bytes = minter
        .block_bytes(&minter.tip().hash)
        .expect("reads")
        .expect("archived");
    node.accept_block(
        &flamechain::Block::from_bytes_bounded(&bytes, minter.params()).expect("decodes"),
    )
    .expect("block 2 connects, a checkpoint");
    drop(node);

    let node = Node::open(&genesis, &cfg).expect("reopens from block 2");
    assert_eq!(
        node.blockchain().snapshot().expect("a snapshot"),
        minter.blockchain().snapshot().expect("a snapshot")
    );
    assert_eq!(
        node.actor(actor).expect("the actor"),
        minter.actor(actor).expect("the actor")
    );
}

#[test]
fn a_checkpoint_writes_over_the_last_what_the_chain_reads_back() {
    use crate::db::{Database, Write};
    use flamechain::base::ActorBase;

    let dir = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(dir.path(), &account(&SEED_A));
    let node = Node::open(&genesis, &cfg).expect("opens");
    let header = node.blockchain().header().clone();
    let db = std::sync::Arc::new(
        crate::db::Redb::open(&dir.path().join("other.redb")).expect("a database"),
    );
    let base = crate::node::DbActors(std::sync::Arc::clone(&db));
    let checkpoint = |checkpoint: flamechain::Checkpoint| {
        let mut write = db.write().expect("a write");
        crate::node::write_checkpoint(&mut write, &header, &checkpoint).expect("writes");
        write.commit().expect("commits");
        let mut actors = Vec::new();
        base.actors(&mut |id, envelope| {
            actors.push((id, envelope.to_vec()));
            true
        })
        .expect("reads");
        actors
    };
    let first = flamechain::Checkpoint {
        head: Vec::new(),
        actors: vec![([1; 32], Some(vec![1])), ([2; 32], Some(vec![2]))],
        cells: vec![([7; 32], vec![7])],
        expiries: vec![
            (5, vec![([1; 32], 3), ([2; 32], 4)]),
            (6, vec![([2; 32], 1)]),
        ],
    };
    assert_eq!(checkpoint(first), [([1; 32], vec![1]), ([2; 32], vec![2])]);
    assert_eq!(
        checkpoint(flamechain::Checkpoint {
            head: Vec::new(),
            actors: vec![([1; 32], None), ([2; 32], Some(vec![3]))],
            cells: vec![([8; 32], vec![8])],
            expiries: vec![(5, vec![([2; 32], 4)]), (6, Vec::new())],
        }),
        [([2; 32], vec![3])],
        "the one gone taken out, the one changed written over"
    );
    assert_eq!(base.actor(&[2; 32]).expect("reads"), Some(vec![3]));
    assert_eq!(base.actor(&[1; 32]).expect("reads"), None);
    assert_eq!(base.cell(&[7; 32]).expect("reads"), Some(vec![7]), "kept");
    assert_eq!(base.cell(&[8; 32]).expect("reads"), Some(vec![8]));
    assert_eq!(
        base.expiries().expect("reads"),
        [(5, vec![([2; 32], 4)])],
        "a height with no lease left taken out"
    );
}

#[test]
fn a_syncing_set_keeps_the_catchups_of_the_newest_blocks_only() {
    use crate::db::{Database, Write};
    use crate::utxos::{UtxoSet, MAX_LIFT};

    let dir = TempDir::new().expect("temp dir");
    let db = crate::db::Redb::open(&dir.path().join("utxos.redb")).expect("a database");
    let mut set = UtxoSet::open(&db.read().expect("a read"), 1).expect("opens");
    let mut write = db.write().expect("a write");
    set.start_sync(&mut write).expect("syncing");
    write.commit().expect("commits");
    let (_, catchup) = flamechain::utreexo::Forest::new()
        .work_forest()
        .normalize(&flamechain::utreexo_hasher::<flamechain::ContractLeaf>());
    let last = MAX_LIFT as u64 + 5;
    for height in 1..=last {
        let mut write = db.write().expect("a write");
        set.keep_catchup(&mut write, height, &catchup, &catchup)
            .expect("kept");
        write.commit().expect("commits");
    }

    let read = db.read().expect("a read");
    let kept: Vec<u64> = (1..=last)
        .filter(|&height| {
            set.lift(&read, height - 1, height)
                .expect("reads")
                .is_some()
        })
        .collect();
    assert_eq!(kept, (6..=last).collect::<Vec<_>>(), "the newest MAX_LIFT");
    assert!(
        set.lift(&read, 5, last).expect("reads").is_some(),
        "a proof as old as the window lifts to the tip"
    );
    drop(read);

    let mut write = db.write().expect("a write");
    set.end_sync(&mut write).expect("ends");
    write.commit().expect("commits");
    let read = db.read().expect("a read");
    assert!(
        (1..=last).all(|height| set
            .lift(&read, height - 1, height)
            .expect("reads")
            .is_none()),
        "none kept once synced"
    );
}
