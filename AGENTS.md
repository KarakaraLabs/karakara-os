# Repository Guidelines

Guidance for human contributors and AI agents working in this repository. Deep docs live in [`docs/README.md`](docs/README.md); architecture overview and full crate tree live in [`README.md`](README.md).

## Project Structure & Module Organization
This repository is a Rust workspace centered on `crates/`. Product agents live in `agents/<agent-name>/`; reusable and test-only agents live in `tests/fixtures/agents/`. External-tool authoring SDKs live in `sdk/<language>/`. The Vue UI is isolated in `web/`. Container definitions, deployment configuration, and observability assets live in `operations/`.

Use `tests/fixtures/baml_src/` for shared test schemas, and `crates/test-support` for common test helpers instead of copying setup code. The root `baml_src/host/` directory contains production host-compaction assets.

## Build, Test, and Development Commands
Run `just --list` for the full self-documented command menu (`justfile`). Key verification commands:
- `just fmt`: format workspace (`cargo fmt --all`).
- `just clippy`: `cargo clippy --workspace --all-targets --all-features -- -D warnings`.
- `just check-docs`: fast static doc-link, doc-claim, Mermaid, BAML transcript, and shell/`justfile` hygiene checks.
- `just test-policy`: sub-second policy and contract tests (run after changing a provenance event, vocabulary key, or HTTP API DTO).
- `just test`: full `cargo nextest` workspace suite without LLM-calling tests (no API key needed; `just test-llm` runs the model-calling lane).
- `just test-crate <crate>` or `cargo test <test_name>`: faster local verification.
- `just regen-fixtures`: regenerate committed agent artifacts (`baml_src/_baml_runtime.baml`, `src/baml-runtime.d.ts`) after BAML/tool contract changes.

## Documentation Map

| Role | Doc |
|------|-----|
| **Doc index** | [`docs/README.md`](docs/README.md) |
| Agent author | [`docs/assertions/how-to-write-agents.md`](docs/assertions/how-to-write-agents.md) |
| Runtime thesis / invariants | [`docs/assertions/karakara-runtime-thesis.md`](docs/assertions/karakara-runtime-thesis.md) |
| Conversation spec | [`docs/assertions/baml-rt-conversation-spec.md`](docs/assertions/baml-rt-conversation-spec.md) |
| Rust review canon | [`docs/assertions/production-rust.md`](docs/assertions/production-rust.md) |
| Testing philosophy | [`docs/assertions/testing-handbook.md`](docs/assertions/testing-handbook.md) |
| Runner / HTTP API | [`docs/reference/agent-runner.md`](docs/reference/agent-runner.md) |
| CLI (`karak`) | [`docs/reference/karakara-cli.md`](docs/reference/karakara-cli.md) |
| Host tools / MCP | [`docs/reference/host-tool-guide.md`](docs/reference/host-tool-guide.md), [`docs/reference/karakara-mcp-support.md`](docs/reference/karakara-mcp-support.md) |
| K8s operator (dormant pilot) | [`docs/runbooks/k8s-pilot-operator-guide.md`](docs/runbooks/k8s-pilot-operator-guide.md) |
| OTel metrics | [`docs/reference/metrics-inventory.md`](docs/reference/metrics-inventory.md) |
| Architecture & crate map | [`README.md`](README.md) |

## Key Conventions

- **Host tools:** session FSM in Rust; JS never mediates execution — [`docs/assertions/how-to-write-agents.md`](docs/assertions/how-to-write-agents.md) §3
- **Graph-first reads:** traverse edges, never parse node ID prefixes — [`docs/assertions/karakara-runtime-thesis.md`](docs/assertions/karakara-runtime-thesis.md)
- **Best conversation example:** `tests/fixtures/agents/task-lifecycle-demo/src/index.ts`
- **Worktree sessions:** one plain command per shell call, run from the worktree root; change files with the edit tool. The worktree guard refuses heredocs and compound commands.
- **CI:** single nextest workspace job; doc-only changes skip Rust CI (`docs/**`)
- **Release builds:** `cargo build --profile release-dist` for prebuilt binary reproduction

## Coding Style & Naming Conventions
Rust uses edition 2024 and nightly `rustfmt`; keep formatting tool-driven, with grouped imports and a 100-column width. Use `snake_case` for Rust modules, files, and tests. TypeScript/Vue in `web/` and `agents/` follows Prettier defaults here: 2-space indentation, semicolons, double quotes, and trailing commas. Prefix intentionally unused TS variables with `_` to satisfy ESLint.

Do not hand-edit generated runtime files without immediately regenerating them. Keep `justfile` recipes single-line (`justfile` = menu, `scripts/` = kitchen); place multi-step shell logic in parameterized scripts under `scripts/` (sourcing `scripts/lib/dev-env.sh` where needed) with Apache-2.0 SPDX headers, validated via `bash scripts/check-shell-hygiene.sh`.

## Testing Guidelines
Prefer authority E2E and vertical slices, then boundary `insta` snapshots and `*_matrix` tables—not TDD-style per-variant unit shards. Put crate-specific tests in `crates/*/tests/*.rs`; share helpers through `crates/test-support`; keep agent fixtures in `tests/fixtures/agents/`. Use `#[tokio::test]` for async surfaces. One authoritative E2E per behavior; see `docs/assertions/testing-handbook.md`.

## Commit & Pull Request Guidelines
Recent history follows Conventional Commit prefixes such as `feat:`, `fix:`, `test:`, and `docs:`. Keep subjects imperative and scoped to one change. PRs should describe affected crates or agents, list the commands you ran (`just test-unit`, `just clippy`, `just check-docs`, etc.), call out regenerated fixtures, and include screenshots only for `web/` UI changes. Link the issue when relevant.

## Configuration, Secrets & Generated Assets
Keep secrets in `.env` or `fnox.toml` (via `FnoxFileSecretResolver`); never commit tokens. LLM test model: `BAML_TEST_MODEL` (default `x-ai/grok-4.3`).

## Agent skills

### Issue tracker

Issues and specs live as GitHub issues in `KarakaraLabs/karakara-os` (via `gh` CLI). See `docs/agents/issue-tracker.md`.

### Domain docs

Single-context layout (`GLOSSARY.md` and `docs/adr/` at the repo root). See `docs/agents/domain.md`.
