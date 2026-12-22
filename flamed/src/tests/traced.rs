//! A node that took its coins from a peer serves the transactions that created them as the peer does: an internal
//! one's sender and target proven by the transaction that sent its message.

use flamed_rpc::{ActorId, ExecutionData, TransactionResult, TxId};
use flamevm::{ActorID, CellEncode, CellValue, ScriptBuilder, TxID};
use tempfile::TempDir;

use super::snapshot::{every_coin, opened_from, take_all};
use super::*;

/// A node on a fresh devnet in `dir` where, at block 1, A sends 20 Flame to actor 0x77 and 10 to actor 0x78, neither
/// of which exists, and keeps the rest; each message bounces, refunding A. Block 2 is empty. Hands back the node, the
/// sending transaction and the two bounces.
fn bounced(dir: &Path) -> (Node, TxID, [TxID; 2]) {
    let a = account(&SEED_A);
    let (genesis, cfg) = devnet(dir, &a);
    let mut node = Node::open(&genesis, &cfg).expect("open");
    let input = contract_of(&node, &genesis.contracts[0].id.0);
    let predicate = input.predicate.to_point().to_bytes();
    let unsigned = ScriptBuilder::new()
        .push_literal(CellValue::contract(input.clone()).expect("a contract"))
        .input()
        .signtx()
        .push_int(20 * FLAME)
        .split()
        .push_literal(CellValue::from_bytes(predicate.to_vec()).expect("bytes"))
        .push_int(1_000_000u64)
        .push_cell(
            flamevm::ActorAddress::from(ActorID::from([0x77; 32]))
                .to_cell()
                .expect("an address"),
        )
        .send()
        .push_int(10 * FLAME)
        .split()
        .push_literal(CellValue::from_bytes(predicate.to_vec()).expect("bytes"))
        .push_int(1_000_000u64)
        .push_cell(
            flamevm::ActorAddress::from(ActorID::from([0x78; 32]))
                .to_cell()
                .expect("an address"),
        )
        .send()
        .push_point(predicate)
        .output()
        .build_tx(header(), limits())
        .expect("builds");
    let signed = sign(
        unsigned,
        &[a.spending_key_at(util::RECEIVING, 0).expect("key")],
    )
    .expect("signs");
    let tx = block_tx(signed, limits(), vec![live(&node, &input.id())]);
    let sent = node.submit(&submitted(&tx)).expect("A's send");
    node.mint_block().expect("block 1");
    node.mint_block().expect("block 2");
    let block = node.block(1).expect("block 1");
    let bounces = [1, 2].map(|n| TxID(block.executions[n].id.0));
    (node, sent, bounces)
}

/// What `node` serves of `txid`, with the parts no peer can prove as a taker of its coins has them: no admission
/// time, and no error text.
fn as_taken(node: &Node, txid: &TxID) -> TransactionResult {
    let mut result = node
        .transaction(TxId(txid.0), true)
        .expect("a confirmed transaction");
    result.received_at = None;
    if let ExecutionData::InternalFailed { error, .. } = &mut result.summary.execution {
        error.clear();
    }
    result
}

#[test]
fn the_transactions_that_created_taken_coins_are_served_and_served_on() {
    let dir = TempDir::new().expect("temp dir");
    let (minter, sent, bounces) = bounced(dir.path());
    for (bounce, target) in bounces.iter().zip([0x77, 0x78]) {
        let ExecutionData::InternalFailed { parent, actor, .. } = minter
            .transaction(TxId(bounce.0), false)
            .expect("the bounce")
            .summary
            .execution
        else {
            panic!("a failed delivery")
        };
        assert_eq!(
            (parent, actor),
            (TxId(sent.0), ActorId([target; 32])),
            "the setup"
        );
    }

    let other = TempDir::new().expect("temp dir");
    let (mut node, _, _) = opened_from(&minter, other.path());
    take_all(&mut node, &minter, usize::MAX);
    let third = TempDir::new().expect("temp dir");
    let (mut next, _, _) = opened_from(&minter, third.path());
    take_all(&mut next, &node, usize::MAX);

    for txid in [sent, bounces[0], bounces[1]] {
        let expected = as_taken(&minter, &txid);
        assert_eq!(
            node.transaction(TxId(txid.0), true)
                .expect("the taker knows it"),
            expected
        );
        assert_eq!(
            next.transaction(TxId(txid.0), true)
                .expect("the taker's taker knows it"),
            expected,
            "served on with what proves it"
        );
    }
}

