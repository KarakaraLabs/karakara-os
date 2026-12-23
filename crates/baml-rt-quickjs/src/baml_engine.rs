// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! The embedded BAML v1 engine: compiling, loading, argument binding, calls, streams and request
//! previews.
//!
//! This is the only module that names BAML v1 types. Three properties are set up here because
//! nothing downstream could restore them:
//!
//! - **No telemetry recording.** `PreparedRuntime::build` turns one on when `BOUNDARY_API_KEY` or
//!   `BAML_TELEMETRY` is in the process environment. We construct the engine with an explicit
//!   config that has none, so the environment cannot. Its program is private, so bytecode is
//!   decoded with `baml_artifact` rather than `bex_project::prepare_from_bytecode`.
//! - **No ambient host access.** BAML v1 is a full language with filesystem, process and socket
//!   operations. Agent BAML gets only a clock, randomness and outbound HTTP; everything else
//!   fails inside BAML. Host tools stay the only way to touch the host.
//! - **No process environment.** `env.X` in BAML reads the Runner's secret resolver.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, anyhow, bail};
use baml_rt_core::{BAML_BYTECODE_FILE, BamlRtError, Result, bus::LlmUsage};
use baml_rt_llm_config::LlmClientSpec;
use bex_project::{
    Bex, BexArgs, BexEngine, BexExternalValue, EngineError, FunctionCallContext,
    FunctionCallContextBuilder, HostKey, HostValueArc, HostValueKind, RuntimeError,
    WireFunctionParamTy, WireTy,
};
use dashmap::DashMap;
use serde_json::{Map, Value};
use sys_native::SysOpsExt;
use sys_ops::{
    IoSysOpsBuilder,
    io::{self, SysOpContext, SysOpOutput},
};
use sys_types::{CallId, CancellationToken, SapTy};
use tokio_util::sync::DropGuard;

use crate::llm_secrets::{LLM_SECRET_KEYS, LlmSecretResolver};

const PARSE_FAILED_CLASS: &str = "ai.errors.ParseFailed";
const MODEL_CALL_CLASS: &str = "ai.events.ModelCall";
const STREAM_DONE_CLASS: &str = "ai.stream.Done";
const TEST_MODEL_KEY: &str = "BAML_TEST_MODEL";
/// Root the builder compiles under. Fixed, so bytecode does not carry its temporary directory.
const BYTECODE_ROOT: &str = "/baml_src";

/// One request BAML made to a provider, reported after the response arrived.
#[derive(Debug, Clone)]
pub(crate) struct ModelCall {
    pub(crate) provider: String,
    pub(crate) model: Option<String>,
    pub(crate) usage: Option<LlmUsage>,
    pub(crate) duration_ms: u64,
    /// The request as sent. BAML redacts credentials before reporting it.
    pub(crate) request: Value,
    /// The whole event, for interceptors.
    pub(crate) event: Value,
}

/// Collects the [`ModelCall`]s of one invocation, across its retries.
#[derive(Debug, Default)]
pub(crate) struct ModelCallLog(Mutex<Vec<ModelCall>>);

impl ModelCallLog {
    pub(crate) fn calls(&self) -> Vec<ModelCall> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn push(&self, call: ModelCall) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
    }
}

/// The provider request a call would send, built without sending it or reading its credential.
#[derive(Debug, Clone)]
pub(crate) struct RequestPreview {
    pub(crate) method: String,
    pub(crate) url: String,
    pub(crate) body: Value,
}

/// Why a call failed. Only a parse failure is worth asking the model again.
#[derive(Debug)]
pub(crate) enum CallError {
    Parse { raw_output: String, message: String },
    Failed(anyhow::Error),
}

/// A function with its arguments decoded against their declared types and its client built.
pub(crate) struct BoundCall {
    function: String,
    args: HashMap<String, BexExternalValue>,
    client: Option<BexExternalValue>,
}

struct Param {
    name: String,
    nullable: bool,
    has_default: bool,
}

