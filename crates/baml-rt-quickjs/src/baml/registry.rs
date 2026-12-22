// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

use super::{BamlRuntimeManager, manager_prelude::*, tool_extraction};

impl BamlRuntimeManager {
    /// The archive ref tables for this runtime instance.
    pub fn archive_ref_tables(&self) -> Arc<baml_rt_tools::archive_refs::ContextRefTables> {
        self.state.archive_ref_tables.clone()
    }

    /// Install the per-function prompt-context opt-outs declared by the agent package manifest.
    ///
    /// Called once at schema load. Absent entries keep the historical behavior, so a package that
    /// declares nothing pays nothing extra.
    pub fn set_function_context_requirements(
        &mut self,
        requirements: std::collections::BTreeMap<
            String,
            baml_rt_core::InvocationContextRequirements,
        >,
    ) {
        self.state.function_context = requirements;
    }

    /// Context requirements for `function_name`, defaulting to "build everything".
    #[must_use]
    pub fn invocation_context_requirements(
        &self,
        function_name: &str,
    ) -> baml_rt_core::InvocationContextRequirements {
        self.state
            .function_context
            .get(function_name)
            .copied()
            .unwrap_or_default()
    }

    /// Build the host-supplied prompt inputs for `function_name`: conversation history from the
    /// provider, and the agent-wide tool schema catalog.
    ///
    /// The step executor uses [`BamlRuntimeManager::invoke_function_with_intra`] to merge a
    /// loop-local supplement with the same provider. Both paths take the catalog from
    /// [`Self::tool_schema_prelude_for`], so they render byte-identical preludes.
    ///
    /// A function whose manifest entry opts out of conversation history skips the projection
    /// entirely; its `conversation_transcript` is null.
    pub async fn build_prompt_context(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
    ) -> Result<PromptContext> {
        self.build_prompt_context_with_intra(scope, function_name, &[])
            .await
    }

    /// The rendered tool catalog, when one is loaded and `function_name` has not opted out.
    pub(in crate::baml) fn tool_schema_prelude_for(&self, function_name: &str) -> Option<Arc<str>> {
        self.invocation_context_requirements(function_name)
            .tool_schema_prelude
            .then(|| self.state.tool_schema_prelude.clone())
            .flatten()
    }

    /// List all available BAML functions
    pub fn list_functions(&self) -> Vec<String> {
        self.state.function_registry.keys().cloned().collect()
    }

    /// Get the tool registry (for tool registration)
    pub fn tool_registry(&self) -> Arc<ConcreteToolRegistry> {
        self.state.tool_registry.clone()
    }

    /// Get the session plan functions map (function name → plan type).
    pub fn session_plan_functions(&self) -> Option<SessionPlanFunctionsMap> {
        self.state.session_plan_functions.clone()
    }

    /// Get the eagerly resolved function→tool manifest.
    pub fn function_tool_manifest(&self) -> Arc<FunctionToolManifest> {
        self.state.function_tool_manifest.clone()
    }

    /// Rebuild the function→tool manifest from the current session_plan_functions
    /// and tool_registry. Must be called AFTER tools are registered.
    pub fn rebuild_function_tool_manifest(&mut self) {
        self.state.function_tool_manifest = Arc::new(
            self.state
                .session_plan_functions
                .as_ref()
                .map(|raw| FunctionToolManifest::build(raw, &self.state.tool_registry))
                .unwrap_or_default(),
        );
        tracing::debug!(
            function_tool_bindings = self.state.function_tool_manifest.len(),
            "Function-tool manifest built"
        );
    }

    /// Resolve the `SessionPolicy` for a bound tool (after Open has selected it).
    ///
    /// Unified policy resolution path used by both single-tool and polymorphic
    /// functions. Returns `Strict` (the safe default) when the tool is not found.
    pub fn resolve_session_policy_for_tool(
        &self,
        tool_name: &baml_rt_tools::ToolName,
    ) -> baml_rt_tools::SessionPolicy {
        self.state
            .tool_registry
            .get_metadata_by_name(tool_name)
            .map(|meta| meta.session_policy)
            .unwrap_or_default()
    }

    /// Resolve the single-tool step executor function name for a tool.
    /// Used by the shim's `__resolve_tool_step_executor` host helper for
    /// polymorphic auto-narrowing after Open.
    pub fn resolve_tool_step_executor(&self, tool_name: &str) -> Option<String> {
        self.state
            .tool_step_executors
            .as_ref()
            .and_then(|map| map.get(tool_name).cloned())
    }

