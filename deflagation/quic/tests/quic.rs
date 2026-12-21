//! Nodes over QUIC on the loopback, with Noise.

use std::net::UdpSocket;
use std::time::Duration;

use base64ct::{Base64, Encoding};
use deflagation::{Config, Contact, LINK_TIMEOUT, LinkKey, Node, Ranker, Seen, Weight};
use deflagation_noise::{Noise, PARAMS};
use deflagation_quic::{Answered, Carried, Delivery, Limits, Quic};
use quinn_hyphae::buffer::Buffer;
use quinn_hyphae::customization::{HandshakeInfo, PayloadDriver, QuinnHandshakeData};
use quinn_hyphae::helper::hyphae_client_endpoint;
use quinn_hyphae::{HandshakeBuilder, RustCryptoBackend};
use rand::SeedableRng;
use rand::rngs::StdRng;
use tokio::time::{Instant, timeout};

const NETWORK: &[u8] = b"test";

/// How long each node runs in its turn.
const SLICE: Duration = Duration::from_millis(5);

/// Vouches for nobody and weighs nobody; counts the bytes it is told were sent.
#[derive(Default)]
struct Nobody {
    sent: usize,
    /// How many peers it was told went down.
    downs: usize,
}

impl Ranker for Nobody {
    fn contacts(&self) -> Vec<Contact> {
        Vec::new()
    }

    fn observe(&mut self, seen: Seen) {
        match seen {
            Seen::Sent { bytes, .. } => self.sent += bytes,
            Seen::Down(_) => self.downs += 1,
            Seen::Up(_) => {}
        }
    }

    fn weight(&self, _: &LinkKey) -> Weight {
        Weight::Measured(0)
    }
}

type Peer = Quic<StdRng, Nobody>;

/// A node on a loopback socket of its own, accepting links there if `accepts`.
fn peer(accepts: bool, config: Config, seed: u64) -> Peer {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("binds");
    let address = socket.local_addr().expect("bound");
    let node = Node::new(
        deflagation::Addresses::from(accepts.then_some(address)),
        config,
        Noise::generate(NETWORK),
        Nobody::default(),
        StdRng::seed_from_u64(seed),
    );
    Quic::new(socket, node).expect("takes the socket")
}

fn contact(peer: &Peer) -> Contact {
    Contact {
        addresses: deflagation::Addresses::from(peer.local_addr().expect("bound")),
        key: peer.node().key(),
    }
}

/// Whether nodes `i` and `j` are each other's peers.
fn linked(peers: &[Peer], i: usize, j: usize) -> bool {
    let has = |i: usize, j: usize| {
        let key = peers[j].node().key();
        peers[i].node().peers().any(|peer| peer == key)
    };
    has(i, j) && has(j, i)
}

/// Runs the nodes in turn until `done` holds, or `limit` has passed: whether it held, and what each delivered.
async fn run(
    peers: &mut [Peer],
    limit: Duration,
    done: impl Fn(&[Peer], &[Vec<Delivery>]) -> bool,
) -> (bool, Vec<Vec<Delivery>>) {
    let mut delivered = vec![Vec::new(); peers.len()];
    let end = Instant::now() + limit;
    while Instant::now() < end {
        for (peer, delivered) in peers.iter_mut().zip(&mut delivered) {
            if let Ok(Carried::Delivery(delivery)) = timeout(SLICE, peer.next()).await {
                delivered.push(delivery);
            }
        }
        if done(peers, &delivered) {
            return (true, delivered);
        }
    }
    (false, delivered)
}

/// Runs the nodes in turn until `done` holds, or `limit` has passed: what each had answered, and delivered.
async fn carry(
    peers: &mut [Peer],
    limit: Duration,
    done: impl Fn(&[Vec<Answered>], &[Vec<Delivery>]) -> bool,
) -> (Vec<Vec<Answered>>, Vec<Vec<Delivery>>) {
    let mut answered = vec![Vec::new(); peers.len()];
    let mut delivered = vec![Vec::new(); peers.len()];
    let end = Instant::now() + limit;
    while Instant::now() < end && !done(&answered, &delivered) {
        for (i, peer) in peers.iter_mut().enumerate() {
            match timeout(SLICE, peer.next()).await {
                Ok(Carried::Delivery(delivery)) => delivered[i].push(delivery),
                Ok(Carried::Answered(answer)) => answered[i].push(answer),
                Err(_) => {}
            }
        }
    }
    (answered, delivered)
}

