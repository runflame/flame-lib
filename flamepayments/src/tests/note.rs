//! Notes: the two vectors of `payments.md`, its compliance checks, one test
//! per `NoteError`, and a wallet restored from its seed.
//!
//! The hex below is copied from `payments.md` "Test vectors" and nowhere
//! else; the notes are split at the same 56-byte boundaries as there.

use decaf448::decaf::{CompressedDecaf, DecafPoint};
use decaf448::scalar::Scalar as DalekScalar;
use flamechain::utreexo::Proof;
use flamekd::{util, Network, ReceivingAddress};
use flamevm::{
    Anchor, ClearToken, Commitment, Contract, Predicate, Scalar, Token, TxHeader, TxLog, Value,
    FLAME_FLAVOR,
};
use rand::rngs::StdRng;

use super::{header, limits, native_output, output_to, outputs, publish, receive, rng};
use crate::builder::{build_transfer, sign, BuilderError, InputSpec, OutputSpec};
use crate::keys::SpendAccount;
use crate::note::{
    open_clear_note, open_note, outputs_with_notes, seal, seal_plaintext, NoteError, MEMO_MAX,
    NOTE_VERSION,
};

const SEED: [u8; 64] = [0x5e; 64];

/// A distinctive amount for the allocation every transfer here spends.
const ALLOCATION: u64 = 23_456_789_012;

/// One vector of `payments.md`, as the doc prints it.
struct Vector {
    branch: u32,
    address: &'static str,
    v: &'static str,
    r: &'static str,
    qty: u64,
    flv: &'static str,
    memo: &'static [u8],
    s: &'static str,
    big_v: &'static str,
    big_r: &'static str,
    x: &'static str,
    qty_blinding: &'static str,
    flv_blinding: &'static str,
    siv_key: &'static str,
    c_qty: &'static str,
    c_flv: &'static str,
    tag: &'static str,
    note: &'static str,
}

/// Payment with a memo: `m/35263'/1'/0'/0/0`.
const PAYMENT: Vector = Vector {
    branch: util::RECEIVING,
    address: "t1p33f8237kyaftnka2gg68a5h2fl3rr0wxry09z98zqq3ym709accsehq7n83sshe96k0qt8rs0ktnmds5afxzpkm2crsdxu5i1nfya74ad8w04j70k7wf0vmtjw3wrd6cj0ge9eglhpqz6pqv8d6v4a3ll90erlns5r67y0ycglcpj858t690tgq3xlcay6aka",
    v: "65263e9e178732d5be15a7e0d9fd2485fb92d3247e88b58643dc66c25c35399c5b5d2b9d803677421e400862ad4d2cfff766046f7727673f",
    r: "0101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101",
    qty: 40000000000,
    flv: "0100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    memo: b"invoice 42",
    s: "0c6293aa3eb13a95cedd5211a3f697527f118dee30c8f288a71001126fcf2f718866e0f4cf1842f92eacf02ce383ecb9edb0a7526106db56",
    big_v: "9a49df57ad3b9f5979f6f392f66d72745c36eb127a325ca3f70805a081876e995ec7ff2bf23fce141ebc479308fe0323d0ebd15eb40226fe",
    big_r: "e08c7dd15b10c48974de0db7d08e4a8d5420dd71b07724b593b1a25285c38d281e8d7dd36d1c7d571a2893782c0c7a4e17eba6a502ef04f9",
    x: "50de363de1dba6ab3fe4f408ee557b0e0259eb40846df01680020a721041054c2aaf3bde3ee783b19477e45f3bff5cacc8f01de8d168974f",
    qty_blinding: "d3da03bdbe09146a1e801b1c087eea2064ae300cb40a1193c148ba627421067995c866ef4256bb5d6d9ee95808263af1244c1448a2653413",
    flv_blinding: "7193f14d93a776cf4ad48323d4adb24f394bf29074a539a9e1de63ddf22d5ca56204eb1d7d388f9102ec985c64b98115d02b13ce40b48939",
    siv_key: "53fa1e8edf606cae565b3152bf7b04c48a3b2b9e86bd07390e18390173a1874c",
    c_qty: "e0c6cfa43c57bc5797be4dc194dd7be20c102b2c394eab7a6af08e990993e2ad03d163b901c136397b26584c9630c578bce3c7f72589e551",
    c_flv: "fe437411e470b7b096a63c9aea8dd9965b4b542c11bcaa4a964f5f2e0af87ad1be6f1df6dc7854657851796d3863069fc68c962e7c515061",
    tag: "cf7d49bd4436c91ec49c1ba4838e008c",
    note: concat!(
        "01e08c7dd15b10c48974de0db7d08e4a8d5420dd71b07724b593b1a25285c38d281e8d7dd36d1c7d571a2893782c0c7a4e17eba6a502ef04",
        "f9cf7d49bd4436c91ec49c1ba4838e008c53cccf431e3d37e13e9ebfda838b8a7beed8aa24dbff6fd503dced6c0849e1b221d286b9a2254e",
        "19350aaa9c04047094f658c3b4c24d9a623063c52aada5297b3802f2081b1368b96d9c",
    ),
};

