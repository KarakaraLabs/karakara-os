// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Authority E2E for Choreography: an Agent emits a typed domain event through
//! `system/emit_event` and subscribed Agents react, all through a live runner
//! process with deterministic fixture agents (no LLM).

#[allow(dead_code, unused_imports)]
mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    str::FromStr,
    time::{Duration, Instant},
};

use baml_rt_core::ids::{ContextId, ExternalId, MessageId, TaskId};
use baml_rt_repository::{
    commands::{PublishCommand, PublishOrigin, PublishResult},
    entry::ChangeRationale,
    ids::AgentName,
    package::source_bundle_from_tar_gz,
};
use common::{TempFileCleanup, e2e_secs_ci_or_local, e2e_serial_gate};
use reqwest::StatusCode;
use serde_json::{Value, json};
use test_support::common::{
    agent_fixture, build_agent_package_archive_to_temp, chunks_from_responses,
    ensure_fixture_runtime_types, message_texts_from_chunks, reserve_ephemeral_addr,
    send_stream_request_with_task,
};
use tokio::time::sleep;

const TEST_RUNNER_TOKEN: &str = "test-runner-token-choreography";
const EMITTER: &str = "choreography-emitter";
const SUBSCRIBER: &str = "choreography-subscriber";
/// A second subscriber to the probe schema that rejects or fails on demand.
const FLAKY_SUBSCRIBER: &str = "choreography-flaky-subscriber";
/// Answers a chain or ping event with another event, emitted from a `withTask` unit.
const RELAY: &str = "choreography-relay";
const PROBE_SCHEMA: &str = "choreography.probe.v1";
/// The relay answers it with the probe schema: emitter → relay → subscriber.
const CHAIN_SCHEMA: &str = "choreography.chain.v1";
/// The relay answers it with a pong, which the emitter answers with another ping.
const PING_SCHEMA: &str = "choreography.ping.v1";
/// Long enough that only the emit wake-up, never the periodic sweep, can deliver in time.
const LONG_POLL_INTERVAL_SECS: u64 = 3600;
/// The shortest sweep the runner accepts, for tests that watch a delivery being retried.
const RETRY_SWEEP_INTERVAL_SECS: u64 = 1;

/// On-disk state a runner keeps across restarts.
struct RunnerDirs {
    repository_dir: PathBuf,
    state_dir: PathBuf,
}

impl RunnerDirs {
    fn new() -> Self {
        let unique = format!("{}-{}", std::process::id(), uuid::Uuid::new_v4());
        let repository_dir =
            std::env::temp_dir().join(format!("choreography-runner-repository-{unique}"));
        let state_dir = std::env::temp_dir().join(format!("choreography-runner-state-{unique}"));
        fs::create_dir_all(&repository_dir).expect("create temp repository dir");
        fs::create_dir_all(&state_dir).expect("create temp state dir");
        Self {
            repository_dir,
            state_dir,
        }
    }
}

impl Drop for RunnerDirs {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.repository_dir);
        let _ = fs::remove_dir_all(&self.state_dir);
    }
}

struct RunningRunnerProcess {
    base_url: String,
    child: Child,
    log_path: PathBuf,
}

impl RunningRunnerProcess {
    async fn start(dirs: &RunnerDirs, event_poll_interval_secs: u64) -> Self {
        Self::start_with_max_hops(dirs, event_poll_interval_secs, None).await
    }

    /// [`Self::start`] with `--max-hops` set, or the runner's default when `None`.
    async fn start_with_max_hops(
        dirs: &RunnerDirs,
        event_poll_interval_secs: u64,
        max_hops: Option<u32>,
    ) -> Self {
        let addr = reserve_ephemeral_addr("127.0.0.1");
        let base_url = format!("http://{addr}");
        let log_path = std::env::temp_dir().join(format!(
            "choreography-runner-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let stdout = fs::File::create(&log_path).expect("create runner log");
        let stderr = stdout.try_clone().expect("clone runner log handle");

        let mut command = Command::new(env!("CARGO_BIN_EXE_baml-agent-runner"));
        command
            // Hermetic subprocess: these tests need no workspace secrets or config.
            .current_dir(&dirs.state_dir)
            .arg("--serve-http")
            .arg(addr.to_string())
            .arg("--repository-url")
            .arg(format!("http://{addr}/repository"))
            .arg("--repository-dir")
            .arg(&dirs.repository_dir)
            .arg("--state-dir")
            .arg(&dirs.state_dir)
            .arg("--provenance-db")
            .arg(":memory:")
            .arg("--runner-token")
            .arg(TEST_RUNNER_TOKEN)
            .arg("--event-poll-interval-secs")
            .arg(event_poll_interval_secs.to_string())
            .args(max_hops.map(|max_hops| format!("--max-hops={max_hops}")))
            .env(
                "RUST_LOG",
                "info,baml_rt_provenance=warn,baml_rt_core::bus=warn",
            )
            .env_remove("BAML_FNOX_CONFIG")
            .env_remove("OPENROUTER_API_KEY")
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr));

        let mut child = command.spawn().expect("spawn baml-agent-runner");
        let client = reqwest::Client::new();
        let agents_url = format!("{base_url}/agents");
        let readiness_deadline =
            Instant::now() + Duration::from_secs(e2e_secs_ci_or_local(480, 60));
        while Instant::now() < readiness_deadline {
            if let Some(status) = child.try_wait().expect("poll runner process") {
                let log = fs::read_to_string(&log_path).unwrap_or_else(|_| "<unreadable>".into());
                panic!("runner exited before serving HTTP (status: {status}). Log:\n{log}");
            }
            if let Ok(response) = client.get(&agents_url).send().await
                && response.status().is_success()
            {
                return Self {
                    base_url,
                    child,
                    log_path,
                };
            }
            sleep(Duration::from_millis(200)).await;
        }

        let log = fs::read_to_string(&log_path).unwrap_or_else(|_| "<unreadable>".into());
        let _ = child.kill();
        let _ = child.wait();
        panic!("runner did not become ready. Log:\n{log}");
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log_path).unwrap_or_else(|_| "<unreadable>".into())
    }

    /// Kill the process without any graceful shutdown, as a crash would.
    fn kill(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for RunningRunnerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.log_path);
    }
}

async fn build_fixture(name: &str) -> (PathBuf, TempFileCleanup) {
    let path = build_agent_package_archive_to_temp(agent_fixture(name), name).await;
    (path.clone(), TempFileCleanup::new(path))
}

async fn publish_and_deploy_fixture(client: &reqwest::Client, base_url: &str, tar_path: &Path) {
    let bytes = fs::read(tar_path).expect("read package tar");
    let (_, source) =
        source_bundle_from_tar_gz(&bytes).expect("parse package as repository source bundle");
    let name_str = source.manifest.name().expect("manifest name in package");
    let cmd = PublishCommand {
        name: AgentName::from_str(name_str).expect("valid AgentName"),
        source,
        rationale: ChangeRationale::new("runner_choreography_test").expect("non-empty rationale"),
        origin: PublishOrigin::Original,
    };
    let resp = client
        .post(format!("{base_url}/repository/publish"))
        .header("X-Runner-Token", TEST_RUNNER_TOKEN)
        .json(&cmd)
        .send()
        .await
        .expect("POST /repository/publish");
    if !resp.status().is_success() {
        panic!("publish failed: {}", resp.text().await.unwrap_or_default());
    }
    let result: PublishResult = resp.json().await.expect("PublishResult JSON");
    let deploy_resp = client
        .post(format!("{base_url}/deploy"))
        .header("X-Runner-Token", TEST_RUNNER_TOKEN)
        .json(&json!({ "hash": result.hash.to_string() }))
        .send()
        .await
        .expect("POST /deploy");
    if !deploy_resp.status().is_success() {
        panic!(
            "deploy failed: {}",
            deploy_resp.text().await.unwrap_or_default()
        );
    }
}

