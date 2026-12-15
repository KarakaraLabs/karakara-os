// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Authoritative tests for Signed Heads over the Provenance Log (ADR-0002 §5).

use std::{path::Path, sync::Arc};

use async_trait::async_trait;
use baml_rt_core::ids::{ActivityAnchorId, AgentId, ContextId, ExternalId, TaskId, UuidId};
use baml_rt_provenance::{
    AgentType, ContextAgentFence, ContextAgentLeaseRequest, EntryHash, HeadSignature, HeadSigner,
    HeadSigningIdentity, HeadStatement, HeadSweepOutcome, KeyFileSigner, LeaseAcquisition,
    ProvEvent, ProvLogChainId, ProvenanceError, ProvenanceWriter, SignatureAlg, SignedHead,
    SigningPublicKey, SurrealProvenanceStore, allocate_activity_anchor,
    metamodel::events::{NonEmptyString, TaskStatusKind},
};
use test_support::testing::provenance_fixtures::build_isolated_store;

const AGENT_UUID: &str = "00000000-0000-0000-0000-0000000000c2";
const RUNNER_ID: &str = "runner-1";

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

/// Install the key at `path` as the store's signer and return its public key.
async fn install_key(store: &SurrealProvenanceStore, path: &Path) -> SigningPublicKey {
    let signer = KeyFileSigner::load_or_create(path).expect("load or create key");
    let public_key = signer.public_key();
    store
        .install_head_signer(HeadSigningIdentity::new(Arc::new(signer), RUNNER_ID))
        .await
        .expect("install signer");
    public_key
}

/// Assert the chain's Signed Heads sit at `expected_seqs`, each matching its log entry and
/// verifying under `public_key`, and that the head row points at the latest one.
async fn assert_signed_at(
    store: &SurrealProvenanceStore,
    chain_id: &ProvLogChainId,
    public_key: &SigningPublicKey,
    expected_seqs: &[u64],
) -> Vec<SignedHead> {
    let entries = store.read_log_entries(chain_id).await.expect("entries");
    let heads = store.read_signed_heads(chain_id).await.expect("heads");
    let seqs: Vec<u64> = heads.iter().map(|h| h.statement.seq).collect();
    assert_eq!(seqs, expected_seqs, "signed positions on {chain_id}");
    for head in &heads {
        let seq = usize::try_from(head.statement.seq).unwrap();
        assert_eq!(head.statement.entry_hash, entries[seq].entry_hash);
        assert_eq!(head.statement.runner_id, RUNNER_ID);
        head.verify_signature(public_key).expect("valid signature");
    }
    let stamped = store
        .read_log_head(chain_id)
        .await
        .expect("head")
        .and_then(|head| head.stamped_seq);
    assert_eq!(stamped, expected_seqs.last().copied(), "{chain_id}");
    heads
}

/// The vector was computed outside this codebase (Python `cryptography`) from the ADR layout.
#[tokio::test]
async fn signed_head_layout_matches_independent_vector_and_detects_altered_fields() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("key");
    std::fs::write(&key_path, [7u8; 32]).unwrap();
    let signer = KeyFileSigner::load_or_create(&key_path).expect("load fixed seed");
    let public_key = signer.public_key();
    assert_eq!(
        public_key.to_hex(),
        "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c"
    );
    assert_eq!(
        public_key.key_id().to_hex(),
        "fe812c12f3ab4ce6ac5db69ac352f906cb1b11ef43fb33e252ef7ff552263889"
    );

    let statement = HeadStatement {
        chain_id: ProvLogChainId::context(&ContextId::from("ctx-1")),
        seq: 0,
        entry_hash: EntryHash::parse_hex(
            "223ee994d2b4d3c2aff39e12836233e0efcb32274696ff09f97b487771d98776",
        )
        .unwrap(),
        signed_at_ms: 1_700_000_000_000,
        runner_id: RUNNER_ID.to_string(),
        key_id: public_key.key_id(),
        alg: SignatureAlg::Ed25519,
    };
    let signature = signer
        .sign(&statement.signing_bytes().unwrap())
        .await
        .unwrap();
    let expected_hex = "bae3756ea7803edcaf822e9b79468fc2eee14433ed25bbf626b7b0dcae74e3e5\
                        72cc05043a3cd8fa8539d16d0a070132ce90c91dd7fee7b0ea01a2bb63917b0a";
    assert_eq!(signature.to_string(), expected_hex);
    assert_eq!(HeadSignature::parse_hex(expected_hex).unwrap(), signature);

    let head = SignedHead {
        statement,
        signature,
    };
    head.verify_signature(&public_key).expect("valid");

    type Alter = fn(&mut SignedHead);
    let alterations: [(&str, Alter); 7] = [
        ("chain_id", |h| {
            h.statement.chain_id = ProvLogChainId::lifecycle()
        }),
        ("seq", |h| h.statement.seq += 1),
        ("entry_hash", |h| h.statement.entry_hash = EntryHash::ZERO),
        ("signed_at_ms", |h| h.statement.signed_at_ms += 1),
        ("runner_id", |h| h.statement.runner_id.push('x')),
        ("key_id", |h| {
            h.statement.key_id = SigningPublicKey::ZERO.key_id()
        }),
        ("signature", |h| {
            let mut bytes = *h.signature.as_bytes();
            bytes[0] ^= 1;
            h.signature = HeadSignature::from_bytes(bytes);
        }),
    ];
    for (field, alter) in alterations {
        let mut altered = head.clone();
        alter(&mut altered);
        let err = altered
            .verify_signature(&public_key)
            .expect_err("altered head must not verify");
        assert!(
            matches!(err, ProvenanceError::InvalidHeadSignature { .. }),
            "{field}: {err:?}"
        );
    }
}

