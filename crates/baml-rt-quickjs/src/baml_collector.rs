// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Completes the LLM effect of one BAML invocation and notifies interceptors.
//!
//! BAML reports each provider request it made as a [`ModelCall`](crate::baml_engine::ModelCall).
//! The collector turns those into token usage for the effect and into
//! `on_llm_call_complete` notifications.

use std::{sync::Arc, time::Instant};

use baml_rt_core::{
    BamlFunctionId, Outcome,
    bus::{EffectEmitter, EffectStartToken, LlmKind, LlmUsage},
    context,
    ids::ContextId,
};
use baml_rt_interceptor::{InterceptorRegistry, LLMCallContext};
use baml_rt_tools::flatten_chat_completion_request_for_display;
use serde_json::json;
use tokio::sync::Mutex;

use crate::baml_engine::{ModelCall, ModelCallLog};

/// Tracks the provider requests and the pending LLM effect of one BAML invocation.
pub struct BamlLLMCollector {
    model_calls: Arc<ModelCallLog>,
    interceptor_registry: Arc<Mutex<InterceptorRegistry>>,
    function_id: BamlFunctionId,
    effect_emitter: Option<Arc<dyn EffectEmitter>>,
    /// Pending effect tokens to complete after function execution.
    effect_tokens: Arc<Mutex<Vec<EffectStartToken<LlmKind>>>>,
}

/// Handle to complete the LLM effect after tool/plan execution (e.g. so plan extraction failure emits PromptRejected).
///
/// Also notifies registered interceptors through `on_llm_call_complete`. `execute_function`
/// leaves that to this handle: by the time the manager calls `complete()` the outcome is known.
pub struct LLMCompletionHandle {
    collector: Arc<BamlLLMCollector>,
    start: Instant,
    scope: context::RuntimeScope,
    llm_result_payload: serde_json::Value,
}

impl LLMCompletionHandle {
    /// Complete the LLM effect with the given outcome. Call once after execute_tool_from_baml_result_or_value.
    /// When outcome is Failure, pass rejection_reason (e.g. plan extraction error) to emit PromptRejected in provenance.
    pub async fn complete(self, outcome: Outcome, rejection_reason: Option<String>) {
        tracing::debug!("LLM completion: begin");
        let notify_started = Instant::now();
        self.collector.notify_interceptors(&self.scope).await;
        let notify_ms = notify_started.elapsed().as_millis() as u64;
        let elapsed_ms = self.start.elapsed().as_millis() as u64;
        let effects_started = Instant::now();
        self.collector
            .complete_pending_effects(
                outcome,
                elapsed_ms,
                rejection_reason,
                Some(self.llm_result_payload),
            )
            .await;
        tracing::debug!(
            notify_ms,
            effects_ms = effects_started.elapsed().as_millis() as u64,
            "LLM completion: end"
        );
    }
}

impl Drop for BamlLLMCollector {
    fn drop(&mut self) {
        let Some(emitter) = self.effect_emitter.clone() else {
            return;
        };
        let mut guard = match self.effect_tokens.try_lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        if guard.is_empty() {
            return;
        }
        let leaked_tokens = std::mem::take(&mut *guard);
        drop(guard);
        tracing::warn!(
            leaked = leaked_tokens.len(),
            function = %self.function_id.full_name(),
            "BamlLLMCollector dropped with pending LLM effect tokens; completing as cancellation"
        );
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    for token in leaked_tokens {
                        if let Err(e) = token
                            .complete(
                                emitter.as_ref(),
                                None,
                                Some(json!({ "error": "invocation_cancelled" })),
                                0,
                                Outcome::Failure,
                                Some("invocation_cancelled".to_string()),
                            )
                            .await
                        {
                            tracing::warn!(error = ?e, "Failed to complete leaked cancelled LLM effect");
                        }
                    }
                });
            }
            Err(_) => {
                tracing::error!(
                    leaked = leaked_tokens.len(),
                    "No Tokio runtime while dropping collector with pending tokens; cannot emit cancellation completions"
                );
            }
        }
    }
}

