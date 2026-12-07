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
const PROBE_SCHEMA: &str = "choreography.probe.v1";
/// Long enough that only the emit wake-up, never the periodic sweep, can deliver in time.
const LONG_POLL_INTERVAL_SECS: u64 = 3600;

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

/// Send one command (`emit ...` or `discover ...`) to the emitter fixture; returns its reply.
async fn send_to_emitter(
    client: &reqwest::Client,
    base_url: &str,
    context_id: &ContextId,
    message_id: &str,
    command: &str,
) -> String {
    let task_id = TaskId::for_live_stream(
        context_id,
        &MessageId::from_external(ExternalId::new(message_id.to_string())),
    );
    let request = send_stream_request_with_task(
        message_id,
        command,
        &format!("corr-1735720000000-{}", message_id.len()),
        Some(context_id.clone()),
        Some(task_id),
    );
    let response = client
        .post(format!("{base_url}/agents/{EMITTER}/a2a"))
        .json(&request)
        .send()
        .await
        .expect("POST emitter a2a");
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    assert!(status.is_success(), "emitter a2a failed: {status} {text}");
    let responses =
        baml_rt_core::parse_a2a_sse_json_rpc_chunks(&text).expect("valid A2A SSE response");
    let texts = message_texts_from_chunks(&chunks_from_responses(&responses));
    texts
        .into_iter()
        .find(|text| {
            ["emitted ", "emit failed", "discovered ", "discover failed"]
                .iter()
                .any(|prefix| text.starts_with(prefix))
        })
        .unwrap_or_else(|| panic!("emitter reply missing from stream: {responses:?}"))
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

/// Receipts the subscriber fixture recorded for `token`: the addressing it was handed.
fn subscriber_receipts(history: &Value, token: &str) -> Vec<String> {
    let prefix = format!("receipt token={token} ");
    history_contents(history)
        .filter(|content| {
            content.get("type").and_then(Value::as_str) == Some("tool_call")
                && content.get("tool_name").and_then(Value::as_str) == Some("system/discover_tools")
        })
        .filter_map(|content| content.pointer("/args/query").and_then(Value::as_str))
        .filter(|query| query.starts_with(&prefix))
        .map(str::to_string)
        .collect()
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
async fn slow_subscriber_turn_does_not_hold_back_another_event() {
    let _permit = e2e_serial_gate().acquire().await.expect("acquire e2e gate");
    let fixtures = build_fixtures().await;
    let dirs = RunnerDirs::new();
    let runner = RunningRunnerProcess::start(&dirs, LONG_POLL_INTERVAL_SECS).await;
    let client = reqwest::Client::new();
    deploy_fixtures(&client, &runner.base_url, &fixtures).await;

    // First event: the subscriber keeps its turn open for a long time.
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
        "the slow subscriber turn to start",
        |history| !subscriber_receipts(history, "slow").is_empty(),
    )
    .await;

    // Second event, emitted while the first turn is still open.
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
    wait_for_history(
        &client,
        &runner,
        &fast_context,
        Duration::from_secs(e2e_secs_ci_or_local(20, 8)),
        "the second event to be delivered while the first turn is still open",
        |history| !subscriber_dispatches_accepted(history).is_empty(),
    )
    .await;

    let slow_history = conversation_history(&client, &runner.base_url, &slow_context).await;
    assert!(
        subscriber_dispatches_accepted(&slow_history).is_empty(),
        "the slow turn must still be running when the second event completed: {slow_history}"
    );

    // The slow turn finishes on its own and was delivered exactly once.
    let slow_history = wait_for_history(
        &client,
        &runner,
        &slow_context,
        Duration::from_secs(e2e_secs_ci_or_local(120, 60)),
        "the slow subscriber turn to finish",
        |history| !subscriber_dispatches_accepted(history).is_empty(),
    )
    .await;
    assert_eq!(subscriber_receipts(&slow_history, "slow").len(), 1);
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
                 choreography.scoped.v1,system.reserved.v1] subscribes=[]"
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
    assert!(
        receipts[0].ends_with(&format!("source_key=agent:{EMITTER}/payments")),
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
