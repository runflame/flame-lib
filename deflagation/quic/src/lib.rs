//! The links of a deflagation [`Node`] over QUIC, as flame-spec `network/quic.md` carries them:
//!
//! - A link is one QUIC connection whose handshake is the node's own (QUIC-1): Noise IK as NW-5 sets it, with the
//!   node's link key, the prologue and the payloads of NW-5, run by Hyphae (QUIC version `0x48510101`) in place of
//!   TLS. The QUIC packet keys come from it, and seal everything on the link in place of the node (NW-6); there is no
//!   certificate. A dial names the link key it expects, and fails if the node there holds another.
//! - Each side opens one unidirectional stream per channel it sends on, starting with the channel number, then each
//!   message as a length and the bytes (QUIC-2). A message longer than [`MAX_MESSAGE`], or a bidirectional stream,
//!   closes the link. An answer sent alone ([`Quic::send_alone`]) goes the same way on a stream of its own, which
//!   ends after it: it waits behind nothing, and the sender learns when the peer has all of it, or gives it up.
//! - An address that has not proved it receives at the address it sends from gets a Retry packet first (QUIC-3).
//! - All links, dialed and accepted, go through one UDP socket, and a knock is one datagram of a zero byte from it
//!   (QUIC-4), so links can be punched (PN-1 … PN-3). The socket accepts connections even when the node accepts no
//!   links: that is how a punched caller gets in.
//!
//! [`Quic`] drives the node: it ticks it with the time since it was made, carries what the node asks, and returns
//! what the node delivers, and how its answers sent alone ended.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64ct::{Base64, Encoding};
use deflagation::{LINK_TIMEOUT, LinkId, LinkKey, Node, NodeRng, Output, Ranker};
use deflagation_noise::{Noise, PARAMS};
use quinn::{
    ClientConfig, Connection, Endpoint, Incoming, RecvStream, ServerConfig, TokioRuntime,
    TransportConfig, VarInt,
};
use quinn_hyphae::buffer::Buffer;
use quinn_hyphae::customization::{HandshakeInfo, PayloadDriver, QuinnHandshakeData};
use quinn_hyphae::helper::{hyphae_client_config, hyphae_endpoint_config, hyphae_server_config};
use quinn_hyphae::{HandshakeBuilder, RustCryptoBackend};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

/// The longest message (NW-1); a longer one closes the link.
pub const MAX_MESSAGE: usize = 4 << 20;

/// What each link may hold in memory; [`Quic::set_limits`] changes them, on the links up too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// QUIC's send window: bytes sent on the link and not acknowledged yet.
    pub send: u64,
    /// QUIC's receive window: bytes the peer may send ahead of what the node has taken. A link is read a message
    /// at a time per channel, as the node takes them.
    pub receive: u64,
    /// Bytes waiting for QUIC to take them, past which the link is closed: the last resort against a peer that
    /// falls ever further behind. A slow peer is otherwise the ranker's to judge, from what it is told
    /// ([`Seen::Sent`]). A message longer than this still goes, alone.
    ///
    /// [`Seen::Sent`]: deflagation::Seen::Sent
    pub overflow: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            send: 2 * MAX_MESSAGE as u64,
            receive: 2 * MAX_MESSAGE as u64,
            overflow: 16 * MAX_MESSAGE,
        }
    }
}

/// How many channels a peer may open streams for: those of NW-3, 0 to 4.
const CHANNELS: u32 = 5;

/// How many answers sent alone a peer may have open at once, besides its channels' streams.
const ALONE: u32 = 4;

/// The receive window of each stream, fixed for a connection: room for a whole message twice over, so that one
/// crosses a long link in a round trip. What a link holds is bounded by [`Limits::receive`], over all its streams.
const STREAM_WINDOW: u64 = 2 * MAX_MESSAGE as u64;

/// The bytes waiting on a link for QUIC to take them, against the overflow limit, which may change.
struct Backlog {
    /// The limit, and the bytes waiting.
    state: Mutex<(usize, usize)>,
}

impl Backlog {
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new((limit, 0)),
        })
    }

    fn set(&self, limit: usize) {
        self.state.lock().expect("never poisoned").0 = limit;
    }

    /// Counts `bytes` in if they fit, or if nothing waits; `None` otherwise.
    fn add(self: &Arc<Self>, bytes: usize) -> Option<Waiting> {
        let mut state = self.state.lock().expect("never poisoned");
        let (limit, waiting) = &mut *state;
        (*waiting == 0 || *waiting + bytes <= *limit).then(|| {
            *waiting += bytes;
            Waiting {
                backlog: Arc::clone(self),
                bytes,
            }
        })
    }
}

