// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use baml_rt_core::{BamlRtError, Result, context, correlation};
use baml_rt_tools::ToolSessionId;
use quickjs_runtime::{
    jsutils::Script, quickjsrealmadapter::QuickJsRealmAdapter, values::JsValueFacade,
};
use serde_json::Value;

use super::{
    QuickJSBridge, empty_open_input,
    scope::{InvocationCall, take_invocation},
    stream::emit_gate_input_required,
    tool_failure_to_js, tool_step_to_value,
};
use crate::{
    js_value_converter::value_to_js_value_facade, tool_session_handle::OneShotToolOutcome,
};

/// Convert a one-shot outcome to the public `ToolOutcome` JSON shape.
fn one_shot_outcome_to_js(outcome: OneShotToolOutcome) -> Value {
    match outcome {
        OneShotToolOutcome::Done { result } => {
            serde_json::json!({ "status": "done", "result": result })
        }
        OneShotToolOutcome::Error { error } => {
            serde_json::json!({ "status": "error", "error": tool_failure_to_js(&error) })
        }
    }
}

impl QuickJSBridge {
    /// Register all tool functions with QuickJS
    pub(crate) async fn register_tool_functions(&mut self) -> Result<()> {
        tracing::debug!("Registering tool functions with QuickJS");

        self.register_one_shot_tool_helper().await?;

        // Register helper function to execute tools
        tracing::debug!("register_tool_functions: register_tool_invoke_helper start");
        self.register_tool_invoke_helper().await?;
        tracing::debug!("register_tool_functions: register_tool_invoke_helper done");

        tracing::debug!("register_tool_functions: register_tool_session_helpers start");
        self.register_tool_session_helpers().await?;
        tracing::debug!("register_tool_functions: register_tool_session_helpers done");

        tracing::debug!("Registering tool functions with QuickJS complete");
        Ok(())
    }