/// Change, no memo: `m/35263'/1'/0'/1/0`.
const CHANGE: Vector = Vector {
    branch: util::CHANGE,
    address: "t1u6svphqwzxstm2f8tj4al7fhg8vjxc45qjpnlgf2u55xmec20x7s0uzfgatmwm6aplf0z8wnr6sgegmh69v9kukxxczg6hjki1ds5m5pkvk24x2mnacg0jxvnaktn2dv3ydv3gt7237l89uksryh7qyn6fsqjpm7246qlprve43pjnlac6gzxzxdmcdv3w0xxl",
    v: "2459eaa3b838406fd5648a90710fc56d7e5b6af16bb15e468ee2e5203189659ab908d1dfaefd6a87f0c3bb2bdda602574fd625e00cc84a22",
    r: "0202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020200",
    qty: 99000000000,
    flv: "0100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    memo: b"",
    s: "e6a0c0dc0e11a0bda9275cabdff93741d92362b404833fa12ae5286de70a79bd07f0494757b76f5d0fd2f11dd31ea08ca377d1585b72c636",
    big_v: "6c29ba06ccb2aa656e7dc21f23327db2e6a6b2246b2285f951f7ce5e5a0325fc024f4980241df955d03e11b33588653ff71a408c2337786b",
    big_r: "88cc2a57682173123039bf5bf8074cc352830666d8ccb0841060b99d8c05c297dba5984ee7d1008d042c90951994a5c0163ef2ae95e83df1",
    x: "e48b9ed0bbc3cfbc63c362e78a41be71b4840b206486b83ae764518cc4eb0a69b9ec825f5bbd92510156c507aa5774ec527cf2537f0f6919",
    qty_blinding: "3aa3c13b28113b5cc1e96295ba8cf13d199a4bb2bea8fd97d015b7a2b174a1818691c30717ab12725490c27200e76a536c6dc30b27c5fb20",
    flv_blinding: "cf7b698e903eb0b2af5461554c3a561cbdf4059914309c779444536c2af46ef1265fb3d4e0de084d9cc04e5586ec93bf044010c7c1742139",
    siv_key: "d5515977d8e24b7bf53cba21196c77b1a2d8421982862333d0bcc359a8da6fb8",
    c_qty: "74c12b04e26b540f1bb975b6fb4cbf3c0dcb85e932e48c9b5d055540a08c4708a7eec5ba325a9e0a81c62c09b72a6280efa96b4c44a7dbd0",
    c_flv: "1c653ba4e956b5344de277bacee8a89c9640ff30e543cf600454fd84e326b16bbd1e291db7a4d2625e349ff1dc12d51326b912fd78067e8d",
    tag: "290e511edad86ccdb7a3641309f06444",
    note: concat!(
        "0188cc2a57682173123039bf5bf8074cc352830666d8ccb0841060b99d8c05c297dba5984ee7d1008d042c90951994a5c0163ef2ae95e83d",
        "f1290e511edad86ccdb7a3641309f064443aff153a07b59d594e78e7f54f0810b01288e638b62571c71db70cf2e36faa4202b6db73b4a900",
        "6fd18c67512bb434b8ebb5147bccbc63a92106ee3da742a98e",
    ),
};

fn hex32(text: &str) -> [u8; 56] {
    hex::decode(text)
        .expect("hex")
        .try_into()
        .expect("56 bytes")
}

