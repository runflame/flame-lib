//! The node fed a generated regtest chain by hand, with no network: sync, spends, reorgs and an invalid block.

use bitcoin::{BlockHash, Network, OutPoint};
use flame_btc::generator::Generator;
use flame_btc::{BtcNode, Event};

/// Feeds `node` every header of the generator's best chain, then every block it asks for, until it asks for none.
fn sync(node: &mut BtcNode, generator: &Generator) {
    let mut chain = vec![generator.best()];
    while let Some((block, height)) = generator.block(chain.last().unwrap())
        && height > 0
    {
        chain.push(block.header.prev_blockhash);
    }
    chain.reverse();
    let headers: Vec<_> = chain[1..]
        .iter()
        .map(|hash| generator.block(hash).unwrap().0.header)
        .collect();
    node.take_headers(&headers).expect("good headers");
    for _ in 0..1000 {
        let wanted = node.wanted();
        if wanted.is_empty() {
            return;
        }
        for hash in wanted {
            node.take_block(generator.block(&hash).unwrap().0.clone());
        }
    }
    panic!("the node keeps asking for blocks it was given");
}

fn events(node: &mut BtcNode) -> Vec<Event> {
    std::iter::from_fn(|| node.next_event()).collect()
}

fn output(generator: &Generator, block: BlockHash, tx: usize, vout: u32) -> OutPoint {
    OutPoint {
        txid: generator.block(&block).unwrap().0.txdata[tx].compute_txid(),
        vout,
    }
}

#[test]
fn the_node_follows_spends_and_reorgs_to_the_branch_with_more_work() {
    let mut generator = Generator::new();
    let mut node = BtcNode::new(Network::Regtest);
    let b1 = generator.mine(generator.genesis(), Vec::new());
    let b2 = generator.mine(b1, Vec::new());
    let b3 = generator.mine(b2, Vec::new());
    let spend = Generator::spend(&[generator.coinbase(&b1)], 2);
    let b4 = generator.mine(b3, vec![spend]);
    let onward = Generator::spend(&[output(&generator, b4, 1, 0)], 2);
    let b5 = generator.mine(b4, vec![onward]);
    sync(&mut node, &generator);

    assert_eq!(node.tip(), (b5, 5));
    // Five coinbases, one spent; two outputs of the spend, one spent; two of the second.
    assert_eq!(node.utxos().len(), 5 - 1 + 2 - 1 + 2);
    assert!(node.utxos().get(&generator.coinbase(&b1)).is_none());
    assert!(node.utxos().get(&output(&generator, b4, 1, 1)).is_some());
    let spent = &node.undo(&b4).unwrap().spent;
    assert_eq!(spent.len(), 1);
    assert_eq!(spent[0].0, generator.coinbase(&b1));
    assert_eq!(
        events(&mut node),
        [b1, b2, b3, b4, b5]
            .iter()
            .zip(1..)
            .map(|(&hash, height)| Event::Connected { hash, height })
            .collect::<Vec<_>>()
    );

    // A branch from b3, one block longer: b5 and b4 go, the spent coinbase comes back.
    let c4 = generator.mine(b3, Vec::new());
    let c5 = generator.mine(c4, Vec::new());
    let c6 = generator.mine(c5, Vec::new());
    sync(&mut node, &generator);
    assert_eq!(node.tip(), (c6, 6));
    assert_eq!(node.utxos().len(), 6);
    assert!(node.utxos().get(&generator.coinbase(&b1)).is_some());
    assert!(node.utxos().get(&output(&generator, b4, 1, 1)).is_none());
    assert_eq!(
        events(&mut node),
        [
            Event::Disconnected {
                hash: b5,
                height: 5
            },
            Event::Disconnected {
                hash: b4,
                height: 4
            },
            Event::Connected {
                hash: c4,
                height: 4
            },
            Event::Connected {
                hash: c5,
                height: 5
            },
            Event::Connected {
                hash: c6,
                height: 6
            },
        ]
    );
}

#[test]
fn a_branch_is_not_switched_to_before_its_blocks_bring_more_work() {
    let mut generator = Generator::new();
    let mut node = BtcNode::new(Network::Regtest);
    let b1 = generator.mine(generator.genesis(), Vec::new());
    let b2 = generator.mine(b1, Vec::new());
    sync(&mut node, &generator);
    let c2 = generator.mine(b1, Vec::new());
    let c3 = generator.mine(c2, Vec::new());
    let headers = [c2, c3].map(|hash| generator.block(&hash).unwrap().0.header);
    node.take_headers(&headers).unwrap();
    assert_eq!(node.wanted(), [c2, c3]);
    events(&mut node);

    // c2 alone weighs what b2 does: the node stays.
    node.take_block(generator.block(&c2).unwrap().0.clone());
    assert_eq!(node.tip(), (b2, 2));
    assert_eq!(events(&mut node), []);
    node.take_block(generator.block(&c3).unwrap().0.clone());
    assert_eq!(node.tip(), (c3, 3));
}

#[test]
fn a_block_spending_a_missing_output_is_invalid_with_its_descendants() {
    let mut generator = Generator::new();
    let mut node = BtcNode::new(Network::Regtest);
    let b1 = generator.mine(generator.genesis(), Vec::new());
    let b2 = generator.mine(b1, Vec::new());
    sync(&mut node, &generator);
    events(&mut node);

    let missing = OutPoint {
        txid: generator.coinbase(&b1).txid,
        vout: 9,
    };
    let bad = generator.mine(b2, vec![Generator::spend(&[missing], 1)]);
    let after = generator.mine(bad, Vec::new());
    sync(&mut node, &generator);
    assert_eq!(node.tip(), (b2, 2));
    assert_eq!(events(&mut node), []);
    assert!(node.headers().get(&bad).is_none());
    assert!(node.headers().get(&after).is_none());
    assert_eq!(node.headers().best(), (b2, 2));
}

#[test]
fn a_block_whose_transactions_do_not_match_its_header_is_dropped_and_asked_for_again() {
    let mut generator = Generator::new();
    let mut node = BtcNode::new(Network::Regtest);
    let b1 = generator.mine(generator.genesis(), Vec::new());
    let header = generator.block(&b1).unwrap().0.header;
    node.take_headers(&[header]).unwrap();
    assert_eq!(node.wanted(), [b1]);
    let mut mutated = generator.block(&b1).unwrap().0.clone();
    mutated.txdata[0].output[0].value = bitcoin::Amount::from_sat(1);
    node.take_block(mutated);
    assert_eq!(node.tip().1, 0);
    assert_eq!(node.wanted(), [b1]);
    node.take_block(generator.block(&b1).unwrap().0.clone());
    assert_eq!(node.tip(), (b1, 1));
}

/// A block whose transaction carries witness data commits to it in its coinbase, and connects.
#[test]
fn a_block_with_witness_data_connects() {
    let mut generator = Generator::new();
    let mut node = BtcNode::new(Network::Regtest);
    let b1 = generator.mine(generator.genesis(), Vec::new());
    let mut spend = Generator::spend(&[generator.coinbase(&b1)], 1);
    spend.input[0].witness = bitcoin::Witness::from_slice(&[[0x51]]);
    let b2 = generator.mine(b1, vec![spend]);
    sync(&mut node, &generator);
    assert_eq!(node.tip(), (b2, 2));
}
