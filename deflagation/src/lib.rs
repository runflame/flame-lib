//! Sans-io network node.
//!
//! The node does no I/O of its own: it takes inputs and returns outputs, and the caller carries them. It follows
//! flame-spec `network/spec.md` in part:
//!
//! - Links carry messages on numbered channels (NW-1). The node numbers its links; the caller reports a link the
//!   node asked to open, or one a peer opened, and closes it if it fails.
//! - The node keeps no clock (NW-2): the caller ticks it with the current time, as a [`Duration`] since an origin
//!   the caller picks and that never goes back.
//! - A node and its peers are known by their link keys (NW-4), and it keeps one link per peer link key (NW-5). The
//!   handshake on channel 0 has the payloads of NW-5, carried by a [`Handshake`] the caller supplies, which knows
//!   the node's own link key and learns the peer's: Noise IK on a real network. To dial a node it takes its address
//!   and its link key, a [`Contact`]. A transport that shakes hands itself, as QUIC does, runs that handshake in
//!   place of the node and tells it the outcome, and then seals in place of it too (see
//!   [`Node::shake_in_transport`]).
//! - After the handshake the node seals and opens for the transport (NW-6) with the [`Cipher`] the handshake left:
//!   see [`Node::seal`] and [`Node::open`]. Messages still come and go whole and in the clear; cutting and sealing
//!   them is the transport's.
//! - A node is open, burdened or closed (NW-8). A closed node drops its lightest peer for a heavier caller, and turns
//!   other callers away, the one that leaves getting a referral (AD-6) unless [`Config::refers`] is off. A
//!   [`Weight`] comes from the [`Ranker`], as published ones (NW-7) need the chain. A burdened node takes a caller
//!   only if it is heavier than its lightest peer, the room above the burden being for better peers and its own
//!   dials, and drops none for it. Links to the peers it calls known,
//!   those the operator gave (AD-4), count toward neither the target nor the limit, and are never dropped. A node
//!   that is not open drops its lowest-ranked peer, the lightest by its ranker, now and then (see
//!   [`Config::drop_every`]), with a referral; an open node drops none. A referral is a region answer the node did
//!   not ask for; the node dials the nodes it names one by one, in order, until one keeps the link.
//! - Nodes exchange records and keep a region (AD-5) on channel 2.
//! - Ties are broken at random: among records as near as each other, in a referral, a punch and the region's cut, and
//!   among peers as light as each other, for dropping. A node that ground its link key to sort first or last gains
//!   nothing. The one exception is NW-5, as both ends must keep the same link without a word.
//! - The node remembers the contacts it is given or referred to. While it has fewer links than its target (AD-4) it
//!   dials open nodes of its region at random, then the contacts it knows and those its [`Ranker`] vouches for at
//!   random. At or above its target, closed too, it dials on now and then (see [`Config::dial_every`]), one
//!   node its ranker picks among the open nodes of its region and its table; closed, it first drops its lightest
//!   peer, however light the new one. It forgets a contact when it loses its
//!   last link to it after dialing it. It tells its ranker when a peer comes and goes.
//! - A node that closes a link it has shaken hands on, for whatever reason, sends a goodbye last, after a referral if
//!   any; one that gets a goodbye closes the link at once (NW-10). The caller closes a link with
//!   [`Node::disconnect`].
//! - The caller gives the node its status (SY-1) with [`Node::set_status`], and the node sends it on every new link;
//!   to the peers it has, the caller sends what they should hear.
//! - Messages on the other channels go to the caller, which judges them, as the relay rules (RV-2, RL-1) need the
//!   chain; [`Node::relay`] sends them on to all other peers.
//! - Punching (PN-1 … PN-3) on channel 2. A node that accepts no links sends its peers its record with no address,
//!   which they pass on to nobody. A node that refers a caller refers it, besides the others, to up to
//!   [`REFER_COUNT`] of its peers that accept no links, whatever their state, if both links can be punched: those it
//!   dialed, and those the caller reported with [`Node::accept_from`]. It punches both through to each other, with
//!   the addresses it sees them at. The caller follows the punched nodes as a referral. The other node dials if it
//!   would take the caller, and else only opens the way with an [`Output::Knock`], to turn the caller away in turn.
//! - The caller gives the node its randomness, a [`NodeRng`].

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod region;
mod wire;

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Debug;
use core::iter;
use core::mem;
use core::net::{SocketAddr, SocketAddrV4, SocketAddrV6};
use core::time::Duration;

pub use rand_core;
use region::Region;
pub use wire::State;
use wire::{
    ADDRESSES_LEN, Record, decode_address, decode_addresses, decode_records, encode_address,
    encode_addresses, encode_records,
};

/// The randomness a node takes: only a [`rand_core::CryptoRng`], or with the feature `insecure-rng`, for tests and
/// simulations, any [`rand_core::Rng`].
#[cfg(feature = "insecure-rng")]
pub trait NodeRng: rand_core::Rng {}
#[cfg(feature = "insecure-rng")]
impl<R: rand_core::Rng> NodeRng for R {}

/// The randomness a node takes: only a [`rand_core::CryptoRng`], or with the feature `insecure-rng`, for tests and
/// simulations, any [`rand_core::Rng`].
#[cfg(not(feature = "insecure-rng"))]
pub trait NodeRng: rand_core::CryptoRng {}
#[cfg(not(feature = "insecure-rng"))]
impl<R: rand_core::CryptoRng> NodeRng for R {}

/// The network version this node speaks.
pub const VERSION: u16 = 1;
/// By default a node is burdened with more than this share of its limit of links, in percent (NW-8).
pub const BURDEN_SHARE: usize = 80;
/// Records older than this are forgotten (AD-5).
pub const REGION_AGE: Duration = Duration::from_secs(60);
/// A node's region, which it passes on and refers callers to, is at most this many records (AD-5). It may hold more
/// between trims.
pub const REGION_SIZE: usize = 256;
/// A referral names at most this many nodes (AD-6).
pub const REFER_COUNT: usize = 4;
/// A referral is followed until it has brought no node for this long (AD-6).
pub const REFER_AGE: Duration = Duration::from_secs(30);

/// How often a node trims what it holds to its region.
const TRIM_EVERY: Duration = Duration::from_secs(1);
/// By default a node that is not open drops a closed or burdened peer about this often (NW-8); not in the spec.
pub const DROP_EVERY: Duration = Duration::from_secs(10);
/// By default a node at or above its target dials one more node about this often (AD-4); not in the spec.
pub const DIAL_EVERY: Duration = Duration::from_secs(30);
/// How long a node dialing another at its IPv6 address waits for the handshake before it dials the IPv4 one too
/// (NW-5), as RFC 8305 has it.
pub const FALLBACK_DELAY: Duration = Duration::from_millis(250);
/// A node that has sent nothing on a link for this long pings (NW-9).
pub const KEEPALIVE: Duration = Duration::from_secs(3);
/// A link on which nothing has arrived for this long is closed (NW-9).
pub const LINK_TIMEOUT: Duration = Duration::from_secs(10);

/// The channel of the handshake.
const HANDSHAKE: u8 = 0;
/// The channel of news: Bitcoin headers, entries, beacons, status, announcements and pings.
const NEWS: u8 = 1;
/// The channel of region requests and answers.
const REGION: u8 = 2;
/// The type of a region request.
const REGION_REQUEST: u8 = 3;
/// The type of a region answer.
const REGION_ANSWER: u8 = 4;
/// The type of a punch: a node to dial, as it dials us (PN-2).
const PUNCH: u8 = 18;
/// The type of a ping, which keeps a link alive (NW-9).
const PING: u8 = 17;
/// The type of a goodbye, the last message on a link the sender closes (NW-10).
const GOODBYE: u8 = 19;

/// A link, numbered by the node.
pub type LinkId = u64;

/// A node's link key (NW-4): an X25519 public key.
pub type LinkKey = [u8; 32];

/// Where a node accepts links: at an IPv4 address, an IPv6 one, both, or neither, if it accepts none (PN-1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Addresses {
    /// Its IPv4 address.
    pub v4: Option<SocketAddrV4>,
    /// Its IPv6 address.
    pub v6: Option<SocketAddrV6>,
}

impl Addresses {
    /// None: a node that accepts no links.
    pub const NONE: Self = Self { v4: None, v6: None };

    /// Whether there is none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.v4.is_none() && self.v6.is_none()
    }

    /// The addresses in the order a node dials them: IPv6 first.
    pub fn iter(&self) -> impl Iterator<Item = SocketAddr> + use<> {
        let (v4, v6) = (self.v4, self.v6);
        v6.map(SocketAddr::V6)
            .into_iter()
            .chain(v4.map(SocketAddr::V4))
    }

    /// Whether `address` is one of them.
    #[must_use]
    pub fn contains(&self, address: SocketAddr) -> bool {
        let address = Self::from(address);
        (address.v4.is_some() && address.v4 == self.v4)
            || (address.v6.is_some() && address.v6 == self.v6)
    }
}

/// One address; an IPv4 address mapped into IPv6 counts as IPv4.
impl From<SocketAddr> for Addresses {
    fn from(address: SocketAddr) -> Self {
        match address {
            SocketAddr::V4(v4) => Self {
                v4: Some(v4),
                v6: None,
            },
            SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
                Some(ip) => Self {
                    v4: Some(SocketAddrV4::new(ip, v6.port())),
                    v6: None,
                },
                None => Self {
                    v4: None,
                    v6: Some(v6),
                },
            },
        }
    }
}

/// One address, or none.
impl From<Option<SocketAddr>> for Addresses {
    fn from(address: Option<SocketAddr>) -> Self {
        address.map_or(Self::NONE, Self::from)
    }
}

/// What it takes to dial a node: where it accepts links, and its link key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Contact {
    /// Where it accepts links.
    pub addresses: Addresses,
    /// Its link key.
    pub key: LinkKey,
}

/// The handshake of NW-5, which the caller supplies: `Noise_IK_25519_ChaChaPoly_SHA256` on a real network. It holds
/// the node's own link key, and carries the payloads the node hands it; a message it cannot read closes the link.
pub trait Handshake {
    /// What the initiator keeps between its message and the answer.
    type Initiating: Debug;
    /// What the responder keeps between the initiator's message and its answer.
    type Responding;
    /// The keys a finished handshake leaves for the link.
    type Cipher: Cipher + Debug;

    /// The node's own link key.
    fn key(&self) -> LinkKey;

    /// The initiator's message to the node whose link key is `responder`, carrying `payload`.
    fn initiate(&mut self, responder: &LinkKey, payload: &[u8]) -> (Self::Initiating, Vec<u8>);

    /// The link's keys and the payload of the responder's answer; `None` if it cannot be read.
    fn finish(
        &mut self,
        initiating: Self::Initiating,
        answer: &[u8],
    ) -> Option<(Self::Cipher, Vec<u8>)>;

    /// The initiator's link key and payload; `None` if the message cannot be read, which it cannot if it was meant
    /// for another link key.
    fn receive(&mut self, message: &[u8]) -> Option<(Self::Responding, LinkKey, Vec<u8>)>;

    /// The link's keys and the responder's answer, carrying `payload`.
    fn respond(&mut self, responding: Self::Responding, payload: &[u8]) -> (Self::Cipher, Vec<u8>);
}

/// The keys of one link, both directions: Noise transport encryption with an explicit nonce on a real network. The
/// node guards the nonces (NW-6); the cipher only uses them.
pub trait Cipher {
    /// How many bytes sealing adds: 16 for `ChaChaPoly`.
    const OVERHEAD: usize;

    /// `plaintext` sealed with `nonce`, for the peer.
    fn encrypt(&mut self, nonce: u64, plaintext: &[u8]) -> Vec<u8>;

    /// What the peer sealed with `nonce`; `None` if it does not open.
    fn decrypt(&mut self, nonce: u64, sealed: &[u8]) -> Option<Vec<u8>>;
}

/// A sealed unit is at most this many bytes, as a Noise transport message (NW-6).
pub const MAX_SEALED: usize = 65535;

/// Why the node did not seal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealError {
    /// The link is unknown, or its handshake is not done.
    NoSession,
    /// The count is not above the last one sealed with in its lane.
    Reused,
    /// The count is not below [`COUNTS`]: the lane has no count left.
    CountTooLarge,
    /// Sealed, it would be longer than [`MAX_SEALED`].
    TooLong,
}

/// What the node asks its caller to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Open this link to this address, to the node with this link key; if it cannot be opened, report it closed.
    Open {
        /// The link.
        link: LinkId,
        /// The address to open it to.
        address: SocketAddr,
        /// The link key of the node dialed: what a transport that shakes hands itself needs (see
        /// [`Node::shake_in_transport`]).
        key: LinkKey,
    },
    /// Send a message on a link and channel.
    Send {
        /// The link.
        link: LinkId,
        /// The channel.
        channel: u8,
        /// The message.
        message: Vec<u8>,
    },
    /// Send one packet to this address, from where the node sends its links, that nothing answers: it opens the
    /// node's NAT, if it sits behind one, to a dial from there (PN-3).
    Knock(SocketAddr),
    /// Close a link; the node has forgotten it already.
    Close(LinkId),
    /// A message came on a link that has shaken hands, on a channel the node does not keep itself: the caller's to
    /// judge, and to pass on with [`Node::relay`] if it should.
    Deliver {
        /// The link.
        link: LinkId,
        /// The channel.
        channel: u8,
        /// The message.
        message: Vec<u8>,
    },
}

/// What a node sees of its peers, told to its [`Ranker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// A link to this peer is up, and none was before.
    Up(LinkKey),
    /// The last link to this peer that was up has closed.
    Down(LinkKey),
    /// The transport sent `bytes` to this peer, a message that waited `waited` for it to take it all.
    Sent {
        /// The peer.
        peer: LinkKey,
        /// The length of the message.
        bytes: usize,
        /// How long it waited for the transport to take it.
        waited: Duration,
    },
}

/// Guides a node with what it cannot know by itself, supplied by the caller: whom to dial beyond its region, whom to
/// dial on above its target, and how much each peer is worth, which ranks peers for dropping (NW-8). The node tells
/// it what it sees of its peers.
pub trait Ranker {
    /// The contacts it vouches for: the table (AD-2). Below its target the node dials them, with the contacts it
    /// knows, when its region has no open node to dial.
    fn contacts(&self) -> Vec<Contact>;
    /// Takes what the node saw.
    fn observe(&mut self, seen: Seen);
    /// The weight of the node with link key `key`; the node drops the lowest first.
    fn weight(&self, key: &LinkKey) -> Weight;
    /// Whom to dial at or above the target (AD-4), if anyone: one of the open nodes of the region the node has no
    /// link to, or one of the table, given `draw` to choose at random. By default [`pick_at_random`].
    fn pick_dial(&mut self, region: &[Contact], table: &[Contact], draw: u64) -> Option<Contact> {
        pick_at_random(region, table, draw)
    }
}

/// An open node of `region` at random by `draw`, or failing one a contact of `table`.
#[must_use]
pub fn pick_at_random(region: &[Contact], table: &[Contact], draw: u64) -> Option<Contact> {
    let from = if region.is_empty() { table } else { region };
    let count = u64::try_from(from.len()).ok()?;
    let pick = draw.checked_rem(count)?;
    from.get(usize::try_from(pick).ok()?).copied()
}

/// What a node's [`Ranker`] says a peer is worth to it. How it weighs one kind against another is the node's own
/// choice: holding on to the neighborhood it has, or linking across to keep the network whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    /// The operator gave the node this peer (AD-4): links to it do not count toward the node's target and limit.
    Known,
    /// What the node itself measured the peer to be worth.
    Measured(u64),
    /// The Minting Power of the peer's validator at the node's tip (NW-7); 0 if it is anonymous.
    Published(u64),
}

impl Weight {
    /// The weight to compare peers by, if it is not a [`Weight::Known`] one: for now a measured and a published
    /// weight count alike.
    #[must_use]
    pub const fn value(self) -> Option<u64> {
        match self {
            Self::Known => None,
            Self::Measured(weight) | Self::Published(weight) => Some(weight),
        }
    }
}

/// A network node.
#[derive(Debug)]
pub struct Node<R, H: Handshake, K> {
    /// Where the node accepts links, if it does.
    addresses: Addresses,
    config: Config,
    handshake: H,
    ranker: K,
    /// Its state, as its peers last heard it.
    state: State,
    /// The contacts it knows, in the order it learned them.
    known: Vec<Contact>,
    /// The contacts that turned it away, never accepting its link or saying goodbye, oldest first, with the time: it
    /// dials them again as soon as any node accepts it.
    turned_away: Vec<(Contact, Duration)>,
    /// The peers it disconnected, with the time: for [`REGION_AGE`] it neither dials them nor keeps their links.
    rejected: Vec<(LinkKey, Duration)>,
    region: Region,
    /// When it last asked its peers for their regions.
    asked_at: Option<Duration>,
    /// When it last trimmed its region to [`REGION_SIZE`].
    trimmed_at: Option<Duration>,
    /// The referrals it follows (AD-6).
    referrals: Vec<Referral>,
    /// When it drops a peer next, while it is not open (NW-8).
    drop_due: Option<Duration>,
    /// When it dials on next, while it is at or above its target and below its limit (AD-4).
    dial_due: Option<Duration>,
    links: BTreeMap<LinkId, Link<H::Initiating, H::Cipher>>,
    next_link: LinkId,
    outputs: VecDeque<Output>,
    /// The time of the latest tick.
    now: Option<Duration>,
    rng: R,
    /// Whether the transport shakes hands itself (see [`Node::shake_in_transport`]).
    transport_shakes: bool,
    /// What it sends first on every new link, on channel 1: the status of SY-1, given by the caller.
    status: Option<Vec<u8>>,
}

#[derive(Debug)]
struct Link<I, C> {
    /// The address it dialed, if the node opened it.
    dialed: Option<SocketAddr>,
    /// Where the node it dialed accepts links, if the node opened it.
    contact: Addresses,
    /// When to dial the node's other address too, if it has one and this link is still shaking hands (NW-5).
    fallback_at: Option<Duration>,
    /// The peer's link key: the one dialed, or the one the handshake brought.
    peer: Option<LinkKey>,
    /// How far it has come.
    stage: Stage,
    /// Whether the node has asked the peer for its region and not had the answer.
    asked: bool,
    /// What the handshake keeps until the answer, if the node opened it.
    initiating: Option<I>,
    /// The keys the handshake left, once it is done.
    cipher: Option<C>,
    /// The last count sealed with in each lane.
    sealed: BTreeMap<u16, u64>,
    /// Where the peer's link comes from, if it can be punched: the address dialed, or the one the caller reported.
    from: Option<SocketAddr>,
    /// When the node last sent on it.
    sent_at: Duration,
    /// When something last arrived on it.
    heard_at: Duration,
}