/// Turn the Karakara Gate on in enforce mode for every agent.
async fn enforce_karakara_gate(client: &reqwest::Client, base_url: &str) {
    let resp = client
        .put(format!("{base_url}/config/karakara"))
        .header("X-Runner-Token", TEST_RUNNER_TOKEN)
        .json(&json!({ "enabled": true, "mode": "enforce" }))
        .send()
        .await
        .expect("PUT /config/karakara");
    assert!(
        resp.status().is_success(),
        "enabling the enforced gate failed: {} {}",
        resp.status(),
        resp.text().await.unwrap_or_default()
    );
}

/// Send one chat message to `agent_package` and return the message texts of its turn.
async fn send_chat(
    client: &reqwest::Client,
    base_url: &str,
    agent_package: &str,
    context_id: &ContextId,
    message_id: &str,
    text: &str,
) -> Vec<String> {
    let task_id = TaskId::for_live_stream(
        context_id,
        &MessageId::from_external(ExternalId::new(message_id.to_string())),
    );
    let request = send_stream_request_with_task(
        message_id,
        text,
        &format!("corr-1735720000000-{}", message_id.len()),
        Some(context_id.clone()),
        Some(task_id),
    );
    let response = client
        .post(format!("{base_url}/agents/{agent_package}/a2a"))
        .json(&request)
        .send()
        .await
        .expect("POST agent a2a");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert!(
        status.is_success(),
        "{agent_package} a2a failed: {status} {body}"
    );
    let responses =
        baml_rt_core::parse_a2a_sse_json_rpc_chunks(&body).expect("valid A2A SSE response");
    message_texts_from_chunks(&chunks_from_responses(&responses))
}

/// Send one command (`emit ...` or `discover ...`) to the emitter fixture; returns its reply.
async fn send_to_emitter(
    client: &reqwest::Client,
    base_url: &str,
    context_id: &ContextId,
    message_id: &str,
    command: &str,
) -> String {
    let texts = send_chat(client, base_url, EMITTER, context_id, message_id, command).await;
    texts
        .iter()
        .find(|text| {
            ["emitted ", "emit failed", "discovered ", "discover failed"]
                .iter()
                .any(|prefix| text.starts_with(prefix))
        })
        .cloned()
        .unwrap_or_else(|| panic!("emitter reply missing from stream: {texts:?}"))
}

fn emitted_event_id(reply: &str) -> &str {
    let rest = reply
        .split("eventId=")
        .nth(1)
        .unwrap_or_else(|| panic!("reply carries no eventId: {reply}"));
    rest.split_whitespace().next().unwrap_or_default()
}

/// Full conversation history of a Context as the operator API returns it.
async fn conversation_history(
    client: &reqwest::Client,
    base_url: &str,
    context_id: &ContextId,
) -> Value {
    let response = client
        .get(format!(
            "{base_url}/contexts/{context_id}/conversation-history"
        ))
        .query(&[("profile", "full"), ("limit", "500")])
        .send()
        .await
        .expect("GET conversation-history");
    if response.status() != StatusCode::OK {
        return Value::Null;
    }
    response.json().await.unwrap_or(Value::Null)
}

fn history_contents(history: &Value) -> impl Iterator<Item = &Value> {
    history
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("content"))
}

/// Operational rows of `kind` in the Context's history, oldest first.
fn operational_rows<'a>(history: &'a Value, kind: &str) -> Vec<&'a Value> {
    history
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.pointer("/content/kind").and_then(Value::as_str) == Some(kind))
        .collect()
}

/// String at `pointer` in a history item; panics with the item when it is missing.
fn row_str<'a>(row: &'a Value, pointer: &str) -> &'a str {
    row.pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("history row carries no `{pointer}`: {row}"))
}

/// The row recording that `agent_package` emitted an event at hop `hop_count`.
fn emission_row<'a>(history: &'a Value, agent_package: &str, hop_count: u64) -> &'a Value {
    let rows = operational_rows(history, "agent_event_emitted")
        .into_iter()
        .filter(|row| {
            row.pointer("/content/agent_package")
                .and_then(Value::as_str)
                == Some(agent_package)
                && row.pointer("/content/hop_count").and_then(Value::as_u64) == Some(hop_count)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows.len(),
        1,
        "exactly one emission by {agent_package} at hop {hop_count} expected: {history}"
    );
    rows[0]
}

/// The accepted dispatch of an agent-emitted event to `agent_package` at hop `hop_count`.
fn caused_dispatch_row<'a>(history: &'a Value, agent_package: &str, hop_count: u64) -> &'a Value {
    let rows = operational_rows(history, "dispatch_accepted")
        .into_iter()
        .filter(|row| {
            row.pointer("/content/agent_package")
                .and_then(Value::as_str)
                == Some(agent_package)
                && row.pointer("/content/hop_count").and_then(Value::as_u64) == Some(hop_count)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows.len(),
        1,
        "exactly one accepted dispatch to {agent_package} at hop {hop_count} expected: {history}"
    );
    rows[0]
}

/// Marks the relay fixture recorded for `token`, one per dispatch it handled.
fn relay_marks(history: &Value, token: &str) -> Vec<String> {
    fixture_marks(history, "system/discover_tools", "relay", token)
}

/// Marks a fixture left in the Context's history for `token`: the queries of its
/// `tool_name` calls that start with `<mark> token=<token> `, oldest first.
fn fixture_marks(history: &Value, tool_name: &str, mark: &str, token: &str) -> Vec<String> {
    let prefix = format!("{mark} token={token} ");
    history_contents(history)
        .filter(|content| {
            content.get("type").and_then(Value::as_str) == Some("tool_call")
                && content.get("tool_name").and_then(Value::as_str) == Some(tool_name)
        })
        .filter_map(|content| content.pointer("/args/query").and_then(Value::as_str))
        .filter(|query| query.starts_with(&prefix))
        .map(str::to_string)
        .collect()
}

/// Receipts the subscriber fixture recorded for `token`: the addressing it was handed.
fn subscriber_receipts(history: &Value, token: &str) -> Vec<String> {
    fixture_marks(history, "system/discover_tools", "receipt", token)
}

/// One receipt per dispatch attempt the flaky subscriber saw for `token`, each with
/// the outcome it answered and the `task_id` it ran under.
fn flaky_receipts(history: &Value, token: &str) -> Vec<String> {
    fixture_marks(history, "system/discover_tools", "flaky-receipt", token)
}

/// Value of ` <name>=<value>` in a fixture mark.
fn mark_field<'a>(mark: &'a str, name: &str) -> &'a str {
    mark.split_whitespace()
        .find_map(|field| field.strip_prefix(name)?.strip_prefix('='))
        .unwrap_or_else(|| panic!("mark carries no `{name}`: {mark}"))
}

/// When an accepted `onDispatch` turn started and ended, by the fixture's own clock.
#[derive(Debug, Clone, Copy)]
struct DispatchWindow {
    started_ms: u64,
    ended_ms: u64,
}

impl DispatchWindow {
    fn overlaps(self, other: Self) -> bool {
        self.started_ms < other.ended_ms && other.started_ms < self.ended_ms
    }
}

/// Completed turns of `agent_package` for `token`; both subscriber fixtures record one
/// as their last step before accepting.
fn dispatch_windows(history: &Value, agent_package: &str, token: &str) -> Vec<DispatchWindow> {
    let mark = if agent_package == FLAKY_SUBSCRIBER {
        "flaky-window"
    } else {
        "window"
    };
    fixture_marks(history, "system/discover_tools", mark, token)
        .iter()
        .map(|mark| {
            let ms = |name| {
                mark_field(mark, name)
                    .parse()
                    .unwrap_or_else(|_| panic!("`{name}` is not a timestamp: {mark}"))
            };
            DispatchWindow {
                started_ms: ms("started_ms"),
                ended_ms: ms("ended_ms"),
            }
        })
        .collect()
}