/// Seals the vector's output from the sender's side, checks every derived
/// value against the doc, then opens the note from the recipient's side.
fn check(vector: &Vector) {
    // The zero seed is the doc's; `v` pins the derivation path before
    // anything is derived from it.
    let account = SpendAccount::from_seed(&[0u8; 64], Network::Testnet, 0).expect("account");
    let address = account.address_at(vector.branch, 0).expect("address");
    let v = account
        .viewing_key_at(vector.branch, 0)
        .expect("viewing key");
    assert_eq!(hex::encode(v.as_bytes()), vector.v, "v");
    assert_eq!(address.to_bech32(Network::Testnet), vector.address);
    let s = address.spending_key().compress();
    assert_eq!(hex::encode(s.as_bytes()), vector.s, "S");
    assert_eq!(
        hex::encode(address.viewing_key().compress().as_bytes()),
        vector.big_v,
        "V"
    );
    assert_eq!(hex::encode(FLAME_FLAVOR.as_bytes()), vector.flv, "flv");

    // Sender.
    let r = DalekScalar::from_canonical_bytes(hex32(vector.r)).expect("a canonical r");
    let sealed = seal(&address, &r, vector.qty, FLAME_FLAVOR, vector.memo);
    let secrets = &sealed.secrets;
    let big_r = DecafPoint::mul_base(&r).compress();
    assert_eq!(hex::encode(big_r.as_bytes()), vector.big_r, "R");
    assert_eq!(hex::encode(secrets.x.as_bytes()), vector.x, "X");
    assert_eq!(
        hex::encode(secrets.qty_blinding.as_bytes()),
        vector.qty_blinding,
        "qty_blinding"
    );
    assert_eq!(
        hex::encode(secrets.flv_blinding.as_bytes()),
        vector.flv_blinding,
        "flv_blinding"
    );
    assert_eq!(hex::encode(secrets.siv_key), vector.siv_key, "siv_key");
    let c_qty = Commitment::blinded_with_factor(Scalar::from(vector.qty), secrets.qty_blinding);
    let c_flv = Commitment::blinded_with_factor(FLAME_FLAVOR, secrets.flv_blinding);
    assert_eq!(
        hex::encode(c_qty.to_point().as_bytes()),
        vector.c_qty,
        "C_qty"
    );
    assert_eq!(
        hex::encode(c_flv.to_point().as_bytes()),
        vector.c_flv,
        "C_flv"
    );
    assert_eq!(hex::encode(&sealed.note[57..73]), vector.tag, "tag");
    assert_eq!(hex::encode(&sealed.note), vector.note, "note");
    assert_eq!(sealed.note.len(), 137 + vector.memo.len());

    // Recipient. A contract cell encodes only the commitment points, so the
    // contract rebuilt from the opening has the published contract's id.
    let token = Token::from_opening(
        Scalar::from(vector.qty),
        FLAME_FLAVOR,
        secrets.qty_blinding,
        secrets.flv_blinding,
    )
    .expect("a u64 quantity");
    let published = Contract::new(
        Predicate::opaque(s),
        Anchor([0x07; 32]),
        Value::Token(token),
    )
    .expect("a token is portable");
    let note = hex::decode(vector.note).expect("hex");
    let received =
        open_note(&published, Some(&note), &address, &v).expect("the recipient opens the note");
    assert_eq!(received.opening.qty, vector.qty);
    assert_eq!(received.opening.flv, FLAME_FLAVOR);
    assert_eq!(
        hex::encode(received.opening.qty_blinding.as_bytes()),
        vector.qty_blinding
    );
    assert_eq!(
        hex::encode(received.opening.flv_blinding.as_bytes()),
        vector.flv_blinding
    );
    assert_eq!(received.memo, vector.memo);

    // Printing what was received names the memo's length and nothing else.
    assert_eq!(format!("{:?}", received.opening), "Opening { .. }");
    assert_eq!(
        format!("{received:?}"),
        format!(
            "ReceivedNote {{ opening: Opening {{ .. }}, memo_len: {}, .. }}",
            vector.memo.len()
        )
    );
}

#[test]
fn the_payment_vector() {
    check(&PAYMENT);
}

#[test]
fn the_change_vector() {
    check(&CHANGE);
}

fn account() -> SpendAccount {
    SpendAccount::from_seed(&SEED, Network::Testnet, 0).expect("account from seed")
}