/// Routes BAML callbacks to the log of the invocation that installed them.
#[derive(Default)]
struct EventRoutes {
    next_key: AtomicU64,
    logs: DashMap<u64, Arc<ModelCallLog>>,
}

/// Keeps a callback routed for as long as the invocation lives.
struct EventRoute {
    routes: Arc<EventRoutes>,
    key: HostKey,
}

impl Drop for EventRoute {
    fn drop(&mut self) {
        self.routes.logs.remove(&self.key.get());
    }
}

impl EventRoutes {
    fn install(self: &Arc<Self>, log: Arc<ModelCallLog>) -> EventRoute {
        let key = HostKey::new(self.next_key.fetch_add(1, Ordering::Relaxed) + 1)
            .expect("keys start at 1");
        self.logs.insert(key.get(), log);
        EventRoute {
            routes: Arc::clone(self),
            key,
        }
    }
}

impl EventRoute {
    fn callback(&self) -> BexExternalValue {
        BexExternalValue::HostCallable {
            handle: HostValueArc::new(self.key, HostValueKind::Callable),
            params: Box::new([WireFunctionParamTy::required(None, WireTy::unknown())]),
            ret: Box::new(WireTy::null()),
            throws: Box::new(WireTy::never()),
        }
    }
}

struct HostCallbacks(Arc<EventRoutes>);

impl io::IoNamespaceHost for HostCallbacks {
    fn _call_host_value(
        &self,
        _heap: &Arc<bex_heap::BexHeap>,
        _call: CallId,
        handle: BexExternalValue,
        args: Vec<BexExternalValue>,
        _ret: SapTy,
        _throws: SapTy,
        _ctx: &SysOpContext,
    ) -> SysOpOutput<BexExternalValue> {
        let key = match &handle {
            BexExternalValue::HostCallable { handle, .. } | BexExternalValue::HostValue(handle) => {
                handle.key.get()
            }
            _ => return SysOpOutput::ok(BexExternalValue::Null),
        };
        // Positional arguments arrive as one array, named ones as a second map.
        if let Some(log) = self.0.logs.get(&key)
            && let Some(BexExternalValue::Array { items, .. }) = args.into_iter().next()
            && let Some(event) = items.into_iter().next()
            && let Some(call) = model_call(event)
        {
            log.push(call);
        }
        SysOpOutput::ok(BexExternalValue::Null)
    }
}

/// Serves BAML's `env.X` from the Runner's secret resolver, never the process environment.
///
/// Only the keys a program names in its own source are served. BAML falls back to a provider's
/// usual key when a client omits `api_key`; refusing that keeps `secret_keys_accessed` complete.
struct HostEnv {
    resolver: RwLock<Option<Arc<dyn LlmSecretResolver>>>,
    referenced_keys: Vec<&'static str>,
}

impl HostEnv {
    fn get(&self, key: &str) -> Option<String> {
        if key == TEST_MODEL_KEY {
            return Some(baml_rt_llm_config::test_model_default());
        }
        if !self.referenced_keys.contains(&key) {
            tracing::warn!(
                key,
                "BAML read a variable the host does not provide; only LLM API keys that the BAML \
                 source names as `env.KEY` are available"
            );
            return None;
        }
        let resolver = self.resolver.read().unwrap_or_else(PoisonError::into_inner);
        let (value, _) = resolver.as_ref()?.resolve_llm_api_key("default", key)?;
        Some(value)
    }

    fn registered_key(&self, key: &str) -> Option<String> {
        let resolver = self.resolver.read().unwrap_or_else(PoisonError::into_inner);
        let (_, registered) = resolver.as_ref()?.resolve_llm_api_key("default", key)?;
        Some(registered)
    }
}

struct EnvOps(Arc<HostEnv>);

impl io::IoNamespaceEnv for EnvOps {
    fn get(
        &self,
        _heap: &Arc<bex_heap::BexHeap>,
        _call: CallId,
        key: String,
        _ctx: &SysOpContext,
    ) -> SysOpOutput<Option<String>> {
        SysOpOutput::ok(self.0.get(&key))
    }
}

