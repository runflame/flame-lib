//! A full node: a `flamestore` chain run by Simplex BFT over deflagation links over QUIC.
//!
//! Each Bitcoin block the node connects, of height `H - 2`, begins the epoch of the group of height `H`, its minters
//! the seal chains as of block `H - 6` (module `sessions`). The leader of a round builds its block on its tip's state, anchored to the Bitcoin block of its
//! session, and proposes it; the others validate it by executing it. `flamestore` takes a block once it is final.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deflagation::{Addresses, Config, Contact, LinkId, Node as Links};
use deflagation_bft::chain::{
    BULK, COMING_FOR, Chain, Epoch, Fault, History, Id, Local, MAX_BLOCK, MAX_MESSAGE, Message,
    Out, Refusal,
};
use deflagation_bft::kind::Host as _;
use deflagation_bft::mempool::{self, Mempool};
use deflagation_bft::timeout::{Clock, Filter};
use deflagation_noise::Noise;
use deflagation_quic::{Answered, Carried, Delivery, Quic};
use flamechain::{Block, BlockHash, BlockHeader, ChainParams, Slot};
use flamestore::{GenesisFile, Node, NodeConfig, NodeError, SharedNode, TxStatus};
use flamevm::TxID;
use rand::Rng as _;
use rand::rngs::StdRng;
use tokio::time::{Instant, interval, sleep_until};
use tokio_util::sync::CancellationToken;

use crate::flame::{Flame, Host, Tx};
use crate::minters::{Keys, Signer};
use crate::peering::Peers;
use crate::snapshots::{self, Served};

/// How many links a node dials (AD-4's `LINKS_TARGET`).
const LINKS_TARGET: usize = 8;
/// How many links a node holds at most.
const MAX_LINKS: usize = 16;
/// How often the mempool is looked at for transactions submitted over RPC, to pool them.
const PENDING_EVERY: Duration = Duration::from_millis(200);
/// How often new Bitcoin blocks are looked at for entries and sessions.
const BITCOIN_EVERY: Duration = Duration::from_millis(250);
/// How many bytes of transactions a block takes at most: a block answer's room, less the block's own encoding.
const ROOM: u64 = MAX_BLOCK as u64 - (64 << 10);
/// How long it waits with nothing due.
const IDLE: Duration = Duration::from_secs(60);

/// How a node runs.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The socket it links over: `[::]:<port>` takes IPv4 and IPv6 alike on Linux and macOS.
    pub listen: SocketAddr,
    /// Where others reach it (NW-4): its public IPv4 address, its IPv6 one, or both. `None` gives the socket's address,
    /// or none if the socket is bound to all interfaces, as such a node cannot tell its own; with none it accepts no
    /// links and is reached through its peers (PN-1).
    pub advertise: Option<Addresses>,
    /// Its operator's other nodes, and nodes the operator trusts (AD-4): always dialed, never dropped. On a network
    /// with on-chain entries a node needs none; a new network starts from them.
    pub trusted: Vec<Contact>,
    /// Its link key secret, to keep its link key across restarts, as
    /// [`load_or_create_secret`](crate::peering::load_or_create_secret) keeps it. `None` makes a new one.
    pub secret: Option<[u8; 32]>,
    /// Its BFT secret: of the key a seal chain's `ID01` names, to mint. `None` makes a new one, which no seal chain
    /// names: the node follows.
    pub minter: Option<[u8; 56]>,
    /// How it sets its timeout ([`deflagation_bft::timeout::FILTERS`]).
    pub filter: Filter,
    /// How far apart the finalized blocks it serves snapshots of are ([`snapshots::EVERY`]).
    pub snapshot_every: u64,
    /// Whether a node opened with [`FullNode::open`] whose `flamestore` is at genesis starts from a peer's snapshot,
    /// rather than from genesis: it asks each peer for one, and runs BFT only once it took one.
    pub from_snapshot: bool,
}

/// A node fetching a snapshot to start from: the peers it asked since it last read a Bitcoin block, the newest offer
/// it took that is not sealed on its Bitcoin chain yet and the peer that made it, and the snapshot it takes in parts
/// from the peer that offered it.
#[derive(Debug, Default)]
struct Fetching {
    asked: HashSet<LinkId>,
    waiting: Option<(LinkId, snapshots::Offer)>,
    taking: Option<(LinkId, snapshots::Taking)>,
}

/// How many bytes of contracts and proofs it sends in one answer of coins: a message, less room for the rest.
const COINS_LIMIT: usize = MAX_MESSAGE - 1024;

/// A node walking a peer's coin set, lacking the coins below its snapshot: the peer it asked and waits on, the id it
/// asked for coins after, coins above its tip that wait for it, and the peers that could not help since it last
/// started over.
#[derive(Debug, Default)]
struct CoinSync {
    asked: Option<LinkId>,
    after: Option<[u8; 32]>,
    ahead: Option<(LinkId, flamestore::Coins)>,
    tried: HashSet<LinkId>,
}

