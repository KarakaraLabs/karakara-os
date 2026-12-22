// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Pre-execution LLM interception
//!
//! BAML builds the provider request without sending it; interceptors see that request and decide
//! whether the call may go out.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex as StdMutex, OnceLock},
};

use baml_rt_core::{
    BamlFunctionId, BamlRtError, Result,
    bus::{EffectEmitter, LlmEffectMetadata, ToolNameResolution},
    context,
};
use baml_rt_interceptor::{InterceptorDecision, InterceptorRegistry, LLMCallContext};
use baml_rt_llm_config::LlmClientSpec;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::{baml::FunctionToolManifest, baml_engine::RequestPreview};

// Helper function for ergonomic metadata construction
fn llm_effect_metadata_from_context(
    ctx: &LLMCallContext,
    resolved_tool_name: ToolNameResolution,
) -> LlmEffectMetadata {
    LlmEffectMetadata {
        client: ctx.client.clone(),
        model: ctx.model.clone(),
        function_name: ctx.function_id.full_name(),
        prompt: ctx.prompt.clone(),
        metadata: ctx.metadata.clone(),
        tool_name: resolved_tool_name,
    }
}

fn is_unknown_placeholder(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown")
}

/// Provider of a client declared in BAML, whose name BAML does not expose. Several providers
/// share the OpenAI body shape, so the ones with a fixed host are told apart by URL.
fn infer_provider(request: &RequestPreview) -> Option<String> {
    for (host, provider) in [
        ("//openrouter.ai/", "openrouter"),
        ("//bedrock-runtime.", "aws-bedrock"),
    ] {
        if request.url.contains(host) {
            return Some(provider.to_string());
        }
    }
    infer_provider_from_prompt_shape(&request.body)
}

fn infer_provider_from_prompt_shape(prompt: &Value) -> Option<String> {
    let Value::Object(map) = prompt else {
        return None;
    };
    if map.contains_key("anthropic_version") {
        return Some("anthropic".to_string());
    }
    if map.contains_key("contents") {
        return Some("google".to_string());
    }
    if map.contains_key("messages") || map.contains_key("input") {
        return Some("openai".to_string());
    }
    None
}

/// Model named in the request URL, for providers that keep it out of the body:
/// `.../models/<model>:generateContent` (Google) and `.../model/<model>/converse` (Bedrock).
fn model_from_url(url: &str) -> Option<String> {
    let (_, rest) = url
        .split_once("/models/")
        .or_else(|| url.split_once("/model/"))?;
    let model = rest.split([':', '/', '?']).next()?;
    (!is_unknown_placeholder(model)).then(|| model.to_string())
}

fn prompt_payload_bytes(prompt_payload: &Value) -> usize {
    serde_json::to_vec(prompt_payload).map_or(0, |v| v.len())
}

static PREVIOUS_PROMPT_PAYLOADS: OnceLock<StdMutex<HashMap<String, Vec<u8>>>> = OnceLock::new();

fn shared_prefix_len_bytes(a: &[u8], b: &[u8]) -> usize {
    let max = a.len().min(b.len());
    let mut i = 0usize;
    while i < max && a[i] == b[i] {
        i += 1;
    }
    i
}

fn compute_and_store_prefix_cacheability(
    key: String,
    current_payload: Vec<u8>,
) -> (usize, usize, f64) {
    let store = PREVIOUS_PROMPT_PAYLOADS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = store.lock().expect("previous prompt payload lock poisoned");
    let previous = guard.get(&key).cloned();
    let current_bytes = current_payload.len();
    let shared_prefix_bytes = previous.as_ref().map_or(0usize, |prev| {
        shared_prefix_len_bytes(prev, &current_payload)
    });
    guard.insert(key, current_payload);
    let cacheable_pct = if current_bytes == 0 {
        0.0
    } else {
        (shared_prefix_bytes as f64 / current_bytes as f64) * 100.0
    };
    (
        shared_prefix_bytes,
        previous.map_or(0usize, |prev| prev.len()),
        cacheable_pct,
    )
}

fn prompt_message_count(prompt_payload: &Value) -> usize {
    match prompt_payload {
        Value::Object(map) => {
            if let Some(Value::Array(messages)) = map.get("messages") {
                return messages.len();
            }
            if let Some(Value::Array(contents)) = map.get("contents") {
                return contents.len();
            }
            0
        }
        _ => 0,
    }
}

/// What the host knows about a call before it is sent.
pub(crate) struct PendingLlmCall<'a> {
    pub(crate) request: &'a RequestPreview,
    pub(crate) scope: &'a context::RuntimeScope,
    pub(crate) function_name: &'a str,
    /// The host-configured client, or `None` when the function's own client is used.
    pub(crate) client: Option<&'a LlmClientSpec>,
    pub(crate) secret_keys_accessed: &'a [String],
    pub(crate) planning_step: Option<(&'a str, &'a str)>,
    pub(crate) agent_package: Option<&'a str>,
}

