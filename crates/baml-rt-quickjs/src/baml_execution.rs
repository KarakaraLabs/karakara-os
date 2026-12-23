// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! BAML function execution engine
//!
//! Resolves the client and prompt context of an invocation, lets interceptors see the request
//! before it is sent, and runs it on the embedded BAML engine.

use std::{collections::BTreeMap, path::Path, sync::Arc, time::Instant};

use async_trait::async_trait;
use baml_rt_core::{BamlFunctionId, BamlRtError, Outcome, Result, bus::EffectEmitter, context};
use baml_rt_interceptor::{InterceptorDecision, InterceptorRegistry};
use baml_rt_llm_config::{LlmClientResolver, LlmClientSpec};
use baml_rt_tools::{
    CONVERSATION_TRANSCRIPT_TAG, TOOL_SCHEMA_PRELUDE_TAG,
    prompt_projection::format_conversation_history_transcript,
};
use serde_json::Value;
use tokio::{
    sync::Mutex,
    time::{Duration, sleep},
};

use crate::{
    baml_collector::{BamlLLMCollector, LLMCompletionHandle},
    baml_engine::{self, BamlEngine, BamlStream, BoundCall, CallError},
    baml_pre_execution::{PendingLlmCall, intercept_llm_call_pre_execution},
    llm_json_salvage::try_salvage_json_from_llm_content,
    llm_secrets::LlmSecretResolver,
};

/// Parameter that receives the step executor's view of the open tool session.
const SESSION_CONTEXT_PARAM: &str = "session_context";

/// Host-built prompt inputs.
///
/// Each one is passed to a function that declares the parameter of the same name, as
/// `conversation_transcript: string?` and `tool_schema_prelude: string?`. `None` reaches the
/// prompt as null: the function opted out in its manifest, or there is nothing to show yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptContext {
    pub conversation_transcript: Option<String>,
    pub tool_schema_prelude: Option<Arc<str>>,
}

impl PromptContext {
    /// Render projected conversation lines. No lines means no transcript.
    pub(crate) fn from_conversation_lines(lines: &[Value]) -> Self {
        Self {
            conversation_transcript: (!lines.is_empty())
                .then(|| format_conversation_history_transcript(lines)),
            tool_schema_prelude: None,
        }
    }
}

/// Logs a terminal BAML `call_function` failure at ERROR severity (single source for tests).
pub(crate) fn log_baml_call_function_terminal_error(
    function_name: &str,
    err: &impl std::fmt::Display,
    hop_elapsed_ms: u64,
    elapsed_ms: u64,
) {
    tracing::error!(
        function = function_name,
        error = %err,
        hop_elapsed_ms,
        elapsed_ms,
        "BAML call_function: terminal execution error (not parse-retry)"
    );
}

fn planner_state_telemetry(args: &Value) -> Option<(usize, bool, usize, Option<String>)> {
    let obj = args.as_object()?;
    let context = obj.get("session_context").and_then(Value::as_object)?;
    let args_bytes = serde_json::to_vec(args).map_or(0, |v| v.len());
    let session_open = context
        .get("session_open")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let status_token = context
        .get("status_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    let payload_bytes = serde_json::to_vec(context).map_or(0, |v| v.len());
    let token = if status_token.is_empty() {
        None
    } else {
        Some(status_token.to_string())
    };
    Some((args_bytes, session_open, payload_bytes, token))
}

/// A streaming call that passed interception and is ready to run.
pub struct BamlStreamInvocation(StreamSource);

enum StreamSource {
    Model {
        stream: Box<BamlStream>,
        collector: Arc<BamlLLMCollector>,
        start: Instant,
        scope: context::RuntimeScope,
    },
    /// An interceptor answered in place of the model.
    Substituted(Value),
}

impl std::fmt::Debug for BamlStreamInvocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let source = match &self.0 {
            StreamSource::Model { .. } => "Model",
            StreamSource::Substituted(_) => "Substituted",
        };
        f.debug_tuple("BamlStreamInvocation")
            .field(&source)
            .finish()
    }
}

