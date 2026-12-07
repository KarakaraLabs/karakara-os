// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Operator-facing operational transcript rows (failures, dispatch, task status).
//! Included in episode plain-text export and HTTP `profile=full` conversation-history;
//! excluded from BAML `conversation_transcript` / `session_history` agent projection.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationalEventKind {
    DispatchRejected,
    DispatchTransportError,
    DispatchAccepted,
    SourcePollRecorded,
    /// An Agent emitted an event onto the Host Event Spine.
    AgentEventEmitted,
    LlmCallFailed,
    PromptRejected,
    TaskStatusChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationalEventSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationalEventContent {
    pub kind: OperationalEventKind,
    pub severity: OperationalEventSeverity,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_package: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_status: Option<String>,
    /// On a dispatch caused by an agent-emitted event: the Task the event was emitted from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causation_task_id: Option<String>,
    /// On an agent event emission and the dispatches it caused: the event's `hopCount`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hop_count: Option<u32>,
}

impl OperationalEventContent {
    #[must_use]
    pub fn is_meaningful(&self) -> bool {
        !self.summary.trim().is_empty()
    }
}
