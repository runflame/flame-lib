//! Tests for authorization.

#![allow(unused_imports)]

use super::test_helpers::*;
use crate::Limits;

fn run_external_to_end(vm: &mut VM) -> Result<(), VMError> {
    let mut delegate = make_stub_delegate();
    while !vm.current_call.is_finished() {
        vm.step_external(&mut delegate)?;
    }
    Ok(())
}

fn signcall_signature(program: &[u8], secret: u64) -> (CompressedDecaf, [u8; 112]) {
    signcall_cell_signature(&crate::code_cell(program).unwrap(), secret)
}

fn signcall_cell_signature(program: &Cell, secret: u64) -> (CompressedDecaf, [u8; 112]) {
    let (verification_key, signing_key) = signing_keypair(secret);
    let message = VM::signcall_message(program);
    let signature =
        musig::Signature::sign(&mut signcall_verification_transcript(&message), signing_key);
    (verification_key, signature.to_bytes())
}

#[test]
fn signcall_executes_native_program_graph_and_preserves_private_assignments() {
    let continuation = ScriptBuilder::new()
        .drop_() // unit request
        .drop_()
        .alloc(Some(Scalar::from(7u64)))
        .expr()
        .push_int(7u64)
        .expr()
        .eq()
        .verify()
        .push_int(0u64)
        .return_();
    let program = ScriptBuilder::new()
        .push_script(continuation)
        .unwrap()
        .exec();
    let root = program.to_cell().unwrap();
    assert_eq!(root.refs().len(), 1);
    let (key, signature) = signcall_cell_signature(&root, 44);
    let contract = Contract::new(
        Predicate::opaque(key),
        Anchor([44; 32]),
        Value::Scalar(Scalar::ONE),
    )
    .unwrap();
    let limits = Limits { gas: 1_000_000 };
    let tx = ScriptBuilder::new()
        .push_cell(CellValue::contract(contract).unwrap())
        .input()
        .push_script(program)
        .unwrap()
        .push_literal(CellValue::from_bytes(signature.to_vec()).unwrap())
        .push_int(100_000u64)
        .push_int(0u64)
        .signcall()
        .verify()
        .drop_()
        .build_tx(dummy_header(), limits)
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
    decoded.verify(limits).unwrap();
}

#[test]
fn signcall_signature_binds_factual_pruning_not_just_semantic_hash() {
    let data = Cell::new(vec![9], vec![]).unwrap();
    let code = ScriptBuilder::new()
        .drop_()
        .push_cell(data.clone())
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_cell()
        .unwrap();
    let pruned = Cell::new(code.payload().to_vec(), vec![data.prune(1).unwrap().into()]).unwrap();
    assert_eq!(code.hash(0).unwrap(), pruned.hash(0).unwrap());
    assert_ne!(code.id(), pruned.id());
    let (key, signature) = signcall_cell_signature(&code, 44);
    let make = |program| {
        let contract = Contract::new(
            Predicate::opaque(key),
            Anchor([44; 32]),
            Value::Scalar(Scalar::ONE),
        )
        .unwrap();
        ScriptBuilder::new()
            .push_cell(CellValue::contract(contract).unwrap())
            .input()
            .push_cell(program)
            .push_literal(CellValue::from_bytes(signature.to_vec()).unwrap())
            .push_int(10_000u64)
            .push_int(0u64)
            .signcall()
            .verify()
            .drop_()
    };
    let limits = Limits { gas: 1_000_000 };
    make(code)
        .build_tx(dummy_header(), limits)
        .unwrap()
        .without_signature()
        .unwrap()
        .verify(limits)
        .unwrap();
    let tx = make(pruned)
        .build_tx(dummy_header(), limits)
        .unwrap()
        .without_signature()
        .unwrap();
    assert!(matches!(
        tx.verify(limits),
        Err(VMError::BatchSignatureVerificationFailed)
    ));
}