/// Bytes counted in a backlog, until dropped.
struct Waiting {
    backlog: Arc<Backlog>,
    bytes: usize,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.backlog.state.lock().expect("never poisoned").1 -= self.bytes;
    }
}

/// A message waiting for QUIC to take it.
struct Queued {
    message: Vec<u8>,
    /// Since when.
    at: Instant,
    _waiting: Waiting,
}

/// A message the node delivered: the caller's to judge, and to relay if it should (see [`Node::relay`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    /// The link it came on.
    pub link: LinkId,
    /// The channel.
    pub channel: u8,
    /// The message.
    pub message: Vec<u8>,
}

/// What [`Quic::next`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Carried {
    /// A message the node delivered.
    Delivery(Delivery),
    /// How an answer sent alone ended.
    Answered(Answered),
}

/// How an answer sent alone ([`Quic::send_alone`]) ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answered {
    /// The link it went on.
    pub link: LinkId,
    /// What [`Quic::send_alone`] returned for it.
    pub ticket: u64,
    /// Whether the peer acknowledged all of it in time; if not, the stream was reset and the upload is free.
    pub delivered: bool,
}

/// What the tasks of the links tell the driver.
enum Event {
    /// A dial has ended: with a connection and what its handshake brought, or none.
    Dialed(LinkId, Option<Shaken>),
    /// A peer's connection is up.
    Accepted(Shaken),
    /// A message came on a stream for a channel.
    Message {
        link: LinkId,
        channel: u8,
        message: Vec<u8>,
        /// Dropped once the node has it: the stream is read on then.
        _taken: oneshot::Sender<()>,
    },
    /// QUIC took a message of `bytes` to send on a link, after it waited `waited`.
    Sent {
        link: LinkId,
        bytes: usize,
        waited: Duration,
    },
    /// The connection is lost, or the peer broke QUIC-2.
    Lost(LinkId),
    /// An answer sent alone ended.
    Answered(Answered),
}

/// A connection whose handshake is done: the peer's link key, and the payload it sent.
struct Shaken {
    connection: Connection,
    peer: LinkKey,
    payload: Vec<u8>,
}

impl Shaken {
    /// What the handshake of `connection` brought; `None` if it brought no link key, which Noise IK always does.
    fn of(connection: Connection) -> Option<Self> {
        let peer = *connection.peer_identity()?.downcast::<LinkKey>().ok()?;
        let payload = *connection.handshake_data()?.downcast::<Vec<u8>>().ok()?;
        Some(Self {
            connection,
            peer,
            payload,
        })
    }
}

/// What [`Quic::next`] woke for.
enum Wake {
    Event(Event),
    Incoming(Box<Incoming>),
    Due,
}

/// A link that is up, as the transport carries it.
struct Link {
    connection: Connection,
    /// The messages to send on each channel's stream, counted in `backlog`.
    writers: HashMap<u8, UnboundedSender<Queued>>,
    backlog: Arc<Backlog>,
    /// The tasks writing the streams.
    tasks: JoinSet<()>,
}

/// A node and its links over QUIC, on one UDP socket.
pub struct Quic<R, K> {
    node: Node<R, Noise, K>,
    endpoint: Endpoint,
    /// How the endpoint takes and makes connections, but for their limits.
    configs: (ServerConfig, ClientConfig),
    /// The endpoint's socket, to knock from.
    socket: UdpSocket,
    /// When the node's clock is zero.
    origin: Instant,
    /// The links being dialed.
    dialing: HashSet<LinkId>,
    links: HashMap<LinkId, Link>,
    events: UnboundedReceiver<Event>,
    sender: UnboundedSender<Event>,
    deliveries: VecDeque<Carried>,
    limits: Limits,
    /// The ticket of the next answer sent alone.
    next_ticket: u64,
}