#[test]
fn an_internal_transaction_its_sender_does_not_prove_is_refused() {
    let dir = TempDir::new().expect("temp dir");
    let (minter, _, _) = bounced(dir.path());
    let other = TempDir::new().expect("temp dir");
    let (mut node, _, _) = opened_from(&minter, other.path());
    let coins = every_coin(&minter);
    let internal = coins
        .txs
        .iter()
        .position(|tx| tx.sender.is_some())
        .expect("the bounce's sender");
    let external = coins
        .txs
        .iter()
        .position(|tx| tx.sender.is_none())
        .expect("the sending transaction");

    let mut forgeries = Vec::new();
    let mut bare = coins.clone();
    bare.txs[internal].sender = None;
    forgeries.push(("an internal transaction with no sender", bare));
    let mut itself = coins.clone();
    itself.txs[internal].sender = Some(coins.txs[internal].origin.clone());
    forgeries.push(("a sender that sent it nothing", itself));
    let mut given = coins.clone();
    given.txs[external].sender = coins.txs[internal].sender.clone();
    forgeries.push(("an external transaction with a sender", given));
    let mut elsewhere = coins.clone();
    let mut sender = flamechain::origin::TxOrigin::from_bytes(
        coins.txs[internal].sender.as_ref().expect("a sender"),
    )
    .expect("decodes");
    sender.index = 1;
    elsewhere.txs[internal].sender = Some(sender.to_bytes());
    forgeries.push(("a sender at another place in the block", elsewhere));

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
fn a_history_pages_through_taken_transactions_as_their_minter_shows_them() {
    let dir = TempDir::new().expect("temp dir");
    let (minter, sent, bounces) = bounced(dir.path());
    let other = TempDir::new().expect("temp dir");
    let (mut node, _, _) = opened_from(&minter, other.path());
    take_all(&mut node, &minter, usize::MAX);
    // The change and both refunds went back to the address of A's allocation.
    let wallet = [super::snapshot::address(
        &account(&SEED_A),
        util::RECEIVING,
        0,
    )];
    let whole = minter.history(&wallet, None, 10, false).expect("history");
    // What a taker can know: not the allocation the minter's first transaction spent, nor when that was admitted.
    let expected: Vec<_> = whole
        .entries
        .into_iter()
        .filter(|entry| entry.txid.0 != crate::node::GENESIS_TXID.0)
        .map(|mut entry| {
            entry.spent.clear();
            entry.received_at = None;
            entry
        })
        .collect();
    assert_eq!(
        expected
            .iter()
            .map(|entry| entry.txid.0)
            .collect::<Vec<_>>(),
        [bounces[1].0, bounces[0].0, sent.0],
        "the setup"
    );

    let mut older = Vec::new();
    let mut page = node.history(&wallet, None, 1, false).expect("a first page");
    let newest = page.newer.clone().expect("a cursor at the tip");
    loop {
        older.extend(page.entries);
        let Some(cursor) = page.older else { break };
        page = node
            .history(&wallet, Some(&cursor), 1, false)
            .expect("an older page");
    }
    assert_eq!(older, expected, "newest first, one a page");
    let newer = node
        .history(&wallet, Some(&newest), 1, false)
        .expect("a newer page");
    assert!(newer.entries.is_empty() && !newer.has_newer);
}
