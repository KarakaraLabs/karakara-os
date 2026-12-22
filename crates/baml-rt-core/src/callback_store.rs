// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Host contracts for `system/callback` persistence and delivery gating.
//!
//! # Architecture (proportional layering)
//!
//! Dependencies flow **inward** to this crate; nothing here depends on tool bundles.
//!
//! | Concern | Crate / location |
//! | --- | --- |
//! | [`CallbackStore`], [`StoredCallback`], [`ScheduleCallbackRequest`], [`CallbackDeliveryGate`] | **`baml-rt-core`** (this module) |
//! | Dispatch metadata keys (`schedulingContextId`, …) | [`crate::dispatch`] |
//! | Wall-clock millis for rows / producer payloads | [`crate::now_unix_ms`] |
//! | `install_callback_store` / `install_callback_delivery_gate` globals | **`baml-tools-system`** (`callback_store.rs`, `callback_delivery_gate.rs`) — service locator |
//! | `system/callback` tool + event producer | **`baml-tools-system`** (`callback_bundle`, `callback_producer`) |
//! | Surreal persistence implementing [`CallbackStore`] | **`baml-agent-runner`** (`deployment_state::DeploymentStateStore`) |
//!
//! The runner binary wires the store at startup by calling
//! `baml_tools_system::callback_store::install_callback_store` with an `Arc<dyn CallbackStore>`
//! backed by `DeploymentStateStore`.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AgentPackageName, BamlRtError, Result,
    ids::{AgentId, ContextId, MessageId, TaskId},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StoredCallback {
    pub callback_id: String,
    pub source_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dedupe_key: Option<String>,
    pub payload: Value,
    pub scheduled_for_unix_ms: u64,
    pub requested_at_unix_ms: u64,
    /// Dispatch scope (child context for detached).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_id: Option<ContextId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    /// A2A turn that scheduled the callback; used for delivery deferral only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduling_context_id: Option<ContextId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduling_task_id: Option<TaskId>,
    /// Agent that scheduled the callback. Its AgentId digests the agent's behavior (code,
    /// BAML, tools and their schemas, subscriptions), so a deployed revision with another
    /// AgentId never receives this callback.
    pub requesting_agent_id: AgentId,
    /// Agent Package that scheduled the callback: the only agent it is delivered to.
    pub requesting_agent_package: AgentPackageName,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requesting_message_id: Option<MessageId>,
}

#[derive(Debug, Clone)]
pub struct ScheduleCallbackRequest {
    pub source_key: String,
    pub dedupe_key: Option<String>,
    pub payload: Value,
    pub scheduled_for_unix_ms: u64,
    pub requested_at_unix_ms: u64,
    pub context_id: Option<ContextId>,
    pub task_id: Option<TaskId>,
    pub scheduling_context_id: Option<ContextId>,
    pub scheduling_task_id: Option<TaskId>,
    pub requesting_agent_id: AgentId,
    pub requesting_agent_package: AgentPackageName,
    pub requesting_message_id: Option<MessageId>,
}

#[derive(Debug, Clone)]
pub struct ScheduleCallbackResult {
    pub callback: StoredCallback,
    pub created: bool,
}

#[derive(Debug, Clone)]
pub enum CancelCallbackSelector {
    CallbackId(String),
    DedupeKey {
        source_key: String,
        dedupe_key: String,
    },
}

/// Durable store backing `system/callback`.
///
/// ## Dispatch vs scheduling scope
///
/// - **`context_id` / `task_id`**: **Dispatch** scope on the emitted event / dispatch request.
///   For **detached** continuation the host mints a **child** context and task; for
///   **resume_current_task** they match the active A2A task.
/// - **`scheduling_context_id` / `scheduling_task_id`**: **Scheduling** scope — the A2A turn
///   that called `system/callback`. The runner delivery gate uses **only** these (with
///   `requesting_agent_id`) for in-flight deferral.
///
/// ## Delivery
///
/// Delivery is intentionally at-least-once, and the row is the unit of delivery. The
/// callback producer emits a due callback to the agent that scheduled it, then settles that
/// row alone: `mark_callbacks_delivered` once the agent accepted, nothing on a failure (the
/// row stays `pending` and is emitted again on a later poll), or
/// `mark_callbacks_undeliverable` once a callback no agent could receive is past its grace
/// period. One callback's outcome never holds back another's.
///
/// Implementors must keep pending callbacks across crashes and restarts until one of the
/// two terminal marks is applied. A pending callback may be marked as emitted first; such a
/// row stays eligible for redelivery but no longer takes part in dedupe and cancel lookups.
/// Consuming agents should treat callback payloads as idempotent.
#[async_trait]
pub trait CallbackStore: Send + Sync {
    async fn schedule_callback(
        &self,
        request: ScheduleCallbackRequest,
    ) -> Result<ScheduleCallbackResult>;

    async fn cancel_callback(
        &self,
        selector: CancelCallbackSelector,
    ) -> Result<Option<StoredCallback>>;

    /// Pending callbacks due by `now_unix_ms`: never-emitted ones first, then those emitted
    /// least recently, so callbacks that keep failing cannot take every slot of a poll.
    async fn list_due_callbacks(
        &self,
        now_unix_ms: u64,
        limit: usize,
    ) -> Result<Vec<StoredCallback>>;

    /// Claim pending callbacks for emission: stamps the first emission once and the latest
    /// emission every time. Returns the ids that were still pending.
    async fn mark_callbacks_emitted(
        &self,
        callback_ids: &[String],
        emitted_at_unix_ms: u64,
    ) -> Result<Vec<String>>;

    async fn mark_callbacks_delivered(
        &self,
        callback_ids: &[String],
        delivered_at_unix_ms: u64,
    ) -> Result<()>;

    /// Give up on pending callbacks that no agent could receive. Terminal, like delivered.
    async fn mark_callbacks_undeliverable(
        &self,
        callback_ids: &[String],
        undeliverable_at_unix_ms: u64,
    ) -> Result<()>;
}

/// What the host decides for one due callback before it is emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackDeliveryVerdict {
    /// Emit it on this poll cycle.
    Emit,
    /// Leave it pending and ask again on a later cycle.
    Defer,
    /// Never deliver it: the scheduling agent's package now runs another AgentId, whose
    /// tools or behavior may differ. The callback is marked undeliverable.
    Drop,
}

/// Host-installed gate deciding what happens to a due callback.
///
/// This is intentionally optional. Hosts that do not install a gate get the
/// default behavior: every due callback is emitted immediately.
#[async_trait]
pub trait CallbackDeliveryGate: Send + Sync {
    async fn callback_verdict(&self, callback: &StoredCallback) -> Result<CallbackDeliveryVerdict>;
}

/// Used by `baml-tools-system` when the global callback store is missing.
pub fn callback_store_not_installed() -> BamlRtError {
    BamlRtError::InvalidArgument("system/callback store is not installed in this host".to_string())
}
