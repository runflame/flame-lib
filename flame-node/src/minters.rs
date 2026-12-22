//! Minters as BFT knows them: in each epoch, numbered by their place among the epoch's BFT keys in order, and their
//! starsig signatures of votes and proposals on decaf448.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use decaf448::{CompressedDecaf, Scalar};
use starsig::VerificationKey;

/// A BFT key: a decaf448 point, as a seal chain's `ID01` entry carries it.
pub type Key = [u8; 56];

/// The label BFT signatures are made under, apart from any other use of the key.
const LABEL: &[u8] = b"flame bft";

/// A starsig signature, as the wire carries it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Signature(pub [u8; 112]);

impl fmt::Debug for Signature {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in &self.0[..8] {
            write!(formatter, "{byte:02x}")?;
        }
        formatter.write_str("…")
    }
}

/// The keys of the minters of each epoch a node has seen, in order: a minter's number in an epoch is its place among
/// them.
#[derive(Debug, Default)]
pub struct Keys(RwLock<BTreeMap<u64, Vec<Key>>>);

impl Keys {
    /// Takes `keys` as the minters of epoch `epoch`, in place of any it had; they are put in order, once each.
    pub fn insert(&self, epoch: u64, mut keys: Vec<Key>) {
        keys.sort_unstable();
        keys.dedup();
        self.0
            .write()
            .expect("no writer panics")
            .insert(epoch, keys);
    }

    /// The key of minter `number` of epoch `epoch`.
    #[must_use]
    pub fn get(&self, epoch: u64, number: usize) -> Option<Key> {
        self.0
            .read()
            .expect("no writer panics")
            .get(&epoch)?
            .get(number)
            .copied()
    }

    /// The number of the minter of `key` in epoch `epoch`, if it is one.
    #[must_use]
    pub fn number(&self, epoch: u64, key: &Key) -> Option<usize> {
        self.0
            .read()
            .expect("no writer panics")
            .get(&epoch)?
            .binary_search(key)
            .ok()
    }
}

/// A node's signing as a minter: its secret, and the keys of the minters.
#[derive(Clone)]
pub struct Signer {
    secret: Scalar,
    key: Key,
    keys: Arc<Keys>,
}

impl fmt::Debug for Signer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Signer")
            .field("key", &CompressedDecaf(self.key))
            .finish_non_exhaustive()
    }
}

impl Signer {
    /// The signer of `secret`, its 56 bytes reduced to a scalar, reading the minters from `keys`.
    #[must_use]
    pub fn new(secret: [u8; 56], keys: Arc<Keys>) -> Self {
        let secret = Scalar::from_bytes_mod_order(secret);
        let key = VerificationKey::from_secret(&secret).to_bytes();
        Self { secret, key, keys }
    }

    /// Its BFT key.
    #[must_use]
    pub const fn key(&self) -> Key {
        self.key
    }

    /// Its number among the minters of epoch `epoch`, if it is one.
    #[must_use]
    pub fn own(&self, epoch: u64) -> Option<usize> {
        self.keys.number(epoch, &self.key)
    }

    /// Signs `message`.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> Signature {
        Signature(starsig::Signature::sign_message(LABEL, message, self.secret).to_bytes())
    }

    /// Whether `signature` is that of minter `minter` of epoch `epoch` of `message`. A minter of an epoch not known,
    /// or of the identity's key (which anyone signs for), signs nothing.
    #[must_use]
    pub fn verify(&self, epoch: u64, minter: usize, message: &[u8], signature: &Signature) -> bool {
        let Some(key) = self.keys.get(epoch, minter) else {
            return false;
        };
        if key == [0; 56] {
            return false;
        }
        starsig::Signature::from_bytes(signature.0).is_ok_and(|signature| {
            signature
                .verify_message(
                    LABEL,
                    message,
                    VerificationKey::from_compressed(CompressedDecaf(key)),
                )
                .is_ok()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A secret of its own for each `seed`.
    fn secret(seed: u8) -> [u8; 56] {
        let mut secret = [seed; 56];
        secret[55] = 0;
        secret
    }

    /// The key of the secret of `seed`.
    fn key(seed: u8) -> Key {
        Signer::new(secret(seed), Arc::default()).key()
    }

    #[test]
    fn minters_are_numbered_by_their_place_among_the_keys_of_the_epoch_in_order() {
        let keys = Keys::default();
        keys.insert(1, vec![[3; 56], [1; 56], [2; 56], [1; 56]]);
        assert_eq!(keys.get(1, 0), Some([1; 56]));
        assert_eq!(keys.get(1, 1), Some([2; 56]));
        assert_eq!(keys.get(1, 2), Some([3; 56]));
        assert_eq!(keys.get(1, 3), None);
        assert_eq!(keys.number(1, &[3; 56]), Some(2));
        assert_eq!(keys.number(1, &[4; 56]), None);
        assert_eq!(keys.number(2, &[3; 56]), None);
    }

    #[test]
    fn a_signer_is_numbered_in_each_epoch_by_its_place_there() {
        let keys = Arc::new(Keys::default());
        let signer = Signer::new(secret(1), Arc::clone(&keys));
        keys.insert(1, vec![signer.key(), [0xff; 56]]);
        keys.insert(2, vec![signer.key(), [0; 56]]);
        assert_eq!(signer.own(1), Some(0));
        assert_eq!(signer.own(2), Some(1));
        assert_eq!(signer.own(3), None);
    }

    #[test]
    fn a_signature_verifies_for_its_signer_of_the_epoch_and_message_alone() {
        let keys = Arc::new(Keys::default());
        let one = Signer::new(secret(1), Arc::clone(&keys));
        let two = Signer::new(secret(2), Arc::clone(&keys));
        keys.insert(1, vec![one.key(), two.key()]);
        keys.insert(2, vec![two.key()]);
        let signature = one.sign(b"vote");
        let number = one.own(1).expect("a minter of epoch 1");
        assert!(two.verify(1, number, b"vote", &signature));
        assert!(!two.verify(1, number, b"other vote", &signature));
        assert!(!two.verify(1, 1 - number, b"vote", &signature));
        assert!(!two.verify(2, 0, b"vote", &signature));
        assert!(!two.verify(3, number, b"vote", &signature));
    }

    #[test]
    fn a_signature_of_the_bft_key_is_bound_to_bft() {
        let keys = Arc::new(Keys::default());
        let one = Signer::new(secret(1), Arc::clone(&keys));
        keys.insert(1, vec![one.key()]);
        let other = starsig::Signature::sign_message(
            b"other use",
            b"vote",
            Scalar::from_bytes_mod_order(secret(1)),
        );
        assert!(!one.verify(1, 0, b"vote", &Signature(other.to_bytes())));
    }

    #[test]
    fn the_identity_key_signs_nothing() {
        let keys = Arc::new(Keys::default());
        let zero = Signer::new([0; 56], Arc::clone(&keys));
        assert_eq!(zero.key(), [0; 56]);
        keys.insert(1, vec![zero.key()]);
        assert!(!zero.verify(1, 0, b"vote", &zero.sign(b"vote")));
    }

    #[test]
    fn a_signature_that_is_no_signature_verifies_nothing() {
        let keys = Arc::new(Keys::default());
        keys.insert(1, vec![key(1)]);
        let one = Signer::new(secret(1), keys);
        assert!(!one.verify(1, 0, b"vote", &Signature([0xff; 112])));
    }
}
