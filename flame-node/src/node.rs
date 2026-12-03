//! A full node: a `flamed` chain whose blocks and transactions cross deflagation links over QUIC.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use deflagation::{Config, Contact, LinkKey, Node as Links, Ranker, Seen, Weight};
use deflagation_noise::Noise;
use deflagation_quic::Quic;
use flamechain::{Block, BlockHash};
use flamed::{Node, NodeError, SharedNode, TxStatus};
use flamevm::TxID;
use rand::rngs::StdRng;
use tokio::time::{Instant, MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

use crate::exchange::{Chain, Exchange, Out};
use crate::wire::Hash;

/// How many links a node dials (AD-4's `LINKS_TARGET`).
const LINKS_TARGET: usize = 8;
/// How many links a node holds at most.
const MAX_LINKS: usize = 16;
/// How often the mempool is looked at for transactions submitted over RPC, to announce them.
const PENDING_EVERY: Duration = Duration::from_millis(200);

/// How a node runs.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Where it accepts links.
    pub listen: SocketAddr,
    /// The nodes it joins through.
    pub seeds: Vec<Contact>,
    /// Mint a block this often: the devnet's one minter, until consensus decides who mints. `None` only follows.
    pub mint_every: Option<Duration>,
}

/// The chain, as the exchange sees it.
struct Flamed<'a>(&'a mut Node);

impl Chain for Flamed<'_> {
    type Block = Block;
    type Error = NodeError;

    fn decode_block(&self, bytes: &[u8]) -> Option<Block> {
        Block::from_bytes_bounded(bytes, self.0.params()).ok()
    }

    fn block_id(block: &Block) -> (Hash, Hash) {
        (
            block.header.id().into_bytes(),
            block.header.parent.into_bytes(),
        )
    }

    fn has_block(&self, hash: &Hash) -> bool {
        self.0.height_of(&BlockHash::new(*hash)).is_some()
    }

    fn block_bytes(&mut self, hash: &Hash) -> Result<Option<Vec<u8>>, NodeError> {
        self.0.block_bytes(&BlockHash::new(*hash))
    }

    fn connect(&mut self, block: &Block) -> Result<bool, NodeError> {
        match self.0.accept_block(block) {
            Ok(_) => Ok(true),
            Err(error @ (NodeError::Archive { .. } | NodeError::Io(_) | NodeError::Cold(_))) => {
                Err(error)
            }
            Err(error) => {
                eprintln!(
                    "refused block {}: {error}",
                    hex(block.header.id().as_bytes())
                );
                Ok(false)
            }
        }
    }

    fn has_tx(&self, txid: &Hash) -> bool {
        self.0.tx_status(&TxID(*txid)) != TxStatus::Unknown
    }

    fn pending_tx(&self, txid: &Hash) -> Result<Option<Vec<u8>>, NodeError> {
        self.0.pending_tx(&TxID(*txid))
    }

    fn pending_txids(&self) -> Vec<Hash> {
        self.0
            .pending_txids()
            .into_iter()
            .map(|txid| txid.0)
            .collect()
    }

    fn root(&self) -> Hash {
        self.0.tip().contract_root
    }

    fn admit_tx(&mut self, bytes: &[u8]) -> Option<Hash> {
        self.0.submit(bytes).ok().map(|txid| txid.0)
    }
}

/// Ranks all peers alike and vouches for the seeds, so that a node never runs out of nodes to dial; as
/// flame-chat does, until weights come from the chain (NW-7).
#[derive(Default)]
struct Seeds(Vec<Contact>);

impl Ranker for Seeds {
    fn contacts(&self) -> Vec<Contact> {
        self.0.clone()
    }

    fn observe(&mut self, _: Seen) {}

    fn weight(&self, _: &LinkKey) -> Weight {
        Weight::Measured(0)
    }
}

/// A node: its chain, its links, and the exchange between them.
pub struct FullNode {
    chain: SharedNode,
    quic: Quic<StdRng, Seeds>,
    exchange: Exchange<Block>,
    mint_every: Option<Duration>,
}

impl FullNode {
    /// A node over `chain`, as `settings` say, with a new link key. Its network id is the genesis hash, so nodes of
    /// other chains cannot link to it.
    ///
    /// # Errors
    ///
    /// If it cannot take the address.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime.
    pub fn new(chain: Node, settings: Settings) -> io::Result<Self> {
        let network_id = chain.block_summary(0).map_err(io::Error::other)?.id.0;
        let socket = UdpSocket::bind(settings.listen)?;
        let address = socket.local_addr()?;
        let mut links = Links::new(
            Some(address),
            Config::new(LINKS_TARGET, MAX_LINKS),
            Noise::generate(&network_id),
            Seeds(settings.seeds.clone()),
            rand::make_rng(),
        );
        for seed in settings.seeds {
            links.add_address(seed);
        }
        Ok(Self {
            chain: Arc::new(Mutex::new(chain)),
            quic: Quic::new(socket, links)?,
            exchange: Exchange::new(),
            mint_every: settings.mint_every,
        })
    }

    /// The chain, shared: for RPC, and for anyone who submits or looks.
    #[must_use]
    pub fn chain(&self) -> SharedNode {
        Arc::clone(&self.chain)
    }

    /// What it takes to dial this node.
    ///
    /// # Errors
    ///
    /// If the system cannot tell the address.
    pub fn contact(&self) -> io::Result<Contact> {
        Ok(Contact {
            address: self.quic.local_addr()?,
            key: self.quic.node().key(),
        })
    }

    /// Runs until `shutdown`, or until the chain fails in a way it cannot carry on from.
    ///
    /// # Errors
    ///
    /// That failure.
    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), NodeError> {
        let origin = Instant::now();
        let mut mint = interval(self.mint_every.unwrap_or(Duration::from_secs(3600)));
        mint.set_missed_tick_behavior(MissedTickBehavior::Delay);
        mint.reset();
        let mut pending = interval(PENDING_EVERY);
        loop {
            let outs = tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                delivery = self.quic.next() => {
                    let now = origin.elapsed();
                    let (chain, exchange) = (&self.chain, &mut self.exchange);
                    tokio::task::block_in_place(|| {
                        exchange.received(&mut Flamed(&mut lock(chain)), delivery.link, delivery.channel, &delivery.message, now)
                    })?
                }
                _ = mint.tick(), if self.mint_every.is_some() => {
                    let chain = &self.chain;
                    let minted = tokio::task::block_in_place(|| -> Result<_, NodeError> {
                        let mut node = lock(chain);
                        let hash = node.mint_block()?;
                        let size = node.block_bytes(&hash)?.map_or(0, |bytes| bytes.len());
                        Ok((hash, size))
                    });
                    match minted {
                        Ok((hash, size)) => self.exchange.minted(hash.into_bytes(), u32::try_from(size).unwrap_or(u32::MAX)),
                        Err(error @ NodeError::Archive { .. }) => return Err(error),
                        Err(error) => {
                            eprintln!("no block this tick: {error}");
                            Vec::new()
                        }
                    }
                }
                _ = pending.tick() => self.exchange.pending(&Flamed(&mut lock(&self.chain)))?,
            };
            self.carry(outs);
        }
    }

    fn carry(&mut self, outs: Vec<Out>) {
        let links = self.quic.node_mut();
        for out in outs {
            match out {
                Out::Send(link, message) => {
                    links.send_to(link, message.channel(), &message.encode())
                }
                Out::Announce(message, except) => {
                    links.relay(message.channel(), &message.encode(), except)
                }
            }
        }
    }
}

fn lock(chain: &SharedNode) -> MutexGuard<'_, Node> {
    chain
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