/// A node: its chain, its links, and BFT between them.
pub struct FullNode {
    chain: SharedNode,
    params: ChainParams,
    quic: Quic<StdRng, Peers>,
    /// Where others reach it.
    addresses: Addresses,
    bft: Chain<LinkId, Flame>,
    pool: Mempool<LinkId, Flame>,
    /// The epochs so far and their minters' keys, which Bitcoin's blocks begin: none without it.
    #[cfg_attr(not(feature = "btc-embedded"), allow(dead_code))]
    history: Arc<History>,
    #[cfg_attr(not(feature = "btc-embedded"), allow(dead_code))]
    keys: Arc<Keys>,
    /// The Bitcoin block each epoch began at: what the blocks of its session anchor to.
    anchors: BTreeMap<u64, [u8; 32]>,
    /// The highest block of its tip's chain whose transactions left the pool.
    pruned: Id,
    /// The transactions submitted over RPC it pooled.
    pooled: HashSet<[u8; 32]>,
    /// The round it last could not build a block in, so it says so once.
    unbuilt: Option<(u64, u64)>,
    /// How many links it has, as of its last turn.
    links: Arc<AtomicUsize>,
    /// The tickets of the answers it is sending alone, the chain's blocks and the pool's transactions: its upload is
    /// taken until they end.
    answering: (Option<u64>, Option<u64>),
    /// The snapshots it serves.
    served: Served,
    /// Where its `flamestore` lives, to install a snapshot it takes: only if opened with [`FullNode::open`].
    store: Option<(GenesisFile, NodeConfig)>,
    /// Its fetching of a snapshot, while it fetches one.
    fetching: Option<Fetching>,
    /// Its walk of a peer's coin set, while its `flamestore` lacks coins.
    coin_sync: Option<CoinSync>,
    /// Its BFT secret and how it sets its timeout, to start BFT anew from a snapshot it takes.
    minter: [u8; 56],
    local: Local,
    /// The Bitcoin node it runs, the peer that node follows, and the seal chains of its blocks.
    #[cfg(feature = "btc-embedded")]
    bitcoin: Option<(crate::bitcoin::BitcoinLink, flame_btc::Seals)>,
}

/// The time on the wall, since the Unix epoch: what BFT stamps blocks with.
fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

impl FullNode {
    /// A node over `chain`, as `settings` say. Its network id is the genesis hash, so nodes of other chains cannot link
    /// to it.
    /// `chain` must hold its genesis block: one opened from a snapshot opens with [`Self::open`].
    ///
    /// # Errors
    ///
    /// If it cannot take the address.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime.
    pub fn new(chain: Node, settings: Settings) -> io::Result<Self> {
        Self::start(chain, settings, Vec::new(), None)
    }

    /// A node over the `flamestore` of `genesis` and `cfg`, opened, as `settings` say: as [`Self::new`], and it may start
    /// from a peer's snapshot ([`Settings::from_snapshot`]), which it installs there. Its BFT starts from its `flamestore`'s
    /// tip, the headers below the snapshot it started from, if any, kept beside it.
    ///
    /// # Errors
    ///
    /// If `flamestore` does not open, the headers kept do not read, or it cannot take the address.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime.
    pub fn open(genesis: GenesisFile, cfg: NodeConfig, settings: Settings) -> io::Result<Self> {
        let chain = Node::open(&genesis, &cfg).map_err(io::Error::other)?;
        let lower = snapshots::load_lower(&cfg.data_dir, chain.params().version)?;
        Self::start(chain, settings, lower, Some((genesis, cfg)))
    }