/// The operations agent BAML may perform. The builder denies everything it is not given.
fn host_sys_ops(env: Arc<HostEnv>, routes: Arc<EventRoutes>) -> io::SysOps {
    let native = io::SysOps::native();
    let mut ops = IoSysOpsBuilder::new()
        .with_env_instance(Arc::new(EnvOps(env)))
        .with_host_instance(Arc::new(HostCallbacks(routes)))
        .build();
    // Outbound requests and reading their responses. Not `bind`/`serve`, and not `_fetch`,
    // which no LLM client uses.
    ops.baml_http__send = native.baml_http__send;
    ops.baml_http__send_sse = native.baml_http__send_sse;
    ops.baml_http__responsebody_text = native.baml_http__responsebody_text;
    ops.baml_http__responsebody_bytes = native.baml_http__responsebody_bytes;
    ops.baml_http__ssestate_next = native.baml_http__ssestate_next;
    ops.baml_http__ssestate_close = native.baml_http__ssestate_close;
    ops.baml_time_instant_now = native.baml_time_instant_now;
    ops.baml_sys__sleep = native.baml_sys__sleep; // Backoff between provider retries.
    ops.baml_time_system_timezone = native.baml_time_system_timezone;
    ops.baml_time__tz_offset_at = native.baml_time__tz_offset_at;
    ops.baml_time__tz_to_instant = native.baml_time__tz_to_instant;
    ops.baml_random_systemrandom__random = native.baml_random_systemrandom__random;
    ops.baml_random_systemrandom__random_int = native.baml_random_systemrandom__random_int;
    ops
}

/// A loaded BAML program.
pub(crate) struct BamlEngine {
    engine: Arc<BexEngine>,
    env: Arc<HostEnv>,
    routes: Arc<EventRoutes>,
    functions: BTreeMap<String, Vec<Param>>,
}

impl BamlEngine {
    /// Load the program of the extracted Agent Artifact at `root`: its bytecode when it has any,
    /// otherwise its `baml_src/`.
    ///
    /// Bytecode this build cannot decode (another BAML version, or a damaged file) is not an
    /// error: the source beside it is what the Agent's identity covers, so it is compiled instead.
    pub(crate) fn load_dir(root: &Path) -> anyhow::Result<Self> {
        let baml_src_dir = root.join("baml_src");
        let mut files = BTreeMap::new();
        collect_baml_files(&baml_src_dir, &mut files)?;
        let program = match read_bytecode(&root.join(BAML_BYTECODE_FILE))? {
            Some(program) => program,
            None => compile(&baml_src_dir, &files)?,
        };
        Self::start(program, &files)
    }

    /// Compile in-memory sources. `root` only names the project in diagnostics.
    pub(crate) fn load(root: &Path, files: &BTreeMap<PathBuf, String>) -> anyhow::Result<Self> {
        Self::start(compile(root, files)?, files)
    }

    /// Start `program`. `files` are its sources, which name the environment keys it may read.
    fn start(
        program: bex_project::Program,
        files: &BTreeMap<PathBuf, String>,
    ) -> anyhow::Result<Self> {
        let env = Arc::new(HostEnv {
            resolver: RwLock::default(),
            referenced_keys: LLM_SECRET_KEYS
                .iter()
                .copied()
                .filter(|key| files.values().any(|source| references_env(source, key)))
                .collect(),
        });
        let routes = Arc::new(EventRoutes::default());
        let ops = host_sys_ops(Arc::clone(&env), Arc::clone(&routes));
        let config = bex_engine::EngineConfig {
            runtime_compiler: Some(bex_project::runtime_compiler()),
            recording: None,
            ..Default::default()
        };
        let engine = Arc::new(
            BexEngine::new_with_config(program, Arc::new(ops), Vec::new(), config)
                .map_err(anyhow::Error::new)?,
        );

        let mut functions = BTreeMap::new();
        for function in engine.user_functions() {
            // Companions such as `F@stream` are reached through `F`.
            if !function.is_llm || function.display_name.contains('@') {
                continue;
            }
            let params = engine
                .function_params(&function.display_name)
                .map_err(anyhow::Error::new)?
                .into_iter()
                .map(|(name, ty, has_default)| Param {
                    name: name.to_string(),
                    nullable: ty.is_nullable_union() || ty.is_null(),
                    has_default,
                })
                .collect();
            functions.insert(function.display_name, params);
        }
        Ok(Self {
            engine,
            env,
            routes,
            functions,
        })
    }