/// The only completed turn of `agent_package` for `token`.
fn dispatch_window(history: &Value, agent_package: &str, token: &str) -> DispatchWindow {
    let windows = dispatch_windows(history, agent_package, token);
    assert_eq!(
        windows.len(),
        1,
        "{agent_package} should have completed `{token}` exactly once: {history}"
    );
    windows[0]
}

/// Host rows recording that the subscriber's dispatch finished and was accepted.
fn subscriber_dispatches_accepted(history: &Value) -> Vec<String> {
    history_contents(history)
        .filter(|content| {
            content.get("kind").and_then(Value::as_str) == Some("dispatch_accepted")
                && content.get("agent_package").and_then(Value::as_str) == Some(SUBSCRIBER)
        })
        .filter_map(|content| content.get("summary").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

/// Poll the Context's history until `ready` holds; panics with the runner log on timeout.
async fn wait_for_history(
    client: &reqwest::Client,
    runner: &RunningRunnerProcess,
    context_id: &ContextId,
    timeout: Duration,
    waiting_for: &str,
    ready: impl Fn(&Value) -> bool,
) -> Value {
    let start = Instant::now();
    loop {
        let history = conversation_history(client, &runner.base_url, context_id).await;
        if ready(&history) {
            return history;
        }
        if start.elapsed() >= timeout {
            panic!(
                "timed out after {timeout:?} waiting for {waiting_for} in {context_id}; \
                 history={history}\nrunner log:\n{}",
                runner.log()
            );
        }
        sleep(Duration::from_millis(100)).await;
    }
}

fn delivery_timeout() -> Duration {
    Duration::from_secs(e2e_secs_ci_or_local(30, 10))
}

/// Fixture packages built for one test; the archives are removed on drop.
struct BuiltFixtures {
    _archives: Vec<TempFileCleanup>,
    emitter_pkg: PathBuf,
    subscriber_pkg: PathBuf,
}

async fn build_fixtures() -> BuiltFixtures {
    ensure_fixture_runtime_types();
    let (emitter_pkg, emitter_cleanup) = build_fixture(EMITTER).await;
    let (subscriber_pkg, subscriber_cleanup) = build_fixture(SUBSCRIBER).await;
    BuiltFixtures {
        _archives: vec![emitter_cleanup, subscriber_cleanup],
        emitter_pkg,
        subscriber_pkg,
    }
}

async fn deploy_fixtures(client: &reqwest::Client, base_url: &str, fixtures: &BuiltFixtures) {
    publish_and_deploy_fixture(client, base_url, &fixtures.emitter_pkg).await;
    publish_and_deploy_fixture(client, base_url, &fixtures.subscriber_pkg).await;
}

/// Send `emit ...` to the emitter fixture and return the id of the event it enqueued.
async fn emit(
    client: &reqwest::Client,
    runner: &RunningRunnerProcess,
    context_id: &ContextId,
    message_id: &str,
    command: &str,
) -> String {
    let reply = send_to_emitter(client, &runner.base_url, context_id, message_id, command).await;
    assert!(
        reply.ends_with("enqueued=true"),
        "`{command}` should enqueue an event, got: {reply}\nrunner log:\n{}",
        runner.log()
    );
    emitted_event_id(&reply).to_string()
}

#[tokio::test]
async fn emitted_event_reaches_subscriber_in_emitters_context() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    enforce_karakara_gate(&client, &runner.base_url).await;
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;

    let context_id = ContextId::new(740, 1);
    let reply = send_to_emitter(
        &client,
        &runner.base_url,
        &context_id,
        "choreography-emit-1",
        &format!("emit {PROBE_SCHEMA} tracer"),
    )
    .await;
    assert!(
        reply.starts_with("emitted eventId=") && reply.ends_with("enqueued=true"),
        "deterministic TS should emit under the enforced gate, got: {reply}\nrunner log:\n{}",
        runner.log()
    );
    let event_id = emitted_event_id(&reply).to_string();
    assert!(
        !event_id.is_empty(),
        "host must assign an event id: {reply}"
    );

    // Only the emit wake-up can deliver this fast: the periodic sweep is an hour away.
    let history = wait_for_history(
        &client,
        &runner,
        &context_id,
        delivery_timeout(),
        "the subscriber's dispatch to be accepted",
        |history| !subscriber_dispatches_accepted(history).is_empty(),
    )
    .await;

    let receipts = subscriber_receipts(&history, "tracer");
    assert_eq!(
        receipts.len(),
        1,
        "exactly one delivery expected: {history}"
    );
    let receipt = &receipts[0];
    for stamped in [
        format!("message_id=agent-event:{event_id} "),
        format!("context_id={context_id} "),
        "routing_key=agent:event ".to_string(),
        "source_kind=agent ".to_string(),
        format!("source_key=agent:{EMITTER}"),
    ] {
        assert!(
            receipt.contains(&stamped),
            "subscriber should have received host-stamped `{stamped}`, got: {receipt}"
        );
    }
    assert!(
        receipt.contains("task_id=host-event-dispatch-"),
        "subscriber must run under a host-minted task in the emitter's context: {receipt}"
    );
    assert_eq!(
        subscriber_dispatches_accepted(&history),
        vec![format!(
            "Host dispatch accepted: agent:event → {SUBSCRIBER}/default \
             ({PROBE_SCHEMA}, agent agent:{EMITTER})"
        )]
    );
}

#[tokio::test]
async fn slow_subscriber_does_not_hold_back_another_subscriber() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let (flaky_pkg, _flaky_cleanup) = build_fixture(FLAKY_SUBSCRIBER).await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;

    // First event: its only subscriber keeps the dispatch open for a long time.
    let slow_context = ContextId::new(741, 1);
    let slow_reply = send_to_emitter(
        &client,
        &runner.base_url,
        &slow_context,
        "choreography-slow",
        &format!("emit {PROBE_SCHEMA} slow 30000"),
    )
    .await;
    assert!(slow_reply.ends_with("enqueued=true"), "{slow_reply}");
    wait_for_history(
        &client,
        &runner,
        &slow_context,
        delivery_timeout(),
        "the slow subscriber dispatch to start",
        |history| !subscriber_receipts(history, "slow").is_empty(),
    )
    .await;

    // A second subscriber arrives, then a second event is emitted in another Context
    // while the first dispatch is still open. Both subscribers run it now: the busy one
    // takes it alongside the dispatch it already has open.
    publish_and_deploy_fixture(&client, &runner.base_url, &flaky_pkg).await;
    let fast_context = ContextId::new(741, 2);
    let fast_reply = send_to_emitter(
        &client,
        &runner.base_url,
        &fast_context,
        "choreography-fast-1",
        &format!("emit {PROBE_SCHEMA} fast"),
    )
    .await;
    assert!(fast_reply.ends_with("enqueued=true"), "{fast_reply}");
    let fast_history = wait_for_history(
        &client,
        &runner,
        &fast_context,
        Duration::from_secs(e2e_secs_ci_or_local(20, 8)),
        "the second event to be completed by both subscribers while the first dispatch is open",
        |history| {
            [FLAKY_SUBSCRIBER, SUBSCRIBER]
                .iter()
                .all(|agent| !dispatch_windows(history, agent, "fast").is_empty())
        },
    )
    .await;
    assert!(
        subscriber_receipts(&fast_history, "slow").is_empty(),
        "the open dispatch records nothing in the other Context: {fast_history}"
    );

    // A chat turn with the busy subscriber, in a third Context, also runs alongside the
    // open dispatch and records its tool call in its own Context.
    let chat_context = ContextId::new(741, 3);
    send_chat(
        &client,
        &runner.base_url,
        SUBSCRIBER,
        &chat_context,
        "choreography-chat-1",
        "hello",
    )
    .await;
    let chat_marks =
        |history: &Value| fixture_marks(history, "system/discover_tools", "chat", "hello");
    let chat_history = conversation_history(&client, &runner.base_url, &chat_context).await;
    assert_eq!(
        chat_marks(&chat_history).len(),
        1,
        "the chat turn records its tool call in its own Context: {chat_history}"
    );

    let slow_history = conversation_history(&client, &runner.base_url, &slow_context).await;
    assert!(
        subscriber_dispatches_accepted(&slow_history).is_empty(),
        "the slow dispatch must still be running when the second event and the chat turn \
         completed: {slow_history}"
    );

    // The slow dispatch finishes on its own, was delivered exactly once, and recorded
    // every one of its tool calls in its own Context.
    let slow_history = wait_for_history(
        &client,
        &runner,
        &slow_context,
        Duration::from_secs(e2e_secs_ci_or_local(120, 60)),
        "the slow subscriber dispatch to finish",
        |history| !subscriber_dispatches_accepted(history).is_empty(),
    )
    .await;
    assert_eq!(subscriber_receipts(&slow_history, "slow").len(), 1);
    assert!(
        subscriber_receipts(&slow_history, "fast").is_empty()
            && dispatch_windows(&slow_history, SUBSCRIBER, "fast").is_empty()
            && chat_marks(&slow_history).is_empty(),
        "the overlapping dispatch and chat turn record nothing in the slow Context: \
         {slow_history}"
    );
}