/// Two nodes, linked: the first accepts, the second dials it.
async fn pair() -> [Peer; 2] {
    let mut peers = [
        peer(true, Config::new(8, 8), 0),
        peer(false, Config::new(8, 8), 1),
    ];
    let first = contact(&peers[0]);
    peers[1].node_mut().add_address(first);
    let (up, _) = run(&mut peers, Duration::from_secs(5), |peers, _| {
        linked(peers, 0, 1)
    })
    .await;
    assert!(up);
    peers
}

#[tokio::test]
async fn an_answer_sent_alone_reaches_the_peer_and_comes_back_delivered_once_acknowledged() {
    let mut peers = pair().await;
    let link = peers[0].node().linked().next().expect("a link");
    let long = vec![9; 300_000];
    let ticket = peers[0]
        .send_alone(link, 4, long.clone(), Duration::from_secs(5))
        .expect("the link is up");
    let (answered, delivered) = carry(&mut peers, Duration::from_secs(5), |answered, delivered| {
        !answered[0].is_empty() && !delivered[1].is_empty()
    })
    .await;
    assert_eq!(
        answered[0],
        [Answered {
            link,
            ticket,
            delivered: true
        }]
    );
    let got: Vec<_> = delivered[1]
        .iter()
        .map(|delivery| (delivery.channel, delivery.message.clone()))
        .collect();
    assert_eq!(got, [(4, long)]);
    assert!(peers[0].node().ranker().sent >= 300_000, "the ranker hears of it");
}

#[tokio::test]
async fn an_answer_not_acknowledged_in_time_is_given_up_and_comes_back_undelivered_the_link_kept() {
    let mut peers = pair().await;
    let link = peers[0].node().linked().next().expect("a link");
    let ticket = peers[0]
        .send_alone(link, 4, vec![9; 300_000], Duration::ZERO)
        .expect("the link is up");
    let (answered, _) = carry(&mut peers, Duration::from_secs(5), |answered, _| {
        !answered[0].is_empty()
    })
    .await;
    assert_eq!(
        answered[0],
        [Answered {
            link,
            ticket,
            delivered: false
        }]
    );
    run(&mut peers, Duration::from_millis(200), |_, _| false).await;
    assert!(linked(&peers, 0, 1), "a given-up answer closes no link");
}

#[tokio::test]
async fn two_nodes_link_and_carry_a_short_and_a_long_message_whole_on_their_channels() {
    let mut peers = [
        peer(true, Config::new(8, 8), 0),
        peer(false, Config::new(8, 8), 1),
    ];
    let first = contact(&peers[0]);
    peers[1].node_mut().add_address(first);
    let (up, _) = run(&mut peers, Duration::from_secs(5), |peers, _| {
        linked(peers, 0, 1)
    })
    .await;
    assert!(up);

    let long: Vec<u8> = (0..300_000u32).map(|i| i.to_le_bytes()[0]).collect();
    peers[1].node_mut().relay(1, &[13, 1, 2, 3], None);
    peers[1].node_mut().relay(4, &long, None);
    let (done, delivered) = run(&mut peers, Duration::from_secs(5), |_, delivered| {
        delivered[0].len() == 2
    })
    .await;
    assert!(done);
    let mut got: Vec<_> = delivered[0]
        .iter()
        .map(|delivery| (delivery.channel, delivery.message.clone()))
        .collect();
    got.sort();
    assert_eq!(got, [(1, vec![13, 1, 2, 3]), (4, long)]);
}

#[tokio::test]
async fn a_quiet_link_stays_up_past_link_timeout_on_pings() {
    let mut peers = [
        peer(true, Config::new(8, 8), 0),
        peer(false, Config::new(8, 8), 1),
    ];
    let first = contact(&peers[0]);
    peers[1].node_mut().add_address(first);
    let (up, _) = run(&mut peers, Duration::from_secs(5), |peers, _| {
        linked(peers, 0, 1)
    })
    .await;
    assert!(up);
    let (dropped, delivered) = run(
        &mut peers,
        LINK_TIMEOUT + Duration::from_secs(3),
        |peers, _| !linked(peers, 0, 1),
    )
    .await;
    assert!(!dropped);
    assert_eq!(delivered, [[], []], "pings are not delivered");
}