impl BamlLLMCollector {
    /// Create a new BAML LLM collector
    pub fn new(
        interceptor_registry: Arc<Mutex<InterceptorRegistry>>,
        function_id: BamlFunctionId,
    ) -> Self {
        Self {
            model_calls: Arc::new(ModelCallLog::default()),
            interceptor_registry,
            function_id,
            effect_emitter: None,
            effect_tokens: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Set the effect emitter (for effects-first liveness)
    pub fn set_effect_emitter(&mut self, emitter: Arc<dyn EffectEmitter>) {
        self.effect_emitter = Some(emitter);
    }

    /// Store an effect token for later completion (type-safe start/complete pairing).
    ///
    /// This allows the token to be passed from pre-execution interception to
    /// post-execution completion.
    pub async fn store_effect_token(
        &self,
        _context_id: ContextId,
        token: EffectStartToken<LlmKind>,
    ) {
        let mut tokens = self.effect_tokens.lock().await;
        tokens.push(token);
    }

    /// Complete all pending LLM effects using our token(s), clock, and outcome.
    /// Call this after the BAML call returns (success or failure).
    /// When outcome is Failure, pass `rejection_reason` (e.g. plan extraction error) to emit PromptRejected.
    pub async fn complete_pending_effects(
        &self,
        outcome: Outcome,
        duration_ms: u64,
        rejection_reason: Option<String>,
        llm_result_payload: Option<serde_json::Value>,
    ) {
        let emitter = match self.effect_emitter.as_ref() {
            Some(e) => e.clone(),
            None => return,
        };
        let usage = total_usage(&self.model_calls.calls());
        let tokens: Vec<EffectStartToken<LlmKind>> = {
            let mut guard = self.effect_tokens.lock().await;
            std::mem::take(&mut *guard)
        };
        for token in tokens {
            if let Err(e) = token
                .complete(
                    emitter.as_ref(),
                    usage.clone(),
                    llm_result_payload.clone(),
                    duration_ms,
                    outcome,
                    rejection_reason.clone(),
                )
                .await
            {
                tracing::warn!(error = ?e, "Failed to complete LLM effect");
            }
        }
    }

    /// Create a completion handle so the caller can complete the LLM effect after tool/plan execution.
    /// Use when the executor returns successfully but tool/plan execution is done by the manager;
    /// the manager calls `handle.complete(Success, None)` or `handle.complete(Failure, Some(reason))`.
    pub fn completion_handle(
        collector: Arc<BamlLLMCollector>,
        start: Instant,
        scope: context::RuntimeScope,
        llm_result_payload: serde_json::Value,
    ) -> LLMCompletionHandle {
        LLMCompletionHandle {
            collector,
            start,
            scope,
            llm_result_payload,
        }
    }

    /// Where BAML reports this invocation's provider requests.
    pub(crate) fn model_calls(&self) -> &Arc<ModelCallLog> {
        &self.model_calls
    }

    /// Notify interceptors of every provider request this invocation made.
    /// Effects are completed separately, by [`Self::complete_pending_effects`].
    async fn notify_interceptors(&self, scope: &context::RuntimeScope) {
        for call in self.model_calls.calls() {
            let context = self.completed_call_context(&call, scope);
            let registry = self.interceptor_registry.lock().await;
            registry
                .notify_llm_call_complete(&context, &Ok(call.event), call.duration_ms)
                .await;
        }
    }

    fn completed_call_context(
        &self,
        call: &ModelCall,
        scope: &context::RuntimeScope,
    ) -> LLMCallContext {
        LLMCallContext {
            client: call.provider.clone(),
            model: call.model.clone().unwrap_or_default(),
            function_id: self.function_id.clone(),
            runtime_scope: scope.clone(),
            // Flatten `content: [{type:text,...}]` to `content: "…"` for readable telemetry.
            prompt: flatten_chat_completion_request_for_display(&call.request),
            metadata: json!({
                "usage": call.event.get("usage"),
                "agent_id": scope.agent_id().as_str(),
                "message_id": scope.message_id().as_str(),
                "task_id": scope.task_id_opt().map(|id| id.as_str()),
            }),
        }
    }
}

/// Tokens billed across every request of an invocation, including parse retries.
/// `None` when no request reported usage.
fn total_usage(calls: &[ModelCall]) -> Option<LlmUsage> {
    calls
        .iter()
        .filter_map(|call| call.usage.clone())
        .reduce(|total, next| match (total, next) {
            (
                LlmUsage::Known {
                    prompt_tokens: p1,
                    completion_tokens: c1,
                    total_tokens: t1,
                    cached_input_tokens: k1,
                },
                LlmUsage::Known {
                    prompt_tokens: p2,
                    completion_tokens: c2,
                    total_tokens: t2,
                    cached_input_tokens: k2,
                },
            ) => LlmUsage::Known {
                prompt_tokens: p1.saturating_add(p2),
                completion_tokens: c1.saturating_add(c2),
                total_tokens: t1.saturating_add(t2),
                cached_input_tokens: match (k1, k2) {
                    (None, None) => None,
                    (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
                },
            },
            (total, _) => total,
        })
}