/// How far a link has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    /// The handshake is under way.
    Handshake,
    /// The handshake is done.
    Up,
    /// The peer has sent its own record, which it does when it keeps the link.
    Accepted,
}

/// A referral the node follows (AD-6): it dials the nodes one by one until one keeps the link.
#[derive(Debug)]
struct Referral {
    /// The nodes it has yet to dial, in the order given.
    rest: VecDeque<Contact>,
    /// The link to the node it dials now.
    dialing: Option<LinkId>,
    /// The link it came on.
    came_on: LinkId,
    /// When it last brought nodes.
    at: Duration,
}

/// How a node behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// It dials while it has fewer links than this (AD-4).
    pub links_target: usize,
    /// How many links it holds at most (NW-8).
    pub max_links: usize,
    /// With more links than this it is burdened (NW-8).
    pub burdened_above: usize,
    /// While it is not open, it drops its lowest-ranked peer after a delay drawn anew each time between half and one
    /// and a half of this, so that nodes do not drop in step (NW-8).
    pub drop_every: Duration,
    /// At or above its target, closed too, it dials one node its ranker picks after a delay drawn the same way
    /// (AD-4).
    pub dial_every: Duration,
    /// Whether it sends a referral when it closes a link by NW-8 (AD-6).
    pub refers: bool,
}

impl Config {
    /// A node that dials up to `links_target` links and holds at most `max_links`, burdened with more than
    /// [`BURDEN_SHARE`] of those, dropping about every [`DROP_EVERY`], dialing on about every [`DIAL_EVERY`], and
    /// referring.
    #[must_use]
    pub const fn new(links_target: usize, max_links: usize) -> Self {
        Self {
            links_target,
            max_links,
            burdened_above: max_links * BURDEN_SHARE / 100,
            drop_every: DROP_EVERY,
            dial_every: DIAL_EVERY,
            refers: true,
        }
    }
}

impl<R: NodeRng, H: Handshake, K: Ranker> Node<R, H, K> {
    /// A node that accepts links at `address`, if any, behaves as `config` says, shakes hands with `handshake`, is
    /// guided by `ranker`, and draws on `rng`.
    #[must_use]
    pub fn new(addresses: Addresses, config: Config, handshake: H, ranker: K, rng: R) -> Self {
        let mut node = Self {
            addresses,
            config,
            handshake,
            ranker,
            state: State::Open,
            known: Vec::new(),
            turned_away: Vec::new(),
            rejected: Vec::new(),
            region: Region::default(),
            asked_at: None,
            trimmed_at: None,
            referrals: Vec::new(),
            drop_due: None,
            dial_due: None,
            links: BTreeMap::new(),
            next_link: 0,
            outputs: VecDeque::new(),
            now: None,
            rng,
            transport_shakes: false,
            status: None,
        };
        node.state = node.load();
        node
    }

    /// Takes the current time.
    pub fn tick(&mut self, now: Duration) {
        self.now = Some(now);
        self.keep_alive(now);
        self.fall_back(now);
        self.forget_referrals();
        self.region.expire(now);
        self.rejected.retain(|&(_, at)| now < at + REGION_AGE);
        if self.trimmed_at.is_none_or(|at| now >= at + TRIM_EVERY) {
            self.trim(now);
        }
        if self.state != State::Open && self.asked_at.is_none_or(|at| now >= at + REGION_AGE / 2) {
            self.ask();
        }
        if self.state == State::Open {
            self.drop_due = None;
        } else if self.drop_due.is_some_and(|due| now >= due) {
            self.drop_peer();
            self.drop_due = Some(now + self.delay(self.config.drop_every));
        } else if self.drop_due.is_none() {
            self.drop_due = Some(now + self.delay(self.config.drop_every));
        }
        let links = self.counted();
        if links < self.config.links_target.min(self.config.max_links) {
            self.dial_due = None;
        } else if self.dial_due.is_some_and(|due| now >= due) {
            self.dial_on();
            self.dial_due = Some(now + self.delay(self.config.dial_every));
        } else if self.dial_due.is_none() {
            self.dial_due = Some(now + self.delay(self.config.dial_every));
        }
        if self.links.is_empty() && self.candidates().is_empty() && !self.turned_away.is_empty() {
            let (contact, _) = self.turned_away.remove(0);
            self.remember(contact);
        }
        self.settle();
    }

    /// When the node next needs a tick: ticked before then, it does nothing its next input would not do anyway. It is
    /// the time of the latest tick when that tick, or an input since, left something to do at once (a delay to draw as
    /// its state changed, peers to ask for their regions, a contact that turned it away to try again); ticks at that
    /// time do it, and set this later. A tick can leave more to do at once, as what it dials changes the node's state.
    /// Before the first tick it is zero.
    #[must_use]
    pub fn next_due(&self) -> Duration {
        let Some(now) = self.now else {
            return Duration::ZERO;
        };
        let open = self.state == State::Open;
        let links = self.counted();
        let dials_on = links >= self.config.links_target.min(self.config.max_links);
        let up = self.links.values().any(|link| link.stage >= Stage::Up);
        let at_once = (open == self.drop_due.is_some())
            || (dials_on == self.dial_due.is_none())
            || (self.links.is_empty()
                && self.candidates().is_empty()
                && !self.turned_away.is_empty())
            || (!open && up && self.asked_at.is_none());
        if at_once {
            return now;
        }
        [
            self.trimmed_at.map(|at| at + TRIM_EVERY),
            self.asked_at
                .filter(|_| !open && up)
                .map(|at| at + REGION_AGE / 2),
            self.drop_due,
            self.dial_due,
            self.region.expires(),
            self.rejected.iter().map(|&(_, at)| at + REGION_AGE).min(),
            self.liveness_due(),
            self.links
                .values()
                .filter_map(|link| link.fallback_at)
                .min(),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(now)
    }

    /// The time of the latest tick, if there was one.
    #[must_use]
    pub fn now(&self) -> Option<Duration> {
        self.now
    }

    /// The node's own link key.
    #[must_use]
    pub fn key(&self) -> LinkKey {
        self.handshake.key()
    }

    /// Its handshake, which holds its link key: for a transport that shakes hands itself (see
    /// [`Node::shake_in_transport`]).
    #[must_use]
    pub const fn handshake(&self) -> &H {
        &self.handshake
    }

    /// Its ranker.
    #[must_use]
    pub const fn ranker(&self) -> &K {
        &self.ranker
    }

    /// Its ranker, to feed it.
    pub const fn ranker_mut(&mut self) -> &mut K {
        &mut self.ranker
    }

    /// How loaded it is by its links (NW-8), as it last told its peers.
    #[must_use]
    pub const fn state(&self) -> State {
        self.state
    }

    /// The contacts the node knows, in the order it learned them.
    #[must_use]
    pub fn addresses(&self) -> &[Contact] {
        &self.known
    }

    /// Remembers a contact, unless it is the node's own or known already, and dials if there is room. A contact that
    /// turned the node away, or that it disconnected, is tried again.
    pub fn add_address(&mut self, contact: Contact) {
        self.turned_away
            .retain(|(turned, _)| turned.key != contact.key);
        self.rejected
            .retain(|&(rejected, _)| rejected != contact.key);
        self.remember(contact);
        self.settle();
    }

    /// Dials a node now, as a link like any other, at its caller's word: the layer above knows things the network
    /// does not, such as that a validator went unheard (RV-3). Closed, it drops its lowest-ranked peer first, as for
    /// its own dials (AD-4). It dials neither itself nor a node it has a link to; one that turned it away, or that it
    /// disconnected, it tries again.
    pub fn call_now(&mut self, contact: Contact) {
        if contact.key == self.key() || contact.addresses.is_empty() || !self.free(&contact.key) {
            return;
        }
        self.turned_away
            .retain(|(turned, _)| turned.key != contact.key);
        self.rejected
            .retain(|&(rejected, _)| rejected != contact.key);
        if self.load() == State::Closed {
            self.drop_peer();
        }
        self.call(contact);
    }

    /// The link keys of the peers the node has shaken hands with.
    pub fn peers(&self) -> impl Iterator<Item = LinkKey> + '_ {
        self.links
            .values()
            .filter(|link| link.stage >= Stage::Up)
            .filter_map(|link| link.peer)
    }