#[tokio::test]
async fn a_closed_node_punches_a_caller_through_to_its_peer_that_accepts_no_links() {
    let mut closed = Config::new(1, 1);
    closed.drop_every = Duration::from_secs(3600);
    closed.dial_every = Duration::from_secs(3600);
    let mut peers = [
        peer(true, closed, 0),
        peer(false, Config::new(8, 8), 1),
        peer(true, Config::new(8, 8), 2),
    ];
    let first = contact(&peers[0]);
    peers[1].node_mut().add_address(first);
    let (up, _) = run(&mut peers, Duration::from_secs(5), |peers, _| {
        linked(peers, 0, 1)
    })
    .await;
    assert!(up);

    peers[2].node_mut().add_address(first);
    let (met, _) = run(&mut peers, Duration::from_secs(10), |peers, _| {
        linked(peers, 1, 2)
    })
    .await;
    assert!(met, "the caller reached the node it could not have dialed");
    assert!(linked(&peers, 0, 1));
    assert!(!linked(&peers, 0, 2));
}

/// A payload too long for one packet, so that the first handshake message comes cut across packets.
#[derive(Clone)]
struct Long;

impl PayloadDriver for Long {
    fn write_noise_payload(
        &mut self,
        payload: &mut impl Buffer,
        _: &mut impl HandshakeInfo,
    ) -> Result<(), quinn_hyphae::Error> {
        payload
            .extend_from_slice(&[0; 4000])
            .map_err(|_| quinn_hyphae::Error::BufferSize)
    }

    fn read_noise_payload(
        &mut self,
        _: &[u8],
        _: &mut impl HandshakeInfo,
    ) -> Result<(), quinn_hyphae::Error> {
        Ok(())
    }
}

impl QuinnHandshakeData for Long {
    type HandshakeData = ();
    type PeerIdentity = ();

    fn handshake_data(&self) -> Option<()> {
        Some(())
    }

    fn peer_identity(&self, _: Option<&[u8]>, _: Option<&[u8]>) -> Option<()> {
        Some(())
    }
}

#[tokio::test]
async fn a_first_handshake_message_cut_across_packets_does_not_bring_a_node_down() {
    let mut peers = [
        peer(true, Config::new(8, 8), 0),
        peer(false, Config::new(8, 8), 1),
    ];
    let first = contact(&peers[0]);
    let prologue = [&b"flame-network"[..], NETWORK].concat();
    let crypto = HandshakeBuilder::new(PARAMS)
        .with_static_key(&[7; 32])
        .with_prologue(&prologue)
        .with_server_name_as_remote_public()
        .with_cloned_payload_driver(Long)
        .build(RustCryptoBackend)
        .expect("builds");
    let socket = UdpSocket::bind("127.0.0.1:0").expect("binds");
    let endpoint = hyphae_client_endpoint(crypto, None, socket).expect("takes the socket");
    let connecting = endpoint
        .connect(
            first.addresses.iter().next().expect("an address"),
            &Base64::encode_string(&first.key),
        )
        .expect("dials");
    tokio::spawn(connecting);
    run(&mut peers, Duration::from_secs(2), |_, _| false).await;

    peers[1].node_mut().add_address(first);
    let (up, _) = run(&mut peers, Duration::from_secs(5), |peers, _| {
        linked(peers, 0, 1)
    })
    .await;
    assert!(up, "the node still takes links");
}

#[tokio::test]
async fn a_link_whose_peer_takes_nothing_is_closed_once_its_backlog_overflows() {
    let mut peers = [
        peer(true, Config::new(8, 8), 0),
        peer(false, Config::new(8, 8), 1),
    ];
    // Set before the link comes up: QUIC takes back no window it has granted.
    let tight = Limits {
        send: 64 << 10,
        receive: 64 << 10,
        overflow: 64 << 10,
    };
    peers[0].set_limits(tight);
    peers[1].set_limits(tight);
    let first = contact(&peers[0]);
    peers[1].node_mut().add_address(first);
    let (up, _) = run(&mut peers, Duration::from_secs(5), |peers, _| {
        linked(peers, 0, 1)
    })
    .await;
    assert!(up);

    // 16 KiB at a time, as fast as a peer that takes keeps up with: the link stays up, and the ranker hears of it.
    let chunk = vec![7; 16 << 10];
    let end = Instant::now() + Duration::from_secs(1);
    let mut relayed = 0;
    while Instant::now() < end {
        peers[0].node_mut().relay(4, &chunk, None);
        relayed += chunk.len();
        run(&mut peers, Duration::from_millis(20), |_, _| false).await;
    }
    assert!(linked(&peers, 0, 1), "a link that keeps up stays");
    assert!(peers[0].node().ranker().sent + 2 * chunk.len() >= relayed);

    // The second node is no longer run, and takes nothing more: the link is closed, well before it would time out
    // on unanswered pings (NW-9).
    let end = Instant::now() + LINK_TIMEOUT / 2;
    let mut closed = false;
    while !closed && Instant::now() < end {
        peers[0].node_mut().relay(4, &chunk, None);
        (closed, _) = run(&mut peers[..1], Duration::from_millis(20), |peers, _| {
            peers[0].node().peers().next().is_none()
        })
        .await;
    }
    assert!(closed, "the stuck link is closed");
}