    pub(crate) fn set_secret_resolver(&self, resolver: Arc<dyn LlmSecretResolver>) {
        *self
            .env
            .resolver
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(resolver);
    }

    pub(crate) fn function_names(&self) -> impl Iterator<Item = &str> {
        self.functions.keys().map(String::as_str)
    }

    pub(crate) fn declares_param(&self, function: &str, param: &str) -> bool {
        self.functions
            .get(function)
            .is_some_and(|params| params.iter().any(|p| p.name == param))
    }

    /// Registered names of the LLM keys the program's own clients can read.
    pub(crate) fn declared_secret_keys(&self) -> Vec<String> {
        self.env
            .referenced_keys
            .iter()
            .filter_map(|key| self.env.registered_key(key))
            .collect()
    }

    /// Whether BAML is recording telemetry. Always false; exists so a test can assert it.
    pub(crate) fn is_recording_telemetry(&self) -> bool {
        self.engine.telemetry_recording_id().is_some()
    }

    /// Decode `args` against the function's parameters and build its client.
    ///
    /// An absent nullable argument is null, because `JSON.stringify` drops `undefined` fields.
    /// Any other missing argument, and any the function does not declare, is an error.
    pub(crate) async fn bind(
        &self,
        function: &str,
        mut args: Map<String, Value>,
        client: Option<&LlmClientSpec>,
    ) -> Result<BoundCall> {
        let params = self
            .functions
            .get(function)
            .ok_or_else(|| BamlRtError::FunctionNotFound(function.to_string()))?;
        for param in params {
            if param.nullable && !param.has_default && !args.contains_key(&param.name) {
                args.insert(param.name.clone(), Value::Null);
            }
        }
        let args = self.decode(function, args).await.map_err(|e| {
            BamlRtError::InvalidArgument(format!("BAML function '{function}': {e:#}"))
        })?;
        let client = match client {
            Some(spec) => Some(self.build_client(spec).await.map_err(|source| {
                BamlRtError::LlmClientBuild {
                    source: source.context(format!("LLM client '{}'", spec.name)),
                }
            })?),
            None => None,
        };
        Ok(BoundCall {
            function: function.to_string(),
            args,
            client,
        })
    }

    /// Build the provider request without sending it.
    pub(crate) async fn preview_request(&self, call: &BoundCall) -> anyhow::Result<RequestPreview> {
        let companion = format!("{}@build_request", call.function);
        let value = self
            .run(&companion, call.arguments(None), call_context(None))
            .await
            .map_err(anyhow::Error::new)?;
        let mut request = to_json(value)?;
        let mut take = |field: &str| match request.get_mut(field).map(Value::take) {
            Some(Value::String(text)) => Ok(text),
            other => Err(anyhow!("request field `{field}` is {other:?}")),
        };
        let (method, url, body) = (take("method")?, take("url")?, take("body")?);
        Ok(RequestPreview {
            method,
            url,
            body: serde_json::from_str(&body).unwrap_or(Value::String(body)),
        })
    }

    /// Call the model and parse its reply. Dropping the future cancels the request.
    pub(crate) async fn call(
        &self,
        call: &BoundCall,
        log: &Arc<ModelCallLog>,
    ) -> std::result::Result<Value, CallError> {
        let route = self.routes.install(Arc::clone(log));
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let value = self
            .run(
                &call.function,
                call.arguments(Some(&route)),
                call_context(Some(cancel)),
            )
            .await
            .map_err(CallError::from)?;
        to_json(value).map_err(CallError::Failed)
    }