#[tokio::test]
async fn key_file_is_created_private_reused_and_never_replaced_when_malformed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("provenance-signing.key");

    let created = KeyFileSigner::load_or_create(&path).expect("create");
    assert_eq!(std::fs::read(&path).unwrap().len(), 32);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1,
        "no temporary file may stay behind"
    );
    let reloaded = KeyFileSigner::load_or_create(&path).expect("reload");
    assert_eq!(created.public_key(), reloaded.public_key());

    std::fs::write(&path, b"truncated").unwrap();
    let Err(err) = KeyFileSigner::load_or_create(&path) else {
        panic!("malformed key must fail");
    };
    assert!(matches!(err, ProvenanceError::SigningKeyFile { .. }));
    assert_eq!(std::fs::read(&path).unwrap(), b"truncated");
}

async fn acquire_fence(
    store: &SurrealProvenanceStore,
    context_id: &ContextId,
    boot: &str,
    now_ms: u64,
) -> ContextAgentFence {
    let acquired = store
        .acquire_context_agent_lease(
            ContextAgentLeaseRequest::new(
                context_id.clone(),
                agent_id(),
                ActivityAnchorId::from(boot),
                boot,
                now_ms,
            )
            .with_stale_after_ms(1_000),
        )
        .await
        .expect("acquire lease");
    let LeaseAcquisition::Acquired { lease, .. } = acquired else {
        panic!("expected acquired lease");
    };
    lease.fence()
}

