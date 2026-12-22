//! How a value looks on the wire, in one place.
//!
//! A fixed-size value (a 32-byte id, a 56-byte point) is lowercase hex; a byte blob is
//! standard base64. Both encodings are serde `with` modules, so the same code
//! serves a newtype's inner field and a plain struct field. `flamed` writes
//! `genesis.json` through these very modules, which is what keeps a predicate
//! copied between that file and an RPC reply byte for byte the same.

/// `[u8; N]` as a lowercase hex string of `2 * N` characters: 32-byte ids and
/// hashes, 56-byte points.
pub mod hex {
    use serde::{Deserialize, Deserializer, Serializer};

    /// Writes the bytes as lowercase hex.
    pub fn serialize<S, const N: usize>(value: &[u8; N], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&::hex::encode(value))
    }

    /// Reads exactly `N` bytes from a hex string.
    pub fn deserialize<'de, D, const N: usize>(deserializer: D) -> Result<[u8; N], D::Error>
    where
        D: Deserializer<'de>,
    {
        // `String`, never `&str`: an internally tagged enum deserializes
        // through serde's `ContentDeserializer`, which cannot hand out a
        // borrowed `&str` from owned buffered content.
        let text = String::deserialize(deserializer)?;
        let bytes = ::hex::decode(&text)
            .map_err(|error| serde::de::Error::custom(format_args!("invalid hex: {error}")))?;
        bytes.try_into().map_err(|bytes: Vec<u8>| {
            serde::de::Error::invalid_length(
                bytes.len(),
                &format!("{N} bytes, as {} hex characters", 2 * N).as_str(),
            )
        })
    }
}

/// A byte blob as standard base64, with padding.
pub mod base64 {
    use ::base64::engine::general_purpose::STANDARD;
    use ::base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    /// Writes bytes as standard base64.
    pub fn serialize<T, S>(value: &T, serializer: S) -> Result<S::Ok, S::Error>
    where
        T: AsRef<[u8]> + ?Sized,
        S: Serializer,
    {
        serializer.serialize_str(&STANDARD.encode(value.as_ref()))
    }

    /// Reads bytes from a standard base64 string.
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        STANDARD
            .decode(text.as_bytes())
            .map_err(|error| serde::de::Error::custom(format_args!("invalid base64: {error}")))
    }
}

/// Stamps out fixed-size newtypes that ride the wire as lowercase hex.
///
/// `#[serde(transparent)]` alone would emit a JSON array of numbers; with
/// the field's `with` module it emits the bare string. The module is named by
/// an absolute path rather than `$crate`, because `$crate` is not substituted
/// inside a string literal — which is why these macros stay crate-private.
macro_rules! hex_newtype {
    ($(
        $(#[$attr:meta])*
        $name:ident: $len:literal;
    )*) => {$(
        $(#[$attr])*
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord,
            ::serde::Serialize, ::serde::Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(#[serde(with = "crate::codec::hex")] pub [u8; $len]);

        impl ::core::convert::From<[u8; $len]> for $name {
            fn from(bytes: [u8; $len]) -> Self {
                $name(bytes)
            }
        }

        impl ::core::convert::From<$name> for [u8; $len] {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl ::core::fmt::Display for $name {
            fn fmt(&self, formatter: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                formatter.write_str(&::hex::encode(self.0))
            }
        }
    )*};
}

/// Stamps out a byte-blob newtype that rides the wire as standard base64.
macro_rules! base64_newtype {
    ($(
        $(#[$attr:meta])*
        $name:ident;
    )*) => {$(
        $(#[$attr])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, ::serde::Serialize, ::serde::Deserialize)]
        #[serde(transparent)]
        pub struct $name(#[serde(with = "crate::codec::base64")] pub Vec<u8>);

        impl ::core::convert::From<Vec<u8>> for $name {
            fn from(bytes: Vec<u8>) -> Self {
                $name(bytes)
            }
        }

        impl ::core::convert::From<$name> for Vec<u8> {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl ::core::convert::AsRef<[u8]> for $name {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }
    )*};
}

pub(crate) use base64_newtype;
pub(crate) use hex_newtype;