#[test]
fn signcall_refunds_unused_gas_and_recovers_arguments_even_after_exhaustion() {
    for (program, succeeds, exhausts) in [
        (
            ScriptBuilder::new().roll_k(1).drop_().return_(),
            true,
            false,
        ),
        (ScriptBuilder::new().push_int(0u64).verify(), false, false),
        (ScriptBuilder::new().label(0).jump(0), false, true),
    ] {
        let root = program.to_cell().unwrap();
        let (key, signature) = signcall_cell_signature(&root, 44);
        let contract = Contract::new(
            Predicate::opaque(key),
            Anchor([44; 32]),
            Value::Scalar(Scalar::ONE),
        )
        .unwrap();
        let token = Token::cleartext(Scalar::from(5u64), FLAME_FLAVOR).unwrap();
        let mut spent = Vec::new();
        for grant in [1_000u64, 2_000] {
            let mut vm = vm_external_with_script(ScriptBuilder::new().signcall());
            vm.last_anchor = Some(Anchor([44; 32]));
            vm.current_call.stack = vec![
                Value::Contract(Box::new(contract.clone())),
                Value::Cell(root.clone().into()),
                witness_cell(CellValue::from_bytes(signature.to_vec()).unwrap()),
                Value::Scalar(Scalar::from(grant)),
                Value::Token(token.clone()),
            ];
            run_external_to_end(&mut vm).unwrap();
            let stack = &vm.current_call.stack;
            assert_int(&stack[stack.len() - 1], Scalar::from(succeeds as u64));
            assert!(
                matches!(&stack[stack.len() - 2], Value::Token(restored) if restored.qty() == token.qty() && restored.flv() == token.flv())
            );
            if !succeeds {
                assert!(
                    matches!(&stack[0], Value::Contract(restored) if restored.id() == contract.id())
                );
                assert!(vm.deferred_sigs.is_empty());
            }
            spent.push(vm.current_call.gas_used);
        }
        if exhausts {
            assert_eq!(spent[1] - spent[0], 1_000);
        } else {
            assert_eq!(spent[0], spent[1]);
        }
    }
}

#[test]
fn signcall_ignores_unrelated_annotations_on_authenticated_program_cell() {
    let mut source = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    source.resize(56, 0x1d);
    let (key, signature) = signcall_signature(&source, 44);
    let contract = Contract::new(
        Predicate::opaque(key),
        Anchor([44; 32]),
        Value::Scalar(Scalar::ONE),
    )
    .unwrap();
    let point = Point::from_bytes(source.try_into().unwrap());
    let tx = ScriptBuilder::new()
        .push_cell(CellValue::contract(contract).unwrap())
        .input()
        .push_literal(CellValue::point(point))
        .push_literal(CellValue::from_bytes(signature.to_vec()).unwrap())
        .push_int(10_000u64)
        .push_int(0u64)
        .signcall()
        .verify()
        .drop_()
        .build_tx(dummy_header(), Limits { gas: 1_000_000 })
        .unwrap()
        .without_signature()
        .unwrap();
    tx.verify(Limits { gas: 1_000_000 }).unwrap();
}

fn internal_signcall_code(
    verification_key: CompressedDecaf,
    program: Vec<u8>,
    signature: [u8; 112],
) -> Cell {
    ScriptBuilder::new()
        .drop_() // incoming message unit
        .push_int(0u64)
        .dict()
        .push_point(*verification_key.as_bytes())
        .contract()
        .push_cell(crate::code_cell(&program).unwrap())
        .push_literal(CellValue::from_bytes(signature.to_vec()).unwrap())
        .push_int(10_000u64)
        .push_int(0u64)
        .signcall()
        .drop_()
        .drop_()
        .to_cell()
        .unwrap()
}

#[test]
fn signtx_pours_payload_and_records_txbound_sig() {
    // Build one Dict payload with two entries, then unlock that single Value.
    let script = ScriptBuilder::new()
        .push_int(5u64)
        .push_int(0u64)
        .push_int(7u64)
        .push_int(1u64)
        .push_int(2u64)
        .dict()
        .push_point([0xaa; 56])
        .contract()
        .signtx()
        .to_bytecode();
    let mut vm = vm_external_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    run_external_to_end(&mut vm).unwrap();
    assert_eq!(vm.current_call.stack.len(), 1);
    assert_dict_keys(&vm.current_call.stack[0], &[Scalar::ZERO, Scalar::ONE]);
    // Exactly one TxBound deferred sig recorded. No message, no sig
    // bytes — those come from the tx envelope at finalize.
    assert_eq!(vm.deferred_sigs.len(), 1);
    match &vm.deferred_sigs[0] {
        DeferredSig::TxBound {
            verification_key, ..
        } => {
            assert_eq!(verification_key.as_bytes(), &[0xaa; 56]);
        }
        DeferredSig::Explicit { .. } => panic!("expected TxBound, got Explicit"),
    }
}

