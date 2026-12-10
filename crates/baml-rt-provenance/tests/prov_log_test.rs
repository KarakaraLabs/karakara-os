// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Authoritative tests for the Provenance Log (ADR-0002).

use std::{collections::HashMap, sync::Arc};

use baml_rt_core::{
    Outcome,
    ids::{
        ActivityAnchorId, AgentId, ContextId, ExternalId, IntentId, MessageId, PlanId, PlanStepId,
        TaskId, UuidId,
    },
};
use baml_rt_provenance::{
    AgentType, ContextAgentLeaseRequest, EntryHash, EventHash, GENESIS_PREV_HASH, LeaseAcquisition,
    ProvEvent, ProvEventData, ProvLogChainId, ProvenanceError, ProvenanceQueryApi,
    ProvenanceWriter, SurrealProvenanceStore, SurrealStoreBuilder, compute_entry_hash,
    compute_event_hash, decode_event_from_log, encode_event_for_log, find_log_blob_refs,
};
use serde_json::{Value, json};
use test_support::testing::provenance_fixtures::build_isolated_store;

const AGENT_UUID: &str = "00000000-0000-0000-0000-0000000000c1";

/// Seam 3: independent SHA-256 test vectors matching ADR-0002 §2 binary layout.
#[test]
fn prov_log_hash_vectors_matrix() {
    struct Case<'a> {
        label: &'a str,
        chain_id: ProvLogChainId,
        seq: u64,
        prev_hash: EntryHash,
        event_json: &'a str,
        expected_event_hash: &'a str,
        expected_entry_hash: &'a str,
    }

    // Independent SHA-256 vectors computed directly from ADR-0002 §2 spec:
    // entry_hash = SHA-256("karakara-prov-log-v1\0" || u32_be(len(chain_id)) || chain_id
    //                      || u64_be(seq) || prev_hash(32) || event_hash(32))
    let cases = [
        Case {
            label: "genesis context chain entry",
            chain_id: ProvLogChainId::context(&ContextId::from("ctx-1")),
            seq: 0,
            prev_hash: GENESIS_PREV_HASH,
            event_json: r#"{"a":1}"#,
            expected_event_hash: "015abd7f5cc57a2dd94b7590f04ad8084273905ee33ec5cebeae62276a97f862",
            expected_entry_hash: "223ee994d2b4d3c2aff39e12836233e0efcb32274696ff09f97b487771d98776",
        },
        Case {
            label: "second entry on lifecycle chain",
            chain_id: ProvLogChainId::lifecycle(),
            seq: 1,
            prev_hash: EntryHash::parse_hex(
                "223ee994d2b4d3c2aff39e12836233e0efcb32274696ff09f97b487771d98776",
            )
            .expect("valid entry hash"),
            event_json: r#"{"b":2}"#,
            expected_event_hash: "0ab1a6d394cd30195f0642b67ae1180c375ffadf5dd7f39c390668b5fdb6da93",
            expected_entry_hash: "36f54c3255f42665f4bad5211435d9371880864f403aa4ca8ef7894f3050757e",
        },
    ];

    for case in cases {
        let ev_hash = compute_event_hash(case.event_json);
        let expected_ev = EventHash::parse_hex(case.expected_event_hash).expect("expected ev");
        assert_eq!(
            ev_hash, expected_ev,
            "event_hash mismatch for {}",
            case.label
        );
        assert_eq!(ev_hash.to_hex(), case.expected_event_hash);
        let entry_hash = compute_entry_hash(&case.chain_id, case.seq, case.prev_hash, ev_hash)
            .expect("compute_entry_hash");
        let expected_entry =
            EntryHash::parse_hex(case.expected_entry_hash).expect("expected entry");
        assert_eq!(
            entry_hash, expected_entry,
            "entry_hash mismatch for {}",
            case.label
        );
        assert_eq!(entry_hash.to_hex(), case.expected_entry_hash);
    }
}

