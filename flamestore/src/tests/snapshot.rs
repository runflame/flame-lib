//! A node opened from a snapshot: a block's header and the state it commits to, in place of genesis and every block
//! below it.

use flamechain::{Block, ChainError};
use flamekd::util::{CHANGE, RECEIVING};
use flamepayments::InputSpec;
use tempfile::TempDir;

use super::*;
use crate::cells::proof_bytes;
use crate::coins::{Coins, Taken};
use crate::node::{Node, NodeError};

/// A node on a fresh devnet in `dir` where A pays B 400 Flame at block 1, and blocks 2 and 3 are empty. Hands back
/// the node, its configuration, and the id of B's contract.
pub(super) fn three_blocks(dir: &Path, rng: &mut StdRng) -> (Node, NodeConfig, ContractID) {
    let (genesis, cfg) = devnet(dir, &account(&SEED_A));
    let (node, b_id) = three_blocks_in(&genesis, &cfg, rng);
    (node, cfg, b_id)
}

/// [`three_blocks`] on the devnet of `genesis`, opened with `cfg`.
pub(super) fn three_blocks_in(
    genesis: &GenesisFile,
    cfg: &NodeConfig,
    rng: &mut StdRng,
) -> (Node, ContractID) {
    let a = account(&SEED_A);
    let b = account(&SEED_B);
    let mut node = Node::open(genesis, cfg).expect("open");
    let genesis_id = genesis.contracts[0].id.0;
    let a_key = a.spending_key_at(RECEIVING, 0).expect("key");
    let input = InputSpec::clear(
        contract_of(&node, &genesis_id),
        live(&node, &genesis_id),
        a_key,
    )
    .expect("a cleartext allocation is a clear input");
    let payment = 400 * FLAME;
    let to_b = output(&b, RECEIVING, 0, payment);
    let to_change = output(&a, CHANGE, 0, GENESIS_SPARKS - payment - FEE);
    let (packaged, contracts) = signed_transfer(vec![input], &[to_b, to_change], FEE, rng);
    node.submit(&submitted(&packaged)).expect("A's payment");
    node.mint_block().expect("block 1");
    node.mint_block().expect("block 2");
    node.mint_block().expect("block 3");
    (node, paying(&contracts, &b, RECEIVING, 0).id())
}

/// The block at `node`'s tip, as it archived it.
pub(super) fn tip_block(node: &mut Node) -> Block {
    let bytes = node
        .block_bytes(&node.tip().hash)
        .expect("the archive reads")
        .expect("the tip is archived");
    Block::from_bytes_bounded(&bytes, node.params()).expect("an archived block decodes")
}

/// Has `from`'s B spend its contract `b_id` back to A, minted as the next block of `from`, and hands that block back.
pub(super) fn b_pays_a(
    from: &mut Node,
    b_id: &ContractID,
    rng: &mut StdRng,
) -> (Block, Vec<ContractID>) {
    let a = account(&SEED_A);
    let b = account(&SEED_B);
    let (b_contract, b_opening) = received(from, &b, RECEIVING, 0);
    let input = InputSpec::confidential(
        &b_contract,
        &b_opening,
        live(from, b_id),
        b.spending_key_at(RECEIVING, 0).expect("key"),
    )
    .expect("B can open its own contract");
    let to_a = output(&a, RECEIVING, 1, 100 * FLAME);
    let to_b = output(&b, CHANGE, 0, b_opening.qty - 100 * FLAME - FEE);
    let (packaged, contracts) = signed_transfer(vec![input], &[to_a, to_b], FEE, rng);
    from.submit(&submitted(&packaged)).expect("B's payment");
    from.mint_block().expect("the next block");
    let ids = contracts.iter().map(Contract::id).collect();
    (tip_block(from), ids)
}