impl BamlStreamInvocation {
    /// Drive the stream to its end, handing each partial value to `on_partial`, and return the
    /// complete reply. Dropping the future cancels the request.
    pub async fn run(self, mut on_partial: impl FnMut(Value)) -> Result<Value> {
        let (mut stream, collector, start, scope) = match self.0 {
            StreamSource::Substituted(value) => return Ok(value),
            StreamSource::Model {
                stream,
                collector,
                start,
                scope,
            } => (stream, collector, start, scope),
        };
        let outcome = async {
            while let Some(partial) = stream.next().await? {
                on_partial(partial);
            }
            stream.finish().await
        }
        .await;
        match outcome {
            Ok(value) => {
                BamlLLMCollector::completion_handle(collector, start, scope, value.clone())
                    .complete(Outcome::Success, None)
                    .await;
                Ok(value)
            }
            Err(error) => Err(fail_call(&collector, start, error).await),
        }
    }
}

/// Close the LLM effect as failed and convert the engine error.
async fn fail_call(collector: &BamlLLMCollector, start: Instant, error: CallError) -> BamlRtError {
    collector
        .complete_pending_effects(
            Outcome::Failure,
            start.elapsed().as_millis() as u64,
            None,
            None,
        )
        .await;
    match error {
        CallError::Parse { message, .. } => BamlRtError::ParsedResultFailed {
            source: anyhow::Error::msg(message),
        },
        CallError::Failed(source) => BamlRtError::ExecutionFailed { source },
    }
}

/// Outcome of preparing a call: send it, or use what an interceptor returned instead.
enum PreparedCall {
    Send {
        call: Box<BoundCall>,
        collector: Arc<BamlLLMCollector>,
    },
    Substituted(Value),
}

/// What an invocation brings besides its function name and arguments.
pub struct InvocationInputs<'a> {
    pub interceptor_registry: Arc<Mutex<InterceptorRegistry>>,
    /// Active `(plan_id, step_id)`, for provenance.
    pub planning_step: Option<(String, String)>,
    pub function_tool_manifest: &'a crate::baml::FunctionToolManifest,
    /// Already resolved by `BamlRuntimeManager`, which alone knows the package's per-function
    /// `InvocationContextRequirements`. The executor must not rebuild it: that would bypass
    /// manifest opt-outs.
    pub prompt_context: PromptContext,
}

/// Parse provider `conversation_history_json` payload into a flat line array.
pub(crate) fn extract_conversation_array_from_payload(payload: &Value) -> Vec<Value> {
    let history = if payload.is_array() {
        payload
    } else if let Some(obj) = payload.as_object()
        && let Some(ch) = obj.get("conversation_history")
    {
        ch
    } else {
        payload
    };
    history.as_array().map(|a| a.to_vec()).unwrap_or_default()
}

/// Policy for retrying BAML calls when the LLM response fails to parse.
///
/// Allows tests to use `max_attempts: 1` to avoid retry delay and non-determinism.
#[derive(Clone, Debug)]
pub struct ParseRetryPolicy {
    /// Total attempts (initial call + retries). Must be at least 1.
    pub max_attempts: u32,
    /// Base delay in milliseconds between attempts. Delay for attempt N is `delay_ms * N`.
    pub delay_ms: u64,
}

impl Default for ParseRetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            delay_ms: 300,
        }
    }
}

/// Supplies the conversation history shown to the model.
#[async_trait]
pub trait ConversationContextProvider: Send + Sync {
    /// Return conversation-history payload for the current runtime scope.
    ///
    /// The projection reaches BAML only as the formatted **`conversation_transcript`** string.
    /// The raw JSON array is used internally to build that transcript.
    /// Provider is called with the runtime scope of the current invocation. For resume,
    /// scope must be TaskScoped with the session's `context_id` so history includes
    /// prior turns. Used in both stream and non-stream paths when conversation context
    /// is injected.
    async fn conversation_history_json(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
    ) -> Result<Option<Value>>;

    /// Return conversation-history payload for LLM prompt injection, including any
    /// pre-model emergency compaction gate.
    async fn conversation_history_json_for_llm(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
    ) -> Result<Option<Value>> {
        self.conversation_history_json(scope, function_name).await
    }

    /// Graph read for step-executor intra buffer delta (`p_before` / `p_after`).
    ///
    /// Defaults to the same as [`Self::conversation_history_json`]. Implementations
    /// that cap history (e.g. last _N_ items) should override and read without that
    /// cap, otherwise a sliding window can make consecutive reads **not** a strict
    /// prefix extension and break step-executor `p_before` / `p_after` hop checks.
    async fn conversation_history_json_for_intra_dedup(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
    ) -> Result<Option<Value>> {
        self.conversation_history_json(scope, function_name).await
    }

