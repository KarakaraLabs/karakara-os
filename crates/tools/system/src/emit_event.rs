// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! `system/emit_event`: an Agent emits a typed domain event onto the Host Event Spine.
//!
//! The tool only persists the event and wakes the runner's agent event lane; delivery to
//! subscribed agents happens there, so the emitting turn never waits on a subscriber.
//! Every addressing and causation field is host-stamped from the calling agent's session
//! context, and an emission that would take its chain past `max_hops` is refused.

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU32, Ordering},
};

use baml_rt_core::{
    AGENT_EVENT_ROUTING_KEY, AGENT_EVENT_SOURCE_KIND, AgentDispatchRoutingKey, AgentEventCausation,
    AgentPackageName, BamlRtError, ContextId, EventSchemaVersion, EventSourceKind, ProducedEvent,
    Result, clock_events,
    event_subscription::EventSourceKey,
    ids::{AgentId, MessageId, TaskId},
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

/// `max_hops` of a runner that was not told otherwise. Real chains are a handful of hops;
/// the limit only has to stop a cycle before it burns through a model budget.
pub const DEFAULT_MAX_HOPS: u32 = 16;

static MAX_HOPS: AtomicU32 = AtomicU32::new(DEFAULT_MAX_HOPS);

/// Set the longest chain of agent-emitted events this runner lets through.
pub fn set_max_hops(max_hops: u32) {
    MAX_HOPS.store(max_hops, Ordering::Relaxed);
}

/// Longest chain of agent-emitted events this runner lets through: an emission whose
/// stamped `hopCount` would be higher is refused.
pub fn max_hops() -> u32 {
    MAX_HOPS.load(Ordering::Relaxed)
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
    /// Message the emitting Invocation was handling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emitter_message_id: Option<MessageId>,
    /// Hops of agent-emitted events up to and including this one.
    pub hop_count: u32,
    pub payload: Value,
}

impl AgentEventEnvelope {
    /// Rebuild the [`ProducedEvent`] the host publishes for a claimed ingress item.
    ///
    /// `task_id` stays unset so each subscriber gets its own Task under the shared
    /// Context; the host-stamped `message_id` is what makes that Task deterministic.
    /// The event's metadata is its [`AgentEventCausation`].
    pub fn into_produced_event(item: &IngressItem) -> Result<ProducedEvent> {
        Self::from_ingress_item(item)?.produced_event(item)
    }

    /// Read back the envelope `system/emit_event` stored as the item's payload.
    pub fn from_ingress_item(item: &IngressItem) -> Result<Self> {
        serde_json::from_str(&item.payload_json).map_err(|err| {
            BamlRtError::InvalidArgument(format!(
                "agent event ingress payload deserialize failed: {err}"
            ))
        })
    }

    /// [`Self::into_produced_event`] for an envelope already read from `item`.
    pub fn produced_event(self, item: &IngressItem) -> Result<ProducedEvent> {
        let envelope = self;
        let routing_key =
            AgentDispatchRoutingKey::parse(AGENT_EVENT_ROUTING_KEY).ok_or_else(|| {
                BamlRtError::InvalidArgument(format!(
                    "invalid agent event routing key '{AGENT_EVENT_ROUTING_KEY}'"
                ))
            })?;
        let causation = AgentEventCausation {
            emitter_agent: envelope.emitter_agent_package,
            emitter_agent_id: envelope.emitter_agent_id,
            causation_task_id: envelope.emitter_task_id,
            causation_message_id: envelope.emitter_message_id,
            hop_count: envelope.hop_count,
        };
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
            metadata: Some(causation.into_metadata()),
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

/// Schema prefixes the runtime keeps for its own events; no agent may emit under them.
const RESERVED_SCHEMA_PREFIXES: [&str; 2] = ["host.", "system."];

/// Enforce the calling agent's Outbound Contract on one emission.
///
/// Reserved prefixes are refused first, so listing one in `emits` grants nothing.
fn check_outbound_contract(
    schema_version: &EventSchemaVersion,
    emits: &[EventSchemaVersion],
    emitter_agent_package: &AgentPackageName,
) -> Result<()> {
    // Schema versions are case-sensitive, the reservation is not: `HOST.x` is refused too.
    let lowercased = schema_version.as_str().to_ascii_lowercase();
    if let Some(prefix) = RESERVED_SCHEMA_PREFIXES
        .iter()
        .find(|prefix| lowercased.starts_with(**prefix))
    {
        return Err(BamlRtError::InvalidArgument(format!(
            "system/emit_event: schemaVersion '{schema_version}' uses the reserved runtime \
             prefix '{prefix}' and cannot be emitted by an agent"
        )));
    }
    if !emits.contains(schema_version) {
        return Err(BamlRtError::InvalidArgument(format!(
            "system/emit_event: schemaVersion '{schema_version}' is not declared in the emits \
             allowlist of agent '{emitter_agent_package}' (manifest `discovery.emits`)"
        )));
    }
    Ok(())
}

/// Longest accepted `topic`, in bytes.
const MAX_TOPIC_LEN: usize = 128;

/// Host-built source key of an emitted event: `agent:<package>` or, with a topic,
/// `agent:<package>/<topic>`.
///
/// A topic is case-sensitive: `/`-separated segments of ASCII letters, digits, `_`, `-` and `.`; a
/// segment may not start with `.`. That keeps whitespace, `:` and path traversal out of
/// a key subscribers match by prefix.
fn agent_event_source_key(
    emitter_agent_package: &AgentPackageName,
    topic: Option<&str>,
) -> Result<EventSourceKey> {
    let key = match topic {
        None => format!("{AGENT_EVENT_SOURCE_KIND}:{emitter_agent_package}"),
        Some(topic) => {
            let segment_ok = |segment: &str| {
                !segment.is_empty()
                    && !segment.starts_with('.')
                    && segment.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
                    })
            };
            if topic.len() > MAX_TOPIC_LEN || !topic.split('/').all(segment_ok) {
                return Err(BamlRtError::InvalidArgument(format!(
                    "system/emit_event: invalid topic '{topic}': use `/`-separated segments of \
                     letters, digits, `_`, `-` and `.` (no segment starting with `.`), at most \
                     {MAX_TOPIC_LEN} bytes"
                )));
            }
            format!("{AGENT_EVENT_SOURCE_KIND}:{emitter_agent_package}/{topic}")
        }
    };
    EventSourceKey::parse(&key).ok_or_else(|| {
        BamlRtError::InvalidArgument(format!(
            "system/emit_event could not build a source key for {emitter_agent_package}"
        ))
    })
}

/// Longest accepted `dedupeKey`, in bytes.
const MAX_DEDUPE_KEY_LEN: usize = 256;
/// UUIDv5 namespace of deduplicated agent event ids. Changing it forgets every key.
const DEDUPED_EVENT_NAMESPACE: Uuid = Uuid::from_u128(0x6b61_7261_6b61_7261_8a67_656e_745f_6576);

/// Event identity for a call carrying `dedupeKey`: the same key under the same Context,
/// emitting package and schema always names the same inbox row, so the inbox refuses
/// the replay for as long as that row exists.
fn deduped_event_uuid(
    context_id: &ContextId,
    emitter_agent_package: &AgentPackageName,
    schema_version: &EventSchemaVersion,
    dedupe_key: &str,
) -> Result<Uuid> {
    if dedupe_key.len() > MAX_DEDUPE_KEY_LEN {
        return Err(BamlRtError::InvalidArgument(format!(
            "system/emit_event: dedupeKey must be at most {MAX_DEDUPE_KEY_LEN} bytes"
        )));
    }
    // Length-prefixed so no two field combinations share a name.
    let mut name = Vec::new();
    for field in [
        context_id.to_string().as_str(),
        emitter_agent_package.as_str(),
        schema_version.as_str(),
        dedupe_key,
    ] {
        name.extend_from_slice(&(field.len() as u64).to_be_bytes());
        name.extend_from_slice(field.as_bytes());
    }
    Ok(Uuid::new_v5(&DEDUPED_EVENT_NAMESPACE, &name))
}

/// `hopCount` of an event emitted from an Invocation `inbound_hop_count` hops into its
/// chain, or an error when that is past `max_hops`.
///
/// Self-delivery exclusion does not stop a cycle such as A → B → A, and every hop is an
/// agent turn; this is what ends one.
fn next_hop_count(inbound_hop_count: u32, max_hops: u32) -> Result<u32> {
    let hop_count = inbound_hop_count.saturating_add(1);
    if hop_count > max_hops {
        return Err(BamlRtError::InvalidArgument(format!(
            "system/emit_event: this event would be hop {hop_count} of its chain of \
             agent-emitted events, past the host limit max_hops={max_hops}; it was not emitted"
        )));
    }
    Ok(hop_count)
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
    check_outbound_contract(&schema_version, &session_ctx.emits, &emitter_agent_package)?;
    let hop_count = next_hop_count(session_ctx.hop_count, max_hops())?;
    // Blank optional fields count as absent: models often fill them with "".
    let topic = input.topic.as_deref().filter(|topic| !topic.is_empty());
    let dedupe_key = input.dedupe_key.as_deref().filter(|key| !key.is_empty());
    let source_key = agent_event_source_key(&emitter_agent_package, topic)?;

    let event_uuid = match dedupe_key {
        None => Uuid::new_v4(),
        Some(dedupe_key) => deduped_event_uuid(
            &session_ctx.context_id,
            &emitter_agent_package,
            &schema_version,
            dedupe_key,
        )?,
    };
    let ingress_id = IngressId::parse(event_uuid.to_string())
        .ok_or_else(|| BamlRtError::InvalidArgument("empty agent event id".into()))?;
    let envelope = AgentEventEnvelope {
        schema_version,
        context_id: session_ctx.context_id.clone(),
        emitter_agent_package,
        emitter_agent_id: session_ctx.agent_id.clone(),
        emitter_task_id: session_ctx.task_id.clone(),
        emitter_message_id: session_ctx.message_id.clone(),
        hop_count,
        payload,
    };
    let item = IngressItem {
        ingress_id: ingress_id.clone(),
        source_kind: agent_event_source_kind(),
        source_key,
        payload_json: serde_json::to_string(&envelope).map_err(BamlRtError::Json)?,
        enqueued_at_unix_ms: next_emit_order_ms(),
    };

    let enqueued = require_ingress_store()?.enqueue(&item).await?;
    if enqueued {
        agent_event_wakeup().notify_one();
    }
    debug!(
        event_id = %ingress_id,
        schema = %envelope.schema_version,
        source_key = %item.source_key,
        context_id = %envelope.context_id,
        hop_count,
        enqueued,
        "system/emit_event enqueued agent event"
    );
    Ok(EmitEventOutput {
        event_id: ingress_id.to_string(),
        enqueued,
    })
}

/// Enqueue time for the next emission, strictly increasing within this process.
///
/// The inbox hands events out in enqueue-time order, which is the emit order each
/// `(Context, Agent)` pair is served in. Two emissions in the same millisecond would
/// otherwise tie and fall back to their random ids.
fn next_emit_order_ms() -> u64 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now_ms = now_unix_ms(clock_events::AGENT_EVENT_EMIT);
    let mut last = LAST.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        let next = now_ms.max(last + 1);
        match LAST.compare_exchange_weak(
            last,
            next,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(observed) => last = observed,
        }
    }
}
