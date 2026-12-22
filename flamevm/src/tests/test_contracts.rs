//! Tests for contracts.

#![allow(unused_imports)]

use super::test_helpers::*;
use crate::state_root;

#[test]
fn open_executes_direct_policy_cell_with_semantic_authentication_and_bytecode_dispatch() {
    let selected = ScriptBuilder::new()
        .drop_() // unit request; return the locked token payload
        .return_()
        .to_cell()
        .unwrap();
    let hidden = ScriptBuilder::new()
        .push_int(0u64)
        .verify()
        .to_cell()
        .unwrap();
    let dispatch = ScriptBuilder::new()
        .run_slice()
        .push_int(1u64)
        .load_ref()
        .roll_k(1)
        .drop_()
        .exec()
        .to_cell()
        .unwrap();
    let full = Cell::new(
        dispatch.payload().to_vec(),
        vec![hidden.clone().into(), selected.clone().into()],
    )
    .unwrap();
    let partial = Cell::new(
        dispatch.payload().to_vec(),
        vec![hidden.prune(1).unwrap().into(), selected.into()],
    )
    .unwrap();
    assert_eq!(full.hash(0).unwrap(), partial.hash(0).unwrap());
    assert_ne!(full.id(), partial.id());
    let key = Predicate::unspendable_key();
    let predicate = Predicate::taproot(key, &full).unwrap();
    let contract = Contract::new(
        predicate.clone(),
        Anchor([7; 32]),
        Value::ClearToken(ClearToken::new(Scalar::from(42u64), FLAME_FLAVOR)),
    )
    .unwrap();
    let program = ScriptBuilder::new()
        .push_cell(CellValue::contract(contract).unwrap())
        .input()
        .push_point(*key.as_bytes())
        .push_cell(partial)
        .push_int(10_000u64)
        .push_int(0u64)
        .open()
        .verify()
        .push_point(*key.as_bytes())
        .output();
    let tx = program
        .build_tx(dummy_header(), crate::Limits { gas: 1_000_000 })
        .unwrap()
        .without_signature()
        .unwrap();
    let decoded = crate::ExternalTx::from_bytes_bounded(
        &tx.to_bytes().unwrap(),
        1,
        tx.script.len(),
        tx.proof_bytes().len(),
    )
    .unwrap();
    decoded.verify(crate::Limits { gas: 1_000_000 }).unwrap();
    assert!(!decoded.witnesses().contains(&hidden.id()));
    // No native branch lookup: a single program Cell works without a tree builder.
    let direct = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_cell()
        .unwrap();
    let direct_predicate = Predicate::taproot(key, &direct).unwrap();
    let mut vm = vm_with_script(
        ScriptBuilder::new()
            .push_int(7u64)
            .push_point(*direct_predicate.to_point().as_bytes())
            .contract()
            .push_point(*key.as_bytes())
            .push_cell(direct.clone())
            .push_int(10_000u64)
            .push_int(0u64)
            .open(),
    );
    run_to_end(&mut vm).unwrap();
    assert_int(&vm.current_call.stack[1], Scalar::ONE);
    let mut pruned = vm_with_script(
        ScriptBuilder::new()
            .push_int(7u64)
            .push_point(*direct_predicate.to_point().as_bytes())
            .contract()
            .push_point(*key.as_bytes())
            .push_cell(direct.prune(1).unwrap())
            .push_int(10_000u64)
            .push_int(0u64)
            .open(),
    );
    assert!(matches!(
        run_to_end(&mut pruned),
        Err(VMError::Cell(CellError::PrunedCell))
    ));
}

#[test]
fn open_pruned_exec_target_restores_contract_and_portable_linear_argument() {
    let branch = ScriptBuilder::new()
        .push_int(1u64)
        .roll_k(2)
        .push_int(0u64)
        .push_int(2u64)
        .dict()
        .return_()
        .to_cell()
        .unwrap();
    let full = ScriptBuilder::new()
        .push_cell(branch.clone())
        .exec()
        .to_cell()
        .unwrap();
    let partial = Cell::new(
        full.payload().to_vec(),
        vec![branch.prune(1).unwrap().into()],
    )
    .unwrap();
    let key = Predicate::unspendable_key();
    let predicate = Predicate::taproot(key, &full).unwrap();
    let contract = Contract::new(
        predicate,
        Anchor([11; 32]),
        Value::ClearToken(ClearToken::new(Scalar::from(42u64), FLAME_FLAVOR)),
    )
    .unwrap();
    let id = contract.id();
    let mut vm = vm_with_script(ScriptBuilder::new().open());
    vm.current_call.stack = vec![
        Value::Contract(Box::new(contract)),
        Value::Point(Point::from_compressed(key)),
        Value::Cell(partial.into()),
        Value::Scalar(Scalar::from(10_000u64)),
        Value::ClearToken(ClearToken::new(Scalar::from(9u64), FLAME_FLAVOR)),
    ];
    run_to_end(&mut vm).unwrap();
    assert!(matches!(&vm.current_call.stack[0], Value::Contract(c) if c.id() == id));
    assert!(
        matches!(&vm.current_call.stack[1], Value::ClearToken(t) if t.qty() == Scalar::from(9u64))
    );
    assert_int(&vm.current_call.stack[2], Scalar::ZERO);
    assert!(vm.current_call.gas_used < 10_000);
}

