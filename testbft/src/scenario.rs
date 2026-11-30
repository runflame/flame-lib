use bitcoin::Amount;
use std::ops::RangeInclusive;
use std::time::Duration;

pub const NODES: usize = 6;
pub const REGIONS: [&str; NODES] = [
    "us-east", "us-west", "eu-west", "ap-south", "ap-ne", "sa-east",
];
pub const LATENCY_MS: [[u64; NODES]; NODES] = [
    [0, 35, 40, 95, 80, 60],
    [35, 0, 70, 110, 55, 90],
    [40, 70, 0, 60, 110, 100],
    [95, 110, 60, 0, 65, 160],
    [80, 55, 110, 65, 0, 130],
    [60, 90, 100, 160, 130, 0],
];
/// How long a Bitcoin block travels from the miner to each node.
pub const BTC_LAG_MS: [u64; NODES] = [150, 300, 450, 900, 700, 500];
pub const BTC_INTERVAL: Duration = Duration::from_secs(30);
/// The size of a Bitcoin block when one node sends it to another: the message
/// is padded to it.
pub const BITCOIN_BLOCK_SIZE: RangeInclusive<usize> = 1024 * 1024..=3 * 1024 * 1024;
/// How many bytes a second a node sends, and as many it receives: 100 Mbit/s.
pub const BANDWIDTH: usize = 12_500_000;
/// How long the nodes run after the last Bitcoin block.
pub const SETTLE: Duration = Duration::from_secs(20);

pub const FUNDS: Amount = Amount::from_sat(10_000_000);
/// A Burn weighs its amount over its duration. With one amount per block
/// every Burn of the scenario weighs the same.
pub const BURN_PER_BLOCK: Amount = Amount::from_sat(7_000);
pub const DURATION: u16 = 144;
/// Shorter than the protocol allows, so that the Burn expires within the
/// scenario.
pub const SHORT_DURATION: u16 = 7;

pub struct Params {
    /// The BFT delta: a leader has two of them to propose, a view has three
    /// to end.
    pub delta: Duration,
    /// How long a leader waits before it proposes a block.
    pub block_time: Duration,
    pub block_size: RangeInclusive<usize>,
    pub verify_ms: RangeInclusive<u64>,
    /// A node gives up at once on a leader it has not heard from for four
    /// deltas while it has heard from a quorum.
    pub skip_inactive_leaders: bool,
    pub relay_bitcoin_blocks: bool,
}

pub const PARAMS: Params = Params {
    delta: Duration::from_secs(4),
    block_time: Duration::from_secs(3),
    block_size: 1024..=32 * 1024,
    verify_ms: 5..=15,
    skip_inactive_leaders: true,
    relay_bitcoin_blocks: true,
};

pub struct Step {
    pub note: &'static str,
    pub after: Duration,
    /// The nodes whose Burn waits for this block, each with its duration.
    pub burns: &'static [(usize, u16)],
    /// Instead of a new block: the depth of the reorg and the length of the
    /// new branch.
    pub reorg: Option<(u64, u64)>,
    /// A node that gets the block from Bitcoin this much later than usual.
    pub late: Option<(usize, Duration)>,
    /// A node that never gets the block from Bitcoin. Without the relay it
    /// sees the block when the next one comes.
    pub missed_by: Option<usize>,
}

const STEP: Step = Step {
    note: "",
    after: BTC_INTERVAL,
    burns: &[],
    reorg: None,
    late: None,
    missed_by: None,
};

pub const SCENARIO: &[Step] = &[
    Step {
        note: "burn: node 0",
        burns: &[(0, DURATION)],
        ..STEP
    },
    Step {
        note: "burn: nodes 1, 2, 3",
        burns: &[(1, DURATION), (2, DURATION), (3, DURATION)],
        ..STEP
    },
    Step {
        note: "burn: node 4, for 7 blocks",
        burns: &[(4, SHORT_DURATION)],
        ..STEP
    },
    STEP,
    Step {
        note: "Bitcoin does not bring it to node 1",
        missed_by: Some(1),
        ..STEP
    },
    Step {
        note: "Bitcoin brings it to node 3 10 s late",
        late: Some((3, Duration::from_secs(10))),
        ..STEP
    },
    STEP,
    Step {
        note: "2 s after the previous one",
        after: Duration::from_secs(2),
        ..STEP
    },
    STEP,
    Step {
        note: "burn: node 5",
        burns: &[(5, DURATION)],
        ..STEP
    },
    Step {
        note: "reorg: 2 blocks replace it",
        after: Duration::from_secs(10),
        reorg: Some((1, 2)),
        ..STEP
    },
    STEP,
    STEP,
    STEP,
    STEP,
];
