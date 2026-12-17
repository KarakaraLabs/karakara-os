// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;

use baml_rt_core::ids::{AgentId, TaskId};
use thiserror::Error;

/// A turn resolved to a different agent and artifact than the context pinned.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "context route binding conflict for context {context_id}, package {package_name}: \
     pinned agent {pinned_agent_id} artifact {pinned_artifact_hash}, \
     resolved agent {resolved_agent_id} artifact {resolved_artifact_hash}"
)]
pub struct ContextRouteBindingConflict {
    pub context_id: String,
    pub package_name: String,
    pub pinned_agent_id: String,
    pub pinned_artifact_hash: String,
    pub resolved_agent_id: String,
    pub resolved_artifact_hash: String,
}

#[derive(Debug, Error)]
pub enum ProvenanceError {
    #[error("provenance storage error: {0}")]
    Storage(#[from] Box<dyn std::error::Error + Send + Sync>),
    /// Concurrent writers contended on a shared record (agent runtime instance,
    /// context entity, etc.) and the bounded retry budget was exhausted. Distinct
    /// from [`ProvenanceError::Storage`] so the host can re-queue rather than
    /// classifying the failure as `LlmCorrectable`.
    #[error("provenance write contention exhausted retries: {details}")]
    Contention { details: String },
    #[error("invalid provenance activity anchor {activity_anchor}: {reason}")]
    InvalidEvent {
        activity_anchor: String,
        reason: String,
    },
    #[error("missing required field for activity anchor {activity_anchor}: {field}")]
    MissingField {
        activity_anchor: String,
        field: String,
    },
    #[error("invalid provenance mapping: {relation} ({from_label} -> {to_label})")]
    InvalidMapping {
        relation: String,
        from_label: String,
        to_label: String,
    },
    #[error("missing required label for {kind} {node_id}")]
    MissingLabel { node_id: String, kind: String },
    #[error("corrupt provenance_payload row: {reason}")]
    CorruptPayloadRow { reason: String },
    /// `archive_body.entry` JSON could not be decoded into `ArchiveEntry` (tools crate).
    #[error("corrupt archive_body.entry: {reason}")]
    CorruptArchiveEntry { reason: String },
    /// Another `Message` graph node already owns this activity anchor in the scoped context.
    /// Emission must be idempotent (same `node_id`); conflicting rows indicate a host/emitter bug.
    #[error(
        "message activity anchor {activity_anchor} already bound to graph node {existing_node_id} \
         in context {context_id}; this write expects entity {expected_entity_id}"
    )]
    MessageActivityAnchorConflict {
        activity_anchor: String,
        context_id: String,
        existing_node_id: String,
        expected_entity_id: String,
    },
    /// Task exists but has no executing-agent head pointer — not an episode scope (e.g. poll ingress).
    #[error("task {task_id} is not bound to an executing agent; episode assembly refused")]
    EpisodeUnbound { task_id: TaskId },
    /// Head-pointer lookup timed out during episode assembly.
    #[error("task {task_id} executing-agent resolution timed out during episode assembly")]
    EpisodeAgentResolutionTimedOut { task_id: TaskId },
    /// A task is written by one agent only: the agent it was first bound to.
    #[error("task {task_id} belongs to agent {owner}; agent {writer} may not write to it")]
    TaskOwnedByAnotherAgent {
        task_id: TaskId,
        owner: AgentId,
        writer: AgentId,
    },
    /// The task's owner could not be read in time, so a write to it is refused.
    #[error("task {task_id} owner could not be resolved; write refused")]
    TaskOwnerResolutionTimedOut { task_id: TaskId },
    /// A write presented a fence older than the pair's current lease.
    #[error(
        "stale context-agent lease fence for context {context_id}, agent {agent_id} \
         (boot {boot_event_id}, token {fencing_token})"
    )]
    StaleContextAgentLease {
        context_id: String,
        agent_id: String,
        boot_event_id: String,
        fencing_token: u64,
    },
    /// Automatic takeover would cross a revision boundary.
    #[error(
        "context-agent lease artifact mismatch for context {context_id}, agent {agent_id}: \
         held {held_artifact_hash}, requested {requested_artifact_hash}"
    )]
    LeaseArtifactMismatch {
        context_id: String,
        agent_id: String,
        held_artifact_hash: String,
        requested_artifact_hash: String,
    },
    /// A turn resolved to a different agent and artifact than the context pinned.
    #[error(transparent)]
    ContextRouteBindingConflict(Box<ContextRouteBindingConflict>),
    /// A `prov_log`, `prov_log_head`, or `prov_log_pending` row could not be decoded or validated.
    #[error("corrupt provenance log row: {reason}")]
    CorruptLogRow { reason: String },
    /// Replaying a logged event required an offloaded blob that is not present in `provenance_payload_blob`.
    #[error("missing provenance log blob {content_hash}")]
    MissingLogBlob { content_hash: String },
    /// An offloaded blob referenced by a logged event failed hash/length validation or JSON decode.
    #[error("corrupt provenance log blob {content_hash}: {reason}")]
    CorruptLogBlob {
        content_hash: String,
        reason: String,
    },
    /// The location given for an existing provenance database does not hold one.
    #[error("no provenance database at {location}: {reason}")]
    NoProvenanceDatabase { location: String, reason: String },
    /// A Signed Head could not be produced.
    #[error("provenance head signing failed: {reason}")]
    HeadSigning { reason: String },
    /// The provenance signing key file could not be read, validated, or created.
    #[error("provenance signing key file {}: {source}", path.display())]
    SigningKeyFile {
        path: PathBuf,
        source: std::io::Error,
    },
    /// A Provenance Export is signed, so a Runner without a signer cannot make one.
    #[error("provenance export needs signing: start the Runner with --provenance-signing")]
    ExportNeedsSigning,
    #[error("encode provenance export line")]
    ExportEncode(#[source] serde_json::Error),
    /// The log holds nothing for the Context or Task to export.
    #[error("no provenance log entries for context {context_id}{}", task_id.as_ref().map(|id| format!(", task {id}")).unwrap_or_default())]
    ExportScopeNotFound {
        context_id: String,
        task_id: Option<String>,
    },
    /// The stored log failed verification, so it is not exported under a fresh signature.
    #[error("provenance export refused: chain {chain_id} failed verification: {reason}")]
    ExportLogInvalid { chain_id: String, reason: String },
    /// A Signed Head's signature does not match its content and key.
    #[error("invalid signature on head {chain_id}#{seq}: {reason}")]
    InvalidHeadSignature {
        chain_id: String,
        seq: u64,
        reason: String,
    },
}

pub type Result<T> = std::result::Result<T, ProvenanceError>;