#[test]
fn a_node_opened_from_a_snapshot_goes_on_from_its_block() {
    let mut rng = rng(70);
    let dir = TempDir::new().expect("temp dir");
    let (mut minter, _, b_id) = three_blocks(dir.path(), &mut rng);

    let other = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(other.path(), &account(&SEED_A));
    let chain = minter.blockchain();
    let state = chain.snapshot().expect("a snapshot of block 3");
    Node::install_snapshot(&genesis, &cfg, chain.header(), &state).expect("installs");
    let mut node = Node::open(&genesis, &cfg).expect("opens from the snapshot");

    assert_eq!(node.tip(), minter.tip());
    assert_eq!(node.height_of(&minter.tip().hash).expect("reads"), Some(3));
    assert_eq!(
        node.block_count(),
        0,
        "nothing below the snapshot is archived"
    );
    assert_eq!(
        node.block_bytes(&minter.tip().hash).expect("reads"),
        None,
        "the snapshot block is a header here, not a block it can send"
    );
    assert!(
        matches!(node.proof(&b_id).expect("reads"), ProofStatus::Unknown),
        "a contract from below the snapshot has no proof here: the state keeps only the accumulator's roots"
    );

    let (block, created) = b_pays_a(&mut minter, &b_id, &mut rng);
    let hash = node.accept_block(&block).expect("block 4 connects");
    assert_eq!(node.tip(), minter.tip());
    assert_eq!(node.block_count(), 1);
    assert_eq!(
        node.block_bytes(&hash).expect("reads"),
        minter.block_bytes(&hash).expect("reads")
    );
    assert!(
        matches!(
            node.proof(&b_id).expect("reads"),
            ProofStatus::Spent { height: 4, .. }
        ),
        "a spend of a contract from below the snapshot is still recorded"
    );
    for id in &created {
        assert_eq!(
            proof_bytes(&live(&node, id)),
            proof_bytes(&live(&minter, id)),
            "a contract made above the snapshot has the proof it has on the node that made it"
        );
    }
}

#[test]
fn a_node_opened_from_a_snapshot_reopens_from_it_and_the_blocks_above() {
    let mut rng = rng(71);
    let dir = TempDir::new().expect("temp dir");
    let (mut minter, _, b_id) = three_blocks(dir.path(), &mut rng);

    let other = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(other.path(), &account(&SEED_A));
    let chain = minter.blockchain();
    let state = chain.snapshot().expect("a snapshot of block 3");
    Node::install_snapshot(&genesis, &cfg, chain.header(), &state).expect("installs");
    let mut node = Node::open(&genesis, &cfg).expect("opens from the snapshot");
    let (block, created) = b_pays_a(&mut minter, &b_id, &mut rng);
    let hash = node.accept_block(&block).expect("block 4 connects");
    drop(node);

    let node = Node::open(&genesis, &cfg).expect("reopens");
    assert_eq!(node.tip(), minter.tip());
    assert_eq!(node.height_of(&hash).expect("reads"), Some(4));
    assert_eq!(node.block_count(), 1);
    for id in &created {
        assert_eq!(
            proof_bytes(&live(&node, id)),
            proof_bytes(&live(&minter, id))
        );
    }
}

#[test]
fn a_snapshot_its_header_does_not_commit_to_is_not_installed() {
    let mut rng = rng(72);
    let dir = TempDir::new().expect("temp dir");
    let (minter, _, _) = three_blocks(dir.path(), &mut rng);

    let other = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(other.path(), &account(&SEED_A));
    let chain = minter.blockchain();
    let state = chain.snapshot().expect("a snapshot of block 3");
    let mut header = chain.header().clone();
    header.state.contracts.0[0] ^= 1;
    let refusal = Node::install_snapshot(&genesis, &cfg, &header, &state)
        .expect_err("the state is not the one this header commits to");
    assert!(
        matches!(refusal, NodeError::Chain(ChainError::CommitmentMismatch)),
        "expected a commitment mismatch, got {refusal}"
    );
    let node = Node::open(&genesis, &cfg).expect("opens");
    assert_eq!(
        node.tip().height,
        0,
        "with no snapshot installed, the node opens at genesis"
    );
}

