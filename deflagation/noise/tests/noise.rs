//! The handshake and cipher, alone and under two nodes.

use std::net::SocketAddr;
use std::time::Duration;

use deflagation::{
    Cipher, Config, Contact, Handshake, LinkKey, Node, Output, Ranker, Seen, Weight,
};
use deflagation_noise::{Link, Noise};
use rand::SeedableRng;
use rand::rngs::StdRng;

const NETWORK: &[u8] = b"test";

/// The initiator's and the responder's ciphers after a handshake, and the payloads each received.
fn shake(initiator: &mut Noise, responder: &mut Noise) -> (Link, Link, Vec<u8>, Vec<u8>) {
    let (initiating, message) = initiator.initiate(&responder.key(), b"versions");
    let (responding, key, to_responder) = responder.receive(&message).expect("reads");
    assert_eq!(key, initiator.key());
    let (responder_cipher, answer) = responder.respond(responding, b"version");
    let (initiator_cipher, to_initiator) = initiator.finish(initiating, &answer).expect("reads");
    (
        initiator_cipher,
        responder_cipher,
        to_responder,
        to_initiator,
    )
}

#[test]
fn a_handshake_carries_both_payloads_and_tells_the_responder_the_initiators_key() {
    let (_, _, to_responder, to_initiator) =
        shake(&mut Noise::generate(NETWORK), &mut Noise::generate(NETWORK));
    assert_eq!(
        (&to_responder[..], &to_initiator[..]),
        (&b"versions"[..], &b"version"[..])
    );
}

#[test]
fn a_message_meant_for_another_key_is_not_read() {
    let mut initiator = Noise::generate(NETWORK);
    let (_, message) = initiator.initiate(&Noise::generate(NETWORK).key(), b"");
    assert!(Noise::generate(NETWORK).receive(&message).is_none());
}

#[test]
fn nodes_of_another_network_do_not_shake_hands() {
    let mut responder = Noise::generate(b"other");
    let (_, message) = Noise::generate(NETWORK).initiate(&responder.key(), b"");
    assert!(responder.receive(&message).is_none());
}

#[test]
fn a_changed_message_or_answer_is_not_read() {
    let (mut initiator, mut responder) = (Noise::generate(NETWORK), Noise::generate(NETWORK));
    let (_, mut message) = initiator.initiate(&responder.key(), b"");
    *message.last_mut().expect("long") ^= 1;
    assert!(responder.receive(&message).is_none());

    let (initiating, message) = initiator.initiate(&responder.key(), b"");
    let (responding, _, _) = responder.receive(&message).expect("reads");
    let (_, mut answer) = responder.respond(responding, b"");
    *answer.last_mut().expect("long") ^= 1;
    assert!(initiator.finish(initiating, &answer).is_none());
}

#[test]
fn units_open_in_any_order_with_their_own_nonce_and_direction_only() {
    let (mut initiator, mut responder, _, _) =
        shake(&mut Noise::generate(NETWORK), &mut Noise::generate(NETWORK));
    let first = initiator.encrypt(1, b"first");
    let second = initiator.encrypt(1 << 48, b"second");
    assert_eq!(
        responder.decrypt(1 << 48, &second),
        Some(b"second".to_vec())
    );
    assert_eq!(responder.decrypt(1, &first), Some(b"first".to_vec()));
    assert_eq!(responder.decrypt(2, &first), None);
    assert_eq!(initiator.decrypt(1, &first), None);
    let back = responder.encrypt(1, b"back");
    assert_eq!(initiator.decrypt(1, &back), Some(b"back".to_vec()));
}

#[test]
fn a_changed_unit_does_not_open() {
    let (mut initiator, mut responder, _, _) =
        shake(&mut Noise::generate(NETWORK), &mut Noise::generate(NETWORK));
    let mut sealed = initiator.encrypt(0, b"vote");
    sealed[0] ^= 1;
    assert_eq!(responder.decrypt(0, &sealed), None);
}