#[test]
fn open_refunds_unused_gas_on_success_or_failure_but_not_exhaustion() {
    let key = Predicate::unspendable_key();
    for (code, success, exhausts) in [
        (
            ScriptBuilder::new()
                .drop_()
                .drop_()
                .push_int(0u64)
                .return_(),
            true,
            false,
        ),
        (ScriptBuilder::new().push_int(0u64).verify(), false, false),
        (ScriptBuilder::new().label(0).jump(0), false, true),
    ] {
        let code = code.to_cell().unwrap();
        let contract = Contract::new(
            Predicate::taproot(key, &code).unwrap(),
            Anchor([1; 32]),
            Value::Scalar(Scalar::ONE),
        )
        .unwrap();
        let mut spent = Vec::new();
        for grant in [1_000, 2_000] {
            let mut vm = vm_with_script(ScriptBuilder::new().open());
            vm.current_call.stack = vec![
                Value::Contract(Box::new(contract.clone())),
                Value::Point(Point::from_compressed(key)),
                Value::Cell(code.clone().into()),
                Value::Scalar(Scalar::from(grant as u64)),
                Value::Scalar(Scalar::ZERO),
            ];
            run_to_end(&mut vm).unwrap();
            assert_int(
                vm.current_call.stack.last().unwrap(),
                Scalar::from(success as u64),
            );
            spent.push(vm.current_call.gas_used);
        }
        if exhausts {
            assert_eq!(spent[1] - spent[0], 1_000);
        } else {
            assert_eq!(spent[0], spent[1]);
            assert!(spent[0] > 0);
            assert!(spent[0] < 1_000);
        }
    }
}

#[test]
fn executable_predicate_helper_dispatches_all_branches_in_multilevel_trees() {
    for count in [1, 2, 4, 5, 17] {
        let programs = (0..count)
            .map(|index| {
                ScriptBuilder::new()
                    .drop_() // unit request
                    .drop_()
                    .push_int(index as u64)
                    .return_()
            })
            .collect();
        let tree = PredicateTree::from_scripts(None, programs, [4; 32]).unwrap();
        for index in 0..count {
            let mut vm = vm_with_script(
                ScriptBuilder::new()
                    .push_int(7u64)
                    .push_point(*tree.point.as_bytes())
                    .contract()
                    .push_taproot_proof(&tree, index)
                    .unwrap()
                    .push_int(10_000u64)
                    .push_int(0u64)
                    .open(),
            );
            run_to_end(&mut vm).unwrap();
            assert_eq!(vm.current_call.stack.len(), 2);
            assert_int(&vm.current_call.stack[0], Scalar::from(index as u64));
            assert_int(&vm.current_call.stack[1], Scalar::ONE);
        }
    }
}

// A hostile Dict count must not cause count-sized allocation.
#[test]
fn contract_decode_rejects_payload_count_bomb() {
    let mut dict = CellBuilder::new();
    dict.store_u64(u64::MAX)
        .unwrap()
        .store_u8(3)
        .unwrap()
        .store_ref(CellRef::resident(Cell::new(vec![], vec![]).unwrap()))
        .unwrap();
    let mut contract = CellBuilder::new();
    contract
        .store_bytes(&[2; 32])
        .unwrap()
        .store_bytes(&[0; 32])
        .unwrap()
        .store_u8(2)
        .unwrap()
        .store_ref(CellRef::resident(dict.build()))
        .unwrap();
    assert!(Contract::from_cell(&contract.build(), &mut ()).is_err());
}

#[test]
fn contract_opcode_requires_seeded_anchor() {
    // push:7 (payload), pushpoint(some), contract —
    // run from an ExternalRoot frame whose last_anchor is `None`
    // (no prior `op_input` to seed it). `op_contract` must hard-fail.
    let script = ScriptBuilder::new()
        .push_int(7u64)
        .push_point([0xaa; 56])
        .contract()
        .to_bytecode();
    let mut vm = vm_external_with_script(script);
    let err = run_to_end(&mut vm).unwrap_err();
    assert!(matches!(err, VMError::AnchorMissing));
}

#[test]
fn contract_opcode_builds_a_contract_and_ratchets_anchor() {
    // Seed an anchor, then build a contract.
    let script = ScriptBuilder::new()
        .push_int(7u64)
        .push_point([0xaa; 56])
        .contract()
        .to_bytecode();
    let mut vm = vm_with_script(script);
    let seed = Anchor([0x42; 32]);
    vm.last_anchor = Some(seed);
    run_to_end(&mut vm).unwrap();
    // The contract took the LEFT half of split(seed) as its anchor;
    // last_anchor is now the RIGHT half.
    let (expected_left, expected_right) = seed.split();
    assert_eq!(vm.current_call.stack.len(), 1);
    match &vm.current_call.stack[0] {
        Value::Contract(c) => {
            assert_eq!(c.anchor.0, expected_left.0);
            assert_eq!(vm.last_anchor.unwrap().0, expected_right.0);
        }
        other => panic!("expected Contract, got {}", value_kind(other)),
    }
}

#[test]
fn contract_opcode_rejects_non_portable_payload() {
    // Merlin is always non-portable.
    let script = ScriptBuilder::new()
        .push_literal(CellValue::from_bytes(Vec::<u8>::new()).unwrap()) // empty label
        .transcript() // → Merlin (non-portable)
        .push_point([0xaa; 56])
        .contract()
        .to_bytecode();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    assert!(matches!(
        run_to_end(&mut vm).unwrap_err(),
        VMError::NonPortableInOutput
    ));
}

#[test]
fn contract_constructor_rejects_nested_non_portable_payload() {
    let mut inner = Dict::new();
    inner.insert(Scalar::ZERO, Value::Merlin(Merlin::new(b"test")));
    let mut outer = Dict::new();
    outer.insert(Scalar::ZERO, Value::Dict(inner));
    assert!(!outer.is_portable());

    assert!(matches!(
        Contract::new(
            Predicate::opaque(CompressedDecaf([2u8; 56])),
            Anchor([0u8; 32]),
            Value::Dict(outer),
        ),
        Err(VMError::NonPortableInOutput)
    ));
}

