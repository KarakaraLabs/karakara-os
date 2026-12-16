<!-- doc-type: assertion -->

# Karakara runtime thesis

Normative architectural assertions that guide agent authoring, runtime changes, and reviews.
Validated against the codebase as of 2026-06.

## Runtime boundary

**Karakara OS** is a deployable **agent runtime**, not an in-process framework. It executes
declarative agent artefacts (manifest, TypeScript, BAML), owns planning and execution surfaces,
orchestrates **host-mediated** tool sessions, and captures provenance for everything inside the
boundary.

External systems stay outside the boundary. What the runtime records is what crosses host-visible
interfaces: LLM calls, tool hops, A2A interactions, task transitions, messages, artefacts, and
provenance events.

```mermaid
flowchart TB
  EXT["External Systems<br/>(LLM providers, MCP / external tools, A2A clients)"]

  subgraph RT["Karakara OS Runtime Boundary"]
    IFACE["Host-Mediated Interfaces<br/>(LLM client, Tool Session FSM, A2A HTTP/SSE)"]
    AGENT["Declarative Agent Execution<br/>(manifest + QuickJS TS + BAML + Planning)"]
    PROV["Provenance Log → Provenance Graph (SurrealDB)<br/>(hash-chained log + graph-first reads)"]
    subgraph CONV["Conversation Projection Boundaries"]
      CH["CanonicalHistory"]
      PO["PhaseOverlay"]
      REF["StableHistoryRefResolver (#N / @N)"]
    end
  end

  EXT <--> IFACE
  IFACE <--> AGENT
  IFACE -->|"observed effects"| PROV
  PROV --> CH
  CH --> REF
  PO --> AGENT
  REF --> AGENT
```

## Host-mediated effects

Host tools run in Rust via the session FSM (`Open` / `Send` / `SearchRead` / `PageRead` / `Finish` / `Abort`).
JavaScript never mediates host tool execution. Because effects are host-mediated, observability
within the boundary is complete: every agent action passes through runtime machinery.

## Agent artefacts

The canonical shareable unit is a **content-addressable source bundle** (manifest, TypeScript,
BAML). It is declarative content executed by the trusted runtime without an external dependency
graph of its own.

## Planning and structured outcomes

Agents are ReAct-capable task actors with enforced planning semantics: tasks, plans, steps,
tool-session phases, ref-addressed history, lineage, and `StructuredReply` are **runtime concepts**, not
informal prompt conventions. Coordinator product plans must not reuse tool-session FSM shapes at
the top level.

## Provenance integrity and limits

The **Provenance Log** is the append-only, hash-chained record of every accepted provenance event (one chain per Context plus a Runner lifecycle chain), stamped by **Signed Heads** when the Runner has signing turned on (see [`ADR-0002`](../adr/0002-tamper-evident-provenance-log.md)). The **Provenance Graph** is a read-model projection of that log.

- **Always written:** the hash chain. On its own it shows corruption and careless edits, not tampering, because anyone with database access can recompute the hashes.
- **Opt-in:** signing (`--provenance-signing`, off by default). `karak provenance verify` with a trusted public key then detects changes to entries covered by a remaining Signed Head, by anyone who does not hold the key. It runs on demand only and does not change provenance records.
- **Not detected, even with signing on:** without the key, someone with database access can still rewrite entries after the last remaining Signed Head, delete newer Signed Heads to enlarge that tail, roll back to an older state, or delete a whole chain with all its rows. Closing this is [#142](https://github.com/KarakaraLabs/karakara-os/issues/142).
- **Graph edits are not detected:** verification checks the Provenance Log and its Signed Heads only, not the projected Provenance Graph.
- **Integrity, not truthfulness:** verification shows that records were not changed after they were written, not that the recorded statements were true at write time.
- **Does not hold up against the operator:** whoever holds the signing key can also rewrite a chain and sign new heads.

## Graph-first provenance reads

All provenance read paths (conversation context, episode assembly, drift scoring, graph export)
must reconstruct data by **traversing graph edges** — never by parsing node ID prefixes,
matching timestamps, or building HashMap joins from string keys. If a read path needs a
relationship that is not expressed as an edge, fix the write path.

## Conversation boundaries

Three boundaries must stay separate (see [`baml-rt-conversation-spec.md`](baml-rt-conversation-spec.md)):

| Boundary | Owns | Must not |
|----------|------|----------|
| **CanonicalHistory** | Graph-derived `Message` / `ToolCall` / `SessionStep` rows | Mix FSM prose or invent/drop activities |
| **PhaseOverlay** | Transient phase-specific prompt material | Appear in `conversation_transcript` |
| **StableHistoryRefResolver** | `#N` / `@N` ref table, idempotent on reprojection | Advance `#N` on full-graph re-read |

## Cluster continuity

For clustered deployments, **router-held stateful conversations** hold client continuity at the
edge. Cross-pod A2A forwarding, shared SurrealDB provenance, and deployment lifecycle APIs are
the operational substrate. Durable truth is the Provenance Log (projected into the Provenance Graph); in-process SSE broadcast is best-effort with graph backfill on reconnect.

## Further reading

| Topic | Doc |
|-------|-----|
| Agent authoring | [`how-to-write-agents.md`](how-to-write-agents.md) |
| Conversation invariants | [`baml-rt-conversation-spec.md`](baml-rt-conversation-spec.md) |
| Event delivery | [`host-to-agent-event-delivery.md`](host-to-agent-event-delivery.md) |
| Provenance log design | [`0002-tamper-evident-provenance-log.md`](../adr/0002-tamper-evident-provenance-log.md) |
| Rust conventions | [`production-rust.md`](production-rust.md) |
| Architecture overview (as-is) | [`README.md`](../../README.md) |