    /// The links the node has shaken hands on.
    pub fn linked(&self) -> impl Iterator<Item = LinkId> + '_ {
        self.links
            .iter()
            .filter(|(_, link)| link.stage >= Stage::Up)
            .map(|(&id, _)| id)
    }

    /// Lets the transport shake hands itself, as QUIC does, rather than the node on channel 0: the node then dials
    /// with no handshake message, and the transport, running the handshake of NW-5 with the node's link key and its
    /// payloads ([`Node::initiator_payload`], [`Node::responder_payload`]), tells it each one done with
    /// [`Node::shaken`] and [`Node::accept_shaken`]. The transport then seals in place of the node (NW-6). To be
    /// called before the node dials.
    pub const fn shake_in_transport(&mut self) {
        self.transport_shakes = true;
    }

    /// The payload of the initiator's handshake message (NW-5): the versions the node speaks, and its address if it
    /// accepts links.
    #[must_use]
    pub fn initiator_payload(&self) -> Vec<u8> {
        let mut payload = vec![1];
        payload.extend(self.responder_payload());
        payload
    }

    /// The payload of the responder's answer (NW-5): the version the node speaks, and its address if it accepts
    /// links.
    #[must_use]
    pub fn responder_payload(&self) -> Vec<u8> {
        let mut payload = VERSION.to_le_bytes().to_vec();
        payload.extend(encode_addresses(self.addresses));
        payload
    }

    /// Takes the handshake the transport ran on `link`, which the node dialed, with the peer whose link key is `peer`
    /// and whose answer carried `payload` (see [`Node::shake_in_transport`]). The link closes if the key is not the
    /// one dialed or the payload is not one the node takes.
    pub fn shaken(&mut self, link: LinkId, peer: LinkKey, payload: &[u8]) {
        let Some(state) = self.links.get(&link) else {
            return;
        };
        if state.stage != Stage::Handshake || state.dialed.is_none() {
            return;
        }
        if state.peer == Some(peer) && takes_answer(payload) {
            self.dialed_up(link);
        } else {
            self.close(link);
        }
        self.settle();
    }

    /// Takes a link a peer opened from `from`, over a transport that can be punched (PN-2) and has shaken hands with
    /// it, its link key `peer` and its first payload `payload` (see [`Node::shake_in_transport`]), and returns its
    /// number. The node keeps it, or turns the peer away, as after its own handshake.
    pub fn accept_shaken(&mut self, from: SocketAddr, peer: LinkKey, payload: &[u8]) -> LinkId {
        let link = self.add_link(self.accepted_link(Some(from)));
        if takes_hello(payload) {
            self.admit(link, peer);
        } else {
            self.close(link);
        }
        self.settle();
        link
    }

    /// Takes a link a peer has opened over a transport that cannot be punched (PN-2), and returns its number.
    pub fn accept(&mut self) -> LinkId {
        self.accept_link(None)
    }

    /// Takes a link a peer has opened from `from`, over a transport that can be punched (PN-2), and returns its
    /// number.
    pub fn accept_from(&mut self, from: SocketAddr) -> LinkId {
        self.accept_link(Some(from))
    }

    fn accept_link(&mut self, from: Option<SocketAddr>) -> LinkId {
        let link = self.add_link(self.accepted_link(from));
        self.settle();
        link
    }

    /// A link a peer opened from `from`, if it can be punched, before the handshake.
    fn accepted_link(&self, from: Option<SocketAddr>) -> Link<H::Initiating, H::Cipher> {
        Link {
            dialed: None,
            contact: Addresses::NONE,
            fallback_at: None,
            peer: None,
            stage: Stage::Handshake,
            asked: false,
            initiating: None,
            cipher: None,
            sealed: BTreeMap::new(),
            sent_at: self.now.unwrap_or_default(),
            heard_at: self.now.unwrap_or_default(),
            from,
        }
    }

    /// Takes a message that arrived on a link and channel.
    pub fn received(&mut self, link: LinkId, channel: u8, message: &[u8]) {
        let Some(state) = self.links.get_mut(&link) else {
            return;
        };
        state.heard_at = self.now.unwrap_or_default();
        match (state.stage >= Stage::Up, channel, message.split_first()) {
            (true, NEWS, Some((&PING, _))) => {}
            (false, HANDSHAKE, _) if state.dialed.is_some() => self.answered(link, message),
            (false, HANDSHAKE, _) => self.called(link, message),
            (true, REGION, Some((&REGION_REQUEST, []))) => self.asked(link),
            (true, REGION, Some((&REGION_ANSWER, records))) => self.records(link, records),
            (true, REGION, Some((&PUNCH, body))) => self.punched(link, body),
            (true, REGION, Some((&GOODBYE, []))) => self.told_goodbye(link),
            (true, channel, _) if channel != HANDSHAKE && channel != REGION => {
                self.outputs.push_back(Output::Deliver {
                    link,
                    channel,
                    message: message.to_vec(),
                });
            }
            // Unknown, or on the wrong channel.
            _ => {}
        }
        self.settle();
    }

    /// Takes that the transport sent a message of `bytes` on `link`, after it waited `waited` to be taken: the ranker
    /// learns how fast the peer takes what is sent to it.
    pub fn sent(&mut self, link: LinkId, bytes: usize, waited: Duration) {
        let Some(peer) = self
            .links
            .get(&link)
            .filter(|state| state.stage >= Stage::Up)
            .and_then(|state| state.peer)
        else {
            return;
        };
        self.ranker.observe(Seen::Sent {
            peer,
            bytes,
            waited,
        });
    }

    /// Sends `message` on `channel` to every peer that has shaken hands, but on `except`: how a node passes on what it
    /// judged worth it (RV-2, RL-1), or sends its own. Nothing goes on the channels the node keeps itself.
    pub fn relay(&mut self, channel: u8, message: &[u8], except: Option<LinkId>) {
        if channel == HANDSHAKE || channel == REGION {
            return;
        }
        let links: Vec<LinkId> = self
            .links
            .iter()
            .filter(|&(&id, link)| link.stage >= Stage::Up && Some(id) != except)
            .map(|(&id, _)| id)
            .collect();
        for link in links {
            self.send(link, channel, message.to_vec());
        }
    }

    /// Sends `message` on `channel` to the peer on `link`, if it has shaken hands: how a node answers a request, or
    /// asks one peer (SY-2, SY-3). Nothing goes on the channels the node keeps itself.
    pub fn send_to(&mut self, link: LinkId, channel: u8, message: &[u8]) {
        if channel == HANDSHAKE || channel == REGION {
            return;
        }
        if self
            .links
            .get(&link)
            .is_some_and(|state| state.stage >= Stage::Up)
        {
            self.send(link, channel, message.to_vec());
        }
    }

    /// Takes the news that a link has closed, or could not be opened.
    pub fn closed(&mut self, link: LinkId) {
        let fallback = self.fallback(link);
        self.remove(link);
        if let Some((contact, address)) = fallback {
            self.open_link(contact, address, None);
        }
        self.settle();
    }

    /// The contact and address to dial next if `link`, one the node dialed that is still shaking hands, fails: the
    /// contact's other address, unless the node has dialed it already.
    fn fallback(&mut self, link: LinkId) -> Option<(Contact, SocketAddr)> {
        let state = self.links.get_mut(&link)?;
        if state.stage != Stage::Handshake {
            return None;
        }
        state.fallback_at.take()?;
        let dialed = state.dialed?;
        let contact = Contact {
            addresses: state.contact,
            key: state.peer?,
        };
        let address = contact
            .addresses
            .iter()
            .find(|&address| address != dialed)?;
        Some((contact, address))
    }

    /// Dials the other address of each node whose first one has not come up in [`FALLBACK_DELAY`].
    fn fall_back(&mut self, now: Duration) {
        let due: Vec<LinkId> = self
            .links
            .iter()
            .filter(|(_, link)| link.fallback_at.is_some_and(|at| now >= at))
            .map(|(&id, _)| id)
            .collect();
        for link in due {
            if let Some((contact, address)) = self.fallback(link) {
                self.open_link(contact, address, None);
            }
        }
    }

    /// Closes a link at its caller's word, with a goodbye if it has shaken hands (NW-10): the layer above judged the
    /// peer, as on a block that does not match the hash it was asked for (SY-3). Its ranking of the peer should keep
    /// the node from dialing it again, but may not, so it stands by its word for [`REGION_AGE`]: it neither dials the
    /// peer nor keeps a link the peer dials, unless its caller names the peer again.
    pub fn disconnect(&mut self, link: LinkId) {
        let Some(state) = self.links.get(&link) else {
            return;
        };
        let peer = state.peer;
        if state.stage >= Stage::Up {
            self.goodbye(link);
        } else {
            self.close(link);
        }
        if let Some(key) = peer {
            self.rejected.retain(|&(rejected, _)| rejected != key);
            self.rejected.push((key, self.now.unwrap_or_default()));
        }
        self.settle();
    }

    /// Whether it disconnected a node less than [`REGION_AGE`] ago.
    fn rejects(&self, key: &LinkKey) -> bool {
        let now = self.now.unwrap_or_default();
        self.rejected
            .iter()
            .any(|&(rejected, at)| rejected == *key && now < at + REGION_AGE)
    }

    /// Takes a goodbye on `link`: closes it, and holds off the peer as one that turned the node away.
    fn told_goodbye(&mut self, link: LinkId) {
        let Some(state) = self.links.get(&link) else {
            return;
        };
        let peer = state.peer.map(|key| self.contact_of(key, state.contact));
        self.close(link);
        if let Some(contact) = peer
            && self.free(&contact.key)
        {
            self.known.retain(|known| known.key != contact.key);
            self.turn_away(contact);
        }
    }

    /// A node with link key `key`, at `dialed` if the node dialed it there, or else where the node learned it accepts
    /// links: among the contacts it knows, or in its region; at no address if it learned none.
    fn contact_of(&self, key: LinkKey, dialed: Addresses) -> Contact {
        let learned = || {
            self.known
                .iter()
                .copied()
                .chain(self.region.open())
                .find(|contact| contact.key == key)
                .map_or(Addresses::NONE, |contact| contact.addresses)
        };
        Contact {
            addresses: if dialed.is_empty() { learned() } else { dialed },
            key,
        }
    }

    /// Notes that a contact turned the node away, now, as its latest.
    fn turn_away(&mut self, contact: Contact) {
        self.turned_away
            .retain(|(turned, _)| turned.key != contact.key);
        self.turned_away
            .push((contact, self.now.unwrap_or_default()));
    }

    /// Sets what the node sends first on every new link, on channel 1, once the handshake is done: the status of
    /// SY-1. The peers it has a link to already do not get it: the caller sends them what they should hear.
    pub fn set_status(&mut self, message: Vec<u8>) {
        self.status = Some(message);
    }

    /// The next thing the node asks its caller to do.
    pub fn poll(&mut self) -> Option<Output> {
        self.outputs.pop_front()
    }

    /// Seals `plaintext` for the transport to send on `link`, with the nonce `lane · 2^48 + count` (NW-6). In each
    /// lane it seals only with a count above the last one.
    ///
    /// # Errors
    ///
    /// If the link has no keys yet, the count is not above the last one in its lane or not below [`COUNTS`], or
    /// the sealed unit would be longer than [`MAX_SEALED`]; nothing is sealed, and the count stays free.
    pub fn seal(
        &mut self,
        link: LinkId,
        lane: u16,
        count: u64,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, SealError> {
        let state = self.links.get_mut(&link).ok_or(SealError::NoSession)?;
        let cipher = state.cipher.as_mut().ok_or(SealError::NoSession)?;
        let nonce = nonce(lane, count).ok_or(SealError::CountTooLarge)?;
        if state.sealed.get(&lane).is_some_and(|&last| count <= last) {
            return Err(SealError::Reused);
        }
        if plaintext.len() + H::Cipher::OVERHEAD > MAX_SEALED {
            return Err(SealError::TooLong);
        }
        state.sealed.insert(lane, count);
        Ok(cipher.encrypt(nonce, plaintext))
    }

    /// What the peer sealed on `link` with the nonce `lane · 2^48 + count`; `None` if it does not open, or the link
    /// has no keys yet. Which nonces it takes, and in what order, is the transport's business (NW-6).
    pub fn open(&mut self, link: LinkId, lane: u16, count: u64, sealed: &[u8]) -> Option<Vec<u8>> {
        let cipher = self.links.get_mut(&link)?.cipher.as_mut()?;
        cipher.decrypt(nonce(lane, count)?, sealed)
    }

    /// The responder's handshake has come.
    fn answered(&mut self, link: LinkId, message: &[u8]) {
        let state = self.links.get_mut(&link).expect("link checked");
        let Some(initiating) = state.initiating.take() else {
            return self.close(link);
        };
        match self.handshake.finish(initiating, message) {
            Some((cipher, payload)) if takes_answer(&payload) => {
                self.links.get_mut(&link).expect("link checked").cipher = Some(cipher);
                self.dialed_up(link);
            }
            _ => self.close(link),
        }
    }

    /// The handshake on `link`, which the node dialed, is done.
    fn dialed_up(&mut self, link: LinkId) {
        self.links.get_mut(&link).expect("link checked").stage = Stage::Up;
        self.send_own_record(link);
        self.send_status(link);
        self.keep_one(link);
    }

    /// The initiator's handshake has come.
    fn called(&mut self, link: LinkId, message: &[u8]) {
        let Some((responding, peer, payload)) = self.handshake.receive(message) else {
            return self.close(link);
        };
        if !takes_hello(&payload) {
            return self.close(link);
        }
        let (cipher, answer) = self
            .handshake
            .respond(responding, &self.responder_payload());
        self.links.get_mut(&link).expect("link checked").cipher = Some(cipher);
        self.send(link, HANDSHAKE, answer);
        self.admit(link, peer);
    }

    /// The handshake on `link`, which `peer` opened, is done: the node keeps the link, or turns the peer away (NW-8).
    fn admit(&mut self, link: LinkId, peer: LinkKey) {
        // A peer it disconnected it turns away, with no referral: it stands by its word.
        if self.rejects(&peer) {
            return self.goodbye(link);
        }
        // Its links count the caller's, unless it is known, or a peer it has a link to: of the two it keeps one (NW-5).
        let known = self.ranker.weight(&peer) == Weight::Known || !self.free(&peer);
        if !known && self.counted() > self.config.max_links {
            match self.lightest_peer(Some(link)) {
                Some((weight, lightest, id))
                    if self.ranker.weight(&peer).value().unwrap_or(0) > weight =>
                {
                    self.refer(id, Some(lightest));
                    self.goodbye(id);
                }
                _ => {
                    self.refer(link, Some(peer));
                    return self.goodbye(link);
                }
            }
        } else if !known
            && self.counted() > self.config.burdened_above + 1
            && !self.worth_room(&peer, Some(link))
        {
            self.refer(link, Some(peer));
            return self.goodbye(link);
        }
        let state = self.links.get_mut(&link).expect("link checked");
        state.stage = Stage::Up;
        state.peer = Some(peer);
        self.send_own_record(link);
        self.send_status(link);
        self.keep_one(link);
    }

    /// A peer asks for the region.
    fn asked(&mut self, link: LinkId) {
        let peers: Vec<LinkKey> = self.peers().collect();
        let own = self.key();
        let nearest =
            self.region
                .nearest(&own, &peers, self.now.unwrap_or_default(), &mut self.rng);
        let records: Vec<Record> = iter::once(self.own_record())
            .chain(
                nearest
                    .into_iter()
                    .map(|(_, record)| record)
                    .filter(|record| !record.addresses.is_empty()),
            )
            .take(REGION_SIZE)
            .collect();
        self.send_records(link, &records);
    }

    /// Records have come: the peer's own, an answer the node asked for, or else a referral, sent before the peer
    /// closes the link.
    fn records(&mut self, link: LinkId, body: &[u8]) {
        let Some(records) = decode_records(body) else {
            return;
        };
        let state = self.links.get_mut(&link).expect("link checked");
        let own = matches!(&records[..], [record] if Some(record.key) == state.peer);
        let referral = !own && !state.asked;
        if own {
            state.stage = Stage::Accepted;
            self.turned_away.clear();
            // The link is kept: the referral it came from is done.
            self.referrals
                .retain(|referral| referral.dialing != Some(link));
        } else {
            state.asked = false;
        }
        if referral {
            let names: Vec<Contact> = records.iter().filter_map(Record::contact).collect();
            for &name in &names {
                self.remember(name);
            }
            self.follow(link, &names);
        }
        let now = self.now.unwrap_or_default();
        let key = self.key();
        for record in records.into_iter().filter(|record| record.key != key) {
            self.region.merge(record, now);
        }
        if self.region.too_large() {
            self.trim(now);
        }
    }

    /// Follows the nodes `names` a peer referred it to on `link` (AD-6): met while following a referral, it goes on
    /// with that one, these nodes first; with more from the same link, after those; else as a referral of their own.
    fn follow(&mut self, link: LinkId, names: &[Contact]) {
        let at = self.now.unwrap_or_default();
        // Met on the way, the nodes go first, wherever else they were named.
        if self
            .referrals
            .iter()
            .any(|referral| referral.dialing == Some(link))
        {
            for referral in &mut self.referrals {
                referral
                    .rest
                    .retain(|queued| names.iter().all(|name| name.key != queued.key));
            }
            let followed = self
                .referrals
                .iter_mut()
                .find(|referral| referral.dialing == Some(link))
                .expect("found");
            for &name in names.iter().rev() {
                if followed.rest.iter().all(|queued| queued.key != name.key) {
                    followed.rest.push_front(name);
                }
            }
            followed.at = at;
            return;
        }
        // A node a referral already names is dialed once.
        let mut fresh: Vec<Contact> = Vec::with_capacity(names.len());
        for &name in names {
            if !self.referred(&name.key) && fresh.iter().all(|other| other.key != name.key) {
                fresh.push(name);
            }
        }
        if let Some(followed) = self
            .referrals
            .iter_mut()
            .find(|referral| referral.came_on == link)
        {
            followed.rest.extend(fresh);
            followed.at = at;
        } else if !fresh.is_empty() {
            self.referrals.push(Referral {
                rest: fresh.into(),
                dialing: None,
                came_on: link,
                at,
            });
        }
    }

    /// Drops the nodes of the referrals that brought none for [`REFER_AGE`], and the referrals left with nothing to
    /// dial.
    fn forget_referrals(&mut self) {
        let now = self.now.unwrap_or_default();
        for referral in &mut self.referrals {
            if now > referral.at + REFER_AGE {
                referral.rest.clear();
            }
        }
        self.referrals
            .retain(|referral| referral.dialing.is_some() || !referral.rest.is_empty());
    }

    /// How many nodes its referrals have yet to dial.
    #[cfg(test)]
    fn queued(&self) -> usize {
        self.referrals
            .iter()
            .map(|referral| referral.rest.len())
            .sum()
    }

    /// Keeps only the region's [`REGION_SIZE`] nearest records.
    fn trim(&mut self, now: Duration) {
        let peers: Vec<LinkKey> = self.peers().collect();
        let own = self.key();
        self.region.cap(&own, &peers, now, &mut self.rng);
        self.trimmed_at = Some(now);
    }

    /// The nodes to refer `caller` to (AD-6): those that are not closed, open first, then nearest, then with fewest
    /// peers; if there are none, the farthest.
    fn referral(&mut self, caller: Option<LinkKey>, punched: bool) -> Vec<Record> {
        let peers: Vec<LinkKey> = self.peers().collect();
        let own = self.key();
        let mut nearest =
            self.region
                .nearest(&own, &peers, self.now.unwrap_or_default(), &mut self.rng);
        nearest.truncate(REGION_SIZE);
        nearest.retain(|(_, record)| Some(record.key) != caller);
        // Peers that accept no links, whatever their state, if the caller can be punched through to them (PN-2):
        // open first, then burdened, then closed, those with the fewest peers first.
        let (mut behind, mut nearest): (Vec<_>, Vec<_>) = nearest
            .into_iter()
            .partition(|(_, record)| record.addresses.is_empty());
        behind.retain(|(_, record)| punched && self.punch_route(&record.key).is_some());
        behind.sort_by_key(|(_, record)| (record.state, record.peers.len()));
        if nearest
            .iter()
            .any(|(_, record)| record.state != State::Closed)
        {
            nearest.retain(|(_, record)| record.state != State::Closed);
            nearest.sort_by_key(|(distance, record)| (record.state, *distance, record.peers.len()));
        } else {
            nearest.reverse();
        }
        nearest
            .into_iter()
            .take(REFER_COUNT)
            .chain(behind.into_iter().take(REFER_COUNT))
            .map(|(_, record)| record)
            .collect()
    }

    /// Drops its lowest-ranked peer, the lightest by its ranker, at random among equals, with a referral (NW-8,
    /// AD-6); never a known one, which takes no room.
    fn drop_peer(&mut self) {
        if let Some((_, peer, link)) = self.lightest_peer(None) {
            self.refer(link, Some(peer));
            self.goodbye(link);
        }
    }

    /// Dials the node its ranker picks among the open nodes of its region and its table, if any (AD-4); closed, it
    /// drops its lowest-ranked peer first, however light the new one, as it cannot know before (NW-8).
    fn dial_on(&mut self) {
        let region = self.region_candidates();
        let table = self.table_candidates();
        let draw = self.rng.next_u64();
        if let Some(contact) = self.ranker.pick_dial(&region, &table, draw)
            && contact.key != self.key()
            && self.free(&contact.key)
        {
            if self.load() == State::Closed {
                self.drop_peer();
            }
            self.call(contact);
        }
    }

    /// The peers that are not known, on links other than `except` that have shaken hands, with their weight by the
    /// ranker: the weight, the peer and the link.
    fn ranked_peers(&self, except: Option<LinkId>) -> Vec<(u64, LinkKey, LinkId)> {
        self.links
            .iter()
            .filter(|&(&id, link)| Some(id) != except && link.stage >= Stage::Up)
            .filter_map(|(&id, link)| {
                let peer = link.peer?;
                Some((self.ranker.weight(&peer).value()?, peer, id))
            })
            .collect()
    }

    /// Its lightest peer that is not known, on a link other than `except` that has shaken hands, by the ranker's
    /// weight, at random among equals, so that no link key is dropped last: the weight, the peer and the link.
    fn lightest_peer(&mut self, except: Option<LinkId>) -> Option<(u64, LinkKey, LinkId)> {
        let ranked = self.ranked_peers(except);
        let lowest = ranked.iter().map(|&(weight, ..)| weight).min()?;
        let lightest: Vec<_> = ranked
            .into_iter()
            .filter(|&(weight, ..)| weight == lowest)
            .collect();
        Some(lightest[draw(&mut self.rng, lightest.len())])
    }

    /// Whether it ranks a node above its lowest-ranked peer on a link other than `except`, as a burdened node's new
    /// caller needs (NW-8): a known node always, as it takes no room, and any node when it has no peer to rank.
    fn worth_room(&self, key: &LinkKey, except: Option<LinkId>) -> bool {
        let Some(weight) = self.ranker.weight(key).value() else {
            return true;
        };
        self.ranked_peers(except)
            .iter()
            .map(|&(lowest, ..)| lowest)
            .min()
            .is_none_or(|lowest| weight > lowest)
    }

    /// How many of its links count toward its target and limit: all but those to known peers.
    fn counted(&self) -> usize {
        let mut peers = BTreeSet::new();
        self.links
            .values()
            .filter(|link| match link.peer {
                None => true,
                Some(peer) => self.ranker.weight(&peer) != Weight::Known && peers.insert(peer),
            })
            .count()
    }

    /// The time until it next does what it does about `every`: between half and one and a half of it, at random.
    fn delay(&mut self, every: Duration) -> Duration {
        let nanos = u64::try_from(every.as_nanos()).unwrap_or(u64::MAX);
        let spread = self.rng.next_u64().checked_rem(nanos).unwrap_or(0);
        every / 2 + Duration::from_nanos(spread)
    }

    /// Sends `peer` a referral on `link`, if the node refers (AD-6).
    fn refer(&mut self, link: LinkId, peer: Option<LinkKey>) {
        if !self.config.refers {
            return;
        }
        let from = self.links.get(&link).and_then(|state| state.from);
        let referral = self.referral(peer, from.is_some() && peer.is_some());
        if let (Some(from), Some(caller)) = (from, peer) {
            for record in referral.iter().filter(|record| record.addresses.is_empty()) {
                let (through, at) = self.punch_route(&record.key).expect("referred");
                self.send_punch(through, caller, from);
                self.send_punch(link, record.key, at);
            }
        }
        self.send_records(link, &referral);
    }

    /// The link to `peer` and where it comes from, if it is up and can be punched.
    fn punch_route(&self, peer: &LinkKey) -> Option<(LinkId, SocketAddr)> {
        self.links.iter().find_map(|(&id, link)| {
            (link.stage >= Stage::Up && link.peer == Some(*peer))
                .then_some(link.from)
                .flatten()
                .map(|from| (id, from))
        })
    }

    /// Tells the peer on `link` to dial `key` at `at`, as that node dials it (PN-2).
    fn send_punch(&mut self, link: LinkId, key: LinkKey, at: SocketAddr) {
        let mut message = vec![PUNCH];
        message.extend(key);
        message.extend(encode_address(at));
        self.send(link, REGION, message);
    }

    /// A peer on `link` tells it to dial a node, as that node dials it (PN-3). Turned away by that peer, it dials, as
    /// it follows a referral. Otherwise it takes the node as a caller (NW-8): open, it dials it; burdened, only if it
    /// ranks it above its lowest-ranked peer; closed, only then too, dropping that peer with a referral. It never dials
    /// itself or a node it has a link to; a known node it always dials, as it takes no room.
    fn punched(&mut self, link: LinkId, body: &[u8]) {
        let Some((key, at)) = body.split_first_chunk::<32>() else {
            return;
        };
        let Some(address) = decode_address(at) else {
            return;
        };
        if *key == self.key() || !self.free(key) {
            return;
        }
        let contact = Contact {
            addresses: Addresses::from(address),
            key: *key,
        };
        // A node that dialed the sender and was not accepted is being referred: the node joins the referral.
        let referred = self
            .links
            .get(&link)
            .is_some_and(|state| state.dialed.is_some() && state.stage < Stage::Accepted);
        if referred {
            return self.follow(link, &[contact]);
        }
        let known = self.ranker.weight(key) == Weight::Known;
        match self.load() {
            _ if known => {}
            State::Open => {}
            State::Burdened if self.worth_room(key, None) => {}
            State::Closed if self.worth_room(key, None) => {
                if let Some((_, lightest, lowest)) = self.lightest_peer(None) {
                    self.refer(lowest, Some(lightest));
                    self.goodbye(lowest);
                }
            }
            // It would not take the caller: it opens the way, and turns the caller away when it comes.
            State::Burdened | State::Closed => {
                return self.outputs.push_back(Output::Knock(address));
            }
        }
        self.call(contact);
    }

    /// Keeps one of the links to the peer of `link`, which has just come up, and tells the ranker if the peer is new.
    fn keep_one(&mut self, link: LinkId) {
        let Some(peer) = self.links[&link].peer else {
            return;
        };
        let known = self.up_to(&peer, Some(link));
        self.deduplicate(link);
        if !known && self.links.contains_key(&link) {
            self.ranker.observe(Seen::Up(peer));
        }
    }

    /// Whether a link other than `except` to `peer` is up.
    fn up_to(&self, peer: &LinkKey, except: Option<LinkId>) -> bool {
        self.links.iter().any(|(&id, link)| {
            Some(id) != except && link.stage >= Stage::Up && link.peer == Some(*peer)
        })
    }

    /// Keeps one of two links to the same peer (NW-5). Of two that each side opened, the one opened by the side with
    /// the lower link key. Of two the node opened, at the peer's two addresses, the first to come up: the other it
    /// closes, up or still shaking hands. Of two the peer opened it closes neither, as which one the peer keeps
    /// depends on which came up first there.
    fn deduplicate(&mut self, link: LinkId) {
        let own = self.key();
        let Some(peer) = self.links[&link].peer else {
            return;
        };
        if self.links[&link].dialed.is_some() {
            let siblings: Vec<LinkId> = self
                .links
                .iter()
                .filter(|&(&id, l)| id != link && l.dialed.is_some() && l.peer == Some(peer))
                .map(|(&id, _)| id)
                .collect();
            for sibling in siblings {
                if self.links[&sibling].stage >= Stage::Up {
                    self.goodbye(sibling);
                } else {
                    self.close(sibling);
                }
            }
        }
        let Some((&other, _)) = self
            .links
            .iter()
            .find(|&(&id, l)| id != link && l.stage >= Stage::Up && l.peer == Some(peer))
        else {
            return;
        };
        let opener = |id: LinkId| {
            if self.links[&id].dialed.is_some() {
                own
            } else {
                peer
            }
        };
        if opener(other) == opener(link) {
            return;
        }
        self.close(if opener(other) < opener(link) {
            link
        } else {
            other
        });
    }

    /// Dials, then tells its peers if its state changed, and asks them for their regions if it stopped being open.
    fn settle(&mut self) {
        self.dial();
        let state = self.load();
        let was = mem::replace(&mut self.state, state);
        if state == was {
            return;
        }
        let ups: Vec<LinkId> = self
            .links
            .iter()
            .filter(|(_, link)| link.stage >= Stage::Up)
            .map(|(&id, _)| id)
            .collect();
        for link in ups {
            self.send_own_record(link);
        }
        if was == State::Open {
            self.ask();
        }
    }

    /// Its state by its links (NW-8).
    fn load(&self) -> State {
        match self.counted() {
            links if links >= self.config.max_links => State::Closed,
            links if links > self.config.burdened_above => State::Burdened,
            _ => State::Open,
        }
    }

    /// Asks every peer for its region; with no peers it has not asked.
    fn ask(&mut self) {
        let ups: Vec<LinkId> = self
            .links
            .iter()
            .filter(|(_, link)| link.stage >= Stage::Up)
            .map(|(&id, _)| id)
            .collect();
        if !ups.is_empty() {
            self.asked_at = Some(self.now.unwrap_or_default());
        }
        for link in ups {
            self.links.get_mut(&link).expect("listed").asked = true;
            self.send(link, REGION, vec![REGION_REQUEST]);
        }
    }

    /// While it has fewer links than its target and its limit, follows its referrals, each dialing the next node it
    /// has no link to and that has not turned it away (AD-6), then dials what AD-4 says.
    fn dial(&mut self) {
        self.forget_referrals();
        let own = self.key();
        let target = self.config.links_target.min(self.config.max_links);
        for i in 0..self.referrals.len() {
            while self.referrals[i].dialing.is_none() && self.counted() < target {
                let Some(contact) = self.referrals[i].rest.pop_front() else {
                    break;
                };
                if contact.key != own
                    && self.free(&contact.key)
                    && !self.turned(&contact.key)
                    && !self.rejects(&contact.key)
                {
                    self.referrals[i].dialing = Some(self.call(contact));
                }
            }
        }
        self.referrals
            .retain(|referral| referral.dialing.is_some() || !referral.rest.is_empty());
        while self.counted() < target {
            let candidates = self.candidates();
            if candidates.is_empty() {
                break;
            }
            let pick = self.rng.next_u64() % u64::try_from(candidates.len()).expect("fits");
            self.call(candidates[usize::try_from(pick).expect("below the count")]);
        }
    }

    /// Dials a node.
    ///
    /// A node with two addresses it dials at the first, IPv6, and at the other too if the first fails, or if
    /// [`FALLBACK_DELAY`] passes before its handshake is done; the first link to come up stays (NW-5).
    ///
    /// # Panics
    ///
    /// If the contact has no address: callers dial only contacts that have one.
    fn call(&mut self, contact: Contact) -> LinkId {
        let mut addresses = contact.addresses.iter();
        let first = addresses.next().expect("a contact to dial has an address");
        let fallback_at = addresses
            .next()
            .map(|_| self.now.unwrap_or_default() + FALLBACK_DELAY);
        self.open_link(contact, first, fallback_at)
    }

    /// Opens a link to `contact` at `address`, one of its addresses, and dials its next one at `fallback_at`.
    fn open_link(
        &mut self,
        contact: Contact,
        address: SocketAddr,
        fallback_at: Option<Duration>,
    ) -> LinkId {
        let (initiating, hello) = if self.transport_shakes {
            (None, None)
        } else {
            let (initiating, hello) = self
                .handshake
                .initiate(&contact.key, &self.initiator_payload());
            (Some(initiating), Some(hello))
        };
        let link = self.add_link(Link {
            dialed: Some(address),
            contact: contact.addresses,
            fallback_at,
            from: Some(address),
            peer: Some(contact.key),
            stage: Stage::Handshake,
            asked: false,
            initiating,
            cipher: None,
            sealed: BTreeMap::new(),
            sent_at: self.now.unwrap_or_default(),
            heard_at: self.now.unwrap_or_default(),
        });
        self.outputs.push_back(Output::Open {
            link,
            address,
            key: contact.key,
        });
        if let Some(hello) = hello {
            self.send(link, HANDSHAKE, hello);
        }
        link
    }

    /// Whether it has no link to a node.
    fn free(&self, key: &LinkKey) -> bool {
        !self.links.values().any(|link| link.peer == Some(*key))
    }

    /// Whether a node has turned it away.
    fn turned(&self, key: &LinkKey) -> bool {
        self.turned_away
            .iter()
            .any(|(turned, _)| turned.key == *key)
    }

    /// What it may dial: the open nodes of its region it has no link to, that have not turned it away and that no
    /// referral it follows has yet to dial, or failing those, the known contacts and those its ranker vouches for (but not
    /// ones that turned it away), that it has no link to and that no referral has yet to dial.
    fn candidates(&self) -> Vec<Contact> {
        let open = self.region_candidates();
        if open.is_empty() {
            self.table_candidates()
        } else {
            open
        }
    }

    /// Whether a referral it follows has yet to dial a node.
    fn referred(&self, key: &LinkKey) -> bool {
        self.referrals
            .iter()
            .any(|referral| referral.rest.iter().any(|contact| contact.key == *key))
    }

    /// The open nodes of its region it has no link to, that have not turned it away and that no referral it follows
    /// has yet to dial.
    fn region_candidates(&self) -> Vec<Contact> {
        self.region
            .open()
            .filter(|contact| {
                self.free(&contact.key)
                    && !self.turned(&contact.key)
                    && !self.rejects(&contact.key)
                    && !self.referred(&contact.key)
            })
            .collect()
    }

    /// The known contacts and those its ranker vouches for (but not ones that turned it away), that it has no link
    /// to and that no referral has yet to dial.
    fn table_candidates(&self) -> Vec<Contact> {
        let own = self.key();
        let mut known = self.known.clone();
        for contact in self.ranker.contacts() {
            let new = !known.iter().any(|known| known.key == contact.key);
            if new
                && contact.key != own
                && !contact.addresses.is_empty()
                && !self.turned(&contact.key)
            {
                known.push(contact);
            }
        }
        known.retain(|contact| {
            self.free(&contact.key) && !self.rejects(&contact.key) && !self.referred(&contact.key)
        });
        known
    }

    /// Remembers a contact, unless it is its own, known already, or turned it away.
    fn remember(&mut self, contact: Contact) {
        let known = self.known.iter().any(|known| known.key == contact.key);
        if contact.key != self.key()
            && !contact.addresses.is_empty()
            && !self.turned(&contact.key)
            && !known
        {
            self.known.push(contact);
        }
    }

    /// Its own record, with no address if it accepts no links (PN-1).
    fn own_record(&self) -> Record {
        Record {
            key: self.key(),
            addresses: self.addresses,
            state: self.state,
            age: 0,
            peers: self.peers().collect(),
        }
    }

    fn send_own_record(&mut self, link: LinkId) {
        let record = self.own_record();
        self.send_records(link, &[record]);
    }

    fn send_records(&mut self, link: LinkId, records: &[Record]) {
        let mut message = vec![REGION_ANSWER];
        encode_records(&mut message, records);
        self.send(link, REGION, message);
    }

    fn add_link(&mut self, link: Link<H::Initiating, H::Cipher>) -> LinkId {
        let id = self.next_link;
        self.next_link += 1;
        self.links.insert(id, link);
        id
    }

    /// Closes the links on which nothing has arrived for [`LINK_TIMEOUT`], and pings on those it has sent nothing on
    /// for [`KEEPALIVE`] since the handshake (NW-9).
    fn keep_alive(&mut self, now: Duration) {
        let silent: Vec<(LinkId, bool)> = self
            .links
            .iter()
            .filter(|(_, link)| now >= link.heard_at + LINK_TIMEOUT)
            .map(|(&id, link)| (id, link.stage >= Stage::Up))
            .collect();
        // A peer that still hears the node, on a path dark one way only, learns at once.
        for (link, up) in silent {
            if up {
                self.goodbye(link);
            } else {
                self.close(link);
            }
        }
        let quiet: Vec<LinkId> = self
            .links
            .iter()
            .filter(|(_, link)| link.stage >= Stage::Up && now >= link.sent_at + KEEPALIVE)
            .map(|(&id, _)| id)
            .collect();
        for link in quiet {
            self.send(link, NEWS, vec![PING]);
        }
    }

    /// When the next link is due to ping or to be closed (NW-9).
    fn liveness_due(&self) -> Option<Duration> {
        self.links
            .values()
            .flat_map(|link| {
                let ping = (link.stage >= Stage::Up).then_some(link.sent_at + KEEPALIVE);
                [Some(link.heard_at + LINK_TIMEOUT), ping]
            })
            .flatten()
            .min()
    }

    fn send(&mut self, link: LinkId, channel: u8, message: Vec<u8>) {
        if let Some(state) = self.links.get_mut(&link) {
            state.sent_at = self.now.unwrap_or_default();
        }
        self.outputs.push_back(Output::Send {
            link,
            channel,
            message,
        });
    }

    fn close(&mut self, link: LinkId) {
        self.remove(link);
        self.outputs.push_back(Output::Close(link));
    }

    /// Closes a link on which the handshake is done, saying goodbye last (NW-10): after a referral, if any, which goes
    /// on the same channel and so arrives first.
    fn goodbye(&mut self, link: LinkId) {
        self.send(link, REGION, vec![GOODBYE]);
        self.close(link);
    }

    /// Sends the status, if the caller gave one, on a link that has just come up.
    fn send_status(&mut self, link: LinkId) {
        if let Some(status) = self.status.clone() {
            self.send(link, NEWS, status);
        }
    }

    /// Forgets a link. If the node dialed it and no other link goes to that node, it forgets the contact too, and if
    /// the peer never accepted the link, it notes that the contact turned it away.
    fn remove(&mut self, link: LinkId) {
        let Some(removed) = self.links.remove(&link) else {
            return;
        };
        if let Some(peer) = removed.peer
            && removed.stage >= Stage::Up
            && !self.up_to(&peer, None)
        {
            self.ranker.observe(Seen::Down(peer));
        }
        for referral in &mut self.referrals {
            if referral.dialing == Some(link) {
                referral.dialing = None;
            }
        }
        let (Some(_), Some(key)) = (removed.dialed, removed.peer) else {
            return;
        };
        if !self.free(&key) {
            return;
        }
        self.known.retain(|known| known.key != key);
        if removed.stage != Stage::Accepted {
            self.turn_away(Contact {
                addresses: removed.contact,
                key,
            });
        }
    }
}

