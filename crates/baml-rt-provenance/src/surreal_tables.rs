// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Shared SurrealDB table names and payload SQL fragments (single source of truth).

pub(crate) const TBL_NODE: &str = "prov_node";
pub(crate) const TBL_EDGE: &str = "prov_edge";
pub(crate) const TBL_PAYLOAD: &str = "provenance_payload";
pub(crate) const TBL_PAYLOAD_BLOB: &str = "provenance_payload_blob";
/// Alias for SQL fragments that historically used `TBL_BLOB`.
pub(crate) const TBL_BLOB: &str = TBL_PAYLOAD_BLOB;
pub(crate) const TBL_ARCHIVE_PREFIX_REGISTRY: &str = "archive_prefix_registry";
pub(crate) const TBL_ARCHIVE_LOCAL_COUNTER: &str = "archive_local_counter";
pub(crate) const TBL_ARCHIVE_BODY: &str = "archive_body";
/// Create-only claim per `gate_id`: the writer that creates it posts the channel confirmation.
pub(crate) const TBL_GATE_CONFIRMATION_CLAIM: &str = "gate_confirmation_claim";
/// Create-only decision per `gate_id`: the first writer wins and every reader sees that outcome.
pub(crate) const TBL_GATE_DECISION: &str = "gate_decision";
/// Stable `#N` index per `(context_id, activity_anchor, source)`; idempotent insert.
pub(crate) const TBL_HISTORY_REF_REGISTRY: &str = "history_ref_registry";
/// Monotonic per-context ref counter shared by `#N` and flat `@N` (`prefix = 1`) slots.
pub(crate) const TBL_SESSION_REF_COUNTER: &str = "session_ref_counter";
/// Immutable stable Agent registrations, keyed by `agent_id`.
pub(crate) const TBL_AGENT_IDENTITY_REGISTRY: &str = "agent_identity_registry";
/// Immutable exact-package registrations, keyed by `artifact_hash`.
pub(crate) const TBL_AGENT_ARTIFACT_REGISTRY: &str = "agent_artifact_registry";
/// Materialized context picker rows (latest message per context).
pub(crate) const TBL_CONTEXT_PICKER_INDEX: &str = "context_picker_index";
/// Ordered transcript rows with prompt ownership (Message / ToolCall / SessionStep per context).
pub(crate) const TBL_CONTEXT_TRANSCRIPT_INDEX: &str = "context_transcript_index";
/// Write-maintained planning heads per `(context_id, task_id)`.
pub(crate) const TBL_CONTEXT_PLANNING_INDEX: &str = "context_planning_index";
/// Latest context compaction head per `(context_id, task_entity_id?)`.
pub(crate) const TBL_CONTEXT_COMPACTION_INDEX: &str = "context_compaction_index";
/// Operational execution-ownership lease per `(context_id, agent_id)`.
/// Never a provenance node, history row, or prompt row.
pub(crate) const TBL_CONTEXT_AGENT_LEASES: &str = "context_agent_leases";
/// Operational pinned revision per `(context_id, package_name)`.
/// Never a provenance node, history row, or prompt row.
pub(crate) const TBL_CONTEXT_ROUTE_BINDINGS: &str = "context_route_bindings";
/// Append-only hash-chained Provenance Log entries, keyed by `(chain_id, seq)`.
pub(crate) const TBL_PROV_LOG: &str = "prov_log";
/// Current committed head per Provenance Log chain (`chain_id`), holding `seq`, `entry_hash`, `stamped_seq`.
pub(crate) const TBL_PROV_LOG_HEAD: &str = "prov_log_head";
/// Per-entry pending graph-projection marker, deleted once graph projection commits.
pub(crate) const TBL_PROV_LOG_PENDING: &str = "prov_log_pending";

/// Append-only Signed Heads, keyed by `(chain_id, seq)`.
pub(crate) const TBL_PROV_SIGNED_HEAD: &str = "prov_signed_head";
/// Public keys this store has signed heads with, keyed by `key_id`.
pub(crate) const TBL_PROV_SIGNING_KEY: &str = "prov_signing_key";

/// Column list for `PayloadRecord` round-trip SELECTs (must match serde fields).
pub(crate) const PAYLOAD_ROW_SELECT: &str = "payload_id, activity_anchor_id, activity_id, payload_kind, payload_json, content_hash, storage_kind, file_key, search_text";

/// Column list for `ProvLogEntry` SELECTs.
pub(crate) const PROV_LOG_ROW_SELECT: &str =
    "chain_id, seq, event_id, event_json, event_hash, prev_hash, entry_hash";

/// FTS predicate for activity-scoped payload search; bind name `query_text`.
pub(crate) const FTS_PAYLOAD_ACTIVITY_WHERE: &str =
    "search_text @@ $query_text AND activity_id IS NOT NONE";