#[tokio::test]
async fn event_without_subscribers_does_not_stall_later_events() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;

    let unheard_context = ContextId::new(742, 1);
    let unheard_reply = send_to_emitter(
        &client,
        &runner.base_url,
        &unheard_context,
        "choreography-unheard",
        "emit choreography.unheard.v1 unheard",
    )
    .await;
    assert!(
        unheard_reply.ends_with("enqueued=true"),
        "emitting with no subscribers still succeeds: {unheard_reply}"
    );

    let heard_context = ContextId::new(742, 2);
    send_to_emitter(
        &client,
        &runner.base_url,
        &heard_context,
        "choreography-heard-1",
        &format!("emit {PROBE_SCHEMA} heard"),
    )
    .await;
    wait_for_history(
        &client,
        &runner,
        &heard_context,
        delivery_timeout(),
        "the event emitted after an unheard one to be delivered",
        |history| !subscriber_dispatches_accepted(history).is_empty(),
    )
    .await;

    let unheard_history = conversation_history(&client, &runner.base_url, &unheard_context).await;
    assert!(
        subscriber_receipts(&unheard_history, "unheard").is_empty(),
        "nobody subscribes to the unheard schema: {unheard_history}"
    );
    let unheard_event_id = emitted_event_id(&unheard_reply);
    let log = runner.log();
    assert!(
        log.lines().any(|line| {
            line.contains("no subscribed agents matched emitted event; marking delivered")
                && line.contains(unheard_event_id)
        }),
        "the unheard event should be warned about and marked delivered; runner log:\n{log}"
    );
}

#[tokio::test]
async fn publish_api_rejects_events_claiming_the_agent_source_kind() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;

    let publish = |source_kind: &'static str, context_id: ContextId, token: &'static str| {
        let client = client.clone();
        let url = format!("{}/events/publish", runner.base_url);
        async move {
            client
                .post(url)
                .header("X-Runner-Token", TEST_RUNNER_TOKEN)
                .json(&json!({
                    "routing_key": "agent:event",
                    "schema_version": PROBE_SCHEMA,
                    "source_kind": source_kind,
                    "source_key": format!("{source_kind}:{EMITTER}"),
                    "messages": [{ "token": token, "holdMs": 0 }],
                    "context_id": context_id.to_string(),
                    "message_id": format!("published-{token}"),
                }))
                .send()
                .await
                .expect("POST /events/publish")
        }
    };

    let forged_context = ContextId::new(743, 1);
    let forged = publish("agent", forged_context.clone(), "forged").await;
    assert_eq!(forged.status(), StatusCode::BAD_REQUEST);
    let body = forged.text().await.unwrap_or_default();
    assert!(
        body.contains("reserved"),
        "rejection should say the source kind is reserved: {body}"
    );

    // Direct dispatch is no way around it: a request claiming the kind could carry a
    // causation of its caller's choosing, `hopCount` included.
    let dispatched = client
        .post(format!("{}/agents/{SUBSCRIBER}/dispatch", runner.base_url))
        .header("X-Runner-Token", TEST_RUNNER_TOKEN)
        .json(&json!({
            "routing_key": "agent:event",
            "message_type": PROBE_SCHEMA,
            "source_kind": "agent",
            "source_key": format!("agent:{EMITTER}"),
            "messages": [{ "token": "forged", "holdMs": 0 }],
            "context_id": forged_context.to_string(),
            "message_id": "dispatched-forged",
            "metadata": { "emitterAgent": EMITTER, "hopCount": 0 },
        }))
        .send()
        .await
        .expect("POST /agents/{pkg}/dispatch");
    assert_eq!(dispatched.status(), StatusCode::BAD_REQUEST);
    let body = dispatched.text().await.unwrap_or_default();
    assert!(
        body.contains("reserved"),
        "rejection should say the source kind is reserved: {body}"
    );

    // Same event under an external source kind is published and reaches the subscriber,
    // so the rejection above is about the kind and nothing else.
    let operator_context = ContextId::new(743, 2);
    let accepted = publish("operator", operator_context.clone(), "operator").await;
    assert_eq!(accepted.status(), StatusCode::OK);
    wait_for_history(
        &client,
        &runner,
        &operator_context,
        delivery_timeout(),
        "the operator-published event to reach the subscriber",
        |history| !subscriber_receipts(history, "operator").is_empty(),
    )
    .await;

    let forged_history = conversation_history(&client, &runner.base_url, &forged_context).await;
    assert!(
        subscriber_receipts(&forged_history, "forged").is_empty(),
        "a rejected publish must not be dispatched: {forged_history}"
    );
}

#[tokio::test]
async fn event_in_flight_when_runner_dies_is_delivered_after_restart() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let client = reqwest::Client::new();
    let context_id = ContextId::new(744, 1);

    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;
    let reply = send_to_emitter(
        &client,
        &runner.base_url,
        &context_id,
        "choreography-durable",
        // Held far longer than the test runs: the event is never marked delivered
        // by the first runner.
        &format!("emit {PROBE_SCHEMA} durable 600000"),
    )
    .await;
    assert!(reply.ends_with("enqueued=true"), "{reply}");
    wait_for_history(
        &client,
        &runner,
        &context_id,
        delivery_timeout(),
        "the subscriber turn to start before the crash",
        |history| !subscriber_receipts(history, "durable").is_empty(),
    )
    .await;
    runner.kill();

    // Provenance is in-memory, so anything recorded below comes from the new process.
    let restarted = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    wait_for_history(
        &client,
        &restarted,
        &context_id,
        Duration::from_secs(e2e_secs_ci_or_local(90, 30)),
        "the persisted event to be delivered again after restart",
        |history| !subscriber_receipts(history, "durable").is_empty(),
    )
    .await;
}

