//! The handshake and cipher of a deflagation link, as flame-spec `network/spec.md` sets them:
//!
//! - [`Noise`] is the [`Handshake`] of NW-5, `Noise_IK_25519_ChaChaPoly_SHA256` with the prologue
//!   `"flame-network" ‖ network_id`. It holds the node's link key, an X25519 key.
//! - [`Link`] is the [`Cipher`] it leaves (NW-6): Noise transport encryption with the explicit nonce the node gives
//!   it, so units open in any order. The node guards the nonces; the cipher only uses them.

use std::fmt;

use deflagation::{Cipher, Handshake, LinkKey};
use snow::{Builder, HandshakeState, StatelessTransportState, params::NoiseParams};

/// The handshake pattern and primitives (NW-5).
pub const PARAMS: &str = "Noise_IK_25519_ChaChaPoly_SHA256";

/// What starts the prologue; the network identifier follows (NW-5).
const PROLOGUE: &[u8] = b"flame-network";

/// The longest Noise message.
const MAX_MESSAGE: usize = 65535;

/// The node's link key and its network: the handshake of NW-5.
pub struct Noise {
    secret: [u8; 32],
    key: LinkKey,
    prologue: Vec<u8>,
}

impl Noise {
    /// A node of the network `network_id` with a new link key.
    ///
    /// # Panics
    ///
    /// If the system has no randomness to give.
    #[must_use]
    pub fn generate(network_id: &[u8]) -> Self {
        let keypair = Builder::new(params())
            .generate_keypair()
            .expect("the system gives randomness");
        let secret = keypair
            .private
            .try_into()
            .expect("an X25519 key is 32 bytes");
        Self::from_secret(secret, network_id)
    }

    /// A node of the network `network_id` with the link key of `secret`, an X25519 secret key.
    #[must_use]
    pub fn from_secret(secret: [u8; 32], network_id: &[u8]) -> Self {
        Self {
            secret,
            key: curve25519_dalek::MontgomeryPoint::mul_base_clamped(secret).to_bytes(),
            prologue: [PROLOGUE, network_id].concat(),
        }
    }

    /// The secret key, to keep the link key across restarts.
    #[must_use]
    pub const fn secret(&self) -> &[u8; 32] {
        &self.secret
    }

    /// The prologue, `"flame-network" ‖ network_id`: for a transport that shakes hands itself.
    #[must_use]
    pub fn prologue(&self) -> &[u8] {
        &self.prologue
    }

    fn builder(&self) -> Builder<'_> {
        Builder::new(params())
            .local_private_key(&self.secret)
            .and_then(|builder| builder.prologue(&self.prologue))
            .expect("the key and prologue are set once")
    }
}

impl fmt::Debug for Noise {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Noise")
            .field("key", &Hex(&self.key))
            .field("prologue", &String::from_utf8_lossy(&self.prologue))
            .finish_non_exhaustive()
    }
}

fn params() -> NoiseParams {
    PARAMS.parse().expect("the pattern is valid")
}

/// Bytes shown as hex.
struct Hex<'a>(&'a [u8]);

impl fmt::Debug for Hex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// Writes one handshake message carrying `payload`.
fn write(state: &mut HandshakeState, payload: &[u8]) -> Vec<u8> {
    let mut message = vec![0; MAX_MESSAGE];
    let len = state
        .write_message(payload, &mut message)
        .expect("a handshake payload fits a Noise message");
    message.truncate(len);
    message
}

/// Reads one handshake message; its payload, or `None` if it cannot be read.
fn read(state: &mut HandshakeState, message: &[u8]) -> Option<Vec<u8>> {
    let mut payload = vec![0; MAX_MESSAGE];
    let len = state.read_message(message, &mut payload).ok()?;
    payload.truncate(len);
    Some(payload)
}

impl Handshake for Noise {
    type Initiating = HandshakeState;
    type Responding = HandshakeState;
    type Cipher = Link;

    fn key(&self) -> LinkKey {
        self.key
    }

    fn initiate(&mut self, responder: &LinkKey, payload: &[u8]) -> (HandshakeState, Vec<u8>) {
        let mut state = self
            .builder()
            .remote_public_key(responder)
            .and_then(Builder::build_initiator)
            .expect("an initiator builds with the responder's key");
        let message = write(&mut state, payload);
        (state, message)
    }

    fn finish(&mut self, mut initiating: HandshakeState, answer: &[u8]) -> Option<(Link, Vec<u8>)> {
        let payload = read(&mut initiating, answer)?;
        let transport = initiating.into_stateless_transport_mode().ok()?;
        Some((Link(transport), payload))
    }

    fn receive(&mut self, message: &[u8]) -> Option<(HandshakeState, LinkKey, Vec<u8>)> {
        let mut state = self
            .builder()
            .build_responder()
            .expect("a responder builds");
        let payload = read(&mut state, message)?;
        let initiator = state.get_remote_static()?.try_into().ok()?;
        Some((state, initiator, payload))
    }

    fn respond(&mut self, mut responding: HandshakeState, payload: &[u8]) -> (Link, Vec<u8>) {
        let answer = write(&mut responding, payload);
        let transport = responding
            .into_stateless_transport_mode()
            .expect("IK is done after the answer");
        (Link(transport), answer)
    }
}

/// The keys of one link, both directions (NW-6).
pub struct Link(StatelessTransportState);

impl fmt::Debug for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Link")
            .field("initiator", &self.0.is_initiator())
            .finish_non_exhaustive()
    }
}

impl Cipher for Link {
    const OVERHEAD: usize = 16;

    /// # Panics
    ///
    /// If `nonce` is `2^64 − 1`, which Noise reserves, or the unit would be longer than a Noise message: the node
    /// seals neither.
    fn encrypt(&mut self, nonce: u64, plaintext: &[u8]) -> Vec<u8> {
        let mut sealed = vec![0; plaintext.len() + Self::OVERHEAD];
        let len = self
            .0
            .write_message(nonce, plaintext, &mut sealed)
            .expect("the nonce is not 2^64 - 1 and the unit fits a Noise message");
        sealed.truncate(len);
        sealed
    }

    fn decrypt(&mut self, nonce: u64, sealed: &[u8]) -> Option<Vec<u8>> {
        let mut plaintext = vec![0; sealed.len()];
        let len = self.0.read_message(nonce, sealed, &mut plaintext).ok()?;
        plaintext.truncate(len);
        Some(plaintext)
    }
}