#[test]
fn signtx_prepays_aggregate_signature_work() {
    let contract = Contract::new(
        Predicate::opaque(CompressedDecaf([0xaa; 56])),
        Anchor([0x41; 32]),
        test_payload(Vec::new()),
    )
    .unwrap();
    let expected =
        GAS_PER_INSTRUCTION + GAS_SIGNATURE_VERIFY + contract.payload().encoding_gas().unwrap();

    let mut vm = vm_external_with_script(ScriptBuilder::new().signtx().to_bytecode());
    vm.current_call.stack = vec![Value::Contract(Box::new(contract.clone()))];
    vm.current_call.gas_limit = expected;
    let mut delegate = make_stub_delegate();
    assert!(vm
        .step_external(&mut delegate)
        .expect("exact budget succeeds"));
    assert_eq!(vm.current_call.gas_used, expected);

    let mut short = vm_external_with_script(ScriptBuilder::new().signtx().to_bytecode());
    short.current_call.stack = vec![Value::Contract(Box::new(contract))];
    short.current_call.gas_limit = expected - 1;
    let mut delegate = make_stub_delegate();
    assert!(matches!(
        short.step_external(&mut delegate),
        Err(VMError::OutOfGas)
    ));
    assert!(short.deferred_sigs.is_empty());
}

#[test]
fn signcall_records_explicit_sig_and_runs_program() {
    // Inner script `drop, drop, push:0, return` drains request and payload and
    // exits the isolated ContractOpen frame (ADR 0013).
    let prog = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    let sig_bytes = [0u8; 112];

    let script = ScriptBuilder::new()
        .push_int(5u64) // payload [5]
        .push_point([0xaa; 56])
        .contract()
        .push_cell(crate::code_cell(&prog).unwrap()) // inner program graph
        .push_literal(CellValue::from_bytes(sig_bytes.to_vec()).unwrap()) // 112-byte sig
        .push_int(1024u64) // gas
        .push_int(0u64) // unit request
        .signcall();
    let mut vm = vm_external_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    run_external_to_end(&mut vm).unwrap();
    // Parent stack: [unit=0, success=1] from the child's clean return.
    assert_eq!(vm.current_call.stack.len(), 2);
    assert_int(&vm.current_call.stack[0], Scalar::from(0u64));
    assert_int(&vm.current_call.stack[1], Scalar::from(1u64));
    assert_eq!(vm.deferred_sigs.len(), 1);
    match &vm.deferred_sigs[0] {
        DeferredSig::Explicit {
            verification_key,
            message,
            signature,
        } => {
            assert_eq!(verification_key.as_bytes(), &[0xaa; 56]);
            assert_eq!(signature, &sig_bytes);
            // message must be the program-only Merlin transcript output.
            assert_eq!(message.len(), 32);
        }
        DeferredSig::TxBound { .. } => panic!("expected Explicit, got TxBound"),
    }
}

#[test]
fn failed_signcall_restores_contract_and_argument_and_signature_checkpoint() {
    let program = ScriptBuilder::new().push_int(0u64).verify().to_bytecode();
    let (verification_key, signature) = signcall_signature(&program, 44);
    let contract = Contract::new(
        Predicate::opaque(verification_key),
        Anchor([0x44; 32]),
        test_payload(Vec::new()),
    )
    .expect("empty payload is portable");
    let contract_id = contract.id();
    let token = Token::cleartext(Scalar::from(43u64), FLAME_FLAVOR).unwrap();

    let mut vm = vm_external_with_script(ScriptBuilder::new().signcall().to_bytecode());
    vm.last_anchor = Some(Anchor([0x42; 32]));
    vm.current_call.stack = vec![
        Value::Contract(Box::new(contract)),
        Value::Cell(crate::code_cell(&program).unwrap().into()),
        witness_cell(CellValue::from_bytes(signature.to_vec()).unwrap()),
        Value::Scalar(Scalar::from(10_000u64)),
        Value::Token(token.clone()),
    ];

    run_external_to_end(&mut vm).unwrap();

    assert!(vm.deferred_sigs.is_empty());
    assert_eq!(vm.current_call.stack.len(), 3);
    assert!(matches!(
        &vm.current_call.stack[0],
        Value::Contract(contract) if contract.id() == contract_id
    ));
    assert!(matches!(
        &vm.current_call.stack[1],
        Value::Token(restored) if restored.qty() == token.qty() && restored.flv() == token.flv()
    ));
    assert_int(&vm.current_call.stack[2], Scalar::ZERO);
    assert!(
        vm.current_call.gas_used < 10_000,
        "unused signcall gas returns on failure"
    );
}