#[test]
fn contract_is_noncopyable_and_nondroppable() {
    // build contract, then dup → TypeNotCopyable
    let script = ScriptBuilder::new()
        .push_int(7u64)
        .push_point([0xaa; 56])
        .contract()
        .dup_k(0)
        .to_bytecode();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    assert!(matches!(
        run_to_end(&mut vm).unwrap_err(),
        VMError::TypeNotCopyable
    ));

    // build contract, then drop → TypeNotDroppable
    let script = ScriptBuilder::new()
        .push_int(7u64)
        .push_point([0xaa; 56])
        .contract()
        .drop_()
        .to_bytecode();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    assert!(matches!(
        run_to_end(&mut vm).unwrap_err(),
        VMError::TypeNotDroppable
    ));
}

#[test]
fn output_opcode_emits_to_txlog_without_pushing() {
    let script = ScriptBuilder::new()
        .push_int(7u64)
        .push_point([0xaa; 56])
        .output()
        .to_bytecode();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    run_to_end(&mut vm).unwrap();
    // Stack is empty.
    assert!(vm.current_call.stack.is_empty());
    // Txlog has Header + one Output entry. The Header is always
    // emitted at VM::new so TxID::from_log binds to
    // version + locktime alongside the effects.
    assert_eq!(vm.txlog.len(), 2);
    assert!(matches!(vm.txlog[0], TxEntry::Header(_)));
    match &vm.txlog[1] {
        TxEntry::Output(_) => {}
        _ => panic!("expected Output entry"),
    }
}

#[test]
fn open_with_valid_taproot_proof_runs_program() {
    // Discard the unit request and payload, then return scalar-zero unit.
    // The parent receives [unit=0, success=1].
    let inner_program = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    let (tree, cp) = build_predicate_with_program(&inner_program, 7);
    let pred_point = tree.point;

    let mut program = ScriptBuilder::new()
        .push_int(5u64) // payload
        .push_point(*pred_point.as_bytes())
        .contract();
    program = push_taproot_proof_to_program(program, &cp);
    let script = program
        .push_int(1024u64) // gas
        .push_int(0u64) // unit request
        .open();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    run_to_end(&mut vm).unwrap();
    // Parent stack: [unit=0, success=1].
    assert_eq!(vm.current_call.stack.len(), 2);
    assert_int(&vm.current_call.stack[0], Scalar::from(0u64));
    assert_int(&vm.current_call.stack[1], Scalar::from(1u64));
}

#[test]
fn taproot_program_larger_than_one_cell_opens_through_continuations() {
    let mut branch = ScriptBuilder::new().drop_().drop_();
    for _ in 0..=cells::MAX_CELL_PAYLOAD {
        branch = branch.nop();
    }
    let branch = branch.push_int(0u64).return_().to_bytecode();
    assert!(branch.len() > cells::MAX_CELL_PAYLOAD);

    // The program is a Cell-backed predicate with explicit exec continuations.
    // Its native graph is carried by the outer program's references.
    let tree = PredicateTree::scripts_only(vec![branch], TEST_BLINDING_KEY).unwrap();
    let proof = test_taproot_proof(&tree, 0).unwrap();
    let contract = Contract::new(
        Predicate::opaque(tree.point),
        Anchor([0xb7; 32]),
        Value::Scalar(Scalar::ONE),
    )
    .unwrap();
    let outer = ScriptBuilder::new()
        .push_cell(CellValue::contract(contract).unwrap())
        .input();
    let outer = push_taproot_proof_to_program(outer, &proof)
        .push_int(100_000u64)
        .push_int(0u64)
        .open()
        .verify()
        .drop_();

    let gens = PedersenGens::default();
    let result = Prover::prove(&gens, outer, dummy_header(), 1_000_000).unwrap();
    let verified = Verifier::verify_cell_with_cells(
        &gens,
        result.program.clone(),
        result.proof.as_ref().unwrap(),
        dummy_header(),
        1_000_000,
        None,
        &result.cells,
    )
    .unwrap();
    assert_eq!(verified.txid, result.txid);
    assert_eq!(verified.gas_used, result.gas_used);
}

#[test]
fn open_with_wrong_program_hard_fails() {
    let real = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    let fake = ScriptBuilder::new()
        .nop()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    let (tree, _) = build_predicate_with_program(&real, 7);
    let (_, fake_proof) = build_predicate_with_program(&fake, 7);
    let program = ScriptBuilder::new()
        .push_int(5u64)
        .push_point(*tree.point.as_bytes())
        .contract();
    let script = push_taproot_proof_to_program(program, &fake_proof)
        .push_int(10_000u64)
        .push_int(0u64)
        .open();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    assert!(matches!(
        run_to_end(&mut vm),
        Err(VMError::TaprootProofMismatch)
    ));
}

/// Private allocation assignments survive only behind authenticated script bytes.
#[test]
fn open_preserves_alloc_witnesses_from_predicate_builder() {
    let inner = ScriptBuilder::new()
        .drop_() // unit request
        .drop_()
        .alloc(Some(Scalar::from(7u64)))
        .expr()
        .alloc(Some(Scalar::from(3u64)))
        .expr()
        .add()
        .alloc(Some(Scalar::from(10u64)))
        .expr()
        .eq()
        .verify()
        .push_int(0u64)
        .return_();
    let tree = PredicateTree::from_scripts(None, vec![inner], TEST_BLINDING_KEY).unwrap();
    let contract = Contract::new(
        Predicate::opaque(tree.point),
        Anchor([0xa1; 32]),
        Value::Dict(Dict::new()),
    )
    .unwrap();
    let outer = ScriptBuilder::new()
        .push_cell(CellValue::contract(contract).unwrap())
        .input()
        .push_taproot_proof(&tree, 0)
        .unwrap()
        .push_int(100_000u64)
        .push_int(0u64)
        .open()
        .verify()
        .drop_();
    let gens = bulletproofs::PedersenGens::default();
    let result = Prover::prove(&gens, outer, dummy_header(), 1_000_000).unwrap();
    let verified = Verifier::verify_cell_with_cells(
        &gens,
        result.program.clone(),
        result.proof.as_ref().unwrap(),
        dummy_header(),
        1_000_000,
        None,
        &result.cells,
    )
    .unwrap();
    assert_eq!(verified.txid, result.txid);
    assert_eq!(verified.gas_used, result.gas_used);
}

