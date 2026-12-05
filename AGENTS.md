# Repository Guidelines

## Project Structure & Module Organization
This repository is a Rust workspace centered on `crates/`, which holds the runtime, runner, builder, tool, integration, and support crates. Product agents live in `agents/<agent-name>/`; reusable and test-only agents live in `tests/fixtures/agents/`. External-tool authoring SDKs live in `sdk/<language>/`. The Vue UI is isolated in `web/`. Container definitions, deployment configuration, and observability assets live in `operations/`. Documentation lives in `docs/` — see [`docs/README.md`](docs/README.md) for the assertion / reference / runbook map.

Use `tests/fixtures/baml_src/` for shared test schemas, and `crates/test-support` for common test helpers instead of copying setup code. The root `baml_src/host/` directory contains production host-compaction assets.

## Build, Test, and Development Commands
- `just check-host`: verify host build prerequisites (`typescript@6`, plus `dbus-1` / `libcap-ng` on Linux).
- `just build` (alias `just build-release`) or `just build-debug`: build `karak` and `baml-tool-supervisor` in release or debug mode.
- `just runner`: build and start the local platform on `127.0.0.1:18080` (`karak serve`).
- `just web-build`: install web dependencies and build the Vite app in `web/dist`.
- `just fmt`: run workspace formatting.
- `just clippy`: run `cargo clippy --workspace --all-targets --all-features -- -D warnings`.
- `just test`: run the full `cargo nextest` LLM and non-LLM suites with CI-like flags.
- `just test-unit` or `just test-crate baml-rt-provenance`: faster local verification.
- `just regen-fixtures`: regenerate committed agent artifacts such as `baml_src/_baml_runtime.baml` and `src/baml-runtime.d.ts`.
- `just helm-probe-check`: cluster-free Helm template check for the parked chart (`operations/deployment/helm/karakara-os/`).
- `just container-up` / `just container-down`: build, probe, and tear down the standalone runner + Web UI OCI container via `crates/xtask` (`cargo xtask`, `podman` or `docker`).

## Coding Style & Naming Conventions
Rust uses edition 2024 and nightly `rustfmt`; keep formatting tool-driven, with grouped imports and a 100-column width. Use `snake_case` for Rust modules, files, and tests. TypeScript/Vue in `web/` and `agents/` follows Prettier defaults here: 2-space indentation, semicolons, double quotes, and trailing commas. Prefix intentionally unused TS variables with `_` to satisfy ESLint.

Do not hand-edit generated runtime files without immediately regenerating them. Keep `justfile` recipes single-line (`justfile` = menu, `scripts/` = kitchen); place multi-step shell logic in parameterized scripts under `scripts/` (sourcing `scripts/lib/dev-env.sh` where needed) with Apache-2.0 SPDX headers, validated via `bash scripts/check-shell-hygiene.sh`.

## Testing Guidelines
Prefer authority E2E and vertical slices, then boundary `insta` snapshots and `*_matrix` tables—not TDD-style per-variant unit shards. Put crate-specific tests in `crates/*/tests/*.rs`; share helpers through `crates/test-support`; keep agent fixtures in `tests/fixtures/agents/`. Use `#[tokio::test]` for async surfaces. One authoritative E2E per behavior; see `docs/assertions/testing-handbook.md`.

## Commit & Pull Request Guidelines
Recent history follows Conventional Commit prefixes such as `feat:`, `fix:`, `test:`, and `docs:`. Keep subjects imperative and scoped to one change. PRs should describe affected crates or agents, list the commands you ran (`just test-unit`, `just clippy`, etc.), call out regenerated fixtures, and include screenshots only for `web/` UI changes. Link the issue when relevant.

## Configuration & Generated Assets
Keep secrets in `.env` or `fnox.toml`; never commit tokens.