#[test]
fn signcall_message_binds_only_to_program_not_to_contract() {
    // Two different contracts running the same program produce
    // identical deferred-sig messages — confirms architect's
    // intent that signcall binds only to the program.
    fn run_signcall(predicate_byte: u8) -> DeferredSig {
        let prog = ScriptBuilder::new()
            .drop_()
            .drop_()
            .push_int(0u64)
            .return_()
            .to_bytecode();
        let sig = [0u8; 112];
        let script = ScriptBuilder::new()
            .push_int(5u64)
            .push_point([predicate_byte; 56])
            .contract()
            .push_cell(crate::code_cell(&prog).unwrap())
            .push_literal(CellValue::from_bytes(sig.to_vec()).unwrap())
            .push_int(1024u64)
            .push_int(0u64)
            .signcall();
        let mut vm = vm_external_with_script(script);
        vm.last_anchor = Some(Anchor([0x42; 32]));
        run_external_to_end(&mut vm).unwrap();
        vm.deferred_sigs.into_iter().next().unwrap()
    }
    let s1 = run_signcall(0xaa);
    let s2 = run_signcall(0xbb);
    let (m1, m2) = match (&s1, &s2) {
        (DeferredSig::Explicit { message: m1, .. }, DeferredSig::Explicit { message: m2, .. }) => {
            (m1.clone(), m2.clone())
        }
        _ => panic!("expected Explicit on both"),
    };
    assert_eq!(m1, m2, "signcall message must be program-only");
}

#[test]
fn signcall_rejects_wrong_signature_length() {
    // payload(5), predicate, contract, prog, bad-sig, gas,
    // unit request, signcall. Bad signature bytes fail before frame entry.
    let prog = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    let script = ScriptBuilder::new()
        .push_int(5u64)
        .push_point([0xaa; 56])
        .contract()
        .push_cell(crate::code_cell(&prog).unwrap())
        .push_literal(CellValue::from_bytes(vec![0u8; 63]).unwrap()) // bad: 63-byte sig
        .push_int(1024u64)
        .push_int(0u64)
        .signcall();
    let mut vm = vm_external_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    assert!(matches!(
        run_external_to_end(&mut vm).unwrap_err(),
        VMError::BadSignatureBytes
    ));
}

#[test]
fn internal_signtx_rejects_before_consuming_contract() {
    let contract = Contract::new(
        Predicate::opaque(CompressedDecaf([0xaa; 56])),
        Anchor([0x42; 32]),
        test_payload(Vec::new()),
    )
    .expect("empty payload is portable");
    let mut vm = vm_with_script(ScriptBuilder::new().signtx().to_bytecode());
    vm.current_call
        .stack
        .push(Value::Contract(Box::new(contract)));

    assert!(matches!(vm.step_internal(), Err(VMError::ExternalOnly)));
    assert_eq!(vm.current_call.stack.len(), 1);
    assert!(matches!(vm.current_call.stack[0], Value::Contract(_)));
    assert!(vm.deferred_sigs.is_empty());
}

#[test]
fn internal_signcall_verifies_valid_signature_immediately() {
    let program = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    let (verification_key, signature) = signcall_signature(&program, 42);
    let mut registry = MemRegistry::new();
    let actor = deploy_actor(
        &mut registry,
        internal_signcall_code(verification_key, program, signature),
    );
    msg_to(actor)
        .execute_tx(&mut registry, &BlockContext { height: 0 })
        .expect("valid internal signcall");
}

#[test]
fn internal_signcall_rejects_invalid_signature_immediately() {
    let program = ScriptBuilder::new()
        .drop_()
        .drop_()
        .push_int(0u64)
        .return_()
        .to_bytecode();
    let (verification_key, _) = signcall_signature(&program, 42);
    let (_, wrong_signature) = signcall_signature(&program, 43);
    let mut registry = MemRegistry::new();
    let actor = deploy_actor(
        &mut registry,
        internal_signcall_code(verification_key, program, wrong_signature),
    );
    let error = match msg_to(actor).execute_tx(&mut registry, &BlockContext { height: 0 }) {
        Ok(_) => panic!("invalid internal signcall must fail"),
        Err(error) => error,
    };

    assert!(matches!(error, VMError::SignatureVerificationFailed));
}

#[test]
fn signcall_rejects_widetoken_argument() {
    let script = ScriptBuilder::new()
        .push_int(0u64)
        .dict()
        .push_point([0xaa; 56])
        .contract()
        .push_literal(CellValue::from_bytes(Vec::new()).unwrap())
        .push_literal(CellValue::from_bytes(vec![0u8; 112]).unwrap())
        .push_int(1_024u64)
        .push_int(1u64)
        .fee()
        .signcall()
        .to_bytecode();
    let mut vm = vm_external_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    let pc_gens = PedersenGens::default();
    let mut prover = Prover::new(&pc_gens);

    let err = loop {
        match vm.step_external(&mut prover) {
            Ok(true) => continue,
            Ok(false) => panic!("signcall unexpectedly succeeded"),
            Err(error) => break error,
        }
    };
    assert!(matches!(err, VMError::NonPortableInCall));
}