/// A Task's terminal event commits with its Signed Head on every append transaction shape.
#[tokio::test]
async fn terminal_task_events_are_signed_in_their_append() {
    let dir = tempfile::tempdir().unwrap();
    let store = build_isolated_store().await;
    let key = install_key(&store, &dir.path().join("key")).await;

    // Unfenced, existing chain: only terminal statuses sign.
    let context_id = ContextId::from("ctx-terminal");
    let chain = ProvLogChainId::context(&context_id);
    let mut seq = 0;
    let mut signed = Vec::new();
    for (idx, status) in [
        TaskStatusKind::Submitted,
        TaskStatusKind::Working,
        TaskStatusKind::AuthRequired,
        TaskStatusKind::Completed,
        TaskStatusKind::Failed {
            reason: NonEmptyString::new("boom").expect("non-empty"),
        },
        TaskStatusKind::Canceled,
        TaskStatusKind::Rejected,
    ]
    .into_iter()
    .enumerate()
    {
        let task_id = task(&format!("task-{idx}"));
        store
            .add_event(ProvEvent::task_exists(context_id.clone(), task_id.clone()))
            .await
            .expect("task");
        let terminal = status.is_terminal();
        store
            .add_event(status_changed(&context_id, &task_id, status))
            .await
            .expect("status");
        if terminal {
            signed.push(seq + 1);
        }
        seq += 2;
        assert_signed_at(&store, &chain, &key, &signed).await;
    }

    // Unfenced, first entry of the chain.
    let genesis = ContextId::from("ctx-terminal-genesis");
    store
        .add_event(status_changed(
            &genesis,
            &task("task-genesis"),
            TaskStatusKind::Completed,
        ))
        .await
        .expect("genesis terminal");
    assert_signed_at(&store, &ProvLogChainId::context(&genesis), &key, &[0]).await;

    // Fenced, existing chain (acquire and takeover logged seq 0 and 1). A stale Runner signs
    // nothing.
    let fenced = ContextId::from("ctx-terminal-fenced");
    let fenced_chain = ProvLogChainId::context(&fenced);
    let stale = acquire_fence(&store, &fenced, "prov-boot-a", 10_000).await;
    let current = acquire_fence(&store, &fenced, "prov-boot-b", 20_000).await;
    let terminal = status_changed(&fenced, &task("task-fenced"), TaskStatusKind::Completed);
    let err = store
        .add_event_fenced(terminal.clone(), stale)
        .await
        .expect_err("stale fence");
    assert!(matches!(
        err,
        ProvenanceError::StaleContextAgentLease { .. }
    ));
    assert_signed_at(&store, &fenced_chain, &key, &[]).await;
    store
        .add_event_fenced(terminal.clone(), current.clone())
        .await
        .expect("current fence");
    assert_signed_at(&store, &fenced_chain, &key, &[2]).await;

    // Re-emitting the same event adds neither an entry nor a signature.
    store
        .add_event_fenced(terminal, current.clone())
        .await
        .expect("retry");
    assert_signed_at(&store, &fenced_chain, &key, &[2]).await;

    // Fenced, first entry: drop the chain the lease events made, keep the lease row.
    store
        .db()
        .query("DELETE prov_log; DELETE prov_log_head; DELETE prov_signed_head;")
        .await
        .and_then(surrealdb::IndexedResults::check)
        .expect("clear log");
    store
        .add_event_fenced(
            status_changed(&fenced, &task("task-fenced-2"), TaskStatusKind::Completed),
            current,
        )
        .await
        .expect("fenced genesis");
    assert_signed_at(&store, &fenced_chain, &key, &[0]).await;
}

/// The sweep signs what is owed, only once, and one bad chain does not stop the rest.
#[tokio::test]
async fn sweep_signs_owed_chains_once_and_isolates_failures() {
    let dir = tempfile::tempdir().unwrap();
    let store = build_isolated_store().await;
    let context_id = ContextId::from("ctx-sweep");
    let chain = ProvLogChainId::context(&context_id);
    let lifecycle = ProvLogChainId::lifecycle();

    // Logged before any signer exists, like chains written by an earlier version.
    store
        .add_event(ProvEvent::agent_booted(
            agent_id(),
            AgentType::new("sweep_agent").expect("type"),
            "1.0.0".to_string(),
            "sweep_agent@1.0.0".to_string(),
        ))
        .await
        .expect("boot");
    for name in ["a", "b"] {
        store
            .add_event(ProvEvent::task_exists(context_id.clone(), task(name)))
            .await
            .expect("task");
    }
    let err = store.sign_owed_heads().await.expect_err("no signer");
    assert!(matches!(err, ProvenanceError::HeadSigning { .. }));

    let key = install_key(&store, &dir.path().join("key")).await;
    let outcome = |signed, failed| HeadSweepOutcome { signed, failed };
    assert_eq!(store.sign_owed_heads().await.unwrap(), outcome(2, 0));
    assert_signed_at(&store, &chain, &key, &[1]).await;
    assert_signed_at(&store, &lifecycle, &key, &[0]).await;
    assert_eq!(store.sign_owed_heads().await.unwrap(), outcome(0, 0));

    // An already signed position whose head row claims otherwise cannot be signed again.
    store
        .db()
        .query("UPDATE prov_log_head SET stamped_seq = NONE WHERE chain_id = 'lifecycle'")
        .await
        .and_then(surrealdb::IndexedResults::check)
        .expect("reset stamp");
    store
        .add_event(ProvEvent::task_exists(context_id, task("c")))
        .await
        .expect("task");
    assert_eq!(store.sign_owed_heads().await.unwrap(), outcome(1, 1));
    assert_signed_at(&store, &chain, &key, &[1, 2]).await;
    assert_eq!(store.read_signed_heads(&lifecycle).await.unwrap().len(), 1);
}

struct UnavailableSigner;

#[async_trait]
impl HeadSigner for UnavailableSigner {
    fn alg(&self) -> SignatureAlg {
        SignatureAlg::Ed25519
    }