#[test]
fn open_passes_one_dict_argument_after_payload() {
    // The frame receives payload 10 and one Dict request with two fields.
    // Extract both fields, add them to the payload, and return one scalar.
    let inner_program = ScriptBuilder::new()
        .push_int(0u64)
        .get()
        .roll_k(1)
        .drop_()
        .roll_k(1)
        .push_int(1u64)
        .get()
        .roll_k(1)
        .drop_()
        .roll_k(1)
        .drop_()
        .add()
        .add()
        .return_()
        .to_bytecode();
    let (tree, cp) = build_predicate_with_program(&inner_program, 11);
    let pred_point = tree.point;

    let mut program = ScriptBuilder::new()
        .push_int(10u64) // payload
        .push_point(*pred_point.as_bytes())
        .contract();
    program = push_taproot_proof_to_program(program, &cp);
    let script = program
        .push_int(1024u64) // gas
        .push_int(20u64)
        .push_int(0u64)
        .push_int(30u64)
        .push_int(1u64)
        .push_int(2u64)
        .dict()
        .open();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    run_to_end(&mut vm).unwrap();
    assert_eq!(vm.current_call.stack.len(), 2);
    assert_int(&vm.current_call.stack[0], Scalar::from(60u64));
    assert_int(&vm.current_call.stack[1], Scalar::from(1u64));
}

#[test]
fn failed_open_restores_contract_and_explicit_bearers() {
    let inner = ScriptBuilder::new().push_int(0u64).verify().to_bytecode();
    let (tree, proof) = build_predicate_with_program(&inner, 12);
    let payload_token = Token::cleartext(Scalar::from(31u64), FLAME_FLAVOR).unwrap();
    let contract = Contract::new(
        Predicate::opaque(tree.point),
        Anchor([0x31; 32]),
        Value::Token(payload_token.clone()),
    )
    .expect("token payload is portable");
    let contract_id = contract.id();

    let clear = ClearToken::new(Scalar::from(37u64), FLAME_FLAVOR);
    let dict_token = Token::cleartext(Scalar::from(41u64), FLAME_FLAVOR).unwrap();
    let mut dict = Dict::new();
    dict.insert(Scalar::ZERO, Value::Token(dict_token.clone()));
    let expected_dict_root = state_root(&Value::Dict(dict.clone()));
    let argument = Value::Dict(Dict::from_values(vec![
        Value::ClearToken(clear),
        Value::Dict(dict),
    ]));

    let mut vm = vm_with_script(ScriptBuilder::new().open());
    vm.last_anchor = Some(Anchor([0x42; 32]));
    vm.current_call.stack = vec![
        Value::Contract(Box::new(contract)),
        Value::Point(Point::from_compressed(proof.internal_key)),
        Value::Cell(proof.root.clone().into()),
        Value::Scalar(Scalar::from(10_000u64)),
        argument,
    ];

    run_to_end(&mut vm).unwrap();

    assert_eq!(vm.current_call.stack.len(), 3);
    let Value::Contract(restored_contract) = &vm.current_call.stack[0] else {
        panic!("expected restored Contract");
    };
    assert_eq!(restored_contract.id(), contract_id);
    assert!(matches!(
        restored_contract.payload(),
        Value::Token(token) if token.qty() == payload_token.qty() && token.flv() == payload_token.flv()
    ));
    let Value::Dict(restored_argument) = &vm.current_call.stack[1] else {
        panic!("expected restored request Dict");
    };
    assert!(matches!(
        restored_argument.get(&Scalar::ZERO).unwrap(),
        Value::ClearToken(token) if token.qty() == clear.qty() && token.flv() == clear.flv()
    ));
    assert_eq!(
        state_root(restored_argument.get(&Scalar::ONE).unwrap()),
        expected_dict_root
    );
    let Value::Dict(restored_dict) = restored_argument.get(&Scalar::ONE).unwrap() else {
        panic!("expected restored Dict");
    };
    assert!(matches!(
        restored_dict.get(&Scalar::ZERO),
        Some(Value::Token(token)) if token.qty() == dict_token.qty() && token.flv() == dict_token.flv()
    ));
    assert_int(&vm.current_call.stack[2], Scalar::ZERO);
}

#[test]
fn predicate_tree_new_validates_inputs() {
    // Empty programs → EmptyPredicateTree.
    let secret = DalekScalar::from(1u64);
    let ik = (DECAF_BASEPOINT_TABLE * &secret).compress();
    assert!(matches!(
        PredicateTree::new(Some(ik), Vec::new(), TEST_BLINDING_KEY).unwrap_err(),
        VMError::EmptyPredicateTree
    ));
    // Garbage internal_key bytes → InvalidPoint.
    let bad = CompressedDecaf([0xff; 56]); // not a valid Ristretto point
    assert!(matches!(
        PredicateTree::new(Some(bad), vec![vec![0x1d]], TEST_BLINDING_KEY).unwrap_err(),
        VMError::InvalidPoint
    ));
    // None → unspendable internal key (B_blinding). Succeeds and
    // produces a tree whose internal key is the unspendable point.
    let tree = PredicateTree::new(None, vec![vec![0x1d]], TEST_BLINDING_KEY).unwrap();
    assert_eq!(*tree.internal_key(), Predicate::unspendable_key());
    // scripts_only is the documented convenience wrapper for the same
    // pattern; it must produce an identical tree.
    let via_helper = PredicateTree::scripts_only(vec![vec![0x1d]], TEST_BLINDING_KEY).unwrap();
    assert_eq!(via_helper.point, tree.point);
}

