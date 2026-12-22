// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Tool-session streaming outputs: label each chunk with its tool and emit `ToolStreamChunk`
//! for provenance.

use std::sync::Arc;

use baml_rt_core::{bus::EffectEvent, ids::ContextId};
use serde_json::{Map, Value};

/// Key added to tool stream chunks so clients can show which tool produced the events.
pub const TOOL_CHUNK_TOOL_NAME_KEY: &str = "toolName";

/// Decorates a tool stream chunk with the tool name if not already present.
/// - If `value` is an object and has no `toolName` key: insert `toolName`.
/// - If `value` is an object and already has `toolName`: return as-is.
/// - If `value` is not an object: wrap as `{ toolName, chunk: value }`.
pub(crate) fn decorate_tool_chunk(tool_name: &str, value: &Value) -> Value {
    if let Some(obj) = value.as_object() {
        if obj.contains_key(TOOL_CHUNK_TOOL_NAME_KEY) {
            return value.clone();
        }
        let mut out = obj.clone();
        out.insert(
            TOOL_CHUNK_TOOL_NAME_KEY.to_string(),
            Value::String(tool_name.to_string()),
        );
        return Value::Object(out);
    }
    let mut wrap = Map::new();
    wrap.insert(
        TOOL_CHUNK_TOOL_NAME_KEY.to_string(),
        Value::String(tool_name.to_string()),
    );
    wrap.insert("chunk".to_string(), value.clone());
    Value::Object(wrap)
}

/// Emit one streaming chunk: decorate it and emit it on the effect bus.
pub(crate) async fn emit_stream_chunk_static(
    effect_emitter: Option<&Arc<dyn baml_rt_core::bus::EffectEmitter>>,
    context_id: &ContextId,
    output: &Value,
    streaming_outputs: &mut Vec<Value>,
) {
    let tool_name = output
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let decorated = decorate_tool_chunk(tool_name, output);
    if let Some(emitter) = effect_emitter
        && let Err(e) = emitter
            .emit(EffectEvent::ToolStreamChunk {
                context_id: context_id.clone(),
                chunk: decorated,
            })
            .await
    {
        tracing::warn!(
            context_id = %context_id,
            error = ?e,
            "tool stream chunk emit failed; chunk lost from provenance"
        );
    }
    streaming_outputs.push(output.clone());
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn decorate_tool_chunk_inserts_tool_name_when_object_has_none() {
        let value = json!({ "events": [], "completion": null });
        let out = decorate_tool_chunk("test/streaming_tool", &value);
        assert_eq!(
            out.get(TOOL_CHUNK_TOOL_NAME_KEY).and_then(Value::as_str),
            Some("test/streaming_tool")
        );
        assert_eq!(out.get("events"), value.get("events"));
    }

    #[test]
    fn decorate_tool_chunk_preserves_existing_tool_name() {
        let value = json!({ "toolName": "already/set", "events": [] });
        let out = decorate_tool_chunk("other/tool", &value);
        assert_eq!(
            out.get(TOOL_CHUNK_TOOL_NAME_KEY).and_then(Value::as_str),
            Some("already/set")
        );
    }

    #[test]
    fn decorate_tool_chunk_wraps_non_object_with_tool_name() {
        let value = json!("raw string");
        let out = decorate_tool_chunk("test/wrapper", &value);
        assert_eq!(
            out.get(TOOL_CHUNK_TOOL_NAME_KEY).and_then(Value::as_str),
            Some("test/wrapper")
        );
        assert_eq!(out.get("chunk"), Some(&value));
    }
}
