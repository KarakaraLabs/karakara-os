# Karakara CLI Reference

The unified **`karak`** binary is the only user-facing entrypoint for Karakara OS:

- **`karak serve`** — run the platform (HTTP A2A, repository, provenance, config)
- **SDK subcommands** — scaffold, install, chat, eval, registry, external tool build/publish

For HTTP API details (deploy, A2A, auth tiers), see [`agent-runner.md`](agent-runner.md).

## Installation

See [`INSTALL.md`](../../INSTALL.md). From a clone:

```bash
cargo build --release -p karakara-os --all-features
./target/release/karak --help
```

Local dev shortcuts: `just build`, `just runner` (build + start on `127.0.0.1:18080`).

## Migration from `baml-agent-runner`

| Before | After |
|--------|-------|
| `baml-agent-runner --serve-http …` | `karak serve --serve-http …` |

`build`, `regen`, and `push` are not registered on `karak`.

## Project config

`karak init` creates `karakara.toml`:

```toml
[runner]
url = "http://127.0.0.1:18080"
token_env = "RUNNER_TOKEN"

[project]
default_agent = "my-agent"
agent_path = "./my-agent"
```

Resolution order: `--config` flag → `./karakara.toml` → `~/.config/karakara/config.toml`.

```bash
karakara config show
karakara config set runner.url http://127.0.0.1:18080
```

## Platform host

```bash
karak serve --serve-http 127.0.0.1:18080 \
  --repository-dir ./.repository \
  --state-dir ./.runner-state \
  --provenance-db ./provenance.db
```

All former `baml-agent-runner` flags are available on `serve` (flattened runner CLI). Set `RUNNER_TOKEN` (or pass via env) when operator routes should require auth.

## Primary developer loop

```bash
karak init --with-agent --agent-name support-bot --tags support,demo
karak skill install agent
# edit agent source only (manifest, baml_src/, src/)
karak install agent --path ./support-bot
karakara sync-types
karak chat --agent support-bot --instance default
karak eval run --min-pass-rate 0.9
```

For a Trusted or Service tool, publish and approve the toolset before an agent
pins it. Deployment checks the pinned node or endpoint and fails if it cannot
reach the declared target.

```bash
karak tool build ./tools/gpu
karak tool publish ./tools/gpu --trusted --approved-by ops --yes
karak publish --path ./tools/support-service --approved-by ops --yes
karak install agent --path ./support-bot
```

Trusted invocations are recorded as `TrustGranted` and `TrustedInvoke`
provenance events. Service deployment records `ServiceBound` after the live
endpoint and every approved tool schema pass verification.

| Command | Purpose |
|---------|---------|
| `install agent` | `POST /repository/publish` (server build) + `POST /deploy` |
| `publish` | Publish an agent source bundle or build, approve, and ingest a `.ktool` |
| `deploy --hash HASH --url URL` | Activate a published artifact |
| `sync-types` | Pull `_baml_runtime.baml` + `baml-runtime.d.ts` from `GET /repository/dev-artifacts` |

## Scaffolding

```bash
karak new-agent my-agent --template simple --tags support,demo
karak tool new --lang ts weather --bundle support  # TypeBox defineTool project
karak tool build ./weather                 # derive descriptor, manifest, and digest
karak tool test ./weather --input '{"message":"hi"}'
karak publish --path ./weather --yes       # vendor JS and ingest the .ktool
karak new-static-tool github   # platform-internal (monorepo contributors only)
```

Interactive mode: omit positional names (`karak new-agent`, `karak tool new`, …).

## Eval harness

```bash
karak eval init                    # writes eval/cases.toml from example
karak eval run --min-pass-rate 0.9
karak eval run --cases lifecycle-demo,smoke-one-shot
karak eval report                # prints eval/out/last-run.json
```

Eval talks to a **running** runner over HTTP:

1. **`POST /eval/sessions`** (operator auth) — optional ephemeral model override scope; eval run sends `X-Karakara-Eval-Session` on A2A turns.
2. **`POST /agents/{agent}/a2a`** — chat turns via `message.sendStream` (JSON-RPC `id` must use `corr-<millis>-<counter>` format).
3. **`POST /events/publish`** — ingress turns (fixture JSON on disk).

Manifest syntax: `crates/karakara/eval/cases.toml.example`. Turn modes:

- **`chat`** (default) — A2A user message; assert on task states and streamed text.
- **`ingress`** — publish host event fixture; assert on `contains` / `not_contains` in the publish response (non-empty `failures` fails the turn).

Flags: `--url`, `--model`, `--deploy` (publish+deploy agent path before eval), `--path`, `--runner-token`.

## Registry and diagnostics

Unchanged in role from the former SDK:

- `external-tool inspect` (enable/refresh were retired with the v1 runtime; publish with `karak tool publish`)
- `mcp list|enable|server|versions|tool`
- `export-snapshot-cache`, `snapshot-report`, `doctor`, `list-*`