/// Puts `items` in an order drawn from `rng` (Fisher–Yates), so that a stable sort after it breaks ties at random.
pub(crate) fn shuffle<T>(items: &mut [T], rng: &mut (impl rand_core::Rng + ?Sized)) {
    for i in (1..items.len()).rev() {
        items.swap(i, draw(rng, i + 1));
    }
}

/// A number below `count` drawn from `rng`, nearly uniform for any count a node holds.
///
/// # Panics
///
/// If `count` is zero.
fn draw(rng: &mut (impl rand_core::Rng + ?Sized), count: usize) -> usize {
    let count = u64::try_from(count).expect("a count fits 64 bits");
    usize::try_from(rng.next_u64() % count).expect("below a count")
}

/// Counts run below this, so that no nonce is `2^64 − 1`, which Noise reserves (NW-6). A lane with no count left is
/// the transport's cue to close the link: the next handshake gives new keys.
pub const COUNTS: u64 = (1 << 48) - 1;

/// The nonce `lane · 2^48 + count`; `None` if the count is not below [`COUNTS`].
fn nonce(lane: u16, count: u64) -> Option<u64> {
    (count < COUNTS).then(|| u64::from(lane) << 48 | count)
}

/// Whether the node takes an initiator's payload (NW-5): it names the node's version among those it speaks, and an
/// address or none.
fn takes_hello(payload: &[u8]) -> bool {
    let Some((&count, rest)) = payload.split_first() else {
        return false;
    };
    let Some((versions, rest)) = rest.split_at_checked(2 * usize::from(count)) else {
        return false;
    };
    let speaks = versions
        .as_chunks::<2>()
        .0
        .iter()
        .any(|&version| u16::from_le_bytes(version) == VERSION);
    speaks && decode_payload_address(rest).is_ok()
}

/// Whether the node takes a responder's payload (NW-5): its version, and an address or none.
fn takes_answer(payload: &[u8]) -> bool {
    payload
        .split_first_chunk::<2>()
        .is_some_and(|(&version, rest)| {
            u16::from_le_bytes(version) == VERSION && decode_payload_address(rest).is_ok()
        })
}