#[test]
fn scripts_only_predicate_opens_via_program_path() {
    // End-to-end: build a scripts-only predicate, lock a contract under
    // it, and unlock via `open` with the script-path proof. Leaf
    // `drop, drop, push:0, return` drains the request and payload and exits the
    // isolated frame (ADR 0013).
    let program = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    let tree = PredicateTree::scripts_only(vec![program.clone()], TEST_BLINDING_KEY).unwrap();
    let cp = test_taproot_proof(&tree, 0).unwrap();
    let pred_point = tree.point;

    let mut p = ScriptBuilder::new()
        .push_int(5u64) // payload
        .push_point(*pred_point.as_bytes())
        .contract();
    p = push_taproot_proof_to_program(p, &cp);
    let script = p
        .push_int(1024u64) // gas
        .push_int(0u64) // unit request
        .open();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    run_to_end(&mut vm).unwrap();
    // Parent stack: [unit=0, success=1].
    assert_eq!(vm.current_call.stack.len(), 2);
    assert_int(&vm.current_call.stack[0], Scalar::from(0u64));
    assert_int(&vm.current_call.stack[1], Scalar::from(1u64));
}

#[test]
fn multi_leaf_predicate_each_program_unlocks_via_its_path() {
    let programs = (0..3)
        .map(|n| {
            let mut p = ScriptBuilder::new().drop_().drop_();
            for _ in 0..n {
                p = p.nop();
            }
            p.push_int(0u64).return_().to_bytecode()
        })
        .collect::<Vec<_>>();
    for index in 0..programs.len() {
        let (tree, proof) = build_multi_leaf_predicate(programs.clone(), index, 11 + index as u64);
        let p = ScriptBuilder::new()
            .push_int(5u64)
            .push_point(*tree.point.as_bytes())
            .contract();
        let p = push_taproot_proof_to_program(p, &proof)
            .push_int(10_000u64)
            .push_int(0u64)
            .open();
        let mut vm = vm_with_script(p);
        vm.last_anchor = Some(Anchor([0x42; 32]));
        run_to_end(&mut vm).unwrap();
        assert_eq!(vm.current_call.stack.len(), 2);
        assert_int(&vm.current_call.stack[0], Scalar::ZERO);
        assert_int(&vm.current_call.stack[1], Scalar::ONE);
    }
}

#[test]
fn multi_leaf_predicate_tampered_dispatcher_cannot_be_opened() {
    let program = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    let (tree, mut proof) = build_multi_leaf_predicate(vec![program.clone(), program], 0, 7);
    proof.root = Cell::new(vec![0], proof.root.refs().to_vec()).unwrap();
    let p = ScriptBuilder::new()
        .push_int(5u64)
        .push_point(*tree.point.as_bytes())
        .contract();
    let p = push_taproot_proof_to_program(p, &proof)
        .push_int(10_000u64)
        .push_int(0u64)
        .open();
    let mut vm = vm_with_script(p);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    assert!(matches!(
        run_to_end(&mut vm),
        Err(VMError::TaprootProofMismatch)
    ));
}

#[test]
fn taproot_proof_for_out_of_range_index_errors() {
    let secret = DalekScalar::from(1u64);
    let ik = (DECAF_BASEPOINT_TABLE * &secret).compress();
    let tree =
        PredicateTree::new(Some(ik), vec![vec![0x1d], vec![0x1c]], TEST_BLINDING_KEY).unwrap();
    assert!(matches!(
        test_taproot_proof(&tree, 5).unwrap_err(),
        VMError::ProgramIndexOutOfRange
    ));
}

//
// A contract's payload bytes can only return to the stack via `open`,
// `signtx`, or `signcall` — each of which consumes the source contract
// and records (open) or defers (signtx/signcall) an authorization
// check. There is no "transfer the contract handle into a new output"
// shortcut, because `Value::Contract` is non-portable and the contract
// construction opcodes (`contract`, `output`) reject non-portable
// payload items.

#[test]
fn output_rejects_contract_as_payload_item() {
    // Build contract A, then attempt to put its handle in a new output payload.
    let script = ScriptBuilder::new()
        .push_int(5u64)
        .push_point([0xaa; 56])
        .contract() // contract A → on stack
        .push_point([0xbb; 56])
        .output()
        .to_bytecode();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    assert!(matches!(
        run_to_end(&mut vm).unwrap_err(),
        VMError::NonPortableInOutput
    ));
}

#[test]
fn contract_opcode_rejects_contract_as_payload_item() {
    // Symmetric protection on the `contract` construction op.
    let script = ScriptBuilder::new()
        .push_int(5u64)
        .push_point([0xaa; 56])
        .contract() // contract A
        .push_point([0xbb; 56])
        .contract() // attempted outer contract
        .to_bytecode();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    assert!(matches!(
        run_to_end(&mut vm).unwrap_err(),
        VMError::NonPortableInOutput
    ));
}

#[test]
fn output_rejects_dict_containing_a_contract() {
    // A stack-local Dict may hold a Contract, but its sticky portability flag
    // prevents the whole Dict from crossing an output boundary.
    let script = ScriptBuilder::new()
        .push_int(5u64)
        .push_point([0xaa; 56])
        .contract() // contract A on stack
        .push_int(0u64) // key = 0
        .push_int(1u64) // 1 pair
        .dict() // non-portable Dict { 0: contractA }
        .push_point([0xbb; 56])
        .output()
        .to_bytecode();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    assert!(matches!(
        run_to_end(&mut vm).unwrap_err(),
        VMError::NonPortableInOutput
    ));
}

#[test]
fn contract_decode_rejects_empty_input() {
    let err = decode_contract_dropping_ok(&[]).unwrap_err();
    assert!(matches!(err, VMError::MalformedContractEncoding));
}

#[test]
fn contract_decode_rejects_missing_header() {
    let cell = Cell::new(vec![], vec![]).unwrap();
    assert!(Contract::from_cell(&cell, &mut ()).is_err());
}

#[test]
fn contract_decode_rejects_short_anchor() {
    let cell = Cell::new(vec![0; 63], vec![]).unwrap();
    assert!(Contract::from_cell(&cell, &mut ()).is_err());
}