#[tokio::test]
async fn event_outside_the_outbound_contract_is_rejected_and_never_dispatched() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;
    let context_id = ContextId::new(745, 1);

    // The subscriber listens for both schemas, so only the host's rejection keeps
    // these events from reaching it.
    for (message_id, schema, token, expected) in [
        (
            "choreography-undeclared",
            "choreography.undeclared.v1",
            "undeclared",
            "not declared in the emits",
        ),
        // Listed in the emitter's manifest `emits`, and still refused.
        (
            "choreography-reserved",
            "system.reserved.v1",
            "reserved",
            "reserved",
        ),
        (
            "choreography-reserved-host",
            "HOST.reserved.v1",
            "reserved",
            "reserved",
        ),
    ] {
        let reply = send_to_emitter(
            &client,
            &runner.base_url,
            &context_id,
            message_id,
            &format!("emit {schema} {token}"),
        )
        .await;
        assert!(
            reply.starts_with("emit failed") && reply.contains(expected),
            "emitting {schema} must fail mentioning `{expected}`, got: {reply}"
        );
    }

    // A declared event emitted afterwards is delivered; by then the lane has drained
    // anything the rejected calls could have enqueued.
    let reply = send_to_emitter(
        &client,
        &runner.base_url,
        &context_id,
        "choreography-declared",
        &format!("emit {PROBE_SCHEMA} declared"),
    )
    .await;
    assert!(reply.ends_with("enqueued=true"), "{reply}");
    let history = wait_for_history(
        &client,
        &runner,
        &context_id,
        delivery_timeout(),
        "the declared event to be delivered",
        |history| !subscriber_dispatches_accepted(history).is_empty(),
    )
    .await;
    assert_eq!(subscriber_receipts(&history, "declared").len(), 1);
    for token in ["undeclared", "reserved"] {
        assert!(
            subscriber_receipts(&history, token).is_empty(),
            "a rejected emission must not be dispatched ({token}): {history}"
        );
    }
}

#[tokio::test]
async fn discovery_exposes_each_agents_outbound_contract() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;

    // HTTP discovery: `emits` sits on the agent card next to `subscriptions`.
    let agents: Value = client
        .get(format!("{}/agents", runner.base_url))
        .send()
        .await
        .expect("GET /agents")
        .json()
        .await
        .expect("GET /agents JSON");
    let card = |package: &str| {
        agents
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["agent_package"] == package)
            .map(|entry| entry["agent_card"].clone())
            .unwrap_or_else(|| panic!("{package} missing from GET /agents: {agents}"))
    };
    assert_eq!(
        card(EMITTER)["emits"],
        json!([
            "choreography.probe.v1",
            "choreography.unheard.v1",
            "choreography.scoped.v1",
            "choreography.chain.v1",
            "choreography.ping.v1",
            "system.reserved.v1"
        ])
    );
    let subscriber_card = card(SUBSCRIBER);
    assert!(
        subscriber_card.get("emits").is_none(),
        "an agent that declares no emits exposes none: {subscriber_card}"
    );
    assert_eq!(
        subscriber_card["subscriptions"]
            .as_array()
            .map(Vec::len)
            .unwrap_or_default(),
        2
    );

    // `system/discover_agents`, called by an agent, reports the same contract.
    let context_id = ContextId::new(746, 1);
    for (message_id, package, expected) in [
        (
            "choreography-discover-emitter",
            EMITTER,
            format!(
                "discovered {EMITTER} emits=[choreography.probe.v1,choreography.unheard.v1,\
                 choreography.scoped.v1,choreography.chain.v1,choreography.ping.v1,\
                 system.reserved.v1] subscribes=[]"
            ),
        ),
        (
            "choreography-discover-subscriber",
            SUBSCRIBER,
            format!(
                "discovered {SUBSCRIBER} emits=[] subscribes=[choreography.probe.v1,\
                 choreography.undeclared.v1,system.reserved.v1,choreography.scoped.v1]"
            ),
        ),
    ] {
        let reply = send_to_emitter(
            &client,
            &runner.base_url,
            &context_id,
            message_id,
            &format!("discover {package}"),
        )
        .await;
        assert_eq!(reply, expected, "runner log:\n{}", runner.log());
    }
}

#[tokio::test]
async fn topic_scopes_the_source_key_for_prefix_subscribers() {
    const SCOPED_SCHEMA: &str = "choreography.scoped.v1";
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;
    let context_id = ContextId::new(747, 1);

    // The subscriber takes this schema only under `agent:<emitter>/payments`.
    for (message_id, token, topic_option) in [
        ("choreography-topic-none", "untopiced", ""),
        ("choreography-topic-other", "elsewhere", " topic=billing"),
    ] {
        let reply = send_to_emitter(
            &client,
            &runner.base_url,
            &context_id,
            message_id,
            &format!("emit {SCOPED_SCHEMA} {token}{topic_option}"),
        )
        .await;
        assert!(reply.ends_with("enqueued=true"), "{reply}");
    }

    for (message_id, malformed_topic) in [
        ("choreography-topic-space", "pay%20ments"),
        ("choreography-topic-traversal", "..%2Fpayments"),
        ("choreography-topic-delimiter", "payments%3Aeu"),
        ("choreography-topic-leading-slash", "%2Fpayments"),
        ("choreography-topic-trailing-slash", "payments%2F"),
        ("choreography-topic-empty-segment", "payments%2F%2Feu"),
    ] {
        let reply = send_to_emitter(
            &client,
            &runner.base_url,
            &context_id,
            message_id,
            &format!("emit {SCOPED_SCHEMA} malformed topic={malformed_topic}"),
        )
        .await;
        assert!(
            reply.starts_with("emit failed") && reply.contains("topic"),
            "topic `{malformed_topic}` must be refused, got: {reply}"
        );
    }

    let reply = send_to_emitter(
        &client,
        &runner.base_url,
        &context_id,
        "choreography-topic-payments",
        &format!("emit {SCOPED_SCHEMA} scoped topic=payments"),
    )
    .await;
    assert!(reply.ends_with("enqueued=true"), "{reply}");
    let history = wait_for_history(
        &client,
        &runner,
        &context_id,
        delivery_timeout(),
        "the topic-scoped event to be delivered",
        |history| !subscriber_dispatches_accepted(history).is_empty(),
    )
    .await;

    let receipts = subscriber_receipts(&history, "scoped");
    assert_eq!(receipts.len(), 1, "{history}");
    assert_eq!(
        mark_field(&receipts[0], "source_key"),
        format!("agent:{EMITTER}/payments"),
        "the host must build the source key from package and topic: {}",
        receipts[0]
    );
    for token in ["untopiced", "elsewhere", "malformed"] {
        assert!(
            subscriber_receipts(&history, token).is_empty(),
            "only the `payments` topic matches the subscriber's prefix ({token}): {history}"
        );
    }
}