    /// A node over `chain`, the headers below the snapshot it started from `lower`, installing a snapshot it takes
    /// into `store`.
    fn start(
        chain: Node,
        settings: Settings,
        lower: Vec<BlockHeader>,
        store: Option<(GenesisFile, NodeConfig)>,
    ) -> io::Result<Self> {
        let mut chain = chain;
        // A `flamestore` opened from a snapshot has no genesis block: its genesis file names it.
        let network_id = match &store {
            Some((genesis, _)) => genesis.genesis_hash.0,
            None => chain.block_summary(0).map_err(io::Error::other)?.id.0,
        };
        let socket = UdpSocket::bind(settings.listen)?;
        let bound = socket.local_addr()?;
        let addresses = settings.advertise.unwrap_or_else(|| {
            if bound.ip().is_unspecified() {
                Addresses::NONE
            } else {
                Addresses::from(bound)
            }
        });
        let mut links = Links::new(
            addresses,
            Config::new(LINKS_TARGET, MAX_LINKS),
            settings.secret.map_or_else(
                || Noise::generate(&network_id),
                |secret| Noise::from_secret(secret, &network_id),
            ),
            Peers::new(settings.trusted.clone()),
            rand::make_rng(),
        );
        for trusted in settings.trusted {
            links.add_address(trusted);
        }

        let params = chain.params();
        let finalized = chain.blockchain().clone();
        // Genesis is in no archive: a node on it knows its header to offer snapshots down to it. A node started from
        // a snapshot knows the headers below it from there.
        let mut served = Served::new(settings.snapshot_every);
        if finalized.height() == 0 {
            served.seed(vec![finalized.header().clone()]);
        }
        let root = if finalized.height() == 0 {
            None
        } else {
            let tip = finalized.header().clone();
            let chain = std::cell::RefCell::new(&mut chain);
            let root = snapshots::root(&tip, network_id, |height| {
                header_at(&mut chain.borrow_mut(), height)
                    .or_else(|| lower.iter().find(|header| header.height == height).cloned())
            });
            Some(root.ok_or_else(|| {
                io::Error::other(format!(
                    "no BFT root at height {}: headers below it missing",
                    tip.height
                ))
            })?)
        };
        served.seed(lower);
        let fetching =
            (settings.from_snapshot && store.is_some() && root.is_none()).then(Fetching::default);
        let coin_sync = (!chain.has_coins()).then(CoinSync::default);
        let chain = Arc::new(Mutex::new(chain));
        let keys = Arc::new(Keys::default());
        let minter = settings.minter.unwrap_or_else(|| {
            let mut secret = [0; 56];
            rand::make_rng::<StdRng>().fill_bytes(&mut secret);
            secret
        });
        let host = host(&chain, minter, &keys, network_id, params, finalized);
        let pool = Mempool::with_host(host.pool(admit(&chain)));
        let history = Arc::new(History::default());
        let start = Arc::new(Epoch::default());
        history.insert(Arc::clone(&start));
        let local = Local {
            filter: settings.filter,
            clock: Clock::EXACT,
            cpu: f64::INFINITY,
        };
        let bft = match root {
            Some(root) => Chain::from_root(Arc::clone(&history), start, local, host, root),
            None => Chain::with_host(Arc::clone(&history), start, local, host),
        };
        let pruned = bft.held();
        Ok(Self {
            chain,
            params,
            quic: Quic::new(socket, links)?,
            addresses,
            bft,
            pool,
            history,
            keys,
            anchors: BTreeMap::new(),
            pruned,
            pooled: HashSet::new(),
            unbuilt: None,
            links: Arc::default(),
            answering: (None, None),
            served,
            store,
            fetching,
            coin_sync,
            minter,
            local,
            #[cfg(feature = "btc-embedded")]
            bitcoin: None,
        })
    }

    /// The chain, shared: for RPC, and for anyone who submits or looks.
    #[must_use]
    pub fn chain(&self) -> SharedNode {
        Arc::clone(&self.chain)
    }