/// A cleartext allocation under `RECEIVING/0`, spent as a clear input.
fn allocation(account: &SpendAccount, qty: u64) -> InputSpec {
    let contract = Contract::new(
        account.predicate_at(util::RECEIVING, 0).expect("predicate"),
        Anchor([0x07; 32]),
        Value::ClearToken(ClearToken::new(Scalar::from(qty), FLAME_FLAVOR)),
    )
    .expect("a clear token is portable");
    let key = account.spending_key_at(util::RECEIVING, 0).expect("key");
    InputSpec::clear(contract, Proof::Transient, key).expect("clear input")
}

/// The allocation, split into `outputs` with no fee, signed and published.
fn transfer(account: &SpendAccount, outputs: &[OutputSpec], rng: &mut StdRng) -> TxLog {
    let total = outputs.iter().map(|output| output.qty).sum();
    let unsigned = build_transfer(
        &[allocation(account, total)],
        outputs,
        0,
        header(),
        limits(),
        rng,
    )
    .expect("build");
    let key = account.spending_key_at(util::RECEIVING, 0).expect("key");
    let tx = sign(unsigned, &[key]).expect("sign");
    publish(&tx).1
}

/// A contract built by hand for `address` under a known `r`, the way the
/// vectors are, with the honest note beside it.
fn by_hand(address: &ReceivingAddress, r: &DalekScalar, qty: u64) -> (Contract, Vec<u8>) {
    let sealed = seal(address, r, qty, FLAME_FLAVOR, b"");
    let token = Token::from_opening(
        Scalar::from(qty),
        FLAME_FLAVOR,
        sealed.secrets.qty_blinding,
        sealed.secrets.flv_blinding,
    )
    .expect("a u64 quantity");
    let contract = Contract::new(
        Predicate::opaque(address.spending_key().compress()),
        Anchor([0x07; 32]),
        Value::Token(token),
    )
    .expect("a token is portable");
    (contract, sealed.note.clone())
}

/// One published output to `RECEIVING/1` with its note, and the keys that
/// open it.
struct Paid {
    contract: Contract,
    note: Vec<u8>,
    address: ReceivingAddress,
    v: DalekScalar,
}

fn paid(seed: u64) -> Paid {
    let account = account();
    let address = account.address_at(util::RECEIVING, 1).expect("address");
    let log = transfer(
        &account,
        &[native_output(address, ALLOCATION)],
        &mut rng(seed),
    );
    let (contract, note) = output_to(&log, &address);
    Paid {
        contract: contract.clone(),
        note: note.expect("every output has a note").to_vec(),
        address,
        v: account.viewing_key_at(util::RECEIVING, 1).expect("key"),
    }
}

impl Paid {
    fn open(&self, note: &[u8]) -> Result<crate::note::ReceivedNote, NoteError> {
        open_note(&self.contract, Some(note), &self.address, &self.v)
    }
}

// ── The compliance checks of `payments.md` ─────────────────────────────

#[test]
fn two_outputs_to_one_address_have_different_r() {
    let account = account();
    let address = account.address_at(util::RECEIVING, 1).expect("address");
    let log = transfer(
        &account,
        &[
            native_output(address, ALLOCATION / 2),
            native_output(address, ALLOCATION - ALLOCATION / 2),
        ],
        &mut rng(30),
    );
    let notes: Vec<&[u8]> = outputs_with_notes(&log)
        .into_iter()
        .map(|(_, note)| note.expect("every output has a note"))
        .collect();
    assert_eq!(notes.len(), 2);
    assert_ne!(notes[0][1..57], notes[1][1..57], "a fresh R per output");

    // And both open: the recipient tells them apart by nothing but R.
    let v = account.viewing_key_at(util::RECEIVING, 1).expect("key");
    let mut qtys: Vec<u64> = outputs_with_notes(&log)
        .into_iter()
        .map(|(contract, note)| {
            open_note(contract, note, &address, &v)
                .expect("opens")
                .opening
                .qty
        })
        .collect();
    qtys.sort();
    assert_eq!(qtys, vec![ALLOCATION / 2, ALLOCATION - ALLOCATION / 2]);
}