#[tokio::test]
async fn dedupe_key_replay_is_not_dispatched_again() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;
    let context_id = ContextId::new(748, 1);
    let emit = |context_id: ContextId, message_id: &'static str, command: String| {
        let client = client.clone();
        let base_url = runner.base_url.clone();
        async move { send_to_emitter(&client, &base_url, &context_id, message_id, &command).await }
    };
    // Counted by receipts: the host's accepted row is one per (Context, subscriber).
    let wait_for_receipts = |token: &'static str, receipts: usize| {
        wait_for_history(
            &client,
            &runner,
            &context_id,
            delivery_timeout(),
            "the subscriber to receive the event",
            move |history| subscriber_receipts(history, token).len() >= receipts,
        )
    };
    let keyed = format!("emit {PROBE_SCHEMA} keyed dedupe=order-42");

    let first = emit(context_id.clone(), "choreography-dedupe-1", keyed.clone()).await;
    assert!(first.ends_with("enqueued=true"), "{first}");
    let event_id = emitted_event_id(&first).to_string();

    // A replay while the first event may still be in flight.
    let replay = emit(context_id.clone(), "choreography-dedupe-2", keyed.clone()).await;
    assert_eq!(replay, format!("emitted eventId={event_id} enqueued=false"));
    wait_for_receipts("keyed", 1).await;

    // A replay after the first event was delivered.
    let late_replay = emit(context_id.clone(), "choreography-dedupe-3", keyed.clone()).await;
    assert_eq!(
        late_replay,
        format!("emitted eventId={event_id} enqueued=false")
    );

    // The key is scoped to the Context: elsewhere it names a new event.
    let other_context = emit(ContextId::new(748, 2), "choreography-dedupe-4", keyed).await;
    assert!(other_context.ends_with("enqueued=true"), "{other_context}");
    assert_ne!(emitted_event_id(&other_context), event_id);

    // Without a key every call is a new event and is dispatched.
    let unkeyed = format!("emit {PROBE_SCHEMA} unkeyed");
    let unkeyed_first = emit(context_id.clone(), "choreography-dedupe-5", unkeyed.clone()).await;
    assert!(unkeyed_first.ends_with("enqueued=true"), "{unkeyed_first}");
    wait_for_receipts("unkeyed", 1).await;
    let unkeyed_second = emit(context_id.clone(), "choreography-dedupe-6", unkeyed).await;
    assert!(
        unkeyed_second.ends_with("enqueued=true"),
        "{unkeyed_second}"
    );
    assert_ne!(
        emitted_event_id(&unkeyed_first),
        emitted_event_id(&unkeyed_second)
    );
    let history = wait_for_receipts("unkeyed", 2).await;

    // The lane has since delivered two later events, so a replayed dispatch of the
    // keyed event would have shown up by now.
    assert_eq!(subscriber_receipts(&history, "keyed").len(), 1, "{history}");
    assert_eq!(
        subscriber_receipts(&history, "unkeyed").len(),
        2,
        "{history}"
    );
}

#[tokio::test]
async fn event_fans_out_concurrently_and_never_back_to_its_emitter() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let (flaky_pkg, _flaky_cleanup) = build_fixture(FLAKY_SUBSCRIBER).await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;
    publish_and_deploy_fixture(&client, &runner.base_url, &flaky_pkg).await;

    // The emitter subscribes to every agent-emitted event, so its own emission matches it.
    let agents: Value = client
        .get(format!("{}/agents", runner.base_url))
        .send()
        .await
        .expect("GET /agents")
        .json()
        .await
        .expect("GET /agents JSON");
    let emitter_subscriptions = agents
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["agent_package"] == EMITTER)
        .map(|entry| entry["agent_card"]["subscriptions"][0]["source_kinds"].clone())
        .unwrap_or_else(|| panic!("{EMITTER} missing from GET /agents: {agents}"));
    assert_eq!(
        emitter_subscriptions,
        json!(["agent"]),
        "the emitter must subscribe to its own events for this test to mean anything"
    );

    let context_id = ContextId::new(749, 1);
    emit(
        &client,
        &runner,
        &context_id,
        "choreography-fanout",
        // Both subscribers keep their turn open long enough to overlap if, and only
        // if, the host does not wait for one before dispatching the other.
        &format!("emit {PROBE_SCHEMA} fanout 2000"),
    )
    .await;
    let history = wait_for_history(
        &client,
        &runner,
        &context_id,
        delivery_timeout(),
        "both subscribers to finish their turn",
        |history| {
            [SUBSCRIBER, FLAKY_SUBSCRIBER]
                .iter()
                .all(|agent| !dispatch_windows(history, agent, "fanout").is_empty())
        },
    )
    .await;

    let subscriber = dispatch_window(&history, SUBSCRIBER, "fanout");
    let flaky = dispatch_window(&history, FLAKY_SUBSCRIBER, "fanout");
    assert!(
        subscriber.overlaps(flaky),
        "subscribers of one event must run concurrently: {subscriber:?} vs {flaky:?}"
    );
    // A self-dispatch would have been handed out together with the two above and
    // returns at once, so the host would have a dispatch row for the emitter by now.
    let dispatched_to_emitter = history_contents(&history)
        .filter(|content| {
            content.get("agent_package").and_then(Value::as_str) == Some(EMITTER)
                && content
                    .get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| kind.starts_with("dispatch_"))
        })
        .collect::<Vec<_>>();
    assert!(
        dispatched_to_emitter.is_empty(),
        "the host must not dispatch an event back to its emitter: {dispatched_to_emitter:?}"
    );
}

#[tokio::test]
async fn one_dispatch_at_a_time_per_context_and_subscriber_in_emit_order() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;

    // Three events for the same subscriber, emitted back to back: two in one Context
    // and one in another. The first is still running when the other two arrive: the
    // one in its Context waits for it, the one in the other Context runs alongside it.
    let shared_context = ContextId::new(750, 1);
    let other_context = ContextId::new(750, 2);
    for (context_id, message_id, command) in [
        (&shared_context, "choreography-pair-1", "first 3000"),
        (&shared_context, "choreography-pair-2", "second 500"),
        (&other_context, "choreography-pair-3", "elsewhere 1000"),
    ] {
        emit(
            &client,
            &runner,
            context_id,
            message_id,
            &format!("emit {PROBE_SCHEMA} {command}"),
        )
        .await;
    }

    let shared_history = wait_for_history(
        &client,
        &runner,
        &shared_context,
        // Two dispatches run back to back, the first held for three seconds.
        delivery_timeout() * 3,
        "both events of the shared Context to be delivered",
        |history| {
            ["first", "second"]
                .iter()
                .all(|token| !dispatch_windows(history, SUBSCRIBER, token).is_empty())
        },
    )
    .await;
    let other_history = wait_for_history(
        &client,
        &runner,
        &other_context,
        delivery_timeout() * 3,
        "the other Context's event to be delivered",
        |history| !dispatch_windows(history, SUBSCRIBER, "elsewhere").is_empty(),
    )
    .await;

    let first = dispatch_window(&shared_history, SUBSCRIBER, "first");
    let second = dispatch_window(&shared_history, SUBSCRIBER, "second");
    let elsewhere = dispatch_window(&other_history, SUBSCRIBER, "elsewhere");
    assert!(
        first.ended_ms <= second.started_ms,
        "a subscriber runs the events of one Context one at a time, in emit order: \
         first={first:?} second={second:?}"
    );
    assert!(
        elsewhere.overlaps(first),
        "an event for another Context runs in the same subscriber at the same time: \
         first={first:?} elsewhere={elsewhere:?}"
    );
    assert!(
        dispatch_windows(&shared_history, SUBSCRIBER, "elsewhere").is_empty()
            && subscriber_receipts(&shared_history, "elsewhere").is_empty()
            && subscriber_receipts(&other_history, "first").is_empty()
            && subscriber_receipts(&other_history, "second").is_empty(),
        "overlapping dispatches record their tool calls in their own Context: \
         shared={shared_history} other={other_history}"
    );
}

