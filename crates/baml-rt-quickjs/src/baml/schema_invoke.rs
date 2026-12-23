// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use super::{BamlRuntimeManager, manager_prelude::*, runtime_io};

impl BamlRuntimeManager {
    /// Check if a schema is loaded
    pub fn is_schema_loaded(&self) -> bool {
        self.state.executor.is_some()
    }

    /// Whether BAML is recording telemetry. The host never enables it, whatever the environment.
    pub fn is_recording_telemetry(&self) -> bool {
        self.state
            .executor
            .as_ref()
            .is_some_and(BamlExecutor::is_recording_telemetry)
    }

    /// Load a compiled BAML schema/configuration
    ///
    /// This loads the Agent Artifact's precompiled bytecode, or compiles the BAML source in the
    /// baml_src directory when there is none, and registers all available functions.
    ///
    /// The schema_path should point to the baml_src directory.
    pub fn load_schema(&mut self, schema_path: &str) -> Result<()> {
        tracing::debug!(schema_path = schema_path, "Loading BAML");

        use std::path::Path;

        // Find project root
        let schema_path_obj = Path::new(schema_path);
        let project_root = if schema_path_obj.is_file() {
            schema_path_obj.parent().and_then(|p| p.parent())
        } else if schema_path_obj.file_name() == Some(std::ffi::OsStr::new("baml_src")) {
            schema_path_obj.parent()
        } else {
            Some(schema_path_obj)
        }
        .ok_or_else(|| BamlRtError::InvalidArgument("Invalid schema path".to_string()))?;

        let baml_src_dir = project_root.join("baml_src");
        if !baml_src_dir.exists() {
            return Err(BamlRtError::BamlRuntime(
                "baml_src directory not found".to_string(),
            ));
        }

        let executor = BamlExecutor::load_dir(project_root)?;

        // Load the rendered agent-wide tool schema catalog produced by the builder. This is
        // the JSON-shape catalog text emitted via BAML's `{{ ctx.output_format }}` renderer
        // over the synthetic `__AgentToolSchemaCatalog__` function — never the raw
        // `_baml_runtime.baml` source. Old packages without the sidecar simply load no
        // prelude (graceful degradation; no source dump fallback).
        let catalog_path = baml_src_dir.join(baml_rt_tools::TOOL_SCHEMA_CATALOG_SIDECAR_FILE);
        let tool_schema_prelude = match std::fs::read_to_string(&catalog_path) {
            Ok(s) => Some(std::sync::Arc::<str>::from(s)),
            Err(e) => {
                tracing::debug!(
                    path = %catalog_path.display(),
                    error = %e,
                    "tool_schema_prelude: rendered catalog sidecar not present — step prompts will omit the prelude block"
                );
                None
            }
        };
        self.finish_schema_load(executor, tool_schema_prelude);

        self.state.session_plan_functions = runtime_io::load_build_manifest::<
            SessionPlanFunctionsMap,
        >(project_root, "session_plan_functions.json");
        self.state.tool_step_executors = runtime_io::load_build_manifest::<
            std::collections::HashMap<String, String>,
        >(project_root, "tool_step_executors.json");
        self.state.unified_step_executor_functions =
            runtime_io::load_build_manifest::<baml_rt_tools::UnifiedStepExecutorFunctionsMap>(
                project_root,
                "unified_step_executor_functions.json",
            );

        tracing::debug!(
            function_count = self.state.function_registry.len(),
            session_plan_manifest = self
                .state
                .session_plan_functions
                .as_ref()
                .map(|m| m.len())
                .unwrap_or(0),
            unified_step_executor_roots = self
                .state
                .unified_step_executor_functions
                .as_ref()
                .map(|m| m.len())
                .unwrap_or(0),
            "Loaded BAML"
        );

        Ok(())
    }

    /// Load BAML schema from embedded/in-memory files, without disk sidecars.
    pub fn load_schema_from_files(
        &mut self,
        root_path: &str,
        files: &[(&str, &str)],
    ) -> Result<()> {
        tracing::debug!(
            root_path,
            file_count = files.len(),
            "Loading BAML from files"
        );
        let executor = BamlExecutor::load_files(root_path, files)?;
        self.finish_schema_load(executor, None);
        self.state.session_plan_functions = None;
        self.state.tool_step_executors = None;
        self.state.unified_step_executor_functions = None;
        Ok(())
    }

    fn finish_schema_load(
        &mut self,
        mut executor: BamlExecutor,
        tool_schema_prelude: Option<Arc<str>>,
    ) {
        self.state.tool_schema_prelude = tool_schema_prelude;

        // Set effect emitter if available
        if let Some(ref emitter) = self.state.effect_emitter {
            executor.set_effect_emitter(emitter.clone());
        }
        if let Some(ref provider) = self.state.conversation_context_provider {
            executor.set_conversation_context_provider(provider.clone());
        }
        if let Some(policy) = self.state.pending_parse_retry_policy.take() {
            executor.set_parse_retry_policy(policy);
        }
        if let Some(ref resolver) = self.state.llm_secret_resolver {
            executor.set_llm_secret_resolver(resolver.clone());
        }
        if let Some(ref resolver) = self.state.llm_client_resolver {
            executor.set_llm_client_resolver(resolver.clone());
        }
        // Propagate the deployed package in case the executor is created after
        // `set_agent_package` (telemetry labels on context projection).
        if let Some(ref pkg) = self.state.agent_package {
            executor.set_agent_package(Some(Arc::clone(pkg)));
        }

        // Discover functions from the BAML runtime
        let function_names = executor.list_functions();
        for func_name in function_names {
            // Register function signature
            self.state.function_registry.insert(
                func_name.clone(),
                FunctionSignature {
                    name: func_name.clone(),
                    input_types: vec![],
                    output_type: baml_rt_core::types::BamlType::String,
                },
            );
        }

        self.state.executor = Some(executor);
    }

