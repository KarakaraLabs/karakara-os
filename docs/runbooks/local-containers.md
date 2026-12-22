# Local Container Runbook (Podman & Docker)

Run the standalone Karakara OS platform (`karak serve` + built Vue operator Web UI) inside a local OCI container using [`operations/containers/runner.Dockerfile`](../../operations/containers/runner.Dockerfile) and the workspace [`crates/xtask`](../../crates/xtask/) Rust CLI (`just container-up` / `just container-down` or `cargo xtask container-up` / `container-down`).

> [!IMPORTANT]
> **Platform Validation Status:** End-to-end container builds, Web UI serving, and local lifecycle workflows are validated on **macOS (`aarch64` Apple Silicon with Podman)** and **Linux (`x86_64` Fedora 44+ with rootless Podman)**. Native **Linux `aarch64`** and **Docker** validation are tracked as follow-up verification.

---

## Architecture & Container Lifecycle

[`runner.Dockerfile`](../../operations/containers/runner.Dockerfile) uses a three-stage build and runs as non-root UID/GID `1000` with `WORKDIR /data` so embedded SurrealKV state (`./.runner-state` and `./.repository`) persists cleanly in a named volume.

```mermaid
flowchart TD
  CLI["crates/xtask<br/>(just container-up / cargo xtask)"] -->|"1. podman / docker build"| S1["Stage 1: builder (rust:1.100-bookworm)<br/>cargo build --release -p karakara-os (lld + cache mounts)"]
  CLI -->|"parallel stage"| S2["Stage 2: web-builder (node:22-bookworm-slim)<br/>npm ci / npm install && npx vite build"]
  S1 -->|"karak binary"| S3["Stage 3: runtime (debian:bookworm-slim, UID 1000)<br/>karak serve --serve-http 0.0.0.0:18080 --web-dir /app/web/dist"]
  S2 -->|"web/dist"| S3
  S3 -->|"mounts /data"| VOL[("Named Volume<br/>.runner-state + .repository")]
  S3 -->|"2. poll HTTP"| GATE{"Probes Ready?<br/>/healthz & /readyz == 200"}
  GATE -->|"pass"| LIVE(["Runner + Web UI Active<br/>/healthz, /readyz, /agents, /openapi.json, /"])
  GATE -->|"timeout / non-200"| FAIL{{"Probe Verification Failed"}}
  CLI -.->|"structured JSONL"| LOGS[("logs/containers.jsonl")]

  classDef ok stroke:#0072B2,stroke-width:2px
  classDef deny stroke:#D55E00,stroke-width:2px
  class LIVE,VOL ok
  class FAIL deny
```

---

## VM Resource Sizing (macOS)

Compiling the release Rust workspace (`surrealdb`, `quickjs`, `baml`) inside a Linux VM requires adequate RAM:

| Environment | Recommended Specs | Cold Build Time / Footprint | Notes |
|---|---|---|---|
| macOS — Podman (`libkrun`) / Docker Desktop / OrbStack / Colima | `6+ CPUs`, `8–10 GiB` RAM | ~22 min (`aarch64`; `cargo build` ~16m, `vite build` ~9s) | Uses `lld` + Cargo registry/git/target cache mounts |
| Linux (`x86_64`, Fedora 44+ rootless Podman) | Native host (`podman` + Rust toolchain + C linker; no host Node required) | `~632 MB` final image, `~40 MB` idle RSS (`karakara-runner`) | Validated end-to-end (`cargo xtask container-up` / `container-down`) |
| Constrained VM (`< 8 GiB` RAM) | Pass `--jobs 4` | Slower, lower peak RSS | Passes `--build-arg CARGO_BUILD_JOBS=4` |

---

## Host Prerequisites

`just container-up` and `just container-down` run `cargo xtask ...`, so the host needs a Rust toolchain, a C linker, and a container engine (`podman` preferred, `docker` as fallback). Node.js is **not** required on the host: the image builds the web UI inside the container.