impl<R: NodeRng, K: Ranker> Quic<R, K> {
    /// Carries the links of `node`, which has not dialed yet, through `socket`, shaking hands for it. A socket bound
    /// to `[::]` carries IPv4 too, where the system makes IPv6 sockets dual-stack, as Linux and macOS do by default.
    ///
    /// # Errors
    ///
    /// If the socket cannot be cloned to knock from, or taken by QUIC.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime.
    pub fn new(socket: UdpSocket, mut node: Node<R, Noise, K>) -> io::Result<Self> {
        node.shake_in_transport();
        let noise = node.handshake();
        let crypto = HandshakeBuilder::new(PARAMS)
            .with_static_key(noise.secret())
            .with_prologue(noise.prologue())
            .with_server_name_as_remote_public()
            .with_cloned_payload_driver(Payloads {
                own: Arc::new((node.initiator_payload(), node.responder_payload())),
                received: None,
            })
            .build(RustCryptoBackend)
            .expect("Hyphae speaks the pattern of NW-5");
        let knocker = socket.try_clone()?;
        let mut server = hyphae_server_config(Arc::clone(&crypto));
        let limits = Limits::default();
        server.transport_config(transport(limits));
        let mut client: ClientConfig = hyphae_client_config(Arc::clone(&crypto));
        client.transport_config(transport(limits));
        let mut endpoint = Endpoint::new(
            hyphae_endpoint_config(crypto.crypto_backend()),
            Some::<ServerConfig>(server.clone()),
            socket,
            Arc::new(TokioRuntime),
        )?;
        endpoint.set_default_client_config(client.clone());
        let (sender, events) = unbounded_channel();
        Ok(Self {
            node,
            endpoint,
            configs: (server, client),
            socket: knocker,
            origin: Instant::now(),
            dialing: HashSet::new(),
            links: HashMap::new(),
            events,
            sender,
            deliveries: VecDeque::new(),
            limits,
            next_ticket: 0,
        })
    }

    /// The node.
    #[must_use]
    pub const fn node(&self) -> &Node<R, Noise, K> {
        &self.node
    }

    /// The node, to give it addresses or messages to send; what it asks is carried on the next call of
    /// [`Quic::next`].
    pub const fn node_mut(&mut self) -> &mut Node<R, Noise, K> {
        &mut self.node
    }