    /// Register `__tool_invoke(invocation, toolName, argsJson)` and
    /// `__tool_from_baml_result(invocation, bamlResultJson)`.
    pub(crate) async fn register_tool_invoke_helper(&mut self) -> Result<()> {
        let manager_clone = self.baml_manager.clone();
        let registry = self.invocation_context_registry.clone();
        let yield_tx_by_session = self.a2a_yield_tx_by_session.clone();

        self.runtime.set_function(
            &[],
            "__tool_invoke",
            move |_realm: &QuickJsRealmAdapter, args: Vec<JsValueFacade>| -> std::result::Result<JsValueFacade, quickjs_runtime::jsutils::JsError> {
                let InvocationCall { frame, args, .. } = take_invocation(&registry, args)?;
                let scope = frame.scope.clone();
                if args.len() < 2 {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Expected (tool_name, args)"));
                }

                let tool_name_js = &args[0];
                let tool_name = if tool_name_js.is_string() {
                    tool_name_js.get_str().to_string()
                } else {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Tool name must be a string"));
                };

                let args_js = &args[1];
                let args_json_str = if args_js.is_string() {
                    args_js.get_str().to_string()
                } else {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Args must be a JSON string"));
                };

                let args_json: Value = serde_json::from_str(&args_json_str)
                    .map_err(|e| quickjs_runtime::jsutils::JsError::new_str(&format!("Failed to parse JSON args: {}", e)))?;

                let tool_name_clone = tool_name.clone();
                let manager_for_promise = manager_clone.clone();
                let yield_tx_by_session = yield_tx_by_session.clone();
                let stream_session = frame.stream_session;
                let correlation_id = frame.correlation_id.clone();

                Ok(JsValueFacade::new_promise::<JsValueFacade, _, ()>(async move {
                    let run = async move {
                        let tool_scope = scope.clone();
                        context::with_scope(scope, async move {
                            let execution_handle = {
                                let manager = manager_for_promise.read().await;
                                manager.tool_execution_context()
                            };
                            let result = execution_handle
                                .execute_tool(&tool_scope, &tool_name_clone, args_json)
                                .await;
                            match result {
                                Ok(json_value) => Ok(value_to_js_value_facade(json_value)),
                                Err(BamlRtError::GateAuthorizationRequired { prompt }) => {
                                    emit_gate_input_required(
                                        &yield_tx_by_session,
                                        stream_session,
                                        &prompt,
                                    );
                                    let error_msg =
                                        format!("Tool execution error: Gate authorization required: {prompt}");
                                    tracing::warn!("karakara tier-3 gate suspended for authorization");
                                    Err(quickjs_runtime::jsutils::JsError::new_str(&error_msg))
                                }
                                Err(e) => {
                                    let error_msg = format!("Tool execution error: {}", e);
                                    tracing::error!(error = ?e, "Tool execution failed");
                                    Err(quickjs_runtime::jsutils::JsError::new_str(&error_msg))
                                }
                            }
                        })
                        .await
                    };
                    if let Some(correlation_id) = correlation_id {
                        correlation::with_correlation_id(correlation_id, run).await
                    } else {
                        run.await
                    }
                }))
            },
        ).map_err(|e| BamlRtError::QuickJsWithSource {
            context: "Failed to register tool helper function".to_string(),
            source: Box::new(e),
        })?;

        let manager_clone = self.baml_manager.clone();
        let registry = self.invocation_context_registry.clone();
        let yield_tx_by_session = self.a2a_yield_tx_by_session.clone();
        self.runtime.set_function(
            &[],
            "__tool_from_baml_result",
            move |_realm: &QuickJsRealmAdapter, args: Vec<JsValueFacade>| -> std::result::Result<JsValueFacade, quickjs_runtime::jsutils::JsError> {
                let InvocationCall { frame, args, .. } = take_invocation(&registry, args)?;
                let scope = frame.scope.clone();
                if args.is_empty() {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Expected (baml_result_json)"));
                }

                let baml_result_js = &args[0];
                let baml_result_str = if baml_result_js.is_string() {
                    baml_result_js.get_str().to_string()
                } else {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("BAML result must be a JSON string"));
                };

                let baml_result: Value = serde_json::from_str(&baml_result_str)
                    .map_err(|e| quickjs_runtime::jsutils::JsError::new_str(&format!("Failed to parse BAML result JSON: {}", e)))?;

                let manager_for_promise = manager_clone.clone();
                let yield_tx_by_session = yield_tx_by_session.clone();
                let stream_session = frame.stream_session;
                let correlation_id = frame.correlation_id.clone();

                Ok(JsValueFacade::new_promise::<JsValueFacade, _, ()>(async move {
                    let run = async move {
                        let tool_scope = scope.clone();
                        context::with_scope(scope, async move {
                            let execution_handle = {
                                let manager = manager_for_promise.read().await;
                                manager.tool_execution_context()
                            };
                            let result = execution_handle
                                .execute_tool_from_baml_result(&tool_scope, baml_result)
                                .await;
                            match result {
                                Ok(json_value) => Ok(value_to_js_value_facade(json_value)),
                                Err(BamlRtError::GateAuthorizationRequired { prompt }) => {
                                    emit_gate_input_required(
                                        &yield_tx_by_session,
                                        stream_session,
                                        &prompt,
                                    );
                                    let error_msg =
                                        format!("Tool execution error: Gate authorization required: {prompt}");
                                    tracing::warn!("karakara tier-3 gate suspended for authorization");
                                    Err(quickjs_runtime::jsutils::JsError::new_str(&error_msg))
                                }
                                Err(e) => {
                                    let error_msg = format!("Tool execution error: {}", e);
                                    tracing::error!(error = ?e, "Tool execution from BAML result failed");
                                    Err(quickjs_runtime::jsutils::JsError::new_str(&error_msg))
                                }
                            }
                        })
                        .await
                    };
                    if let Some(correlation_id) = correlation_id {
                        correlation::with_correlation_id(correlation_id, run).await
                    } else {
                        run.await
                    }
                }))
            },
        ).map_err(|e| BamlRtError::QuickJsWithSource {
            context: "Failed to register tool from BAML helper function".to_string(),
            source: Box::new(e),
        })?;

