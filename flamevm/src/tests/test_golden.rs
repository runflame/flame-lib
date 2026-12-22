//! Frozen Cell-based consensus vectors, generated independently from descriptor
//! bytes, SHA256, and the documented radix-4 path layout (not VM encoders).

use super::test_helpers::*;
use crate::{code_root, state_root};

fn hex(bytes: &[u8]) -> std::string::String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn golden_consensus_hashes() {
    let header = || TxEntry::Header(dummy_header());
    let actor = ActorID::from([7; 32]);
    let samples = [
        (
            vec![header()],
            "bbdc11ab33c50d53c003b29031345bea4082ad79150e32c854c1f7224f3333c9",
        ),
        (
            vec![header(), TxEntry::Data(vec![1, 2, 3])],
            "b91a77db5912986f514a84597f0fae06a1e9fb7d458ddb2d89b486876fee91fd",
        ),
        (
            vec![header(), TxEntry::Fee(1000)],
            "73b3bf8b22b057d6dacd6644300fa86d52f5a7da4f635f88f9b1a7300ef744e9",
        ),
        (
            vec![
                header(),
                TxEntry::ActorSave {
                    actor: actor.clone(),
                    state: Value::Scalar(Scalar::from(42u64)),
                },
            ],
            "b7564e211ee428e683208e3335f4345bac337c00fae127c6d776f0a5aaec5e8e",
        ),
        (
            vec![
                header(),
                TxEntry::SetCode {
                    actor: actor.clone(),
                    code: crate::code_cell(&[0x1d]).unwrap(),
                },
            ],
            "411a403392920265ced1a4b4ece87e380286d4a4ac6e63e7b13e53b739e070e0",
        ),
        (
            vec![
                header(),
                TxEntry::ActorDeploy {
                    actor,
                    code: crate::code_cell(&[0x1d]).unwrap(),
                },
            ],
            "bc7376d7341da1dc9ea6bad893b54e2372d5f7f7e38ac726707256670c416dbc",
        ),
    ];
    for (entries, expected) in samples {
        assert_eq!(hex(TxID::from_log(&entries).as_bytes()), expected);
        let log = crate::TxLog::from(entries);
        let decoded: crate::TxLog = decode_envelope(&log.to_envelope().unwrap().encode()).unwrap();
        assert_eq!(decoded.effect_id(), log.effect_id());
    }
    assert_eq!(
        hex(&state_root(&Value::Scalar(Scalar::from(42u64)))),
        "e48e69492f9489e5ce7e38fb347cb9cc6eeca1fc13548883d2b5e5189640dfcb"
    );
    assert_eq!(
        hex(&code_root(&[0x1d])),
        "7e72188b8144c3677a63d3f2c2d70e33934c7a6767a55b81bf639bd1467c48ed"
    );
    assert_eq!(
        hex(&crate::code_cell(&[1, 2, 3]).unwrap().id()),
        "98cf202457011106ee0345b2b2b5cd239ce36b57997d4398614c03211139dfde"
    );
    let contract = Contract::new(
        Predicate::opaque(CompressedDecaf([0x77; 56])),
        Anchor([0x88; 32]),
        Value::Scalar(Scalar::from(9u64)),
    )
    .unwrap();
    assert_eq!(
        hex(&contract.id()),
        "ba3cd22cec39b69acc533c470010f38f413b282bd1bfba78b1d6852f7e89f497"
    );
    assert_eq!(
        hex(TxID::from_log(&[
            header(),
            TxEntry::Input(contract.id()),
            TxEntry::Output(contract)
        ])
        .as_bytes()),
        "84b02dbcaba9da209357fa6118b9610f56cc26c51ef136460798eccd1eafa4e6"
    );
    assert_ne!(
        TxID::from_log(&[header(), TxEntry::Data(vec![1]), TxEntry::Fee(7)]),
        TxID::from_log(&[header(), TxEntry::Fee(7), TxEntry::Data(vec![1])])
    );
}

/// A raw record writer independent of CellBuilder and all type codecs.
fn record(payload: &[u8], refs: &[([u8; 32], u16)]) -> Vec<u8> {
    let descriptor = payload.len() as u16 | ((refs.len() as u16) << 12);
    let mut bytes = descriptor.to_le_bytes().to_vec();
    bytes.extend_from_slice(payload);
    for (hash, depth) in refs {
        bytes.extend_from_slice(&0u16.to_le_bytes()); // ordinary level mask
        bytes.extend_from_slice(hash);
        bytes.extend_from_slice(&depth.to_le_bytes());
    }
    bytes
}

/// Independent physical-depth calculation for these fully resident, level-zero fixtures.
fn depth(cell: &Cell) -> u16 {
    cell.refs()
        .iter()
        .map(|child| depth(child.as_resident().unwrap()) + 1)
        .max()
        .unwrap_or(0)
}

