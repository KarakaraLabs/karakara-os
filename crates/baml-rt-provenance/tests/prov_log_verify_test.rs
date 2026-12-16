// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Authoritative verification and tamper-detection tests for the Provenance Log (ADR-0002 §6).

use std::{path::Path, sync::Arc};

use baml_rt_core::ids::{
    ActivityAnchorId, AgentId, ContextId, ExternalId, MessageId, TaskId, UuidId,
};
use baml_rt_provenance::{
    AgentType, ChainVerificationFailure, EntryHash, HeadSigner, HeadSigningIdentity, HeadStatement,
    KeyFileSigner, ProvEvent, ProvLogChainId, ProvenanceWriter, SignatureAlg, SignatureCheck,
    SigningPublicKey, SurrealProvenanceStore, SurrealStoreBuilder, allocate_activity_anchor,
    compute_entry_hash, compute_event_hash, find_log_blob_refs, metamodel::events::TaskStatusKind,
};
use test_support::testing::provenance_fixtures::build_isolated_store;

const AGENT_UUID: &str = "00000000-0000-0000-0000-0000000000c3";
const RUNNER_ID: &str = "runner-verify-1";

fn agent_id() -> AgentId {
    AgentId::from_uuid(UuidId::parse_str(AGENT_UUID).unwrap())
}

fn task(name: &str) -> TaskId {
    TaskId::from_external(ExternalId::new(name))
}

fn status_changed(context_id: &ContextId, task_id: &TaskId, status: TaskStatusKind) -> ProvEvent {
    ProvEvent::task_status_changed_typed_with_id(
        allocate_activity_anchor(),
        context_id.clone(),
        task_id.clone(),
        None,
        None,
        Some(status),
    )
}

async fn install_key(
    store: &SurrealProvenanceStore,
    path: &Path,
    seed: [u8; 32],
) -> SigningPublicKey {
    std::fs::write(path, seed).expect("write seed");
    let signer = KeyFileSigner::load_existing(path).expect("load seed");
    let public_key = signer.public_key();
    store
        .install_head_signer(HeadSigningIdentity::new(Arc::new(signer), RUNNER_ID))
        .await
        .expect("install signer");
    public_key
}

/// Build an isolated store with a 4-entry signed Context chain (seqs 0..=3, including an offloaded
/// blob at seq 1 and a Signed Head at seq 2 under `key_a` and a trailing unsigned entry at seq 3).
async fn build_signed_fixture(
    seed: [u8; 32],
) -> (
    Arc<SurrealProvenanceStore>,
    ProvLogChainId,
    SigningPublicKey,
    String,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = build_isolated_store().await;
    let key = install_key(&store, &dir.path().join("key.seed"), seed).await;

    let context_id = ContextId::from("ctx-verify");
    let chain_id = ProvLogChainId::context(&context_id);
    let task_id = task("task-1");

    // seq 0: TaskExists
    store
        .add_event(ProvEvent::task_exists(context_id.clone(), task_id.clone()))
        .await
        .expect("seq 0");
    // seq 1: large MessageReceived (>16 KiB offloaded blob)
    let huge = "v".repeat(20 * 1024);
    store
        .add_event(ProvEvent::message_received_task(
            context_id.clone(),
            task_id.clone(),
            MessageId::from_external(ExternalId::new("msg-large")),
            "user".to_string(),
            vec![huge],
            None,
            agent_id(),
            1_700_000_000_000,
        ))
        .await
        .expect("seq 1");
    // seq 2: terminal TaskStatusChanged -> commits Signed Head in the same transaction
    store
        .add_event(status_changed(
            &context_id,
            &task_id,
            TaskStatusKind::Completed,
        ))
        .await
        .expect("seq 2");
    // seq 3: unsigned trailing entry
    store
        .add_event(ProvEvent::task_exists(context_id.clone(), task("task-2")))
        .await
        .expect("seq 3");

    let entries = store.read_log_entries(&chain_id).await.expect("entries");
    assert_eq!(entries.len(), 4);
    let blob_refs = find_log_blob_refs(&entries[1].event_json).expect("blob refs");
    assert_eq!(blob_refs.len(), 1);
    let blob_hash = blob_refs[0].sha256.clone();

    (store, chain_id, key, blob_hash)
}