    fn public_key(&self) -> SigningPublicKey {
        SigningPublicKey::ZERO
    }

    async fn sign(&self, _message: &[u8]) -> Result<HeadSignature, ProvenanceError> {
        Err(ProvenanceError::HeadSigning {
            reason: "unavailable".to_string(),
        })
    }
}

/// A failing signer must not lose the event, and the owed signature survives a key rotation.
#[tokio::test]
async fn signer_failure_keeps_event_and_rotation_keeps_old_heads_valid() {
    let dir = tempfile::tempdir().unwrap();
    let store = build_isolated_store().await;
    let context_id = ContextId::from("ctx-rotation");
    let chain = ProvLogChainId::context(&context_id);
    let end_task = |name: &str| status_changed(&context_id, &task(name), TaskStatusKind::Completed);

    store
        .install_head_signer(HeadSigningIdentity::new(
            Arc::new(UnavailableSigner),
            RUNNER_ID,
        ))
        .await
        .expect("install");
    store.add_event(end_task("a")).await.expect("still logged");
    assert_eq!(store.read_log_entries(&chain).await.unwrap().len(), 1);
    assert_eq!(store.sign_owed_heads().await.unwrap().failed, 1);
    assert!(store.read_signed_heads(&chain).await.unwrap().is_empty());

    let old_key = install_key(&store, &dir.path().join("old")).await;
    assert_eq!(store.sign_owed_heads().await.unwrap().signed, 1);
    let first_recorded = store.read_signing_keys().await.unwrap();

    let new_key = install_key(&store, &dir.path().join("new")).await;
    store.add_event(end_task("b")).await.expect("second task");

    let heads = store.read_signed_heads(&chain).await.unwrap();
    assert_eq!(heads.len(), 2);
    heads[0].verify_signature(&old_key).expect("old head");
    heads[1].verify_signature(&new_key).expect("new head");
    heads[1]
        .verify_signature(&old_key)
        .expect_err("new head is not signed by the old key");

    // Going back to a known key keeps its original first use.
    install_key(&store, &dir.path().join("old")).await;
    let recorded = store.read_signing_keys().await.unwrap();
    assert_eq!(recorded.len(), 3);
    for key in &first_recorded {
        assert!(recorded.contains(key), "{key:?} changed: {recorded:?}");
    }
    for key in [old_key, new_key] {
        assert!(
            recorded
                .iter()
                .any(|r| r.public_key == key && r.key_id == key.key_id())
        );
    }
}

/// Task endings racing each other and the sweep leave every ending signed exactly once.
#[tokio::test]
async fn concurrent_task_endings_and_sweeps_sign_each_ending_once() {
    const WRITERS: usize = 12;
    let dir = tempfile::tempdir().unwrap();
    let store = build_isolated_store().await;
    let key = install_key(&store, &dir.path().join("key")).await;
    let context_id = ContextId::from("ctx-concurrent-heads");

    let mut handles = Vec::new();
    for i in 0..WRITERS {
        let store = Arc::clone(&store);
        let context_id = context_id.clone();
        handles.push(tokio::spawn(async move {
            let task_id = task(&format!("task-{i}"));
            store
                .add_event(ProvEvent::task_exists(context_id.clone(), task_id.clone()))
                .await
                .expect("task");
            assert_eq!(store.sign_owed_heads().await.expect("sweep").failed, 0);
            store
                .add_event(status_changed(
                    &context_id,
                    &task_id,
                    TaskStatusKind::Completed,
                ))
                .await
                .expect("ending");
        }));
    }
    for handle in handles {
        handle.await.expect("join");
    }
    assert_eq!(store.sign_owed_heads().await.expect("last sweep").failed, 0);

    let chain = ProvLogChainId::context(&context_id);
    let entries = store.read_log_entries(&chain).await.unwrap();
    assert_eq!(entries.len(), WRITERS * 2);
    let heads = store.read_signed_heads(&chain).await.unwrap();
    let seqs: Vec<u64> = heads.iter().map(|h| h.statement.seq).collect();
    assert_signed_at(&store, &chain, &key, &seqs).await;
    for entry in entries
        .iter()
        .filter(|e| e.event_json.contains("TaskStatusChanged"))
    {
        assert!(seqs.contains(&entry.seq), "ending {} unsigned", entry.seq);
    }
}