    /// Sets the limits of every link; the node may be running. A link that comes up starts with them; one up
    /// already takes them as far as QUIC lets it: a lowered receive window holds the peer back only once it has sent
    /// what it was let send before.
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
        let (server, client) = &mut self.configs;
        server.transport_config(transport(limits));
        client.transport_config(transport(limits));
        self.endpoint.set_server_config(Some(server.clone()));
        self.endpoint.set_default_client_config(client.clone());
        for link in self.links.values() {
            link.limit(limits);
        }
    }

    /// Where the socket is.
    ///
    /// # Errors
    ///
    /// If the system cannot tell.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Sends `message` on `channel` to the peer on `link` on a stream of its own, as an answer that waits behind
    /// nothing and holds the upload no longer than `within`: [`Quic::next`] returns how it ended, by the ticket
    /// returned here, once the peer acknowledged all of it, or once `within` ran out first, the stream then reset.
    /// `None` if the link is not up, or if the message would overflow its backlog, which closes the link as a
    /// channel's message does.
    pub fn send_alone(
        &mut self,
        link: LinkId,
        channel: u8,
        message: Vec<u8>,
        within: Duration,
    ) -> Option<u64> {
        let state = self.links.get_mut(&link)?;
        let Some(waiting) = state.backlog.add(message.len()) else {
            self.fail(link);
            return None;
        };
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        state.tasks.spawn(write_alone(
            state.connection.clone(),
            Answer {
                link,
                ticket,
                channel,
                message,
                waiting,
            },
            Instant::now() + within,
            self.sender.clone(),
        ));
        Some(ticket)
    }

    /// Carries the links until the node delivers a message or an answer sent alone ends, and returns it. Dropping
    /// the future loses nothing, so it can be raced against other work.
    pub async fn next(&mut self) -> Carried {
        self.node.tick(self.now());
        loop {
            self.dispatch();
            if let Some(delivery) = self.deliveries.pop_front() {
                return delivery;
            }
            let due = self.origin + self.node.next_due();
            let wake = tokio::select! {
                Some(event) = self.events.recv() => Wake::Event(event),
                Some(incoming) = self.endpoint.accept() => Wake::Incoming(Box::new(incoming)),
                () = sleep_until(due) => Wake::Due,
            };
            self.node.tick(self.now());
            match wake {
                Wake::Event(event) => self.handle(event),
                Wake::Incoming(incoming) => self.incoming(*incoming),
                Wake::Due => {}
            }
        }
    }

    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    /// Carries out what the node asks.
    fn dispatch(&mut self) {
        while let Some(output) = self.node.poll() {
            match output {
                Output::Open { link, address, key } => self.dial(link, address, &key),
                Output::Send {
                    link,
                    channel,
                    message,
                } => {
                    let overflown = self
                        .links
                        .get_mut(&link)
                        .is_some_and(|state| !state.write(link, channel, message, &self.sender));
                    if overflown {
                        self.fail(link);
                    }
                }
                Output::Knock(address) => {
                    // A knock that does not go out is a punch that fails, as one lost on the way.
                    let _ = self.socket.send_to(&[0], self.reachable(address));
                }
                Output::Close(link) => self.close(link),
                Output::Deliver {
                    link,
                    channel,
                    message,
                } => self.deliveries.push_back(Carried::Delivery(Delivery {
                    link,
                    channel,
                    message,
                })),
            }
        }
    }

    /// `address` as the socket can send to it: an IPv4 one mapped into IPv6 if the socket is a dual-stack IPv6 one.
    fn reachable(&self, address: SocketAddr) -> SocketAddr {
        match (address, self.socket.local_addr()) {
            (SocketAddr::V4(v4), Ok(SocketAddr::V6(_))) => {
                SocketAddr::from((v4.ip().to_ipv6_mapped(), v4.port()))
            }
            _ => address,
        }
    }

    /// Dials the node with link key `key` at `address`: the key goes as the server name, which Hyphae takes for the
    /// responder's static key.
    fn dial(&mut self, link: LinkId, address: SocketAddr, key: &LinkKey) {
        self.dialing.insert(link);
        let sender = self.sender.clone();
        let connecting = self.endpoint.connect(address, &Base64::encode_string(key));
        tokio::spawn(async move {
            let shaken = match connecting {
                Ok(connecting) => connecting.await.ok().and_then(Shaken::of),
                Err(_) => None,
            };
            let _ = sender.send(Event::Dialed(link, shaken));
        });
    }

    /// Takes a peer's connection attempt: after a Retry if its address is not proved yet (QUIC-3).
    fn incoming(&self, incoming: Incoming) {
        if !incoming.remote_address_validated() {
            if incoming.may_retry() {
                let _ = incoming.retry();
            } else {
                incoming.ignore();
            }
            return;
        }
        let Ok(connecting) = incoming.accept() else {
            return;
        };
        let sender = self.sender.clone();
        tokio::spawn(async move {
            if let Some(shaken) = connecting.await.ok().and_then(Shaken::of) {
                let _ = sender.send(Event::Accepted(shaken));
            }
        });
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Dialed(link, shaken) => match (self.dialing.remove(&link), shaken) {
                (true, Some(shaken)) => {
                    self.up(link, shaken.connection);
                    self.node.shaken(link, shaken.peer, &shaken.payload);
                }
                (true, None) => self.node.closed(link),
                // The node gave up on the link meanwhile.
                (false, Some(shaken)) => shaken.connection.close(0u32.into(), b""),
                (false, None) => {}
            },
            Event::Accepted(shaken) => {
                let from = shaken.connection.remote_address();
                let link = self.node.accept_shaken(from, shaken.peer, &shaken.payload);
                self.up(link, shaken.connection);
            }
            Event::Message {
                link,
                channel,
                message,
                ..
            } => {
                if self.links.contains_key(&link) {
                    self.node.received(link, channel, &message);
                }
            }
            Event::Sent {
                link,
                bytes,
                waited,
            } => {
                if self.links.contains_key(&link) {
                    self.node.sent(link, bytes, waited);
                }
            }
            Event::Lost(link) => self.fail(link),
            Event::Answered(answered) => self.deliveries.push_back(Carried::Answered(answered)),
        }
    }

    /// The connection of `link` is up: it reads it.
    fn up(&mut self, link: LinkId, connection: Connection) {
        tokio::spawn(read_link(connection.clone(), link, self.sender.clone()));
        let state = Link {
            connection,
            writers: HashMap::new(),
            backlog: Backlog::new(self.limits.overflow),
            tasks: JoinSet::new(),
        };
        state.limit(self.limits);
        self.links.insert(link, state);
    }

    /// Closes a link the node closed: what is written is sent first, as a referral before the close (AD-6).
    fn close(&mut self, link: LinkId) {
        self.dialing.remove(&link);
        let Some(Link {
            connection,
            writers,
            tasks,
            ..
        }) = self.links.remove(&link)
        else {
            return;
        };
        drop(writers);
        tokio::spawn(async move {
            let _ = timeout(LINK_TIMEOUT, tasks.join_all()).await;
            connection.close(0u32.into(), b"");
        });
    }

    /// Closes a link the transport cannot carry on, and tells the node.
    fn fail(&mut self, link: LinkId) {
        if let Some(Link { connection, .. }) = self.links.remove(&link) {
            connection.close(0u32.into(), b"");
            self.node.closed(link);
        }
    }
}