/// The address that ends a handshake payload, if there is one; an error if the rest is malformed.
fn decode_payload_address(rest: &[u8]) -> Result<Option<Addresses>, ()> {
    match rest.len() {
        0 => Ok(None),
        ADDRESSES_LEN => decode_addresses(rest).map(Some).ok_or(()),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use rand::SeedableRng as _;
    use rand::rngs::StdRng;

    use super::*;

    type TestNode = Node<StdRng, Plain, Notes>;

    /// A ranker that vouches for the contacts it is given, weighs nodes as it is told, and notes what it sees.
    #[derive(Debug, Default)]
    struct Notes {
        contacts: Vec<Contact>,
        weights: HashMap<LinkKey, Weight>,
        seen: Vec<Seen>,
        /// Whom it picks to dial above the target.
        pick: Pick,
    }

    /// Whom a [`Notes`] picks to dial above the target.
    #[derive(Debug, Default, Clone, Copy)]
    enum Pick {
        /// As [`pick_at_random`] does.
        #[default]
        AtRandom,
        /// Nobody.
        Nobody,
        /// This node, if it may be dialed.
        Node(LinkKey),
    }

    impl Ranker for Notes {
        fn contacts(&self) -> Vec<Contact> {
            self.contacts.clone()
        }

        fn observe(&mut self, seen: Seen) {
            self.seen.push(seen);
        }

        fn weight(&self, key: &LinkKey) -> Weight {
            self.weights
                .get(key)
                .copied()
                .unwrap_or(Weight::Published(0))
        }

        fn pick_dial(
            &mut self,
            region: &[Contact],
            table: &[Contact],
            draw: u64,
        ) -> Option<Contact> {
            match self.pick {
                Pick::AtRandom => pick_at_random(region, table, draw),
                Pick::Nobody => None,
                Pick::Node(pick) => region
                    .iter()
                    .chain(table)
                    .find(|contact| contact.key == pick)
                    .copied(),
            }
        }
    }

    /// A handshake in the clear: the initiator sends `responder key ‖ own key ‖ payload`, the responder its payload. A
    /// responder refuses a message meant for another key, as Noise IK fails to read it.
    #[derive(Debug)]
    struct Plain(LinkKey);

    impl Handshake for Plain {
        type Initiating = ();
        type Responding = ();
        type Cipher = Clear;

        fn key(&self) -> LinkKey {
            self.0
        }

        fn initiate(&mut self, responder: &LinkKey, payload: &[u8]) -> ((), Vec<u8>) {
            ((), [&responder[..], &self.0, payload].concat())
        }

        fn finish(&mut self, (): (), answer: &[u8]) -> Option<(Clear, Vec<u8>)> {
            Some((Clear, answer.to_vec()))
        }

        fn receive(&mut self, message: &[u8]) -> Option<((), LinkKey, Vec<u8>)> {
            let (responder, rest) = message.split_first_chunk::<32>()?;
            let (initiator, payload) = rest.split_first_chunk::<32>()?;
            (*responder == self.0).then(|| ((), *initiator, payload.to_vec()))
        }

        fn respond(&mut self, (): (), payload: &[u8]) -> (Clear, Vec<u8>) {
            (Clear, payload.to_vec())
        }
    }

    /// A cipher in the clear: the plaintext, then the nonce in place of a tag, which must match to open.
    #[derive(Debug)]
    struct Clear;

    impl Cipher for Clear {
        const OVERHEAD: usize = 8;

        fn encrypt(&mut self, nonce: u64, plaintext: &[u8]) -> Vec<u8> {
            [plaintext, &nonce.to_le_bytes()].concat()
        }

        fn decrypt(&mut self, nonce: u64, sealed: &[u8]) -> Option<Vec<u8>> {
            let (plaintext, tag) = sealed.split_last_chunk::<8>()?;
            (*tag == nonce.to_le_bytes()).then(|| plaintext.to_vec())
        }
    }

    fn address(i: usize) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 10_000 + u16::try_from(i).expect("small")))
    }

    fn key(i: usize) -> LinkKey {
        let mut key = [0; 32];
        key[..8].copy_from_slice(&u64::try_from(i).expect("small").to_le_bytes());
        key
    }

    fn contact(i: usize) -> Contact {
        Contact {
            addresses: Addresses::from(address(i)),
            key: key(i),
        }
    }

    /// The fresh record of node `i` in `state`, linked to `peers`.
    fn record(i: usize, state: State, peers: &[usize]) -> Record {
        Record {
            key: key(i),
            addresses: Addresses::from(address(i)),
            state,
            age: 0,
            peers: peers.iter().map(|&p| key(p)).collect(),
        }
    }

    /// What node `caller`, which accepts links at `address`, says first when it dials node `to`.
    fn hello(to: usize, caller: usize, address: Option<SocketAddr>) -> Vec<u8> {
        let mut payload = vec![1];
        payload.extend(VERSION.to_le_bytes());
        payload.extend(encode_addresses(Addresses::from(address)));
        Plain(key(caller)).initiate(&key(to), &payload).1
    }

    fn rng(seed: u64) -> StdRng {
        StdRng::seed_from_u64(seed)
    }

    /// A node that is burdened with a single link.
    fn burdened(links_target: usize, max_links: usize) -> Config {
        Config {
            burdened_above: 0,
            ..Config::new(links_target, max_links)
        }
    }

    /// Node `i`, seeded with `i`.
    fn node(i: usize, links_target: usize, max_links: usize) -> TestNode {
        Node::new(
            Addresses::from(Some(address(i))),
            Config::new(links_target, max_links),
            Plain(key(i)),
            Notes::default(),
            rng(u64::try_from(i).expect("small")),
        )
    }

    /// Nodes wired to each other in memory.
    struct Net {
        nodes: Vec<TestNode>,
        /// Each link end and the other end, both ways.
        ends: HashMap<(usize, LinkId), (usize, LinkId)>,
        /// Every dial, from and to.
        dials: Vec<(usize, usize)>,
        /// How many region requests each node has sent.
        requests: Vec<usize>,
        /// Every message handed to a caller: the node, the link, the channel and the message.
        delivered: Vec<(usize, LinkId, u8, Vec<u8>)>,
        /// What stands between each node and the others.
        outside: Vec<Outside>,
        /// Each node behind a NAT and where it dialed: its NAT lets dials from there through.
        opened: BTreeSet<(usize, usize)>,
        /// Dials a NAT stops, until the node behind it dials back: the dialer, its link, the node dialed, and what the
        /// dialer sent on the link meanwhile.
        blocked: Vec<Blocked>,
        /// The time of the latest tick.
        clock: Duration,
        /// Whether the transport shakes hands, as QUIC does, rather than the nodes on channel 0.
        shaking: bool,
    }

    type Blocked = (usize, LinkId, usize, Vec<(u8, Vec<u8>)>);

    /// How far a [`Net`] moves its clock at most between ticks.
    const STEP: Duration = Duration::from_secs(1);

    /// What stands between a node of a [`Net`] and the others.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Outside {
        /// Nothing: it is seen at its own address.
        Public,
        /// A NAT that shows it at one outside address to all, its own here, and lets through only dials from where
        /// it dialed.
        Cone,
        /// A NAT that shows it at another address to each node it dials, where nothing reaches it.
        Symmetric,
    }

    impl Net {
        /// Nodes with these limits, each with a target as high.
        fn new(max_links: &[usize]) -> Self {
            let nodes = max_links
                .iter()
                .enumerate()
                .map(|(i, &max)| node(i, max, max))
                .collect();
            Self {
                nodes,
                ends: HashMap::new(),
                dials: Vec::new(),
                requests: vec![0; max_links.len()],
                delivered: Vec::new(),
                outside: vec![Outside::Public; max_links.len()],
                opened: BTreeSet::new(),
                blocked: Vec::new(),
                clock: Duration::ZERO,
                shaking: false,
            }
        }

        /// Nodes as [`Net::new`] makes them, over a transport that shakes hands.
        fn shaking(max_links: &[usize]) -> Self {
            let mut net = Self::new(max_links);
            net.shaking = true;
            net.nodes.iter_mut().for_each(Node::shake_in_transport);
            net
        }

        /// Puts node `i` behind `nat`, as a node that accepts no links.
        fn behind(&mut self, i: usize, nat: Outside) {
            let config = self.nodes[i].config;
            self.nodes[i] = Node::new(
                Addresses::from(None),
                config,
                Plain(key(i)),
                Notes::default(),
                rng(u64::try_from(i).expect("small")),
            );
            if self.shaking {
                self.nodes[i].shake_in_transport();
            }
            self.outside[i] = nat;
        }

        /// Where node `j` sees the links of node `i` come from.
        fn seen_as(&self, i: usize, j: usize) -> SocketAddr {
            match self.outside[i] {
                Outside::Public | Outside::Cone => address(i),
                Outside::Symmetric => {
                    SocketAddr::from(([127, 0, 0, 2], u16::try_from(100 * i + j).expect("small")))
                }
            }
        }

        /// Opens the link node `i` dialed to node `j`, and hands `j` what `i` sent on it.
        /// Over a transport that shakes hands, both learn the handshake, unless `i` dialed another key than `j`'s, which
        /// fails it.
        fn connect(&mut self, i: usize, link: LinkId, j: usize, sent: Vec<(u8, Vec<u8>)>) {
            let from = self.seen_as(i, j);
            if self.shaking {
                if self.nodes[i].links[&link].peer != Some(key(j)) {
                    return self.nodes[i].closed(link);
                }
                let (hello, answer) = (
                    self.nodes[i].initiator_payload(),
                    self.nodes[j].responder_payload(),
                );
                let other = self.nodes[j].accept_shaken(from, key(i), &hello);
                self.ends.insert((i, link), (j, other));
                self.ends.insert((j, other), (i, link));
                self.nodes[i].shaken(link, key(j), &answer);
                assert_eq!(sent, [], "nothing goes before the handshake");
                return;
            }
            let other = self.nodes[j].accept_from(from);
            self.ends.insert((i, link), (j, other));
            self.ends.insert((j, other), (i, link));
            for (channel, message) in sent {
                self.nodes[j].received(other, channel, &message);
            }
        }

        /// Breaks the links between nodes `i` and `j`, telling both, then runs.
        fn cut(&mut self, i: usize, j: usize) {
            let cut: Vec<(LinkId, LinkId)> = self
                .ends
                .iter()
                .filter(|&(&(from, _), &(to, _))| (from, to) == (i, j))
                .map(|(&(_, link), &(_, other))| (link, other))
                .collect();
            for (link, other) in cut {
                self.ends.remove(&(i, link));
                self.ends.remove(&(j, other));
                self.nodes[i].closed(link);
                self.nodes[j].closed(other);
            }
            self.run();
        }

        /// Carries outputs until there are none; panics if they never end.
        fn run(&mut self) {
            let mut carried = 0;
            let mut busy = true;
            while busy {
                busy = false;
                for i in 0..self.nodes.len() {
                    while let Some(output) = self.nodes[i].poll() {
                        busy = true;
                        carried += 1;
                        assert!(carried < 10_000, "the nodes never quiet down");
                        self.carry(i, output);
                    }
                }
            }
        }

        /// Ticks every node at `now`, then runs; first at every [`STEP`] since the latest tick, as live nodes are ticked
        /// often enough to keep their links (NW-9).
        fn tick(&mut self, now: Duration) {
            while self.clock + STEP < now {
                self.clock += STEP;
                self.tick_all(self.clock);
            }
            self.clock = self.clock.max(now);
            self.tick_all(now);
        }

        fn tick_all(&mut self, now: Duration) {
            self.nodes.iter_mut().for_each(|node| node.tick(now));
            self.run();
        }

        /// Ticks the other nodes up to `now` (see [`Net::tick`]), then node `i` at `now`, and again while it is due at
        /// once, up to four times, running after each; returns when it is due next, which must be later.
        fn wake(&mut self, i: usize, now: Duration) -> Duration {
            while self.clock < now {
                self.clock = (self.clock + STEP).min(now);
                for j in (0..self.nodes.len()).filter(|&j| j != i) {
                    self.nodes[j].tick(self.clock);
                }
                self.run();
            }
            for _ in 0..4 {
                self.nodes[i].tick(now);
                self.run();
                if self.nodes[i].next_due() > now {
                    break;
                }
            }
            let due = self.nodes[i].next_due();
            assert!(due > now, "due at {due:?}, not after the ticks at {now:?}");
            due
        }

        fn carry(&mut self, i: usize, output: Output) {
            match output {
                Output::Open {
                    link, address: to, ..
                } => {
                    let Some(j) = (0..self.nodes.len())
                        .find(|&j| self.outside[j] != Outside::Symmetric && address(j) == to)
                    else {
                        return self.nodes[i].closed(link);
                    };
                    self.dials.push((i, j));
                    if self.outside[i] != Outside::Public {
                        self.opened.insert((i, j));
                    }
                    if self.outside[j] == Outside::Public || self.opened.contains(&(j, i)) {
                        self.connect(i, link, j, Vec::new());
                    } else {
                        self.blocked.push((i, link, j, Vec::new()));
                    }
                    // A dial out of a NAT lets through what was dialed from there.
                    while let Some(at) = self
                        .blocked
                        .iter()
                        .position(|&(from, _, to, _)| (from, to) == (j, i))
                    {
                        let (from, link, to, sent) = self.blocked.remove(at);
                        self.connect(from, link, to, sent);
                    }
                }
                Output::Send {
                    link,
                    channel,
                    message,
                } => {
                    assert!(
                        !self.shaking || channel != HANDSHAKE,
                        "the transport shakes hands"
                    );
                    if channel == REGION && message == [REGION_REQUEST] {
                        self.requests[i] += 1;
                    }
                    if let Some(&(j, other)) = self.ends.get(&(i, link)) {
                        self.nodes[j].received(other, channel, &message);
                    } else if let Some((.., sent)) = self
                        .blocked
                        .iter_mut()
                        .find(|(from, blocked, ..)| (*from, *blocked) == (i, link))
                    {
                        sent.push((channel, message));
                    }
                }
                Output::Knock(to) => {
                    if self.outside[i] != Outside::Public
                        && let Some(j) = (0..self.nodes.len()).find(|&j| address(j) == to)
                    {
                        self.opened.insert((i, j));
                        while let Some(at) = self
                            .blocked
                            .iter()
                            .position(|&(from, _, to, _)| (from, to) == (j, i))
                        {
                            let (from, link, to, sent) = self.blocked.remove(at);
                            self.connect(from, link, to, sent);
                        }
                    }
                }
                Output::Close(link) => {
                    if let Some((j, other)) = self.ends.remove(&(i, link)) {
                        self.ends.remove(&(j, other));
                        self.nodes[j].closed(other);
                    }
                    self.blocked
                        .retain(|&(from, blocked, ..)| (from, blocked) != (i, link));
                }
                Output::Deliver {
                    link,
                    channel,
                    message,
                } => self.delivered.push((i, link, channel, message)),
            }
        }

        fn peers(&self, i: usize) -> Vec<usize> {
            let mut peers: Vec<usize> = self.nodes[i]
                .peers()
                .map(|peer| {
                    (0..self.nodes.len())
                        .find(|&j| key(j) == peer)
                        .expect("known")
                })
                .collect();
            peers.sort_unstable();
            peers
        }

        fn dials_from(&self, i: usize) -> Vec<usize> {
            self.dials
                .iter()
                .filter(|&&(from, _)| from == i)
                .map(|&(_, to)| to)
                .collect()
        }
    }

    #[test]
    fn a_node_remembers_addresses_once_and_never_its_own() {
        let mut node = node(0, 0, 0);
        node.add_address(contact(1));
        node.add_address(contact(1));
        node.add_address(contact(0));
        assert_eq!(node.addresses(), [contact(1)]);
    }

    #[test]
    fn a_node_dials_up_to_its_target_and_takes_callers_up_to_its_limit() {
        let mut net = Net::new(&[8; 4]);
        net.nodes[0] = node(0, 1, 2);
        net.nodes[0].add_address(contact(1));
        net.nodes[0].add_address(contact(2));
        net.run();
        assert_eq!(net.dials_from(0), [1]);
        net.nodes[3].add_address(contact(0));
        net.run();
        assert_eq!(net.peers(0), [1, 3]);
    }

    #[test]
    fn a_node_dials_known_addresses_at_random() {
        let picked: BTreeSet<SocketAddr> = (0..16)
            .filter_map(|seed| {
                let mut node = Node::new(
                    Addresses::from(Some(address(0))),
                    Config::new(1, 1),
                    Plain(key(0)),
                    Notes::default(),
                    rng(seed),
                );
                (1..=4).for_each(|i| node.add_address(contact(i)));
                // The first dial fails, leaving three known addresses to choose from.
                let Some(Output::Open { link, .. }) = node.poll() else {
                    panic!("dials")
                };
                node.closed(link);
                core::iter::from_fn(|| node.poll()).find_map(|output| match output {
                    Output::Open { address, .. } => Some(address),
                    _ => None,
                })
            })
            .collect();
        assert!(picked.len() > 1, "always dialed {picked:?}");
    }

    #[test]
    fn open_nodes_of_the_region_are_dialed_before_known_addresses() {
        let mut net = Net::new(&[8; 4]);
        net.nodes[0] = Node::new(
            Addresses::from(Some(address(0))),
            burdened(1, 8),
            Plain(key(0)),
            Notes::default(),
            rng(0),
        );
        net.nodes[1].add_address(contact(2));
        net.run();
        net.nodes[1].add_address(contact(0));
        net.run();
        // Burdened with its one link, node 0 asks node 1 and learns that nodes 1 and 2 are open.
        net.tick(Duration::ZERO);
        // At its target, it does not dial what it is given.
        net.nodes[0].add_address(contact(3));
        net.run();
        assert_eq!(net.dials_from(0), []);
        net.cut(0, 1);
        assert!(
            matches!(net.dials_from(0)[..], [1 | 2]),
            "dialed {:?}",
            net.dials_from(0)
        );
    }

    #[test]
    fn two_nodes_shake_hands_and_become_peers() {
        let mut net = Net::new(&[8, 8]);
        net.nodes[0].add_address(contact(1));
        net.run();
        assert_eq!((net.peers(0), net.peers(1)), (vec![1], vec![0]));
    }

    #[test]
    fn nodes_with_room_for_one_link_dialing_each_other_at_once_keep_one() {
        let mut net = Net::new(&[1, 1]);
        net.nodes[0].add_address(contact(1));
        net.nodes[1].add_address(contact(0));
        net.run();
        assert_eq!((net.peers(0), net.peers(1)), (vec![1], vec![0]));
    }

    #[test]
    fn dialing_each_other_at_once_leaves_one_link() {
        let mut net = Net::new(&[8, 8]);
        net.nodes[0].add_address(contact(1));
        net.nodes[1].add_address(contact(0));
        net.run();
        assert_eq!((net.peers(0), net.peers(1)), (vec![1], vec![0]));
    }

    #[test]
    fn a_dial_to_the_wrong_key_is_refused() {
        let mut net = Net::new(&[8, 8]);
        net.nodes[0].add_address(Contact {
            addresses: Addresses::from(address(1)),
            key: key(2),
        });
        net.run();
        assert_eq!((net.peers(0), net.peers(1)), (vec![], vec![]));
        assert_eq!(net.nodes[0].addresses(), []);
    }

    #[test]
    fn a_node_tells_its_state_by_its_links() {
        let mut net = Net::new(&[1, 8, 8]);
        net.nodes[2] = Node::new(
            Addresses::from(Some(address(2))),
            burdened(8, 8),
            Plain(key(2)),
            Notes::default(),
            rng(2),
        );
        assert_eq!(
            net.nodes.iter().map(Node::state).collect::<Vec<_>>(),
            [State::Open; 3]
        );
        net.nodes[1].add_address(contact(0));
        net.nodes[2].add_address(contact(1));
        net.run();
        assert_eq!(
            net.nodes.iter().map(Node::state).collect::<Vec<_>>(),
            [State::Closed, State::Open, State::Burdened]
        );
    }

    #[test]
    fn a_node_dials_the_contacts_its_ranker_vouches_for() {
        let mut net = Net::new(&[8, 8]);
        net.nodes[1].ranker_mut().contacts.push(contact(0));
        net.nodes[1].tick(Duration::ZERO);
        net.run();
        assert_eq!((net.peers(0), net.peers(1)), (vec![1], vec![0]));
    }

    #[test]
    fn the_ranker_sees_each_peer_come_go_and_come_back() {
        let mut net = Net::new(&[8, 8]);
        net.nodes[1].add_address(contact(0));
        net.run();
        net.cut(1, 0);
        // Node 1 dials node 0 again, from its region.
        assert_eq!(
            (&net.nodes[0].ranker().seen, &net.nodes[1].ranker().seen),
            (
                &vec![Seen::Up(key(1)), Seen::Down(key(1)), Seen::Up(key(1))],
                &vec![Seen::Up(key(0)), Seen::Down(key(0)), Seen::Up(key(0))]
            )
        );
    }

    #[test]
    fn a_caller_that_accepts_no_links_is_a_peer_by_its_key() {
        let mut net = Net::new(&[8, 8]);
        net.nodes[1] = Node::new(
            Addresses::from(None),
            Config::new(8, 8),
            Plain(key(1)),
            Notes::default(),
            rng(1),
        );
        net.nodes[1].add_address(contact(0));
        net.run();
        assert_eq!((net.peers(0), net.peers(1)), (vec![1], vec![0]));
    }

    #[test]
    fn a_full_node_refers_the_caller_to_its_peers() {
        let mut net = Net::new(&[1, 8, 8]);
        net.nodes[1].add_address(contact(0));
        net.run();
        net.nodes[2].add_address(contact(0));
        net.run();
        assert_eq!(
            (net.peers(0), net.peers(1), net.peers(2)),
            (vec![1], vec![0, 2], vec![1])
        );
        assert_eq!(net.nodes[2].addresses(), [contact(1)]);
    }

    #[test]
    fn full_nodes_referring_to_each_other_are_not_dialed_twice() {
        let mut net = Net::new(&[1, 1, 8]);
        net.nodes[0].add_address(contact(1));
        net.run();
        net.nodes[2].add_address(contact(0));
        net.run();
        assert_eq!((net.peers(2), net.nodes[2].addresses()), (vec![], &[][..]));
        net.nodes[2].add_address(contact(0));
        assert!(
            matches!(net.nodes[2].poll(), Some(Output::Open { address: to, .. }) if to == address(0))
        );
    }

    #[test]
    fn a_closed_node_refers_open_nodes_before_burdened_ones() {
        let mut net = Net::new(&[2, 8, 8, 8]);
        net.nodes[1] = Node::new(
            Addresses::from(Some(address(1))),
            burdened(8, 8),
            Plain(key(1)),
            Notes::default(),
            rng(1),
        );
        // Burdened, node 1 takes node 3 only as it ranks it above its peer (NW-8).
        net.nodes[1]
            .ranker_mut()
            .weights
            .insert(key(3), Weight::Published(1));
        for i in 1..=3 {
            net.nodes[i].add_address(contact(0));
            net.run();
        }
        assert_eq!(net.nodes[3].addresses(), [contact(2), contact(1)]);
        assert_eq!(net.peers(3), [1, 2]);
    }

    /// Node 0, holding two links, linked to nodes 1 and 2 and then called by node 3, weighing them as `weights` says.
    fn crowded(weights: [Weight; 3]) -> Net {
        let mut net = Net::new(&[2, 8, 8, 8]);
        net.nodes[0].ranker_mut().weights = (1..=3).map(key).zip(weights).collect();
        for i in 1..=3 {
            net.nodes[i].add_address(contact(0));
            net.run();
        }
        net
    }

    const fn published(weights: [u64; 3]) -> [Weight; 3] {
        let [a, b, c] = weights;
        [
            Weight::Published(a),
            Weight::Published(b),
            Weight::Published(c),
        ]
    }

    #[test]
    fn a_closed_node_drops_its_lightest_peer_for_a_heavier_caller() {
        let net = crowded(published([3, 1, 2]));
        assert_eq!(net.peers(0), [1, 3]);
        // Node 2 left with a referral, as a peer dropped does (AD-6), and followed it.
        assert_eq!(net.peers(2), [1]);
    }

    #[test]
    fn a_closed_node_drops_one_of_its_equally_light_peers_at_random_for_a_heavier_caller() {
        let dropped: BTreeSet<usize> = (0..32)
            .map(|seed| {
                let mut net = Net::new(&[2, 8, 8, 8]);
                net.nodes[0] = Node::new(
                    Addresses::from(Some(address(0))),
                    Config::new(2, 2),
                    Plain(key(0)),
                    Notes::default(),
                    rng(seed),
                );
                net.nodes[0].ranker_mut().weights =
                    (1..=3).map(key).zip(published([1, 1, 2])).collect();
                for i in 1..=3 {
                    net.nodes[i].add_address(contact(0));
                    net.run();
                }
                let peers = net.peers(0);
                assert!(peers.contains(&3), "{peers:?}");
                (1..=2).find(|i| !peers.contains(i)).expect("one dropped")
            })
            .collect();
        assert_eq!(dropped, BTreeSet::from([1, 2]));
    }

    #[test]
    fn a_closed_node_turns_away_a_caller_no_heavier_than_its_lightest_peer() {
        let net = crowded(published([3, 1, 1]));
        assert_eq!(net.peers(0), [1, 2]);
        assert!(!net.peers(3).contains(&0));
    }

    #[test]
    fn a_measured_weight_counts_as_a_published_one() {
        let net = crowded([
            Weight::Published(3),
            Weight::Published(1),
            Weight::Measured(2),
        ]);
        assert_eq!(net.peers(0), [1, 3]);
    }

    #[test]
    fn a_node_dials_its_target_beside_its_known_peers() {
        let mut net = Net::new(&[1, 8, 8]);
        net.nodes[0]
            .ranker_mut()
            .weights
            .insert(key(1), Weight::Known);
        net.nodes[0].add_address(contact(1));
        net.nodes[0].add_address(contact(2));
        net.run();
        assert_eq!(net.peers(0), [1, 2]);
    }

    #[test]
    fn links_to_known_nodes_count_toward_no_limit() {
        // Node 1 is known and weighs nothing, so neither a heavier caller displaces it nor does it fill a place.
        let net = crowded([Weight::Known, Weight::Published(1), Weight::Published(2)]);
        assert_eq!(net.peers(0), [1, 2, 3]);
        assert_eq!(net.nodes[0].state(), State::Closed);
    }

    /// Nodes 0, 1 and 2 in a closed chain, their regions pulled, and node 3 calling node 0.
    fn closed_chain() -> Net {
        let mut net = Net::new(&[1, 2, 1, 8]);
        net.nodes[0].add_address(contact(1));
        net.nodes[2].add_address(contact(1));
        net.run();
        net.tick(Duration::ZERO);
        net.nodes[3].add_address(contact(0));
        net.run();
        net
    }

    #[test]
    fn closed_all_around_the_caller_is_referred_to_the_edge_first() {
        let net = closed_chain();
        assert_eq!(net.dials_from(3), [0, 2, 1]);
        assert_eq!(net.peers(3), []);
    }

    #[test]
    fn a_caller_turned_away_everywhere_retries_the_oldest_on_a_tick() {
        let mut net = closed_chain();
        net.nodes[3].tick(Duration::from_secs(1));
        net.run();
        assert_eq!(net.dials_from(3), [0, 2, 1, 0]);
    }

    #[test]
    fn only_nodes_that_are_not_open_ask_and_again_before_records_age() {
        let mut net = Net::new(&[1, 8]);
        net.nodes[1].add_address(contact(0));
        net.run();
        net.tick(Duration::ZERO);
        assert_eq!(net.requests, [1, 0]);
        net.tick(
            (REGION_AGE / 2)
                .checked_sub(Duration::from_millis(1))
                .expect("positive"),
        );
        assert_eq!(net.requests, [1, 0]);
        net.tick(REGION_AGE / 2);
        assert_eq!(net.requests, [2, 0]);
    }

    /// The addresses a node asks to dial, with the links, until it asks nothing more.
    fn opens(node: &mut TestNode) -> Vec<(LinkId, SocketAddr)> {
        core::iter::from_fn(|| node.poll())
            .filter_map(|output| match output {
                Output::Open { link, address, .. } => Some((link, address)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_referral_is_dialed_one_by_one_until_a_node_keeps_the_link() {
        let mut node = node(3, 2, 8);
        node.add_address(contact(0));
        let [(link, _)] = opens(&mut node)[..] else {
            panic!("dials one")
        };
        node.received(link, HANDSHAKE, &VERSION.to_le_bytes());
        let referral: Vec<Record> = [1, 2].map(|i| record(i, State::Open, &[0])).into();
        let mut message = vec![REGION_ANSWER];
        encode_records(&mut message, &referral);
        node.received(link, REGION, &message);
        node.closed(link);
        let dialed = opens(&mut node);
        let addresses: Vec<SocketAddr> = dialed.iter().map(|&(_, address)| address).collect();
        assert_eq!(addresses, [address(1)]);
        node.closed(dialed[0].0);
        let addresses: Vec<SocketAddr> = opens(&mut node).iter().map(|&(_, a)| a).collect();
        assert_eq!(addresses, [address(2)]);
    }

    /// A referral to these nodes, open, on `link`.
    fn refer(node: &mut TestNode, link: LinkId, to: &[usize]) {
        let referral: Vec<Record> = to.iter().map(|&i| record(i, State::Open, &[])).collect();
        let mut message = vec![REGION_ANSWER];
        encode_records(&mut message, &referral);
        node.received(link, HANDSHAKE, &VERSION.to_le_bytes());
        node.received(link, REGION, &message);
        node.closed(link);
    }

    #[test]
    fn a_referral_met_on_a_referral_is_followed_first_and_one_node_at_a_time() {
        let mut node = node(9, 1, 8);
        node.add_address(contact(0));
        let [(link, _)] = opens(&mut node)[..] else {
            panic!("dials one")
        };
        refer(&mut node, link, &[1, 2]);
        let [(link, _)] = opens(&mut node)[..] else {
            panic!("dials one")
        };
        refer(&mut node, link, &[3, 4]);
        let mut dialed = Vec::new();
        while let [(link, address)] = opens(&mut node)[..] {
            dialed.push(address);
            node.closed(link);
        }
        assert_eq!(dialed, [3, 4, 2].map(address));
    }

    #[test]
    fn a_referral_is_not_dialed_at_the_target() {
        let mut node = node(9, 1, 8);
        node.add_address(contact(0));
        let [(link, _)] = opens(&mut node)[..] else {
            panic!("dials one")
        };
        node.received(link, HANDSHAKE, &VERSION.to_le_bytes());
        let mut own = vec![REGION_ANSWER];
        encode_records(&mut own, &[record(0, State::Open, &[9])]);
        node.received(link, REGION, &own);
        let caller = node.accept();
        node.received(caller, HANDSHAKE, &hello(9, 5, Some(address(5))));
        refer(&mut node, caller, &[1, 2]);
        assert_eq!(opens(&mut node), []);
    }

    /// Node 9 at its target of one, holding a link to node 0, at 0.
    fn at_target() -> TestNode {
        let mut node = node(9, 1, 8);
        node.tick(Duration::ZERO);
        node.add_address(contact(0));
        let [(link, _)] = opens(&mut node)[..] else {
            panic!("dials one")
        };
        node.received(link, HANDSHAKE, &VERSION.to_le_bytes());
        let mut own = vec![REGION_ANSWER];
        encode_records(&mut own, &[record(0, State::Open, &[9])]);
        node.received(link, REGION, &own);
        node
    }

    /// Ticks `node` every second up to `now`, and at `now`, its peers pinging it before each tick, as live peers do
    /// (NW-9).
    fn heard_until(node: &mut TestNode, now: Duration) {
        let mut at = node.now().unwrap_or_default();
        while at < now {
            at = (at + Duration::from_secs(1)).min(now);
            let links: Vec<LinkId> = node.links.keys().copied().collect();
            for link in links {
                node.received(link, NEWS, &[PING]);
            }
            node.tick(at);
        }
    }

    /// Node 9 referred by caller `i` to `to`.
    fn referred_by(node: &mut TestNode, i: usize, to: &[usize]) {
        let caller = node.accept();
        node.received(caller, HANDSHAKE, &hello(9, i, Some(address(i))));
        refer(node, caller, to);
    }

    #[test]
    fn a_node_referred_again_to_nodes_it_is_to_dial_queues_each_once() {
        let mut node = at_target();
        referred_by(&mut node, 5, &[1, 2]);
        referred_by(&mut node, 6, &[2, 1, 3]);
        assert_eq!(node.queued(), 3);
    }

    #[test]
    fn a_referral_is_dropped_once_it_brought_no_node_for_refer_age() {
        let mut node = at_target();
        referred_by(&mut node, 5, &[1, 2]);
        heard_until(&mut node, REFER_AGE);
        assert_eq!(node.queued(), 2);
        heard_until(&mut node, REFER_AGE + Duration::from_nanos(1));
        assert_eq!(node.queued(), 0);
    }

    /// Node 0, seeded with `seed`, burdened by the calls of nodes 1, 2 and 3 above its target of two, weighing them
    /// 3, 1 and 2, and dialing on above its target only after an hour; ticked at 0.
    fn dropping(seed: u64) -> Net {
        let mut net = Net::new(&[8, 8, 8, 8]);
        let config = Config {
            burdened_above: 2,
            dial_every: Duration::from_secs(3600),
            ..Config::new(2, 8)
        };
        net.nodes[0] = Node::new(
            Addresses::from(Some(address(0))),
            config,
            Plain(key(0)),
            Notes::default(),
            rng(seed),
        );
        net.nodes[0].ranker_mut().weights = (1..=3).map(key).zip(published([3, 1, 2])).collect();
        for i in 1..=3 {
            net.nodes[i].add_address(contact(0));
            net.run();
        }
        assert_eq!(
            (net.peers(0), net.nodes[0].state()),
            (vec![1, 2, 3], State::Burdened)
        );
        net.tick(Duration::ZERO);
        net
    }

    #[test]
    fn a_loaded_node_drops_its_lowest_ranked_peer_now_and_then_and_refers_it() {
        let mut net = dropping(0);
        net.tick(
            (DROP_EVERY / 2)
                .checked_sub(Duration::from_millis(1))
                .expect("positive"),
        );
        assert_eq!(net.peers(0), [1, 2, 3]);
        // Node 2 weighs least, though it is open: node 0 drops it, and it dials a node of the referral.
        net.tick(DROP_EVERY * 3 / 2);
        assert_eq!(net.peers(0), [1, 3]);
        assert_eq!(net.nodes[0].state(), State::Open);
        assert_ne!(net.peers(2), []);
        // An open node drops none.
        net.tick(DROP_EVERY * 10);
        assert_eq!(net.peers(0), [1, 3]);
    }

    #[test]
    fn a_node_at_its_target_dials_on_now_and_then() {
        let mut net = Net::new(&[1, 8, 8]);
        net.nodes[0] = Node::new(
            Addresses::from(Some(address(0))),
            Config::new(1, 8),
            Plain(key(0)),
            Notes::default(),
            rng(0),
        );
        net.nodes[0].add_address(contact(1));
        net.run();
        net.nodes[0].add_address(contact(2));
        net.run();
        assert_eq!(net.peers(0), [1]);
        net.tick(Duration::ZERO);
        net.tick(
            (DIAL_EVERY / 2)
                .checked_sub(Duration::from_millis(1))
                .expect("positive"),
        );
        assert_eq!(net.peers(0), [1]);
        net.tick(DIAL_EVERY * 3 / 2);
        assert_eq!(net.peers(0), [1, 2]);
    }

    #[test]
    fn above_its_target_a_node_dials_whom_its_ranker_picks() {
        let mut net = Net::new(&[1, 8, 8, 8]);
        net.nodes[0] = Node::new(
            Addresses::from(Some(address(0))),
            Config::new(1, 8),
            Plain(key(0)),
            Notes::default(),
            rng(0),
        );
        net.nodes[0].add_address(contact(1));
        net.run();
        net.nodes[0].add_address(contact(2));
        net.nodes[0].ranker_mut().contacts = vec![contact(3)];
        net.nodes[0].ranker_mut().pick = Pick::Nobody;
        net.tick(Duration::ZERO);
        net.tick(DIAL_EVERY * 3 / 2);
        assert_eq!(net.peers(0), [1]);
        net.nodes[0].ranker_mut().pick = Pick::Node(key(3));
        net.tick(DIAL_EVERY * 3);
        assert_eq!(net.peers(0), [1, 3]);
    }

    /// Node 0, its target two links of eight and burdened above one, linked to nodes 1 and 2 weighing 3 and 1, with
    /// node 3 in its table weighing `third`, picked to dial on, and dropping a peer only after an hour; ticked at 0.
    fn reserving(third: Weight) -> Net {
        let mut net = Net::new(&[8, 8, 8, 8]);
        let config = Config {
            burdened_above: 1,
            drop_every: Duration::from_secs(3600),
            ..Config::new(2, 8)
        };
        net.nodes[0] = Node::new(
            Addresses::from(Some(address(0))),
            config,
            Plain(key(0)),
            Notes::default(),
            rng(0),
        );
        let ranker = net.nodes[0].ranker_mut();
        ranker.weights = (1..=3)
            .map(key)
            .zip([Weight::Published(3), Weight::Published(1), third])
            .collect();
        ranker.pick = Pick::Node(key(3));
        for i in 1..=2 {
            net.nodes[i].add_address(contact(0));
            net.run();
        }
        net.nodes[0].ranker_mut().contacts = vec![contact(3)];
        net.tick(Duration::ZERO);
        assert_eq!(net.nodes[0].state(), State::Burdened);
        net
    }

    #[test]
    fn a_burdened_node_turns_away_a_caller_no_better_than_its_lowest_peer() {
        let mut net = reserving(Weight::Published(1));
        net.nodes[3].add_address(contact(0));
        net.run();
        assert_eq!(net.peers(0), [1, 2]);
        assert!(!net.peers(3).contains(&0));
    }

    #[test]
    fn a_burdened_node_takes_a_caller_better_than_its_lowest_peer_and_drops_none_for_it() {
        let mut net = reserving(Weight::Published(2));
        net.nodes[3].add_address(contact(0));
        net.run();
        assert_eq!(net.peers(0), [1, 2, 3]);
    }

    #[test]
    fn a_burdened_node_dials_on_whomever_its_ranker_picks_and_drops_none_for_it() {
        let mut net = reserving(Weight::Published(0));
        net.tick(DIAL_EVERY * 3 / 2);
        assert_eq!(net.dials_from(0), [3]);
        assert_eq!(net.peers(0), [1, 2, 3]);
    }

    /// Node 0, closed at two links, to nodes 1 and 2 weighing 3 and 1, with node 3 in its table weighing `third`,
    /// picked to dial on, and dropping a peer only after an hour; ticked at 0.
    fn closed_dialing(third: Weight) -> Net {
        let mut net = Net::new(&[2, 8, 8, 8]);
        net.nodes[0] = Node::new(
            Addresses::from(Some(address(0))),
            Config {
                drop_every: Duration::from_secs(3600),
                ..Config::new(2, 2)
            },
            Plain(key(0)),
            Notes::default(),
            rng(0),
        );
        let ranker = net.nodes[0].ranker_mut();
        ranker.weights = (1..=3)
            .map(key)
            .zip([Weight::Published(3), Weight::Published(1), third])
            .collect();
        ranker.pick = Pick::Node(key(3));
        for i in 1..=2 {
            net.nodes[i].add_address(contact(0));
            net.run();
        }
        net.nodes[0].ranker_mut().contacts = vec![contact(3)];
        net.tick(Duration::ZERO);
        assert_eq!(net.nodes[0].state(), State::Closed);
        net
    }

    #[test]
    fn a_closed_node_drops_its_lowest_peer_to_dial_whomever_its_ranker_picks() {
        let mut net = closed_dialing(Weight::Published(0));
        net.tick(DIAL_EVERY * 3 / 2);
        assert_eq!(net.dials_from(0), [3]);
        assert_eq!(net.peers(0), [1, 3]);
        assert_eq!(net.nodes[0].state(), State::Closed);
    }

    #[test]
    fn a_closed_node_asked_to_dial_drops_its_lowest_peer_for_it() {
        let mut net = closed_dialing(Weight::Published(0));
        net.nodes[0].call_now(contact(3));
        net.run();
        assert_eq!(net.dials_from(0), [3]);
        assert_eq!(net.peers(0), [1, 3]);
    }

    #[test]
    fn a_burdened_node_asked_to_dial_drops_none_for_it() {
        let mut net = reserving(Weight::Published(0));
        net.nodes[0].call_now(contact(3));
        net.run();
        assert_eq!(net.dials_from(0), [3]);
        assert_eq!(net.peers(0), [1, 2, 3]);
    }

    #[test]
    fn a_node_asked_to_dial_a_peer_or_itself_dials_none() {
        let mut net = closed_dialing(Weight::Published(0));
        net.nodes[0].call_now(contact(1));
        net.nodes[0].call_now(contact(0));
        net.run();
        assert_eq!(net.dials_from(0), []);
        assert_eq!(net.peers(0), [1, 2]);
    }

    #[test]
    fn nodes_drop_at_random_times() {
        let step = Duration::from_millis(100);
        let times: BTreeSet<u32> = (0..8)
            .map(|seed| {
                let mut net = dropping(seed);
                (1..=150)
                    .find(|&i| {
                        net.tick(step * i);
                        net.peers(0) == [1, 3]
                    })
                    .expect("drops")
            })
            .collect();
        assert!(times.len() > 1, "all dropped at {times:?}");
    }

    #[test]
    fn a_node_never_ticked_is_due_at_once() {
        assert_eq!(node(0, 1, 1).next_due(), Duration::ZERO);
    }

    #[test]
    fn a_node_closed_by_what_its_tick_dials_is_due_at_once_until_ticked_again() {
        let mut net = Net::new(&[1, 8]);
        net.nodes[0].ranker_mut().contacts = vec![contact(1)];
        net.nodes[0].tick(Duration::ZERO);
        net.run();
        assert_eq!(
            (net.peers(0), net.nodes[0].state()),
            (vec![1], State::Closed)
        );
        assert_eq!(net.nodes[0].next_due(), Duration::ZERO);
        net.nodes[0].tick(Duration::ZERO);
        assert!(net.nodes[0].next_due() > Duration::ZERO);
    }

    #[test]
    fn a_node_ticked_only_when_due_drops_when_it_is_due_and_not_before() {
        for seed in 0..8 {
            let mut net = dropping(seed);
            let mut now = Duration::ZERO;
            let dropped_at = loop {
                let due = net.wake(0, now);
                if net.peers(0) == [1, 3] {
                    break now;
                }
                assert!(due <= DROP_EVERY * 3 / 2, "never dropped");
                now = due;
            };
            assert!(dropped_at > Duration::ZERO);
            let mut early = dropping(seed);
            early.tick(
                dropped_at
                    .checked_sub(Duration::from_nanos(1))
                    .expect("dropped after zero"),
            );
            assert_eq!(early.peers(0), [1, 2, 3], "seed {seed}");
        }
    }

    #[test]
    fn a_node_is_due_no_later_than_its_next_trim_ask_and_dial() {
        let mut net = Net::new(&[1, 8, 8]);
        net.nodes[0] = Node::new(
            Addresses::from(Some(address(0))),
            Config::new(1, 8),
            Plain(key(0)),
            Notes::default(),
            rng(0),
        );
        net.nodes[0].add_address(contact(1));
        net.nodes[0].add_address(contact(2));
        net.run();
        let mut now = Duration::ZERO;
        while now < DIAL_EVERY * 3 / 2 && net.peers(0) != [1, 2] {
            let due = net.wake(0, now);
            assert!(
                due <= now + TRIM_EVERY,
                "due at {due:?} after a tick at {now:?}"
            );
            now = due;
        }
        assert_eq!(net.peers(0), [1, 2], "never dialed on");
        assert_eq!(net.requests[0], 0, "an open node asks nothing");
    }

    #[test]
    fn a_node_that_does_not_refer_turns_callers_away_with_nothing() {
        let mut net = Net::new(&[1, 8, 8]);
        let config = Config {
            refers: false,
            ..Config::new(1, 1)
        };
        net.nodes[0] = Node::new(
            Addresses::from(Some(address(0))),
            config,
            Plain(key(0)),
            Notes::default(),
            rng(0),
        );
        net.nodes[1].add_address(contact(0));
        net.run();
        net.nodes[2].add_address(contact(0));
        net.run();
        assert_eq!((net.peers(2), net.nodes[2].addresses()), (vec![], &[][..]));
    }

    /// Nodes 0 and 1 linked, and the link of node 0, which node 1 dialed.
    fn pair() -> (Net, LinkId) {
        pair_among(&[8, 8])
    }

    /// Nodes of `max_links`, with 0 and 1 linked as in [`pair`].
    fn pair_among(max_links: &[usize]) -> (Net, LinkId) {
        let mut net = Net::new(max_links);
        net.nodes[1].add_address(contact(0));
        net.run();
        let (&(_, link), _) = net
            .ends
            .iter()
            .find(|&(&(from, _), _)| from == 0)
            .expect("linked");
        (net, link)
    }

    /// The other end of node 0's link in a [`pair`]: node 1's link.
    fn other_end(net: &Net, link: LinkId) -> LinkId {
        net.ends[&(0, link)].1
    }

    #[test]
    fn the_links_shaken_hands_on_are_listed_until_closed() {
        let (mut net, link) = pair();
        assert_eq!(net.nodes[0].linked().collect::<Vec<_>>(), [link]);
        net.nodes[0].disconnect(link);
        net.run();
        assert_eq!(net.nodes[0].linked().count(), 0);
    }

    #[test]
    fn a_node_does_not_dial_at_once_the_peer_that_dialed_it_and_it_disconnected() {
        let (mut net, link) = pair();
        net.nodes[0].disconnect(link);
        net.run();
        assert_eq!(net.dials_from(0), []);
    }

    #[test]
    fn a_node_does_not_dial_again_at_once_the_peer_it_dialed_and_disconnected() {
        let (mut net, link) = pair();
        let dialed = other_end(&net, link);
        net.nodes[1].disconnect(dialed);
        net.run();
        assert_eq!(net.dials_from(1), [0]);
    }

    #[test]
    fn a_peer_told_goodbye_does_not_dial_back_at_once() {
        let (mut net, link) = pair();
        net.nodes[0].disconnect(link);
        net.run();
        assert_eq!(net.dials_from(1), [0]);
    }

    /// Nodes 0 and 1 linked, node 1 having dialed, then node 0 disconnected, and nodes 1 and 2 linked, node 1 having
    /// dialed.
    fn disconnected_then_linked_on() -> Net {
        let (mut net, link) = pair_among(&[8, 8, 8]);
        net.nodes[0].disconnect(link);
        net.run();
        net.nodes[1].add_address(contact(2));
        net.run();
        net
    }

    #[test]
    fn a_peer_told_goodbye_tries_again_once_another_node_accepts_it_and_is_refused() {
        let net = disconnected_then_linked_on();
        assert_eq!(net.dials_from(1), [0, 2, 0]);
        assert_eq!(net.peers(0), []);
    }

    #[test]
    fn a_node_holds_off_a_peer_it_disconnected_after_another_accepts_it() {
        let mut net = disconnected_then_linked_on();
        net.nodes[0].add_address(contact(2));
        net.run();
        assert_eq!(net.dials_from(0), [2]);
    }

    #[test]
    fn a_node_takes_a_peer_it_disconnected_back_after_the_region_age() {
        let (mut net, link) = pair();
        net.nodes[0].disconnect(link);
        net.run();
        net.tick(
            REGION_AGE
                .checked_sub(Duration::from_millis(1))
                .expect("positive"),
        );
        assert_eq!(net.peers(0), []);
        net.tick(REGION_AGE);
        assert_eq!(net.peers(0), [1]);
    }

    #[test]
    fn a_node_dials_a_peer_it_disconnected_again_at_its_callers_word() {
        let (mut net, link) = pair();
        net.nodes[0].disconnect(link);
        net.run();
        net.nodes[0].add_address(contact(1));
        net.run();
        assert_eq!(net.peers(0), [1]);
    }

    #[test]
    fn what_one_side_seals_the_other_opens_with_the_same_nonce_only() {
        let (mut net, link) = pair();
        let other = other_end(&net, link);
        let sealed = net.nodes[0].seal(link, 1, 0, b"vote").expect("seals");
        assert_eq!(net.nodes[1].open(other, 1, 1, &sealed), None);
        assert_eq!(net.nodes[1].open(other, 2, 0, &sealed), None);
        assert_eq!(
            net.nodes[1].open(other, 1, 0, &sealed),
            Some(b"vote".to_vec())
        );
    }

    #[test]
    fn a_count_is_sealed_with_once_per_lane_and_only_upwards() {
        let (mut net, link) = pair();
        let node = &mut net.nodes[0];
        assert!(node.seal(link, 1, 0, b"a").is_ok());
        assert_eq!(node.seal(link, 1, 0, b"b"), Err(SealError::Reused));
        assert!(node.seal(link, 1, 5, b"c").is_ok());
        assert_eq!(node.seal(link, 1, 3, b"d"), Err(SealError::Reused));
        assert!(node.seal(link, 2, 0, b"e").is_ok());
        assert_eq!(
            node.seal(link, 3, 1 << 48, b"f"),
            Err(SealError::CountTooLarge)
        );
    }

    #[test]
    fn the_last_count_of_a_lane_is_never_sealed_with_so_no_nonce_is_2_to_the_64_less_one() {
        let (mut net, link) = pair();
        let node = &mut net.nodes[0];
        assert!(node.seal(link, u16::MAX, (1 << 48) - 2, b"a").is_ok());
        assert_eq!(
            node.seal(link, u16::MAX, (1 << 48) - 1, b"b"),
            Err(SealError::CountTooLarge)
        );
        assert_eq!(node.open(link, u16::MAX, (1 << 48) - 1, b"b"), None);
    }

    /// What node `i` asks for when ticked alone at `now`, carried nowhere.
    fn alone(net: &mut Net, i: usize, now: Duration) -> Vec<Output> {
        net.nodes[i].tick(now);
        std::iter::from_fn(|| net.nodes[i].poll()).collect()
    }

    #[test]
    fn a_node_that_sent_nothing_on_a_link_for_keepalive_pings_and_the_ping_is_not_delivered() {
        let (mut net, link) = pair();
        let ping = Output::Send {
            link,
            channel: 1,
            message: vec![PING],
        };
        assert!(
            !alone(
                &mut net,
                0,
                KEEPALIVE.saturating_sub(Duration::from_millis(1))
            )
            .contains(&ping)
        );
        assert!(alone(&mut net, 0, KEEPALIVE).contains(&ping));
        let other = other_end(&net, link);
        net.nodes[1].received(other, 1, &[PING]);
        net.run();
        assert_eq!(net.delivered, []);
    }

    #[test]
    fn a_link_on_which_nothing_arrived_for_link_timeout_is_closed() {
        let (mut net, link) = pair();
        assert!(
            !alone(
                &mut net,
                0,
                LINK_TIMEOUT.saturating_sub(Duration::from_millis(1))
            )
            .contains(&Output::Close(link))
        );
        assert!(alone(&mut net, 0, LINK_TIMEOUT).contains(&Output::Close(link)));
        assert_eq!(net.nodes[0].peers().count(), 0);
    }

    #[test]
    fn a_handshake_that_brings_no_answer_for_link_timeout_is_closed() {
        let mut node = node(0, 8, 8);
        node.add_address(contact(1));
        node.tick(Duration::ZERO);
        let link = std::iter::from_fn(|| node.poll())
            .find_map(|output| match output {
                Output::Open { link, .. } => Some(link),
                _ => None,
            })
            .expect("dials");
        node.tick(LINK_TIMEOUT);
        assert!(std::iter::from_fn(|| node.poll()).any(|output| output == Output::Close(link)));
    }

    /// What a node asks, up to and including closing `link`: what follows, as dialing again, is not the test's.
    fn until_closed(mut poll: impl FnMut() -> Option<Output>, link: LinkId) -> Vec<Output> {
        let mut outputs = Vec::new();
        while let Some(output) = poll() {
            let last = output == Output::Close(link);
            outputs.push(output);
            if last {
                break;
            }
        }
        outputs
    }

    #[test]
    fn a_link_closed_at_the_callers_word_says_goodbye_last() {
        let (mut net, link) = pair();
        net.nodes[0].disconnect(link);
        let outputs = until_closed(|| net.nodes[0].poll(), link);
        assert_eq!(
            outputs,
            [
                Output::Send {
                    link,
                    channel: REGION,
                    message: vec![GOODBYE],
                },
                Output::Close(link),
            ]
        );
        assert_eq!(net.nodes[0].peers().count(), 0);
    }

    #[test]
    fn a_goodbye_closes_the_link_at_once_and_nothing_is_said_back() {
        let (mut net, link) = pair();
        let other = other_end(&net, link);
        net.nodes[1].received(other, REGION, &[GOODBYE]);
        let outputs = until_closed(|| net.nodes[1].poll(), other);
        assert_eq!(outputs, [Output::Close(other)]);
        assert_eq!(net.nodes[1].peers().count(), 0);
    }

    #[test]
    fn a_link_that_timed_out_says_goodbye_before_it_closes() {
        let (mut net, link) = pair();
        let outputs = alone(&mut net, 0, LINK_TIMEOUT);
        let goodbye = outputs.iter().position(|output| {
            *output
                == Output::Send {
                    link,
                    channel: REGION,
                    message: vec![GOODBYE],
                }
        });
        let close = outputs
            .iter()
            .position(|output| *output == Output::Close(link));
        assert!(
            matches!((goodbye, close), (Some(g), Some(c)) if g < c),
            "{outputs:?}"
        );
    }

    #[test]
    fn a_dropped_peer_gets_its_referral_then_a_goodbye() {
        let (mut net, link) = pair();
        net.nodes[0].config.refers = true;
        net.nodes[0].drop_peer();
        let outputs: Vec<Output> = std::iter::from_fn(|| net.nodes[0].poll()).collect();
        let [
            Output::Send {
                channel: REGION,
                message: referral,
                ..
            },
            Output::Send {
                channel: REGION,
                message: goodbye,
                ..
            },
            Output::Close(closed),
        ] = &outputs[..]
        else {
            panic!("{outputs:?}");
        };
        assert_eq!(referral[0], REGION_ANSWER);
        assert_eq!(goodbye, &[GOODBYE]);
        assert_eq!(*closed, link);
    }

    #[test]
    fn a_handshake_that_never_finished_closes_without_a_goodbye() {
        let mut node = node(0, 8, 8);
        node.add_address(contact(1));
        node.tick(Duration::ZERO);
        let link = std::iter::from_fn(|| node.poll())
            .find_map(|output| match output {
                Output::Open { link, .. } => Some(link),
                _ => None,
            })
            .expect("dials");
        node.disconnect(link);
        let outputs: Vec<Output> = until_closed(|| node.poll(), link)
            .into_iter()
            .filter(|output| {
                !matches!(
                    output,
                    Output::Send {
                        channel: HANDSHAKE,
                        ..
                    }
                )
            })
            .collect();
        assert_eq!(outputs, [Output::Close(link)]);
    }

    #[test]
    fn the_status_goes_first_on_every_new_link_and_not_to_peers_up_already() {
        let mut net = Net::new(&[8, 8, 8]);
        net.nodes[0].set_status(vec![6, 1, 2, 3]);
        net.nodes[1].add_address(contact(0));
        net.run();
        let status: Vec<(usize, u8, Vec<u8>)> = net
            .delivered
            .iter()
            .map(|(i, _, channel, message)| (*i, *channel, message.clone()))
            .collect();
        assert_eq!(status, [(1, NEWS, vec![6, 1, 2, 3])]);
        net.nodes[0].set_status(vec![6, 4]);
        net.run();
        assert_eq!(net.delivered.len(), 1, "a new status waits for new links");
        net.nodes[2].add_address(contact(0));
        net.run();
        let (i, _, channel, message) = net.delivered.last().expect("delivered");
        assert_eq!((*i, *channel, &message[..]), (2, NEWS, &[6, 4][..]));
        assert_eq!(net.delivered.len(), 2);
    }

    #[test]
    fn pings_keep_a_quiet_link_up() {
        let (mut net, _) = pair();
        for second in 0..=60 {
            net.tick(Duration::from_secs(second));
        }
        assert_eq!((net.peers(0), net.peers(1)), (vec![1], vec![0]));
    }

    #[test]
    fn a_node_is_due_by_its_next_ping_and_link_timeout() {
        let (mut net, _) = pair();
        net.nodes[0].tick(Duration::ZERO);
        assert!(net.nodes[0].next_due() <= KEEPALIVE);
    }

    #[test]
    fn a_unit_longer_than_noise_allows_is_not_sealed() {
        let (mut net, link) = pair();
        let node = &mut net.nodes[0];
        let longest = vec![0; MAX_SEALED - Clear::OVERHEAD];
        assert_eq!(
            node.seal(link, 1, 0, &[&longest[..], &[0]].concat()),
            Err(SealError::TooLong)
        );
        assert_eq!(
            node.seal(link, 1, 0, &longest).map(|sealed| sealed.len()),
            Ok(MAX_SEALED)
        );
    }

    #[test]
    fn only_a_link_through_its_handshake_seals() {
        let mut node = node(0, 8, 8);
        let link = node.accept();
        assert_eq!(node.seal(link, 1, 0, b"a"), Err(SealError::NoSession));
        assert_eq!(node.seal(99, 1, 0, b"a"), Err(SealError::NoSession));
        assert_eq!(node.open(link, 1, 0, b"a"), None);
    }

    /// A region answer of closed nodes 2 up to `last`, each a peer of node 1.
    fn closed_records(last: usize) -> Vec<u8> {
        let records: Vec<Record> = (2..=last).map(|i| record(i, State::Closed, &[1])).collect();
        let mut message = vec![REGION_ANSWER];
        encode_records(&mut message, &records);
        message
    }

    #[test]
    fn a_node_holds_more_than_its_region_until_a_tick_but_answers_with_its_region() {
        let (mut net, link) = pair();
        net.nodes[0].received(link, REGION, &closed_records(REGION_SIZE + 10));
        assert!(net.nodes[0].region.len() > REGION_SIZE);
        net.nodes[0].received(link, REGION, &[REGION_REQUEST]);
        let answer = core::iter::from_fn(|| net.nodes[0].poll())
            .find_map(|output| match output {
                Output::Send {
                    channel: REGION,
                    message,
                    ..
                } if message.first() == Some(&REGION_ANSWER) => decode_records(&message[1..]),
                _ => None,
            })
            .expect("answers");
        assert_eq!(answer.len(), REGION_SIZE);
        assert_eq!(answer[0].key, key(0));
        net.nodes[0].tick(Duration::ZERO);
        assert_eq!(net.nodes[0].region.len(), REGION_SIZE);
    }

    #[test]
    fn a_dangerously_large_region_is_trimmed_at_once() {
        let (mut net, link) = pair();
        net.nodes[0].received(link, REGION, &closed_records(4 * REGION_SIZE + 10));
        assert_eq!(net.nodes[0].region.len(), REGION_SIZE);
    }

    #[test]
    fn a_node_knows_the_time_of_its_latest_tick() {
        let mut node = node(0, 8, 8);
        assert_eq!(node.now(), None);
        node.tick(Duration::from_millis(5));
        node.tick(Duration::from_millis(7));
        assert_eq!(node.now(), Some(Duration::from_millis(7)));
    }

    #[test]
    fn a_caller_without_our_version_is_closed() {
        let mut node = node(0, 8, 8);
        let link = node.accept();
        let ((), hello) = Plain(key(1)).initiate(&key(0), &[1, 2, 0]);
        node.received(link, HANDSHAKE, &hello);
        assert_eq!(node.poll(), Some(Output::Close(link)));
    }

    #[test]
    fn the_handshake_payloads_are_the_versions_and_the_address_if_the_node_accepts_links() {
        let open = node(0, 8, 8);
        let mut payload = vec![1];
        payload.extend(VERSION.to_le_bytes());
        payload.extend(encode_addresses(Addresses::from(address(0))));
        assert_eq!(open.initiator_payload(), payload);
        assert_eq!(open.responder_payload(), payload[1..]);
        let mut net = Net::new(&[8]);
        net.behind(0, Outside::Cone);
        payload[3..].fill(0);
        assert_eq!(net.nodes[0].initiator_payload(), payload);
        assert_eq!(net.nodes[0].responder_payload(), payload[1..]);
    }

    #[test]
    fn a_dial_names_the_key_and_over_a_transport_that_shakes_hands_sends_nothing() {
        let mut node = node(0, 8, 8);
        node.shake_in_transport();
        node.add_address(contact(1));
        let Some(Output::Open {
            link,
            address: to,
            key,
        }) = node.poll()
        else {
            panic!("no dial");
        };
        assert_eq!((to, key), (address(1), contact(1).key));
        assert_eq!(node.poll(), None);
        node.shaken(link, key, &node.responder_payload());
        assert_eq!(node.peers().collect::<Vec<_>>(), [contact(1).key]);
    }

    #[test]
    fn what_the_transport_sent_to_a_peer_is_told_to_the_ranker() {
        let mut node = node(0, 8, 8);
        node.shake_in_transport();
        node.add_address(contact(1));
        let Some(Output::Open { link, key, .. }) = node.poll() else {
            panic!("no dial");
        };
        node.sent(link, 300, Duration::from_millis(7));
        node.shaken(link, key, &node.responder_payload());
        node.sent(link, 300, Duration::from_millis(7));
        node.sent(link + 1, 300, Duration::from_millis(7));
        let sent = Seen::Sent {
            peer: key,
            bytes: 300,
            waited: Duration::from_millis(7),
        };
        assert_eq!(node.ranker().seen, [Seen::Up(key), sent]);
    }

    #[test]
    fn nodes_whose_transport_shakes_hands_become_peers() {
        let mut net = Net::shaking(&[8, 8]);
        net.nodes[0].add_address(contact(1));
        net.run();
        assert_eq!((net.peers(0), net.peers(1)), (vec![1], vec![0]));
        assert_eq!(net.nodes[0].ranker().seen, [Seen::Up(key(1))]);
        assert_eq!(net.nodes[1].ranker().seen, [Seen::Up(key(0))]);
    }

    #[test]
    fn nodes_whose_transport_shakes_hands_dialing_each_other_at_once_keep_one_link() {
        for max in [1, 8] {
            let mut net = Net::shaking(&[max, max]);
            net.nodes[0].add_address(contact(1));
            net.nodes[1].add_address(contact(0));
            net.run();
            assert_eq!((net.peers(0), net.peers(1)), (vec![1], vec![0]), "{max}");
            assert_eq!(net.ends.len(), 2, "{max}");
        }
    }

    #[test]
    fn a_transport_handshake_with_another_key_or_version_closes_the_link() {
        let mut dialer = node(0, 8, 8);
        dialer.shake_in_transport();
        dialer.add_address(contact(1));
        dialer.add_address(contact(2));
        let mut links = Vec::new();
        while let Some(output) = dialer.poll() {
            if let Output::Open { link, .. } = output {
                links.push(link);
            }
        }
        let [one, two] = links[..] else {
            panic!("dialed {links:?}");
        };
        dialer.shaken(one, key(3), &node(1, 8, 8).responder_payload());
        dialer.shaken(two, key(2), &[2, 0]);
        assert_eq!(dialer.poll(), Some(Output::Close(one)));
        assert_eq!(dialer.poll(), Some(Output::Close(two)));
        assert_eq!(dialer.peers().count(), 0);

        let mut node = node(0, 8, 8);
        node.shake_in_transport();
        let link = node.accept_shaken(address(1), key(1), &[1, 2, 0]);
        assert_eq!(node.poll(), Some(Output::Close(link)));
        assert_eq!(node.peers().count(), 0);
    }

    #[test]
    fn a_dial_to_the_wrong_key_over_a_transport_that_shakes_hands_is_refused() {
        let mut net = Net::shaking(&[8, 8]);
        net.nodes[0].add_address(Contact {
            addresses: Addresses::from(address(1)),
            key: key(2),
        });
        net.run();
        assert_eq!((net.peers(0), net.peers(1)), (vec![], vec![]));
        assert_eq!(net.nodes[0].addresses(), []);
    }

    #[test]
    fn a_full_node_whose_transport_shakes_hands_refers_the_caller_to_its_peers() {
        let mut net = Net::shaking(&[1, 8, 8]);
        net.nodes[1].add_address(contact(0));
        net.run();
        net.nodes[2].add_address(contact(0));
        net.run();
        assert_eq!(
            (net.peers(0), net.peers(1), net.peers(2)),
            (vec![1], vec![0, 2], vec![1])
        );
        assert_eq!(net.nodes[2].addresses(), [contact(1)]);
    }

    #[test]
    fn a_closed_node_whose_transport_shakes_hands_punches_a_caller_through_to_a_peer_behind_a_nat()
    {
        for caller in [Outside::Public, Outside::Cone] {
            let net = fringe_on(Net::shaking(&[1, 8, 8, 1]), Outside::Cone, caller);
            assert_eq!(net.peers(3), [1], "{caller:?}");
            assert_eq!(net.peers(1), [0, 2, 3], "{caller:?}");
            assert!(net.dials_from(1).contains(&3), "{caller:?}");
        }
    }

    #[test]
    fn messages_on_channels_the_node_does_not_keep_go_to_the_caller() {
        let (mut net, link) = pair();
        net.nodes[1].relay(1, b"message", None);
        net.run();
        assert_eq!(net.delivered, [(0, link, 1, b"message".to_vec())]);
    }

    #[test]
    fn a_relay_skips_the_link_it_is_told_to() {
        let mut net = Net::new(&[8, 8, 8]);
        net.nodes[1].add_address(contact(0));
        net.nodes[2].add_address(contact(0));
        net.run();
        assert_eq!(net.peers(0), [1, 2]);
        net.nodes[1].relay(1, b"message", None);
        net.run();
        let [(0, from, 1, message)] = &net.delivered[..] else {
            panic!("delivered {:?}", net.delivered);
        };
        let (from, message) = (*from, message.clone());
        net.nodes[0].relay(1, &message, Some(from));
        net.run();
        let reached: Vec<usize> = net.delivered.iter().map(|&(i, ..)| i).collect();
        assert_eq!(reached, [0, 2]);
    }

    #[test]
    fn a_node_relays_nothing_on_its_own_channels() {
        let (mut net, _) = pair();
        net.nodes[1].relay(HANDSHAKE, b"x", None);
        net.nodes[1].relay(REGION, &[REGION_REQUEST], None);
        assert_eq!(net.nodes[1].poll(), None);
    }

    #[test]
    fn a_relay_reaches_only_peers_that_have_shaken_hands() {
        let mut node = node(0, 8, 8);
        node.accept();
        node.relay(1, b"message", None);
        assert_eq!(node.poll(), None);
    }

    #[test]
    fn a_message_sent_to_one_peer_reaches_that_peer_alone() {
        let mut net = Net::new(&[8, 8, 8]);
        net.nodes[1].add_address(contact(0));
        net.nodes[2].add_address(contact(0));
        net.run();
        assert_eq!(net.peers(0), [1, 2]);
        net.nodes[1].relay(1, b"ask", None);
        net.run();
        let [(0, from, 1, _)] = net.delivered[..] else {
            panic!("delivered {:?}", net.delivered);
        };
        net.delivered.clear();
        net.nodes[0].send_to(from, 3, b"answer");
        net.run();
        let reached: Vec<(usize, u8, Vec<u8>)> = net
            .delivered
            .iter()
            .map(|(i, _, channel, message)| (*i, *channel, message.clone()))
            .collect();
        assert_eq!(reached, [(1, 3, b"answer".to_vec())]);
    }

    #[test]
    fn a_node_sends_to_one_peer_nothing_on_its_own_channels_or_before_the_handshake() {
        let (mut net, link) = pair();
        net.nodes[0].send_to(link, HANDSHAKE, b"x");
        net.nodes[0].send_to(link, REGION, &[REGION_REQUEST]);
        assert_eq!(net.nodes[0].poll(), None);
        let mut node = node(0, 8, 8);
        let link = node.accept();
        node.send_to(link, 1, b"message");
        assert_eq!(node.poll(), None);
    }

    /// A punch to dial node `j` at `at`.
    fn punch(j: usize, at: SocketAddr) -> Vec<u8> {
        let mut message = vec![PUNCH];
        message.extend(key(j));
        message.extend(encode_address(at));
        message
    }

    /// The record node `i` holds of node `j`, if it holds one.
    fn held(net: &Net, i: usize, j: usize) -> Option<Record> {
        net.nodes[i]
            .region
            .nearest(&key(i), &[key(j)], Duration::ZERO, &mut rng(0))
            .into_iter()
            .find(|(_, record)| record.key == key(j))
            .map(|(_, record)| record)
    }

    #[test]
    fn a_node_that_accepts_no_links_sends_its_peers_its_record_with_no_address_and_they_pass_it_on_to_nobody()
     {
        let mut net = Net::new(&[8, 8, 8]);
        net.behind(2, Outside::Symmetric);
        net.nodes[2].add_address(contact(0));
        net.nodes[1].add_address(contact(0));
        net.run();
        assert!(held(&net, 0, 2).is_some_and(|record| record.addresses.is_empty()));
        net.nodes[1].ask();
        net.run();
        assert!(held(&net, 1, 0).is_some());
        assert_eq!(held(&net, 1, 2), None);
    }

    /// Node 0, closed with one link, holds node 1, behind `nat`, which also holds node 2; node 3, behind `caller`,
    /// calls node 0.
    fn fringe(nat: Outside, caller: Outside) -> Net {
        fringe_on(Net::new(&[1, 8, 8, 1]), nat, caller)
    }

    /// A [`fringe`] of the nodes of `net`.
    fn fringe_on(mut net: Net, nat: Outside, caller: Outside) -> Net {
        net.behind(1, nat);
        if caller != Outside::Public {
            net.behind(3, caller);
        }
        net.nodes[1].add_address(contact(0));
        net.nodes[1].add_address(contact(2));
        net.run();
        net.nodes[3].add_address(contact(0));
        net.run();
        net
    }

    #[test]
    fn a_closed_node_punches_a_caller_through_to_a_peer_behind_a_nat() {
        for caller in [Outside::Public, Outside::Cone] {
            let net = fringe(Outside::Cone, caller);
            assert_eq!(net.peers(3), [1], "{caller:?}");
            assert_eq!(net.peers(1), [0, 2, 3], "{caller:?}");
            assert!(net.dials_from(1).contains(&3), "{caller:?}");
        }
    }

    #[test]
    fn a_peer_behind_a_nat_that_maps_each_destination_apart_is_referred_and_reaches_only_a_caller_that_accepts_links()
     {
        let net = fringe(Outside::Symmetric, Outside::Public);
        assert_eq!(net.peers(3), [1]);
        let net = fringe(Outside::Symmetric, Outside::Cone);
        assert!(net.dials_from(1).contains(&3));
        assert!(!net.peers(3).contains(&1));
    }

    /// Node 0, as `config` says, linked to node 1, which weighs nothing to it; nodes 6 and up weigh 1 to it. Returns
    /// the net and node 0's link to node 1.
    fn punched(config: Config) -> (Net, LinkId) {
        let mut net = Net::new(&[8, 8]);
        net.nodes[0] = Node::new(
            Addresses::from(Some(address(0))),
            config,
            Plain(key(0)),
            Notes::default(),
            rng(0),
        );
        for j in 6..10 {
            net.nodes[0]
                .ranker_mut()
                .weights
                .insert(key(j), Weight::Published(1));
        }
        net.nodes[1].add_address(contact(0));
        net.run();
        let (&(_, link), _) = net
            .ends
            .iter()
            .find(|&(&(from, _), _)| from == 0)
            .expect("linked");
        (net, link)
    }

    /// What node 0 does on the punches for nodes `to`, each at its address, sent on `link`: the addresses it dials, and
    /// those it only opens the way to.
    fn on_punches(net: &mut Net, link: LinkId, to: &[usize]) -> (Vec<SocketAddr>, Vec<SocketAddr>) {
        for &j in to {
            net.nodes[0].received(link, REGION, &punch(j, address(j)));
        }
        let (mut dialed, mut knocked) = (Vec::new(), Vec::new());
        while let Some(output) = net.nodes[0].poll() {
            match output {
                Output::Open { address, .. } => dialed.push(address),
                Output::Knock(address) => knocked.push(address),
                _ => {}
            }
        }
        (dialed, knocked)
    }

    /// The addresses node 0 dials on the punches for nodes `to`.
    fn dialed_on_punches(net: &mut Net, link: LinkId, to: &[usize]) -> Vec<SocketAddr> {
        on_punches(net, link, to).0
    }

    #[test]
    fn a_caller_is_referred_on_through_a_closed_node_behind_a_nat_to_its_peers_behind_nats() {
        // Hub 0 holds node 1, behind a NAT, which holds node 2, behind a NAT too, whom hub 0 punched through to it.
        let mut net = Net::new(&[1, 2, 8, 1]);
        net.behind(1, Outside::Cone);
        net.behind(2, Outside::Cone);
        net.nodes[1].add_address(contact(0));
        net.run();
        net.nodes[2].add_address(contact(0));
        net.run();
        assert_eq!(net.peers(1), [0, 2]);
        // Node 3, turned away by the hub, is punched through to node 1, which is closed: it opens the way and turns
        // node 3 away in turn, punching it through to node 2.
        net.nodes[3].add_address(contact(0));
        net.run();
        assert_eq!(net.peers(3), [2]);
        assert_eq!(net.dials_from(3), [0, 1, 2]);
    }

    #[test]
    fn an_open_node_dials_every_punch_but_for_itself_or_a_peer() {
        let (mut net, link) = punched(Config::new(8, 8));
        assert_eq!(
            dialed_on_punches(&mut net, link, &[0, 1, 2, 3, 4]),
            [address(2), address(3), address(4)]
        );
    }

    #[test]
    fn a_burdened_node_dials_a_punch_only_for_a_node_it_ranks_above_its_lowest_peer_and_else_opens_the_way()
     {
        let (mut net, link) = punched(burdened(8, 8));
        assert_eq!(
            on_punches(&mut net, link, &[2, 6]),
            (vec![address(6)], vec![address(2)])
        );
        assert_eq!(net.peers(0), [1]);
    }

    #[test]
    fn a_closed_node_drops_its_lowest_peer_for_a_punch_only_for_a_node_it_ranks_above_it_and_else_opens_the_way()
     {
        let (mut net, link) = punched(Config::new(1, 1));
        assert_eq!(on_punches(&mut net, link, &[2]), (vec![], vec![address(2)]));
        assert_eq!(dialed_on_punches(&mut net, link, &[6]), [address(6)]);
        assert!(!net.nodes[0].peers().any(|peer| peer == key(1)));
    }

    /// Node `i` at both `127.0.0.1` and `::1`, on port 10000 + `i`.
    fn dual(i: usize) -> Contact {
        let port = 10_000 + u16::try_from(i).expect("small");
        Contact {
            addresses: Addresses {
                v4: Some(SocketAddrV4::new(core::net::Ipv4Addr::LOCALHOST, port)),
                v6: Some(SocketAddrV6::new(
                    core::net::Ipv6Addr::LOCALHOST,
                    port,
                    0,
                    0,
                )),
            },
            key: key(i),
        }
    }

    /// The answer of a node with no address, as a transport that shakes hands reports it.
    fn answer() -> Vec<u8> {
        let mut payload = VERSION.to_le_bytes().to_vec();
        payload.extend(encode_addresses(Addresses::NONE));
        payload
    }

    /// What the node asks, until it asks nothing more.
    fn outputs(node: &mut TestNode) -> Vec<Output> {
        iter::from_fn(|| node.poll()).collect()
    }

    fn opens_in(outputs: &[Output]) -> Vec<(LinkId, SocketAddr)> {
        outputs
            .iter()
            .filter_map(|output| match output {
                Output::Open { link, address, .. } => Some((*link, *address)),
                _ => None,
            })
            .collect()
    }

    /// A node dialing node 1 at both its addresses, over a transport that shakes hands, ticked at 0.
    fn dialing_dual() -> TestNode {
        let mut node = node(0, 8, 8);
        node.shake_in_transport();
        node.tick(Duration::ZERO);
        node.add_address(dual(1));
        node
    }

    #[test]
    fn a_node_at_two_addresses_is_dialed_at_ipv6_then_at_ipv4_too_if_ipv6_is_slow_and_the_first_up_stays()
     {
        let mut node = dialing_dual();
        let [(v6, at)] = opens_in(&outputs(&mut node))[..] else {
            panic!("one dial");
        };
        assert!(at.is_ipv6());
        assert!(node.next_due() <= FALLBACK_DELAY);
        node.tick(FALLBACK_DELAY.saturating_sub(Duration::from_nanos(1)));
        assert_eq!(opens_in(&outputs(&mut node)), []);
        node.tick(FALLBACK_DELAY);
        let [(v4, at)] = opens_in(&outputs(&mut node))[..] else {
            panic!("a second dial");
        };
        assert!(at.is_ipv4());
        assert_eq!(node.state(), State::Open);
        assert_eq!(node.counted(), 1, "two links to one node count once");
        node.shaken(v4, key(1), &answer());
        assert!(outputs(&mut node).contains(&Output::Close(v6)));
        assert_eq!(node.peers().collect::<Vec<_>>(), [key(1)]);
        assert_eq!(node.links.keys().copied().collect::<Vec<_>>(), [v4]);
    }

    #[test]
    fn a_node_whose_ipv6_dial_fails_is_dialed_at_ipv4_at_once_and_not_again() {
        let mut node = dialing_dual();
        let [(v6, _)] = opens_in(&outputs(&mut node))[..] else {
            panic!("one dial");
        };
        node.closed(v6);
        let [(v4, at)] = opens_in(&outputs(&mut node))[..] else {
            panic!("a dial at the other address");
        };
        assert!(at.is_ipv4());
        node.tick(FALLBACK_DELAY);
        assert_eq!(opens_in(&outputs(&mut node)), []);
        node.closed(v4);
        assert_eq!(opens_in(&outputs(&mut node)), []);
        assert!(node.turned(&key(1)), "both failed: it turned the node away");
    }

    #[test]
    fn a_node_at_one_address_is_dialed_there_only() {
        let mut node = node(0, 8, 8);
        node.shake_in_transport();
        node.tick(Duration::ZERO);
        node.add_address(contact(1));
        let [(link, _)] = opens_in(&outputs(&mut node))[..] else {
            panic!("one dial");
        };
        node.tick(FALLBACK_DELAY);
        assert_eq!(opens_in(&outputs(&mut node)), []);
        node.closed(link);
        assert_eq!(opens_in(&outputs(&mut node)), []);
    }

    #[test]
    fn of_two_links_a_peer_opened_the_node_closes_neither_and_counts_the_peer_once() {
        let mut node = node(0, 8, 8);
        node.tick(Duration::ZERO);
        let links = [node.accept(), node.accept()];
        for link in links {
            node.received(link, HANDSHAKE, &hello(0, 1, None));
        }
        let closes: Vec<Output> = outputs(&mut node)
            .into_iter()
            .filter(|output| matches!(output, Output::Close(_)))
            .collect();
        assert_eq!(closes, []);
        assert_eq!(node.links.len(), 2);
        assert_eq!(node.counted(), 1);
    }

    #[test]
    fn a_contact_with_no_address_is_never_dialed() {
        let mut node = node(0, 8, 8);
        node.tick(Duration::ZERO);
        let nowhere = Contact {
            addresses: Addresses::NONE,
            key: key(1),
        };
        node.add_address(nowhere);
        node.call_now(nowhere);
        assert_eq!(node.addresses(), []);
        assert_eq!(opens_in(&outputs(&mut node)), []);
    }
}