(The v1 `sandbox-bind-sync`, `sandbox-oci-prepare`, and `check-external-tool`
commands were retired with the v1 bind/rootfs scaffold — external tools v2 uses
`karak tool new|build|publish|test` instead. `karak publish` auto-detects tool
projects and uses the same tool publish path.)

## Provenance verification

Verify the Provenance Log on demand and inspect the Runner's Ed25519 signing public key (see [`ADR-0002`](../adr/0002-tamper-evident-provenance-log.md)):

```bash
# Print the public key of a Runner that signs (never creates a key file)
karak provenance public-key --state-dir ./.runner-state
karak provenance public-key --key-file /path/to/provenance-signing.key --json

# Verify the database of a stopped Runner, or a copy made while it was stopped
KEY=$(karak provenance public-key --state-dir ./.runner-state)
karak provenance verify --provenance-db ./provenance.db --public-key "$KEY"

# Verify a log that was never signed (finds corruption, not tampering)
karak provenance verify --provenance-db ./provenance.db --hashes-only

# Verify a live remote SurrealDB store (optionally scoped to one chain).
# Credentials are read from SURREAL_USER and SURREAL_PASS.
karak provenance verify \
  --surreal-endpoint ws://surrealdb:8000 \
  --public-key "$KEY" \
  --context my-context-id

# After a key rotation, pass both the older and current public keys
karak provenance verify \
  --provenance-db ./provenance.db \
  --public-key "$OLD_KEY" \
  --public-key "$NEW_KEY"
```

- **Choose what to require:** pass a trusted public key, or `--hashes-only`; they are mutually exclusive, and giving neither is an error. The database is never asked whether signing was on, because an attacker could change the answer.
  - With a public key, every chain must have a valid Signed Head. A new chain on a live database has none until the next signing sweep (30 seconds by default): retry after it.
  - With `--hashes-only`, the result is "hashes consistent, NOT tamper-proof": anyone with database access can recompute the hashes.
- **Failures:** any failed check, an unknown chain, a missing directory, namespace or database, and a log without chains all exit non-zero. A failure never affects a running Runner.
- **Does not change provenance records:** opening a SurrealKV directory still writes its `LOCK` file and may run recovery.
- **Database locking:** a running Runner holds an exclusive lock on its `--provenance-db` directory. Stop the Runner and verify the directory, or a copy made **while the Runner is stopped**; a copy of a running Runner's directory can be inconsistent. A log in a remote SurrealDB can be verified live with `--surreal-endpoint`.
- **Not detected:** without the key, someone with database access can still rewrite entries after the last remaining Signed Head, delete newer Signed Heads to enlarge that tail, roll back to an older state, or delete a whole chain with all its rows ([ADR-0002 §7](../adr/0002-tamper-evident-provenance-log.md#7-trust-in-the-operator)).
- **Explicit trust and key rotation:** trusted public keys must always be passed via `--public-key` (repeatable) or `--public-key-file` (one 64-char hex key per line); trust is never taken from the database. A Signed Head made with an unsupplied key fails verification and names its `key_id`. After rotating the signing key, **older public keys must also be passed** alongside the current key so historical Signed Heads remain trusted.
- **Scope flags:** omit chain flags to verify every chain, or pass `--chain <chain_id>`, `--context <context_id>`, or `--lifecycle`. Pass `--json` for machine-readable output: `mode`, `valid`, `result` and `chains`.
- **Non-failing reports:** missing offloaded blobs (`body unavailable`), pending graph projections, `event_id`s shared by distinct events, and the count of entries after the last Signed Head (not protected by a signature yet) are reported without failing verification.

### Provenance Exports

`karak provenance export` downloads a signed file for one Context or Task, and `karak provenance verify-export` checks it offline. See [`provenance-export.md`](provenance-export.md).

```bash
karak provenance export --context my-context-id --output export.jsonl
karak provenance verify-export export.jsonl --public-key "$KEY"
```

## Skills

```bash
karak skill install agent   # Cursor skill: agent authoring
karak skill install tool    # Cursor skill: external tool authoring
```

Bundled skills live under `crates/karakara/skills/`.

## Authentication

Operator routes accept `X-Runner-Token` or `--runner-token` / `RUNNER_TOKEN` env (see `karakara.toml` `runner.token_env`).

Public routes (no token): discovery, A2A, `/events/publish`, read-only `/repository/*` including **`GET /repository/dev-artifacts`**.

## Server-generated dev artifacts

On **`POST /repository/publish`**, the runner captures `_baml_runtime.baml` and `src/baml-runtime.d.ts` from the build workspace and stores them in the repository blob store (keyed by content hash).

```bash
# After publish
karakara sync-types --path ./my-agent
# or
curl 'http://127.0.0.1:18080/repository/dev-artifacts?agent=my-agent'
curl 'http://127.0.0.1:18080/repository/dev-artifacts?hash=<content-hash>'
```

Response `status`: `ok` | `not_found` | `not_implemented` (hash unknown or artifacts not yet published).
