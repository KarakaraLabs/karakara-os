# karakara-os (`karak`)

Unified platform host (`karak serve`) and developer SDK CLI (`karak`) for Karakara OS.

## Responsibilities

- **`karak serve`** — boots [`baml-agent-runner`](../baml-agent-runner/README.md) over HTTP and/or stdio A2A transports, serving deployed agents, tool sessions, provenance queries, and the optional static Web UI bundle.
- **Developer SDK commands** — scaffolds agent/tool workspaces (`init`), packages and installs agents and external tools (`install`, `tool`), runs interactive chat (`chat`), evaluates behavior (`eval`), and inspects workspace health (`doctor`, `list-agents`, `list-tools`).

## Documentation

- CLI reference: [`docs/reference/karakara-cli.md`](../../docs/reference/karakara-cli.md)
- Installation guide: [`INSTALL.md`](../../INSTALL.md)
- Agent authoring guide: [`docs/assertions/how-to-write-agents.md`](../../docs/assertions/how-to-write-agents.md)
