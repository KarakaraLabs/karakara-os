// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Authoritative test for signed Provenance Exports: what they contain, and that the offline
//! verifier rejects a changed one.

use std::sync::Arc;

use baml_rt_core::ids::{AgentId, ContextId, ExternalId, MessageId, TaskId, UuidId};
use baml_rt_provenance::{
    AgentType, HeadSigner, HeadSigningIdentity, KeyFileSigner, PROV_EXPORT_FORMAT,
    PROV_EXPORT_SIGNATURE_VERSION_TAG, ProvEvent, ProvExportFailure, ProvExportScope,
    ProvenanceError, ProvenanceWriter, SigningPublicKey, SurrealProvenanceStore,
    events::{AuditDecision, GateDecisionOutcome, GatePrincipal},
    metamodel::events::TaskStatusKind,
    verify_export,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use test_support::testing::provenance_fixtures::build_isolated_store;

const CONTEXT: &str = "ctx-export";
const REDEPLOYED_ARTIFACT: &str = "artifact-hash-after-the-redeploy";
const ARTIFACT: &str = "artifact-hash-of-the-agent-that-ran";

fn agent(n: u8) -> AgentId {
    AgentId::from_uuid(
        UuidId::parse_str(&format!("00000000-0000-0000-0000-0000000000{n:02x}")).unwrap(),
    )
}

fn task(name: &str) -> TaskId {
    TaskId::from_external(ExternalId::new(name))
}

fn signer(seed: u8) -> KeyFileSigner {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("key");
    std::fs::write(&path, [seed; 32]).expect("write seed");
    KeyFileSigner::load_existing(&path).expect("load seed")
}

async fn install_key(store: &SurrealProvenanceStore, seed: u8) -> SigningPublicKey {
    let signer = signer(seed);
    let key = signer.public_key();
    store
        .install_head_signer(HeadSigningIdentity::new(Arc::new(signer), "runner-export"))
        .await
        .expect("install signer");
    key
}

fn boot(agent_id: AgentId, name: &str, artifact_hash: &str) -> ProvEvent {
    ProvEvent::agent_booted_with_identity(
        agent_id,
        AgentType::new(name).expect("agent type"),
        "1.2.0".to_string(),
        "identity".to_string(),
        artifact_hash.to_string(),
        "deployment".to_string(),
        "runner-export".to_string(),
    )
}

fn scope(task_id: Option<&TaskId>) -> ProvExportScope {
    ProvExportScope {
        context_id: CONTEXT.to_string(),
        task_id: task_id.map(|id| id.as_str().to_string()),
    }
}

/// Re-sign changed lines with the Runner's own key, to reach the checks behind the signature.
async fn resign(seed: u8, lines: &[Value]) -> Vec<u8> {
    let mut text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let signer = signer(seed);
    let mut message = PROV_EXPORT_SIGNATURE_VERSION_TAG.to_vec();
    message.extend_from_slice(&Sha256::digest(text.as_bytes()));
    let signature = signer.sign(&message).await.expect("sign");
    text.push_str(&format!(
        "{{\"kind\":\"signature\",\"alg\":\"ed25519\",\"key_id\":\"{}\",\"signature\":\"{signature}\"}}\n",
        signer.public_key().key_id()
    ));
    text.into_bytes()
}

#[tokio::test]
async fn provenance_export_round_trip_and_tamper_detection() {
    let store = build_isolated_store().await;
    let context_id = ContextId::from(CONTEXT);
    let (task_a, task_b) = (task("task-a"), task("task-b"));

    // Unsigned Runner: nothing to prove an export with.
    let unsigned = store.export_provenance(&scope(None)).await;
    assert!(matches!(unsigned, Err(ProvenanceError::ExportNeedsSigning)));
    let old_key = install_key(&store, 1).await;

    // Two boots; only the first one runs a Task in this Context.
    let ran = boot(agent(1), "exported_agent", ARTIFACT);
    let boot_id = ran.id().clone();
    store.add_event(ran).await.expect("boot");
    store
        .add_event(boot(agent(2), "unrelated_agent", "unrelated-artifact"))
        .await
        .expect("unrelated boot");

    let add = async |event: ProvEvent| store.add_event(event).await.expect("add event");
    add(ProvEvent::task_exists(context_id.clone(), task_a.clone())).await;
    add(ProvEvent::task_execution_started_under_boot(
        context_id.clone(),
        task_a.clone(),
        agent(1),
        Some(boot_id.clone()),
    ))
    .await;
    // Large enough to be stored as a blob.
    add(ProvEvent::message_received_task(
        context_id.clone(),
        task_a.clone(),
        MessageId::from_external(ExternalId::new("msg-a")),
        "user".to_string(),
        vec!["large-body ".repeat(2_000)],
        None,
        agent(1),
        1_700_000_000_000,
    ))
    .await;
    // Gate decisions are Context-level events that name their Task.
    add(ProvEvent::audit_decision(
        context_id.clone(),
        AuditDecision::GateRequested {
            gate_id: "gate-1".to_string(),
            task_id: task_a.clone(),
            agent_id: agent(1),
            tool_name: "payments/refund".to_string(),
            channel: None,
            expires_at_ms: 1,
        },
    ))
    .await;
    add(ProvEvent::audit_decision(
        context_id.clone(),
        AuditDecision::GateDecided {
            gate_id: "gate-1".to_string(),
            task_id: task_a.clone(),
            agent_id: agent(1),
            outcome: GateDecisionOutcome::Allow,
            principal: GatePrincipal::Channel {
                channel: "slack".to_string(),
                actor: "U123".to_string(),
            },
            reason: "approved".to_string(),
        },
    ))
    .await;
    add(ProvEvent::task_status_changed_typed_with_id(
        baml_rt_provenance::allocate_activity_anchor(),
        context_id.clone(),
        task_a.clone(),
        None,
        None,
        Some(TaskStatusKind::Completed),
    ))
    .await;
    // The Agent is redeployed and carries on: only the ownership event names the new boot.
    let redeployed = boot(agent(1), "exported_agent", REDEPLOYED_ARTIFACT);
    let redeployed_id = redeployed.id().clone();
    add(redeployed).await;
    add(ProvEvent::audit_decision(
        context_id.clone(),
        AuditDecision::OwnershipTakenOver {
            agent_id: agent(1),
            from_boot_event_id: boot_id.clone(),
            to_boot_event_id: redeployed_id,
            reason: "released".to_string(),
        },
    ))
    .await;
    // The key is rotated, then another Task starts.
    let new_key = install_key(&store, 2).await;
    add(ProvEvent::task_exists(context_id.clone(), task_b.clone())).await;
    // Started without a boot, by an Agent that no ownership event covers.
    add(ProvEvent::task_execution_started(
        context_id.clone(),
        task_b.clone(),
        agent(3),
    ))
    .await;
    let keys = [old_key, new_key];

    // --- A Context export includes every event, the Revision that ran and the Gate decision. ---
    let export = store.export_provenance(&scope(None)).await.expect("export");
    let report = verify_export(export.as_bytes(), &keys).expect("valid export");
    assert_eq!((report.disclosed_entries, report.withheld_entries), (9, 0));
    assert_eq!(report.entries_after_last_signed_head, 0);
    let artifacts: Vec<&str> = report
        .revisions
        .iter()
        .map(|revision| revision.artifact_hash.as_str())
        .collect();
    assert_eq!(artifacts.len(), 2);
    assert!(artifacts.contains(&ARTIFACT) && artifacts.contains(&REDEPLOYED_ARTIFACT));
    assert_eq!(report.agents_without_revision, [agent(3).to_string()]);
    assert!(report.unresolved_boots.is_empty() && report.missing_blobs.is_empty());
    assert_eq!(report.gate_decisions.len(), 1);
    let gate = &report.gate_decisions[0];
    assert_eq!(gate.tool_name.as_deref(), Some("payments/refund"));
    assert_eq!(gate.outcome, "allow");
    assert_eq!(
        gate.principal,
        json!({"kind": "channel", "channel": "slack", "actor": "U123"})
    );
    assert!(
        !export.contains("unrelated-artifact"),
        "another Agent leaked"
    );

    // --- A Task export keeps the other Task's entries as hashes only. ---
    let task_export = store
        .export_provenance(&scope(Some(&task_a)))
        .await
        .expect("task export");
    let task_report = verify_export(task_export.as_bytes(), &keys).expect("valid task export");
    assert_eq!(
        (task_report.disclosed_entries, task_report.withheld_entries),
        (7, 2)
    );
    assert_eq!(task_report.revisions, report.revisions);
    assert!(task_report.agents_without_revision.is_empty());
    assert_eq!(task_report.gate_decisions, report.gate_decisions);
    assert!(!task_export.contains(task_b.as_str()), "task B leaked");

    for missing in [
        scope(Some(&task("no-such-task"))),
        ProvExportScope {
            context_id: "no-such-context".to_string(),
            task_id: None,
        },
    ] {
        let result = store.export_provenance(&missing).await;
        assert!(matches!(
            result,
            Err(ProvenanceError::ExportScopeNotFound { .. })
        ));
    }

    // --- Trust comes from the caller's keys, including the one used before the rotation. ---
    for (trusted, missing) in [(&keys[..1], new_key), (&keys[1..], old_key), (&[], new_key)] {
        assert_eq!(
            verify_export(export.as_bytes(), trusted),
            Err(ProvExportFailure::UntrustedKey {
                key_id: missing.key_id()
            })
        );
    }

    // --- Any changed byte is rejected, as are added, removed and reordered lines. ---
    for export in [&export, &task_export] {
        let step = (export.len() / 400).max(1);
        let tail = export.len() - 300..export.len();
        for index in (0..export.len()).step_by(step).chain(tail) {
            let mut changed = export.clone().into_bytes();
            changed[index] ^= 1;
            assert!(
                verify_export(&changed, &keys).is_err(),
                "a change at byte {index} was accepted"
            );
        }
    }
    let raw: Vec<&str> = export.split_inclusive('\n').collect();
    let without_second = [&raw[..1], &raw[2..]].concat().concat();
    let mut swapped = raw.clone();
    swapped.swap(1, 2);
    for changed in [
        without_second,
        swapped.concat(),
        format!("{export}\n"),
        format!("{export}{}", raw[raw.len() - 1]),
        export.trim_end().to_string(),
        String::new(),
    ] {
        assert!(verify_export(changed.as_bytes(), &keys).is_err());
    }

    // --- Even signed by the Runner's key, a file that contradicts its own hashes is rejected. ---
    let lines: Vec<Value> = raw[..raw.len() - 1]
        .iter()
        .map(|line| serde_json::from_str(line).expect("json line"))
        .collect();
    assert!(verify_export(&resign(2, &lines).await, &keys).is_ok());
    let find = |kind: &str, text: &str| {
        lines
            .iter()
            .position(|line| line["kind"] == kind && line.to_string().contains(text))
            .unwrap_or_else(|| panic!("no {kind} line with {text}"))
    };
    let edits = [
        (
            find("entry", "approved"),
            "event_json",
            "approved",
            "rejected",
        ),
        (
            find("entry", ARTIFACT),
            "event_json",
            ARTIFACT,
            "another-artifact",
        ),
        (
            find("blob", "large-body"),
            "body",
            "large-body",
            "other-body",
        ),
    ];
    for (index, field, from, to) in edits {
        let mut changed = lines.clone();
        let text = changed[index][field]
            .as_str()
            .expect("text")
            .replace(from, to);
        changed[index][field] = Value::from(text);
        let failure = verify_export(&resign(2, &changed).await, &keys).expect_err("contradiction");
        assert!(
            matches!(
                failure,
                ProvExportFailure::Chain { .. } | ProvExportFailure::Blob { .. }
            ),
            "{field}: {failure}"
        );
    }
    // A Context export that hides an event, and one whose Signed Heads are gone.
    let mut hidden = lines.clone();
    hidden[1].as_object_mut().unwrap().remove("event_json");
    let mut headless = lines.clone();
    headless.retain(|line| line["kind"] != "signed_head");
    for changed in [hidden, headless] {
        let failure = verify_export(&resign(2, &changed).await, &keys).expect_err("incomplete");
        assert!(
            matches!(failure, ProvExportFailure::Chain { .. }),
            "{failure}"
        );
    }
    let mut newer = lines.clone();
    newer[0]["format"] = json!("karakara-prov-export/v2");
    newer[0]["new_field"] = json!(true);
    assert!(matches!(
        verify_export(&resign(2, &newer).await, &keys),
        Err(ProvExportFailure::UnsupportedFormat { .. })
    ));
    assert_eq!(lines[0]["format"], PROV_EXPORT_FORMAT);

    // --- A log changed in the database is not exported under a fresh signature. ---
    store
        .db()
        .query("UPDATE prov_log SET event_json = string::replace(event_json, 'approved', 'rejected') WHERE chain_id = $chain")
        .bind(("chain", format!("context/{CONTEXT}")))
        .await
        .and_then(surrealdb::IndexedResults::check)
        .expect("tamper with the log");
    assert!(matches!(
        store.export_provenance(&scope(None)).await,
        Err(ProvenanceError::ExportLogInvalid { .. })
    ));
}
