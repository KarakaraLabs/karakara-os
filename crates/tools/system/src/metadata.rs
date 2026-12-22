// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! User-facing metadata for the system tool bundle.

use std::sync::Arc;

use baml_rt_core::{AGENT_EVENT_SOURCE_KIND, BamlRtError, EventSourceKind, Result};
use baml_rt_tools::{
    SessionPolicy, ToolCapability, ToolHandler, parse_tool_name_and_class, register_tool,
    tool_schema::ToolType,
    tools::{ToolAccess, ToolFunctionMetadata, ToolMetadataBuilder, TypeBasedMetadataBuilder},
};

use crate::tools::{
    CallbackToolInput, CallbackToolOutput, DiscoverAgentsNextOutput, DiscoverAgentsOpenInput,
    DiscoverAgentsSendInput, DiscoverToolsNextOutput, DiscoverToolsOpenInput,
    DiscoverToolsSendInput, EmitEventInput, EmitEventOutput, InternalA2aNextOutput,
    InternalA2aOpenInput, InternalA2aSendInput, ProvenanceQueryNextOutput,
    ProvenanceQueryOpenInput, ProvenanceQuerySendInput,
};

fn system_tool_build_unused() -> Result<Arc<dyn ToolHandler>> {
    Err(BamlRtError::InvalidArgument(
        "System tools are registered by the host via SystemBundle".to_string(),
    ))
}

fn build_a2a_metadata(tool_name: &str) -> ToolFunctionMetadata {
    let (name, class_name) =
        parse_tool_name_and_class(tool_name).expect("a2a tool name is a compile-time constant");
    TypeBasedMetadataBuilder::<InternalA2aOpenInput, InternalA2aSendInput, InternalA2aNextOutput>::new(
        name,
        class_name,
        "Opens a conversational session to another agent. Send a message (text or parts), Read the response, then Send follow-ups or Finish. Multiple Send/Read rounds are allowed within one session — use this for multi-turn conversations with the delegated agent.".to_string(),
    )
    .with_tags(vec!["system".to_string(), "a2a".to_string()])
    .with_access(ToolAccess::Write)
    .with_session_policy(SessionPolicy::MultiSend)
    .with_capability(ToolCapability::Streaming)
    .with_projection_semantics(
        "Chunk envelope and task-state identity only, without full message text bodies.",
        "Compact stream digest: chunk counts, completion state, and high-level task movement.",
        "Full batched conversation chunks and status/artifact updates for this read hop.",
    )
    .build_metadata()
}

pub fn system_internal_a2a_metadata() -> ToolFunctionMetadata {
    build_a2a_metadata("system/internal_a2a")
}

register_tool!(system_internal_a2a_metadata, system_tool_build_unused);

pub fn system_callback_metadata() -> ToolFunctionMetadata {
    let (name, class_name) =
        parse_tool_name_and_class("system/callback").expect("static tool name");
    TypeBasedMetadataBuilder::<(), CallbackToolInput, CallbackToolOutput>::new(
        name,
        class_name,
        "Schedules or cancels durable host-side callback events. Once `afterMs` has passed, the host dispatches a `system.callback.v1` event on the given source key to this agent only, and only if this agent's manifest subscriptions match that key. `afterMs` is a minimum delay. To wake other agents, emit an event with `system/emit_event` when the callback arrives.".to_string(),
    )
    .with_tags(vec![
        "system".to_string(),
        "callback".to_string(),
        "scheduler".to_string(),
    ])
    .with_access(ToolAccess::Write)
    .with_event_sources(vec![
        EventSourceKind::parse("system/callback").expect("system/callback is a valid source kind"),
    ])
    .build_metadata()
}

/// Karakara Gate tier tag for internal event signaling: passes an enforced gate without a
/// Parse Artifact, while the subscribers' own mutating tools stay behind Tier 2 / Tier 3.
const EMIT_EVENT_GATE_TIER_TAG: &str = "karakara:tier=1";

pub fn system_emit_event_metadata() -> ToolFunctionMetadata {
    let (name, class_name) =
        parse_tool_name_and_class("system/emit_event").expect("static tool name");
    TypeBasedMetadataBuilder::<(), EmitEventInput, EmitEventOutput>::new(
        name,
        class_name,
        "Emits one typed domain event onto the host event spine. Agents subscribed to the event's `schemaVersion` each receive it in their own task under the current context. The `schemaVersion` must be declared in this agent's manifest `emits`. Returns as soon as the event is durably enqueued; it does not wait for subscribers.".to_string(),
    )
    .with_tags(vec![
        "system".to_string(),
        "event".to_string(),
        EMIT_EVENT_GATE_TIER_TAG.to_string(),
    ])
    .with_access(ToolAccess::Write)
    .with_event_sources(vec![
        EventSourceKind::parse(AGENT_EVENT_SOURCE_KIND).expect("agent is a valid source kind"),
    ])
    .build_metadata()
}