/// Seam 3: canonical JSON encoding, 16 KiB offload threshold, and blob hydration round-trip.
#[test]
fn prov_log_encode_offload_and_decode_matrix() {
    let context_id = ContextId::from("ctx-encode-matrix");
    let task_id = TaskId::from_external(ExternalId::new("task-encode-1"));
    let agent_id = AgentId::from_uuid(UuidId::parse_str(AGENT_UUID).unwrap());
    let message_id = MessageId::from_external(ExternalId::new("msg-encode-1"));

    // Small event (including an inline {"$sha256", "$bytes"} object below the 16 KiB offload
    // threshold): stays fully inline, keys sorted canonically, and is not misidentified as a blob ref.
    let small = ProvEvent::tool_call_completed_task(
        context_id.clone(),
        task_id.clone(),
        "echo".to_string(),
        None,
        json!({ "$sha256": GENESIS_PREV_HASH, "$bytes": 42 }),
        json!({ "phase": "complete", "result": { "b": true, "a": false } }),
        5,
        Outcome::Success,
        None,
    );
    let small_encoded = encode_event_for_log(&small).expect("encode small");
    assert!(
        small_encoded.offloaded_blobs.is_empty(),
        "small event must not offload blobs"
    );
    assert!(
        small_encoded
            .event_json
            .contains(r#""result":{"a":false,"b":true}"#),
        "canonical JSON must sort object keys: {}",
        small_encoded.event_json
    );
    assert_eq!(
        small_encoded.event_hash,
        compute_event_hash(&small_encoded.event_json)
    );
    assert!(
        find_log_blob_refs(&small_encoded.event_json)
            .expect("find refs")
            .is_empty(),
        "small inline object must not be treated as an offloaded blob ref"
    );
    let small_decoded =
        decode_event_from_log(&small_encoded.event_json, &HashMap::new()).expect("decode small");
    assert_eq!(small_decoded.id(), small.id());

    // Large top-level `data` field (> 16 KiB): replaced with {"$sha256", "$bytes"} and hydrated back.
    let huge = "a".repeat(20 * 1024);
    let large = ProvEvent::message_received_task(
        context_id,
        task_id,
        message_id,
        "user".to_string(),
        vec![huge.clone()],
        None,
        agent_id,
        1_700_000_000_000,
    );
    let large_encoded = encode_event_for_log(&large).expect("encode large");
    assert_eq!(
        large_encoded.offloaded_blobs.len(),
        1,
        "large content field must offload exactly one blob"
    );
    let blob = &large_encoded.offloaded_blobs[0];
    let blob_hash = &blob.content_hash;
    let blob_body = &blob.body;
    assert_eq!(blob_hash, &compute_event_hash(blob_body).to_hex());
    assert!(blob_body.len() > 16 * 1024);

    // Stored event_json keeps the event variant and other fields intact, replacing only `content`.
    let stored_val: Value = serde_json::from_str(&large_encoded.event_json).expect("valid json");
    let content_ref = &stored_val["Task"]["data"]["MessageReceived"]["content"];
    assert_eq!(
        content_ref,
        &json!({ "$sha256": blob_hash, "$bytes": blob_body.len() })
    );
    assert_eq!(
        stored_val["Task"]["data"]["MessageReceived"]["role"],
        json!("user")
    );

    let refs = find_log_blob_refs(&large_encoded.event_json).expect("find refs");
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].sha256, *blob_hash);
    assert_eq!(refs[0].bytes, blob_body.len() as u64);

    // Missing blob fails decode cleanly.
    let missing_err = decode_event_from_log(&large_encoded.event_json, &HashMap::new())
        .expect_err("missing blob must fail decode");
    assert!(
        matches!(missing_err, ProvenanceError::MissingLogBlob { .. }),
        "expected MissingLogBlob, got {missing_err:?}"
    );

    // Corrupt blob fails decode cleanly.
    let mut bad_blobs = HashMap::new();
    bad_blobs.insert(blob_hash.clone(), "[\"tampered\"]".to_string());
    let corrupt_err = decode_event_from_log(&large_encoded.event_json, &bad_blobs)
        .expect_err("corrupt blob must fail decode");
    assert!(
        matches!(corrupt_err, ProvenanceError::CorruptLogBlob { .. }),
        "expected CorruptLogBlob, got {corrupt_err:?}"
    );

    // Valid blob hydrates back to the original ProvEvent.
    let mut good_blobs = HashMap::new();
    good_blobs.insert(blob_hash.clone(), blob_body.clone());
    let hydrated =
        decode_event_from_log(&large_encoded.event_json, &good_blobs).expect("hydrate large");
    assert_eq!(hydrated.id(), large.id());
    match hydrated.data() {
        baml_rt_provenance::ProvEventData::MessageReceived { content, .. } => {
            assert_eq!(content, &vec![huge]);
        }
        other => panic!("expected MessageReceived, got {other:?}"),
    }
}