        tracing::debug!("Registered __tool_invoke and __tool_from_baml_result");
        Ok(())
    }

    /// Register the host one-shot tool native used by the `invokeTool` bridge.
    ///
    /// `__tool_invoke_one_shot(tool_name, input_json)` resolves the active host
    /// scope, drives the existing Open/Send/Read/Finish FSM, and returns the
    /// typed `{ status: "done", result } | { status: "error", error }` envelope.
    /// Its rejected-promise path is reserved for bridge defects (malformed
    /// args, missing scope, or an internal error).
    pub(crate) async fn register_one_shot_tool_helper(&mut self) -> Result<()> {
        let manager_clone = self.baml_manager.clone();
        let registry = self.invocation_context_registry.clone();

        self.runtime
            .set_function(
                &[],
                "__tool_invoke_one_shot",
                move |_realm: &QuickJsRealmAdapter,
                      args: Vec<JsValueFacade>|
                      -> std::result::Result<JsValueFacade, quickjs_runtime::jsutils::JsError> {
                    let InvocationCall { frame, args, .. } = take_invocation(&registry, args)?;
                let scope = frame.scope.clone();
                    if args.len() < 2 {
                        return Err(quickjs_runtime::jsutils::JsError::new_str(
                            "Expected (tool_name, input_json)",
                        ));
                    }
                    let tool_name = if args[0].is_string() {
                        args[0].get_str().to_string()
                    } else {
                        return Err(quickjs_runtime::jsutils::JsError::new_str(
                            "Tool name must be a string",
                        ));
                    };
                    let input_json: Value = if args[1].is_string() {
                        serde_json::from_str(args[1].get_str()).map_err(|e| {
                            quickjs_runtime::jsutils::JsError::new_str(&format!(
                                "Failed to parse JSON input: {}",
                                e
                            ))
                        })?
                    } else {
                        return Err(quickjs_runtime::jsutils::JsError::new_str(
                            "Input must be a JSON string",
                        ));
                    };

                    let manager_for_promise = manager_clone.clone();
                    let correlation_id = frame.correlation_id.clone();

                    Ok(JsValueFacade::new_promise::<JsValueFacade, _, ()>(async move {
                        let run = async move {
                            let tool_scope = scope.clone();
                            context::with_scope(scope, async move {
                                let session_handle = {
                                    let manager = manager_for_promise.read().await;
                                    manager.tool_session_handle()
                                };
                                match session_handle
                                    .invoke_one_shot(&tool_scope, &tool_name, input_json)
                                    .await
                                {
                                    Ok(outcome) => Ok(value_to_js_value_facade(
                                        one_shot_outcome_to_js(outcome),
                                    )),
                                    Err(error) => Err(quickjs_runtime::jsutils::JsError::new_str(
                                        &format!("One-shot tool invocation failed: {}", error),
                                    )),
                                }
                            })
                            .await
                        };
                        if let Some(correlation_id) = correlation_id {
                            correlation::with_correlation_id(correlation_id, run).await
                        } else {
                            run.await
                        }
                    }))
                },
            )
            .map_err(|e| BamlRtError::QuickJsWithSource {
                context: "Failed to register one-shot tool helper function".to_string(),
                source: Box::new(e),
            })?;

        tracing::debug!("Registered __tool_invoke_one_shot helper function");
        Ok(())
    }

    pub(crate) async fn register_tool_session_helpers(&mut self) -> Result<()> {
        let manager_clone = self.baml_manager.clone();
        let registry = self.invocation_context_registry.clone();

        self.runtime.set_function(
            &[],
            "__tool_session_open",
            move |_realm: &QuickJsRealmAdapter, args: Vec<JsValueFacade>| -> std::result::Result<JsValueFacade, quickjs_runtime::jsutils::JsError> {
                let InvocationCall { frame, args, .. } = take_invocation(&registry, args)?;
                let scope = frame.scope.clone();
                if args.is_empty() {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Expected (tool_name, openInputJson?)"));
                }
                let tool_name_js = &args[0];
                let tool_name = if tool_name_js.is_string() {
                    tool_name_js.get_str().to_string()
                } else {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Tool name must be a string"));
                };
                let open_input = if args.len() > 1 && args[1].is_string() {
                    serde_json::from_str(args[1].get_str()).unwrap_or_else(|_| empty_open_input())
                } else {
                    empty_open_input()
                };
                let manager_for_promise = manager_clone.clone();
                let correlation_id = frame.correlation_id.clone();

                Ok(JsValueFacade::new_promise::<JsValueFacade, _, ()>(async move {
                    let run = async move {
                        let session_handle = {
                            let manager = manager_for_promise.read().await;
                            manager.tool_session_handle()
                        };
                        let session_id = session_handle
                            .open_tool_session(&scope, &tool_name, open_input)
                            .await;
                        match session_id {
                            Ok(id) => Ok(JsValueFacade::new_string(id.as_str().into_owned())),
                            Err(e) => Err(quickjs_runtime::jsutils::JsError::new_str(&format!("Tool session open error: {}", e))),
                        }
                    };
                    if let Some(correlation_id) = correlation_id {
                        correlation::with_correlation_id(correlation_id, run).await
                    } else {
                        run.await
                    }
                }))
            },
        ).map_err(|e| BamlRtError::QuickJsWithSource {
            context: "Failed to register __tool_session_open".to_string(),
            source: Box::new(e),
        })?;

        let manager_clone = self.baml_manager.clone();
        let registry = self.invocation_context_registry.clone();
        self.runtime.set_function(
            &[],
            "__tool_session_send",
            move |_realm: &QuickJsRealmAdapter, args: Vec<JsValueFacade>| -> std::result::Result<JsValueFacade, quickjs_runtime::jsutils::JsError> {
                let InvocationCall { frame, args, .. } = take_invocation(&registry, args)?;
                let scope = frame.scope.clone();
                if args.len() < 2 {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Expected (session_id, args)"));
                }
                let session_id = if args[0].is_string() {
                    ToolSessionId::parse(args[0].get_str())
                        .map_err(|e| quickjs_runtime::jsutils::JsError::new_str(&e.to_string()))?
                } else {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Session id must be a string"));
                };
                let args_json_str = if args[1].is_string() {
                    args[1].get_str().to_string()
                } else {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Args must be a JSON string"));
                };
                let args_json: Value = serde_json::from_str(&args_json_str)
                    .map_err(|e| quickjs_runtime::jsutils::JsError::new_str(&format!("Failed to parse JSON args: {}", e)))?;

                let manager_for_promise = manager_clone.clone();
                Ok(JsValueFacade::new_promise::<JsValueFacade, _, ()>(async move {
                    context::with_scope(scope, async move {
                        let session_handle = {
                            let manager = manager_for_promise.read().await;
                            manager.tool_session_handle()
                        };
                        let result = session_handle.tool_session_send(&session_id, args_json).await;
                        match result {
                            Ok(_) => Ok(value_to_js_value_facade(Value::Null)),
                            Err(e) => Err(quickjs_runtime::jsutils::JsError::new_str(&format!("Tool session send error: {}", e))),
                        }
                    })
                    .await
                }))
            },
        ).map_err(|e| BamlRtError::QuickJsWithSource {
            context: "Failed to register __tool_session_send".to_string(),
            source: Box::new(e),
        })?;

        let manager_clone = self.baml_manager.clone();
        let registry = self.invocation_context_registry.clone();
        self.runtime.set_function(
            &[],
            "__tool_session_read",
            move |_realm: &QuickJsRealmAdapter, args: Vec<JsValueFacade>| -> std::result::Result<JsValueFacade, quickjs_runtime::jsutils::JsError> {
                let InvocationCall { frame, args, .. } = take_invocation(&registry, args)?;
                let scope = frame.scope.clone();
                if args.len() < 2 {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Expected (session_id, read_input_json)"));
                }
                let session_id = if args[0].is_string() {
                    ToolSessionId::parse(args[0].get_str())
                        .map_err(|e| quickjs_runtime::jsutils::JsError::new_str(&e.to_string()))?
                } else {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Session id must be a string"));
                };
                let input_json: Value = if args[1].is_string() {
                    serde_json::from_str(args[1].get_str())
                        .map_err(|e| quickjs_runtime::jsutils::JsError::new_str(&format!("Failed to parse read input JSON: {}", e)))?
                } else {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("read_input_json must be a JSON string"));
                };
                let manager_for_promise = manager_clone.clone();
                Ok(JsValueFacade::new_promise::<JsValueFacade, _, ()>(async move {
                    context::with_scope(scope, async move {
                        let session_handle = {
                            let manager = manager_for_promise.read().await;
                            manager.tool_session_handle()
                        };
                        let result = session_handle.tool_session_read(&session_id, input_json).await;
                        match result {
                            Ok(step) => {
                                let value = tool_step_to_value(step);
                                Ok(value_to_js_value_facade(value))
                            }
                            Err(e) => Err(quickjs_runtime::jsutils::JsError::new_str(&format!("Tool session read error: {}", e))),
                        }
                    })
                    .await
                }))
            },
        ).map_err(|e| BamlRtError::QuickJsWithSource {
            context: "Failed to register __tool_session_read".to_string(),
            source: Box::new(e),
        })?;

        let manager_clone = self.baml_manager.clone();
        let registry = self.invocation_context_registry.clone();
        self.runtime.set_function(
            &[],
            "__tool_session_finish",
            move |_realm: &QuickJsRealmAdapter, args: Vec<JsValueFacade>| -> std::result::Result<JsValueFacade, quickjs_runtime::jsutils::JsError> {
                let InvocationCall { frame, args, .. } = take_invocation(&registry, args)?;
                let scope = frame.scope.clone();
                if args.is_empty() {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Expected (session_id)"));
                }
                let session_id = if args[0].is_string() {
                    ToolSessionId::parse(args[0].get_str())
                        .map_err(|e| quickjs_runtime::jsutils::JsError::new_str(&e.to_string()))?
                } else {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Session id must be a string"));
                };
                let manager_for_promise = manager_clone.clone();
                Ok(JsValueFacade::new_promise::<JsValueFacade, _, ()>(async move {
                    context::with_scope(scope, async move {
                        let session_handle = {
                            let manager = manager_for_promise.read().await;
                            manager.tool_session_handle()
                        };
                        let result = session_handle.tool_session_finish(&session_id).await;
                        match result {
                            Ok(_) => Ok(value_to_js_value_facade(Value::Null)),
                            Err(e) => Err(quickjs_runtime::jsutils::JsError::new_str(&format!("Tool session finish error: {}", e))),
                        }
                    })
                    .await
                }))
            },
        ).map_err(|e| BamlRtError::QuickJsWithSource {
            context: "Failed to register __tool_session_finish".to_string(),
            source: Box::new(e),
        })?;

        let manager_clone = self.baml_manager.clone();
        let registry = self.invocation_context_registry.clone();
        self.runtime.set_function(
            &[],
            "__tool_session_abort",
            move |_realm: &QuickJsRealmAdapter, args: Vec<JsValueFacade>| -> std::result::Result<JsValueFacade, quickjs_runtime::jsutils::JsError> {
                let InvocationCall { frame, args, .. } = take_invocation(&registry, args)?;
                let scope = frame.scope.clone();
                if args.is_empty() {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Expected (session_id, reason?)"));
                }
                let session_id = if args[0].is_string() {
                    ToolSessionId::parse(args[0].get_str())
                        .map_err(|e| quickjs_runtime::jsutils::JsError::new_str(&e.to_string()))?
                } else {
                    return Err(quickjs_runtime::jsutils::JsError::new_str("Session id must be a string"));
                };
                let reason = args.get(1).and_then(|value| {
                    if value.is_string() {
                        Some(value.get_str().to_string())
                    } else {
                        None
                    }
                });
                let manager_for_promise = manager_clone.clone();
                Ok(JsValueFacade::new_promise::<JsValueFacade, _, ()>(async move {
                    context::with_scope(scope, async move {
                        let session_handle = {
                            let manager = manager_for_promise.read().await;
                            manager.tool_session_handle()
                        };
                        let result = session_handle.tool_session_abort(&session_id, reason).await;
                        match result {
                            Ok(_) => Ok(value_to_js_value_facade(Value::Null)),
                            Err(e) => Err(quickjs_runtime::jsutils::JsError::new_str(&format!("Tool session abort error: {}", e))),
                        }
                    })
                    .await
                }))
            },
        ).map_err(|e| BamlRtError::QuickJsWithSource {
            context: "Failed to register __tool_session_abort".to_string(),
            source: Box::new(e),
        })?;

        tracing::debug!("Registered tool session helper functions");
        Ok(())
    }

    /// Register a JavaScript tool implementation.
    pub async fn register_js_tool(
        &mut self,
        name: impl Into<String>,
        js_function_code: impl AsRef<str>,
    ) -> Result<()> {
        let tool_name = name.into();
        let function_code = js_function_code.as_ref();

        if tool_name.split('/').count() != 2 {
            return Err(BamlRtError::InvalidArgument(format!(
                "JavaScript tool name '{}' must be formatted as interface/tool",
                tool_name
            )));
        }

        // Check if tool name conflicts with existing Rust tools
        {
            let manager = self.baml_manager.read().await;
            let rust_tools = manager.list_tools().await;
            if rust_tools.contains(&tool_name) {
                return Err(BamlRtError::InvalidArgument(format!(
                    "Tool name '{}' conflicts with existing Rust tool",
                    tool_name
                )));
            }
        }

        // Check if already registered as a JS tool
        if self.js_tools.contains(&tool_name) {
            return Err(BamlRtError::InvalidArgument(format!(
                "JavaScript tool '{}' is already registered",
                tool_name
            )));
        }

        // Register the JavaScript function in the QuickJS runtime
        let js_code = format!(
            r#"
            globalThis.__js_tools = globalThis.__js_tools || {{}};
            globalThis.__js_tools["{}"] = {};
            "#,
            tool_name, function_code
        );

        let script = Script::new("register_js_tool.js", &js_code);
        self.runtime
            .eval(None, script)
            .await
            .map_err(|e| BamlRtError::QuickJsWithSource {
                context: format!("Failed to register JavaScript tool '{}'", tool_name),
                source: Box::new(e),
            })?;

        self.js_tools.insert(tool_name.clone());

        tracing::debug!(
            tool = tool_name.as_str(),
            "Registered JavaScript tool function"
        );

        Ok(())
    }

    /// List all registered JavaScript tools
    pub fn list_js_tools(&self) -> Vec<String> {
        self.js_tools.iter().cloned().collect()
    }

    /// Check if a tool name is a JavaScript tool (not a Rust tool)
    pub fn is_js_tool(&self, name: &str) -> bool {
        self.js_tools.contains(name)
    }
}
