// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Stream invocation and yield buffer for A2A.
//!
//! **Invariants:** See `README.md` in this crate for the canonical stream architecture and
//! host-authoritative routing invariants.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use baml_rt_core::{BamlRtError, Result, context::InvocationScope};
use quickjs_runtime::{
    jsutils::Script, quickjsrealmadapter::QuickJsRealmAdapter, values::JsValueFacade,
};
use serde_json::Value;
use tokio::sync::mpsc::error::TryRecvError;
use tokio_util::sync::CancellationToken;

use super::{
    QuickJSBridge, StreamInvocationSession, StreamSessionId,
    scope::{ClearPolicy, InvocationCall, take_invocation},
};

/// What a single drain of the yield channel observed. Bridge exposes; collector interprets.
#[derive(Debug)]
pub struct BufferDrain {
    pub chunks: Vec<Value>,
    /// True if the sender was dropped (channel closed).
    pub channel_closed: bool,
}

impl QuickJSBridge {
    /// Current number of in-flight `__baml_invoke` / `__baml_stream` async bodies.
    /// Reserved for diagnostics and future effect-gated behaviour (e.g. optional backpressure).
    #[expect(
        dead_code,
        reason = "reserved for diagnostics; not yet used on the production path"
    )]
    pub(crate) fn in_flight_invoke_count(&self) -> u32 {
        self.in_flight_invoke_count.load(Ordering::Acquire)
    }

    /// Register the host `__baml_chat_yield_host(invocation, chunk_json)` and install the
    /// `__host_invocation` factory that agent entrypoints receive their host calls from.
    /// A chunk is routed to the stream session of the invocation that yielded it.
    /// Called once from `new_with_config`.
    pub(crate) async fn register_chat_yield_host(&mut self) -> Result<()> {
        let tx_by_session = self.a2a_yield_tx_by_session.clone();
        let invocation_context_registry = self.invocation_context_registry.clone();
        self.runtime
            .set_function(
                &[],
                "__baml_chat_yield_host",
                move |_realm: &QuickJsRealmAdapter,
                      args: Vec<JsValueFacade>|
                      -> std::result::Result<
                    JsValueFacade,
                    quickjs_runtime::jsutils::JsError,
                > {
                    // A yield after the invocation ended has nowhere to go: drop it instead
                    // of failing the handler.
                    let InvocationCall { frame, args, .. } =
                        match take_invocation(&invocation_context_registry, args) {
                            Ok(call) => call,
                            Err(e) => {
                                tracing::error!(
                                    error = %e,
                                    "yield host: invocation is not active (chunk may be lost)"
                                );
                                return Ok(JsValueFacade::Undefined);
                            }
                        };
                    if args.is_empty() || !args[0].is_string() {
                        return Err(quickjs_runtime::jsutils::JsError::new_str(
                            "Expected (invocation, chunk JSON string)",
                        ));
                    }
                    let chunk_json = args[0].get_str().to_string();
                    let value: Value = serde_json::from_str(&chunk_json).map_err(|e| {
                        quickjs_runtime::jsutils::JsError::new_str(&format!("Invalid yield JSON: {}", e))
                    })?;

                    let context_session_id = frame.stream_session;
                    let scope = &frame.scope;

                    let terminal_state = value
                        .get("task")
                        .and_then(|task| task.get("status"))
                        .and_then(|status| status.get("state"))
                        .and_then(Value::as_str)
                        .or_else(|| {
                            value
                                .get("statusUpdate")
                                .and_then(|update| update.get("status"))
                                .and_then(|status| status.get("state"))
                                .and_then(Value::as_str)
                        });
                    if matches!(
                        terminal_state,
                        Some(
                            "TASK_STATE_COMPLETED"
                                | "TASK_STATE_FAILED"
                                | "TASK_STATE_CANCELED"
                                | "TASK_STATE_REJECTED"
                        )
                    ) {
                        tracing::debug!(
                            session_id = ?context_session_id,
                            context_id = %scope.context_id(),
                            task_id = ?scope.task_id_opt(),
                            target_state = terminal_state,
                            has_message = value.get("message").is_some()
                                || value
                                    .get("task")
                                    .and_then(|task| task.get("status"))
                                    .and_then(|status| status.get("message"))
                                    .is_some(),
                            "chat yield host received terminal task frame"
                        );
                    }

                    tracing::trace!(chunk_json = %chunk_json, "yield raw");

                    if let Some(sid) = context_session_id {
                        if std::env::var("BAML_STREAM_DEBUG").is_ok() {
                            eprintln!("stream_yield_route: routed session={sid}");
                        }
                        if let Some(tx) = tx_by_session.get(&sid) {
                            if tx.send(value).is_err() {
                                tracing::debug!(
                                    %sid,
                                    "Yield channel receiver dropped; stream consumer likely closed"
                                );
                            }
                        } else {
                            tracing::error!(
                                %sid,
                                "yield host: session not found in active route map (chunk may be lost)"
                            );
                        }
                    } else {
                        if std::env::var("BAML_STREAM_DEBUG").is_ok() {
                            eprintln!(
                                "stream_yield_route: invocation has no stream session; scope={scope:?}; chunk={chunk_json}"
                            );
                        }
                        tracing::error!(
                            chunk_json = %chunk_json,
                            "yield host: invocation has no stream session (chunk may be lost)"
                        );
                    }
                    Ok(JsValueFacade::Undefined)
                },
            )
            .map_err(|e| BamlRtError::QuickJsWithSource {
                context: "Failed to register __baml_chat_yield_host".to_string(),
                source: Box::new(e),
            })?;

        let handler_invocation_context_registry = self.invocation_context_registry.clone();
        self.runtime
            .set_function(
                &[],
                "__baml_chat_handler_result_host",
                move |_realm: &QuickJsRealmAdapter,
                      args: Vec<JsValueFacade>|
                      -> std::result::Result<
                    JsValueFacade,
                    quickjs_runtime::jsutils::JsError,
                > {
                    let InvocationCall { frame, args, .. } =
                        match take_invocation(&handler_invocation_context_registry, args) {
                            Ok(call) => call,
                            Err(e) => {
                                // The stream was finalized before its handler returned.
                                tracing::debug!(
                                    error = %e,
                                    "chat handler result: invocation is not active"
                                );
                                return Ok(JsValueFacade::Undefined);
                            }
                        };
                    let handler_result = args
                        .first()
                        .filter(|value| value.is_string())
                        .map(|value| value.get_str().to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    let scope = &frame.scope;
                    let session_id = frame.stream_session;
                    let target_state = match handler_result.as_str() {
                        "message" => "TASK_STATE_COMPLETED",
                        "error" | "invalid" => "TASK_STATE_FAILED",
                        _ => "unknown",
                    };
                    tracing::debug!(
                        session_id = ?session_id,
                        context_id = %scope.context_id(),
                        task_id = ?scope.task_id_opt(),
                        handler_result = %handler_result,
                        target_state,
                        "chat handler return translated to terminal task frame"
                    );
                    Ok(JsValueFacade::Undefined)
                },
            )
            .map_err(|e| BamlRtError::QuickJsWithSource {
                context: "Failed to register __baml_chat_handler_result_host".to_string(),
                source: Box::new(e),
            })?;

        let install_code = Script::new(
            "install_host_invocation.js",
            super::wrappers::HOST_INVOCATION_FACTORY_JS,
        );
        self.runtime.eval(None, install_code).await.map_err(|e| {
            BamlRtError::QuickJsWithSource {
                context: "Failed to install __host_invocation factory".to_string(),
                source: Box::new(e),
            }
        })?;
        Ok(())
    }

    /// Set up for stream requests. With per-session yield channels this is a no-op;
    /// each stream creates its own channel in the session. Used by [`crate::a2a_stream::begin_a2a_yield_session`].
    pub async fn setup_a2a_yield_buffer(&mut self) -> Result<()> {
        Ok(())
    }

    /// Drain the yield buffer for one stream. Call in a loop from the collector.
    ///
    /// **INVARIANT (stream progress):** Before every drain we run pending JS jobs once so
    /// async stream continuations can produce chunks (align with main).
    ///
    /// Uses `spawn_blocking` for the `exe_rt_task_in_event_loop` call so the OS thread
    /// is not blocked — other `spawn_local` tasks (concurrent stream contexts) can
    /// make progress while the QuickJS worker processes pending jobs.
    pub async fn drain_yield_buffer(
        &mut self,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<Value>,
    ) -> Result<BufferDrain> {
        let rt = Arc::clone(&self.runtime);
        tokio::task::spawn_blocking(move || {
            rt.exe_rt_task_in_event_loop(|r| r.run_pending_jobs_if_any());
        })
        .await
        .map_err(|e| BamlRtError::QuickJs(format!("drain_yield_buffer spawn_blocking: {e}")))?;

        let mut chunks = Vec::new();
        let mut channel_closed = false;
        loop {
            match rx.try_recv() {
                Ok(value) => chunks.push(value),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    channel_closed = true;
                    break;
                }
            }
        }

        Ok(BufferDrain {
            chunks,
            channel_closed,
        })
    }

    /// Advance QuickJS pending work without draining the yield receiver.
    ///
    /// Keep this separated from [`drain_yield_buffer`] to allow callers to control lock scope.
    /// Reserved for future use when a caller needs to advance without draining.
    #[expect(
        dead_code,
        reason = "reserved for callers that advance without draining"
    )]
    #[inline]
    pub(crate) fn advance_pending_jobs(&self) {
        self.runtime.exe_rt_task_in_event_loop(|rt| {
            rt.run_pending_jobs_if_any();
        });
    }

    /// Finalize a stream invocation after chunk collection completes.
    ///
    /// **Lifecycle:** Close session, teardown tool sessions for this task scope (or context),
    /// exit its invocation, remove session (drops permit) and its yield sender.
    ///
    /// **Task-scoped teardown:** When the session's scope is `TaskScope`, only tool sessions
    /// belonging to this specific task branch are closed. Sibling branches sharing the same
    /// `context_id` are left untouched. For `MessageScope`, all sessions for the context are
    /// closed (legacy behavior).
    pub(crate) async fn finalize_a2a_stream_invocation(&mut self, session_id: StreamSessionId) {
        let finalize_started = std::time::Instant::now();
        let agent_package = self.baml_manager().read().await.agent_package();
        let agent_package = agent_package.as_deref().unwrap_or("unknown").to_string();

        // --- 1. Resolve runtime scope for teardown (read-only; don't close session yet) ---
        let phase_started = std::time::Instant::now();
        let invocation_context_id = self
            .stream_sessions
            .get(&session_id)
            .and_then(|s| s.context_id.clone());

        // Extract the full scope from the registry so we have both context_id and task_id.
        let runtime_scope = invocation_context_id.as_ref().and_then(|id| {
            self.invocation_context_registry
                .lock()
                .ok()
                .and_then(|reg| reg.get_scope(id))
        });
        let turn = runtime_scope
            .as_ref()
            .map(|scope| baml_rt_observability::turn::current_turn(scope.context_id()))
            .unwrap_or(0);
        baml_rt_observability::metrics::record_stream_finalize_phase(
            agent_package.as_str(),
            turn,
            "resolve_scope",
            phase_started.elapsed(),
        );

        // --- 2. Drain event-loop pending jobs so any __baml_invoke (and other) continuations
        // run while the context and session are still valid. Context is non-nullable; we must
        // not close or exit until the runtime has processed queued work for this stream.
        // Run on current thread; runtime is not necessarily Arc in all builds.
        let phase_started = std::time::Instant::now();
        self.runtime
            .exe_rt_task_in_event_loop(|r| r.run_pending_jobs_if_any());
        baml_rt_observability::metrics::record_stream_finalize_phase(
            agent_package.as_str(),
            turn,
            "drain_pending_jobs",
            phase_started.elapsed(),
        );

        // --- 3. Close + cancel session (only after drain so natives see valid session) ---
        let phase_started = std::time::Instant::now();
        if let Some(session) = self.stream_sessions.get(&session_id) {
            session.closed.store(true, Ordering::Release);
            session.cancel.cancel();
        }
        baml_rt_observability::metrics::record_stream_finalize_phase(
            agent_package.as_str(),
            turn,
            "close_cancel_session",
            phase_started.elapsed(),
        );

        // --- 4. Close tool sessions for this task scope (or full context for message-scope) ---
        let phase_started = std::time::Instant::now();
        if let Some(ref scope) = runtime_scope {
            let cid = scope.context_id();
            let task_id = scope.task_id_opt();
            let mgr = self.baml_manager.read().await;
            if let Err(e) = mgr.close_sessions_for_scope(cid, task_id).await {
                tracing::error!(
                    error = %e,
                    %session_id,
                    context_id = %cid,
                    task_id = ?task_id,
                    "finalize_a2a_stream_invocation: close_sessions_for_scope failed, continuing teardown"
                );
            }
        }
        baml_rt_observability::metrics::record_stream_finalize_phase(
            agent_package.as_str(),
            turn,
            "close_tool_sessions",
            phase_started.elapsed(),
        );

        // --- 5. Exit this session's invocation (before removing session) ---
        let phase_started = std::time::Instant::now();
        if let Some(ref id) = invocation_context_id
            && let Ok(mut reg) = self.invocation_context_registry.lock()
        {
            reg.exit(id);
        }
        baml_rt_observability::metrics::record_stream_finalize_phase(
            agent_package.as_str(),
            turn,
            "exit_context",
            phase_started.elapsed(),
        );

        // --- 6. Remove session (drops permit) and yield sender ---
        let phase_started = std::time::Instant::now();
        self.stream_sessions.remove(&session_id);
        self.a2a_yield_tx_by_session.remove(&session_id);
        baml_rt_observability::metrics::record_stream_finalize_phase(
            agent_package.as_str(),
            turn,
            "remove_session",
            phase_started.elapsed(),
        );
        baml_rt_observability::metrics::record_stream_finalize_phase(
            agent_package.as_str(),
            turn,
            "total",
            finalize_started.elapsed(),
        );
        tracing::debug!(%session_id, "finalize_a2a_stream_invocation: session closed and removed");

        // Do NOT restore or remove global JS helpers (__baml_invoke, __baml_stream, etc.).
        // Multiple agents share the same QuickJS engine; globals are process-wide and must
        // not be touched when one stream finalizes.
    }

    /// Invoke a JavaScript function for streaming (yield-based) requests.
    ///
    /// **Scope / conversation routing:** Caller must pass the invocation scope for this request
    /// (one scope per A2A conversation). The entire JS run executes inside that scope so yielded
    /// chunks are attributed to the correct conversation. Multiple parallel conversations each
    /// use their own scope when the host invokes this (per request).
    ///
    /// **INVARIANT L6 (Stream Promise Non-Termination):**
    /// For stream requests, the promise from `onChatMessage()` is DESIGNED to never resolve.
    /// It yields chunks via `host.yield()` and only completes on agent exit or crash.
    /// This method starts the async function but does NOT wait for promise resolution.
    ///
    /// **Error safety:** If any step after permit acquisition fails, the session (and permit)
    /// are removed via `finalize_a2a_stream_invocation(session_id)` before the error is returned.
    ///
    /// **Property:**
    /// ```text
    /// ∀ stream request s:
    ///   invoke_js_function_stream(s) starts async execution AND returns (session_id, rx).
    ///   The promise from onChatMessage() never resolves (by design).
    ///   Chunks are collected via drain_yield_buffer(rx); finalize_a2a_stream_invocation(session_id) when done.
    /// ```
    pub async fn invoke_js_function_stream(
        &mut self,
        scope: &InvocationScope,
        function_name: &str,
        args: Value,
    ) -> Result<(StreamSessionId, tokio::sync::mpsc::UnboundedReceiver<Value>)> {
        let permit = self
            .stream_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| BamlRtError::QuickJs("stream semaphore closed".to_string()))?;

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Value>();

        let result = self
            .start_stream_session(scope, function_name, args, permit, tx)
            .await;
        match result {
            Ok(session_id) => Ok((session_id, rx)),
            Err(e) => {
                // Roll back: permit is still in start_stream_session's session if it was inserted
                Err(e)
            }
        }
    }

    /// Fallible body of [`invoke_js_function_stream`]: allocates the session, enters
    /// its invocation, and kicks off the stream function with the invocation object.
    ///
    /// On success the stream is running and the caller drains yielded chunks via
    /// `collect_into_channel_owned`. On error the caller must call
    /// `finalize_a2a_stream_invocation` to roll back partial state.
    async fn start_stream_session(
        &mut self,
        scope: &InvocationScope,
        function_name: &str,
        args: Value,
        permit: tokio::sync::OwnedSemaphorePermit,
        tx: tokio::sync::mpsc::UnboundedSender<Value>,
    ) -> Result<StreamSessionId> {
        let session_id =
            StreamSessionId(self.next_stream_session_id.fetch_add(1, Ordering::Relaxed));
        let correlation_id = baml_rt_core::correlation::current_correlation_id();

        let context_id = {
            let mut guard = self.invocation_context_registry.lock().map_err(|_| {
                BamlRtError::QuickJs("invocation context registry lock poisoned".to_string())
            })?;
            guard.enter(scope.as_scope().clone(), correlation_id, Some(session_id))
        };

        // No conversation context is built here: `function_name` is the JavaScript
        // entrypoint (`onChatMessage`), not the BAML function that will run. The
        // `__baml_stream` / `__baml_invoke` helpers resolve tags once the real
        // function name is known, so per-function context requirements apply.
        let session = Arc::new(StreamInvocationSession {
            id: session_id,
            scope: scope.as_scope().clone(),
            cancel: CancellationToken::new(),
            closed: AtomicBool::new(false),
            permit: Some(permit),
            context_id: Some(context_id.clone()),
        });
        self.stream_sessions.insert(session_id, session);
        self.a2a_yield_tx_by_session.insert(session_id, tx);
        tracing::debug!(
            context_id = %scope.context_id(),
            %session_id,
            function_name = function_name,
            "start_stream_session: entered invocation context with session"
        );

        let args_json = serde_json::to_string(&args).map_err(BamlRtError::Json)?;
        let invocation_literal = serde_json::to_string(&context_id.0).map_err(BamlRtError::Json)?;

        let js_code = format!(
            r#"
            (function() {{
                try {{
                    const args = {args_json};
                    const func = globalThis["{function_name}"];
                    if (func === undefined || typeof func !== 'function') {{
                        throw new Error("JS function not found: {function_name}");
                    }}
                    function wrapSession(p) {{
                        if (!p || typeof p.then !== 'function') return p;
                        return p.then(
                            function(v) {{ return wrapSession(v); }},
                            function(e) {{ throw e; }}
                        );
                    }}
                    const p = func(args, globalThis.__host_invocation({invocation_literal})).catch(function(e) {{
                        var msg = String(e);
                        if (msg.indexOf('invocation context') >= 0 ||
                            msg.indexOf('cancelled') >= 0 ||
                            msg.indexOf('not found') >= 0) {{
                        }} else {{
                            throw e;
                        }}
                    }});
                    return wrapSession(p).then(
                        function() {{ return JSON.stringify({{ success: true }}); }},
                        function(e) {{ return JSON.stringify({{ error: e.message || String(e) }}); }}
                    );
                }} catch (error) {{
                    return JSON.stringify({{ error: error.message || String(error) }});
                }}
            }})()
            "#,
            invocation_literal = invocation_literal,
            args_json = args_json,
            function_name = function_name,
        );

        // Execute; host calls resolve their scope from the invocation entered above.
        let script = Script::new("invoke_stream.js", &js_code);
        let js_result = self
            .run_eval_with_scope(scope, script, ClearPolicy::Keep)
            .await
            .map_err(|e| BamlRtError::QuickJsWithSource {
                context: format!("Failed to invoke stream function {}", function_name),
                source: Box::new(e),
            })?;

        // Check for immediate errors (synchronous errors, function not found, etc.)
        if js_result.is_string() {
            let json_str = js_result.get_str();
            if let Ok(value) = serde_json::from_str::<Value>(json_str)
                && let Some(error) = value.get("error").and_then(Value::as_str)
            {
                self.finalize_a2a_stream_invocation(session_id).await;
                return Err(BamlRtError::QuickJs(format!(
                    "JS stream function invocation error ({}): {}",
                    function_name, error
                )));
            }
        }

        self.runtime.exe_rt_task_in_event_loop(|rt| {
            rt.run_pending_jobs_if_any();
        });
        tokio::task::yield_now().await;

        Ok(session_id)
    }
}

/// Ask for gate authorization on the stream of the invocation whose tool call was held.
/// An invocation without a stream (a dispatch) has nowhere to ask: the prompt never goes to
/// another invocation's stream, even one open in the same Context.
pub(crate) fn emit_gate_input_required(
    yield_tx_by_session: &Arc<
        dashmap::DashMap<StreamSessionId, tokio::sync::mpsc::UnboundedSender<Value>>,
    >,
    stream_session: Option<StreamSessionId>,
    prompt: &str,
) {
    let Some(session_id) = stream_session else {
        tracing::debug!("gate auth: invocation has no stream for InputRequired injection");
        return;
    };
    let chunk = serde_json::json!({
        "statusUpdate": {
            "status": {
                "state": "TASK_STATE_INPUT_REQUIRED",
                "message": {
                    "role": "ROLE_AGENT",
                    "parts": [{ "text": prompt }],
                    "metadata": { "gateAuthorization": true }
                }
            }
        }
    });
    if let Some(tx) = yield_tx_by_session.get(&session_id)
        && tx.send(chunk).is_err()
    {
        tracing::debug!(%session_id, "gate auth: yield channel closed");
    }
}