/// Authoritative verification test (ADR-0002 §6):
/// - Untampered chains pass across key rotation, reporting unsigned tail, shared event IDs,
///   missing blobs ("body unavailable"), and pending projections without failing.
/// - Signed Heads from an unsupplied key fail with `SignedHeadUntrustedKey` (even when recorded
///   in `prov_signing_key`), distinct from `SignedHeadInvalidSignature`.
/// - Tampering with a log entry, removing one, reordering two, altering a Signed Head, mismatching
///   the head row, corrupting a present blob, or corrupting stored row encodings (bad hex) is
///   detected and reported as a structured verification failure naming the chain and entry/head.
#[tokio::test]
async fn prov_log_verification_and_tamper_detection() {
    // --- 1. Untampered multi-chain + key rotation + non-failing reports ---
    let dir = tempfile::tempdir().expect("tempdir");
    let store = build_isolated_store().await;
    let key1 = install_key(&store, &dir.path().join("key1"), [11u8; 32]).await;

    let ctx = ContextId::from("ctx-happy");
    let chain = ProvLogChainId::context(&ctx);
    let lifecycle = ProvLogChainId::lifecycle();

    // Lifecycle chain entry (signed by sweep under key1).
    store
        .add_event(ProvEvent::agent_booted(
            agent_id(),
            AgentType::new("verifier_agent").expect("agent type"),
            "1.0.0".to_string(),
            "verifier_agent@1.0.0".to_string(),
        ))
        .await
        .expect("boot");

    // Context chain entries under key1: seq 0 (task), seq 1 (offloaded blob), seq 2 (terminal -> Signed Head #2 under key1).
    let task1 = task("t1");
    store
        .add_event(ProvEvent::task_exists(ctx.clone(), task1.clone()))
        .await
        .expect("t1");
    store
        .add_event(ProvEvent::message_received_task(
            ctx.clone(),
            task1.clone(),
            MessageId::from_external(ExternalId::new("m1")),
            "user".to_string(),
            vec!["x".repeat(20 * 1024)],
            None,
            agent_id(),
            1_700_000_000_001,
        ))
        .await
        .expect("m1");
    store
        .add_event(status_changed(&ctx, &task1, TaskStatusKind::Completed))
        .await
        .expect("t1 done");
    store.sign_owed_heads().await.expect("sweep lifecycle");

    // Rotate to key2: seq 3 + seq 4 share one `event_id` with different payloads (ADR-0002 §3),
    // seq 5 ends t2 (Signed Head #5 under key2), seq 6 is an unsigned trailing entry.
    let key2 = install_key(&store, &dir.path().join("key2"), [22u8; 32]).await;
    let task2 = task("t2");
    let shared_anchor = ActivityAnchorId::from("shared-event-id-1");
    store
        .add_event(ProvEvent::task_status_changed_typed_with_id(
            shared_anchor.clone(),
            ctx.clone(),
            task2.clone(),
            None,
            None,
            Some(TaskStatusKind::Submitted),
        ))
        .await
        .expect("shared 1");
    store
        .add_event(ProvEvent::task_status_changed_typed_with_id(
            shared_anchor.clone(),
            ctx.clone(),
            task2.clone(),
            None,
            None,
            Some(TaskStatusKind::Working),
        ))
        .await
        .expect("shared 2");
    store
        .add_event(status_changed(&ctx, &task2, TaskStatusKind::Completed))
        .await
        .expect("t2 done");
    store
        .add_event(ProvEvent::task_exists(ctx.clone(), task("t3")))
        .await
        .expect("unsigned tail");

    // Both keys are recorded in `prov_signing_key`, yet trust must come strictly from caller input.
    assert_eq!(store.read_signing_keys().await.expect("keys").len(), 2);

    // Passing both rotated keys passes verification for every chain.
    let all_report = store
        .verify_all_chains(SignatureCheck::Required(&[key1, key2]))
        .await
        .expect("verify_all_chains");
    assert!(
        all_report.is_valid(),
        "expected valid report: {all_report:#?}"
    );
    assert_eq!(all_report.chains.len(), 2);
    let ctx_report = all_report
        .chains
        .iter()
        .find(|c| c.chain_id == chain.as_str())
        .expect("context chain report");
    assert_eq!(ctx_report.verified_entries, 7);
    assert_eq!(ctx_report.verified_signed_heads, 2);
    assert_eq!(ctx_report.findings.entries_after_last_signed_head, Some(1));
    assert_eq!(ctx_report.findings.shared_event_ids.len(), 1);
    assert_eq!(
        ctx_report.findings.shared_event_ids[0].event_id,
        shared_anchor.as_str()
    );
    assert_eq!(ctx_report.findings.shared_event_ids[0].seqs, vec![3, 4]);
    assert!(ctx_report.findings.missing_blobs.is_empty());
    assert!(ctx_report.findings.pending_projections.is_empty());

    let lc_report = all_report
        .chains
        .iter()
        .find(|c| c.chain_id == lifecycle.as_str())
        .expect("lifecycle chain report");
    assert!(lc_report.is_valid());
    assert_eq!(lc_report.verified_entries, 1);
    assert_eq!(lc_report.verified_signed_heads, 1);
    assert_eq!(lc_report.findings.entries_after_last_signed_head, Some(0));

    // Missing blob ("body unavailable") and pending projection are reported without failing.
    let entries = store.read_log_entries(&chain).await.expect("entries");
    let blob_hash = find_log_blob_refs(&entries[1].event_json).expect("refs")[0]
        .sha256
        .clone();
    store
        .db()
        .query("DELETE provenance_payload_blob WHERE content_hash = $h")
        .bind(("h", blob_hash.clone()))
        .await
        .expect("delete blob")
        .check()
        .expect("delete blob check");
    store
        .db()
        .query(
            "CREATE type::record('prov_log_pending', [$chain, 6]) CONTENT { \
                 chain_id: $chain, seq: 6, event_id: $ev \
             }",
        )
        .bind(("chain", chain.as_str().to_string()))
        .bind(("ev", entries[6].event_id.as_str().to_string()))
        .await
        .expect("insert pending")
        .check()
        .expect("insert pending check");

    let non_failing = store
        .verify_chain(&chain, SignatureCheck::Required(&[key1, key2]))
        .await
        .expect("verify with missing blob and pending");
    assert!(
        non_failing.is_valid(),
        "missing blob and pending must not fail: {non_failing:#?}"
    );
    assert_eq!(non_failing.findings.missing_blobs.len(), 1);
    assert_eq!(non_failing.findings.missing_blobs[0].seq, 1);
    assert_eq!(
        non_failing.findings.missing_blobs[0].content_hash,
        blob_hash
    );
    assert!(
        non_failing.findings.missing_blobs[0]
            .to_string()
            .contains("body unavailable")
    );
    assert_eq!(non_failing.findings.pending_projections.len(), 1);
    assert_eq!(non_failing.findings.pending_projections[0].seq, 6);

    // --- 2. Unsupplied signing key FAILS with SignedHeadUntrustedKey (distinct from invalid signature) ---
    let only_key1 = store
        .verify_chain(&chain, SignatureCheck::Required(&[key1]))
        .await
        .expect("verify with only key1");
    assert!(!only_key1.is_valid());
    assert_eq!(
        only_key1.failure,
        Some(ChainVerificationFailure::SignedHeadUntrustedKey {
            chain_id: chain.as_str().to_string(),
            seq: 5,
            key_id: key2.key_id().to_hex(),
        })
    );
    assert!(
        only_key1
            .failure
            .as_ref()
            .unwrap()
            .to_string()
            .contains(&key2.key_id().to_hex())
    );

    let no_keys = store
        .verify_chain(&chain, SignatureCheck::Required(&[]))
        .await
        .expect("verify with no keys");
    assert_eq!(
        no_keys.failure,
        Some(ChainVerificationFailure::SignedHeadUntrustedKey {
            chain_id: chain.as_str().to_string(),
            seq: 2,
            key_id: key1.key_id().to_hex(),
        })
    );

    // --- 3. Tamper detection cases (each on an isolated signed fixture) ---

    // 3a. Modify a log entry's `event_json` -> detected as EventHashMismatch at seq 1.
    {
        let (store, chain_id, key, _) = build_signed_fixture([31u8; 32]).await;
        store
            .db()
            .query("UPDATE prov_log SET event_json = '{\"tampered\":true}' WHERE chain_id = $c AND seq = 1")
            .bind(("c", chain_id.as_str().to_string()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .unwrap();
        assert!(
            matches!(
                report.failure,
                Some(ChainVerificationFailure::EventHashMismatch { ref chain_id, seq: 1, .. })
                    if chain_id == "context/ctx-verify"
            ),
            "modified event_json: {report:#?}"
        );
    }

    // 3b. Modify `event_json` AND recompute `event_hash` -> detected as EntryHashMismatch at seq 1.
    {
        let (store, chain_id, key, _) = build_signed_fixture([32u8; 32]).await;
        let forged_json = r#"{"tampered":true}"#;
        let forged_hash = baml_rt_provenance::compute_event_hash(forged_json).to_hex();
        store
            .db()
            .query("UPDATE prov_log SET event_json = $j, event_hash = $h WHERE chain_id = $c AND seq = 1")
            .bind(("c", chain_id.as_str().to_string()))
            .bind(("j", forged_json.to_string()))
            .bind(("h", forged_hash))
            .await
            .unwrap()
            .check()
            .unwrap();
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .unwrap();
        assert!(
            matches!(
                report.failure,
                Some(ChainVerificationFailure::EntryHashMismatch { seq: 1, .. })
            ),
            "rehashed event_json: {report:#?}"
        );
    }

    // 3c. Remove a log entry (delete seq 1) -> detected as SequenceGap at expected_seq 1, actual_seq 2.
    {
        let (store, chain_id, key, _) = build_signed_fixture([33u8; 32]).await;
        store
            .db()
            .query("DELETE prov_log WHERE chain_id = $c AND seq = 1")
            .bind(("c", chain_id.as_str().to_string()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .unwrap();
        assert_eq!(
            report.failure,
            Some(ChainVerificationFailure::SequenceGap {
                chain_id: chain_id.as_str().to_string(),
                expected_seq: 1,
                actual_seq: 2,
            }),
            "removed entry: {report:#?}"
        );
    }

    // 3d. Reorder two log entries (swap contents of seq 1 and seq 2) -> detected at seq 1.
    {
        let (store, chain_id, key, _) = build_signed_fixture([34u8; 32]).await;
        let entries = store.read_log_entries(&chain_id).await.unwrap();
        let e1 = &entries[1];
        let e2 = &entries[2];
        store
            .db()
            .query(
                "UPDATE prov_log SET event_id = $ev2, event_json = $j2, event_hash = $eh2, \
                 prev_hash = $p2, entry_hash = $h2 WHERE chain_id = $c AND seq = 1; \
                 UPDATE prov_log SET event_id = $ev1, event_json = $j1, event_hash = $eh1, \
                 prev_hash = $p1, entry_hash = $h1 WHERE chain_id = $c AND seq = 2;",
            )
            .bind(("c", chain_id.as_str().to_string()))
            .bind(("ev2", e2.event_id.as_str().to_string()))
            .bind(("j2", e2.event_json.clone()))
            .bind(("eh2", e2.event_hash.to_hex()))
            .bind(("p2", e2.prev_hash.to_hex()))
            .bind(("h2", e2.entry_hash.to_hex()))
            .bind(("ev1", e1.event_id.as_str().to_string()))
            .bind(("j1", e1.event_json.clone()))
            .bind(("eh1", e1.event_hash.to_hex()))
            .bind(("p1", e1.prev_hash.to_hex()))
            .bind(("h1", e1.entry_hash.to_hex()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .unwrap();
        assert!(
            matches!(
                report.failure,
                Some(ChainVerificationFailure::PrevHashMismatch { seq: 1, .. })
            ),
            "reordered entries: {report:#?}"
        );
    }

    // 3e. Alter a Signed Head (flip signature nibble) -> detected as SignedHeadInvalidSignature.
    {
        let (store, chain_id, key, _) = build_signed_fixture([35u8; 32]).await;
        let head = &store.read_signed_heads(&chain_id).await.unwrap()[0];
        let mut sig_hex = head.signature.to_string();
        let flipped = if sig_hex.starts_with('0') { '1' } else { '0' };
        sig_hex.replace_range(0..1, &flipped.to_string());
        store
            .db()
            .query("UPDATE prov_signed_head SET signature = $s WHERE chain_id = $c AND seq = 2")
            .bind(("c", chain_id.as_str().to_string()))
            .bind(("s", sig_hex))
            .await
            .unwrap()
            .check()
            .unwrap();
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .unwrap();
        assert!(
            matches!(
                report.failure,
                Some(ChainVerificationFailure::SignedHeadInvalidSignature {
                    seq: 2,
                    ref key_id,
                    ..
                }) if *key_id == key.key_id().to_hex()
            ),
            "altered signed head signature: {report:#?}"
        );
    }

    // 3f. Valid Signed Head under trusted key whose entry_hash does not match chain -> SignedHeadEntryMismatch.
    {
        let seed = [36u8; 32];
        let (store, chain_id, key, _) = build_signed_fixture(seed).await;
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("signer.key");
        std::fs::write(&key_path, seed).unwrap();
        let signer = KeyFileSigner::load_existing(&key_path).unwrap();
        let mismatched_stmt = HeadStatement {
            chain_id: chain_id.clone(),
            seq: 2,
            entry_hash: EntryHash::ZERO,
            signed_at_ms: 1_700_000_000_999,
            runner_id: RUNNER_ID.to_string(),
            key_id: key.key_id(),
            alg: SignatureAlg::Ed25519,
        };
        let valid_sig = signer
            .sign(&mismatched_stmt.signing_bytes().unwrap())
            .await
            .unwrap();
        store
            .db()
            .query(
                "UPDATE prov_signed_head SET entry_hash = $h, signed_at_ms = $t, signature = $s \
                 WHERE chain_id = $c AND seq = 2",
            )
            .bind(("c", chain_id.as_str().to_string()))
            .bind(("h", EntryHash::ZERO.to_hex()))
            .bind(("t", 1_700_000_000_999u64))
            .bind(("s", valid_sig.to_string()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .unwrap();
        assert!(
            matches!(
                report.failure,
                Some(ChainVerificationFailure::SignedHeadEntryMismatch {
                    seq: 2,
                    expected_entry_hash: Some(_),
                    ..
                })
            ),
            "mismatched signed head entry_hash: {report:#?}"
        );
    }

    // 3g. Head row mismatch -> detected as HeadMismatch.
    {
        let (store, chain_id, key, _) = build_signed_fixture([37u8; 32]).await;
        store
            .db()
            .query("UPDATE prov_log_head SET seq = 1 WHERE chain_id = $c")
            .bind(("c", chain_id.as_str().to_string()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .unwrap();
        assert!(
            matches!(
                report.failure,
                Some(ChainVerificationFailure::HeadMismatch {
                    expected_seq: 3,
                    actual_seq: 1,
                    ..
                })
            ),
            "head mismatch: {report:#?}"
        );
    }

    // 3h. Present blob tampered -> detected as CorruptBlob naming seq and hash.
    {
        let (store, chain_id, key, blob_hash) = build_signed_fixture([38u8; 32]).await;
        store
            .db()
            .query("UPDATE provenance_payload_blob SET body = '[\"corrupted\"]' WHERE content_hash = $h")
            .bind(("h", blob_hash.clone()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .unwrap();
        assert!(
            matches!(
                report.failure,
                Some(ChainVerificationFailure::CorruptBlob {
                    seq: 1,
                    ref content_hash,
                    ..
                }) if *content_hash == blob_hash
            ),
            "corrupt blob: {report:#?}"
        );
    }

    // 3i. Corrupt stored rows (bad hex in prov_log and prov_signed_head) -> verification findings, not read errors.
    {
        let (store, chain_id, key, _) = build_signed_fixture([39u8; 32]).await;
        store
            .db()
            .query(
                "UPDATE prov_log SET entry_hash = 'not-valid-hex' WHERE chain_id = $c AND seq = 2",
            )
            .bind(("c", chain_id.as_str().to_string()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .expect("corrupt row must return verification report, not Err");
        assert!(
            matches!(
                report.failure,
                Some(ChainVerificationFailure::CorruptEntryRow {
                    row_index: 2,
                    seq: Some(2),
                    ..
                })
            ),
            "corrupt prov_log row: {report:#?}"
        );
    }
    {
        let (store, chain_id, key, _) = build_signed_fixture([40u8; 32]).await;
        store
            .db()
            .query("UPDATE prov_signed_head SET signature = 'zzzz' WHERE chain_id = $c AND seq = 2")
            .bind(("c", chain_id.as_str().to_string()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .expect("corrupt signed head row must return verification report, not Err");
        assert!(
            matches!(
                report.failure,
                Some(ChainVerificationFailure::CorruptSignedHeadRow {
                    row_index: 0,
                    seq: Some(2),
                    ..
                })
            ),
            "corrupt prov_signed_head row: {report:#?}"
        );
    }
}

/// Rows removed or edited outside the hashed content, plus chains and logs that do not exist.
#[tokio::test]
async fn missing_rows_and_lookup_columns_are_detected_matrix() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "edited event_id column",
            "UPDATE prov_log SET event_id = 'someone-else' WHERE chain_id = $c AND seq = 1",
            "EventIdMismatch { chain_id: \"context/ctx-verify\", seq: 1,",
        ),
        (
            "entries deleted, head row and Signed Head left",
            "DELETE prov_log WHERE chain_id = $c",
            "EntriesMissing { chain_id: \"context/ctx-verify\", head_rows: 1, signed_heads: 1,",
        ),
        (
            "entries and head row deleted, Signed Head left",
            "DELETE prov_log WHERE chain_id = $c; DELETE prov_log_head WHERE chain_id = $c",
            "EntriesMissing { chain_id: \"context/ctx-verify\", head_rows: 0, signed_heads: 1,",
        ),
        (
            "only the recorded Signed Head deleted",
            "DELETE prov_signed_head WHERE chain_id = $c",
            "StampedHeadMissing { chain_id: \"context/ctx-verify\", seq: 2 }",
        ),
        (
            "Signed Head and its record deleted",
            "DELETE prov_signed_head WHERE chain_id = $c; \
             UPDATE prov_log_head SET stamped_seq = NONE WHERE chain_id = $c",
            "UnsignedChain { chain_id: \"context/ctx-verify\", entries: 4 }",
        ),
    ];
    for (name, sql, expected) in cases {
        let (store, chain_id, key, _) = build_signed_fixture([43u8; 32]).await;
        store
            .db()
            .query(*sql)
            .bind(("c", chain_id.as_str().to_string()))
            .await
            .unwrap()
            .check()
            .unwrap();
        // Every chain, not the one by name: a gutted chain must still be listed.
        let report = store
            .verify_all_chains(SignatureCheck::Required(&[key]))
            .await
            .unwrap();
        assert!(!report.is_valid(), "{name}: passed");
        let failure = format!("{:?}", report.chains[0].failure.as_ref().expect(name));
        assert!(failure.starts_with(expected), "{name}: {failure}");
    }

    let store = build_isolated_store().await;
    for signatures in [SignatureCheck::Required(&[]), SignatureCheck::HashesOnly] {
        let unknown = store
            .verify_chain(&ProvLogChainId::lifecycle(), signatures)
            .await
            .unwrap();
        assert!(matches!(
            unknown.failure,
            Some(ChainVerificationFailure::UnknownChain { .. })
        ));
        let empty = store.verify_all_chains(signatures).await.unwrap();
        assert!(!empty.is_valid(), "a log without chains must not pass");
    }
}

/// What someone with database access but no signing key can do: drop every Signed Head, edit an
/// event, recompute the whole chain and update the head row so that all hashes agree again.
async fn forge_chain_without_key(store: &SurrealProvenanceStore, chain_id: &ProvLogChainId) {
    store
        .db()
        .query("DELETE prov_signed_head WHERE chain_id = $c")
        .bind(("c", chain_id.as_str().to_string()))
        .await
        .unwrap()
        .check()
        .unwrap();
    let mut prev = EntryHash::ZERO;
    for entry in store.read_log_entries(chain_id).await.unwrap() {
        let event_json = entry.event_json.replace("ctx-verify", "ctx-forged");
        assert_ne!(event_json, entry.event_json);
        let event_hash = compute_event_hash(&event_json);
        let entry_hash = compute_entry_hash(chain_id, entry.seq, prev, event_hash).unwrap();
        store
            .db()
            .query(
                "UPDATE prov_log SET event_json = $j, event_hash = $eh, prev_hash = $p, \
                 entry_hash = $h WHERE chain_id = $c AND seq = $s; \
                 UPDATE prov_log_head SET entry_hash = $h WHERE chain_id = $c;",
            )
            .bind(("c", chain_id.as_str().to_string()))
            .bind(("s", entry.seq))
            .bind(("j", event_json))
            .bind(("eh", event_hash.to_hex()))
            .bind(("p", prev.to_hex()))
            .bind(("h", entry_hash.to_hex()))
            .await
            .unwrap()
            .check()
            .unwrap();
        prev = entry_hash;
    }
}

#[tokio::test]
async fn chain_forged_without_the_key_fails_when_signatures_are_required() {
    let (store, chain_id, key, _) = build_signed_fixture([41u8; 32]).await;
    forge_chain_without_key(&store, &chain_id).await;
    let report = store
        .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
        .await
        .unwrap();
    assert!(!report.is_valid(), "forged chain passed: {report:#?}");

    // Hashes alone cannot show the forgery, so that mode must not claim more than it checked.
    let hashes_only = store
        .verify_all_chains(SignatureCheck::HashesOnly)
        .await
        .unwrap();
    assert!(hashes_only.is_valid(), "{hashes_only:#?}");
    assert_eq!(hashes_only.verdict(), "hashes consistent, NOT tamper-proof");
}

/// A chain that is being written to never looks broken. Runs on SurrealKV, the engine that stores
/// real logs; SurrealDB's in-memory engine can rarely drop a row from a transaction's snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verification_during_concurrent_appends_is_consistent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = SurrealStoreBuilder::file(dir.path().join("prov.db"))
        .build_uncached()
        .await
        .expect("file store");
    let key = install_key(&store, &dir.path().join("key"), [42u8; 32]).await;
    let ctx = ContextId::from("ctx-live");
    let chain_id = ProvLogChainId::context(&ctx);
    store
        .add_event(status_changed(&ctx, &task("t0"), TaskStatusKind::Completed))
        .await
        .expect("first signed entry");

    let mut writers = tokio::task::JoinSet::new();
    for w in 0..6 {
        let (store, ctx) = (Arc::clone(&store), ctx.clone());
        writers.spawn(async move {
            for i in 0..40 {
                // Every third append also moves the Signed Head.
                let status = if i % 3 == 0 {
                    TaskStatusKind::Completed
                } else {
                    TaskStatusKind::Working
                };
                store
                    .add_event(status_changed(&ctx, &task(&format!("t{w}-{i}")), status))
                    .await
                    .expect("concurrent append");
            }
        });
    }
    let (mut checks, mut broken) = (0, Vec::new());
    while !writers.is_empty() {
        let report = store
            .verify_chain(&chain_id, SignatureCheck::Required(&[key]))
            .await
            .unwrap();
        checks += 1;
        broken.extend(report.failure);
        while let Some(done) = writers.try_join_next() {
            done.expect("writer");
        }
    }
    assert!(
        broken.is_empty(),
        "{} of {checks} checks failed, first: {}",
        broken.len(),
        broken[0]
    );
    assert!(checks > 5, "only {checks} checks overlapped the writers");
}