async fn assert_valid_chain(
    store: &SurrealProvenanceStore,
    chain_id: &ProvLogChainId,
    expected_len: usize,
) -> Vec<baml_rt_provenance::ProvLogEntry> {
    let entries = store
        .read_log_entries(chain_id)
        .await
        .expect("read_log_entries");
    assert_eq!(
        entries.len(),
        expected_len,
        "chain {chain_id} entry count mismatch"
    );
    let mut expected_prev = GENESIS_PREV_HASH;
    for (idx, entry) in entries.iter().enumerate() {
        assert_eq!(entry.chain_id, *chain_id);
        assert_eq!(entry.seq, idx as u64, "gap or wrong seq in {chain_id}");
        assert_eq!(
            entry.prev_hash, expected_prev,
            "broken prev_hash link at {chain_id}#{idx}"
        );
        assert_eq!(
            entry.event_hash,
            compute_event_hash(&entry.event_json),
            "event_hash mismatch at {chain_id}#{idx}"
        );
        let recomputed = compute_entry_hash(chain_id, entry.seq, entry.prev_hash, entry.event_hash)
            .expect("recompute entry_hash");
        assert_eq!(
            entry.entry_hash, recomputed,
            "entry_hash mismatch at {chain_id}#{idx}"
        );
        expected_prev = entry.entry_hash;
    }
    let head = store.read_log_head(chain_id).await.expect("read_log_head");
    if let Some(last) = entries.last() {
        let head = head.expect("non-empty chain must have head row");
        assert_eq!(head.chain_id, *chain_id);
        assert_eq!(head.seq, last.seq);
        assert_eq!(head.entry_hash, last.entry_hash);
        assert_eq!(head.stamped_seq, None);
    } else {
        assert!(head.is_none(), "empty chain must not have head row");
    }
    entries
}

/// Seam 1: context and lifecycle chains append valid hash chains, offload large fields, and clear pending rows.
#[tokio::test]
async fn context_and_lifecycle_chains_append_valid_hash_chains_and_clear_pending() {
    let store = build_isolated_store().await;
    let context_id = ContextId::from("ctx-chain-happy");
    let task_id = TaskId::from_external(ExternalId::new("task-chain-1"));
    let agent_id = AgentId::from_uuid(UuidId::parse_str(AGENT_UUID).unwrap());
    let message_id = MessageId::from_external(ExternalId::new("msg-chain-1"));

    let boot = ProvEvent::agent_booted(
        agent_id.clone(),
        AgentType::new("chain_agent").expect("type"),
        "1.0.0".to_string(),
        "chain_agent@1.0.0".to_string(),
    );
    let boot_id = boot.id().clone();
    store.add_event(boot).await.expect("boot");

    store
        .add_event(ProvEvent::task_exists(context_id.clone(), task_id.clone()))
        .await
        .expect("task_exists");
    store
        .add_event(ProvEvent::task_execution_started(
            context_id.clone(),
            task_id.clone(),
            agent_id.clone(),
        ))
        .await
        .expect("task_execution_started");

    let huge = "m".repeat(20 * 1024);
    store
        .add_event(ProvEvent::message_received_task(
            context_id.clone(),
            task_id.clone(),
            message_id,
            "user".to_string(),
            vec![huge.clone()],
            None,
            agent_id.clone(),
            1_700_000_000_100,
        ))
        .await
        .expect("large message");

    store
        .add_event(ProvEvent::agent_stopped(
            agent_id,
            boot_id,
            "graceful_shutdown".to_string(),
        ))
        .await
        .expect("agent_stopped");

    let lifecycle_entries = assert_valid_chain(&store, &ProvLogChainId::lifecycle(), 2).await;
    assert!(lifecycle_entries[0].event_json.contains("AgentBooted"));
    assert!(lifecycle_entries[1].event_json.contains("AgentStopped"));

    let ctx_chain = ProvLogChainId::context(&context_id);
    let ctx_entries = assert_valid_chain(&store, &ctx_chain, 3).await;

    // Large MessageReceived field was offloaded to provenance_payload_blob.
    let refs = find_log_blob_refs(&ctx_entries[2].event_json).expect("blob refs");
    assert_eq!(refs.len(), 1);
    let mut blob_resp = store
        .db()
        .query("SELECT body FROM provenance_payload_blob WHERE content_hash = $h LIMIT 1")
        .bind(("h", refs[0].sha256.clone()))
        .await
        .expect("query blob");
    let blob_rows: Vec<Value> = blob_resp.take(0).expect("take blob");
    let body = blob_rows[0]["body"].as_str().expect("blob body");
    assert_eq!(compute_event_hash(body).to_hex(), refs[0].sha256);
    assert_eq!(body.len() as u64, refs[0].bytes);

    let pending = store
        .read_pending_log_entries()
        .await
        .expect("read pending");
    assert!(
        pending.is_empty(),
        "pending rows must be deleted after projection commits: {pending:?}"
    );
}

