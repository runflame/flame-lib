use decaf448::decaf::CompressedDecaf;
use merlin::Transcript;

use crate::constraints::Commitment;
use crate::contract::Predicate;
use crate::errors::VMError;

/// How many bytes a compressed group element takes.
pub const POINT_LEN: usize = 56;

/// How many bytes a Schnorr signature takes: a point and a scalar.
pub const SIGNATURE_LEN: usize = POINT_LEN + crate::scalar::SCALAR_LEN;

/// decaf448 group element on the stack — always [`POINT_LEN`] bytes on the
/// wire, but on the prover side may carry typed witness data for
/// downstream constraint-system or predicate ops.
///
/// `Opaque` is the verifier's view (and the prover's view when no
/// witness is needed). `Commitment` and `Predicate` are prover-side
/// variants that ride alongside the canonical 56-byte point. Boxed so
/// the enum stays small and the common `Opaque` path is inline.
#[derive(Clone, Debug)]
pub enum Point {
    /// Verifier-visible compressed point.
    Opaque(CompressedDecaf),
    /// Pedersen commitment witness; canonical bytes via `commitment.to_point()`.
    Commitment(Box<Commitment>),
    /// Taproot predicate witness; canonical bytes via `predicate.to_point()`.
    Predicate(Box<Predicate>),
}

impl Point {
    /// Wraps a `CompressedDecaf` as the verifier-visible `Opaque` variant.
    pub fn from_compressed(p: CompressedDecaf) -> Self {
        Point::Opaque(p)
    }

    /// Wraps 56 raw bytes as `Opaque`. Does not validate decompressability;
    /// callers that need a valid group element must check via
    /// `to_compressed().decompress()`.
    pub fn from_bytes(bytes: [u8; POINT_LEN]) -> Self {
        Point::Opaque(CompressedDecaf(bytes))
    }

    /// Constructs a witness-bearing `Commitment` variant.
    pub fn commitment(c: Commitment) -> Self {
        Point::Commitment(Box::new(c))
    }

    /// Constructs a witness-bearing `Predicate` variant.
    pub fn predicate(p: Predicate) -> Self {
        Point::Predicate(Box::new(p))
    }

    /// Returns the canonical 56-byte compressed decaf448 point. Cheap
    /// for `Opaque`; computes the point for witness-bearing variants.
    pub fn to_compressed(&self) -> CompressedDecaf {
        match self {
            Point::Opaque(c) => *c,
            Point::Commitment(c) => c.to_point(),
            Point::Predicate(p) => p.to_point(),
        }
    }

    /// Returns the canonical 56-byte form (owned). Convenience over
    /// `to_compressed().to_bytes()` for sites that just need bytes.
    pub fn to_bytes(&self) -> [u8; POINT_LEN] {
        *self.to_compressed().as_bytes()
    }

    /// Downcasts to `Commitment`. `Opaque` → `Commitment::Closed`;
    /// `Commitment` returns its witness directly; other annotations are ignored.
    pub fn to_commitment(self) -> Result<Commitment, VMError> {
        match self {
            Point::Commitment(c) => Ok(*c),
            Point::Opaque(c) => Ok(Commitment::Closed(c)),
            Point::Predicate(predicate) => Ok(Commitment::Closed(predicate.to_point())),
        }
    }

    /// Downcasts to `Predicate`. `Opaque` → `Predicate::Opaque`;
    /// `Predicate` returns its witness directly; `Commitment` errors.
    pub fn to_predicate(self) -> Result<Predicate, VMError> {
        match self {
            Point::Predicate(p) => Ok(*p),
            Point::Opaque(c) => Ok(Predicate::opaque(c)),
            Point::Commitment(_) => Err(VMError::TypeNotPoint),
        }
    }
}

/// A Merlin transcript wrapper. The transcript is boxed so this VM stack
/// value remains pointer-sized; code that owns a transcript directly can use
/// `merlin::Transcript` without this wrapper. Non-copyable in VM semantics.
///
/// Merlin's own labels are fixed here. A label the script supplies is data,
/// appended under `"label"` ahead of what it labels, so no script can write
/// where a protocol's structure goes.
///
/// Rust-`Clone` (duplicates the transcript state) — distinct from VM
/// copyability, which `is_copyable` denies.
#[derive(Clone)]
pub struct Merlin {
    transcript: Box<Transcript>,
}

/// Opaque, state-dependent fingerprint: clones the transcript and
/// squeezes 8 challenge bytes, so two transcripts in the same state
/// print the same id without revealing or disturbing the real state.
impl core::fmt::Debug for Merlin {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut probe = (*self.transcript).clone();
        let mut id = [0u8; 8];
        probe.challenge_bytes(b"flamevm.merlin.debug", &mut id);
        write!(f, "Merlin{{0x{:016x}}}", u64::from_be_bytes(id))
    }
}

impl Merlin {
    /// Creates a fresh transcript bound to `label`. Used by the
    /// `transcript` opcode.
    pub fn new(label: &[u8]) -> Self {
        let mut transcript = Box::new(Transcript::new(b"flamevm.transcript"));
        transcript.append_message(b"label", label);
        Merlin { transcript }
    }

    /// Appends `data` to the transcript under `label`. Used by the
    /// `twrite` opcode.
    pub fn write_bytes(&mut self, label: &[u8], data: &[u8]) {
        self.transcript.append_message(b"label", label);
        self.transcript.append_message(b"data", data);
    }

    /// Squeezes `n` bytes of challenge from the transcript, tagged by
    /// `label`. Used by the `tread` opcode.
    pub fn read_bytes(&mut self, label: &[u8], n: usize) -> Vec<u8> {
        let mut out = vec![0u8; n];
        self.read_into(label, &mut out);
        out
    }

    pub fn read_into(&mut self, label: &[u8], out: &mut [u8]) {
        self.transcript.append_message(b"label", label);
        self.transcript.challenge_bytes(b"challenge", out);
    }
}
