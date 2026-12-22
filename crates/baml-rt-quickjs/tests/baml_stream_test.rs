// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Tests for JavaScript streaming invocation of BAML functions.
//! LLM calls are stubbed so no API key is required.

#![recursion_limit = "256"]

use std::sync::Arc;

use baml_rt::{
    A2aAgent, QuickJSConfig,
    baml::BamlRuntimeManager,
    interceptor::{InterceptorDecision, LLMCallContext, LLMInterceptor},
};
use baml_rt_core::{
    context,
    ids::{AgentId, UuidId},
};
use serde_json::Value;

/// Stub interceptor: substitutes for SimpleGreeting so no real LLM call is made.
struct StubGreetingInterceptor;

#[async_trait::async_trait]
impl LLMInterceptor for StubGreetingInterceptor {
    async fn intercept_llm_call(
        &self,
        context: &LLMCallContext,
    ) -> baml_rt_core::Result<InterceptorDecision> {
        if context.function_id.prompt_name().as_str() == "SimpleGreeting" {
            Ok(InterceptorDecision::Substitute(Value::String("5".into())))
        } else {
            Ok(InterceptorDecision::Allow)
        }
    }

    async fn on_llm_call_complete(
        &self,
        _context: &LLMCallContext,
        _result: &baml_rt_core::Result<serde_json::Value>,
        _duration_ms: u64,
    ) {
    }
}

#[tokio::test]
async fn test_js_stream_baml_function() {
    let mut baml_manager = BamlRuntimeManager::builder().build().unwrap();

    baml_manager
        .load_schema(
            test_support::common::fixture_path("baml_src")
                .to_str()
                .unwrap(),
        )
        .unwrap();
    baml_manager
        .register_llm_interceptor(StubGreetingInterceptor)
        .await;

    let store = test_support::common::test_surreal_store().await;
    let agent = A2aAgent::builder()
        .with_runtime_manager(baml_manager)
        .with_effect_emitter(Arc::new(baml_rt_core::bus::BusWithEffects::new()))
        .with_quickjs_config(QuickJSConfig::new().with_max_attempts_ms(Some(45_000)))
        .with_host_store(baml_rt::HostRuntimeStore::new(store))
        .build()
        .await
        .unwrap();
    let bridge_handle = agent.bridge();
    let mut bridge = bridge_handle.lock().await;

    // Use __awaitAndStringify helper to handle async function calls
    let js_code = r#"
        (function() {
            try {
                const promise = host.baml.SimpleGreetingStream({ name: "Ada" });
                return __awaitAndStringify(promise);
            } catch (e) {
                return JSON.stringify({ success: false, error: e.toString() });
            }
        })()
    "#;

    let agent_id =
        AgentId::from_uuid(UuidId::parse_str("00000000-0000-0000-0000-0000000000b2").unwrap());
    let scope = context::InvocationScope::synthetic_message(agent_id);

    let result = context::with_scope(scope.as_scope().clone(), async {
        bridge.eval_scoped(&scope, js_code).await
    })
    .await;

    let json_result = result.expect("JS evaluate should succeed");
    println!("JavaScript streaming execution result: {:?}", json_result);

    assert_eq!(
        json_result,
        serde_json::json!(["5"]),
        "a substituted stream yields the substitute as its only chunk"
    );
}