    /// Parse text against the function's return type, without calling the model.
    pub(crate) async fn parse(&self, function: &str, text: &str) -> anyhow::Result<Value> {
        let args = HashMap::from([("json".to_string(), BexExternalValue::String(text.into()))]);
        let value = self
            .run(&format!("{function}@parse"), args, call_context(None))
            .await
            .map_err(anyhow::Error::new)?;
        to_json(value)
    }

    /// Open a streaming call. Dropping the stream cancels the request.
    pub(crate) async fn stream(
        &self,
        call: &BoundCall,
        log: &Arc<ModelCallLog>,
    ) -> std::result::Result<BamlStream, CallError> {
        let route = self.routes.install(Arc::clone(log));
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        let handle = self
            .run(
                &format!("{}@stream", call.function),
                call.arguments(Some(&route)),
                call_context(Some(cancel.clone())),
            )
            .await
            .map_err(CallError::from)?;
        Ok(BamlStream {
            engine: Arc::clone(&self.engine),
            handle,
            cancel,
            _cancel_on_drop: guard,
            _route: route,
        })
    }

    async fn build_client(&self, spec: &LlmClientSpec) -> anyhow::Result<BexExternalValue> {
        let args = self
            .decode(spec.constructor(), spec.arguments.clone())
            .await?;
        let client = self
            .run(spec.constructor(), args, call_context(None))
            .await
            .map_err(anyhow::Error::new)?;
        let Some(max_attempts) = spec.max_attempts else {
            return Ok(client);
        };
        let args = HashMap::from([
            ("inner".to_string(), client),
            (
                "max_attempts".to_string(),
                BexExternalValue::Int(i64::from(max_attempts)),
            ),
        ]);
        self.run("ai.clients.Retry.new", args, call_context(None))
            .await
            .map_err(anyhow::Error::new)
    }

    async fn decode(
        &self,
        function: &str,
        args: Map<String, Value>,
    ) -> anyhow::Result<HashMap<String, BexExternalValue>> {
        let json = Value::Object(args).to_string();
        self.engine
            .json_arguments(function, &json, |type_args| {
                FunctionCallContextBuilder::new(CallId::next())
                    .with_type_args(type_args)
                    .build()
            })
            .await
            .map_err(anyhow::Error::new)
    }

    async fn run(
        &self,
        function: &str,
        args: HashMap<String, BexExternalValue>,
        ctx: FunctionCallContext,
    ) -> std::result::Result<BexExternalValue, RuntimeError> {
        run(&self.engine, function, args, ctx).await
    }
}

/// An open streaming call.
pub(crate) struct BamlStream {
    engine: Arc<BexEngine>,
    handle: BexExternalValue,
    cancel: CancellationToken,
    _cancel_on_drop: DropGuard,
    _route: EventRoute,
}

impl BamlStream {
    /// The next partial value, or `None` once the reply is complete.
    pub(crate) async fn next(&mut self) -> std::result::Result<Option<Value>, CallError> {
        let value = self.method("ai.stream.Stream.next").await?;
        if matches!(&value, BexExternalValue::Instance { class_name, .. } if class_name == STREAM_DONE_CLASS)
        {
            return Ok(None);
        }
        to_json(value).map(Some).map_err(CallError::Failed)
    }

    /// The complete reply, parsed against the function's return type.
    pub(crate) async fn finish(self) -> std::result::Result<Value, CallError> {
        let value = self.method("ai.stream.Stream.final").await?;
        to_json(value).map_err(CallError::Failed)
    }

    async fn method(&self, name: &str) -> std::result::Result<BexExternalValue, CallError> {
        let args = HashMap::from([("self".to_string(), self.handle.clone())]);
        run(
            &self.engine,
            name,
            args,
            call_context(Some(self.cancel.clone())),
        )
        .await
        .map(BexExternalValue::into_host_value)
        .map_err(CallError::from)
    }
}