    /// Get the signature of a function by name
    pub fn get_function_signature(&self, name: &str) -> Option<&FunctionSignature> {
        self.state.function_registry.get(name)
    }

    /// Execute a BAML function with the given arguments
    ///
    /// This is the main entry point for executing BAML functions.
    /// It validates the function exists and delegates to the executor.
    pub async fn invoke_function(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.log_invoke_baml_start(function_name, &args);
        // Verify function exists
        self.require_function_name(function_name)?;
        let prompt_context = self.build_prompt_context(scope, function_name).await?;
        self.invoke_baml_core(scope, function_name, args, prompt_context)
            .await
    }

    /// Host utility BAML: no conversation context, no tool-result follow-up.
    pub async fn invoke_host_function(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.log_invoke_baml_start(function_name, &args);
        self.require_function_name(function_name)?;
        let inputs = self.invocation_inputs(None, PromptContext::default());
        let (result, completion) = self
            .loaded_executor()?
            .execute_function(scope, function_name, args, inputs)
            .await?;
        if let Some(h) = completion {
            h.complete(Outcome::Success, None).await;
        }
        Ok(result)
    }

    /// Step-executor hop: same as [`Self::invoke_function`], with loop-local
    /// `conversation_intra_supplement` rows merged after the graph provider (only
    /// when not already in the provider slice, then tail-capped as usual).
    pub async fn invoke_function_with_intra(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
        args: serde_json::Value,
        conversation_intra_supplement: &[serde_json::Value],
    ) -> Result<serde_json::Value> {
        self.log_invoke_baml_start(function_name, &args);
        self.require_function_name(function_name)?;
        let prompt_context = self
            .build_prompt_context_with_intra(scope, function_name, conversation_intra_supplement)
            .await?;
        self.invoke_baml_core(scope, function_name, args, prompt_context)
            .await
    }

    fn log_invoke_baml_start(&self, function_name: &str, args: &serde_json::Value) {
        let correlation_id = current_correlation_id();
        if let Some(correlation_id) = correlation_id.as_ref().map(|id| id.as_str()) {
            tracing::debug!(
                function = function_name,
                args = ?args,
                correlation_id = correlation_id,
                "Invoking BAML function"
            );
        } else {
            tracing::debug!(
                function = function_name,
                args = ?args,
                "Invoking BAML function"
            );
        }
    }

    fn require_function_name(&self, function_name: &str) -> Result<()> {
        self.state
            .function_registry
            .get(function_name)
            .ok_or_else(|| BamlRtError::FunctionNotFound(function_name.to_string()))?;
        Ok(())
    }

    async fn invoke_baml_core(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
        args: serde_json::Value,
        prompt_context: PromptContext,
    ) -> Result<serde_json::Value> {
        let planning_step = resolve_planning_step(&self.state.execution_sessions, scope);
        let invocation_args = args.clone();
        let (result, completion) = self
            .loaded_executor()?
            .execute_function(
                scope,
                function_name,
                args,
                self.invocation_inputs(planning_step, prompt_context),
            )
            .await?;
        // If the BAML function returned a session plan (e.g. GetDiscoverAgentsPlan) or tool call, execute it and return the tool output so JS gets e.g. { agents, done } not the raw plan.
        match self
            .execute_tool_from_baml_result_or_value(
                scope,
                result,
                Some(function_name),
                Some(&invocation_args),
            )
            .await
        {
            Ok(v) => {
                if let Some(h) = completion {
                    h.complete(Outcome::Success, None).await;
                }
                Ok(v)
            }
            Err(e) => {
                if let Some(h) = completion {
                    h.complete(Outcome::Failure, Some(e.to_string())).await;
                }
                Err(e)
            }
        }
    }

    /// Open a streaming BAML call. Drive it with [`BamlStreamInvocation::run`], which needs no
    /// access to this manager.
    pub async fn invoke_function_stream(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
        args: serde_json::Value,
    ) -> Result<BamlStreamInvocation> {
        self.require_function_name(function_name)?;
        let prompt_context = self.build_prompt_context(scope, function_name).await?;
        let planning_step = resolve_planning_step(&self.state.execution_sessions, scope);
        self.loaded_executor()?
            .execute_function_stream(
                scope,
                function_name,
                args,
                self.invocation_inputs(planning_step, prompt_context),
            )
            .await
    }

    fn loaded_executor(&self) -> Result<&BamlExecutor> {
        self.state
            .executor
            .as_ref()
            .ok_or_else(|| BamlRtError::BamlRuntime("BAML runtime not loaded".to_string()))
    }

    fn invocation_inputs(
        &self,
        planning_step: Option<(String, String)>,
        prompt_context: PromptContext,
    ) -> InvocationInputs<'_> {
        InvocationInputs {
            interceptor_registry: self.state.interceptor_registry.clone(),
            planning_step,
            function_tool_manifest: &self.state.function_tool_manifest,
            prompt_context,
        }
    }
}