#[test]
fn an_identity_or_invalid_r_is_malformed() {
    let paid = paid(31);
    paid.open(&paid.note).expect("the untouched note opens");

    let mut identity = paid.note.clone();
    identity[1..57].copy_from_slice(CompressedDecaf::default().as_bytes());
    assert_eq!(paid.open(&identity).unwrap_err(), NoteError::Malformed);

    // Not a canonical field element, so no decaf448 encoding.
    let mut invalid = paid.note.clone();
    invalid[1..57].copy_from_slice(&[0xff; 56]);
    assert!(CompressedDecaf(hex32(&"ff".repeat(56)))
        .decompress()
        .is_none());
    assert_eq!(paid.open(&invalid).unwrap_err(), NoteError::Malformed);
}

// ── One test per `NoteError` ───────────────────────────────────────────

#[test]
fn no_note_is_missing() {
    let paid = paid(32);
    assert_eq!(
        open_note(&paid.contract, None, &paid.address, &paid.v).unwrap_err(),
        NoteError::Missing
    );
}

/// Step 4's three checks, in the doc's order: empty, then the version, then
/// the length. A one-byte note is malformed or of an unknown version,
/// depending on that byte alone.
#[test]
fn a_short_note_is_malformed() {
    let paid = paid(33);
    assert_eq!(paid.open(&[]).unwrap_err(), NoteError::Malformed);
    assert_eq!(
        paid.open(&[NOTE_VERSION]).unwrap_err(),
        NoteError::Malformed
    );
    assert_eq!(
        paid.open(&paid.note[..136]).unwrap_err(),
        NoteError::Malformed,
        "136 bytes is one short of an empty memo"
    );
    assert_eq!(
        paid.open(&[0x02]).unwrap_err(),
        NoteError::UnknownVersion(0x02)
    );
}

#[test]
fn a_non_canonical_flavor_is_malformed() {
    let account = account();
    let address = account.address_at(util::RECEIVING, 2).expect("address");
    let v = account.viewing_key_at(util::RECEIVING, 2).expect("key");
    let r = DalekScalar::from(0x7e57u64);
    let (contract, _) = by_hand(&address, &r, 5_000);

    // Authentic, so only step 7 can refuse it.
    let mut plaintext = 5_000u64.to_le_bytes().to_vec();
    plaintext.extend_from_slice(&[0xff; 56]);
    let note = seal_plaintext(&address, &r, &plaintext);
    assert_eq!(
        open_note(&contract, Some(&note), &address, &v).unwrap_err(),
        NoteError::Malformed
    );
}

#[test]
fn another_version_is_unknown() {
    let paid = paid(34);
    let mut note = paid.note.clone();
    note[0] = 0x02;
    assert_eq!(
        paid.open(&note).unwrap_err(),
        NoteError::UnknownVersion(0x02)
    );
}

#[test]
fn a_flipped_ciphertext_bit_is_undecryptable() {
    let paid = paid(35);
    let mut note = paid.note.clone();
    *note.last_mut().expect("a ciphertext") ^= 0x01;
    assert_eq!(paid.open(&note).unwrap_err(), NoteError::Undecryptable);
}

#[test]
fn the_wrong_viewing_key_is_undecryptable() {
    let paid = paid(36);
    let wrong = account().viewing_key_at(util::RECEIVING, 2).expect("key");
    assert_eq!(
        open_note(&paid.contract, Some(&paid.note), &paid.address, &wrong).unwrap_err(),
        NoteError::Undecryptable
    );
}

#[test]
fn a_note_that_misstates_the_amount_is_an_opening_mismatch() {
    let account = account();
    let address = account.address_at(util::RECEIVING, 2).expect("address");
    let v = account.viewing_key_at(util::RECEIVING, 2).expect("key");
    let r = DalekScalar::from(0x0dd5u64);
    let (contract, honest) = by_hand(&address, &r, 5_000);
    open_note(&contract, Some(&honest), &address, &v).expect("the honest note opens");

    // The same key and the same blinding factors, one spark more.
    let mut plaintext = 5_001u64.to_le_bytes().to_vec();
    plaintext.extend_from_slice(FLAME_FLAVOR.as_bytes());
    let lie = seal_plaintext(&address, &r, &plaintext);
    assert_eq!(
        open_note(&contract, Some(&lie), &address, &v).unwrap_err(),
        NoteError::OpeningMismatch
    );
}

