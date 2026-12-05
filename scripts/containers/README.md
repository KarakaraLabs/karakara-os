# Container Developer Tooling (`scripts/containers/`)

Local OCI container automation for Karakara OS managed with [`uv`](https://docs.astral.sh/uv/) (PEP 723 inline script metadata) and [`rich`](https://github.com/Textualize/rich), writing structured JSONL execution logs to `logs/`.

All container surfaces across `scripts/` (`scripts/containers/`, `scripts/otel-stack.sh`, `scripts/tool-runtime-image.sh`, and `scripts/test-kvm.sh`) share the same runtime resolution order: `podman` first when available on `PATH`, falling back to `docker` (override via `--runtime podman|docker` or `CONTAINER_RUNTIME=podman|docker`).

## Modules

- [`deploy.py`](deploy.py) — Build/start the standalone runner + Web UI container (`operations/containers/runner.Dockerfile`) and verify `/healthz`, `/readyz`, `/agents`, `/openapi.json`, and `/` (Web UI). Exposed in `justfile` as `just container-up`.
- [`teardown.py`](teardown.py) — Stop/remove the container and optionally purge the `/data` volume and image (`just container-down`).
- [`runtime.py`](runtime.py) — Typed runtime resolution (`podman` / `docker`), OCI image build commands (`runner.Dockerfile` and `tool-runtime/node.Dockerfile`), compose command helpers, and HTTP readiness probes.
- [`logger.py`](logger.py) — Structured JSONL event logger (`logs/containers.jsonl`).

## Linting & Unit Tests

```bash
uv tool run ruff check scripts/containers/
uv tool run ruff format --check scripts/containers/
uv run --with rich python3 -B -m unittest discover -s scripts/containers -t . -p 'test_*.py' -v
```