#[test]
fn a_snapshot_is_not_installed_over_a_chain() {
    let mut rng = rng(73);
    let dir = TempDir::new().expect("temp dir");
    let (minter, _, _) = three_blocks(dir.path(), &mut rng);
    let chain = minter.blockchain();
    let state = chain.snapshot().expect("a snapshot of block 3");

    // A node with blocks of its own.
    let other = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(other.path(), &account(&SEED_A));
    Node::open(&genesis, &cfg)
        .expect("opens")
        .mint_block()
        .expect("block 1");
    assert!(matches!(
        Node::install_snapshot(&genesis, &cfg, chain.header(), &state),
        Err(NodeError::NotEmpty(_))
    ));

    // A node with a snapshot already.
    let third = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(third.path(), &account(&SEED_A));
    Node::install_snapshot(&genesis, &cfg, chain.header(), &state).expect("installs");
    assert!(matches!(
        Node::install_snapshot(&genesis, &cfg, chain.header(), &state),
        Err(NodeError::NotEmpty(_))
    ));
}

/// A node in `dir` opened from the snapshot of `minter`'s tip.
pub(super) fn opened_from(minter: &Node, dir: &Path) -> (Node, GenesisFile, NodeConfig) {
    let (genesis, cfg) = devnet(dir, &account(&SEED_A));
    let chain = minter.blockchain();
    let state = chain.snapshot().expect("a snapshot");
    Node::install_snapshot(&genesis, &cfg, chain.header(), &state).expect("installs");
    let node = Node::open(&genesis, &cfg).expect("opens from the snapshot");
    (node, genesis, cfg)
}

/// Has `node` take every coin `from` has, at most `limit` bytes a chunk; how many chunks it took.
pub(super) fn take_all(node: &mut Node, from: &Node, limit: usize) -> usize {
    let mut after = None;
    let mut chunks = 0;
    loop {
        let coins = from
            .coins_after(after.as_ref(), limit)
            .expect("reads")
            .expect("it has every coin");
        chunks += 1;
        match node.take_coins(&coins).expect("taken") {
            Taken::Ahead => panic!("the chunk is not above the node's tip"),
            Taken::Taken { last } => after = last,
        }
        if coins.done {
            return chunks;
        }
    }
}

/// Every coin `node` has, at its tip.
pub(super) fn every_coin(node: &Node) -> Coins {
    node.coins_after(None, usize::MAX)
        .expect("reads")
        .expect("it has every coin")
}

#[test]
fn a_node_from_a_snapshot_takes_every_coin_from_one_that_has_them() {
    let mut rng = rng(74);
    let dir = TempDir::new().expect("temp dir");
    let (minter, _, b_id) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, _, _) = opened_from(&minter, other.path());

    assert!(minter.has_coins(), "a node from genesis has every coin");
    assert!(!node.has_coins());
    assert!(
        node.coins_after(None, usize::MAX).expect("reads").is_none(),
        "it serves no coin until it has every one"
    );
    assert_eq!(take_all(&mut node, &minter, usize::MAX), 1);
    assert!(node.has_coins());
    assert_eq!(
        node.utxo_count().expect("reads"),
        minter.utxo_count().expect("reads")
    );
    assert_eq!(
        proof_bytes(&live(&node, &b_id)),
        proof_bytes(&live(&minter, &b_id))
    );
    assert_eq!(every_coin(&node), every_coin(&minter));
}

#[test]
fn coins_come_in_chunks_of_at_least_one() {
    let mut rng = rng(75);
    let dir = TempDir::new().expect("temp dir");
    let (minter, _, _) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, _, _) = opened_from(&minter, other.path());

    assert!(minter.utxo_count().expect("reads") > 1);
    assert_eq!(
        take_all(&mut node, &minter, 1) as u64,
        minter.utxo_count().expect("reads")
    );
    assert!(node.has_coins());
    assert_eq!(every_coin(&node), every_coin(&minter));
}

