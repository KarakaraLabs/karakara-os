set shell := ["bash", "-eu", "-o", "pipefail", "-c"]
# Loads `.env` next to this justfile for inline recipes.
# Scripts under `scripts/` source `scripts/lib/dev-env.sh` for the same `.env` + runner defaults.
set dotenv-load

provenance_db := "provenance.db"
runner_http_bind := "127.0.0.1:18080"
slack_channel := "karakara-eng"
ci_features := "baml-rt-tools/http-tools,baml-rt-builder/http-tools,baml-rt-builder/dev-tools,baml-rt-builder/llm-tests,baml-agent-runner/http-tools,baml-agent-runner/memory,baml-rt/llm-tests,baml-agent-runner/llm-tests"
no_llm_features := "baml-rt-tools/http-tools,baml-rt-builder/http-tools,baml-rt-builder/dev-tools,baml-agent-runner/http-tools,baml-agent-runner/memory"

# --- Host & Build ---

# Verify the local host has the system deps required to build agents (run before `just build`).
check-host:
    ./scripts/check-host.sh

# Regenerate `_baml_runtime.baml` + `src/baml-runtime.d.ts` for all agents and fixtures.
regen-fixtures:
    cargo run --release -p baml-rt-builder --all-features --bin regen_fixtures

# Build karak and baml-tool-supervisor in release mode (default).
build:
    cargo build --release -p karakara-os -p baml-tool-supervisor --all-features

alias build-release := build

# Build karak and baml-tool-supervisor in debug mode (`target/debug/karak`).
build-debug:
    cargo build -p karakara-os -p baml-tool-supervisor --all-features

# Build Vue/Vite SPA to `web/dist` (`npm ci` + `npm run build`).
web-build:
    cd web && npm ci && npm run build

# --- Local Runner & Agents ---

# Run bare runner (HTTP + stdio); serves `web/dist` at / when present.
runner: build
    ./scripts/run-agent.sh --stdio --web-if-present

# Same as `runner`, but persists provenance to `provenance.db`.
runner-provenance: build
    ./scripts/run-agent.sh --stdio --provenance --web-if-present

# Profile runner CPU hotspots with `cargo-flamegraph` (writes `flamegraph.svg`).
profile-runner:
    cargo flamegraph --release -p karakara-os --bin karak -- --a2a-stdio --serve-http {{runner_http_bind}} --provenance-db {{provenance_db}}

# Rebuild clickup-agent and run it via a2a stdio.
clickup-agent: build
    ./scripts/run-agent.sh --stdio agents/clickup-agent

# Same as `clickup-agent`, but persists provenance to `provenance.db`.
clickup-agent-provenance: build
    ./scripts/run-agent.sh --stdio --provenance agents/clickup-agent

# Rebuild notion-agent and run it via a2a stdio.
notion-agent: build
    ./scripts/run-agent.sh --stdio agents/notion-agent

# Same as `notion-agent`, but persists provenance to `provenance.db`.
notion-agent-provenance: build
    ./scripts/run-agent.sh --stdio --provenance agents/notion-agent

# Rebuild slack-agent and run it via a2a stdio.
slack-agent: build
    ./scripts/run-agent.sh --stdio agents/slack-agent

# Same as `slack-agent`, but persists provenance to `provenance.db`.
slack-agent-provenance: build
    ./scripts/run-agent.sh --stdio --provenance agents/slack-agent

# Build the release coordinator stack with provenance and OTEL export, then open chat.
coordinator-agent:
    ./scripts/run-coordinator-agent.sh

# Run the same coordinator stack with a debug build.
coordinator-agent-debug:
    ./scripts/run-coordinator-agent.sh debug

# Run coordinator + notion + clickup via a2a stdio with provenance.
coordinator-agent-provenance: build
    ./scripts/run-agent.sh --stdio --provenance agents/coordinator-agent agents/notion-agent agents/clickup-agent

# Run coordinator + notion with provenance and Web UI (HTTP only).
coordinator-notion: web-build build
    ./scripts/run-agent.sh --http --provenance --web agents/coordinator-agent agents/notion-agent

# Full local dev stack: all primary dev agent packages, Web UI, provenance (HTTP only).
dev-all-agents: web-build build
    ./scripts/run-agent.sh --http --provenance --web agents/coordinator-agent tests/fixtures/agents/security-eval-agent agents/clickup-agent agents/extrospection-agent agents/notion-agent agents/slack-agent

# Run coordinator + extrospection + clickup + security-eval with provenance (HTTP only).
coordinator-extrospection-clickup: build
    ./scripts/run-agent.sh --http --provenance agents/coordinator-agent agents/extrospection-agent agents/clickup-agent tests/fixtures/agents/security-eval-agent

# Run coordinator + extrospection + security-eval via a2a stdio.
coordinator-extrospection: build
    ./scripts/run-agent.sh --stdio agents/coordinator-agent agents/extrospection-agent tests/fixtures/agents/security-eval-agent

# Same as `coordinator-extrospection`, but persists provenance to `provenance.db`.
coordinator-extrospection-provenance: build
    ./scripts/run-agent.sh --stdio --provenance agents/coordinator-agent agents/extrospection-agent tests/fixtures/agents/security-eval-agent

# --- Observability (OTEL) ---

# Start local OpenTelemetry stack (Collector + Prometheus + Tempo + Grafana).
otel-up:
    ./scripts/otel-stack.sh up

# Stop local OpenTelemetry stack.
otel-down:
    ./scripts/otel-stack.sh down

# Show local OpenTelemetry stack status.
otel-ps:
    ./scripts/otel-stack.sh ps

