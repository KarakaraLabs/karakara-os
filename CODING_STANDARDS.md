# Coding Standards

Read during review. Each line names a standard and the case that sends you to it.

- Rust source changed: [`docs/assertions/production-rust.md`](docs/assertions/production-rust.md) (error handling, panics, async, ownership).
- Rust domain values or fixed-width digests/keys (non-trivial primitives): wrap in validated newtypes (e.g. `[u8; N]` `Copy` newtypes for SHA-256 / Ed25519 in memory, hex only at DB/wire boundaries) instead of bare primitives — [`docs/assertions/production-rust.md`](docs/assertions/production-rust.md) § Newtype Wrapper.
- Tests added or changed: [`docs/assertions/testing-handbook.md`](docs/assertions/testing-handbook.md) (one authority E2E per behavior, matrix tables, `insta` boundaries). A new or changed authority E2E updates its row in the handbook's authority map.
- Agent TypeScript or BAML changed: [`docs/assertions/how-to-write-agents.md`](docs/assertions/how-to-write-agents.md) and [`docs/assertions/agent-patterns.md`](docs/assertions/agent-patterns.md).
- A name for a domain concept introduced or changed: [`GLOSSARY.md`](GLOSSARY.md), including each term's _Avoid_ list.
- A design decision made or reversed: the ADRs in [`docs/adr/`](docs/adr/); the change stays within them or amends them.
- Reads over provenance or history: [`docs/assertions/karakara-runtime-thesis.md`](docs/assertions/karakara-runtime-thesis.md) (traverse graph edges; identifiers stay opaque).
- Host-owned caller state added to a tool call (Task, message, hop count): [`docs/assertions/production-rust.md`](docs/assertions/production-rust.md) § Tool entry points; the state reaches every entry point.
- Web UI changed: [`docs/assertions/accessibility.md`](docs/assertions/accessibility.md).

## Left to tooling

Formatting, lints, shell hygiene, licence headers and generated agent files are enforced by `just fmt`, `just clippy`, `scripts/check-shell-hygiene.sh`, `reuse lint` and `just regen-fixtures`. Review covers what those cannot.