/// Seam 1: rejected gates and stale Execution Lease fences never append to the Provenance Log.
#[tokio::test]
async fn rejected_gates_and_stale_lease_fence_never_append_to_log() {
    let store = build_isolated_store().await;
    let context_id = ContextId::from("ctx-gates-and-fence");
    let agent_id = AgentId::from_uuid(UuidId::parse_str(AGENT_UUID).unwrap());

    // 1. validate_event gate rejects empty role on MessageReceived before append.
    let invalid_msg = ProvEvent::message_received_global(
        context_id.clone(),
        MessageId::from_external(ExternalId::new("msg-bad")),
        "   ".to_string(),
        vec!["hello".to_string()],
        None,
        agent_id.clone(),
        1_700_000_000_000,
    );
    store
        .add_event(invalid_msg)
        .await
        .expect_err("invalid event must be rejected");
    assert_valid_chain(&store, &ProvLogChainId::context(&context_id), 0).await;

    // 2. AgentBooted registry mismatch gate rejects before logging to lifecycle chain.
    store
        .add_event(ProvEvent::agent_booted(
            agent_id.clone(),
            AgentType::new("pkg_a").expect("type"),
            "1.0.0".to_string(),
            "pkg_a@1.0.0".to_string(),
        ))
        .await
        .expect("first boot");
    store
        .add_event(ProvEvent::agent_booted(
            agent_id.clone(),
            AgentType::new("pkg_b_mismatch").expect("type"),
            "1.0.0".to_string(),
            "pkg_b@1.0.0".to_string(),
        ))
        .await
        .expect_err("metadata mismatch boot must fail");
    assert_valid_chain(&store, &ProvLogChainId::lifecycle(), 1).await;

    // 3. Stale Execution Lease fence rejects before appending (both genesis and non-genesis).
    let fenced_ctx = ContextId::from("ctx-fenced-log");
    let boot_a = ActivityAnchorId::from("prov-boot-a");
    let boot_b = ActivityAnchorId::from("prov-boot-b");
    let first = store
        .acquire_context_agent_lease(
            ContextAgentLeaseRequest::new(
                fenced_ctx.clone(),
                agent_id.clone(),
                boot_a,
                "runner-a",
                10_000,
            )
            .with_stale_after_ms(1_000),
        )
        .await
        .expect("acquire lease a");
    let LeaseAcquisition::Acquired { lease: lease_a, .. } = first else {
        panic!("expected acquired lease a");
    };
    let stale_fence = lease_a.fence();

    let second = store
        .acquire_context_agent_lease(
            ContextAgentLeaseRequest::new(
                fenced_ctx.clone(),
                agent_id.clone(),
                boot_b,
                "runner-b",
                20_000,
            )
            .with_stale_after_ms(1_000),
        )
        .await
        .expect("takeover lease b");
    let LeaseAcquisition::Acquired { lease: lease_b, .. } = second else {
        panic!("expected acquired lease b");
    };
    let current_fence = lease_b.fence();

    // Note: lease acquire/takeover recorded 2 AuditDecision events on fenced_ctx (non-genesis).
    let fenced_chain = ProvLogChainId::context(&fenced_ctx);
    let baseline_len = store
        .read_log_entries(&fenced_chain)
        .await
        .expect("baseline")
        .len();
    assert_eq!(baseline_len, 2);

    // Stale write on non-genesis chain must not append.
    let err = store
        .add_event_fenced(
            ProvEvent::task_exists(
                fenced_ctx.clone(),
                TaskId::from_external(ExternalId::new("task-stale")),
            ),
            stale_fence.clone(),
        )
        .await
        .expect_err("stale fence must fail");
    assert!(
        matches!(err, ProvenanceError::StaleContextAgentLease { .. }),
        "expected StaleContextAgentLease, got {err:?}"
    );
    assert_valid_chain(&store, &fenced_chain, baseline_len).await;

    // Stale write on a brand-new genesis chain (no lease row at all) must also not append.
    let genesis_fenced_ctx = ContextId::from("ctx-genesis-stale");
    let mut genesis_stale_fence = stale_fence;
    genesis_stale_fence.context_id = genesis_fenced_ctx.clone();
    let err = store
        .add_event_fenced(
            ProvEvent::task_exists(
                genesis_fenced_ctx.clone(),
                TaskId::from_external(ExternalId::new("task-genesis-stale")),
            ),
            genesis_stale_fence,
        )
        .await
        .expect_err("unowned genesis fence must fail");
    assert!(
        matches!(err, ProvenanceError::StaleContextAgentLease { .. }),
        "expected StaleContextAgentLease, got {err:?}"
    );
    assert_valid_chain(&store, &ProvLogChainId::context(&genesis_fenced_ctx), 0).await;

    // Current fence appends normally.
    store
        .add_event_fenced(
            ProvEvent::task_exists(
                fenced_ctx,
                TaskId::from_external(ExternalId::new("task-current")),
            ),
            current_fence,
        )
        .await
        .expect("current fence must succeed");
    assert_valid_chain(&store, &fenced_chain, baseline_len + 1).await;
    assert!(
        store
            .read_pending_log_entries()
            .await
            .expect("pending")
            .is_empty()
    );
}