#[tokio::test]
async fn failing_subscriber_is_retried_alone_under_the_same_task() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let (flaky_pkg, _flaky_cleanup) = build_fixture(FLAKY_SUBSCRIBER).await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, RETRY_SWEEP_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;
    publish_and_deploy_fixture(&client, &runner.base_url, &flaky_pkg).await;

    // The flaky subscriber turns the event down for a few sweeps, by rejecting it or
    // by throwing, and then accepts it.
    for (context_id, token, option, turned_down) in [
        (ContextId::new(751, 1), "rejected", "reject=2500", "reject"),
        (ContextId::new(751, 2), "thrown", "fail=2500", "fail"),
    ] {
        emit(
            &client,
            &runner,
            &context_id,
            &format!("choreography-retry-{token}"),
            &format!("emit {PROBE_SCHEMA} {token} {option}"),
        )
        .await;
        let history = wait_for_history(
            &client,
            &runner,
            &context_id,
            delivery_timeout(),
            "the flaky subscriber to accept a retried dispatch",
            |history| !dispatch_windows(history, FLAKY_SUBSCRIBER, token).is_empty(),
        )
        .await;

        // The sibling got the event despite the failure next to it, and only once.
        dispatch_window(&history, SUBSCRIBER, token);
        assert_eq!(
            subscriber_receipts(&history, token).len(),
            1,
            "a subscriber that accepted must not be dispatched again: {history}"
        );

        let attempts = flaky_receipts(&history, token);
        let outcomes = attempts
            .iter()
            .map(|attempt| mark_field(attempt, "outcome"))
            .collect::<Vec<_>>();
        assert!(
            outcomes.len() >= 2
                && outcomes[..outcomes.len() - 1]
                    .iter()
                    .all(|outcome| *outcome == turned_down)
                && outcomes.last() == Some(&"accept"),
            "the failing subscriber is retried until it accepts ({token}): {outcomes:?}"
        );
        let first_task_id = mark_field(&attempts[0], "task_id");
        assert!(
            first_task_id.starts_with("host-event-dispatch-"),
            "{attempts:?}"
        );
        for attempt in &attempts {
            assert_eq!(
                mark_field(attempt, "task_id"),
                first_task_id,
                "every redelivery carries the first attempt's task_id: {attempts:?}"
            );
        }

        // Once every subscriber accepted, later sweeps leave the event alone.
        sleep(Duration::from_secs(3 * RETRY_SWEEP_INTERVAL_SECS)).await;
        let settled = conversation_history(&client, &runner.base_url, &context_id).await;
        assert_eq!(flaky_receipts(&settled, token).len(), attempts.len());
        assert_eq!(subscriber_receipts(&settled, token).len(), 1);
    }
}

#[tokio::test]
async fn subscriber_that_accepted_is_not_dispatched_again_after_restart() {
    const TOKEN: &str = "midretry";
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let (flaky_pkg, _flaky_cleanup) = build_fixture(FLAKY_SUBSCRIBER).await;
    let dirs = RunnerDirs::new();
    let client = reqwest::Client::new();
    let context_id = ContextId::new(752, 1);

    let runner = RunningRunnerProcess::start(&dirs, RETRY_SWEEP_INTERVAL_SECS).await;
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;
    publish_and_deploy_fixture(&client, &runner.base_url, &flaky_pkg).await;
    emit(
        &client,
        &runner,
        &context_id,
        "choreography-midretry",
        // Rejected for far longer than the test runs: the event is never fully delivered.
        &format!("emit {PROBE_SCHEMA} {TOKEN} reject=600000"),
    )
    .await;
    // The plain subscriber accepted, and the flaky one has since been retried, so the
    // first fan-out is over and the acceptance is on record.
    let history = wait_for_history(
        &client,
        &runner,
        &context_id,
        delivery_timeout(),
        "the subscriber to accept and the flaky subscriber to be retried",
        |history| {
            !dispatch_windows(history, SUBSCRIBER, TOKEN).is_empty()
                && flaky_receipts(history, TOKEN).len() >= 2
        },
    )
    .await;
    assert_eq!(subscriber_receipts(&history, TOKEN).len(), 1, "{history}");
    let task_id_before_restart =
        mark_field(&flaky_receipts(&history, TOKEN)[0], "task_id").to_string();
    runner.kill();

    // Provenance is in-memory, so anything recorded below comes from the new process.
    let restarted = RunningRunnerProcess::start(&dirs, RETRY_SWEEP_INTERVAL_SECS).await;
    let history = wait_for_history(
        &client,
        &restarted,
        &context_id,
        Duration::from_secs(e2e_secs_ci_or_local(90, 30)),
        "the restarted runner to retry the flaky subscriber",
        |history| flaky_receipts(history, TOKEN).len() >= 2,
    )
    .await;
    assert!(
        subscriber_receipts(&history, TOKEN).is_empty(),
        "the delivery record must outlive the restart: {history}"
    );
    for attempt in flaky_receipts(&history, TOKEN) {
        assert_eq!(mark_field(&attempt, "outcome"), "reject", "{attempt}");
        assert_eq!(
            mark_field(&attempt, "task_id"),
            task_id_before_restart,
            "{attempt}"
        );
    }
}

#[tokio::test]
async fn host_stamps_causation_and_ignores_hop_count_in_tool_input() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    enforce_karakara_gate(&client, &runner.base_url).await;
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;

    // `hop=7` puts `hopCount: 7` in the tool input. The host ignores the stray field:
    // the event leaves as the first hop it is.
    let context_id = ContextId::new(752, 1);
    emit(
        &client,
        &runner,
        &context_id,
        "choreography-forged-hop",
        &format!("emit {PROBE_SCHEMA} forged hop=7"),
    )
    .await;
    emit(
        &client,
        &runner,
        &context_id,
        "choreography-honest-hop",
        &format!("emit {PROBE_SCHEMA} honest"),
    )
    .await;
    let history = wait_for_history(
        &client,
        &runner,
        &context_id,
        delivery_timeout(),
        "both events to be delivered",
        |history| {
            !dispatch_windows(history, SUBSCRIBER, "honest").is_empty()
                && !dispatch_windows(history, SUBSCRIBER, "forged").is_empty()
        },
    )
    .await;

    let mut receipts = subscriber_receipts(&history, "honest");
    receipts.extend(subscriber_receipts(&history, "forged"));
    assert_eq!(receipts.len(), 2, "{history}");

    let emitter_task = TaskId::for_live_stream(
        &context_id,
        &MessageId::from_external(ExternalId::new("choreography-honest-hop".to_string())),
    );
    for receipt in &receipts {
        assert_eq!(mark_field(receipt, "hop_count"), "1", "{receipt}");
        assert_eq!(mark_field(receipt, "emitter"), EMITTER, "{receipt}");
        uuid::Uuid::parse_str(mark_field(receipt, "emitter_agent_id"))
            .unwrap_or_else(|_| panic!("emitterAgentId must be the emitter's AgentId: {receipt}"));
    }
    let honest = &receipts[0];
    assert_eq!(
        mark_field(honest, "causation_task"),
        emitter_task.as_str(),
        "causationTaskId is the Task the event was emitted from: {honest}"
    );
    assert_eq!(
        mark_field(honest, "causation_message"),
        "choreography-honest-hop",
        "causationMessageId is the message the emitting turn was handling: {honest}"
    );
}