#[test]
fn contract_decode_rejects_nested_nonportable_payload_at_contract_boundary() {
    let mut inner = Dict::new();
    inner.insert(
        Scalar::ZERO,
        Value::ClearToken(ClearToken::new(Scalar::from(-1i64), FLAME_FLAVOR)),
    );
    let mut outer = Dict::new();
    outer.insert(Scalar::ZERO, Value::Dict(inner));
    let mut builder = CellBuilder::new();
    builder
        .store_bytes(&[0xaa; 32])
        .unwrap()
        .store_bytes(&[0; 32])
        .unwrap()
        .store(&Value::Dict(outer))
        .unwrap();
    assert!(Contract::from_cell(&builder.build(), &mut ()).is_err());
}

#[test]
fn contract_decode_rejects_unknown_payload_tag() {
    let mut builder = CellBuilder::new();
    builder
        .store_bytes(&[0xaa; 32])
        .unwrap()
        .store_bytes(&[0; 32])
        .unwrap()
        .store_u8(255)
        .unwrap();
    assert!(Contract::from_cell(&builder.build(), &mut ()).is_err());
}

#[test]
fn input_pushes_contract_seeds_anchor_and_emits_txlog() {
    let contract = fixture_contract();
    let expected_id = contract.id();
    let mut vm = vm_external_with_script(
        ScriptBuilder::new()
            .push_cell(CellValue::contract(contract).unwrap())
            .input(),
    );
    run_to_end(&mut vm).unwrap();
    assert_eq!(vm.current_call.stack.len(), 1);
    assert!(matches!(&vm.current_call.stack[0], Value::Contract(c) if c.id() == expected_id));
    assert_eq!(vm.last_anchor.unwrap().0, expected_id);
    assert_eq!(vm.txlog.len(), 2);
    assert!(matches!(vm.txlog[0], TxEntry::Header(_)));
    assert!(matches!(vm.txlog[1], TxEntry::Input(id) if id == expected_id));
}

#[test]
fn input_requires_cell_on_top() {
    // A Scalar is not a Contract root Cell.
    let mut vm = vm_external_with_script(Vec::new());
    vm.push_value(Value::Scalar(Scalar::from(7u64)));
    let err = vm.op_input().unwrap_err();
    assert!(matches!(err, VMError::TypeNotCell));
}

#[test]
fn input_resolves_the_contract_root_reference_and_rejects_pruned_or_missing_bodies() {
    let root = fixture_contract().to_cell().unwrap();
    let reference: CellRef = root.clone().into();
    let program = |reference: CellRef| ScriptBuilder::new().push_cell(reference).input();
    let mut resident = vm_external_with_script(program(reference.clone()));
    run_to_end(&mut resident).unwrap();
    let cells = CellIndex::collect(Arc::new(root.clone())).unwrap();
    let mut unloaded = vm_external_with_script(program(reference.to_unloaded()).with_cells(cells));
    run_to_end(&mut unloaded).unwrap();
    assert_eq!(
        resident.current_call.gas_used,
        unloaded.current_call.gas_used
    );
    assert!(matches!(&unloaded.current_call.stack[0], Value::Contract(c) if c.id() == root.id()));

    let mut missing = vm_external_with_script(program(reference.to_unloaded()));
    assert!(
        matches!(run_to_end(&mut missing), Err(VMError::Cell(CellError::MissingCell(id))) if id == root.id())
    );
    assert_eq!(missing.txlog.len(), 1);
    assert!(missing.last_anchor.is_none());

    let mut pruned = vm_external_with_script(program(root.prune(1).unwrap().into()));
    assert!(matches!(
        run_to_end(&mut pruned),
        Err(VMError::Cell(CellError::PrunedCell))
    ));
    assert_eq!(pruned.txlog.len(), 1);
    assert!(pruned.last_anchor.is_none());
}

#[test]
fn input_rejects_a_private_contract_witness_for_another_public_root() {
    let contract = fixture_contract();
    let mut other = contract.clone();
    other.anchor = Anchor([0x99; 32]);
    let root = contract.to_cell().unwrap();
    let mut vm = vm_external_with_script(ScriptBuilder::new().push_cell(root.clone()).input());
    vm.contract_witnesses.insert(root.id(), other);
    assert!(matches!(
        run_to_end(&mut vm),
        Err(VMError::MalformedContractEncoding)
    ));
    assert_eq!(vm.txlog.len(), 1);
    assert!(vm.last_anchor.is_none());
}

#[test]
fn input_does_not_treat_contract_id_bytes_as_a_contract_body() {
    let contract = fixture_contract();
    let mut vm = vm_external_with_script(
        ScriptBuilder::new()
            .with_cells(contract.to_envelope().unwrap().cells().clone())
            .push_cell(Cell::new(contract.id().to_vec(), vec![]).unwrap())
            .input(),
    );
    assert!(matches!(run_to_end(&mut vm), Err(VMError::Cell(_))));
    assert_eq!(vm.txlog.len(), 1);
}

#[test]
fn input_rejects_nonportable_bearers_in_a_fabricated_contract_cell() {
    let mut builder = CellBuilder::new();
    Predicate::opaque(Predicate::unspendable_key())
        .encode(&mut builder)
        .unwrap();
    builder.store_bytes(&[0x55; 32]).unwrap();
    // Encoders permit diagnostic data; input admission must still reject a debt.
    Value::ClearToken(ClearToken::new(Scalar::from(-1i64), FLAME_FLAVOR))
        .encode(&mut builder)
        .unwrap();
    let mut vm = vm_external_with_script(ScriptBuilder::new().push_cell(builder.build()).input());
    assert!(matches!(
        run_to_end(&mut vm),
        Err(VMError::Cell(CellError::InvalidFormat))
    ));
    assert_eq!(vm.txlog.len(), 1);
    assert!(vm.last_anchor.is_none());
}