#[test]
fn signcall_explicit_sig_batch_verifies_correctly() {
    // Phase-14 unit test for the Explicit-deferred-sig batch path
    // that `Verifier::verify` uses. Builds a real signature over
    // the signcall-message transcript and runs it through the same
    // batch-verification logic as the verifier.
    //
    // (Full prove+verify-via-script path is covered by
    // `test_proof_pipeline`; this test isolates the batch check.)
    use decaf448::constants::DECAF_BASEPOINT_TABLE;
    use decaf448::scalar::Scalar as DalekScalar;
    let sk = DalekScalar::from(42u64);
    let vk_point = (DECAF_BASEPOINT_TABLE * &sk).compress();
    // Build the message exactly as `op_signcall`'s
    // `signcall_message(program)` helper does.
    let inner_prog = vec![0x1c]; // drop
    let mut prog_t = merlin::Transcript::new(b"flamevm.signcall");
    prog_t.append_message(b"program", &crate::code_cell(&inner_prog).unwrap().id());
    let mut msg_bytes = vec![0u8; 32];
    prog_t.challenge_bytes(b"msg", &mut msg_bytes);
    // Sign over a transcript with that message appended (matches
    // `Verifier::verify`'s reconstruction).
    let mut sign_t = merlin::Transcript::new(b"flamevm.signcall");
    sign_t.append_message(b"msg", &msg_bytes);
    let signature = musig::Signature::sign(&mut sign_t, sk);
    // Verifier-side batch check.
    let mut batch = musig::BatchVerifier::new(rand::thread_rng());
    let mut t = merlin::Transcript::new(b"flamevm.signcall");
    t.append_message(b"msg", &msg_bytes);
    let vk = musig::VerificationKey::from_compressed(vk_point);
    signature.verify_batched(&mut t, vk, &mut batch);
    assert!(batch.verify().is_ok());
}

#[test]
fn signcall_tampered_sig_batch_rejects() {
    // Verify that a tampered sig fails the batch check (the same
    // path that Verifier::verify uses for Explicit sigs).
    use decaf448::constants::DECAF_BASEPOINT_TABLE;
    use decaf448::scalar::Scalar as DalekScalar;
    let sk = DalekScalar::from(42u64);
    let vk_point = (DECAF_BASEPOINT_TABLE * &sk).compress();
    let inner_prog = vec![0x1c];
    let mut prog_t = merlin::Transcript::new(b"flamevm.signcall");
    prog_t.append_message(b"program", &crate::code_cell(&inner_prog).unwrap().id());
    let mut msg_bytes = vec![0u8; 32];
    prog_t.challenge_bytes(b"msg", &mut msg_bytes);
    let mut sign_t = merlin::Transcript::new(b"flamevm.signcall");
    sign_t.append_message(b"msg", &msg_bytes);
    let sig = musig::Signature::sign(&mut sign_t, sk);
    // Tamper: flip a bit in the signature's `s` scalar.
    let mut bytes = sig.to_bytes();
    bytes[63] ^= 0x01;

    let mut batch = musig::BatchVerifier::new(rand::thread_rng());
    let tampered = musig::Signature::from_bytes(bytes)
        .or_else(|_| {
            // If from_bytes rejects (non-canonical scalar), build by hand.
            Ok::<_, ()>(musig::Signature {
                R: sig.R,
                s: sig.s + DalekScalar::ONE,
            })
        })
        .unwrap();
    let mut t = merlin::Transcript::new(b"flamevm.signcall");
    t.append_message(b"msg", &msg_bytes);
    let vk = musig::VerificationKey::from_compressed(vk_point);
    tampered.verify_batched(&mut t, vk, &mut batch);
    assert!(batch.verify().is_err());
}