    /// Read the complete (uncapped) projected agent view with durable row identities,
    /// for the identity-based step-executor intra-turn delta.
    ///
    /// The provenance-backed provider overrides this with real `activity_anchor` /
    /// `event_order` identities. The default derives synthetic identities from the
    /// projected JSON lines so simple providers keep working.
    async fn conversation_history_rows_for_delta(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
    ) -> Result<Vec<baml_rt_tools::prompt_projection::ProjectedConversationRow>> {
        let Some(payload) = self
            .conversation_history_json_for_intra_dedup(scope, function_name)
            .await?
        else {
            return Ok(Vec::new());
        };
        Ok(extract_conversation_array_from_payload(&payload)
            .into_iter()
            .enumerate()
            .map(
                |(index, line)| baml_rt_tools::prompt_projection::ProjectedConversationRow {
                    activity_anchor: format!("synthetic-delta-{index}"),
                    event_order: index as u64,
                    line,
                },
            )
            .collect())
    }
}

/// Compile the BAML source under `baml_src_dir` to bytecode for an Agent Artifact.
pub fn compile_bytecode(baml_src_dir: &Path) -> Result<Vec<u8>> {
    baml_engine::compile_bytecode(baml_src_dir)
        .map_err(|source| BamlRtError::RuntimeLoadFailed { source })
}

/// Runs BAML functions on the embedded engine.
pub struct BamlExecutor {
    engine: BamlEngine,
    effect_emitter: Option<Arc<dyn EffectEmitter>>,
    conversation_context_provider: Option<Arc<dyn ConversationContextProvider>>,
    parse_retry_policy: ParseRetryPolicy,
    /// Host-configured clients. When one resolves, it replaces the function's own client.
    llm_client_resolver: Option<Arc<dyn LlmClientResolver>>,
    /// Deployed agent package stamped on LLM effect metadata for per-agent policy.
    agent_package: Option<Arc<str>>,
}

impl BamlExecutor {
    /// Load the BAML program of the extracted Agent Artifact at `root`: its bytecode when it has
    /// any, otherwise its `baml_src/`.
    pub fn load_dir(root: &Path) -> Result<Self> {
        tracing::debug!(?root, "Loading BAML from directory");
        BamlEngine::load_dir(root)
            .map(Self::from_engine)
            .map_err(|source| BamlRtError::RuntimeLoadFailed { source })
    }

    /// Compile in-memory sources (path -> content), no filesystem access.
    pub fn load_files(root_path: &str, files: &[(&str, &str)]) -> Result<Self> {
        tracing::debug!(
            root_path,
            file_count = files.len(),
            "Loading BAML from content"
        );
        let files: BTreeMap<_, _> = files
            .iter()
            .map(|(path, source)| (path.into(), (*source).to_string()))
            .collect();
        BamlEngine::load(Path::new(root_path), &files)
            .map(Self::from_engine)
            .map_err(|source| BamlRtError::RuntimeLoadFailed { source })
    }

    fn from_engine(engine: BamlEngine) -> Self {
        Self {
            engine,
            effect_emitter: None,
            conversation_context_provider: None,
            parse_retry_policy: ParseRetryPolicy::default(),
            llm_client_resolver: None,
            agent_package: None,
        }
    }

    /// Whether BAML is recording telemetry. The host never enables it.
    #[must_use]
    pub fn is_recording_telemetry(&self) -> bool {
        self.engine.is_recording_telemetry()
    }

    pub fn set_agent_package(&mut self, agent_package: Option<Arc<str>>) {
        self.agent_package = agent_package;
    }

    /// Set the resolver behind `env.X` references to LLM API keys in BAML source.
    pub fn set_llm_secret_resolver(&mut self, resolver: Arc<dyn LlmSecretResolver>) {
        self.engine.set_secret_resolver(resolver);
    }

    /// Set the LLM client resolver for per-agent/per-prompt model overrides.
    pub fn set_llm_client_resolver(&mut self, resolver: Arc<dyn LlmClientResolver>) {
        self.llm_client_resolver = Some(resolver);
    }