impl Link {
    fn limit(&self, limits: Limits) {
        self.connection.set_send_window(limits.send);
        self.connection
            .set_receive_window(VarInt::from_u64(limits.receive).unwrap_or(VarInt::MAX));
        self.backlog.set(limits.overflow);
    }

    /// Writes a message on the stream of `channel`, opening it; `false` if the backlog would overflow.
    fn write(
        &mut self,
        link: LinkId,
        channel: u8,
        message: Vec<u8>,
        sender: &UnboundedSender<Event>,
    ) -> bool {
        let Some(waiting) = self.backlog.add(message.len()) else {
            return false;
        };
        let writer = self.writers.entry(channel).or_insert_with(|| {
            let (writer, messages) = unbounded_channel();
            self.tasks.spawn(write_stream(
                self.connection.clone(),
                link,
                channel,
                messages,
                sender.clone(),
            ));
            writer
        });
        let _ = writer.send(Queued {
            message,
            at: Instant::now(),
            _waiting: waiting,
        });
        true
    }
}

/// The payloads of NW-5 in the handshake: the node's own, as initiator and as responder, and the peer's once it
/// came. Hyphae clones it for each connection.
#[derive(Clone)]
struct Payloads {
    own: Arc<(Vec<u8>, Vec<u8>)>,
    received: Option<Vec<u8>>,
}

impl PayloadDriver for Payloads {
    fn write_noise_payload(
        &mut self,
        payload: &mut impl Buffer,
        handshake: &mut impl HandshakeInfo,
    ) -> Result<(), quinn_hyphae::Error> {
        let own = if handshake.is_initiator() {
            &self.own.0
        } else {
            &self.own.1
        };
        payload
            .extend_from_slice(own)
            .map_err(|_| quinn_hyphae::Error::BufferSize)
    }

    fn read_noise_payload(
        &mut self,
        payload: &[u8],
        _: &mut impl HandshakeInfo,
    ) -> Result<(), quinn_hyphae::Error> {
        self.received = Some(payload.to_vec());
        Ok(())
    }
}

impl QuinnHandshakeData for Payloads {
    /// The peer's payload.
    type HandshakeData = Vec<u8>;
    /// The peer's link key.
    type PeerIdentity = LinkKey;

    fn handshake_data(&self) -> Option<Vec<u8>> {
        self.received.clone()
    }

    fn peer_identity(&self, remote_public: Option<&[u8]>, _: Option<&[u8]>) -> Option<LinkKey> {
        remote_public?.try_into().ok()
    }
}

/// Writes the stream of one channel: the channel, then each message, then the end, until the peer has it all. It
/// tells how long each message waited for QUIC to take it.
async fn write_stream(
    connection: Connection,
    link: LinkId,
    channel: u8,
    mut messages: UnboundedReceiver<Queued>,
    sender: UnboundedSender<Event>,
) {
    let written = async {
        let mut stream = connection.open_uni().await.ok()?;
        let mut bytes = varint(channel.into());
        let mut taken = Vec::new();
        while let Some(first) = messages.recv().await {
            let mut next = Some(first);
            while let Some(Queued {
                message,
                at,
                _waiting: waiting,
            }) = next
            {
                bytes.extend(varint(message.len() as u64));
                taken.push((message.len(), at, waiting));
                bytes.extend(message);
                next = messages.try_recv().ok();
            }
            stream.write_all(&bytes).await.ok()?;
            bytes.clear();
            for (bytes, at, _) in taken.drain(..) {
                let waited = at.elapsed();
                let _ = sender.send(Event::Sent {
                    link,
                    bytes,
                    waited,
                });
            }
        }
        stream.finish().ok()?;
        stream.stopped().await.ok()
    };
    if written.await.is_none() {
        let _ = sender.send(Event::Lost(link));
    }
}

/// An answer to send alone.
struct Answer {
    link: LinkId,
    ticket: u64,
    channel: u8,
    message: Vec<u8>,
    /// Its bytes in the link's backlog, until QUIC took them.
    waiting: Waiting,
}