#[test]
fn golden_cell_value_is_a_reference_to_raw_bytes() {
    let bytes = CellValue::from_bytes(b"abc".to_vec()).unwrap();
    let cell = bytes.as_resident().unwrap();
    assert_eq!(cell.encode_record(), record(b"abc", &[]));
    assert_eq!(hex(&cell.encode_record()), "0300616263");
    assert_eq!(
        hex(&cell.id()),
        "3da9865b43fa2ec490f78da9db16acd5638704dbce5cc7b3df2e3c7a23addf19"
    );
    let value = Value::Cell(bytes.clone()).to_cell().unwrap();
    assert_eq!(value.encode_record(), record(&[13], &[(cell.id(), 0)]));
    // Hashing places the root mask before its payload, then depths before hashes.
    let mut preimage = vec![1, 0x10, 0, 0, 13, 0, 0];
    preimage.extend_from_slice(&cell.id());
    assert_eq!(value.hash_preimage(0).unwrap(), preimage);
    assert_eq!(
        hex(&value.id()),
        "fcf99950da2237a4b452b62159bde6b96d3f2f0c7f13809f44a9dcd66796da7a"
    );
}

#[test]
fn retired_string_value_tag_is_not_reinterpreted_as_cell() {
    let cell = Cell::new(
        vec![1],
        vec![Cell::new(b"abc".to_vec(), vec![]).unwrap().into()],
    )
    .unwrap();
    assert!(matches!(
        Value::from_cell(&cell, &mut ()),
        Err(CellError::InvalidFormat)
    ));
}

#[test]
fn golden_txlog_wire_encoding() {
    let mut header = vec![0];
    header.extend_from_slice(&1u32.to_le_bytes());
    header.extend_from_slice(&7u32.to_le_bytes());
    assert_eq!(
        TxEntry::Header(TxHeader {
            version: 1,
            locktime: 7
        })
        .to_cell()
        .unwrap()
        .encode_record(),
        record(&header, &[])
    );
    for (entry, tag, data) in [
        (TxEntry::Input([0x11; 32]), 2, [0x11; 32]),
        (TxEntry::Receive([0x22; 32]), 3, [0x22; 32]),
        (
            TxEntry::ActorDestroy {
                actor: ActorID::from([7; 32]),
            },
            13,
            [7; 32],
        ),
    ] {
        assert_eq!(
            entry.to_cell().unwrap().encode_record(),
            record(&[&[tag][..], &data].concat(), &[])
        );
    }
    for (entry, tag, first, second) in [
        (
            TxEntry::IssuePriv(CompressedDecaf([0x33; 56]), CompressedDecaf([0x44; 56])),
            6,
            [0x33; 56],
            [0x44; 56],
        ),
        (
            TxEntry::Retire(CompressedDecaf([0x55; 56]), CompressedDecaf([0x66; 56])),
            7,
            [0x55; 56],
            [0x66; 56],
        ),
    ] {
        assert_eq!(
            entry.to_cell().unwrap().encode_record(),
            record(&[&[tag][..], &first, &second].concat(), &[])
        );
    }
    let issue = TxEntry::IssuePub(Scalar::from(5u64), Scalar::from(-3i64));
    assert_eq!(
        issue.to_cell().unwrap().payload(),
        [
            &[5][..],
            Scalar::from(5u64).as_bytes(),
            Scalar::from(-3i64).as_bytes()
        ]
        .concat()
    );
    assert_eq!(
        TxEntry::Fee(1000).to_cell().unwrap().encode_record(),
        record(&[&[8][..], &1000u64.to_le_bytes()].concat(), &[])
    );

    let actor = ActorID::from([7; 32]);
    for (entry, tag, child) in [
        (
            TxEntry::Data(vec![1, 2, 3]),
            1,
            Cell::new(vec![1, 2, 3], vec![]).unwrap().id(),
        ),
        (
            TxEntry::ActorSave {
                actor: actor.clone(),
                state: Value::Scalar(Scalar::from(42u64)),
            },
            9,
            state_root(&Value::Scalar(Scalar::from(42u64))),
        ),
        (
            TxEntry::SetCode {
                actor: actor.clone(),
                code: crate::code_cell(&[0x1d]).unwrap(),
            },
            10,
            code_root(&[0x1d]),
        ),
        (
            TxEntry::ActorDeploy {
                actor: actor.clone(),
                code: crate::code_cell(&[0x1d]).unwrap(),
            },
            14,
            code_root(&[0x1d]),
        ),
    ] {
        let payload = if tag == 1 {
            vec![tag]
        } else {
            [&[tag][..], &[7; 32]].concat()
        };
        assert_eq!(
            entry.to_cell().unwrap().encode_record(),
            record(&payload, &[(child, 0)])
        );
    }
    let contract = fixture_contract();
    assert_eq!(
        TxEntry::Output(contract.clone())
            .to_cell()
            .unwrap()
            .encode_record(),
        record(
            &[4],
            &[(contract.id(), depth(&contract.to_cell().unwrap()))]
        )
    );
    let message = dummy_message(50);
    assert_eq!(
        TxEntry::Send(message.clone())
            .to_cell()
            .unwrap()
            .encode_record(),
        record(&[11], &[(message.to_cell().unwrap().id(), 1)])
    );
}

#[test]
fn golden_storage_effect_wire_encoding() {
    let purchase = TxEntry::StoragePurchase {
        actor: ActorID::from([7; 32]),
        bytes: 1024,
        expiry_height: 52_500,
        fee_sparks: Scalar::from(1_000_007_630u64),
    };
    let payload = [
        &[12][..],
        &[7; 32],
        &1024u64.to_le_bytes(),
        &52_500u64.to_le_bytes(),
        Scalar::from(1_000_007_630u64).as_bytes(),
    ]
    .concat();
    assert_eq!(
        purchase.to_cell().unwrap().encode_record(),
        record(&payload, &[])
    );
}