/// Seam 1: same-(event_id, event_hash) retry skips append and re-runs projection;
/// same-event_id with a different event_hash appends as a new entry.
#[tokio::test]
async fn duplicate_event_id_same_hash_skips_append_and_different_hash_appends() {
    let store = build_isolated_store().await;
    let context_id = ContextId::from("ctx-dedup-retry");
    let task_id_1 = TaskId::from_external(ExternalId::new("task-dedup-1"));
    let task_id_2 = TaskId::from_external(ExternalId::new("task-dedup-2"));
    let shared_anchor = ActivityAnchorId::from("prov-shared-anchor-1");

    let event_1 = ProvEvent::Task(baml_rt_provenance::TaskScopedEvent {
        id: shared_anchor.clone(),
        context_id: context_id.clone(),
        task_id: task_id_1.clone(),
        timestamp_ms: 1_700_000_001_000,
        data: ProvEventData::TaskExists {
            task_id: task_id_1.clone(),
            context_id: context_id.clone(),
        },
    });
    store.add_event(event_1.clone()).await.expect("first write");
    let chain_id = ProvLogChainId::context(&context_id);
    assert_valid_chain(&store, &chain_id, 1).await;

    let event_owned_anchor = ActivityAnchorId::from("prov-shared-status-1");
    let status_1 = ProvEvent::Task(baml_rt_provenance::TaskScopedEvent {
        id: event_owned_anchor.clone(),
        context_id: context_id.clone(),
        task_id: task_id_1.clone(),
        timestamp_ms: 1_700_000_002_000,
        data: ProvEventData::TaskStatusChanged {
            task_id: task_id_1.clone(),
            old_status: None,
            new_status: Some("working".to_string()),
            old_status_kind: None,
            new_status_kind: None,
            old_status_anchor: None,
        },
    });
    store.add_event(status_1.clone()).await.expect("status 1");
    assert_valid_chain(&store, &chain_id, 2).await;

    // Delete the event-owned nodes created by status_1, then retry status_1.
    store
        .db()
        .query("DELETE prov_node WHERE props.a2a_activity_anchor = $anchor")
        .bind(("anchor", event_owned_anchor.as_str().to_string()))
        .await
        .expect("delete event-owned nodes");

    store
        .add_event(status_1)
        .await
        .expect("retry same id same hash");
    assert_valid_chain(&store, &chain_id, 2).await;

    // Event-owned node is back in the graph!
    let mut resp = store
        .db()
        .query("SELECT node_id FROM prov_node WHERE props.a2a_activity_anchor = $anchor")
        .bind(("anchor", event_owned_anchor.as_str().to_string()))
        .await
        .expect("query reprojected");
    let rows: Vec<Value> = resp.take(0).expect("take");
    assert!(
        !rows.is_empty(),
        "same-id same-hash retry must re-run graph projection"
    );

    // Different event with the SAME event_id (different event_hash): appends as a new entry!
    let status_2_same_id = ProvEvent::Task(baml_rt_provenance::TaskScopedEvent {
        id: event_owned_anchor.clone(),
        context_id: context_id.clone(),
        task_id: task_id_2.clone(),
        timestamp_ms: 1_700_000_003_000,
        data: ProvEventData::TaskStatusChanged {
            task_id: task_id_2,
            old_status: Some("working".to_string()),
            new_status: Some("completed".to_string()),
            old_status_kind: None,
            new_status_kind: None,
            old_status_anchor: None,
        },
    });
    store
        .add_event(status_2_same_id.clone())
        .await
        .expect("same id different hash");
    let entries = assert_valid_chain(&store, &chain_id, 3).await;
    assert_eq!(entries[1].event_id, event_owned_anchor);
    assert_eq!(entries[2].event_id, event_owned_anchor);
    assert_ne!(entries[1].event_hash, entries[2].event_hash);

    // Retrying status_2_same_id matches entries[2] (proves we don't stop at the first event_id row).
    store
        .add_event(status_2_same_id)
        .await
        .expect("retry second event sharing id");
    assert_valid_chain(&store, &chain_id, 3).await;
    assert!(
        store
            .read_pending_log_entries()
            .await
            .expect("pending")
            .is_empty()
    );
}

