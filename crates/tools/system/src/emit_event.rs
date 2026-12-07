// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! `system/emit_event`: an Agent emits a typed domain event onto the Host Event Spine.
//!
//! The tool only persists the event and wakes the runner's agent event lane; delivery to
//! subscribed agents happens there, so the emitting turn never waits on a subscriber.
//! Every addressing field is host-stamped from the calling agent's session context.

use std::sync::{Arc, OnceLock};

use baml_rt_core::{
    AGENT_EVENT_ROUTING_KEY, AGENT_EVENT_SOURCE_KIND, AgentDispatchRoutingKey, AgentPackageName,
    BamlRtError, ContextId, EventSchemaVersion, EventSourceKind, ProducedEvent, Result,
    clock_events,
    event_subscription::EventSourceKey,
    ids::{AgentId, TaskId},
    ingress_store::{IngressId, IngressItem},
    now_unix_ms,
};
use baml_rt_tools::{
    ToolBundle, ToolBundleMetadata, ToolHandler, require_ingress_store,
    tools::{
        ToolFunctionMetadata, ToolSessionContext, create_one_shot_tool_from_async_with_context,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Notify;
use tracing::debug;
use uuid::Uuid;

use crate::{
    metadata::system_emit_event_metadata,
    tools::{EmitEventInput, EmitEventOutput},
};

/// In-process wake-up for the runner's agent event lane.
///
/// `notify_one` keeps a permit when the lane is busy, so an emission that lands while
/// the lane is draining is still picked up on its next pass.
pub fn agent_event_wakeup() -> &'static Notify {
    static WAKEUP: OnceLock<Notify> = OnceLock::new();
    WAKEUP.get_or_init(Notify::new)
}

/// Source kind slice for agent-emitted ingress items.
pub fn agent_event_source_kind() -> EventSourceKind {
    EventSourceKind::parse(AGENT_EVENT_SOURCE_KIND).expect("static agent source kind")
}

/// Durable form of one emitted event, stored as the ingress item payload.
///
/// Everything except `schema_version` and `payload` is host-stamped at emit time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentEventEnvelope {
    pub schema_version: EventSchemaVersion,
    pub context_id: ContextId,
    pub emitter_agent_package: AgentPackageName,
    pub emitter_agent_id: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emitter_task_id: Option<TaskId>,
    pub payload: Value,
}

impl AgentEventEnvelope {
    /// Rebuild the [`ProducedEvent`] the host publishes for a claimed ingress item.
    ///
    /// `task_id` stays unset so each subscriber gets its own Task under the shared
    /// Context; the host-stamped `message_id` is what makes that Task deterministic.
    pub fn into_produced_event(item: &IngressItem) -> Result<ProducedEvent> {
        let envelope: Self = serde_json::from_str(&item.payload_json).map_err(|err| {
            BamlRtError::InvalidArgument(format!(
                "agent event ingress payload deserialize failed: {err}"
            ))
        })?;
        let routing_key =
            AgentDispatchRoutingKey::parse(AGENT_EVENT_ROUTING_KEY).ok_or_else(|| {
                BamlRtError::InvalidArgument(format!(
                    "invalid agent event routing key '{AGENT_EVENT_ROUTING_KEY}'"
                ))
            })?;
        Ok(ProducedEvent {
            routing_key,
            schema_version: envelope.schema_version,
            source_kind: item.source_kind.clone(),
            source_key: item.source_key.clone(),
            messages: vec![envelope.payload],
            context_id: Some(envelope.context_id),
            task_id: None,
            message_id: Some(agent_event_message_id(&item.ingress_id)),
            producer_key: None,
            metadata: None,
        })
    }
}

/// Host-fixed message id of an emitted event.
pub fn agent_event_message_id(ingress_id: &IngressId) -> String {
    format!("agent-event:{ingress_id}")
}

#[derive(Default)]
pub struct EmitEventBundle;

impl EmitEventBundle {
    pub fn new() -> Self {
        Self
    }
}

impl ToolBundle for EmitEventBundle {
    fn metadata(&self) -> ToolBundleMetadata {
        ToolBundleMetadata {
            name: system_emit_event_metadata().bundle().clone(),
            description: "System event emission tool.".to_string(),
            config_schema: None,
            secret_requests: Vec::new(),
        }
    }

    fn functions(&self) -> Vec<Arc<dyn ToolHandler>> {
        vec![emit_event_handler(system_emit_event_metadata())]
    }
}

pub fn emit_event_handler(metadata: ToolFunctionMetadata) -> Arc<dyn ToolHandler> {
    create_one_shot_tool_from_async_with_context::<(), EmitEventInput, EmitEventOutput, _>(
        metadata,
        move |session_ctx, input| Box::pin(async move { emit_event(&session_ctx, input).await }),
    )
}

async fn emit_event(
    session_ctx: &ToolSessionContext,
    input: EmitEventInput,
) -> Result<EmitEventOutput> {
    let schema_version = EventSchemaVersion::parse(&input.schema_version).ok_or_else(|| {
        BamlRtError::InvalidArgument("system/emit_event requires a non-empty schemaVersion".into())
    })?;
    let payload = input.payload.into_inner();
    if !payload.is_object() {
        return Err(BamlRtError::InvalidArgument(
            "system/emit_event payload must be a single JSON object".into(),
        ));
    }
    let emitter_agent_package = session_ctx.agent_package.clone().ok_or_else(|| {
        BamlRtError::InvalidArgument(
            "system/emit_event requires a deployed agent package to address the event".into(),
        )
    })?;
    let source_key =
        EventSourceKey::parse(format!("{AGENT_EVENT_SOURCE_KIND}:{emitter_agent_package}"))
            .ok_or_else(|| {
                BamlRtError::InvalidArgument(format!(
                    "system/emit_event could not build a source key for {emitter_agent_package}"
                ))
            })?;

    let ingress_id = IngressId::parse(Uuid::new_v4().to_string())
        .ok_or_else(|| BamlRtError::InvalidArgument("empty agent event id".into()))?;
    let envelope = AgentEventEnvelope {
        schema_version,
        context_id: session_ctx.context_id.clone(),
        emitter_agent_package,
        emitter_agent_id: session_ctx.agent_id.clone(),
        emitter_task_id: session_ctx.task_id.clone(),
        payload,
    };
    let item = IngressItem {
        ingress_id: ingress_id.clone(),
        source_kind: agent_event_source_kind(),
        source_key,
        payload_json: serde_json::to_string(&envelope).map_err(BamlRtError::Json)?,
        enqueued_at_unix_ms: now_unix_ms(clock_events::AGENT_EVENT_EMIT),
    };

    let enqueued = require_ingress_store()?.enqueue(&item).await?;
    agent_event_wakeup().notify_one();
    debug!(
        event_id = %ingress_id,
        schema = %envelope.schema_version,
        source_key = %item.source_key,
        context_id = %envelope.context_id,
        enqueued,
        "system/emit_event enqueued agent event"
    );
    Ok(EmitEventOutput {
        event_id: ingress_id.to_string(),
        enqueued,
    })
}