#[test]
fn input_rejects_malformed_bytes() {
    // Random non-canonical bytes on the stack.
    let mut vm = vm_external_with_script(Vec::new());
    vm.push_value(witness_cell(
        CellValue::from_bytes(vec![0xffu8; 8]).unwrap(),
    ));
    let err = vm.op_input().unwrap_err();
    assert!(matches!(err, VMError::Cell(_)));
}

#[test]
fn input_rejects_trailing_bytes_after_contract_encoding() {
    let root = fixture_contract().to_cell().unwrap();
    let mut bytes = root.payload().to_vec();
    bytes.push(0);
    let mut vm = vm_external_with_script(Vec::new());
    vm.push_value(Value::Cell(
        Cell::new(bytes, root.refs().to_vec()).unwrap().into(),
    ));
    assert!(matches!(
        vm.op_input(),
        Err(VMError::Cell(CellError::TrailingBytes))
    ));
}

#[test]
fn input_in_internal_context_errors_external_only() {
    // Drive `0x90` through `step_internal` — dispatch must surface
    // `ExternalOnly` because internal transactions cannot consume
    // Utreexo entries.
    let mut vm = vm_with_script(ScriptBuilder::new().input().to_bytecode());
    // Even with a well-formed Contract Cell on the stack, internal context
    // rejects the opcode before any decoding happens.
    vm.push_value(Value::Cell(fixture_contract().to_cell().unwrap().into()));
    let err = vm.step_internal().unwrap_err();
    assert!(matches!(err, VMError::ExternalOnly));
}

#[test]
fn input_then_output_anchor_chain() {
    let contract = fixture_contract();
    let expected = Anchor(contract.id());
    let mut vm = vm_external_with_script(
        ScriptBuilder::new()
            .push_cell(CellValue::contract(contract).unwrap())
            .input(),
    );
    run_to_end(&mut vm).unwrap();
    assert_eq!(vm.last_anchor.unwrap().0, expected.0);
    let _consumed = vm.pop_value().unwrap().to_contract().unwrap();
    vm.push_value(Value::Scalar(Scalar::from(5u64)));
    vm.push_value(Value::Point(Point::from_bytes([0xbb; 56])));
    vm.op_output().unwrap();
    assert!(vm.current_call.stack.is_empty());
    assert_eq!(vm.txlog.len(), 3);
    assert!(matches!(vm.txlog[1], TxEntry::Input(_)));
    assert!(matches!(&vm.txlog[2], TxEntry::Output(c) if c.anchor == expected.split().0));
    assert_eq!(vm.last_anchor.unwrap(), expected.split().1);
}

#[test]
fn input_via_step_external_dispatch() {
    let contract = fixture_contract();
    let expected = contract.id();
    let mut vm = vm_external_with_script(
        ScriptBuilder::new()
            .with_cells(CellIndex::collect(Arc::new(contract.to_cell().unwrap())).unwrap())
            .input(),
    );
    vm.push_value(Value::Cell(contract.to_cell().unwrap().into()));
    assert!(vm.step_external(&mut StubDelegate::new()).unwrap());
    assert!(matches!(&vm.current_call.stack[0], Value::Contract(c) if c.id() == expected));
    assert_eq!(vm.txlog.len(), 2);
    assert!(matches!(vm.txlog[1], TxEntry::Input(id) if id == expected));
}

#[test]
fn external_tx_one_input_one_output_via_signtx() {
    let input = fixture_contract();
    let input_id = input.id();
    let predicate = input.predicate.to_point();
    let (left, right) = Anchor(input_id).split();
    let program = ScriptBuilder::new()
        .push_cell(CellValue::contract(input).unwrap())
        .input()
        .signtx()
        .drop_()
        .push_int(42u64)
        .push_point([0xbb; 56])
        .output();
    let vm = run_external_workflow(program);
    assert!(vm.current_call.stack.is_empty());
    assert_eq!(vm.txlog.len(), 3);
    assert!(matches!(vm.txlog[1], TxEntry::Input(id) if id == input_id));
    let TxEntry::Output(output) = &vm.txlog[2] else {
        panic!("expected output")
    };
    assert_int(output.payload(), Scalar::from(42u64));
    assert_eq!(output.predicate.to_point().as_bytes(), &[0xbb; 56]);
    assert_eq!(output.anchor, left);
    assert_eq!(vm.last_anchor.unwrap(), right);
    assert_eq!(vm.deferred_sigs.len(), 1);
    assert!(
        matches!(&vm.deferred_sigs[0], DeferredSig::TxBound { verification_key, .. }
        if verification_key.as_bytes() == predicate.as_bytes())
    );
}

#[test]
fn external_tx_two_inputs_two_outputs_via_open() {
    let program = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    let (tree1, proof1) = build_predicate_with_program(&program, 11);
    let (tree2, proof2) = build_predicate_with_program(&program, 22);
    let contract1 = Contract::new(
        Predicate::opaque(tree1.point),
        Anchor([0xa1; 32]),
        Value::Scalar(Scalar::from(11u64)),
    )
    .unwrap();
    let contract2 = Contract::new(
        Predicate::opaque(tree2.point),
        Anchor([0xa2; 32]),
        Value::Scalar(Scalar::from(22u64)),
    )
    .unwrap();
    let id1 = contract1.id();
    let id2 = contract2.id();
    let p = ScriptBuilder::new()
        .push_cell(CellValue::contract(contract1).unwrap())
        .input();
    let p = push_taproot_proof_to_program(p, &proof1)
        .push_int(10_000u64)
        .push_int(0u64)
        .open()
        .verify()
        .drop_()
        .push_cell(CellValue::contract(contract2).unwrap())
        .input();
    let p = push_taproot_proof_to_program(p, &proof2)
        .push_int(10_000u64)
        .push_int(0u64)
        .open()
        .verify()
        .drop_()
        .push_int(9u64)
        .push_point([0xc1; 56])
        .output()
        .push_int(10u64)
        .push_point([0xc2; 56])
        .output();
    let vm = run_external_workflow(p);
    assert!(vm.current_call.stack.is_empty());
    assert_eq!(vm.txlog.len(), 5);
    assert!(matches!(vm.txlog[1], TxEntry::Input(id) if id == id1));
    assert!(matches!(vm.txlog[2], TxEntry::Input(id) if id == id2));
    let (TxEntry::Output(out1), TxEntry::Output(out2)) = (&vm.txlog[3], &vm.txlog[4]) else {
        panic!("expected outputs")
    };
    assert_int(out1.payload(), Scalar::from(9u64));
    assert_int(out2.payload(), Scalar::from(10u64));
    assert_eq!(out1.predicate.to_point().as_bytes(), &[0xc1; 56]);
    assert_eq!(out2.predicate.to_point().as_bytes(), &[0xc2; 56]);
    let (_, after_open) = Anchor(id2).split();
    let (first, after_first) = after_open.split();
    let (second, after_second) = after_first.split();
    assert_eq!(out1.anchor, first);
    assert_eq!(out2.anchor, second);
    assert_eq!(vm.last_anchor.unwrap(), after_second);
    assert!(vm.deferred_sigs.is_empty());
}