#[test]
fn coins_from_below_the_tip_are_lifted_to_it_and_those_spent_since_left_out() {
    let mut rng = rng(76);
    let dir = TempDir::new().expect("temp dir");
    let (mut minter, _, b_id) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, _, _) = opened_from(&minter, other.path());
    let at_three = every_coin(&minter);

    let (block, _) = b_pays_a(&mut minter, &b_id, &mut rng);
    node.accept_block(&block).expect("block 4 connects");
    assert!(matches!(
        node.take_coins(&at_three).expect("taken"),
        Taken::Taken { .. }
    ));
    assert!(node.has_coins());
    assert!(matches!(
        node.proof(&b_id).expect("reads"),
        ProofStatus::Spent { height: 4, .. }
    ));
    assert_eq!(every_coin(&node), every_coin(&minter));
}

#[test]
fn coins_from_above_the_tip_wait_for_it() {
    let mut rng = rng(77);
    let dir = TempDir::new().expect("temp dir");
    let (mut minter, _, b_id) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, genesis, cfg) = opened_from(&minter, other.path());

    let (block, _) = b_pays_a(&mut minter, &b_id, &mut rng);
    let at_four = every_coin(&minter);
    assert_eq!(node.take_coins(&at_four).expect("read"), Taken::Ahead);
    assert!(!node.has_coins());
    node.accept_block(&block).expect("block 4 connects");
    node.take_coins(&at_four).expect("taken");
    assert!(node.has_coins());
    assert_eq!(every_coin(&node), at_four);

    drop(node);
    let node = Node::open(&genesis, &cfg).expect("reopens");
    assert!(
        node.has_coins(),
        "the coins taken at block 4 are in the database"
    );
    assert_eq!(every_coin(&node), at_four);
}

#[test]
fn a_chunk_with_a_coin_it_cannot_prove_is_refused_whole() {
    let mut rng = rng(78);
    let dir = TempDir::new().expect("temp dir");
    let (minter, _, _) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, _, _) = opened_from(&minter, other.path());
    let before = node.utxo_count().expect("reads");

    let mut forged = every_coin(&minter);
    let last = forged.coins.last_mut().expect("coins");
    *last.proof.last_mut().expect("a proof") ^= 1;
    assert!(node.take_coins(&forged).is_err());
    assert_eq!(
        node.utxo_count().expect("reads"),
        before,
        "no coin of the chunk taken"
    );
    assert!(!node.has_coins());
    node.take_coins(&every_coin(&minter)).expect("taken");
    assert!(node.has_coins());
}

#[test]
fn the_coin_set_is_kept_across_reopening() {
    let mut rng = rng(79);
    let dir = TempDir::new().expect("temp dir");
    let (mut minter, _, b_id) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, genesis, cfg) = opened_from(&minter, other.path());
    drop(node);
    node = Node::open(&genesis, &cfg).expect("reopens");
    assert!(!node.has_coins(), "nothing taken yet");

    take_all(&mut node, &minter, usize::MAX);
    let (block, _) = b_pays_a(&mut minter, &b_id, &mut rng);
    node.accept_block(&block).expect("block 4 connects");
    drop(node);
    let node = Node::open(&genesis, &cfg).expect("reopens");
    assert!(node.has_coins());
    assert_eq!(every_coin(&node), every_coin(&minter));
}

/// An address as a wallet would paste it.
pub(super) fn address<K: AccountKey>(account: &Account<K>, branch: u32, n: u32) -> String {
    account
        .address_at(branch, n)
        .expect("address")
        .to_bech32(flamekd::Network::Testnet)
}

