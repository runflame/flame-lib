use crate::bitcoin_relay::{self, BitcoinRelay};
use crate::chain::Chain;
use crate::fork_choice::canonical_block;
use crate::ledger::Ledger;
use crate::miner::BitcoinNode;
use crate::p2p::{self, Channels};
use crate::records::{BtcBlockRecords, Vote};
use crate::scenario::PARAMS;
use crate::session::Session;
use crate::sync::{self, BlockSync};
use crate::trace::{Kind, NodeTrace};
use crate::{Context, PublicKey, engine};
use bitcoin::{Amount, TxOut};
use btc_integration::BtcWallet as _;
use btc_integration::wallet::impls::MemoryWallet;
use btc_integration::watcher::impls::{MemorySource, MemoryStorage};
use btc_integration::watcher::{BlockId, BtcEvent, BtcStorage as _, BtcWatcher};
use bytes::Bytes;
use commonware_cryptography::{Signer as _, ed25519};
use commonware_macros::select;
use commonware_p2p::{Receiver, Recipients};
use commonware_runtime::{Handle, Spawner as _, Supervisor as _};
use commonware_utils::channel::mpsc;
use std::collections::BTreeMap;
use std::future;

struct Node {
    context: Context,
    key: ed25519::PrivateKey,
    trace: NodeTrace,
    wallet: MemoryWallet,
    bitcoin: BitcoinNode,
    channels: Channels,
    sync: BlockSync,
    relay: BitcoinRelay,
    mailbox: engine::Mailbox,
    ledger: Ledger,
    chain: Chain,
    voted: u64,
    session: Option<Session>,
    engines_started: u64,
}

pub fn start(
    context: Context,
    key: ed25519::PrivateKey,
    trace: NodeTrace,
    mut watcher: BtcWatcher<MemorySource, MemoryStorage>,
    bitcoin: BitcoinNode,
    wallet: MemoryWallet,
    mut channels: Channels,
) -> Handle<()> {
    context.spawn(move |context| async move {
        let (mailbox, mut from_engine) = mpsc::unbounded_channel();
        let (sync, mut from_sync) = channels.open_sync().await;
        let (relay, mut from_relay) = channels.open_bitcoin().await;
        let genesis_id = watcher.view().best();
        let mut node = Node {
            context,
            // The session of Bitcoin block `N` builds Flame height `N + 2`
            // on top of a block of height `N + 1`.
            chain: Chain::new(genesis_id.height + 1),
            key,
            trace,
            wallet,
            bitcoin,
            channels,
            sync: BlockSync::new(sync),
            relay: BitcoinRelay::new(relay),
            mailbox,
            ledger: Ledger::default(),
            voted: 0,
            session: None,
            engines_started: 0,
        };
        let mut session_blocks = node.on_best_block(genesis_id).await;

        loop {
            // The first branch that is ready runs. The engine goes before
            // Bitcoin: the node takes in what its session has finalized, and
            // only then a new Bitcoin block closes that session.
            select! {
                message = from_engine.recv() => {
                    let Some((session, message)) = message else { break };
                    node.on_engine(session, message).await;
                },
                event = watcher.next() => {
                    let event = event.expect("the source in memory answers");
                    let best = watcher.view().best();
                    node.announce(best);
                    node.read_records(watcher.storage(), &event).await;
                    session_blocks = node.on_best_block(best).await;
                },
                _ = node.proposal_due() => node.propose(),
                (from, block) = receive(&mut session_blocks) => node.store(from, block).await,
                (from, message) = receive(&mut from_sync) => node.on_sync(from, message).await,
                (from, message) = receive(&mut from_relay) => {
                    node.on_relay(watcher.storage(), from, message);
                },
            }
        }
    })
}

/// A closed channel means the network is going down: the node waits to be
/// stopped.
async fn receive(receiver: &mut impl Receiver<PublicKey = PublicKey>) -> (PublicKey, Bytes) {
    match receiver.recv().await {
        Ok((from, data)) => (from, data.into()),
        Err(_) => future::pending().await,
    }
}

impl Node {
    fn announce(&mut self, best: BlockId) {
        if PARAMS.relay_bitcoin_blocks {
            self.relay.announce(best);
        }
    }

    fn on_relay(&mut self, storage: &MemoryStorage, from: PublicKey, message: Bytes) {
        match bitcoin_relay::Message::decode(message) {
            Some(bitcoin_relay::Message::Announcement(block)) if !storage.contains(block) => {
                self.relay.request(block, from);
            }
            Some(bitcoin_relay::Message::Request(block)) if storage.contains(block) => {
                self.relay.answer(from, block);
            }
            Some(bitcoin_relay::Message::Block(block)) if self.relay.awaits(block) => {
                self.bitcoin.submit(block);
            }
            _ => {}
        }
    }

