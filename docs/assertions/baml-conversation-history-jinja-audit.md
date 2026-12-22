# BAML conversation context

**Canonical injection:** declare `conversation_transcript: string?` as a function parameter and interpolate it in the BAML v1 prompt template (for example `${if let _t: string = conversation_transcript { ... } else { "" }}`). The host fills `conversation_transcript` automatically and omits it from generated TypeScript caller signatures. The host does not expose `conversation_history` (JSON row array) or v0 `ctx.tags` to BAML.

Normative docs:

- [intent-based-planning-and-session-prompting.md](intent-based-planning-and-session-prompting.md) — template ordering and backend projection.
- [how-to-write-agents.md §6](how-to-write-agents.md) — ref-table `#N` / `@N` semantics as rendered into the transcript string.

Enforcement: [scripts/check-baml-conversation-history.sh](../../scripts/check-baml-conversation-history.sh) fails if any agent/fixture BAML references `ctx.tags` or `conversation_history`.

The former per-file loop inventory is retired; row-shaped projection remains an internal Rust/API concern (`project_prompt_context`, HTTP snapshots), not a BAML prompt surface.