/// Single-TxBound happy path: build a tx with one `signtx`,
/// externally sign the multi-message `(vk, contract_id)` against a
/// transcript bound to TxID, pass to Verifier::verify → accepts.
#[test]
fn phase20_single_txbound_verifies_with_multisig() {
    use musig::Multisignature;
    let pc_gens = PedersenGens::default();
    let (vk, sk) = signing_keypair(101);
    let (script, contract_id) = make_signtx_script_with_contract(vk);
    let program = script;
    let prover_result =
        Prover::prove(&pc_gens, program, dummy_header(), 1_000_000).expect("prove ok");
    let txid = prover_result.txid;
    // Sanity: deferred_sigs has one TxBound with the expected contract_id.
    assert_eq!(prover_result.deferred_sigs.len(), 1);
    match &prover_result.deferred_sigs[0] {
        DeferredSig::TxBound {
            verification_key,
            contract_id: cid,
        } => {
            assert_eq!(verification_key, &vk);
            assert_eq!(*cid, contract_id);
        }
        _ => panic!("expected TxBound"),
    }
    let TxResult {
        program,
        proof,
        cells,
        ..
    } = prover_result;
    let proof = proof.expect("proof set");
    // Sign multi-message context bound to TxID.
    let mut t = merlin::Transcript::new(b"flamevm.signtx");
    t.append_message(b"txid", &txid.0);
    let items = vec![(musig::VerificationKey::from_compressed(vk), contract_id)];
    let sig = musig::Signature::sign_multi(vec![sk], items, &mut t).expect("sign_multi");
    // Verifier accepts.
    let pc_gens_v = PedersenGens::default();
    Verifier::verify_cell_with_cells(
        &pc_gens_v,
        program,
        &proof,
        dummy_header(),
        1_000_000,
        Some(sig),
        &cells,
    )
    .expect("verify ok");
}

/// Facade roundtrip: `ScriptBuilder::build_tx → signing_instructions →
/// sign_multi → UnsignedTx::sign → ExternalTx::verify`. Exercises the
/// public lifecycle API end-to-end (steps 1–3) over the same single-
/// signtx scenario as `phase20_*`.
#[test]
fn facade_build_sign_verify_roundtrip() {
    use musig::Multisignature;
    let (vk, sk) = signing_keypair(101);
    let (script, _cid) = make_signtx_script_with_contract(vk);
    let program = script;
    let limits = Limits { gas: 1_000_000 };

    let unsigned = program.build_tx(dummy_header(), limits).expect("build_tx");
    let witness_id = unsigned.witnesses().id();
    let si = unsigned.signing_instructions();
    assert_eq!(si.items.len(), 1, "one signtx authorization");

    // Produce the aggregate signature exactly per the instructions.
    let mut t = merlin::Transcript::new(b"flamevm.signtx");
    t.append_message(b"txid", &si.txid.0);
    let items: Vec<_> = si
        .items
        .iter()
        .map(|(vk, cid)| (musig::VerificationKey::from_compressed(*vk), *cid))
        .collect();
    let sig = musig::Signature::sign_multi(vec![sk], items, &mut t).expect("sign_multi");

    // Outer-API coverage: metrics and log are populated by the build.
    let m = unsigned.metrics();
    assert!(
        m.gas_used > 0,
        "per-instruction metering reported via TxMetrics"
    );
    assert!(
        !unsigned.log().entries().is_empty(),
        "log readable via outer API"
    );

    let tx = unsigned.sign(sig);
    assert_eq!(tx.witnesses().id(), witness_id);
    let bytes = tx.to_bytes().unwrap();
    let tx =
        crate::ExternalTx::from_bytes_bounded(&bytes, 1, tx.script.len(), tx.proof_bytes().len())
            .unwrap();
    assert_eq!(tx.witnesses().id(), witness_id);
    let txlog = tx.verify(limits).expect("verify ok");
    assert_eq!(tx.txid, si.txid, "verified body matches the built tx");
    assert_eq!(txlog.effect_id(), tx.effect_id());
}

/// Two-key multi-sig: build a tx that consumes TWO contracts via
/// signtx, each under its own key. The aggregate `sign_multi`
/// over `[(vk1, contract1_id), (vk2, contract2_id)]` produces a single
/// signature accepted by Verifier::verify.
#[test]
fn phase20_two_txbound_verifies_with_multisig() {
    use musig::Multisignature;
    let pc_gens = PedersenGens::default();
    let (vk1, sk1) = signing_keypair(11);
    let (vk2, sk2) = signing_keypair(22);

    let contract1 = Contract::new(
        Predicate::opaque(vk1),
        Anchor([0xa1; 32]),
        test_payload(vec![Value::Scalar(Scalar::from(0u64))]),
    )
    .expect("payload is portable");
    let contract1_id = contract1.id();

    let contract2 = Contract::new(
        Predicate::opaque(vk2),
        Anchor([0xa2; 32]),
        test_payload(vec![Value::Scalar(Scalar::from(0u64))]),
    )
    .expect("payload is portable");
    let contract2_id = contract2.id();

    // Script: input contract1, signtx (drop payload), input contract2,
    // signtx (drop payload).
    let program = ScriptBuilder::new()
        .push_cell(CellValue::contract(contract1).unwrap())
        .input()
        .signtx()
        .drop_()
        .push_cell(CellValue::contract(contract2).unwrap())
        .input()
        .signtx()
        .drop_();
    let prover_result =
        Prover::prove(&pc_gens, program, dummy_header(), 1_000_000).expect("prove ok");
    assert_eq!(prover_result.deferred_sigs.len(), 2);
    let txid = prover_result.txid;
    let TxResult {
        program,
        proof,
        cells,
        ..
    } = prover_result;
    let proof = proof.expect("proof set");

    // Build the (vk, contract_id) list IN THE SAME ORDER the VM recorded
    // them — the multisig context order is consensus-fixed.
    let items = vec![
        (musig::VerificationKey::from_compressed(vk1), contract1_id),
        (musig::VerificationKey::from_compressed(vk2), contract2_id),
    ];
    let mut t = merlin::Transcript::new(b"flamevm.signtx");
    t.append_message(b"txid", &txid.0);
    let sig = musig::Signature::sign_multi(vec![sk1, sk2], items, &mut t).expect("sign_multi");

    let pc_gens_v = PedersenGens::default();
    Verifier::verify_cell_with_cells(
        &pc_gens_v,
        program,
        &proof,
        dummy_header(),
        1_000_000,
        Some(sig),
        &cells,
    )
    .expect("verify ok");
}