    /// Set the policy for retrying on parse failure (e.g. use `max_attempts: 1` in tests).
    pub fn set_parse_retry_policy(&mut self, policy: ParseRetryPolicy) {
        self.parse_retry_policy = policy;
    }

    /// Set the effect emitter (for effects-first liveness)
    pub fn set_effect_emitter(&mut self, emitter: Arc<dyn EffectEmitter>) {
        self.effect_emitter = Some(emitter);
    }

    pub(crate) fn effect_emitter(&self) -> Option<&Arc<dyn EffectEmitter>> {
        self.effect_emitter.as_ref()
    }

    /// Set a provider that supplies conversation history for prompts.
    pub fn set_conversation_context_provider(
        &mut self,
        provider: Arc<dyn ConversationContextProvider>,
    ) {
        self.conversation_context_provider = Some(provider);
    }

    /// The host-configured client for this call, or `None` to use the function's own.
    ///
    /// A broken configuration fails the call. Falling back would send the prompt to a provider
    /// the operator did not choose.
    async fn resolve_client(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
    ) -> Result<Option<LlmClientSpec>> {
        match &self.llm_client_resolver {
            Some(resolver) => resolver.resolve(scope, function_name).await,
            None => Ok(None),
        }
    }

    /// Add host-built arguments to the ones the function declares a parameter for.
    fn add_host_args(
        &self,
        function_name: &str,
        args: Value,
        context: PromptContext,
    ) -> Result<serde_json::Map<String, Value>> {
        let Value::Object(mut args) = args else {
            return Err(BamlRtError::InvalidArgument(
                "Expected JSON object".to_string(),
            ));
        };
        let host_args = [
            (
                CONVERSATION_TRANSCRIPT_TAG,
                context.conversation_transcript.map(Value::String),
            ),
            (
                TOOL_SCHEMA_PRELUDE_TAG,
                context
                    .tool_schema_prelude
                    .map(|prelude| Value::String(prelude.to_string())),
            ),
        ];
        for (name, value) in host_args {
            if self.engine.declares_param(function_name, name) {
                args.insert(name.to_string(), value.unwrap_or(Value::Null));
            }
        }
        // The step executor sends this to every phase function; a prompt may not need it.
        if !self
            .engine
            .declares_param(function_name, SESSION_CONTEXT_PARAM)
        {
            args.remove(SESSION_CONTEXT_PARAM);
        }
        Ok(args)
    }

    /// Bind the call, build its request, and let interceptors decide on it.
    async fn prepare_call(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
        args: Value,
        inputs: InvocationInputs<'_>,
    ) -> Result<PreparedCall> {
        let client = self.resolve_client(scope, function_name).await?;
        let args = self.add_host_args(function_name, args, inputs.prompt_context)?;
        let call = self
            .engine
            .bind(function_name, args, client.as_ref())
            .await?;
        let request = self.engine.preview_request(&call).await.map_err(|source| {
            BamlRtError::RequestBuildFailed {
                source: source.into(),
            }
        })?;
        let secret_keys_accessed = match &client {
            Some(client) => client.secret_keys_accessed.clone(),
            None => self.engine.declared_secret_keys(),
        };

        let mut collector = BamlLLMCollector::new(
            inputs.interceptor_registry.clone(),
            BamlFunctionId::parse(function_name),
        );
        if let Some(emitter) = &self.effect_emitter {
            collector.set_effect_emitter(Arc::clone(emitter));
        }
        let decision = intercept_llm_call_pre_execution(
            PendingLlmCall {
                request: &request,
                scope,
                function_name,
                client: client.as_ref(),
                secret_keys_accessed: &secret_keys_accessed,
                planning_step: inputs
                    .planning_step
                    .as_ref()
                    .map(|(plan_id, step_id)| (plan_id.as_str(), step_id.as_str())),
                agent_package: self.agent_package.as_deref(),
            },
            &inputs.interceptor_registry,
            self.effect_emitter.as_ref(),
            &collector,
            inputs.function_tool_manifest,
        )
        .await;
        match decision {
            Ok(InterceptorDecision::Allow | InterceptorDecision::RequireAuthorization(_)) => {
                Ok(PreparedCall::Send {
                    call: Box::new(call),
                    collector: Arc::new(collector),
                })
            }
            Ok(InterceptorDecision::Substitute(value)) => {
                collector
                    .complete_pending_effects(Outcome::Success, 0, None, Some(value.clone()))
                    .await;
                Ok(PreparedCall::Substituted(value))
            }
            Ok(InterceptorDecision::Block(msg)) => {
                collector
                    .complete_pending_effects(Outcome::Failure, 0, None, None)
                    .await;
                Err(BamlRtError::BamlRuntime(format!(
                    "LLM call blocked by interceptor: {msg}"
                )))
            }
            Err(e) => {
                collector
                    .complete_pending_effects(Outcome::Failure, 0, None, None)
                    .await;
                Err(e)
            }
        }
    }