/// Describe a pending call for interceptors and provenance.
fn llm_call_context(call: &PendingLlmCall<'_>) -> Result<LLMCallContext> {
    let PendingLlmCall {
        request,
        scope,
        function_name,
        ..
    } = *call;
    let prompt_payload = request.body.clone();
    let client = call
        .client
        .map(|client| client.name.clone())
        .or_else(|| infer_provider(request))
        .ok_or_else(|| {
            BamlRtError::InvalidArgument(
                "LLM call missing canonical BAML provider type (client)".to_string(),
            )
        })?;
    let model = prompt_payload
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !is_unknown_placeholder(model))
        .map(ToString::to_string)
        .or_else(|| model_from_url(&request.url))
        .ok_or_else(|| BamlRtError::InvalidArgument("LLM call missing model".to_string()))?;

    let payload_bytes = prompt_payload_bytes(&prompt_payload);
    let message_count = prompt_message_count(&prompt_payload);
    let mut metadata_map = serde_json::Map::new();
    metadata_map.insert("url".to_string(), Value::String(request.url.clone()));
    metadata_map.insert("method".to_string(), Value::String(request.method.clone()));
    metadata_map.insert(
        "message_id".to_string(),
        Value::String(scope.message_id().as_str().to_string()),
    );
    metadata_map.insert(
        "agent_id".to_string(),
        Value::String(scope.agent_id().as_str().to_string()),
    );
    metadata_map.insert("client".to_string(), Value::String(client.clone()));
    metadata_map.insert("model".to_string(), Value::String(model.clone()));
    if let Some(client) = call.client {
        metadata_map.insert(
            "client_alias".to_string(),
            Value::String(client.name.clone()),
        );
        if let Some(model) = client.arguments.get("model") {
            metadata_map.insert("model_alias".to_string(), model.clone());
        }
    }
    metadata_map.insert(
        "prompt_payload_bytes".to_string(),
        Value::from(payload_bytes as u64),
    );
    metadata_map.insert(
        "prompt_message_count".to_string(),
        Value::from(message_count as u64),
    );
    if let Some(task_id) = scope.task_id_opt() {
        metadata_map.insert(
            "task_id".to_string(),
            Value::String(task_id.as_str().to_string()),
        );
    }
    if let Some((plan_id, step_id)) = call.planning_step {
        metadata_map.insert("plan_id".to_string(), Value::String(plan_id.to_string()));
        metadata_map.insert("step_id".to_string(), Value::String(step_id.to_string()));
    }
    if let Some(pkg) = call.agent_package {
        metadata_map.insert("agent_package".to_string(), Value::String(pkg.to_string()));
    }

    Ok(LLMCallContext {
        client,
        model,
        function_id: BamlFunctionId::parse(function_name),
        runtime_scope: scope.clone(),
        prompt: prompt_payload,
        metadata: Value::Object(metadata_map),
    })
}

/// Record the start of an LLM call and ask the interceptors whether it may be sent.
///
/// The effect token is stored in `collector`, which completes it whatever the decision.
pub(crate) async fn intercept_llm_call_pre_execution(
    call: PendingLlmCall<'_>,
    interceptor_registry: &Arc<Mutex<InterceptorRegistry>>,
    effect_emitter: Option<&Arc<dyn EffectEmitter>>,
    collector: &crate::baml_collector::BamlLLMCollector,
    function_tool_manifest: &FunctionToolManifest,
) -> Result<InterceptorDecision> {
    let context = llm_call_context(&call)?;
    let function_name = call.function_name;

    // Resolve tool name from the manifest (set at schema load time, no heuristics).
    let tool_name_resolution = match function_tool_manifest.tool_name_for_function(function_name) {
        Some(name) => ToolNameResolution::FromManifest(name.to_string()),
        None => ToolNameResolution::NotApplicable,
    };

    // Start effect and get token (type-safe start/complete pairing)
    let mut effect_metadata = llm_effect_metadata_from_context(&context, tool_name_resolution);
    if !call.secret_keys_accessed.is_empty()
        && let Value::Object(metadata) = &mut effect_metadata.metadata
    {
        metadata.insert(
            "secret_keys_accessed".to_string(),
            Value::from(call.secret_keys_accessed.to_vec()),
        );
    }
    let context_id = context.runtime_scope.context_id().clone();

    if let Some(emitter) = effect_emitter {
        tracing::trace!(context_id = %context_id, "LlmStarted emitting (effect_emitter set)");
        match emitter.start_llm(context_id.clone(), effect_metadata).await {
            Ok(token) => {
                collector.store_effect_token(context_id, token).await;
            }
            Err(e) => {
                tracing::warn!(error = ?e, "Failed to start LLM effect");
            }
        }
    } else {
        tracing::trace!(context_id = %context_id, "effect_emitter is None, skipping LlmStarted");
    }
    let prompt_payload_bytes_vec = serde_json::to_vec(&context.prompt).unwrap_or_default();
    let prompt_payload_bytes = prompt_payload_bytes_vec.len();
    let prompt_message_count = prompt_message_count(&context.prompt);
    let (shared_prefix_bytes, previous_payload_bytes, cacheable_prefix_pct) =
        compute_and_store_prefix_cacheability(
            format!(
                "{}::{function_name}",
                context.runtime_scope.context_id().as_str()
            ),
            prompt_payload_bytes_vec,
        );

    tracing::debug!(
        client = context.client,
        model = context.model,
        function = function_name,
        prompt_payload_bytes,
        prompt_message_count,
        "LLM pre-execution telemetry"
    );
    tracing::debug!(
        function = function_name,
        context_id = %context.runtime_scope.context_id(),
        previous_payload_bytes,
        prompt_payload_bytes,
        shared_prefix_bytes,
        cacheable_prefix_pct = cacheable_prefix_pct,
        "LLM pre-execution prompt shared-prefix cacheability"
    );

    // Run interceptors
    let registry = interceptor_registry.lock().await;
    let decision = registry.intercept_llm_call(&context).await?;
    drop(registry);

    // Return the decision
    Ok(decision)
}