    /// How many links it has, kept up to date as it runs.
    #[must_use]
    pub fn links(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.links)
    }

    /// What it takes to dial this node: none of it if it accepts no links.
    #[must_use]
    pub fn contact(&self) -> Contact {
        Contact {
            addresses: self.addresses,
            key: self.quic.node().key(),
        }
    }

    /// Its BFT key: what its seal chain's `ID01` names for it to mint.
    #[must_use]
    pub fn minter_key(&self) -> crate::minters::Key {
        self.bft.host().key()
    }

    /// Runs its own Bitcoin node, following `link`'s peer, from [`Self::run`] on: its blocks begin the BFT sessions
    /// and carry the entries it dials.
    #[cfg(feature = "btc-embedded")]
    #[must_use]
    pub fn with_bitcoin(mut self, link: crate::bitcoin::BitcoinLink) -> Self {
        // Genesis targets Bitcoin height 0 until flamechain's genesis names its own.
        self.bitcoin = Some((link, flame_btc::Seals::new(0)));
        self
    }

    /// Runs until `shutdown`, or until the chain fails in a way it cannot carry on from.
    ///
    /// # Errors
    ///
    /// That failure.
    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), NodeError> {
        #[cfg(feature = "btc-embedded")]
        if let Some((link, _)) = &self.bitcoin {
            tokio::spawn(link.clone().follow(shutdown.clone()));
        }
        let mut pending = interval(PENDING_EVERY);
        let mut bitcoin = interval(BITCOIN_EVERY);
        let mut said = None;
        loop {
            // Every new link hears where the node is (SY-1).
            let status = self.bft.status().encode();
            if said.as_ref() != Some(&status) {
                self.quic.node_mut().set_status(status.clone());
                said = Some(status);
            }
            let due = [self.bft.next_due(), self.pool.next_due()]
                .into_iter()
                .flatten()
                .min()
                .map_or(IDLE, |due| due.saturating_sub(now()));
            tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                carried = self.quic.next() => match carried {
                    Carried::Delivery(delivery) => tokio::task::block_in_place(|| self.deliver(delivery)),
                    Carried::Answered(answered) => self.answered(answered),
                },
                () = sleep_until(Instant::now() + due) => {}
                _ = pending.tick() => tokio::task::block_in_place(|| self.pool_pending()),
                _ = bitcoin.tick() => self.read_bitcoin(),
            }
            tokio::task::block_in_place(|| self.settle())?;
        }
    }

    /// Takes how an answer it sent alone ended: its upload is free again, for the chain or the pool, whether the peer
    /// has all of it or it was given up.
    fn answered(&mut self, answered: Answered) {
        if !answered.delivered {
            println!(
                "{}: answer to {:?} given up unacknowledged",
                self.name(),
                answered.link
            );
        }
        if self.answering.0 == Some(answered.ticket) {
            self.answering.0 = None;
            self.bft.uploading(Duration::ZERO);
        }
        if self.answering.1 == Some(answered.ticket) {
            self.answering.1 = None;
            self.pool.uploading(Duration::ZERO);
        }
    }

    /// Takes a message a peer sent: snapshot traffic to itself, transactions to the pool, the rest to the chain.
    fn deliver(&mut self, delivery: Delivery) {
        if delivery.channel == BULK
            && let Some(message) =
                snapshots::Message::decode(&delivery.message, self.params.version)
        {
            self.snapshot_traffic(delivery.link, message);
            return;
        }
        if self.fetching.is_some() {
            return;
        }
        let Some(message) = Message::<Flame>::decode(&delivery.message)
            .filter(|message| message.channel() == delivery.channel)
        else {
            return;
        };
        self.tick();
        let send = if matches!(
            message,
            Message::TxAnnouncement(_) | Message::TxRequest(_) | Message::Transactions(_)
        ) {
            self.pool.take(delivery.link, message)
        } else {
            self.bft.take(delivery.link, message)
        };
        self.send(send);
    }

    /// Answers requests for a snapshot with its offer, and asks for parts of one with them; takes offers and parts
    /// while it fetches one.
    fn snapshot_traffic(&mut self, link: LinkId, message: snapshots::Message) {
        match message {
            snapshots::Message::Request => self.offer(link),
            snapshots::Message::Ask(ask) => {
                let parts = self.served.answer(&ask, MAX_MESSAGE);
                self.quic.send_alone(
                    link,
                    BULK,
                    snapshots::Message::Parts(parts).encode(),
                    COMING_FOR,
                );
            }
            snapshots::Message::Offer(offer) => {
                let Some(fetching) = &mut self.fetching else {
                    return;
                };
                if fetching.taking.is_some() {
                    return;
                }
                if fetching
                    .waiting
                    .as_ref()
                    .is_none_or(|(_, waiting)| offer.height >= waiting.height)
                {
                    println!(
                        "{}: offered the snapshot at height {} by {link:?}",
                        self.name(),
                        offer.height
                    );
                    self.fetching.as_mut().expect("fetching").waiting = Some((link, offer));
                }
                self.take_snapshot();
            }
            snapshots::Message::Parts(parts) => self.take_parts(link, &parts),
            snapshots::Message::AskCoins(after) => {
                let coins = lock(&self.chain).coins_after(after.as_ref(), COINS_LIMIT);
                let coins = match coins {
                    Ok(Some(coins)) => coins,
                    Ok(None) => flamestore::Coins {
                        height: 0,
                        coins: Vec::new(),
                        txs: Vec::new(),
                        blocks: Vec::new(),
                        done: false,
                    },
                    Err(error) => {
                        eprintln!("{}: could not read its coins: {error}", self.name());
                        return;
                    }
                };
                self.quic.send_alone(
                    link,
                    BULK,
                    snapshots::Message::Coins(coins).encode(),
                    COMING_FOR,
                );
            }
            snapshots::Message::Coins(coins) => self.take_coins(link, coins),
        }
    }

    /// Takes `coins` from `link` if it asked it for them.
    fn take_coins(&mut self, link: LinkId, coins: flamestore::Coins) {
        let Some(sync) = &mut self.coin_sync else {
            return;
        };
        if sync.asked != Some(link) {
            return;
        }
        sync.asked = None;
        self.use_coins(link, coins);
    }

    /// Hands `coins` from `link` to its `flamestore`: asks for those after them, or starts over with another peer if it
    /// got none, or they were the last but its `flamestore` still lacks some, or they were refused. Coins above its tip
    /// wait for it.
    fn use_coins(&mut self, link: LinkId, coins: flamestore::Coins) {
        let name = self.name();
        if coins.coins.is_empty() && !coins.done {
            if let Some(sync) = &mut self.coin_sync {
                sync.tried.insert(link);
            }
            return;
        }
        let (taken, has_coins) = {
            let mut chain = lock(&self.chain);
            let taken = chain.take_coins(&coins);
            (taken, chain.has_coins())
        };
        let Some(sync) = &mut self.coin_sync else {
            return;
        };
        match taken {
            Ok(_) if has_coins => {
                println!("{name}: has every coin, the last from {link:?}");
                self.coin_sync = None;
            }
            Ok(flamestore::Taken::Ahead) => sync.ahead = Some((link, coins)),
            Ok(flamestore::Taken::Taken { last }) if !coins.done => {
                sync.after = last;
                self.ask_coins(link);
            }
            Ok(flamestore::Taken::Taken { .. }) => {
                sync.after = None;
                sync.tried.insert(link);
            }
            Err(error) => {
                eprintln!("{name}: refused coins from {link:?}: {error}");
                sync.tried.insert(link);
            }
        }
    }

    /// Asks `link` for the coins after those it has walked.
    fn ask_coins(&mut self, link: LinkId) {
        let Some(sync) = &mut self.coin_sync else {
            return;
        };
        sync.asked = Some(link);
        let ask = snapshots::Message::AskCoins(sync.after).encode();
        self.quic.node_mut().send_to(link, BULK, &ask);
    }

    /// Goes on walking a coin set: takes the coins that waited for its tip once it reaches them, and asks a peer it
    /// has not tried if it waits on none, or the one it asked is gone.
    fn sync_coins(&mut self, linked: &BTreeSet<LinkId>) {
        let tip = lock(&self.chain).tip().height;
        let Some(sync) = &mut self.coin_sync else {
            return;
        };
        if let Some((_, coins)) = &sync.ahead {
            if coins.height > tip {
                return;
            }
            let (link, coins) = sync.ahead.take().expect("waiting");
            self.use_coins(link, coins);
            return;
        }
        if sync.asked.is_some_and(|link| linked.contains(&link)) {
            return;
        }
        if linked.iter().all(|link| sync.tried.contains(link)) {
            sync.tried.clear();
        }
        let Some(&link) = linked.iter().find(|link| !sync.tried.contains(link)) else {
            return;
        };
        self.ask_coins(link);
    }

    /// Offers `link` its newest snapshot, if it has one to prove.
    fn offer(&mut self, link: LinkId) {
        let offer = {
            let mut chain = lock(&self.chain);
            let chain = std::cell::RefCell::new(&mut *chain);
            let sealed = |session, hash: &[u8; 32]| self.sealed(session, hash);
            self.served
                .offer(|height| header_at(&mut chain.borrow_mut(), height), sealed)
        };
        let Some(offer) = offer else {
            return;
        };
        println!(
            "{}: offers the snapshot at height {} to {link:?}",
            self.name(),
            offer.height
        );
        self.quic.send_alone(
            link,
            BULK,
            snapshots::Message::Offer(offer).encode(),
            COMING_FOR,
        );
    }

    /// Whether the block of `hash`, of session `session`, is sealed on its Bitcoin chain: some voting power at the
    /// session's height went to it in time. Never without Bitcoin.
    #[allow(clippy::unused_self)]
    fn sealed(&self, session: u64, hash: &[u8; 32]) -> bool {
        #[cfg(feature = "btc-embedded")]
        if let Some((_, seals)) = &self.bitcoin {
            return u32::try_from(session).is_ok_and(|height| seals.power(height, hash) > 0);
        }
        let _ = (session, hash);
        false
    }

    /// Takes the offer it waits on if it may trust it now: asks the peer that made it for the state in parts. An offer
    /// not sealed on its Bitcoin chain yet waits for more Bitcoin blocks; any other it refuses is dropped.
    fn take_snapshot(&mut self) {
        let Some((link, offer)) = self
            .fetching
            .as_mut()
            .and_then(|fetching| fetching.waiting.take())
        else {
            return;
        };
        let height = offer.height;
        let genesis = self.bft.host().genesis();
        let checked = offer.clone().check(self.params, genesis, |session, hash| {
            self.sealed(session, hash)
        });
        match checked {
            Ok(taking) => {
                println!(
                    "{}: takes the snapshot at height {height} from {link:?}",
                    self.name()
                );
                if let Some(fetching) = &mut self.fetching {
                    fetching.taking = Some((link, taking));
                }
                self.ask_parts();
            }
            Err(snapshots::Refused::Unsealed) => {
                if let Some(fetching) = &mut self.fetching {
                    fetching.waiting = Some((link, offer));
                }
            }
            Err(refused) => eprintln!(
                "{}: refused the snapshot at height {height}: {refused:?}",
                self.name()
            ),
        }
    }

    /// Asks the peer it takes a snapshot from for the parts it lacks.
    fn ask_parts(&mut self) {
        let Some((link, taking)) = self
            .fetching
            .as_ref()
            .and_then(|fetching| fetching.taking.as_ref())
        else {
            return;
        };
        let ask = snapshots::Message::Ask(taking.ask()).encode();
        let link = *link;
        self.quic.node_mut().send_to(link, BULK, &ask);
    }

    /// Takes `parts` from `link` if it takes a snapshot from it: once whole, installs it into `flamestore` and starts BFT
    /// from it; until then asks for more. Parts that fail their check, or none at all, end the taking: it goes back to
    /// offers.
    fn take_parts(&mut self, link: LinkId, parts: &snapshots::Parts) {
        let Some(fetching) = &mut self.fetching else {
            return;
        };
        let Some((from, taking)) = &mut fetching.taking else {
            return;
        };
        if *from != link {
            return;
        }
        let height = taking.height();
        if let Err(refused) = taking.take(parts) {
            fetching.taking = None;
            fetching.asked.clear();
            eprintln!(
                "{}: gave up the snapshot at height {height}: {refused:?}",
                self.name()
            );
            return;
        }
        if !taking.is_whole() {
            self.ask_parts();
            return;
        }
        let (_, taking) = fetching.taking.take().expect("taking");
        let installed = taking
            .finish()
            .map_err(|refused| io::Error::other(format!("{refused:?}")))
            .and_then(|fetched| self.install(fetched));
        match installed {
            Ok(()) => println!(
                "{}: started from the snapshot at height {height}",
                self.name()
            ),
            Err(error) => {
                if let Some(fetching) = &mut self.fetching {
                    fetching.asked.clear();
                }
                eprintln!(
                    "{}: could not start from the snapshot at height {height}: {error}",
                    self.name()
                );
            }
        }
    }

    /// Installs `fetched` into its `flamestore`, opened anew from it, and starts BFT from its root: it fetches no more.
    fn install(&mut self, fetched: snapshots::Fetched) -> io::Result<()> {
        let Some((genesis, cfg)) = &self.store else {
            return Err(io::Error::other("no data directory to install into"));
        };
        snapshots::save_lower(&cfg.data_dir, &fetched.lower)?;
        Node::install_snapshot(genesis, cfg, &fetched.header, &fetched.state)
            .map_err(io::Error::other)?;
        let opened = Node::open(genesis, cfg).map_err(io::Error::other)?;
        let finalized = opened.blockchain().clone();
        self.coin_sync = (!opened.has_coins()).then(CoinSync::default);
        *lock(&self.chain) = opened;
        self.served.seed(fetched.lower);
        let host = host(
            &self.chain,
            self.minter,
            &self.keys,
            self.bft.host().genesis(),
            self.params,
            finalized,
        );
        let epoch = self
            .history
            .get(self.bft.epoch().number)
            .unwrap_or_default();
        self.bft = Chain::from_root(
            Arc::clone(&self.history),
            epoch,
            self.local,
            host,
            fetched.root,
        );
        self.pruned = self.bft.held();
        self.unbuilt = None;
        self.fetching = None;
        Ok(())
    }

    /// Asks each peer it has not asked since it last read a Bitcoin block for its snapshot, while it fetches one.
    fn ask_snapshots(&mut self, linked: &BTreeSet<LinkId>) {
        let Some(fetching) = &mut self.fetching else {
            return;
        };
        for &link in linked {
            if fetching.asked.insert(link) {
                self.quic
                    .node_mut()
                    .send_to(link, BULK, &snapshots::Message::Request.encode());
            }
        }
    }

    /// Pools the transactions submitted over RPC since it last looked.
    fn pool_pending(&mut self) {
        let fresh: Vec<Tx> = {
            let chain = lock(&self.chain);
            chain
                .pending_txids()
                .into_iter()
                .filter(|txid| !self.pooled.contains(&txid.0))
                .filter_map(|txid| {
                    let bytes = chain.pending_tx(&txid).ok()??;
                    Some(Tx {
                        id: txid.0,
                        bytes: bytes.into(),
                    })
                })
                .collect()
        };
        for tx in fresh {
            self.pooled.insert(tx.id);
            self.pool.make(tx);
        }
        let chain = lock(&self.chain);
        self.pooled
            .retain(|txid| matches!(chain.tx_status(&TxID(*txid)), Ok(TxStatus::Mempool)));
    }

    /// Takes the Bitcoin blocks connected since it last looked: their entries, their seal chains, and the epochs they
    /// begin.
    #[allow(clippy::unused_self)]
    fn read_bitcoin(&mut self) {
        #[cfg(feature = "btc-embedded")]
        if let Some((link, seals)) = &mut self.bitcoin {
            let entries = self.quic.node_mut().ranker_mut().entries_mut();
            let epochs: Vec<Arc<Epoch>> = link
                .read_blocks(entries, seals)
                .into_iter()
                .map(|(height, hash)| {
                    let group = crate::sessions::group(height);
                    let members = seals
                        .members(group)
                        .into_iter()
                        .map(|member| (member.key, member.power));
                    let epoch = crate::sessions::begin(&self.keys, group, hash, members);
                    self.anchors.insert(epoch.number, hash);
                    Arc::new(epoch)
                })
                .collect();
            let read = !epochs.is_empty();
            for epoch in epochs {
                self.history.insert(Arc::clone(&epoch));
                let send = self.bft.set_epoch(epoch);
                self.send(send);
            }
            // A Bitcoin block may seal a snapshot: it asks its peers anew, and looks at the offer it waits on again.
            // Taking one, it asks again for the parts it lacks, in case an answer was lost.
            // Walking a coin set, it asks again, in case an answer was lost.
            if read && let Some(sync) = &mut self.coin_sync {
                sync.asked = None;
            }
            if read && let Some(fetching) = &mut self.fetching {
                if fetching.taking.is_some() {
                    self.ask_parts();
                } else {
                    fetching.asked.clear();
                    self.take_snapshot();
                }
            }
        }
    }

    /// Ticks the chain and the pool.
    fn tick(&mut self) {
        let now = now();
        let send = self.bft.tick(now);
        self.send(send);
        let send = self.pool.tick(now);
        self.send(send);
    }

    /// Does what is due: ticks, tells the chain its peers, mints if it leads, takes out of the pool what its tip's
    /// chain carries, and hands `flamestore` the blocks finalized.
    fn settle(&mut self) -> Result<(), NodeError> {
        let linked: BTreeSet<LinkId> = self.quic.node().linked().collect();
        self.links.store(linked.len(), Ordering::Relaxed);
        if self.fetching.is_some() {
            let gone = self
                .fetching
                .as_ref()
                .and_then(|fetching| fetching.taking.as_ref())
                .filter(|(link, _)| !linked.contains(link))
                .map(|(link, taking)| (*link, taking.height()));
            if let Some((link, height)) = gone {
                println!(
                    "{}: gave up the snapshot at height {height}: {link:?} is gone",
                    self.name()
                );
                let fetching = self.fetching.as_mut().expect("fetching");
                fetching.taking = None;
                fetching.asked.clear();
            }
            if self
                .fetching
                .as_ref()
                .is_some_and(|fetching| fetching.taking.is_none())
            {
                self.ask_snapshots(&linked);
            }
            return Ok(());
        }
        self.tick();
        self.bft.set_peers(linked.iter().copied());
        let send = self.bft.forget_gone(|link| linked.contains(link));
        self.send(send);
        let send = self.pool.forget_gone(|link| linked.contains(link));
        self.send(send);
        self.sync_coins(&linked);
        self.mint();
        self.prune();
        for (link, fault) in self.bft.take_faults() {
            if fault == Fault::Unproven {
                self.quic.node_mut().disconnect(link);
            }
        }
        self.bft.take_firsts();
        self.pool.take_firsts();
        for handover in self.bft.take_handovers() {
            println!(
                "{}: session {} ended at height {} ({:?})",
                self.name(),
                handover.epoch,
                handover.at.height,
                handover.how
            );
        }
        self.connect_final()
    }

    /// A short name for what it prints: the start of its minter key.
    fn name(&self) -> String {
        hex(&self.bft.host().key()[..3])
    }

    /// Proposes a block on its tip if it leads the round it is in: built of the pool's oldest transactions, on its
    /// tip's state, anchored to the Bitcoin block of its session.
    fn mint(&mut self) {
        if !self.bft.leads_next() {
            return;
        }
        let Ok(draft) = self.bft.draft() else {
            return;
        };
        let position = (draft.id.epoch, draft.id.round);
        let built = self.anchors.get(&draft.id.epoch).and_then(|&core| {
            let slot = Slot {
                session: draft.id.epoch,
                round: draft.id.round,
                minter: u32::try_from(draft.id.minter).ok()?,
                last: draft.last,
            };
            let txs = self.pool.build(ROOM);
            self.bft
                .host()
                .build(&draft.parent.hash, core, slot, draft.time, &txs)
        });
        let Some(body) = built else {
            if self.unbuilt != Some(position) {
                eprintln!(
                    "{}: cannot build a block in session {} round {} on {}",
                    self.name(),
                    position.0,
                    position.1,
                    hex(&draft.parent.hash)
                );
                self.unbuilt = Some(position);
            }
            return;
        };
        match self.bft.mint(body.clone()) {
            Ok(send) => {
                if let Some(Out::Own(Message::Proposal(header, _))) = send.first() {
                    debug_assert_eq!(header.id.hash, body.header.id().into_bytes());
                    self.bft.host_mut().validate(header, &body);
                    println!(
                        "{}: minted {} at height {} in session {} round {}{}",
                        self.name(),
                        hex(&header.id.hash),
                        header.id.height,
                        header.id.epoch,
                        header.id.round,
                        if header.last {
                            ", the session's last"
                        } else {
                            ""
                        }
                    );
                }
                self.send(send);
            }
            Err(Refusal::Unheld { .. } | Refusal::Voted { .. }) => {}
            Err(refusal) => eprintln!("{}: no block minted: {refusal:?}", self.name()),
        }
    }

    /// Takes out of the pool the transactions of the blocks its tip's chain gained.
    fn prune(&mut self) {
        let held = self.bft.held();
        if held.height > self.pruned.height {
            for block in self.bft.down(held, self.pruned.height) {
                if let Some(txs) = self.bft.host().txs(&block.hash) {
                    let txs: Vec<Tx> = txs
                        .iter()
                        .map(|&id| Tx {
                            id,
                            bytes: Arc::from(&[][..]),
                        })
                        .collect();
                    self.pool.included(&txs);
                }
            }
        }
        self.pruned = held;
    }

    /// Hands `flamestore` the blocks finalized above its tip, lowest first.
    fn connect_final(&mut self) -> Result<(), NodeError> {
        let finalized = self.bft.finalized();
        let height = lock(&self.chain).tip().height;
        if finalized.height <= height {
            return Ok(());
        }
        for id in self.bft.down(finalized, height).into_iter().rev() {
            let Some(bytes) = self.bft.host().block(&id.hash) else {
                return Ok(());
            };
            let Ok(block) = Block::from_bytes_bounded(&bytes, self.params) else {
                return Ok(());
            };
            let accepted = lock(&self.chain).accept_block(&block);
            match accepted {
                Ok(_) => self.keep_snapshot(&block.header),
                Err(
                    error @ (NodeError::Archive { .. }
                    | NodeError::Io(_)
                    | NodeError::Db(_)
                    | NodeError::Database(_)),
                ) => {
                    return Err(error);
                }
                Err(error) => {
                    eprintln!(
                        "{}: flamed refused final block {}: {error}",
                        self.name(),
                        hex(&id.hash)
                    );
                    return Ok(());
                }
            }
        }
        self.bft.host_mut().finalized(&finalized.hash);
        Ok(())
    }

    /// Keeps the snapshot of the block of `header` if it is due, `flamestore` having just taken the block.
    fn keep_snapshot(&mut self, header: &BlockHeader) {
        if !self.served.due(header.height) {
            return;
        }
        let mut chain = lock(&self.chain);
        let Ok(state) = chain.blockchain().state_parts() else {
            eprintln!(
                "{}: no snapshot at height {}: its state does not encode",
                self.name(),
                header.height
            );
            return;
        };
        let chain = std::cell::RefCell::new(&mut *chain);
        // Out of `self` while it keeps, so that whether a block is sealed can be asked of `self`.
        let mut served = std::mem::replace(&mut self.served, Served::new(1));
        let kept = served.keep(
            header.clone(),
            Arc::new(state),
            |height| header_at(&mut chain.borrow_mut(), height),
            |session, hash: &[u8; 32]| self.sealed(session, hash),
        );
        self.served = served;
        if kept {
            println!("{}: snapshot kept at height {}", self.name(), header.height);
        } else {
            eprintln!(
                "{}: no snapshot at height {}: headers below it missing",
                self.name(),
                header.height
            );
        }
    }

    /// Sends what the chain or the pool asks for.
    /// The answers that take its upload, blocks served and transactions, go alone ([`Quic::send_alone`]), each
    /// given up once its asker would have stopped waiting: [`COMING_FOR`] for blocks, the pool's [`mempool::REASK`]
    /// for transactions. The upload is free once each ends ([`Self::answered`]), or at once if it could not go.
    fn send(&mut self, send: Vec<Out<LinkId, Flame>>) {
        for out in send {
            match out {
                Out::Own(message) => {
                    self.quic
                        .node_mut()
                        .relay(message.channel(), &message.encode(), None);
                }
                Out::PassOn { message, from } => {
                    self.quic
                        .node_mut()
                        .relay(message.channel(), &message.encode(), Some(from));
                }
                Out::To(link, message) => {
                    let within = match &message {
                        Message::Blocks(blocks) if !blocks.is_empty() => Some(COMING_FOR),
                        Message::Transactions(_) => Some(mempool::REASK),
                        _ => None,
                    };
                    let Some(within) = within else {
                        self.quic
                            .node_mut()
                            .send_to(link, message.channel(), &message.encode());
                        continue;
                    };
                    let blocks = matches!(message, Message::Blocks(_));
                    let ticket =
                        self.quic
                            .send_alone(link, message.channel(), message.encode(), within);
                    match (blocks, ticket) {
                        (true, Some(_)) => self.answering.0 = ticket,
                        (false, Some(_)) => self.answering.1 = ticket,
                        (true, None) => self.bft.uploading(Duration::ZERO),
                        (false, None) => self.pool.uploading(Duration::ZERO),
                    }
                }
            }
        }
    }
}