/// `signtx` items present but `txbound_signature = None` →
/// `MissingTxBoundSignature` before the proof is checked.
#[test]
fn phase20_missing_signature_when_txbound_present() {
    let pc_gens = PedersenGens::default();
    let (vk, _sk) = signing_keypair(7);
    let (script, _contract_id) = make_signtx_script_with_contract(vk);
    let program = script;
    let _pp = Prover::prove(&pc_gens, program, dummy_header(), 1_000_000).expect("prove ok");
    let TxResult {
        program,
        proof,
        cells,
        ..
    } = _pp;
    let proof = proof.expect("proof set");
    let pc_gens_v = PedersenGens::default();
    let err = Verifier::verify_cell_with_cells(
        &pc_gens_v,
        program,
        &proof,
        dummy_header(),
        1_000_000,
        None,
        &cells,
    )
    .unwrap_err();
    assert!(matches!(err, VMError::MissingTxBoundSignature));
}

/// `txbound_signature` provided but VM emitted no `signtx` →
/// `SpuriousTxBoundSignature`. Guards against silently dropping
/// a passed signature on a tx that never required one.
#[test]
fn phase20_spurious_signature_when_no_txbound() {
    let pc_gens = PedersenGens::default();
    // Trivial program: alloc + alloc + add + alloc + eq + verify
    // — no input, no signtx, no TxBound deferred sigs.
    let program = ScriptBuilder::new()
        .alloc(Some(Scalar::from(7u64)))
        .expr()
        .alloc(Some(Scalar::from(3u64)))
        .expr()
        .add()
        .alloc(Some(Scalar::from(10u64)))
        .expr()
        .eq()
        .verify();
    let _pp = Prover::prove(&pc_gens, program, dummy_header(), 1_000_000).expect("prove ok");
    let TxResult {
        program,
        proof,
        cells,
        ..
    } = _pp;
    let proof = proof.expect("proof set");
    // Hand a real-looking signature anyway. Even a syntactically
    // valid signature must be rejected when the VM emitted no
    // TxBound items.
    let sig = musig::Signature {
        R: decaf448::decaf::CompressedDecaf([0u8; 56]),
        s: DalekScalar::from(0u64),
    };
    let pc_gens_v = PedersenGens::default();
    let err = Verifier::verify_cell_with_cells(
        &pc_gens_v,
        program,
        &proof,
        dummy_header(),
        1_000_000,
        Some(sig),
        &cells,
    )
    .unwrap_err();
    assert!(matches!(err, VMError::SpuriousTxBoundSignature));
}

/// Wrong key signing → batch verification fails with
/// `BatchSignatureVerificationFailed` (NOT `InvalidR1CSProof` —
/// the proof still verifies). Confirms the multi-sig actually
/// participates in batch.verify().
#[test]
fn phase20_tampered_signature_rejected() {
    use musig::Multisignature;
    let pc_gens = PedersenGens::default();
    let (vk, _sk_real) = signing_keypair(101);
    // Sign with a *different* secret — vk doesn't correspond.
    let sk_wrong = DalekScalar::from(999u64);
    let (script, contract_id) = make_signtx_script_with_contract(vk);
    let program = script;
    let prover_result =
        Prover::prove(&pc_gens, program, dummy_header(), 1_000_000).expect("prove ok");
    let txid = prover_result.txid;
    let TxResult {
        program,
        proof,
        cells,
        ..
    } = prover_result;
    let proof = proof.expect("proof set");
    let items = vec![(musig::VerificationKey::from_compressed(vk), contract_id)];
    let mut t = merlin::Transcript::new(b"flamevm.signtx");
    t.append_message(b"txid", &txid.0);
    let sig = musig::Signature::sign_multi(vec![sk_wrong], items, &mut t).expect("sign_multi");
    let pc_gens_v = PedersenGens::default();
    let err = Verifier::verify_cell_with_cells(
        &pc_gens_v,
        program,
        &proof,
        dummy_header(),
        1_000_000,
        Some(sig),
        &cells,
    )
    .unwrap_err();
    assert!(matches!(err, VMError::BatchSignatureVerificationFailed));
}