/// Step 2 comes before step 3: a clear token is refused whether or not an
/// entry follows it.
#[test]
fn a_clear_token_is_not_confidential() {
    let paid = paid(37);
    let account = account();
    let clear = Contract::new(
        account.predicate_at(util::RECEIVING, 1).expect("predicate"),
        Anchor([0x07; 32]),
        Value::ClearToken(ClearToken::new(Scalar::from(ALLOCATION), FLAME_FLAVOR)),
    )
    .expect("a clear token is portable");
    for note in [None, Some(paid.note.as_slice())] {
        assert_eq!(
            open_note(&clear, note, &paid.address, &paid.v).unwrap_err(),
            NoteError::NotConfidential
        );
    }
}

/// A clear output's note is its memo, checked: only after a `ClearToken`,
/// only if present, and no longer than any memo a sender writes.
#[test]
fn a_clear_note_is_its_memo() {
    let paid = paid(37);
    let account = account();
    let clear = Contract::new(
        account.predicate_at(util::RECEIVING, 1).expect("predicate"),
        Anchor([0x07; 32]),
        Value::ClearToken(ClearToken::new(Scalar::from(ALLOCATION), FLAME_FLAVOR)),
    )
    .expect("a clear token is portable");

    assert_eq!(
        open_clear_note(&clear, Some(b"audit")),
        Ok(b"audit".to_vec())
    );
    assert_eq!(open_clear_note(&clear, Some(&[])), Ok(Vec::new()));
    let longest = vec![0xab; MEMO_MAX];
    assert_eq!(open_clear_note(&clear, Some(&longest)), Ok(longest));
    assert_eq!(
        open_clear_note(&clear, Some(&vec![0xab; MEMO_MAX + 1])),
        Err(NoteError::Malformed)
    );
    assert_eq!(open_clear_note(&clear, None), Err(NoteError::Missing));
    // A confidential output's note is no clear memo, whatever it holds.
    for note in [None, Some(paid.note.as_slice())] {
        assert_eq!(
            open_clear_note(&paid.contract, note),
            Err(NoteError::NotClear)
        );
    }
}

// ── Where a note may and may not travel ────────────────────────────────

#[test]
fn a_moved_note_is_undecryptable() {
    let account = account();
    let first = account.address_at(util::RECEIVING, 1).expect("address");
    let second = account.address_at(util::RECEIVING, 2).expect("address");
    let log = transfer(
        &account,
        &[
            native_output(first, ALLOCATION / 2),
            native_output(second, ALLOCATION - ALLOCATION / 2),
        ],
        &mut rng(38),
    );
    let (_, first_note) = output_to(&log, &first);
    let (second_contract, second_note) = output_to(&log, &second);
    let second_v = account.viewing_key_at(util::RECEIVING, 2).expect("key");
    open_note(second_contract, second_note, &second, &second_v).expect("its own note opens");

    assert_eq!(
        open_note(second_contract, first_note, &second, &second_v).unwrap_err(),
        NoteError::Undecryptable
    );
}

/// A wallet restored from its seed has issued nothing, and still finds and
/// opens every output it owns, change included.
#[test]
fn a_restored_wallet_opens_its_payment_and_its_change() {
    let sender = account();
    let paid_to = sender.address_at(util::RECEIVING, 3).expect("address");
    let change_to = sender.address_at(util::CHANGE, 2).expect("address");
    let memo = b"rent, september".to_vec();
    let log = transfer(
        &sender,
        &[
            OutputSpec {
                memo: memo.clone(),
                ..native_output(paid_to, 7_000_000_000)
            },
            native_output(change_to, ALLOCATION - 7_000_000_000),
        ],
        &mut rng(39),
    );

    let restored = account();
    assert_eq!(restored.next_index(), 0, "nothing issued");
    let mut found = Vec::new();
    for (contract, note) in outputs_with_notes(&log) {
        let (branch, n) = restored
            .owns(&contract.predicate.to_point(), 5)
            .expect("the restored wallet owns every output");
        let received = open_note(
            contract,
            note,
            &restored.address_at(branch, n).expect("address"),
            &restored.viewing_key_at(branch, n).expect("key"),
        )
        .expect("the restored wallet opens every note");
        found.push((branch, n, received.opening.qty, received.memo));
    }
    found.sort();
    assert_eq!(
        found,
        vec![
            (util::RECEIVING, 3, 7_000_000_000, memo),
            (util::CHANGE, 2, ALLOCATION - 7_000_000_000, Vec::new()),
        ]
    );
}