/// Seam 1: concurrent writers targeting the same Context produce a gapless, valid hash chain.
#[tokio::test]
async fn concurrent_writers_on_same_context_produce_gapless_hash_chain() {
    const WRITERS: usize = 12;
    let store = build_isolated_store().await;
    let context_id = ContextId::from("ctx-concurrent-log");
    let agent_id = AgentId::from_uuid(UuidId::parse_str(AGENT_UUID).unwrap());

    let mut handles = Vec::with_capacity(WRITERS);
    for i in 0..WRITERS {
        let store = Arc::clone(&store);
        let context_id = context_id.clone();
        let agent_id = agent_id.clone();
        handles.push(tokio::spawn(async move {
            let task_id =
                TaskId::from_external(ExternalId::new(format!("concurrent-log-task-{i}")));
            store
                .add_event(ProvEvent::task_execution_started(
                    context_id, task_id, agent_id,
                ))
                .await
        }));
    }

    for (i, handle) in handles.into_iter().enumerate() {
        handle
            .await
            .expect("task join")
            .unwrap_or_else(|e| panic!("writer {i} failed: {e}"));
    }

    assert_valid_chain(&store, &ProvLogChainId::context(&context_id), WRITERS).await;
    assert!(
        store
            .read_pending_log_entries()
            .await
            .expect("pending")
            .is_empty()
    );
}