    /// Execute a BAML function and parse the model's reply.
    ///
    /// Returns a completion handle when the model was called. The manager must complete it once
    /// the resulting tool or plan execution is over: that failing is part of the LLM call's
    /// outcome in the graph (invalid output from the LLM).
    pub async fn execute_function(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
        args: Value,
        inputs: InvocationInputs<'_>,
    ) -> Result<(Value, Option<LLMCompletionHandle>)> {
        tracing::debug!(function = function_name, args = ?args, "Executing BAML function");
        let start = Instant::now();
        let planner_metrics = planner_state_telemetry(&args);
        let (call, collector) = match self
            .prepare_call(scope, function_name, args, inputs)
            .await?
        {
            PreparedCall::Substituted(value) => return Ok((value, None)),
            PreparedCall::Send { call, collector } => (call, collector),
        };

        let max_attempts = self.parse_retry_policy.max_attempts.max(1);
        let mut attempt = 1;
        loop {
            tracing::debug!(
                function = function_name,
                context_id = %scope.context_id().as_str(),
                message_id = %scope.message_id().as_str(),
                task_id = %scope.task_id_opt().map(|id| id.as_str()).unwrap_or("none"),
                attempt,
                planner_hop = planner_metrics.is_some(),
                planner_args_bytes = planner_metrics.as_ref().map(|(bytes, _, _, _)| *bytes),
                planner_session_open = planner_metrics.as_ref().map(|(_, open, _, _)| *open),
                planner_last_tool_output_bytes = planner_metrics.as_ref().map(|(_, _, bytes, _)| *bytes),
                planner_last_status_token = planner_metrics
                    .as_ref()
                    .and_then(|(_, _, _, token)| token.clone()),
                "BAML call_function: start"
            );
            let attempt_start = Instant::now();
            let error = match self.engine.call(&call, collector.model_calls()).await {
                Ok(value) => {
                    tracing::debug!(
                        function = function_name,
                        hop_elapsed_ms = attempt_start.elapsed().as_millis() as u64,
                        elapsed_ms = start.elapsed().as_millis() as u64,
                        "BAML call_function: ok"
                    );
                    return Ok(self.completed(value, collector, start, scope));
                }
                Err(error) => error,
            };
            let CallError::Parse { raw_output, .. } = &error else {
                if let CallError::Failed(source) = &error {
                    log_baml_call_function_terminal_error(
                        function_name,
                        source,
                        attempt_start.elapsed().as_millis() as u64,
                        start.elapsed().as_millis() as u64,
                    );
                }
                return Err(fail_call(&collector, start, error).await);
            };
            if let Some(value) = self.salvage(function_name, raw_output).await {
                return Ok(self.completed(value, collector, start, scope));
            }
            if attempt >= max_attempts {
                return Err(fail_call(&collector, start, error).await);
            }
            let backoff_ms = self.parse_retry_policy.delay_ms * u64::from(attempt);
            attempt += 1;
            tracing::warn!(
                function = function_name,
                attempt,
                delay_ms = backoff_ms,
                "Parse failed, retrying BAML call"
            );
            sleep(Duration::from_millis(backoff_ms)).await;
        }
    }

    fn completed(
        &self,
        value: Value,
        collector: Arc<BamlLLMCollector>,
        start: Instant,
        scope: &context::RuntimeScope,
    ) -> (Value, Option<LLMCompletionHandle>) {
        let handle =
            BamlLLMCollector::completion_handle(collector, start, scope.clone(), value.clone());
        (value, Some(handle))
    }

