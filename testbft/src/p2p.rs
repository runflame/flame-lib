use crate::flight::{self, Classify};
use crate::scenario::{BANDWIDTH, LATENCY_MS, NODES, PARAMS};
use crate::trace::NodeTrace;
use crate::{Context, Digest, PublicKey, bitcoin_relay, engine::Scheme, sync};
use bitcoin::BlockHash;
use bitcoin::hashes::Hash as _;
use btc_integration::watcher::BlockId;
use commonware_consensus::simplex::max_payload_size;
use commonware_p2p::{
    Channel, max_message_size,
    simulated::{self, Control, Link, Network, Oracle},
    utils::mux::{MuxHandle, Muxer, SubReceiver, SubSender, prefixed},
};
use commonware_runtime::{Quota, Supervisor as _};
use commonware_utils::{NZU32, NZUsize, Probability};
use std::time::Duration;

const QUOTA: Quota = Quota::per_second(NZU32!(1_024));

type Wire = simulated::Sender<PublicKey, Context>;
pub type Mux = MuxHandle<Wire>;
pub type Sender = flight::Sender<SubSender<Wire>>;
pub type Receiver = flight::Receiver<SubReceiver<PublicKey>>;
pub type BitcoinSender = flight::Sender<Wire>;
pub type BitcoinReceiver = flight::Receiver<simulated::Receiver<PublicKey>>;

/// The subchannel of the blocks channel where a node asks its peers for the
/// blocks it lacks. Every node keeps it open.
const SYNC: Channel = 0;
const BITCOIN: Channel = 4;

pub fn hash_prefix(hash: BlockHash) -> u64 {
    let hash = hash.to_byte_array();
    u64::from_le_bytes(hash[..8].try_into().expect("eight bytes"))
}

/// Never [`SYNC`].
fn subchannel(btc_block: BlockId) -> Channel {
    hash_prefix(btc_block.hash) | 1
}

pub async fn open_session(
    channel: &mut Mux,
    trace: &NodeTrace,
    btc_block: BlockId,
    classify: Classify,
) -> (Sender, Receiver) {
    let opened = channel.register(subchannel(btc_block)).await;
    let opened = opened.expect("the node has left its earlier session of this block");
    flight::wrap(trace, opened, Some(btc_block), classify)
}

/// A message for a subchannel the node has not opened is dropped.
pub struct Channels {
    pub control: Control<PublicKey, Context>,
    pub trace: NodeTrace,
    pub votes: Mux,
    pub certificates: Mux,
    pub resolver: Mux,
    pub blocks: Mux,
}

impl Channels {
    pub async fn open(
        context: &Context,
        oracle: &Oracle<PublicKey, Context>,
        peer: &PublicKey,
        trace: NodeTrace,
    ) -> Self {
        let control = oracle.control(peer.clone());
        Channels {
            trace,
            votes: mux(context, &control, 0).await,
            certificates: mux(context, &control, 1).await,
            resolver: mux(context, &control, 2).await,
            blocks: mux(context, &control, 3).await,
            control,
        }
    }

    pub async fn open_sync(&mut self) -> (Sender, Receiver) {
        let opened = self.blocks.register(SYNC).await;
        let opened = opened.expect("nobody has opened it");
        flight::wrap(&self.trace, opened, None, sync::content)
    }

    pub async fn open_bitcoin(&self) -> (BitcoinSender, BitcoinReceiver) {
        let opened = self.control.register(BITCOIN, QUOTA).await;
        let opened = opened.expect("the network runs");
        flight::wrap(&self.trace, opened, None, bitcoin_relay::content)
    }
}

async fn mux(context: &Context, control: &Control<PublicKey, Context>, channel: Channel) -> Mux {
    let registered = control.register(channel, QUOTA).await;
    let (sender, receiver) = registered.expect("the network runs");
    let context = context.child("mux").with_attribute("channel", channel);
    let (muxer, handle) = Muxer::new(context, sender, receiver);
    muxer.start();
    handle
}

pub async fn start(context: Context, peers: &[PublicKey]) -> Oracle<PublicKey, Context> {
    let cfg = simulated::Config {
        max_size: max_message_size([
            flight::STAMP + prefixed(max_payload_size::<Scheme, Digest>(NODES as u32)),
            flight::STAMP + prefixed(PARAMS.block_size.end() + 1024),
            flight::STAMP + bitcoin_relay::MAX_MESSAGE,
        ]),
        max_peers_per_set: NZUsize!(NODES),
        disconnect_on_block: true,
        tracked_peer_sets: NZUsize!(1),
    };
    let (network, oracle) = Network::new_with_peers(context, cfg, peers.to_vec()).await;
    network.start();
    for peer in peers {
        let limit = Some(BANDWIDTH);
        let limited = oracle.limit_bandwidth(peer.clone(), limit, limit).await;
        limited.expect("the network runs");
    }
    for (a, from) in peers.iter().enumerate() {
        for (b, to) in peers.iter().enumerate() {
            if a == b {
                continue;
            }
            let link = Link {
                latency: Duration::from_millis(LATENCY_MS[a][b]),
                jitter: Duration::from_millis(LATENCY_MS[a][b] / 10),
                success_rate: Probability::new(100, 100).expect("a probability"),
            };
            let added = oracle.add_link(from.clone(), to.clone(), link).await;
            added.expect("two different peers");
        }
    }
    oracle
}