/// Seam 1 (additional gates): step-completion gate and message-anchor conflict reject before append.
#[tokio::test]
async fn step_completion_and_message_anchor_gates_reject_before_log_append() {
    let store = build_isolated_store().await;
    let context_id = ContextId::from("ctx-extra-gates");
    let task_id = TaskId::from_external(ExternalId::new("task-extra-gates"));
    let agent_id = AgentId::from_uuid(UuidId::parse_str(AGENT_UUID).unwrap());

    // Step completion without terminal evidence must fail before appending to log.
    let plan_step_done = ProvEvent::plan_step_status_changed(
        context_id.clone(),
        task_id.clone(),
        IntentId::from("intent-1"),
        PlanId::from("plan-1"),
        PlanStepId::from("step-1"),
        Some("in_progress".to_string()),
        "completed".to_string(),
        Vec::new(),
    );
    store
        .add_event(plan_step_done)
        .await
        .expect_err("unbacked step completion must be rejected");
    let chain_id = ProvLogChainId::context(&context_id);
    assert_valid_chain(&store, &chain_id, 0).await;

    // Message activity anchor conflict: two different message_ids sharing one activity anchor.
    let shared_anchor = ActivityAnchorId::from("prov-msg-anchor-conflict");
    let msg_1 = ProvEvent::Global(baml_rt_provenance::GlobalEvent {
        id: shared_anchor.clone(),
        context_id: context_id.clone(),
        timestamp_ms: 1_700_000_000_001,
        data: ProvEventData::MessageReceived {
            id: MessageId::from_external(ExternalId::new("msg-orig")),
            role: "user".to_string(),
            content: vec!["first".to_string()],
            metadata: None,
            agent_id: agent_id.clone(),
            citations: Vec::new(),
        },
    });
    store.add_event(msg_1).await.expect("first message");
    assert_valid_chain(&store, &chain_id, 1).await;

    let msg_2_conflict = ProvEvent::Global(baml_rt_provenance::GlobalEvent {
        id: shared_anchor,
        context_id: context_id.clone(),
        timestamp_ms: 1_700_000_000_002,
        data: ProvEventData::MessageReceived {
            id: MessageId::from_external(ExternalId::new("msg-different-id")),
            role: "user".to_string(),
            content: vec!["second".to_string()],
            metadata: None,
            agent_id,
            citations: Vec::new(),
        },
    });
    let err = store
        .add_event(msg_2_conflict)
        .await
        .expect_err("conflicting message anchor must fail");
    assert!(
        matches!(err, ProvenanceError::MessageActivityAnchorConflict { .. }),
        "expected MessageActivityAnchorConflict, got {err:?}"
    );
    assert_valid_chain(&store, &chain_id, 1).await;
}

/// Seam 2: startup replay repairs unprojected pending rows (including offloaded blobs) on a
/// file-backed store without duplicating log entries.
#[tokio::test]
async fn startup_replay_repairs_unprojected_pending_entries_including_offloaded_blobs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = SurrealStoreBuilder::file(dir.path())
        .build()
        .await
        .expect("build file store");

    let context_id = ContextId::from("ctx-startup-replay");
    let task_id = TaskId::from_external(ExternalId::new("task-startup-replay"));
    let agent_id = AgentId::from_uuid(UuidId::parse_str(AGENT_UUID).unwrap());
    let message_id = MessageId::from_external(ExternalId::new("msg-startup-replay"));
    let huge = "r".repeat(20 * 1024);

    store
        .add_event(ProvEvent::agent_booted(
            agent_id.clone(),
            AgentType::new("replay_agent").expect("type"),
            "1.0.0".to_string(),
            "replay_agent@1.0.0".to_string(),
        ))
        .await
        .expect("boot");
    store
        .add_event(ProvEvent::task_exists(context_id.clone(), task_id.clone()))
        .await
        .expect("task");
    store
        .add_event(ProvEvent::task_execution_started(
            context_id.clone(),
            task_id.clone(),
            agent_id.clone(),
        ))
        .await
        .expect("start");
    store
        .add_event(ProvEvent::message_received_task(
            context_id.clone(),
            task_id.clone(),
            message_id,
            "user".to_string(),
            vec![huge.clone()],
            None,
            agent_id,
            1_700_000_010_000,
        ))
        .await
        .expect("large msg");

    let lifecycle_chain = ProvLogChainId::lifecycle();
    let ctx_chain = ProvLogChainId::context(&context_id);
    let lifecycle_entries = assert_valid_chain(&store, &lifecycle_chain, 1).await;
    let ctx_entries = assert_valid_chain(&store, &ctx_chain, 3).await;

    // Simulate a crash between log append and graph projection:
    // wipe graph + materialized index rows and re-create the pending markers while keeping
    // prov_log, prov_log_head, and provenance_payload_blob intact.
    store
        .db()
        .query(
            "DELETE prov_node; DELETE prov_edge; DELETE context_transcript_index; \
             DELETE context_picker_index;",
        )
        .await
        .expect("wipe projected graph");
    for entry in lifecycle_entries.iter().chain(ctx_entries.iter()) {
        store
            .db()
            .query(
                "CREATE type::record('prov_log_pending', [$chain_id, $seq]) CONTENT { \
                    chain_id: $chain_id, seq: $seq, event_id: $event_id \
                 } RETURN NONE;",
            )
            .bind(("chain_id", entry.chain_id.as_str().to_string()))
            .bind(("seq", Value::from(entry.seq)))
            .bind(("event_id", entry.event_id.as_str().to_string()))
            .await
            .expect("seed pending row")
            .check()
            .expect("seed pending check");
    }

    let before_convo = store
        .query_conversation_context(&context_id, None, Some(&task_id), None)
        .await
        .expect("query before replay");
    assert!(
        before_convo.is_empty(),
        "graph must be empty before startup replay"
    );
    assert_eq!(
        store
            .read_pending_log_entries()
            .await
            .expect("pending before")
            .len(),
        4
    );

    // Run startup replay (note: clears write_coalesce sensitivity on fresh projection too).
    let replayed = store
        .replay_pending_log_entries()
        .await
        .expect("startup replay");
    assert_eq!(replayed, 4, "must replay all 4 pending entries");
    assert!(
        store
            .read_pending_log_entries()
            .await
            .expect("pending after")
            .is_empty(),
        "pending rows must be cleared after replay"
    );

    // Log chains must NOT have gained duplicate entries.
    assert_valid_chain(&store, &lifecycle_chain, 1).await;
    assert_valid_chain(&store, &ctx_chain, 3).await;

    // Graph is repaired and the offloaded >16 KiB message body is visible again.
    let after_convo = store
        .query_conversation_context(&context_id, None, Some(&task_id), None)
        .await
        .expect("query after replay");
    assert!(
        !after_convo.is_empty(),
        "conversation context must be restored by startup replay"
    );
    let rendered = format!("{after_convo:?}");
    assert!(
        rendered.contains(&huge),
        "replayed message must contain hydrated >16 KiB body"
    );

    // Second startup replay is a clean no-op.
    assert_eq!(
        store
            .replay_pending_log_entries()
            .await
            .expect("second replay"),
        0
    );
}