/// What admits a transaction a peer brought into `chain`'s mempool.
fn admit(chain: &SharedNode) -> crate::flame::Admit {
    let chain = Arc::clone(chain);
    Box::new(move |bytes| lock(&chain).submit(bytes).ok().map(|txid| txid.0))
}

/// The host of minter secret `minter` over `chain`, whose `flamestore` holds `finalized`.
fn host(
    chain: &SharedNode,
    minter: [u8; 56],
    keys: &Arc<Keys>,
    network_id: [u8; 32],
    params: ChainParams,
    finalized: flamechain::Blockchain,
) -> Host {
    let connected = {
        let chain = Arc::clone(chain);
        Box::new(move |hash: &[u8; 32]| {
            lock(&chain)
                .height_of(&BlockHash::new(*hash))
                .is_ok_and(|height| height.is_some())
        })
    };
    Host::new(
        Signer::new(minter, Arc::clone(keys)),
        network_id,
        params,
        finalized,
        admit(chain),
        connected,
    )
}

fn lock(chain: &SharedNode) -> MutexGuard<'_, Node> {
    chain
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The header of the block `chain` holds at `height`, if any.
fn header_at(chain: &mut Node, height: u64) -> Option<BlockHeader> {
    let hash = BlockHash::new(chain.block_summary(height).ok()?.id.0);
    Block::header_of(&chain.block_bytes(&hash).ok()??).ok()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