impl BoundCall {
    fn arguments(&self, route: Option<&EventRoute>) -> HashMap<String, BexExternalValue> {
        let mut args = self.args.clone();
        if let Some(client) = &self.client {
            args.insert("client".to_string(), client.clone());
        }
        if let Some(route) = route {
            args.insert("on_event".to_string(), route.callback());
        }
        args
    }
}

impl From<RuntimeError> for CallError {
    fn from(error: RuntimeError) -> Self {
        if let RuntimeError::Engine(EngineError::UnhandledThrow { value, .. }) = &error
            // A throw reaches the host wrapped in the function's error union.
            && let BexExternalValue::Instance {
                class_name, fields, ..
            } = value.as_ref().clone().into_host_value()
            && class_name == PARSE_FAILED_CLASS
        {
            let raw_output = match fields.get("raw_output").cloned().map(to_json) {
                Some(Ok(Value::String(text))) => text,
                _ => String::new(),
            };
            return Self::Parse {
                raw_output,
                message: error.to_string(),
            };
        }
        Self::Failed(anyhow::Error::new(error))
    }
}

async fn run(
    engine: &Arc<BexEngine>,
    function: &str,
    args: HashMap<String, BexExternalValue>,
    ctx: FunctionCallContext,
) -> std::result::Result<BexExternalValue, RuntimeError> {
    let args = args.iter().map(|(k, v)| (k.as_str(), v.clone()));
    let args = BexArgs::from(args.collect::<HashMap<&str, BexExternalValue>>());
    Bex::call_function(Arc::clone(engine), function, args, ctx)
        .await
        .map(BexExternalValue::into_host_value)
}

fn call_context(cancel: Option<CancellationToken>) -> FunctionCallContext {
    let builder = FunctionCallContextBuilder::new(CallId::next());
    match cancel {
        Some(cancel) => builder.with_cancel_token(cancel).build(),
        None => builder.build(),
    }
}

fn collect_baml_files(dir: &Path, files: &mut BTreeMap<PathBuf, String>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_baml_files(&path, files)?;
        } else if path.extension().is_some_and(|ext| ext == "baml") {
            let source = std::fs::read_to_string(&path)
                .with_context(|| format!("read {}", path.display()))?;
            files.insert(path, source);
        }
    }
    Ok(())
}

/// Compile every `.baml` file under `baml_src_dir` to the bytecode [`BamlEngine::load_dir`] reads.
pub(crate) fn compile_bytecode(baml_src_dir: &Path) -> anyhow::Result<Vec<u8>> {
    let mut files = BTreeMap::new();
    collect_baml_files(baml_src_dir, &mut files)?;
    let root = Path::new(BYTECODE_ROOT);
    let files = files
        .into_iter()
        .map(|(path, source)| Ok((root.join(path.strip_prefix(baml_src_dir)?), source)))
        .collect::<anyhow::Result<_>>()?;
    let program = compile(root, &files)?;
    baml_artifact::encode(baml_artifact::ArtifactKind::Program, &program)
        .map_err(anyhow::Error::new)
}

/// Read precompiled bytecode. `None` means the caller must compile the source.
fn read_bytecode(path: &Path) -> anyhow::Result<Option<bex_project::Program>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    match baml_artifact::decode(baml_artifact::ArtifactKind::Program, &bytes) {
        Ok(program) => Ok(Some(program)),
        Err(error) => {
            tracing::warn!(
                event = "baml_bytecode_unusable",
                path = %path.display(),
                %error,
                "precompiled BAML bytecode is unusable; compiling baml_src instead. Rebuild the \
                 Agent Artifact to restore fast loading"
            );
            Ok(None)
        }
    }
}