/// No-TxBound prove/verify round-trip with `None` signature
/// succeeds (regression: the new arg doesn't break the most
/// common path — non-signtx transactions). This is also what
/// every existing Phase-11 / Phase-18 test exercises.
#[test]
fn phase20_no_txbound_no_signature_roundtrip() {
    let pc_gens = PedersenGens::default();
    let program = ScriptBuilder::new()
        .alloc(Some(Scalar::from(7u64)))
        .expr()
        .alloc(Some(Scalar::from(3u64)))
        .expr()
        .add()
        .alloc(Some(Scalar::from(10u64)))
        .expr()
        .eq()
        .verify();
    let _pp = Prover::prove(&pc_gens, program, dummy_header(), 1_000_000).expect("prove ok");
    let TxResult {
        program,
        proof,
        cells,
        ..
    } = _pp;
    let proof = proof.expect("proof set");
    let pc_gens_v = PedersenGens::default();
    Verifier::verify_cell_with_cells(
        &pc_gens_v,
        program,
        &proof,
        dummy_header(),
        1_000_000,
        None,
        &cells,
    )
    .expect("verify ok with None signature");
}

/// Signature over the *wrong TxID* (different header) → rejected.
/// Confirms TxID-binding in `flamevm.signtx` is load-bearing:
/// a replay attack across headers fails.
#[test]
fn phase20_signature_over_wrong_txid_rejected() {
    use musig::Multisignature;
    let pc_gens = PedersenGens::default();
    let (vk, sk) = signing_keypair(101);
    let (script, contract_id) = make_signtx_script_with_contract(vk);
    let program = script;
    let header_prove = TxHeader {
        version: 1,
        locktime: 0,
    };
    let prover_result =
        Prover::prove(&pc_gens, program, header_prove, 1_000_000).expect("prove ok");
    let TxResult {
        program,
        proof,
        cells,
        ..
    } = prover_result;
    let proof = proof.expect("proof set");
    // Sign against a *different* TxID (some random 32 bytes).
    let wrong_txid = [0x99u8; 32];
    let items = vec![(musig::VerificationKey::from_compressed(vk), contract_id)];
    let mut t = merlin::Transcript::new(b"flamevm.signtx");
    t.append_message(b"txid", &wrong_txid);
    let sig = musig::Signature::sign_multi(vec![sk], items, &mut t).expect("sign_multi");
    let pc_gens_v = PedersenGens::default();
    let err = Verifier::verify_cell_with_cells(
        &pc_gens_v,
        program,
        &proof,
        header_prove,
        1_000_000,
        Some(sig),
        &cells,
    )
    .unwrap_err();
    assert!(matches!(err, VMError::BatchSignatureVerificationFailed));
}

/// `op_signcall` creates an isolated CallFrame with no actor identity,
/// same as `op_open` (ADR 0013). Inside the signed leaf, `op_selfid`
/// errors `OpcodeRequiresActorContext`; the parent recovers the locked
/// Contract followed by its original unit request and `success=0`.
#[test]
fn signcall_selfid_errors_no_actor_context() {
    let prog = ScriptBuilder::new().selfid().to_bytecode();
    let sig_bytes = [0u8; 112];
    let script = ScriptBuilder::new()
        .push_int(5u64)
        .push_point([0xaa; 56])
        .contract()
        .push_cell(crate::code_cell(&prog).unwrap())
        .push_literal(CellValue::from_bytes(sig_bytes.to_vec()).unwrap())
        .push_int(1024u64)
        .push_int(0u64)
        .signcall();
    let mut vm = vm_external_with_script(script);
    vm.last_anchor = Some(Anchor([0x42; 32]));
    run_external_to_end(&mut vm).unwrap();
    assert_eq!(vm.current_call.stack.len(), 3);
    assert!(matches!(vm.current_call.stack[0], Value::Contract(_)));
    assert_int(&vm.current_call.stack[1], Scalar::ZERO);
    assert_int(&vm.current_call.stack[2], Scalar::ZERO);
    assert!(vm.deferred_sigs.is_empty());
}