    pub fn resolve_session_policy_for_function(
        &self,
        func_name: &str,
    ) -> baml_rt_tools::SessionPolicy {
        let candidates = match self
            .state
            .session_plan_functions
            .as_ref()
            .and_then(|m| m.get(func_name))
        {
            Some(c) => c,
            None => {
                tracing::debug!(
                    func = func_name,
                    "session policy: no candidates in session_plan_functions"
                );
                return baml_rt_tools::SessionPolicy::default();
            }
        };
        if candidates.len() == 1 {
            let tool_name = match tool_extraction::resolve_tool_name_from_plan_type_with_registry(
                &self.state.tool_registry,
                &candidates[0],
            ) {
                Ok(name) => name,
                Err(e) => {
                    tracing::debug!(func = func_name, plan_type = candidates[0].as_str(), error = %e, "session policy: tool resolution failed");
                    return baml_rt_tools::SessionPolicy::default();
                }
            };
            let policy = self.resolve_session_policy_for_tool(&tool_name);
            tracing::debug!(func = func_name, tool = %tool_name, policy = ?policy, "session policy: resolved from tool");
            policy
        } else {
            tracing::debug!(
                func = func_name,
                count = candidates.len(),
                "session policy: polymorphic, defaulting to Strict"
            );
            baml_rt_tools::SessionPolicy::default()
        }
    }

    /// Get the interceptor registry (for registering interceptors)
    pub fn interceptor_registry(&self) -> Arc<TokioMutex<InterceptorRegistry>> {
        self.state.interceptor_registry.clone()
    }

    /// Register an LLM interceptor
    pub async fn register_llm_interceptor<I: baml_rt_interceptor::LLMInterceptor>(
        &self,
        interceptor: I,
    ) {
        let mut registry = self.state.interceptor_registry.lock().await;
        registry.register_llm_interceptor(interceptor);
    }

    /// Register a tool interceptor
    pub async fn register_tool_interceptor<I: baml_rt_interceptor::ToolInterceptor>(
        &self,
        interceptor: I,
    ) {
        let mut registry = self.state.interceptor_registry.lock().await;
        registry.register_tool_interceptor(interceptor);
    }
}

#[cfg(test)]
mod tool_schema_prelude_tests {
    //! `tool_schema_prelude_for` is the single source of truth that lifts the catalog sidecar
    //! text into the `tool_schema_prelude` argument for every invocation surface — plain
    //! `invoke_function`, step-executor `invoke_function_with_intra`, and the streaming bridge.

    use std::sync::Arc;

    use super::super::BamlRuntimeManager;

    fn manager_with_prelude(prelude: Option<Arc<str>>) -> BamlRuntimeManager {
        let mut manager = BamlRuntimeManager::default();
        manager.state.tool_schema_prelude = prelude;
        manager
    }

    #[test]
    fn prelude_is_the_sidecar_text_when_loaded() {
        let manager = manager_with_prelude(Some(Arc::from("RENDERED CATALOG TEXT")));
        assert_eq!(
            manager.tool_schema_prelude_for("AnyFunction").as_deref(),
            Some("RENDERED CATALOG TEXT"),
            "value must match catalog sidecar text byte-for-byte"
        );
    }

    #[test]
    fn prelude_is_absent_when_no_sidecar_loaded() {
        let manager = manager_with_prelude(None);
        assert_eq!(manager.tool_schema_prelude_for("AnyFunction"), None);
    }
}

#[cfg(test)]
mod function_context_tests {
    use std::sync::Arc;

    use baml_rt_core::InvocationContextRequirements;

    use super::super::BamlRuntimeManager;

    fn manager_with_prelude() -> BamlRuntimeManager {
        let mut manager = BamlRuntimeManager::default();
        let prelude: Arc<str> = Arc::from("RENDERED CATALOG TEXT");
        manager.state.tool_schema_prelude = Some(prelude);
        manager
    }

    #[test]
    fn absent_manifest_entry_keeps_both_parts() {
        let manager = manager_with_prelude();
        let requirements = manager.invocation_context_requirements("SomeFunction");
        assert_eq!(requirements, InvocationContextRequirements::default());
        assert!(requirements.conversation_history);
        assert!(requirements.tool_schema_prelude);
    }

    #[test]
    fn manifest_opt_out_skips_tool_schema_prelude_for_that_function_only() {
        let mut manager = manager_with_prelude();
        let mut map = std::collections::BTreeMap::new();
        map.insert(
            "PureFormatter".to_string(),
            InvocationContextRequirements::SUBMISSION_ONLY,
        );
        manager.set_function_context_requirements(map);

        assert_eq!(
            manager.tool_schema_prelude_for("PureFormatter"),
            None,
            "opted-out function must not get the prelude"
        );
        assert!(
            manager.tool_schema_prelude_for("SomeFunction").is_some(),
            "non-opted-out function keeps the prelude"
        );
    }

    #[test]
    fn manifest_entry_can_drop_only_the_tool_schema_prelude() {
        let mut manager = manager_with_prelude();
        let mut map = std::collections::BTreeMap::new();
        map.insert(
            "HistoryOnly".to_string(),
            InvocationContextRequirements {
                conversation_history: true,
                tool_schema_prelude: false,
            },
        );
        manager.set_function_context_requirements(map);

        let requirements = manager.invocation_context_requirements("HistoryOnly");
        assert!(requirements.conversation_history);
        assert!(!requirements.tool_schema_prelude);
    }
}
