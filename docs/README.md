# Documentation map

Karakara OS docs are split by purpose. **Assertions** are normative rules for agents and
reviewers. **Reference** describes current behavior. **Runbooks** cover install, test, demo, and
operations.

Assertions were validated against the codebase as of **2026-06-03**. When changing
subsystems, capture invariants in the relevant assertion doc (see
[`testing-handbook.md`](assertions/testing-handbook.md)) and update it in the same PR.

## Assertions (`docs/assertions/`)

Rules that must hold — guide agentic workflow, codegen, and review.

| Doc | Purpose |
|-----|---------|
| [karakara-runtime-thesis.md](assertions/karakara-runtime-thesis.md) | Core runtime boundary, host-mediated effects, graph-first reads |
| [how-to-write-agents.md](assertions/how-to-write-agents.md) | Primary agent-author onboarding |
| [agent-patterns.md](assertions/agent-patterns.md) | High-leverage agent patterns (structured tool output vs UX) |
| [intent-based-planning-and-session-prompting.md](assertions/intent-based-planning-and-session-prompting.md) | Plan-anchored prompting and session template ordering |
| [baml-rt-conversation-spec.md](assertions/baml-rt-conversation-spec.md) | Normative conversation boundaries and invariants |
| [citable-history-and-checked-citations.md](assertions/citable-history-and-checked-citations.md) | Citation contract (`#N` / `@N`) |
| [baml-conversation-history-jinja-audit.md](assertions/baml-conversation-history-jinja-audit.md) | BAML injection: `conversation_transcript` only |
| [host-to-agent-event-delivery.md](assertions/host-to-agent-event-delivery.md) | Event intake, subscriptions, dispatch model |
| [drift-catalogue.md](assertions/drift-catalogue.md) | Plan-anchored drift scoring scenarios |
| [production-rust.md](assertions/production-rust.md) | Production Rust patterns and anti-patterns |
| [testing-handbook.md](assertions/testing-handbook.md) | Enforced test strategy: E2E authority, boundary snapshots, matrices; TDD shards de-prioritized |
| [tool-mvp-checklist.md](assertions/tool-mvp-checklist.md) | Pre-merge checklist for new host tools |
| [karakara-gate.md](assertions/karakara-gate.md) | Deterministic pre-action grounding (`ParseArtifact`, sign taxonomy, P4 ambiguity gate) |
| [accessibility.md](assertions/accessibility.md) | Accessibility & diagram standards (colorblind-safe Mermaid, shapes, future UI/CLI scope) |

## Reference (`docs/reference/`)

System-as-is: APIs, contracts, and current behavior.

| Doc | Purpose |
|-----|---------|
| [agent-runner.md](reference/agent-runner.md) | Runner CLI, HTTP API, deploy, auth tiers |
| [karakara-cli.md](reference/karakara-cli.md) | `karak` command reference (`serve`, install, eval, …) |
| [provenance-export.md](reference/provenance-export.md) | Signed, offline-verifiable export of a Context or Task: format, route, CLI |
| [host-tool-guide.md](reference/host-tool-guide.md) | External, sandbox, and static host tools |
| [karakara-mcp-support.md](reference/karakara-mcp-support.md) | MCP config, registry, build, runtime, pooling |
| [repository-api-contract.md](reference/repository-api-contract.md) | Publish/entries/blob HTTP contract |
| [deployment-lifecycle-contract.md](reference/deployment-lifecycle-contract.md) | Deploy semantics and restore policy |
| [baml-rt-repository-design.md](reference/baml-rt-repository-design.md) | Repository and hash crate design |
| [agent-conversation-crate.md](reference/agent-conversation-crate.md) | `baml-rt-conversation` crate map |
| [metrics-inventory.md](reference/metrics-inventory.md) | Exported OTLP metric names |
| [otel-trace-instrumentation-guide.md](reference/otel-trace-instrumentation-guide.md) | OTel span instrumentation patterns |
| [otel-metrics-instrumentation-guide.md](reference/otel-metrics-instrumentation-guide.md) | OTel metrics patterns and local stack |
| [task-daemon-event-contract.md](reference/task-daemon-event-contract.md) | Wire envelope `host.source-records.v1` |
| [slack-tool.md](reference/slack-tool.md) | Slack read-only tool reference |
| [tool-supervisor.md](reference/tool-supervisor.md) | Guest supervisor: wire, bundle verify, worker isolation, reveal secrets, DevBackend |

## Workflows & CI (`docs/workflows/`)

GitHub Actions workflows, runner architecture, required secrets/variables, and zero-cost public-repo alternatives.