# Tail local OpenTelemetry stack logs.
otel-logs:
    ./scripts/otel-stack.sh logs

# Print a text summary of top latency consumers from Prometheus metrics (e.g. `just otel-summary 15m`).
otel-summary window='30m':
    ./scripts/otel-summary.sh {{window}}

# --- Demos & Task Daemon ---

# Run the HTTP Notion demo script (starts runner if needed and streams one request).
notion-demo:
    ./scripts/run-notion-demo.sh

# Stop the background runner started by `notion-demo`.
notion-demo-stop:
    ./scripts/stop-notion-demo.sh

# Run the HTTP Slack todo-extraction demo script.
slack-demo:
    ./scripts/run-slack-demo.sh

# Stop the background runner started by `slack-demo`.
slack-demo-stop:
    ./scripts/stop-slack-demo.sh

# Run one polling cycle of the local Slack task daemon.
task-daemon-slack-once:
    cargo run --release -p baml-task-daemon -- run --channel {{slack_channel}} --once

# Run the local Slack task daemon in watch mode.
task-daemon-slack:
    cargo run --release -p baml-task-daemon -- run --channel {{slack_channel}} --interval-seconds 120

# Run the leadership-oriented task-daemon demo flow (Slack -> LLM -> coordinator -> provenance).
task-daemon-demo:
    ./scripts/run-task-daemon-demo.sh

# Stop the coordinator backend used by `task-daemon-demo`.
task-daemon-demo-stop:
    ./scripts/stop-coordinator-demo.sh

# Run coordinator + notion HTTP demo and stream one coordinated request.
coordinator-demo:
    ./scripts/run-coordinator-demo.sh

# Stop the background runner started by `coordinator-demo`.
coordinator-demo-stop:
    ./scripts/stop-coordinator-demo.sh

# --- Format, Lint & Test ---

fmt:
    cargo fmt --all

clippy:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# CI parity: single workspace pass with the union feature set (requires `cargo-nextest` and `OPENROUTER_API_KEY`).
test:
    OTEL_SDK_DISABLED=true OTEL_TRACES_EXPORTER=none OTEL_METRICS_EXPORTER=none OTEL_LOGS_EXPORTER=none OTEL_EXPORTER_OTLP_ENDPOINT="" cargo nextest run --workspace --locked --profile ci-merged --no-fail-fast --features {{ci_features}}

# `test` without the tests that call a model: for when no LLM provider is reachable (no key, no credits).
test-no-llm:
    OTEL_SDK_DISABLED=true OTEL_TRACES_EXPORTER=none OTEL_METRICS_EXPORTER=none OTEL_LOGS_EXPORTER=none OTEL_EXPORTER_OTLP_ENDPOINT="" cargo nextest run --workspace --locked --profile ci-merged --no-fail-fast --features {{no_llm_features}} -E 'not test(test_e2e_llm_interceptor_with_baml_execution)'

# Sub-second policy and contract tests: typed provenance identities, metamodel vocabulary, OpenAPI snapshot.
test-policy:
    cargo nextest run -p baml-rt-provenance -p baml-rt-api -E 'binary(purity_policy_test) | binary(metamodel_consistency_test) | test(get_openapi_json_returns_spec)'

# Compile the full `test` suite without running it.
test-build:
    cargo nextest run --workspace --features {{ci_features}} --no-run

# Run one package's tests with its own default feature set (e.g. `just test-crate baml-rt-provenance`).
test-crate crate:
    cargo nextest run -p {{crate}}

# End-to-end test for the v2 TS tool authoring loop (needs node + npm + network).
tool-e2e:
    KARAKARA_TOOL_E2E=1 cargo test -p karakara-os --test tool_e2e -- --nocapture

# Run workspace unit tests that don't need FalkorDB or API keys.
test-unit:
    cargo nextest run --workspace --features baml-rt-builder/http-tools,baml-rt-builder/dev-tools,baml-agent-runner/http-tools,baml-agent-runner/memory

# Per-file #[test] counts under `crates/`.
test-inventory:
    ./scripts/test-inventory.sh

# --- CLI, Release & Sandbox ---

# SDK CLI: workspace integrity check.
doctor:
    cargo run --release -p karakara-os -- doctor

# SDK CLI: list all registered tools.
list-tools:
    cargo run --release -p karakara-os -- list-tools

# SDK CLI: list all agent packages.
list-agents:
    cargo run --release -p karakara-os -- list-agents

workspace-version:
    bash scripts/release/workspace-version.sh

bump-version kind:
    bash scripts/release/bump-workspace-version.sh {{kind}}

publish-release *ARGS:
    bash scripts/release/publish-deploy-release.sh {{ARGS}}

# Cluster-free Helm template check for the parked runner probes contract.
helm-probe-check:
    ./scripts/test-helm-runner-probes.sh

# Build, launch, and probe the local runner + Web UI OCI container (`podman` or `docker`).
container-up *ARGS:
    cargo xtask container-up {{ARGS}}

# Stop and remove the local runner OCI container (pass `--purge-volume` / `--purge-image` as needed).
container-down *ARGS:
    cargo xtask container-down {{ARGS}}

# Build the blessed `node` tool runtime image (P4.9) with Podman or Docker.
tool-runtime-image:
    ./scripts/tool-runtime-image.sh

# Real-VM lane for the v2 Sandbox tier (needs `/dev/kvm`, docker, and localhost:5001 registry).
test-kvm:
    ./scripts/test-kvm.sh

# Deterministic parser smoke (fuzz targets live under `crates/baml-tool-supervisor/fuzz`).
tool-supervisor-fuzz-smoke:
    cargo test -p baml-tool-supervisor --test parser_fuzz_smoke