// ── The memo, the order, and the hedge ─────────────────────────────────

#[test]
fn a_memo_of_memo_max_bytes_builds_and_opens_and_one_more_does_not() {
    let account = account();
    let address = account.address_at(util::RECEIVING, 1).expect("address");
    let memo: Vec<u8> = (0..MEMO_MAX).map(|i| (i % 251) as u8).collect();
    let mut rng = rng(40);

    let longest = OutputSpec {
        memo: memo.clone(),
        ..native_output(address, ALLOCATION)
    };
    let log = transfer(&account, &[longest], &mut rng);
    let (_, note) = output_to(&log, &address);
    assert_eq!(
        note.expect("a note").len(),
        cells::MAX_CELL_PAYLOAD,
        "the longest note fills one Cell payload"
    );
    let (_, received) = receive(&log, &account, util::RECEIVING, 1);
    assert_eq!(received.memo, memo);

    let too_long = OutputSpec {
        memo: vec![0; MEMO_MAX + 1],
        ..native_output(address, ALLOCATION)
    };
    let Err(error) = build_transfer(
        &[allocation(&account, ALLOCATION)],
        &[too_long],
        0,
        header(),
        limits(),
        &mut rng,
    ) else {
        panic!("a memo past MEMO_MAX does not fit a note");
    };
    assert!(
        matches!(error, BuilderError::MemoTooLong(len) if len == MEMO_MAX + 1),
        "got {error:?}"
    );
}

#[test]
fn outputs_appear_in_ascending_quantity_commitment_order() {
    let account = account();
    let specs: Vec<OutputSpec> = (0..5u32)
        .map(|n| {
            native_output(
                account
                    .address_at(util::RECEIVING, 10 + n)
                    .expect("address"),
                ALLOCATION / 5 + u64::from(n),
            )
        })
        .collect();
    let mut specs = specs;
    let last = specs.last_mut().expect("five outputs");
    last.qty = ALLOCATION - (0..4).map(|n| ALLOCATION / 5 + n).sum::<u64>();
    let log = transfer(&account, &specs, &mut rng(41));

    let points: Vec<[u8; 56]> = outputs(&log)
        .iter()
        .map(|contract| match contract.payload() {
            Value::Token(token) => token.qty().to_point().to_bytes(),
            other => panic!("a transfer creates tokens, got {other:?}"),
        })
        .collect();
    let mut sorted = points.clone();
    sorted.sort();
    assert_eq!(points.len(), 5);
    assert_eq!(points, sorted, "sorted by enc(C_qty), compared as bytes");

    // Every output is followed by its note.
    assert!(outputs_with_notes(&log)
        .iter()
        .all(|(_, note)| note.is_some()));
}

/// The hedge binds the transfer's contents. From one generator state, the
/// same transfer draws the same `r` for its first output, and the same
/// input spent under another header, or to other outputs, draws another,
/// although that output pays the same address.
#[test]
fn one_generator_state_does_not_repeat_r_across_transfers() {
    let account = account();
    let address = account.address_at(util::RECEIVING, 1).expect("address");
    let other = account.address_at(util::RECEIVING, 2).expect("address");
    let r_of = |header: TxHeader, outputs: &[OutputSpec]| {
        let unsigned = build_transfer(
            &[allocation(&account, ALLOCATION)],
            outputs,
            0,
            header,
            limits(),
            &mut rng(42),
        )
        .expect("build");
        let (_, note) = output_to(unsigned.log(), &address);
        note.expect("a note")[1..57].to_vec()
    };
    let whole = [native_output(address, ALLOCATION)];
    let first = r_of(header(), &whole);
    assert_eq!(
        first,
        r_of(header(), &whole),
        "the control: the same transfer from the same state draws the same r"
    );
    let later = TxHeader {
        locktime: 1,
        ..header()
    };
    assert_ne!(first, r_of(later, &whole), "another locktime");
    let split = [
        native_output(address, ALLOCATION - 1),
        native_output(other, 1),
    ];
    assert_ne!(first, r_of(header(), &split), "other outputs");
}
