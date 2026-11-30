use crate::chain::Chain;
use crate::engine::{Message, View};
use crate::scenario::PARAMS;
use crate::trace::{Kind, NodeTrace};
use crate::{Context, Digest, p2p};
use btc_integration::watcher::BlockId;
use commonware_p2p::Sender as _;
use commonware_runtime::{Clock, Handle, IoBuf};
use commonware_utils::channel::{fallible::OneshotExt, oneshot};
use rand::RngExt;
use std::collections::HashMap;
use std::future;
use std::time::{Duration, SystemTime};

struct Proposal {
    due: SystemTime,
    view: View,
    response: oneshot::Sender<Digest>,
}

pub struct Session {
    pub btc_block: BlockId,
    height: u64,
    context: Context,
    trace: NodeTrace,
    blocks: p2p::Sender,
    /// `None`: the committee is empty, so nobody builds blocks.
    engine: Option<Handle<()>>,
    proposal: Option<Proposal>,
    /// What the engine wants checked, by the block the node has yet to get.
    unchecked: HashMap<Digest, Vec<(View, oneshot::Sender<bool>)>>,
    finalized: Option<Digest>,
}

impl Session {
    pub fn new(
        btc_block: BlockId,
        height: u64,
        context: Context,
        trace: NodeTrace,
        blocks: p2p::Sender,
        engine: Option<Handle<()>>,
    ) -> Self {
        Session {
            btc_block,
            height,
            context,
            trace,
            blocks,
            engine,
            proposal: None,
            unchecked: HashMap::new(),
            finalized: None,
        }
    }

    pub fn close(self) {
        if let Some(engine) = self.engine {
            engine.abort();
        }
    }

    pub async fn handle(&mut self, message: Message, chain: &mut Chain) {
        match message {
            // The engine asks as soon as the view starts. The block goes out
            // one block time later.
            Message::Propose { view, response } => {
                self.proposal = Some(Proposal {
                    due: self.context.current() + PARAMS.block_time,
                    view,
                    response,
                });
            }
            Message::Verify {
                view,
                block,
                response,
            } => {
                if chain.contains(&block) {
                    let valid = self.verify(view, block, chain).await;
                    response.send_lossy(valid);
                } else {
                    // The vote of the leader came ahead of its block.
                    let waiting = self.unchecked.entry(block).or_default();
                    waiting.push((view, response));
                }
            }
            Message::Relay { block, to } => {
                if let Some(bytes) = chain.bytes(&block) {
                    self.blocks.send(to, IoBuf::from(bytes.clone()), false);
                }
            }
            Message::Finalized { block } => {
                self.finalized = Some(block);
                self.follow_finalized(chain);
            }
        }
    }

    /// Never resolves if the engine has asked for no block.
    pub async fn proposal_due(&self) {
        match &self.proposal {
            Some(proposal) => self.context.sleep_until(proposal.due).await,
            None => future::pending().await,
        }
    }

    pub fn propose(&mut self, chain: &mut Chain) {
        let Some(Proposal { view, response, .. }) = self.proposal.take() else {
            return;
        };
        let nonce: u64 = self.context.random();
        let size = self.context.random_range(PARAMS.block_size);
        let Some(block) = chain.build(view.parent, self.height, nonce, size) else {
            return;
        };
        self.trace.record(Kind::Proposed {
            session: self.btc_block,
            view: view.number,
            block: chain.name(&block),
            bytes: chain.bytes(&block).expect("the block was built").len(),
        });
        response.send_lossy(block);
    }

    async fn verify(&mut self, view: View, block: Digest, chain: &Chain) -> bool {
        let ms = self.context.random_range(PARAMS.verify_ms);
        self.context.sleep(Duration::from_millis(ms)).await;
        let Some(block) = chain.get(&block) else {
            return false;
        };
        block.parent == view.parent && block.height == self.height && !block.trivial
    }

    /// The node waits until it has every block under the finalized one.
    fn follow_finalized(&mut self, chain: &mut Chain) {
        let Some(finalized) = self.finalized else {
            return;
        };
        if chain.get(&finalized).is_none() || chain.head() == finalized {
            return;
        }
        let dropped = chain.switch(finalized);
        if dropped > 0 {
            self.trace.record(Kind::MovedBySession { dropped });
        }
    }

    pub async fn block_arrived(&mut self, block: Digest, chain: &mut Chain) {
        self.follow_finalized(chain);
        for (view, response) in self.unchecked.remove(&block).unwrap_or_default() {
            let valid = self.verify(view, block, chain).await;
            response.send_lossy(valid);
        }
    }
}