// ── ADR 0013 isolation invariants ──────────────────────────────────

/// `op_open` creates an isolated CallFrame with no actor identity;
/// `op_selfid` inside the leaf errors `OpcodeRequiresActorContext`,
/// which the step wrapper catches. The parent recovers the locked Contract
/// followed by its explicit argument and `success=0`.
#[test]
fn op_open_selfid_errors_no_actor_context() {
    // `selfid` errors before reaching a return — that's fine, the
    // child-frame error is caught and converted to a marker.
    let inner = ScriptBuilder::new().selfid().to_bytecode();
    let (tree, cp) = build_predicate_with_program(&inner, 5);
    let pred_point = tree.point;
    let mut p = ScriptBuilder::new()
        .push_int(5u64) // payload
        .push_point(*pred_point.as_bytes())
        .contract();
    p = push_taproot_proof_to_program(p, &cp);
    let script = p.push_int(1024u64).push_int(9u64).open();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    run_to_end(&mut vm).unwrap();
    assert_eq!(vm.current_call.stack.len(), 3);
    assert!(matches!(vm.current_call.stack[0], Value::Contract(_)));
    assert_int(&vm.current_call.stack[1], Scalar::from(9u64));
    assert_int(&vm.current_call.stack[2], Scalar::ZERO);
}

/// `op_open` leaf returning the wrong arity errors `BadReturnArity`;
/// caught by step while restoring the locked Contract to the parent.
#[test]
fn op_open_return_arity_mismatch_errors() {
    // Consuming both inputs leaves no application result for return.
    let inner = ScriptBuilder::new().drop_().drop_().return_().to_bytecode();
    let (tree, cp) = build_predicate_with_program(&inner, 0);
    let pred_point = tree.point;
    let mut p = ScriptBuilder::new()
        .push_int(0u64)
        .dict() // payload count = 0
        .push_point(*pred_point.as_bytes())
        .contract();
    p = push_taproot_proof_to_program(p, &cp);
    let script = p.push_int(1024u64).push_int(0u64).open();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    run_to_end(&mut vm).unwrap();
    assert_eq!(vm.current_call.stack.len(), 3);
    assert!(matches!(vm.current_call.stack[0], Value::Contract(_)));
    assert_int(&vm.current_call.stack[1], Scalar::ZERO);
    assert_int(&vm.current_call.stack[2], Scalar::ZERO);
}

#[test]
fn open_rejects_negative_token_argument() {
    let inner = ScriptBuilder::new().push_int(0u64).verify().to_bytecode();
    let (tree, cp) = build_predicate_with_program(&inner, 0);
    let mut p = ScriptBuilder::new()
        .push_int(0u64)
        .dict()
        .push_point(*tree.point.as_bytes())
        .contract();
    p = push_taproot_proof_to_program(p, &cp);
    let script = p
        .push_int(1024u64)
        .push_int(7u64)
        .push_int(FLAME_FLAVOR)
        .borrow()
        .retire()
        .open();
    let mut vm = vm_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    assert!(matches!(
        run_to_end(&mut vm),
        Err(VMError::NonPortableInCall)
    ));
}

/// CS context propagates: a ContractOpen frame with `external_context:
/// false` (as if opened from inside an actor method) must reject
/// `alloc` with `ExternalOnly`. Constructs the frame directly since
/// the only path that produces `external_context: false` is opening
/// from an internal-context parent.
#[test]
fn op_open_cs_blocked_when_external_context_false() {
    use crate::vm::{Anchor, CallFrame, CallKind, VM};
    let mut parent = CallFrame::new(Vec::new(), CallKind::ExternalRoot, 500).with_readwrite(true);
    parent.snap_failure_values = vec![Value::Scalar(Scalar::ZERO)];
    // alloc is 0x62 — external-only CS op. push:0 + alloc + return.
    let child_kind = CallKind::ContractOpen {
        predicate: Predicate::opaque(CompressedDecaf([0u8; 56])),
        external_context: false,
        caller_id: None,
    };
    let child =
        CallFrame::new(vec![Instruction::Alloc(None)], child_kind, 500).with_readwrite(true);
    let mut vm = VM::new(dummy_header(), parent);
    let parent_saved = std::mem::replace(&mut vm.current_call, child);
    vm.call_stack.push(parent_saved);
    // alloc errors ExternalOnly inside the child; step catches and
    // unwinds, leaving `[unit=0, success=0]` on the parent's stack.
    vm.step_internal()
        .expect("step ok — error swallowed into marker");
    assert!(vm.call_stack.is_empty());
    assert_eq!(vm.current_call.stack.len(), 2);
    assert_int(&vm.current_call.stack[0], Scalar::ZERO);
    assert_int(&vm.current_call.stack[1], Scalar::ZERO);
}