/// Seam 2: startup replay fails with `MissingLogBlob` and preserves the pending row if an
/// offloaded blob is missing.
#[tokio::test]
async fn startup_replay_fails_with_missing_blob_and_preserves_pending_row() {
    let store = build_isolated_store().await;
    let context_id = ContextId::from("ctx-replay-missing-blob");
    let task_id = TaskId::from_external(ExternalId::new("task-replay-missing-blob"));
    let agent_id = AgentId::from_uuid(UuidId::parse_str(AGENT_UUID).unwrap());
    let message_id = MessageId::from_external(ExternalId::new("msg-replay-missing-blob"));
    let huge = "b".repeat(20 * 1024);

    store
        .add_event(ProvEvent::message_received_task(
            context_id.clone(),
            task_id,
            message_id,
            "user".to_string(),
            vec![huge],
            None,
            agent_id,
            1_700_000_020_000,
        ))
        .await
        .expect("write large msg");

    let chain_id = ProvLogChainId::context(&context_id);
    let entries = assert_valid_chain(&store, &chain_id, 1).await;
    let refs = find_log_blob_refs(&entries[0].event_json).expect("refs");
    assert_eq!(refs.len(), 1);

    // Re-mark entry pending and delete its blob from provenance_payload_blob.
    store
        .db()
        .query(
            "DELETE provenance_payload_blob WHERE content_hash = $h; \
             CREATE type::record('prov_log_pending', [$chain_id, $seq]) CONTENT { \
                 chain_id: $chain_id, seq: $seq, event_id: $event_id \
             } RETURN NONE;",
        )
        .bind(("h", refs[0].sha256.clone()))
        .bind(("chain_id", chain_id.as_str().to_string()))
        .bind(("seq", Value::from(entries[0].seq)))
        .bind(("event_id", entries[0].event_id.as_str().to_string()))
        .await
        .expect("poison blob + pending")
        .check()
        .expect("check");

    let err = store
        .replay_pending_log_entries()
        .await
        .expect_err("replay must fail when blob is missing");
    assert!(
        matches!(err, ProvenanceError::MissingLogBlob { ref content_hash } if content_hash == &refs[0].sha256),
        "expected MissingLogBlob for {}, got {err:?}",
        refs[0].sha256
    );
    assert_eq!(
        store
            .read_pending_log_entries()
            .await
            .expect("pending preserved")
            .len(),
        1,
        "failed replay must leave pending row intact"
    );
}