fn build_discover_metadata<Open, SendInput, Next>(
    tool_name: &str,
    description: &str,
) -> ToolFunctionMetadata
where
    Open: ToolType + Send + Sync + 'static,
    SendInput: ToolType + Send + Sync + 'static,
    Next: ToolType + Send + Sync + 'static,
{
    let (name, class_name) = parse_tool_name_and_class(tool_name)
        .expect("discover tool name is a compile-time constant");
    TypeBasedMetadataBuilder::<Open, SendInput, Next>::new(
        name,
        class_name,
        description.to_string(),
    )
    .with_tags(vec!["system".to_string(), "discovery".to_string()])
    .with_access(ToolAccess::Read)
    .with_capability(ToolCapability::Streaming)
    .with_projection_semantics(
        "Identifiers only for discovered entities (agent or tool names and stable ids).",
        "Compact list summary for this read hop (count and query constraints).",
        "Full read payload for the hop (paged agent cards or tool records).",
    )
    .build_metadata()
}

pub fn system_discover_agents_metadata() -> ToolFunctionMetadata {
    build_discover_metadata::<
        DiscoverAgentsOpenInput,
        DiscoverAgentsSendInput,
        DiscoverAgentsNextOutput,
    >(
        "system/discover_agents",
        "Browse available agents. You can optionally filter by query, requiredCapabilities, or matching event subscriptions. Omit filters to list all agents.",
    )
}

pub fn system_discover_tools_metadata() -> ToolFunctionMetadata {
    build_discover_metadata::<DiscoverToolsOpenInput, DiscoverToolsSendInput, DiscoverToolsNextOutput>(
        "system/discover_tools",
        "Searches registered tools by lexical rank. Open session, then send query/limit; read() returns results. Send can be called multiple times.",
    )
}

pub fn system_introspection_metadata() -> ToolFunctionMetadata {
    let (name, class_name) =
        parse_tool_name_and_class("system/introspection").expect("static tool name");
    TypeBasedMetadataBuilder::<
        ProvenanceQueryOpenInput,
        ProvenanceQuerySendInput,
        ProvenanceQueryNextOutput,
    >::new(
        name,
        class_name,
        "Queries provenance rows for the current context with compact token-aware output, or pages this agent's own context history with resource `context_history`. Open session, send filters/grouping or a history cursor, then read() returns one result page.".to_string(),
    )
    .with_tags(vec!["system".to_string(), "discovery".to_string()])
    .with_access(ToolAccess::Read)
    .with_capability(ToolCapability::Streaming)
    .with_projection_semantics(
        "Only addressing graph: current traversal ref plus reachable refs, without payload bodies.",
        "Compact aggregate over the selected ref: counts/totals and source kinds, without full payload bodies.",
        "Full selected archive payload for the requested ref, including typed payload records.",
    )
    .build_metadata()
}

pub fn system_extrospection_metadata() -> ToolFunctionMetadata {
    let (name, class_name) =
        parse_tool_name_and_class("system/extrospection").expect("static tool name");
    TypeBasedMetadataBuilder::<
        ProvenanceQueryOpenInput,
        ProvenanceQuerySendInput,
        ProvenanceQueryNextOutput,
    >::new(
        name,
        class_name,
        "Queries provenance rows across contexts and agents with compact token-aware output, or pages one agent's context history with resource `context_history`. Open session, send filters/grouping or a history cursor, then read() returns one result page.".to_string(),
    )
    .with_tags(vec!["system".to_string(), "discovery".to_string()])
    .with_access(ToolAccess::Read)
    .with_capability(ToolCapability::Streaming)
    .with_projection_semantics(
        "Only addressing graph: current traversal ref plus reachable refs, without payload bodies.",
        "Compact aggregate over the selected ref: counts/totals and source kinds, without full payload bodies.",
        "Full selected archive payload for the requested ref, including typed payload records.",
    )
    .build_metadata()
}

register_tool!(system_discover_agents_metadata, system_tool_build_unused);
register_tool!(system_discover_tools_metadata, system_tool_build_unused);
register_tool!(system_introspection_metadata, system_tool_build_unused);
register_tool!(system_extrospection_metadata, system_tool_build_unused);
register_tool!(system_callback_metadata, system_tool_build_unused);
register_tool!(system_emit_event_metadata, system_tool_build_unused);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_tools_declare_access() {
        assert_eq!(
            system_internal_a2a_metadata().access,
            Some(ToolAccess::Write),
        );
        assert_eq!(system_callback_metadata().access, Some(ToolAccess::Write));
        assert_eq!(
            system_discover_agents_metadata().access,
            Some(ToolAccess::Read),
        );
        assert_eq!(
            system_discover_tools_metadata().access,
            Some(ToolAccess::Read),
        );
        assert_eq!(
            system_introspection_metadata().access,
            Some(ToolAccess::Read),
        );
        assert_eq!(
            system_extrospection_metadata().access,
            Some(ToolAccess::Read),
        );
    }
}