#[test]
fn a_coin_taken_from_a_peer_is_traced_to_the_transaction_that_created_it() {
    let mut rng = rng(80);
    let dir = TempDir::new().expect("temp dir");
    let (minter, _, b_id) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, _, _) = opened_from(&minter, other.path());
    take_all(&mut node, &minter, usize::MAX);

    let made = minter
        .contract(&b_id)
        .expect("reads")
        .expect("the minter's record");
    let taken = node
        .contract(&b_id)
        .expect("reads")
        .expect("a record of the coin taken");
    assert_eq!(taken.txid, made.txid, "the transaction that created it");
    assert_eq!((taken.height, taken.index), (1, made.index));
    assert_eq!(
        node.read_blob(taken.note.expect("a note")).expect("reads"),
        minter.read_blob(made.note.expect("a note")).expect("reads")
    );
    for (account, branch, n) in [
        (account(&SEED_B), RECEIVING, 0),
        (account(&SEED_A), CHANGE, 0),
    ] {
        let address = address(&account, branch, n);
        let unspent = node.unspent(&address, false).expect("unspent");
        assert_eq!(
            unspent.outputs.len(),
            1,
            "every coin is unspent, however taken"
        );
        assert_eq!(
            unspent.outputs,
            minter.unspent(&address, false).expect("unspent").outputs
        );
    }
    let (_, opening) = received(&node, &account(&SEED_B), RECEIVING, 0);
    assert_eq!(
        opening.qty,
        400 * FLAME,
        "B opens its coin from what the node took"
    );
}

#[test]
fn a_coin_taken_from_a_peer_is_spent_from_what_it_took() {
    let mut rng = rng(81);
    let dir = TempDir::new().expect("temp dir");
    let (mut minter, _, b_id) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, genesis, cfg) = opened_from(&minter, other.path());
    take_all(&mut node, &minter, usize::MAX);

    let (block, _) = b_pays_a(&mut node, &b_id, &mut rng);
    minter
        .accept_block(&block)
        .expect("the minter takes the block");
    let predicate = minter
        .contract(&b_id)
        .expect("reads")
        .expect("a record")
        .predicate;
    let scan = minter.scan(&[predicate], 0).expect("scans");
    assert!(
        scan.iter().all(|entry| entry.time.is_some()),
        "the minter knows when each was made"
    );
    assert_eq!(every_coin(&node), every_coin(&minter));
    assert_eq!(
        node.scan(&[predicate], 0).expect("scans"),
        scan,
        "a coin taken and spent keeps the time of its block"
    );
    drop(node);
    let node = Node::open(&genesis, &cfg).expect("reopens");
    assert_eq!(every_coin(&node), every_coin(&minter));
    assert_eq!(node.scan(&[predicate], 0).expect("scans"), scan);
    assert_eq!(
        node.contract(&b_id).expect("reads").expect("a record").txid,
        minter
            .contract(&b_id)
            .expect("reads")
            .expect("a record")
            .txid,
        "the record of a coin taken stays across reopening"
    );
}

#[test]
fn a_coin_whose_origin_is_not_proven_is_refused() {
    let mut rng = rng(82);
    let dir = TempDir::new().expect("temp dir");
    let (minter, _, _) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, _, _) = opened_from(&minter, other.path());
    let coins = every_coin(&minter);
    assert!(!coins.txs.is_empty() && !coins.blocks.is_empty());

    let mut forgeries = Vec::new();
    let mut bare = coins.clone();
    bare.coins[0].origin = None;
    forgeries.push(("a coin not of genesis with no origin", bare));
    let mut elsewhere = coins.clone();
    let mut origin =
        flamechain::origin::TxOrigin::from_bytes(&elsewhere.txs[0].origin).expect("decodes");
    origin.index += 1;
    elsewhere.txs[0].origin = origin.to_bytes();
    forgeries.push(("another place in its block", elsewhere));
    let mut unrooted = coins.clone();
    let mut header = flamechain::BlockHeader::from_bytes_bounded(&unrooted.blocks[0].header, 1)
        .expect("decodes");
    header.slot.round += 1;
    unrooted.blocks[0].header = header.to_bytes().expect("encodes");
    forgeries.push(("a block not below the tip", unrooted));
    let mut lost = coins.clone();
    lost.blocks[0].proof = proof_bytes(&flamechain::utreexo::Proof::Transient);
    forgeries.push(("a block below the tip with no proof", lost));

    for (what, forged) in forgeries {
        assert!(node.take_coins(&forged).is_err(), "{what}");
        assert_eq!(
            node.utxo_count().expect("reads"),
            0,
            "{what}: no coin of the chunk taken"
        );
    }
    node.take_coins(&coins).expect("taken");
    assert!(node.has_coins());
}