| Doc | Purpose |
|-----|---------|
| [README.md](workflows/README.md) | Master inventory of all 10 GitHub Actions workflows, triggers, status, and CLI commands |
| [runners-and-zero-cost-alternatives.md](workflows/runners-and-zero-cost-alternatives.md) | Runner map (`ubuntu-latest` vs self-hosted `arc-runner-set`) and `$0` migration paths |
| [secrets-variables-and-external-ties.md](workflows/secrets-variables-and-external-ties.md) | Matrix of `secrets.*`, `vars.*`, `fnox.toml`, `.env.example`, GHCR, BAML fork, and Git LFS |

## Runbooks (`docs/runbooks/`)

Install, test, demo, and operate.

| Doc | Purpose |
|-----|---------|
| [getting-started.md](runbooks/getting-started.md) | Build from source, local runner, example `just` flows, tests, and observability |
| [local-containers.md](runbooks/local-containers.md) | Local Podman/Docker runner + Web UI build, `cargo xtask` / `just container-up` CLI, and zero-LLM verification |
| [k8s-pilot-operator-guide.md](runbooks/k8s-pilot-operator-guide.md) | Parked Helm chart guide (dormant pilot) |
| [ci-security.md](runbooks/ci-security.md) | Public-repo CI trust model and GitHub settings |
| [task-daemon.md](runbooks/task-daemon.md) | Task-daemon user guide |
| [how-to-write-a-typescript-tool-with-the-karakara-sdk-and-karak-cli.md](runbooks/how-to-write-a-typescript-tool-with-the-karakara-sdk-and-karak-cli.md) | TypeScript SDK tool authoring from scaffold through deployment |
| [meteo-tool README](../examples/external-tools/meteo-tool/README.md) | External tool v2: build, test, publish, deploy, chat |
| [coordinator-demo.md](runbooks/coordinator-demo.md) | Coordinator delegation demo |
| [notion-demo.md](runbooks/notion-demo.md) | Notion agent demo |
| [slack-it-requirements.md](runbooks/slack-it-requirements.md) | Slack Business+ IT questionnaire |
| [binary-release-guide.md](runbooks/binary-release-guide.md) | Automated and manual prebuilt Linux binary releases (`karak`) |

## Crate-local docs

Co-located with implementation; linked from reference or assertions as needed.

| Path | Type |
|------|------|
| [crates/baml-rt-a2a/docs/INVARIANTS_AND_LIVENESS.md](../crates/baml-rt-a2a/docs/INVARIANTS_AND_LIVENESS.md) | assertion |
| [crates/baml-rt-tools/docs/llm_json_boundary.md](../crates/baml-rt-tools/docs/llm_json_boundary.md) | assertion |
| [crates/baml-rt-api/docs/A2A_COMPLIANCE.md](../crates/baml-rt-api/docs/A2A_COMPLIANCE.md) | reference |
| [crates/baml-rt-api/docs/OTEL_COMPLIANCE.md](../crates/baml-rt-api/docs/OTEL_COMPLIANCE.md) | reference |
| [crates/baml-rt-a2a/docs/A2A_SESSION_CHANNEL_DESIGN.md](../crates/baml-rt-a2a/docs/A2A_SESSION_CHANNEL_DESIGN.md) | reference |
| [crates/baml-rt-provenance/PROV_MAPPING.md](../crates/baml-rt-provenance/PROV_MAPPING.md) | reference |

## Reading order by role

| Role | Start here |
|------|------------|
| AI agent in repo | [AGENTS.md](../AGENTS.md) → assertions |
| Agent author | [how-to-write-agents.md](assertions/how-to-write-agents.md) → [agent-patterns.md](assertions/agent-patterns.md) |
| TypeScript tool author | [how-to-write-a-typescript-tool-with-the-karakara-sdk-and-karak-cli.md](runbooks/how-to-write-a-typescript-tool-with-the-karakara-sdk-and-karak-cli.md) |
| Rust tool author | [host-tool-guide.md](reference/host-tool-guide.md) → [tool-mvp-checklist.md](assertions/tool-mvp-checklist.md) |
| Operator / K8s (dormant) | [k8s-pilot-operator-guide.md](runbooks/k8s-pilot-operator-guide.md) → [agent-runner.md](reference/agent-runner.md) |
| Observability | [metrics-inventory.md](reference/metrics-inventory.md) → OTel guides |
| Testing | [testing-handbook.md](assertions/testing-handbook.md) |
| Operator UI | [`web/README.md`](../web/README.md) → provenance + chat views |