fn compile(root: &Path, files: &BTreeMap<PathBuf, String>) -> anyhow::Result<bex_project::Program> {
    let mut db = baml_db::ProjectDatabase::new();
    db.ensure_stdlib_sources();
    let source_root = db
        .add_source_root(baml_db::SourceRootSpec::new(
            root,
            baml_base::SourceRootKind::Workspace,
        ))
        .map_err(anyhow::Error::new)?;
    db.add_or_update_files_in(
        source_root,
        files
            .iter()
            .map(|(path, source)| (path.as_path(), source.as_str())),
    )
    .map_err(anyhow::Error::new)?;

    let diagnostics = baml_db::ProjectDiagnostics::collect(&db);
    let world = match baml_db::CheckedWorld::check(&diagnostics, source_root) {
        Ok(world) => world,
        Err(refused) => {
            let all = baml_compiler2_hir::compiler2_all_files(&db);
            let sources = all
                .iter()
                .map(|file| (file.file_id(&db), file.text(&db).clone()))
                .collect();
            let paths = all
                .iter()
                .map(|file| (file.file_id(&db), db.file_location(*file).to_path_buf()))
                .collect();
            bail!(
                "{}",
                baml_compiler_diagnostics::render::render_diagnostics(
                    refused.errors(),
                    &sources,
                    &paths,
                    &baml_compiler_diagnostics::render::RenderConfig::agent(),
                )
            );
        }
    };
    world
        .compile(baml_compiler2_emit::OptLevel::Two)
        .map_err(anyhow::Error::new)
}

/// Whether `source` contains `env.<key>` as a whole identifier.
fn references_env(source: &str, key: &str) -> bool {
    source
        .match_indices(&format!("env.{key}"))
        .any(|(at, found)| {
            !source[at + found.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn model_call(event: BexExternalValue) -> Option<ModelCall> {
    let event = event.into_host_value();
    let BexExternalValue::Instance { class_name, .. } = &event else {
        return None;
    };
    if class_name != MODEL_CALL_CLASS {
        return None;
    }
    let event = match to_json(event) {
        Ok(event) => event,
        Err(error) => {
            tracing::warn!(%error, "BAML model-call event could not be read; usage is lost");
            return None;
        }
    };
    let text = |pointer: &str| {
        event
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    Some(ModelCall {
        provider: text("/resolved_model/provider")?,
        model: text("/resolved_model/model"),
        usage: event.get("usage").and_then(usage),
        duration_ms: event
            .pointer("/timing/duration/_nanoseconds")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            / 1_000_000,
        request: event.get("http_request").cloned().unwrap_or(Value::Null),
        event,
    })
}

fn usage(usage: &Value) -> Option<LlmUsage> {
    let tokens = |field: &str| usage.get(field).and_then(Value::as_u64);
    let (prompt_tokens, completion_tokens) = (tokens("input_tokens")?, tokens("output_tokens")?);
    Some(LlmUsage::Known {
        prompt_tokens,
        completion_tokens,
        total_tokens: prompt_tokens.saturating_add(completion_tokens),
        cached_input_tokens: tokens("cached_input_tokens"),
    })
}

/// Convert a BAML value to JSON. Class instances become objects, enum variants their name.
fn to_json(value: BexExternalValue) -> anyhow::Result<Value> {
    Ok(match value {
        BexExternalValue::Union { value, .. } => to_json(*value)?,
        BexExternalValue::Null => Value::Null,
        BexExternalValue::Bool(b) => Value::Bool(b),
        BexExternalValue::Int(i) => Value::from(i),
        BexExternalValue::Bigint(i) => serde_json::from_str(&i.to_string())?,
        BexExternalValue::Float(f) => {
            serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)
        }
        BexExternalValue::String(s) => Value::String(s.to_string()),
        BexExternalValue::Array { items, .. } | BexExternalValue::Tuple { items, .. } => {
            Value::Array(
                items
                    .into_iter()
                    .map(to_json)
                    .collect::<anyhow::Result<_>>()?,
            )
        }
        BexExternalValue::Map {
            entries: fields, ..
        }
        | BexExternalValue::Instance { fields, .. } => Value::Object(
            fields
                .into_iter()
                .map(|(name, value)| Ok((name, to_json(value)?)))
                .collect::<anyhow::Result<_>>()?,
        ),
        BexExternalValue::Variant { variant_name, .. } => Value::String(variant_name),
        other => bail!("BAML value has no JSON form: {}", other.type_name()),
    })
}
