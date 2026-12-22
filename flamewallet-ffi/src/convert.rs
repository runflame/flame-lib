//! Byte vectors back into the fixed-size things they claim to be.
//!
//! Every byte field of an exported record arrives as a `Vec<u8>` of any
//! length, so each of these checks the length first and the encoding second,
//! and names the field it refuses.

use decaf448::scalar::Scalar as DalekScalar;
use flamevm::Scalar;

use crate::error::FlameError;

/// Exactly `N` bytes: 32 for an id, 56 for a point or a scalar.
pub(crate) fn array<const N: usize>(what: &str, bytes: &[u8]) -> Result<[u8; N], FlameError> {
    bytes
        .try_into()
        .map_err(|_| FlameError::bytes(what, format!("{} bytes, expected {N}", bytes.len())))
}

/// A canonical flavor scalar. `None` is the native flavor.
pub(crate) fn flavor(bytes: Option<&[u8]>) -> Result<Scalar, FlameError> {
    match bytes {
        None => Ok(flamevm::FLAME_FLAVOR),
        Some(bytes) => Scalar::from_bytes(array("flavor", bytes)?)
            .ok_or_else(|| FlameError::bytes("flavor", "not a canonical scalar")),
    }
}

/// A canonical blinding factor.
pub(crate) fn blinding(bytes: &[u8]) -> Result<DalekScalar, FlameError> {
    Option::from(DalekScalar::from_canonical_bytes(array("blinding", bytes)?))
        .ok_or_else(|| FlameError::bytes("blinding", "not a canonical scalar"))
}