#[test]
fn a_genesis_coin_is_taken_as_genesis_made_it() {
    let dir = TempDir::new().expect("temp dir");
    let (genesis, cfg) = devnet(dir.path(), &account(&SEED_A));
    let mut minter = Node::open(&genesis, &cfg).expect("open");
    minter.mint_block().expect("block 1");
    minter.mint_block().expect("block 2");
    let other = TempDir::new().expect("temp dir");
    let (mut node, _, _) = opened_from(&minter, other.path());
    take_all(&mut node, &minter, usize::MAX);

    let id = genesis.contracts[0].id.0;
    let record = node.contract(&id).expect("reads").expect("a record");
    assert_eq!((record.txid, record.height), (crate::node::GENESIS_TXID, 0));
    let address = address(&account(&SEED_A), RECEIVING, 0);
    assert_eq!(
        node.unspent(&address, false).expect("unspent").outputs,
        minter.unspent(&address, false).expect("unspent").outputs
    );
}

#[test]
fn a_transaction_log_is_kept_once_for_its_record_and_the_origins_of_its_coins() {
    let mut rng = rng(83);
    let dir = TempDir::new().expect("temp dir");
    let (minter, _, b_id) = three_blocks(dir.path(), &mut rng);

    let made = minter.contract(&b_id).expect("reads").expect("a record");
    let origin = made.origin.expect("an origin");
    let record = minter
        .tx_record(&made.txid)
        .expect("reads")
        .expect("its transaction");
    assert_eq!(origin.log, record.log, "one copy of the log");
}

#[test]
fn coins_taken_a_chunk_at_a_time_as_blocks_come_are_served_as_their_minter_serves_them() {
    let mut rng = rng(84);
    let dir = TempDir::new().expect("temp dir");
    let (mut minter, _, b_id) = three_blocks(dir.path(), &mut rng);
    let other = TempDir::new().expect("temp dir");
    let (mut node, genesis, cfg) = opened_from(&minter, other.path());

    // One coin a chunk, a block between chunks: the first block spends a coin, the second nothing.
    let mut after = None;
    let mut take_one = |node: &mut Node, minter: &Node| {
        let coins = minter
            .coins_after(after.as_ref(), 1)
            .expect("reads")
            .expect("it has every coin");
        match node.take_coins(&coins).expect("taken") {
            Taken::Ahead => panic!("the chunk is not above the node's tip"),
            Taken::Taken { last } => after = last,
        }
        coins.done
    };
    take_one(&mut node, &minter);
    let (block, _) = b_pays_a(&mut minter, &b_id, &mut rng);
    node.accept_block(&block).expect("block 4 connects");
    take_one(&mut node, &minter);
    minter.mint_block().expect("block 5");
    node.accept_block(&tip_block(&mut minter))
        .expect("block 5 connects");
    while !take_one(&mut node, &minter) {}
    assert!(node.has_coins());
    assert_eq!(every_coin(&node), every_coin(&minter));
    let forests = |node: &Node| node.stored_forests().expect("reads");
    assert_eq!(
        forests(&node),
        forests(&minter),
        "the nodes its coins' proofs held are the whole forest, and nothing else"
    );

    minter.mint_block().expect("block 6");
    node.accept_block(&tip_block(&mut minter))
        .expect("block 6 connects");
    assert_eq!(every_coin(&node), every_coin(&minter));
    assert_eq!(forests(&node), forests(&minter), "kept whole by a block");
    drop(node);
    let node = Node::open(&genesis, &cfg).expect("reopens");
    assert_eq!(every_coin(&node), every_coin(&minter));
    assert_eq!(
        forests(&node),
        forests(&minter),
        "kept whole across reopening"
    );
}
