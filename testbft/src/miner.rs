use crate::ledger::Ledger;
use crate::records::{BtcBlockRecords, Burn};
use crate::scenario::{BTC_LAG_MS, BURN_PER_BLOCK, FUNDS, Step};
use crate::trace::since_start;
use crate::{Context, PublicKey};
use bitcoin::TxOut;
use bitcoin::secp256k1::SecretKey;
use btc_integration::BtcWallet as _;
use btc_integration::wallet::impls::MemoryWallet;
use btc_integration::watcher::impls::{Lag, MemoryBtc, MemorySource};
use btc_integration::watcher::{BlockId, ChainSource as _};
use commonware_runtime::{Clock, Spawner as _};
use commonware_utils::channel::mpsc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

pub struct Mined {
    pub at: Duration,
    pub block: BlockId,
    pub note: &'static str,
}

#[derive(Clone)]
pub struct BitcoinNode(Arc<Lag>);

impl BitcoinNode {
    /// Takes a block together with the blocks under it. A block that is not
    /// higher than its best one changes nothing.
    pub fn submit(&self, block: BlockId) {
        if block.height > self.0.best().height {
            self.0.deliver(block);
        }
    }
}

pub struct Miner {
    btc: MemoryBtc,
    validators: Vec<PublicKey>,
    wallets: Vec<MemoryWallet>,
    pub genesis_id: BlockId,
    deliveries: Vec<mpsc::UnboundedSender<(BlockId, SystemTime)>>,
    pub mined: Vec<Mined>,
}

impl Miner {
    pub fn new(validators: Vec<PublicKey>) -> Self {
        let btc = MemoryBtc::new();
        let wallets = (1..=validators.len() as u8).map(|seed| {
            let key = SecretKey::from_slice(&[seed; 32]).expect("a valid key");
            let wallet = MemoryWallet::new(btc.clone(), key);
            btc.mine_coins(wallet.script_pubkey(), FUNDS);
            wallet
        });
        let wallets = wallets.collect();
        let genesis_id = btc.mine();
        Miner {
            btc,
            validators,
            wallets,
            genesis_id,
            deliveries: Vec::new(),
            mined: vec![Mined {
                at: Duration::ZERO,
                block: genesis_id,
                note: "genesis",
            }],
        }
    }

    pub fn wallet(&self, node: usize) -> MemoryWallet {
        self.wallets[node].clone()
    }

    /// Call once per node, in their order.
    pub fn connect(&mut self, context: Context) -> (MemorySource, BitcoinNode) {
        let (source, lag) = self.btc.lagging_source();
        let bitcoin = BitcoinNode(Arc::new(lag));
        let node = bitcoin.clone();
        let (deliver, mut delivered) = mpsc::unbounded_channel::<(BlockId, SystemTime)>();
        self.deliveries.push(deliver);
        context.spawn(move |context| async move {
            while let Some((block, at)) = delivered.recv().await {
                context.sleep_until(at).await;
                node.submit(block);
            }
        });
        (source, bitcoin)
    }

    pub async fn play(&mut self, step: &Step, now: SystemTime) {
        for &(node, duration) in step.burns {
            let burn = Burn {
                start_height: 0,
                duration,
                validator: self.validators[node].clone(),
            };
            let output = TxOut {
                value: BURN_PER_BLOCK * u64::from(duration),
                script_pubkey: burn.to_script(),
            };
            let sent = self.wallets[node].send(output).await;
            sent.expect("a funded wallet");
        }

        let (best, new_blocks) = match step.reorg {
            Some((depth, new_blocks)) => (self.btc.reorg(depth, new_blocks), new_blocks),
            None => (self.btc.mine(), 1),
        };
        let chain = self.btc.best_chain();
        let mut note = step.note;
        for &block in &chain[chain.len() - new_blocks as usize..] {
            let at = since_start(now);
            self.mined.push(Mined { at, block, note });
            note = "";
        }

        for (node, deliver) in self.deliveries.iter().enumerate() {
            if step.missed_by == Some(node) {
                continue;
            }
            let mut at = now + Duration::from_millis(BTC_LAG_MS[node]);
            if let Some((late, by)) = step.late
                && late == node
            {
                at += by;
            }
            let sent = deliver.send((best, at));
            sent.expect("the delivery task runs");
        }
    }

    pub async fn ledger(&self) -> Ledger {
        let source = self.btc.source();
        let mut blocks = Vec::new();
        for id in self.btc.best_chain() {
            let found = source.block(id.hash).await.expect("a source in memory");
            let (block, _) = found.expect("a block of the best chain");
            blocks.push(BtcBlockRecords::from_block(id, &block));
        }
        let mut ledger = Ledger::default();
        ledger.apply(&[], blocks);
        ledger
    }
}