/// Writes `answer` on a stream of its own, by `deadline`, and tells how it ended: delivered once the peer
/// acknowledged all of it; given up, the stream reset, if the deadline came first.
async fn write_alone(
    connection: Connection,
    answer: Answer,
    deadline: Instant,
    sender: UnboundedSender<Event>,
) {
    let Answer {
        link,
        ticket,
        channel,
        message,
        waiting,
    } = answer;
    let at = Instant::now();
    let bytes = message.len();
    let mut framed = varint(channel.into());
    framed.extend(varint(bytes as u64));
    framed.extend(message);
    let delivered = async {
        let mut stream = timeout_at(deadline, connection.open_uni()).await.ok()?.ok()?;
        let written = async {
            stream.write_all(&framed).await.ok()?;
            drop(waiting);
            let _ = sender.send(Event::Sent {
                link,
                bytes,
                waited: at.elapsed(),
            });
            stream.finish().ok()?;
            // `None` once the peer acknowledged all of it; a code if it stopped the stream.
            stream.stopped().await.ok()?.is_none().then_some(())
        };
        let done = timeout_at(deadline, written).await.ok().flatten();
        if done.is_none() {
            let _ = stream.reset(0u32.into());
        }
        done
    }
    .await
    .is_some();
    let _ = sender.send(Event::Answered(Answered {
        link,
        ticket,
        delivered,
    }));
}

/// Reads the streams the peer opens, until the connection is lost.
async fn read_link(connection: Connection, link: LinkId, sender: UnboundedSender<Event>) {
    while let Ok(stream) = connection.accept_uni().await {
        tokio::spawn(read_stream(stream, link, sender.clone()));
    }
    let _ = sender.send(Event::Lost(link));
}

/// Reads one stream: its channel, then messages, the next once the node has taken the last; what the peer sends
/// meanwhile waits in QUIC's receive window. A message takes memory only as its bytes come.
async fn read_stream(mut stream: RecvStream, link: LinkId, sender: UnboundedSender<Event>) {
    let Some(channel) = read_varint(&mut stream).await else {
        return;
    };
    let Ok(channel) = u8::try_from(channel) else {
        let _ = sender.send(Event::Lost(link));
        return;
    };
    while let Some(len) = read_varint(&mut stream).await {
        let Some(len) = usize::try_from(len).ok().filter(|&len| len <= MAX_MESSAGE) else {
            let _ = sender.send(Event::Lost(link));
            return;
        };
        let mut message = Vec::new();
        while message.len() < len {
            let Ok(Some(chunk)) = stream.read_chunk(len - message.len(), true).await else {
                return;
            };
            message.extend_from_slice(&chunk.bytes);
        }
        let (taken, took) = oneshot::channel();
        let event = Event::Message {
            link,
            channel,
            message,
            _taken: taken,
        };
        if sender.send(event).is_err() {
            return;
        }
        let _ = took.await;
    }
}

/// `value` as a QUIC variable-length integer (RFC 9000, 16): two bits of length, then the value, big-endian.
#[allow(clippy::cast_possible_truncation)]
fn varint(value: u64) -> Vec<u8> {
    match value {
        0..0x40 => vec![value as u8],
        0x40..0x4000 => (value as u16 | 0x4000).to_be_bytes().to_vec(),
        0x4000..0x4000_0000 => (value as u32 | 0x8000_0000).to_be_bytes().to_vec(),
        _ => (value | 0xc000_0000_0000_0000).to_be_bytes().to_vec(),
    }
}

/// Reads a QUIC variable-length integer; `None` at the end of the stream, or if it fails.
async fn read_varint(stream: &mut RecvStream) -> Option<u64> {
    let mut bytes = [0; 8];
    stream.read_exact(&mut bytes[..1]).await.ok()?;
    let len = 1 << (bytes[0] >> 6);
    bytes[0] &= 0x3f;
    stream.read_exact(&mut bytes[1..len]).await.ok()?;
    let mut value = 0;
    for &byte in &bytes[..len] {
        value = value << 8 | u64::from(byte);
    }
    Some(value)
}

/// The transport of every link: no bidirectional streams, one unidirectional stream per channel and [`ALONE`] more
/// for answers sent alone, no QUIC keepalive as the node pings (NW-9), no datagrams.
fn transport(limits: Limits) -> Arc<TransportConfig> {
    let mut transport = TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(0u8.into())
        .max_concurrent_uni_streams((CHANNELS + ALONE).into())
        .keep_alive_interval(None)
        .send_window(limits.send)
        .stream_receive_window(VarInt::from_u64(STREAM_WINDOW).expect("below 2^62"))
        .receive_window(VarInt::from_u64(limits.receive).unwrap_or(VarInt::MAX))
        .datagram_receive_buffer_size(None);
    Arc::new(transport)
}