    async fn read_records(&mut self, storage: &MemoryStorage, event: &BtcEvent) {
        let mut added = Vec::new();
        for &id in event.blocks() {
            let block = storage.block(id).await.expect("a storage in memory");
            let block = block.expect("the watcher stored the blocks of its event");
            added.push(BtcBlockRecords::from_block(id, &block));
        }
        self.ledger.apply(event.removed(), added);
    }

    /// Returns where the blocks of the new session come.
    async fn on_best_block(&mut self, best: BlockId) -> p2p::Receiver {
        if let Some(session) = self.session.take() {
            session.close();
        }
        self.sync.retry();
        self.trace.record(Kind::BestBlock(best));
        self.follow_votes();

        // The session of this block builds on a block of the height below
        // its own. If the previous session left none, a trivial one closes
        // that height, and the node votes for the latest block of it.
        let height = best.height + 2;
        for closed in self.chain.close_heights(height - 1) {
            self.trace.record(Kind::Trivial(self.chain.name(&closed)));
        }
        self.vote(height - 1).await;
        self.open_session(best, height).await
    }

    fn follow_votes(&mut self) {
        let mut heights = BTreeMap::new();
        for vote in self.ledger.votes() {
            if let Some(block) = self.chain.get(&vote.block) {
                heights.insert(vote.block, block.height);
            } else if !self.chain.contains(&vote.block) {
                // A vote counts only at a node that has its block. This one
                // will count from the next Bitcoin block, if the block comes.
                self.sync.request(vote.block, Recipients::All);
            }
        }
        let weights = self.ledger.block_weights(&heights);
        let Some(canonical) = canonical_block(&self.chain, &weights) else {
            return;
        };
        if !self.chain.extends(self.chain.head(), canonical) {
            let dropped = self.chain.switch(canonical);
            self.trace.record(Kind::MovedByVotes { dropped });
        }
    }

    async fn vote(&mut self, height: u64) {
        let validator = self.key.public_key();
        if height <= self.voted || !self.ledger.has_active_burn(&validator, height) {
            return;
        }
        let Some(block) = self.chain.latest(height) else {
            return;
        };
        let output = TxOut {
            value: Amount::ZERO,
            script_pubkey: Vote { block }.to_script(),
        };
        // The wallet has one coin: the vote source left by the Burn or by the
        // previous vote. It cannot spend it until a Bitcoin block has it.
        if self.wallet.send(output).await.is_err() {
            self.trace.record(Kind::VoteFailed { height });
            return;
        }
        self.voted = height;
        self.trace.record(Kind::Voted(self.chain.name(&block)));
    }

    async fn open_session(&mut self, btc_block: BlockId, height: u64) -> p2p::Receiver {
        let committee = self.ledger.committee(height);
        let start = self.chain.head();
        let node_of = |validator| self.trace.node_of(validator);
        self.trace.record(Kind::SessionOpened {
            session: btc_block,
            committee: committee.iter().filter_map(node_of).collect(),
            start: self.chain.name(&start),
        });

        let (blocks, trace) = (&mut self.channels.blocks, &self.channels.trace);
        let opened = p2p::open_session(blocks, trace, btc_block, sync::block_content).await;
        let (blocks, incoming) = opened;
        let engine = if committee.is_empty() {
            None
        } else {
            self.engines_started += 1;
            let context = self.context.child("session");
            let context = context.with_attribute("n", self.engines_started);
            let cfg = engine::Config {
                key: self.key.clone(),
                btc_block,
                committee,
                start,
            };
            Some(engine::start(context, cfg, &mut self.channels, self.mailbox.clone()).await)
        };
        self.session = Some(Session::new(
            btc_block,
            height,
            self.context.child("session"),
            self.trace.clone(),
            blocks,
            engine,
        ));
        incoming
    }

    async fn on_engine(&mut self, session: BlockId, message: engine::Message) {
        match &mut self.session {
            Some(open) if open.btc_block == session => {
                open.handle(message, &mut self.chain).await;
            }
            // The engine of a session the node has left.
            _ => {}
        }
    }

    async fn proposal_due(&self) {
        match &self.session {
            Some(session) => session.proposal_due().await,
            None => future::pending().await,
        }
    }

    fn propose(&mut self) {
        if let Some(session) = &mut self.session {
            session.propose(&mut self.chain);
        }
    }

    async fn store(&mut self, from: PublicKey, block: Bytes) {
        let Some(block) = self.chain.insert(block) else {
            return;
        };
        if let Some(parent) = self.chain.missing_parent(&block) {
            self.sync.request(parent, Recipients::One(from));
        }
        if let Some(session) = &mut self.session {
            session.block_arrived(block, &mut self.chain).await;
        }
    }

    async fn on_sync(&mut self, from: PublicKey, message: Bytes) {
        match sync::Message::decode(message) {
            Some(sync::Message::Request(block)) => self.sync.answer(from, block, &self.chain),
            Some(sync::Message::Block(block)) => self.store(from, block).await,
            None => {}
        }
    }
}