#[tokio::test]
async fn a_new_link_brings_the_status_and_a_disconnect_reaches_the_peer_long_before_link_timeout() {
    let mut peers = [
        peer(true, Config::new(8, 8), 0),
        peer(false, Config::new(8, 8), 1),
    ];
    peers[1].node_mut().set_status(vec![6, 7, 8]);
    let first = contact(&peers[0]);
    peers[1].node_mut().add_address(first);
    let (up, delivered) = run(&mut peers, Duration::from_secs(5), |_, delivered| {
        !delivered[0].is_empty()
    })
    .await;
    assert!(up);
    let [
        Delivery {
            link,
            channel: 1,
            message,
        },
    ] = &delivered[0][..]
    else {
        panic!("delivered {delivered:?}");
    };
    assert_eq!(message, &[6, 7, 8]);

    let started = Instant::now();
    peers[0].node_mut().disconnect(*link);
    let (down, _) = run(&mut peers, LINK_TIMEOUT, |peers, _| {
        peers[1].node().ranker().downs > 0
    })
    .await;
    assert!(down);
    assert!(
        started.elapsed() < LINK_TIMEOUT / 4,
        "took {:?}",
        started.elapsed()
    );
}

/// A node on a dual-stack socket of its own, accepting links at 127.0.0.1 and at `v6`.
fn dual_peer(v6: Option<std::net::SocketAddrV6>, seed: u64) -> Peer {
    let socket = UdpSocket::bind("[::]:0").expect("binds");
    let port = socket.local_addr().expect("bound").port();
    let addresses = deflagation::Addresses {
        v4: Some(std::net::SocketAddrV4::new(
            std::net::Ipv4Addr::LOCALHOST,
            port,
        )),
        v6,
    };
    let node = Node::new(
        addresses,
        Config::new(8, 8),
        Noise::generate(NETWORK),
        Nobody::default(),
        StdRng::seed_from_u64(seed),
    );
    Quic::new(socket, node).expect("takes the socket")
}

#[tokio::test]
async fn a_node_whose_ipv6_address_is_dark_is_reached_at_ipv4_long_before_link_timeout() {
    // Its IPv6 address is a socket nobody reads: a dial there gets no answer at all.
    let dark = UdpSocket::bind("[::1]:0").expect("binds");
    let std::net::SocketAddr::V6(dark_address) = dark.local_addr().expect("bound") else {
        unreachable!("bound to IPv6");
    };
    let mut peers = [dual_peer(Some(dark_address), 0), dual_peer(None, 1)];
    let first = deflagation::Contact {
        addresses: deflagation::Addresses {
            v4: Some(std::net::SocketAddrV4::new(
                std::net::Ipv4Addr::LOCALHOST,
                peers[0].local_addr().expect("bound").port(),
            )),
            v6: Some(dark_address),
        },
        key: peers[0].node().key(),
    };
    peers[1].node_mut().add_address(first);
    let (up, _) = run(&mut peers, Duration::from_secs(3), |peers, _| {
        linked(peers, 0, 1)
    })
    .await;
    assert!(up);
}

#[tokio::test]
async fn a_node_at_both_addresses_is_reached_at_ipv6() {
    let mut peers = [dual_peer(None, 0), dual_peer(None, 1)];
    let port = peers[0].local_addr().expect("bound").port();
    let first = deflagation::Contact {
        addresses: deflagation::Addresses {
            v4: Some(std::net::SocketAddrV4::new(
                std::net::Ipv4Addr::LOCALHOST,
                port,
            )),
            v6: Some(std::net::SocketAddrV6::new(
                std::net::Ipv6Addr::LOCALHOST,
                port,
                0,
                0,
            )),
        },
        key: peers[0].node().key(),
    };
    peers[1].node_mut().add_address(first);
    let (up, _) = run(&mut peers, Duration::from_secs(3), |peers, _| {
        linked(peers, 0, 1)
    })
    .await;
    assert!(up);
}