#[tokio::test]
async fn chain_through_a_with_task_unit_counts_hops_and_links_each_task_to_its_cause() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let (relay_pkg, _relay_cleanup) = build_fixture(RELAY).await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    enforce_karakara_gate(&client, &runner.base_url).await;
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;
    publish_and_deploy_fixture(&client, &runner.base_url, &relay_pkg).await;

    // emitter --chain--> relay --probe (from a withTask unit)--> subscriber, and the
    // emitter too: it subscribes to every agent event but its own.
    let context_id = ContextId::new(753, 1);
    emit(
        &client,
        &runner,
        &context_id,
        "choreography-chain",
        &format!("emit {CHAIN_SCHEMA} chain"),
    )
    .await;
    let history = wait_for_history(
        &client,
        &runner,
        &context_id,
        delivery_timeout(),
        "the chain to reach the subscriber and every dispatch to be recorded",
        |history| {
            !dispatch_windows(history, SUBSCRIBER, "chain").is_empty()
                && operational_rows(history, "dispatch_accepted").len() >= 3
        },
    )
    .await;

    let relay_marks = relay_marks(&history, "chain");
    assert_eq!(relay_marks.len(), 1, "{history}");
    let relay_mark = &relay_marks[0];
    let receipts = subscriber_receipts(&history, "chain");
    assert_eq!(receipts.len(), 1, "{history}");
    let receipt = &receipts[0];

    // What each hop was handed: the count grows by one per emission, and an event
    // emitted inside a withTask unit names the unit's Task as its cause.
    let emitter_task = TaskId::for_live_stream(
        &context_id,
        &MessageId::from_external(ExternalId::new("choreography-chain".to_string())),
    );
    let relay_task = mark_field(relay_mark, "task_id");
    let relay_unit_task = mark_field(relay_mark, "unit_task_id");
    let subscriber_task = mark_field(receipt, "task_id");
    assert_eq!(mark_field(relay_mark, "hop_count"), "1", "{relay_mark}");
    assert_eq!(mark_field(receipt, "hop_count"), "2", "{receipt}");
    assert_eq!(mark_field(receipt, "emitter"), RELAY, "{receipt}");
    assert_eq!(
        mark_field(receipt, "causation_task"),
        relay_unit_task,
        "{receipt}"
    );
    assert_eq!(
        mark_field(receipt, "context_id"),
        context_id.as_str(),
        "the whole chain stays in the emitter's Context: {receipt}"
    );
    let tasks = [
        emitter_task.as_str(),
        relay_task,
        relay_unit_task,
        subscriber_task,
    ];
    for (index, task) in tasks.iter().enumerate() {
        assert!(
            !tasks[..index].contains(task),
            "every participant runs under a Task of its own: {tasks:?}"
        );
    }

    // What the Context's history shows: each emission belongs to its emitter and Task.
    let first_emission = emission_row(&history, EMITTER, 1);
    assert_eq!(
        row_str(first_emission, "/content/task_id"),
        emitter_task.as_str()
    );
    let second_emission = emission_row(&history, RELAY, 2);
    assert_eq!(
        row_str(second_emission, "/content/task_id"),
        relay_unit_task
    );
    assert!(
        operational_rows(&history, "source_poll_recorded").is_empty(),
        "an agent's emission is never recorded as a host poll: {history}"
    );

    // Each dispatch is recorded under the subscriber's own Task and names its cause.
    let relay_dispatch = caused_dispatch_row(&history, RELAY, 1);
    assert_eq!(row_str(relay_dispatch, "/content/task_id"), relay_task);
    assert_eq!(
        row_str(relay_dispatch, "/content/causation_task_id"),
        emitter_task.as_str()
    );
    let subscriber_dispatch = caused_dispatch_row(&history, SUBSCRIBER, 2);
    assert_eq!(
        row_str(subscriber_dispatch, "/content/task_id"),
        subscriber_task
    );
    assert_eq!(
        row_str(subscriber_dispatch, "/content/causation_task_id"),
        relay_unit_task
    );
    let emitter_dispatch = caused_dispatch_row(&history, EMITTER, 2);
    assert_eq!(
        row_str(emitter_dispatch, "/content/causation_task_id"),
        relay_unit_task
    );
    assert_ne!(
        row_str(emitter_dispatch, "/content/task_id"),
        subscriber_task,
        "two subscribers of one event get a Task each: {history}"
    );
}

/// A tool call the model chooses is executed one-shot, not through a session the
/// agent's TypeScript opened; the event it emits is the same hop with the same cause.
#[tokio::test]
async fn event_emitted_by_one_shot_tool_execution_is_counted_and_attributed_alike() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let (relay_pkg, _relay_cleanup) = build_fixture(RELAY).await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    enforce_karakara_gate(&client, &runner.base_url).await;
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;
    publish_and_deploy_fixture(&client, &runner.base_url, &relay_pkg).await;

    let context_id = ContextId::new(755, 1);
    emit(
        &client,
        &runner,
        &context_id,
        "choreography-oneshot",
        &format!("emit {CHAIN_SCHEMA} oneshot"),
    )
    .await;
    let history = wait_for_history(
        &client,
        &runner,
        &context_id,
        delivery_timeout(),
        "the relay's one-shot emission to reach the subscriber and every dispatch to be recorded",
        |history| {
            !dispatch_windows(history, SUBSCRIBER, "oneshot").is_empty()
                && operational_rows(history, "dispatch_accepted").len() >= 3
        },
    )
    .await;

    let relay_marks = relay_marks(&history, "oneshot");
    assert_eq!(relay_marks.len(), 1, "{history}");
    let relay_unit_task = mark_field(&relay_marks[0], "unit_task_id");
    let receipts = subscriber_receipts(&history, "oneshot");
    assert_eq!(receipts.len(), 1, "{history}");
    let receipt = &receipts[0];
    assert_eq!(mark_field(receipt, "hop_count"), "2", "{receipt}");
    assert_eq!(mark_field(receipt, "emitter"), RELAY, "{receipt}");
    assert_eq!(
        mark_field(receipt, "causation_task"),
        relay_unit_task,
        "{receipt}"
    );
    let subscriber_dispatch = caused_dispatch_row(&history, SUBSCRIBER, 2);
    assert_eq!(
        row_str(subscriber_dispatch, "/content/causation_task_id"),
        relay_unit_task
    );
}

#[tokio::test]
async fn max_hops_cuts_off_a_cycle_between_two_agents() {
    const MAX_HOPS: u32 = 3;
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    ensure_fixture_runtime_types();
    let (emitter_pkg, _emitter_cleanup) = build_fixture(EMITTER).await;
    let (relay_pkg, _relay_cleanup) = build_fixture(RELAY).await;
    let dirs = RunnerDirs::new();
    let runner =
        RunningRunnerProcess::start_with_max_hops(&dirs, RETRY_SWEEP_INTERVAL_SECS, Some(MAX_HOPS))
            .await;
    let client = reqwest::Client::new();
    enforce_karakara_gate(&client, &runner.base_url).await;
    publish_and_deploy_fixture(&client, &runner.base_url, &emitter_pkg).await;
    publish_and_deploy_fixture(&client, &runner.base_url, &relay_pkg).await;

    // ping (hop 1) → relay → pong (hop 2) → emitter → ping (hop 3) → relay, whose next
    // pong would be hop 4.
    let context_id = ContextId::new(754, 1);
    emit(
        &client,
        &runner,
        &context_id,
        "choreography-cycle",
        &format!("emit {PING_SCHEMA} cycle"),
    )
    .await;
    let history = wait_for_history(
        &client,
        &runner,
        &context_id,
        delivery_timeout(),
        "the relay to be refused the emission past max_hops",
        |history| {
            relay_marks(history, "cycle")
                .iter()
                .any(|mark| mark.contains(" error="))
        },
    )
    .await;

    let marks = relay_marks(&history, "cycle");
    assert_eq!(
        marks.len(),
        2,
        "the relay is reached at hops 1 and 3: {history}"
    );
    assert_eq!(mark_field(&marks[0], "hop_count"), "1", "{}", marks[0]);
    assert!(marks[0].contains(" emitted="), "{}", marks[0]);
    assert_eq!(mark_field(&marks[1], "hop_count"), "3", "{}", marks[1]);
    let refusal = mark_field(&marks[1], "error");
    assert!(
        refusal.contains("hop_4") && refusal.contains(&format!("max_hops={MAX_HOPS}")),
        "the refusal should name the hop and the limit: {refusal}"
    );

    // Several sweeps later the chain has not moved: the refused event was never
    // enqueued, so nothing was emitted or dispatched past hop 3.
    sleep(Duration::from_secs(3 * RETRY_SWEEP_INTERVAL_SECS)).await;
    let history = conversation_history(&client, &runner.base_url, &context_id).await;
    assert_eq!(relay_marks(&history, "cycle").len(), 2, "{history}");
    let emitted_hops = operational_rows(&history, "agent_event_emitted")
        .iter()
        .map(|row| row.pointer("/content/hop_count").and_then(Value::as_u64))
        .collect::<Vec<_>>();
    assert_eq!(emitted_hops, vec![Some(1), Some(2), Some(3)], "{history}");
    assert_eq!(
        operational_rows(&history, "dispatch_accepted").len(),
        3,
        "one dispatch per emitted event, none for the refused one: {history}"
    );
}