#[test]
fn sealing_adds_the_overhead_it_states() {
    let (mut initiator, _, _, _) =
        shake(&mut Noise::generate(NETWORK), &mut Noise::generate(NETWORK));
    assert_eq!(initiator.encrypt(0, b"vote").len(), 4 + Link::OVERHEAD);
    assert_eq!(Link::OVERHEAD, 16);
}

#[test]
fn a_node_keeps_its_link_key_from_its_secret() {
    let secret = [7; 32];
    let mut responder = Noise::from_secret(secret, NETWORK);
    assert_eq!(responder.key(), Noise::from_secret(secret, NETWORK).key());
    assert_ne!(responder.key(), Noise::from_secret([8; 32], NETWORK).key());
    shake(&mut Noise::generate(NETWORK), &mut responder);
}

#[test]
fn the_debug_form_does_not_show_the_secret() {
    let noise = Noise::from_secret([0xab; 32], NETWORK);
    assert!(!format!("{noise:?}").contains("171, 171"));
    assert!(!format!("{noise:?}").to_lowercase().contains("abab"));
}

/// A ranker that knows nobody and weighs everyone alike.
struct Nobody;

impl Ranker for Nobody {
    fn contacts(&self) -> Vec<Contact> {
        Vec::new()
    }

    fn observe(&mut self, _: Seen) {}

    fn weight(&self, _: &LinkKey) -> Weight {
        Weight::Measured(0)
    }
}

#[test]
fn two_nodes_link_over_noise_and_open_what_each_other_seals() {
    let address = SocketAddr::from(([127, 0, 0, 1], 10_000));
    let caller_address = SocketAddr::from(([127, 0, 0, 1], 10_001));
    let node = |address, seed| {
        Node::new(
            deflagation::Addresses::from(address),
            Config::new(8, 8),
            Noise::generate(NETWORK),
            Nobody,
            StdRng::seed_from_u64(seed),
        )
    };
    let mut nodes = [node(Some(address), 0), node(None, 1)];
    let contact = Contact {
        addresses: deflagation::Addresses::from(address),
        key: nodes[0].key(),
    };
    nodes[1].add_address(contact);
    for node in &mut nodes {
        node.tick(Duration::ZERO);
    }

    // The two ends of the link: (node, link) pairs.
    let mut ends: Vec<((usize, u64), (usize, u64))> = Vec::new();
    let mut busy = true;
    while busy {
        busy = false;
        for i in 0..2 {
            while let Some(output) = nodes[i].poll() {
                busy = true;
                match output {
                    Output::Open {
                        link, address: to, ..
                    } => {
                        assert_eq!((i, to), (1, address));
                        let other = nodes[0].accept_from(caller_address);
                        ends.push(((1, link), (0, other)));
                        ends.push(((0, other), (1, link)));
                    }
                    Output::Send {
                        link,
                        channel,
                        message,
                    } => {
                        let &(_, (j, other)) = ends
                            .iter()
                            .find(|(from, _)| *from == (i, link))
                            .expect("linked");
                        nodes[j].received(other, channel, &message);
                    }
                    _ => {}
                }
            }
        }
    }

    assert_eq!(nodes[0].peers().collect::<Vec<_>>(), [nodes[1].key()]);
    assert_eq!(nodes[1].peers().collect::<Vec<_>>(), [nodes[0].key()]);
    let &((_, link), (_, other)) = ends.first().expect("linked");
    let sealed = nodes[1].seal(link, 1, 0, b"vote").expect("seals");
    assert_eq!(nodes[0].open(other, 1, 0, &sealed), Some(b"vote".to_vec()));
    let back = nodes[0].seal(other, 1, 0, b"ack").expect("seals");
    assert_eq!(nodes[1].open(link, 1, 0, &back), Some(b"ack".to_vec()));
}