| Host | Install |
|---|---|
| Fedora | `sudo dnf install -y gcc podman` |
| Debian / Ubuntu | `sudo apt install -y build-essential podman` |
| macOS | `xcode-select --install` and `brew install podman` |

Then install Rust once with `rustup` and load it into the current shell:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
. "$HOME/.cargo/env"
cargo --version
```

The first `cargo xtask` run downloads the `nightly` toolchain pinned by [`rust-toolchain.toml`](../../rust-toolchain.toml), so it takes longer than later runs. Common failures:

- `cargo: command not found` — Rust is not installed or `~/.cargo/bin` is not on `PATH` (run `. "$HOME/.cargo/env"`).
- `linker 'cc' not found` — the C compiler is missing (install `gcc` or `build-essential`).

### Without a Rust toolchain

On a host that only has a container engine, skip `xtask` and use the plain commands (replace `podman` with `docker` if needed):

```bash
podman build -f operations/containers/runner.Dockerfile -t karakara-os:local-test .
podman run -d --name karakara-runner -p 127.0.0.1:18080:18080 -v karakara-runner-data:/data karakara-os:local-test
curl -fsS http://127.0.0.1:18080/healthz && curl -fsS http://127.0.0.1:18080/readyz

# Cleanup
podman rm -f karakara-runner && podman volume rm -f karakara-runner-data
```

---

## Automated Workflow (`cargo xtask` / `just`)

See [Host Prerequisites](#host-prerequisites). Uses `podman` or `docker` (auto-detected, preferring `podman`):

```bash
# Build image, start container on 127.0.0.1:18080, mount /data volume,
# and verify /healthz, /readyz, /agents, /openapi.json, and / (Web UI)
just container-up
# (or directly: cargo xtask container-up)

# Reuse built image without rebuilding (optionally pass .env for LLM keys)
just container-up --skip-build --env-file .env

# Cap Cargo parallelism on memory-constrained VMs
just container-up --jobs 4

# Stop and remove container (add --purge-volume / --purge-image as needed)
just container-down --purge-volume
```

---

## Verifying Agents in the Web UI

A fresh container starts with **0 deployed agents** (`existing_deployments=0`), so `http://127.0.0.1:18080` renders an empty agent list until at least one agent is installed.

### 1. Zero-LLM Agent (No API Key or Host Rust Build Required)
Deploy the pure QuickJS [`stream-js-tool`](../../tests/fixtures/agents/stream-js-tool/src/index.ts) fixture agent using the `/usr/local/bin/karak` binary already bundled inside the container image (replace `podman` with `docker` if using Docker):

```bash
podman run --rm \
  --network container:karakara-runner \
  -v "$(pwd):/workspace:ro" \
  -w /workspace \
  --entrypoint /usr/local/bin/karak \
  karakara-os:local-test \
  install agent \
    --path /workspace/tests/fixtures/agents/stream-js-tool \
    --repository-url http://127.0.0.1:18080/repository \
    --url http://127.0.0.1:18080
```

*(If you also have `karak` installed natively on your host, you can run `karak install agent --path tests/fixtures/agents/stream-js-tool --repository-url http://127.0.0.1:18080/repository --url http://127.0.0.1:18080` directly.)*

Open `http://127.0.0.1:18080`, select `stream-js-tool`, and send a message containing `stream-task`.

### 2. LLM-Backed Product Agents (`agents/*`)
Agents under [`agents/`](../../agents/) (`coordinator-agent`, `notion-agent`, `slack-agent`, `clickup-agent`, `extrospection-agent`) can be deployed and selected without credentials, but executing a chat turn invokes BAML LLM functions and requires provider API keys (such as `OPENROUTER_API_KEY`) supplied via `--env-file .env`.

---

## Related Docs

- [Container Definitions (`operations/containers/README.md`)](../../operations/containers/README.md)
- [Workspace Automation Crate (`crates/xtask`)](../../crates/xtask/Cargo.toml)
- [Getting Started](getting-started.md)
- [Runner Reference](../reference/agent-runner.md)
