//! `flamewallet-ffi` for JavaScript, through wasm-bindgen.
//!
//! The surface is the FFI crate's, call for call, in JavaScript's idiom:
//! camelCase names, `Uint8Array` for bytes, `bigint` for every amount and
//! gas figure, string unions for enums, and a thrown `FlameError` whose
//! `kind` names the variant. Nothing here adds wallet logic; each function
//! converts, calls `flamewallet_ffi`, and converts back.
//!
//! Every call is synchronous and `buildTransfer` proves for a noticeable
//! time, so a UI runs this module in a Web Worker.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Serialize;
use wasm_bindgen::prelude::*;

mod types;

use types::{
    ContractInfo, IssuedAddress, KeyPath, Network, Opening, ReceivedNote, Transfer, TransferRequest,
};

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &'static str = include_str!("types.d.ts");

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "Network")]
    pub type JsNetwork;
    #[wasm_bindgen(typescript_type = "WalletKind")]
    pub type JsWalletKind;
    #[wasm_bindgen(typescript_type = "KeyPath")]
    pub type JsKeyPath;
    #[wasm_bindgen(typescript_type = "KeyPath | undefined")]
    pub type JsOptionalKeyPath;
    #[wasm_bindgen(typescript_type = "IssuedAddress")]
    pub type JsIssuedAddress;
    #[wasm_bindgen(typescript_type = "ContractInfo")]
    pub type JsContractInfo;
    #[wasm_bindgen(typescript_type = "Opening")]
    pub type JsOpening;
    #[wasm_bindgen(typescript_type = "ReceivedNote")]
    pub type JsReceivedNote;
    #[wasm_bindgen(typescript_type = "TransferRequest")]
    pub type JsTransferRequest;
    #[wasm_bindgen(typescript_type = "Transfer")]
    pub type JsTransfer;
    #[wasm_bindgen(typescript_type = "Uint8Array[]")]
    pub type JsProofs;
}

/// A fresh English mnemonic of `wordCount` words: 12, 15, 18, 21 or 24.
#[wasm_bindgen(js_name = generateMnemonic)]
pub fn generate_mnemonic(
    #[wasm_bindgen(js_name = wordCount)] word_count: u8,
) -> Result<String, JsValue> {
    flamewallet_ffi::generate_mnemonic(word_count).map_err(error)
}

/// Whether `phrase` is a valid mnemonic in any BIP-39 language.
#[wasm_bindgen(js_name = validateMnemonic)]
pub fn validate_mnemonic(phrase: String) -> bool {
    flamewallet_ffi::validate_mnemonic(phrase)
}

/// The 64-byte BIP-39 seed of `phrase` under `passphrase` (`""` for none).
#[wasm_bindgen(js_name = mnemonicToSeed)]
pub fn mnemonic_to_seed(phrase: String, passphrase: String) -> Result<Vec<u8>, JsValue> {
    flamewallet_ffi::mnemonic_to_seed(phrase, passphrase).map_err(error)
}

/// The predicate a payment to receiving `address` is locked with.
#[wasm_bindgen(js_name = receivingAddressToPredicate)]
pub fn receiving_address_to_predicate(
    address: String,
    network: JsNetwork,
) -> Result<Vec<u8>, JsValue> {
    let network: Network = from_js(network.into())?;
    flamewallet_ffi::receiving_address_to_predicate(address, network.into()).map_err(error)
}

/// The tracking address, `f1…` / `t1…`, that names a 56-byte predicate:
/// the first half of every receiving address it locks payments to.
#[wasm_bindgen(js_name = predicateToTrackingAddress)]
pub fn predicate_to_tracking_address(
    predicate: Vec<u8>,
    network: JsNetwork,
) -> Result<String, JsValue> {
    let network: Network = from_js(network.into())?;
    flamewallet_ffi::predicate_to_tracking_address(predicate, network.into()).map_err(error)
}

/// Whether `address` is a receiving address, `f1…e1…` / `t1…i1…`, for
/// `network`. A bad address is `false`; a `network` that is not
/// `"mainnet"` or `"testnet"` is a caller's bug and throws a `TypeError`.
#[wasm_bindgen(js_name = validateReceivingAddress)]
pub fn validate_receiving_address(address: String, network: JsNetwork) -> Result<bool, JsValue> {
    let network: Network = from_js(network.into())?;
    Ok(flamewallet_ffi::validate_receiving_address(
        address,
        network.into(),
    ))
}

