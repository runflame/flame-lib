use crate::chain::BlockName;
use crate::{Context, Digest, PublicKey};
use btc_integration::watcher::BlockId;
use commonware_runtime::Clock as _;
use commonware_utils::sync::Mutex;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Content {
    pub kind: &'static str,
    pub view: Option<u64>,
    pub block: Option<Digest>,
    pub bitcoin: Option<BlockId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivery {
    /// `None`: the message came outside the sessions.
    pub session: Option<BlockId>,
    pub from: usize,
    pub content: Content,
    /// The size of the message without the time its sender put into it.
    pub bytes: usize,
    /// From the send to the moment the node took the message.
    pub flight: Duration,
}

/// `session` is the Bitcoin block of the BFT session the event belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    BestBlock(BlockId),
    SessionOpened {
        session: BlockId,
        committee: Vec<usize>,
        start: BlockName,
    },
    Trivial(BlockName),
    Voted(BlockName),
    VoteFailed {
        height: u64,
    },
    MovedByVotes {
        dropped: u64,
    },
    MovedBySession {
        dropped: u64,
    },
    Proposed {
        session: BlockId,
        view: u64,
        block: BlockName,
        bytes: usize,
    },
    Nullified {
        session: BlockId,
        view: u64,
    },
    Finalized {
        session: BlockId,
        view: u64,
        block: Digest,
    },
    Received(Delivery),
}

#[derive(Clone, Debug)]
pub struct Event {
    pub at: Duration,
    pub node: usize,
    pub kind: Kind,
}

/// The clock of the simulation starts at the Unix epoch.
pub fn since_start(now: SystemTime) -> Duration {
    now.duration_since(UNIX_EPOCH).expect("clock before epoch")
}

#[derive(Clone)]
pub struct Trace {
    events: Arc<Mutex<Vec<Event>>>,
    peers: Arc<[PublicKey]>,
}

impl Trace {
    pub fn new(peers: &[PublicKey]) -> Self {
        Trace {
            events: Arc::default(),
            peers: peers.into(),
        }
    }

    pub fn of_node(&self, node: usize, clock: Context) -> NodeTrace {
        NodeTrace {
            trace: self.clone(),
            node,
            clock: Arc::new(clock),
        }
    }

    pub fn snapshot(&self) -> Vec<Event> {
        self.events.lock().clone()
    }
}

#[derive(Clone)]
pub struct NodeTrace {
    trace: Trace,
    pub node: usize,
    clock: Arc<Context>,
}

impl NodeTrace {
    pub fn node_of(&self, peer: &PublicKey) -> Option<usize> {
        self.trace.peers.iter().position(|known| known == peer)
    }

    pub fn now(&self) -> SystemTime {
        self.clock.current()
    }

    pub fn record(&self, kind: Kind) {
        let event = Event {
            at: since_start(self.now()),
            node: self.node,
            kind,
        };
        self.trace.events.lock().push(event);
    }
}
