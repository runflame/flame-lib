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
    address: "t1pj3cpz9lkxc9c9hda40027hnl5t8ak9mhd5t6fy39xlj6xst8p88qhf0780nr58nfew9lj4vrrkltn797mwa42elds8htu0fi1emvvshhugxdgtmnlrk8t4vufkvu33e6rch2u3s4sa2pc8u2msdhl9d5uzfea6axdp4qkxx9y7u6x7pwrgp86y0y4mqpseldu",
    v: "47b16f6784414c79db089deacbcab2a4595ea071ae9a060f53421be9ce525e162daf1ba83e48420cbdbd7635be5f31627a7313f196a7e311",
    r: "0101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101",
    qty: 40000000000,
    flv: "0100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    memo: b"invoice 42",
    s: "0ca38088bfb1b05c16eded5ef57af3fd167ed8bbbb68bd249129bf2d1a0b384e705d2ff1df31d0f34e5c5fcaac18edf5cfc5f6dddaab3f6c",
    big_v: "ced8c85efc419a85ee7f1d8ebab389b33918e743c5d5c8c2b0ea8383f15b836ff2b69c1273dd74cd0d416318a4f7346f05c3404fa23c95d8",
    big_r: "e08c7dd15b10c48974de0db7d08e4a8d5420dd71b07724b593b1a25285c38d281e8d7dd36d1c7d571a2893782c0c7a4e17eba6a502ef04f9",
    x: "945f69043d549e4c34d30827c2a558f0df7a387284a23a8e9588ac468d22b65e2f9a4b678248b432be85978114dc4ea006d9022d6a794ad8",
    qty_blinding: "84bfa7fcd5e6b44c8204a7526aa73629f7e4994f469658c2b9c2822c9d44a739eb5c70df1709542c74742993c061880b1350eab6bc132d1d",
    flv_blinding: "b89f9ed5c721da4b91a080656d6d67fb95ca51cb8c529bfcf927faf7e97dc45a53ae9f03b161193bd432078c494ca4d014d8011029983608",
    siv_key: "67f8ad01b9b761c80ae062e418d10a8fba045e48ad638aa147d6356c8e8099f1",
    c_qty: "20cc83ef2ec5efadddd80d581bedc0730564ec3efaf59bd23cbb6c37d1e28112404d22a7014b8a26d56c83243fe6d60ab9134a724ebaad22",
    c_flv: "7c05d7911843661702ed0138baf6ffdb5c42dab09e9b3c2a4dab680a88ac86955af84ffb4c040d9d5cc1781a228310d43db718b463aa671c",
    tag: "7a7c8c9efe4b175649f0def235d4631d",
    note: concat!(
        "01e08c7dd15b10c48974de0db7d08e4a8d5420dd71b07724b593b1a25285c38d281e8d7dd36d1c7d571a2893782c0c7a4e17eba6a502ef04",
        "f97a7c8c9efe4b175649f0def235d4631da28e4e2f4d37190782ef1b11bb0959c36e9f57ead2cf95b2348be4b293c2e71345ea73a5f14211",
        "54e45089856c85b52e6b0b166193ee2806b8da42a2e9f1764d06d80a1ca65507bf649a",
    ),
};

/// Change, no memo: `m/35263'/1'/0'/1/0`.
const CHANGE: Vector = Vector {
    branch: util::CHANGE,
    address: "t15fuvcegds8qd0e2s52flz3fj0skktr2h6sm0u296ahmj5m3weyl49qva6pe3wxulng6s72g2edecnm2kcx2t3zk6zvf0auegi1rsyttzshjlut8a5zkrxxj5nlqqa623779mndaula8gcdzstlmhrcq02gfqr3vfzh8308xhw0gzxkt04y09wgqkuvgu6zwdts",
    v: "96600e84ebf39d2c58f66db16b44b87482bbbf140d024a7c939958ce4cd42934844d2a0983484f6eee89408d9d659aedde31f1f551f0892b",
    r: "0202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020200",
    qty: 99000000000,
    flv: "0100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    memo: b"",
    s: "a278cc650d81c0d7e550a293f145327c2d658d57d436fe28baedf72a6e2ec93f52819dd073171b9f9a350f290acb7389ed56c194b88ada13",
    big_v: "1c08b58a1797f8b3f682b0cc69527f003ba547de2ee6def3fd3a30d1417fddc7803d4848071624573c5e735dcf408d65bea4795c805b8c47",
    big_r: "88cc2a57682173123039bf5bf8074cc352830666d8ccb0841060b99d8c05c297dba5984ee7d1008d042c90951994a5c0163ef2ae95e83df1",
    x: "9415370fea0a89ed7ffcc654d366ccb3e6a8ae47b0d084f4526afc9eb8c951a8028715938c8c4b51579602689e817e215e7ebd89fdd382e2",
    qty_blinding: "a4de05c75d1cf8af95e7473b13bbfef882ddbc6316ad932c2f98a2fc9bf33497bcdd076460be0843a21240dd9e3775340a02b081785fd129",
    flv_blinding: "999faffb6d390579412e86ebc027cbea1e63d18ad31a146e41ad3995dc385ff915a694f43eb7a70a01d9a7b4caeb553d7f93e13d1c16c83a",
    siv_key: "d5087755a68eaa80d05614bb1daa0d9a2d8ae4fde982df0d49318c4e15da566f",
    c_qty: "6ad5250fcc55473919b948a590f938ca425f5ded04b4a945b00fdc5a9c8f63fca3a819a2420ee22c559c06ff41ce6855afabfef71e4969e9",
    c_flv: "067b82d6fe2f88b345ba7def92932b4b7fb4beded5b4f9621489b33b4f2e37f959171819d8d71188d17aebe9e206fffa59f6456e3b71483a",
    tag: "3f38dca7bb4548a4c8ec260c0bf31fc2",
    note: concat!(
        "0188cc2a57682173123039bf5bf8074cc352830666d8ccb0841060b99d8c05c297dba5984ee7d1008d042c90951994a5c0163ef2ae95e83d",
        "f13f38dca7bb4548a4c8ec260c0bf31fc2783b1e51959b6cccc164c6cc031940830ae683c5846b11fb8a5581f3a06559c982a626961c5e0c",
        "30e2ed0c3adcbf9ce23627aa7d17189b69c1ff51c830d9ead5",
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