/// Whether `address` is a tracking address, `f1…` / `t1…`, for `network`.
/// A whole receiving address is not one. A bad `network` throws a
/// `TypeError`, as in `validateReceivingAddress`.
#[wasm_bindgen(js_name = validateTrackingAddress)]
pub fn validate_tracking_address(address: String, network: JsNetwork) -> Result<bool, JsValue> {
    let network: Network = from_js(network.into())?;
    Ok(flamewallet_ffi::validate_tracking_address(
        address,
        network.into(),
    ))
}

/// The longest memo, in bytes, one transfer output takes.
#[wasm_bindgen(js_name = memoMaxBytes)]
pub fn memo_max_bytes() -> u32 {
    flamewallet_ffi::memo_max_bytes()
}

/// The 56-byte flavor of flames, as `decodeContract` and `openNote` give
/// a flavor.
#[wasm_bindgen(js_name = nativeFlavor)]
pub fn native_flavor() -> Vec<u8> {
    flamewallet_ffi::native_flavor()
}

/// Id, predicate, and a cleartext amount if the contract has one.
#[wasm_bindgen(js_name = decodeContract)]
pub fn decode_contract(bytes: Vec<u8>) -> Result<JsContractInfo, JsValue> {
    let info = flamewallet_ffi::decode_contract(bytes).map_err(error)?;
    Ok(to_js(&ContractInfo::from(info))?.into())
}

/// The memo of a clear `contract`, from the note a scan served after it
/// (`undefined` if none): `Wallet.openNote`'s counterpart for a cleartext
/// token. Needs no key, as the memo is public. Throws `invalidBytes` if
/// `contract` does not decode, and a `note` failure: `notClear` for any
/// other contract, `missing` without a note, and `malformed` for one longer
/// than `memoMaxBytes()`.
#[wasm_bindgen(js_name = openClearNote)]
pub fn open_clear_note(contract: Vec<u8>, note: Option<Vec<u8>>) -> Result<Vec<u8>, JsValue> {
    flamewallet_ffi::open_clear_note(contract, note).map_err(error)
}

/// Whether `opening` opens the confidential contract in `contract`.
#[wasm_bindgen(js_name = openingMatches)]
pub fn opening_matches(contract: Vec<u8>, opening: JsOpening) -> Result<bool, JsValue> {
    let opening: Opening = from_js(opening.into())?;
    flamewallet_ffi::opening_matches(contract, opening.into()).map_err(error)
}

/// `blockTx` with its proofs replaced by `proofs`, one per input in request
/// order. Proofs are neither signed nor part of the txid, so a transfer whose
/// proofs went stale when the tip moved needs no wallet: fetch fresh proofs
/// and submit the result. The txid stays.
#[wasm_bindgen(js_name = replaceProofs)]
pub fn replace_proofs(
    #[wasm_bindgen(js_name = blockTx)] block_tx: Vec<u8>,
    proofs: JsProofs,
) -> Result<Vec<u8>, JsValue> {
    let proofs: Vec<serde_bytes::ByteBuf> = from_js(proofs.into())?;
    flamewallet_ffi::replace_proofs(
        block_tx,
        proofs
            .into_iter()
            .map(serde_bytes::ByteBuf::into_vec)
            .collect(),
    )
    .map_err(error)
}

/// One account, `m/35263'/network'/0'`. Its keys live in this module's
/// memory until `free()` — or `using` — drops the handle, which zeroizes
/// them. Two calls hand key material to JavaScript, where nothing can wipe
/// it, so keep what they return as secret as the wallet: `viewKey()` reads
/// every amount and memo, and `receivingKey()` links every address.
/// Neither can spend.
#[wasm_bindgen]
pub struct Wallet(Arc<flamewallet_ffi::Wallet>);

#[wasm_bindgen]
impl Wallet {
    /// The account below a 64-byte seed, with `nextIndex` receiving
    /// addresses already issued; a new wallet passes 0.
    #[wasm_bindgen(js_name = fromSeed)]
    pub fn from_seed(
        seed: Vec<u8>,
        network: JsNetwork,
        #[wasm_bindgen(js_name = nextIndex)] next_index: u32,
    ) -> Result<Wallet, JsValue> {
        let network: Network = from_js(network.into())?;
        flamewallet_ffi::Wallet::new(seed, network.into(), next_index)
            .map(Wallet)
            .map_err(error)
    }