    /// Normalize known enum mistakes in a reply that did not parse, then parse it again.
    async fn salvage(&self, function_name: &str, raw_output: &str) -> Option<Value> {
        // Salvage keeps one object, which would silently truncate a list.
        if raw_output.find('[') < raw_output.find('{') && raw_output.contains('[') {
            return None;
        }
        let salvaged = try_salvage_json_from_llm_content(raw_output)?;
        let value = match self
            .engine
            .parse(function_name, &salvaged.to_string())
            .await
        {
            Ok(value) => value,
            Err(e) => {
                tracing::debug!(function = function_name, error = %e, "Salvaged JSON did not parse");
                return None;
            }
        };
        tracing::warn!(
            function = function_name,
            "Recovered JSON from LLM text after a parse failure"
        );
        Some(value)
    }

    /// Open a streaming call. Interceptors see it before it is sent, like any other call.
    pub async fn execute_function_stream(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
        args: Value,
        inputs: InvocationInputs<'_>,
    ) -> Result<BamlStreamInvocation> {
        tracing::debug!(function = function_name, args = ?args, "Starting BAML stream");
        let start = Instant::now();
        let (call, collector) = match self
            .prepare_call(scope, function_name, args, inputs)
            .await?
        {
            PreparedCall::Substituted(value) => {
                return Ok(BamlStreamInvocation(StreamSource::Substituted(value)));
            }
            PreparedCall::Send { call, collector } => (call, collector),
        };
        match self.engine.stream(&call, collector.model_calls()).await {
            Ok(stream) => Ok(BamlStreamInvocation(StreamSource::Model {
                stream: Box::new(stream),
                collector,
                start,
                scope: scope.clone(),
            })),
            Err(error) => Err(fail_call(&collector, start, error).await),
        }
    }

    pub(crate) async fn provider_conversation_history_lines_for_llm(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
    ) -> Result<Vec<Value>> {
        let Some(provider) = self.conversation_context_provider.as_ref() else {
            return Ok(vec![]);
        };
        let projection_started = std::time::Instant::now();
        let turn = baml_rt_observability::turn::current_turn(scope.context_id());
        let payload = provider
            .conversation_history_json_for_llm(scope, function_name)
            .await?;
        baml_rt_observability::metrics::record_context_projection(
            self.agent_package.as_deref().unwrap_or("unknown"),
            turn,
            "history",
            projection_started.elapsed(),
        );
        let Some(payload) = payload else {
            return Ok(vec![]);
        };
        Ok(extract_conversation_array_from_payload(&payload))
    }

    /// Complete projected row list with durable identities for the step-executor delta.
    pub(crate) async fn provider_conversation_history_rows_for_delta(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
    ) -> Result<Vec<baml_rt_tools::prompt_projection::ProjectedConversationRow>> {
        let Some(provider) = self.conversation_context_provider.as_ref() else {
            return Ok(vec![]);
        };
        provider
            .conversation_history_rows_for_delta(scope, function_name)
            .await
    }

    /// Names of the LLM functions the program declares.
    pub fn list_functions(&self) -> Vec<String> {
        self.engine.function_names().map(str::to_string).collect()
    }
}

#[cfg(test)]
mod terminal_error_log_tests {
    use std::sync::{Arc, Mutex};

    use tracing::Level;
    use tracing_subscriber::{Layer, layer::SubscriberExt, util::SubscriberInitExt};

    use super::log_baml_call_function_terminal_error;

    #[test]
    fn baml_call_function_terminal_error_emits_error_level() {
        let seen: Arc<Mutex<Vec<Level>>> = Arc::new(Mutex::new(Vec::new()));
        struct Capture(Arc<Mutex<Vec<Level>>>);
        impl<S: tracing::Subscriber> Layer<S> for Capture {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _ctx: tracing_subscriber::layer::Context<'_, S>,
            ) {
                self.0.lock().expect("lock").push(*event.metadata().level());
            }
        }

        let _g = tracing_subscriber::registry()
            .with(Capture(Arc::clone(&seen)))
            .set_default();

        log_baml_call_function_terminal_error("TestFn", &"simulated failure", 1, 2);

        let levels = seen.lock().expect("lock");
        assert!(
            levels.contains(&Level::ERROR),
            "expected ERROR event, got {levels:?}"
        );
    }
}
