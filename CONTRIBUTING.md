# Contributing to Karakara OS

Thanks for your interest in contributing! This guide covers how to build, test,
lint, and submit changes. By participating you agree to abide by our
[Code of Conduct](CODE_OF_CONDUCT.md).

## Prerequisites

Karakara OS is a Rust workspace (edition 2024) with the toolchain pinned via
`rust-toolchain.toml`, so `rustup` selects the right version automatically.

Some build and test paths link the runner binary and exercise the agent build
pipeline, which need system-level dependencies and TypeScript on `PATH`:

```bash
# Linux host dependencies (installed in the runner image; absent on a fresh host)
sudo apt install -y libdbus-1-dev libcap-ng-dev pkg-config

# TypeScript 6.x is required for the agent build pipeline
npm install -g typescript@6
```

- `libdbus-1-dev` — pulled in via the secret-resolver chain (`fnox` → `keyring`).
- `libcap-ng-dev` — pulled in via `microsandbox` for the runner sandbox boundary.
- `typescript@6` — the canonical `tsconfig.json` uses `moduleResolution: "bundler"`.

Run `just check-host` to verify these are present before a release build. On
non-Linux hosts the Linux-only checks are skipped.

A C linker is also required to compile any crate (`sudo dnf install -y gcc` on
Fedora, `sudo apt install -y build-essential` on Debian/Ubuntu, Xcode Command
Line Tools on macOS). The container recipes (`just container-up` /
`just container-down`) run `cargo xtask`; see
[`docs/runbooks/local-containers.md`](docs/runbooks/local-containers.md#host-prerequisites)
for details.

### Secrets for tests

API keys for tests are resolved through `fnox.toml` via `FnoxFileSecretResolver`.
The file maps secret names to values with a `default` field. Create `fnox.toml`
in the project root locally. The model used by LLM tests is controlled by the
`BAML_TEST_MODEL` environment variable, which defaults to `x-ai/grok-4.3`.

## Build

```bash
just check-host          # verify host build prerequisites
just build               # release karak + baml-tool-supervisor (alias: just build-release)
just build-debug         # debug build
cargo build              # nightly pinned via rust-toolchain.toml
cargo build --release
```

## Test

```bash
cargo test                          # runs default-members only
cargo test --workspace              # runs all crates
cargo test -- --nocapture

# Run a single test
cargo test test_name
cargo test -p baml-rt test_name     # specific crate

# Feature-gated LLM test suites (require API keys)
cargo test -p baml-rt --features llm-tests -j 1
```

For a CI-parity run, use [`cargo-nextest`](https://nexte.st/):

```bash
cargo install cargo-nextest         # once
just test                           # full workspace pass, without the tests that call a model
just test-llm                       # only the tests that call a model (needs OPENROUTER_API_KEY)
just test-unit                      # tests that need no API keys or external services
just test-crate <crate>             # a single crate's tests
```

## Lint and format

Run these before committing — CI enforces them:

```bash
just fmt                                            # cargo fmt --all
just clippy                                         # cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --check
bash scripts/check-shell-hygiene.sh
bash scripts/check-doc-links.sh
bash scripts/check-doc-claims.sh
python3 scripts/check-doc-mermaid.py
```

## Pre-commit hooks

The repository ships a [`pre-commit`](https://pre-commit.com/) configuration
(secret scanning, file checks, `cargo fmt`, `cargo clippy`, fixture
regeneration, shell/`justfile` hygiene, and BAML/Helm checks):

```bash
pip install pre-commit
pre-commit install                  # run the hooks on every commit
pre-commit run --all-files          # run them manually across the tree
```

## Continuous integration (fork PRs)

This repository is **public**. CI uses a **trusted / untrusted** split:

| Your PR is from… | What runs |
|------------------|-----------|
| A **fork** | GitHub-hosted jobs only: fmt, clippy, nextest **without** LLM tests, reuse, gitleaks. **No** API secrets, **no** self-hosted runners, **no** k8s pilot validation. |
| A **branch in this repo** (collaborator) | Full CI on self-hosted runners, including LLM tests and k8s pilot validation when paths match. |
| After **merge to `main`** | Full trusted CI on every push. |

Fork PRs may sit idle until a maintainer **approves** the workflow run (repo
setting). Full k8s validation runs on merge to `main` or via maintainer
`workflow_dispatch`.

See [`docs/runbooks/ci-security.md`](docs/runbooks/ci-security.md) for operator
settings (branch protection, runner groups, secrets).

## Branching, commit, and PR conventions

Karakara OS strictly follows **[Trunk-Based Development (TBD)](https://trunkbaseddevelopment.com/)** with `main` as the single source of truth:

- **Single source of truth:** `main` is always stable, deployable, and up to date.
- **Short-lived topic branches:** Branch directly from fresh `main` using a lowercase kebab-case prefix (`<type>/<short-slug>`). Keep branches small and focused on a single vertical slice (merged within 1–2 days). Use Cargo features or runtime config flags to gate larger multi-step work instead of long-lived feature branches.
- **Issue-first workflow:** Ensure a GitHub Issue exists before opening a pull request, and link it in the PR body with `Closes #<NUMBER>`.
- **Scoped Conventional Commits:** Format **every** commit subject, pull request title, and GitHub Issue title as `<type>(<scope>): <imperative summary>` following [Conventional Commits](https://www.conventionalcommits.org/) — always include a concise `(<scope>)` (for example `feat(cli): ...`, `fix(a2a): ...`, `docs(repo): ...`, `refactor(tools): ...`, `test(provenance): ...`, `chore(ci): ...`).
- **Squash and Merge (linear history):** Pull requests are integrated into `main` via **Squash and Merge** so that one PR produces one atomic Conventional Commit on `main` and a clean Release Please changelog entry. Remote head branches are deleted automatically on merge.

### Workflow at a glance

```mermaid
flowchart LR
  Main(["main (fresh)"]) --> Branch["Topic branch<br/>type/short-slug"]
  Branch --> Verify["Local checks<br/>fmt, clippy, tests, reuse"]
  Verify --> Commit["Scoped Conventional Commit<br/>type(scope): summary"]
  Commit --> PR["Pull request<br/>Closes #N"]
  PR --> Gate{"Checks<br/>green?"}
  Gate -->|"fail"| Rework{{"Fix on branch"}}
  Rework --> Verify
  Gate -->|"pass"| Squash(["Squash and merge"])
  Squash --> Cleanup["Reset local main<br/>switch, pull, delete branch"]
  Cleanup --> Main

  classDef ok stroke:#0072B2,stroke-width:2px
  classDef deny stroke:#D55E00,stroke-width:2px
  class Main,Squash ok
  class Rework deny
```

### Branch naming prefixes

- `feat/<short-slug>` — new feature or runtime capability
- `fix/<short-slug>` — bug fix or regression fix
- `docs/<short-slug>` — documentation, diagrams, or runbooks
- `refactor/<short-slug>` — code restructuring without behavioral change
- `test/<short-slug>` — authority E2E, snapshot, or matrix tests
- `chore/<short-slug>` — tooling, dependencies, CI, or repository hygiene

### Step-by-step contributor lifecycle

1. **Start from fresh `main`:**
   ```bash
   git switch main
   git pull --ff-only origin main
   ```
2. **Create a short-lived topic branch:**
   ```bash
   git switch -c feat/short-slug
   ```
3. **Develop and verify locally:**
   ```bash
   just fmt
   just clippy
   just test-crate <affected-crate>   # or just test-unit
   reuse lint
   ```
4. **Commit with a scoped Conventional Commit, push, and open a PR:**
   ```bash
   git add <files>
   git commit -m "feat(scope): summarize change imperatively"
   git push -u origin feat/short-slug
   ```
   Open your pull request against `main`, complete [`.github/PULL_REQUEST_TEMPLATE.md`](.github/PULL_REQUEST_TEMPLATE.md), and link the issue with `Closes #<NUMBER>`.
5. **Post-merge local cleanup (after Squash and Merge):**
   ```bash
   git switch main && git pull --ff-only origin main && git branch -d feat/short-slug
   ```
   *(If `git branch -d` warns that the squash-merged branch is not ancestor-merged, use `git branch -D feat/short-slug`.)*

### Documentation & style guidelines

- Keep documentation user-focused, describe current behavior (no version-history notes in comments), and avoid decorative emojis in code, scripts, and commit messages.
- Follow [`docs/assertions/accessibility.md`](docs/assertions/accessibility.md) for all Mermaid diagrams (theme-native fills, redundant shapes and edge labels, Okabe–Ito stroke accents).

## Licensing

Karakara OS is licensed under the **[Apache License, Version 2.0](LICENSE)**
only. There is no separate “SPDX license” — `Apache-2.0` is the standard
[SPDX](https://spdx.org/licenses/) identifier for that same legal text.

| Declaration | Meaning |
|-------------|---------|
| [`LICENSE`](LICENSE) | Full Apache 2.0 legal text |
| [`NOTICE`](NOTICE) | Copyright and attribution |
| Root [`Cargo.toml`](Cargo.toml) `[workspace.package].license` | Crate metadata (`Apache-2.0`) |
| Source `# SPDX-License-Identifier: Apache-2.0` | Per-file tag (REUSE) |
| [`REUSE.toml`](REUSE.toml) bulk annotations | Config, docs, generated trees |

Use **`Apache-2.0`** everywhere for first-party work. Do not use `MIT`, bare
`Apache`, or other identifiers unless you are documenting **third-party**
upstream code (see `REUSE.toml`).

### REUSE compliance

The repository follows [REUSE 3.3](https://reuse.software): every tracked file
must carry copyright and license metadata. The `reuse` CI job fails if anything
is missing.

New hand-written source needs a two-line SPDX header (comment style for the
language: `//`, `#`, `<!-- -->`):

```rust
// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0
```

Generate headers with the `reuse` CLI:

```bash
reuse annotate --copyright "Karakara Labs" --license Apache-2.0 \
  --year 2026 --merge-copyrights path/to/new_file.rs
```

Generated trees, content-hashed agent/fixture bundles, configuration, docs, and
other non-headered paths are covered in bulk via [`REUSE.toml`](REUSE.toml) —
add new paths there when needed. Verify locally:

```bash
reuse lint
```

## Where to look next

- `README.md` — workspace architecture and runtime flow.
- `AGENTS.md` — pointer hub for build commands, crate map, and doc map entry.
- `docs/README.md` — documentation map (assertions, reference, runbooks).
- `docs/` — design notes, agent-authoring guides, and testing documentation.

We review pull requests as quickly as we can. Thank you for contributing!