    /// The account below `phrase` and `passphrase`, without the caller ever
    /// seeing the seed.
    #[wasm_bindgen(js_name = fromMnemonic)]
    pub fn from_mnemonic(
        phrase: String,
        passphrase: String,
        network: JsNetwork,
        #[wasm_bindgen(js_name = nextIndex)] next_index: u32,
    ) -> Result<Wallet, JsValue> {
        let network: Network = from_js(network.into())?;
        flamewallet_ffi::Wallet::from_mnemonic(phrase, passphrase, network.into(), next_index)
            .map(Wallet)
            .map_err(error)
    }

    /// A view wallet from its bech32f view key, as `viewKey` gives it.
    /// Everything works except `buildTransfer`, which throws
    /// `notPermitted`. Only the key `viewKey` exports will do: a key from
    /// another node is accepted and silently owns nothing.
    #[wasm_bindgen(js_name = fromViewKey)]
    pub fn from_view_key(
        #[wasm_bindgen(js_name = viewKey)] view_key: String,
        network: JsNetwork,
        #[wasm_bindgen(js_name = nextIndex)] next_index: u32,
    ) -> Result<Wallet, JsValue> {
        let network: Network = from_js(network.into())?;
        flamewallet_ffi::Wallet::from_view_key(view_key, network.into(), next_index)
            .map(Wallet)
            .map_err(error)
    }

    /// A receive wallet from its bech32f receiving key, as `receivingKey`
    /// gives it. It issues addresses and finds payments; `viewKey`,
    /// `openNote` and `buildTransfer` throw `notPermitted`. Only the key
    /// `receivingKey` exports will do, as with `fromViewKey`.
    #[wasm_bindgen(js_name = fromReceivingKey)]
    pub fn from_receiving_key(
        #[wasm_bindgen(js_name = receivingKey)] receiving_key: String,
        network: JsNetwork,
        #[wasm_bindgen(js_name = nextIndex)] next_index: u32,
    ) -> Result<Wallet, JsValue> {
        let network: Network = from_js(network.into())?;
        flamewallet_ffi::Wallet::from_receiving_key(receiving_key, network.into(), next_index)
            .map(Wallet)
            .map_err(error)
    }

    /// What this wallet was built from: `spend`, `view` or `receive`.
    pub fn kind(&self) -> JsWalletKind {
        JsValue::from_str(wallet_kind(self.0.kind())).unchecked_into()
    }

    pub fn network(&self) -> Result<JsNetwork, JsValue> {
        Ok(to_js(&Network::from(self.0.network()))?.into())
    }

    /// The address and predicate at `path`, without issuing anything.
    pub fn address(&self, path: JsKeyPath) -> Result<JsIssuedAddress, JsValue> {
        let path: KeyPath = from_js(path.into())?;
        let issued = self.0.address(path.into()).map_err(error)?;
        Ok(to_js(&IssuedAddress::from(issued))?.into())
    }

    /// Issues the next receiving address and advances the counter.
    #[wasm_bindgen(js_name = nextAddress)]
    pub fn next_address(&self) -> Result<JsIssuedAddress, JsValue> {
        let issued = self.0.next_address().map_err(error)?;
        Ok(to_js(&IssuedAddress::from(issued))?.into())
    }

    /// The next receiving index not yet issued: what an app stores.
    #[wasm_bindgen(js_name = nextIndex)]
    pub fn next_index(&self) -> u32 {
        self.0.next_index()
    }

    /// Which path below `nextIndex + gap` owns `predicate`, if any.
    pub fn owns(&self, predicate: Vec<u8>, gap: u32) -> Result<JsOptionalKeyPath, JsValue> {
        let owner = self.0.owns(predicate, gap).map_err(error)?;
        Ok(to_js(&owner.map(KeyPath::from))?.into())
    }

    /// The bech32f receiving key an indexer is given.
    #[wasm_bindgen(js_name = receivingKey)]
    pub fn receiving_key(&self) -> String {
        self.0.receiving_key()
    }

    /// The bech32f view key a view wallet is built from: it reads every
    /// amount and memo but cannot spend, so store it as a secret. A
    /// receive wallet throws `notPermitted`.
    #[wasm_bindgen(js_name = viewKey)]
    pub fn view_key(&self) -> Result<String, JsValue> {
        self.0.view_key().map_err(error)
    }

    /// Opens the note a scan served with `contract` (`undefined` if none),
    /// with the key at `path`, as `owns` found it.
    #[wasm_bindgen(js_name = openNote)]
    pub fn open_note(
        &self,
        contract: Vec<u8>,
        note: Option<Vec<u8>>,
        path: JsKeyPath,
    ) -> Result<JsReceivedNote, JsValue> {
        let path: KeyPath = from_js(path.into())?;
        let received = self
            .0
            .open_note(contract, note, path.into())
            .map_err(error)?;
        Ok(to_js(&ReceivedNote::from(received))?.into())
    }

    /// Builds, proves and signs a transfer; blocks for the proof.
    #[wasm_bindgen(js_name = buildTransfer)]
    pub fn build_transfer(&self, request: JsTransferRequest) -> Result<JsTransfer, JsValue> {
        let request: TransferRequest = from_js(request.into())?;
        let transfer = self.0.build_transfer(request.into()).map_err(error)?;
        Ok(to_js(&Transfer::from(transfer))?.into())
    }
}

/// The error every call throws: an `Error` named `FlameError`, with `kind`
/// set to the variant and the variant's fields alongside.
fn error(error: flamewallet_ffi::FlameError) -> JsValue {
    use flamewallet_ffi::FlameError as E;
    let (kind, fields): (&str, Vec<(&str, JsValue)>) = match &error {
        E::InvalidMnemonic { reason } => ("invalidMnemonic", vec![("reason", reason.into())]),
        E::InvalidSeed { reason } => ("invalidSeed", vec![("reason", reason.into())]),
        E::InvalidKey { reason } => ("invalidKey", vec![("reason", reason.into())]),
        E::NotPermitted { wallet, needs } => (
            "notPermitted",
            vec![
                ("wallet", wallet_kind(*wallet).into()),
                ("needs", wallet_kind(*needs).into()),
            ],
        ),
        E::InvalidAddress { reason } => ("invalidAddress", vec![("reason", reason.into())]),
        E::InvalidKeyPath { reason } => ("invalidKeyPath", vec![("reason", reason.into())]),
        E::InvalidBytes { what, reason } => (
            "invalidBytes",
            vec![("what", what.into()), ("reason", reason.into())],
        ),
        E::KeyMismatch { input } => ("keyMismatch", vec![("input", (*input).into())]),
        E::Note { failure, reason } => (
            "note",
            vec![
                ("failure", note_failure(*failure).into()),
                ("reason", reason.into()),
            ],
        ),
        E::Transfer { reason } => ("transfer", vec![("reason", reason.into())]),
    };
    let thrown = js_sys::Error::new(&error.to_string());
    thrown.set_name("FlameError");
    // `Reflect::set` on a fresh, unfrozen Error cannot fail.
    let _ = js_sys::Reflect::set(&thrown, &"kind".into(), &kind.into());
    for (name, value) in fields {
        let _ = js_sys::Reflect::set(&thrown, &name.into(), &value);
    }
    thrown.into()
}

fn wallet_kind(kind: flamewallet_ffi::WalletKind) -> &'static str {
    use flamewallet_ffi::WalletKind as K;
    match kind {
        K::Spend => "spend",
        K::View => "view",
        K::Receive => "receive",
    }
}

fn note_failure(failure: flamewallet_ffi::NoteFailure) -> &'static str {
    use flamewallet_ffi::NoteFailure as F;
    match failure {
        F::Missing => "missing",
        F::Malformed => "malformed",
        F::UnknownVersion => "unknownVersion",
        F::Undecryptable => "undecryptable",
        F::OpeningMismatch => "openingMismatch",
        F::NotConfidential => "notConfidential",
        F::NotClear => "notClear",
    }
}

/// A value the caller shaped wrongly — a missing field, a number where a
/// `Uint8Array` goes — is refused as a `TypeError`, not as a `FlameError`:
/// it is a programming mistake, never bad data from a chain.
fn from_js<T: DeserializeOwned>(value: JsValue) -> Result<T, JsValue> {
    serde_wasm_bindgen::from_value(value)
        .map_err(|error| js_sys::TypeError::new(&error.to_string()).into())
}

/// Bytes become `Uint8Array` through `serde_bytes`, every `u64` a `bigint`,
/// and `None` is `undefined`.
fn to_js<T: Serialize>(value: &T) -> Result<JsValue, JsValue> {
    let serializer = serde_wasm_bindgen::Serializer::new()
        .serialize_large_number_types_as_bigints(true)
        .serialize_missing_as_null(false);
    value.serialize(&serializer).map_err(Into::into)
}
