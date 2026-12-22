# baml-rt-conversation — normative notes

This document anchors the contracts referenced from [`agent-conversation-crate.md`](../reference/agent-conversation-crate.md) and [`crates/baml-rt-conversation/src/lib.rs`](../../crates/baml-rt-conversation/src/lib.rs). The crate is **pure** (no Surreal / graph I/O); producers live in `baml-rt-provenance` and consumers include BAML prompts (**`conversation_transcript`** — host-injected from projected rows) and the HTTP API (JSON snapshots of those rows).

## Agent identity and conversation continuity

Conversation history, task binding, and prompt projection are keyed by the
stable `AgentId`, not by a process or boot. `AgentId` is derived from the agent's
behavior-defining source content:

```text
AgentId = UUIDv5(KARAKARA_AGENT_NAMESPACE, "urn:karakara:agent-id:" + AgentIdentityDigest)
```

The identity digest covers the packaged `manifest.json` projection (without
`version` or `signature`), authored `src/**/*.ts`, authored and generated
`baml_src/**/*.baml`, `baml_src/_baml_tool_schema_catalog.txt`, and
`session_plan_functions.json`. It excludes repository version, `dist/**`,
`**/*.d.ts`, source maps, MCP/external-tool snapshots, and package bytes that
have no runtime effect.

What that means in practice:

- **Stable across boots and replicas.** Restarting, relocating, or redeploying
  the same packaged content keeps the same `AgentId`, so history remains attached
  to the same agent.
- **New on behavior-defining source change.** Editing a prompt, tool list, or
  authored TypeScript produces a new identity. A repository version bump, a
  recompile, or a different gzip level does not.
- **Exact bytes use `ArtifactHash`.** The artifact hash covers the stored
  `.tar.gz` blob. Two artifacts can share one `AgentId` and still contain
  different compiled output; use the artifact hash in provenance when the
  executed bytes matter.

Provenance records a stable `Agent` node (`agent_id`, identity digest, package
name) and a separate `AgentArtifact` node per stored blob (`artifact_hash`,
deployment content hash, repository version). Every boot and stop is its own
event-owned activity, and history reads use `agent_id` only. The stable agent
registry does not carry repository version; version belongs to the artifact and
the boot that executed the task. `TaskExecutionStarted` carries the boot event
ID explicitly, so a rolling deployment with several live boots of one `AgentId`
cannot attribute work to another runner's process lifetime. The digest and
behavior-set filter live in [`agent_identity.rs`](../../crates/baml-rt-hash/src/agent_identity.rs)
and [`identity.rs`](../../crates/baml-rt-repository/src/identity.rs);
`AgentId` derivation lives in [`ids.rs`](../../crates/baml-rt-core/src/ids.rs).

## Execution context and agent participation (normative)

`ContextId` is one execution or correlation window, not a conversation. It may
contain ingress, several tasks, several agents, and nested delegation.
`TaskId` remains one unit of work and an attribution/operator key. Stable
`AgentId` is the participant identity inside a context.

Delegation preserves the caller's `ContextId` and opens one fresh child
`TaskId` per tool session. A later delegation to the same target in the same
context gets another task, and the target may read its own rows from both.
No new derived `a2a:` child context is produced for new traffic.

Four views read the same stored provenance:

| View | Scope | Consumer |
|------|-------|----------|
| `ContextTimeline(context_id)` | every event in the context, ordered, unfiltered by agent. Includes operator-only `audit_decision` rows. | Operator context reads and graph export; Mermaid renders the narrative from the same graph. Supports non-conversational roots such as webhooks and polling windows. |
| `AgentParticipationView(context_id, agent_id)` | the full durable record where that agent is actor or target, across every task. This is the source of truth for "full history". | Operator inspection and the uncapped history contract. |
| `ContextHistoryView(context_id, agent_id, window, cursor[, task_id])` | the prompt-facing projection over `AgentParticipationView`, bounded to the newest `window` events by the durable ordering key. | Agent prompts and the `context_history` retrieval resource. |
| `TaskView(context_id, task_id)` | the complete task for replay, status, artifacts, and inspection. | Task APIs and operator task views. |

Visibility and rendering rules:

- A row is visible to agent P when P is its actor or target. Bystander events
  and other agents' tool, session, and planning internals are excluded.
- Rows from all tasks in the context are included; a task filter is for replay
  and inspection, not for prompt scope.
- `audit_decision` rows are operator-only. They appear in `ContextTimeline` and
  never in `ContextHistoryView`, the retrieval tool, or an agent prompt.
- Rendering is per event kind and relative to the reading `AgentId`. Chat roles
  apply only to conversational invocations; signal-driven work renders labeled
  signals.
- A successful internal delegation is deduplicated through typed lineage: the
  target sees the relayed request once, the caller sees the reply once, and an
  unmatched delegation failure keeps its tool error.
- The automatic window never claims completeness. It carries a truncation
  marker and an opaque `(event_order, node_id)` cursor; concatenated pages
  reconstruct `AgentParticipationView` without gaps or duplicates.

### Revision pinning, ownership, and cross-runner delivery

- `(context_id, package_name)` pins both the stable `AgentId` and the exact
  `artifact_hash` on first participation. A later turn resolving another pair is
  refused with a typed conflict instead of executing under different bytes.
  Request data may nominate a package name; it never supplies the resolved IDs.
- `rebind` and `close_and_fork` are the only explicit binding changes. They
  record a revision-boundary decision and fence the old pair.
- `undeploy` refuses to remove a revision with recently active pinned contexts
  unless the operator supplies a recorded override that names those contexts.
- `(context_id, agent_id)` execution ownership is an operational lease in the
  provenance database, with a per-pair fencing token. It is not a graph node,
  history row, or prompt row; acquisition, takeover, handoff, and refusal are
  appended as operator-only audit decisions.
- Remote forwarding carries the expected `AgentId` and artifact hash. The
  receiving runner rejects a mismatch of either before execution; an ID-only
  check is insufficient because two artifacts can share one `AgentId`.

Derived `a2a:` contexts remain readable for old traffic and keep the legacy
relay-classification fallback. No prompt-history policy depends on the prefix.

## Three boundaries (normative)

These separate **what happened** in the graph from **how the model is guided** in a given phase, and from **ephemeral ref labels** in the prompt.

| Boundary | Owns | Must not |
|----------|------|----------|
| **CanonicalHistory** | Ordered, graph-derived view of `Message` / `ToolCall` / `SessionStep` rows (via `ProvenanceConversationContextItem` → `PromptProjectionItem`). | Contain hand-written FSM paragraphs, legacy `[OPEN]` / `[ACT]` / `[CONTINUE]` line preambles (stripped from parent IR when generating phase executors — authors should omit them), or merge heuristics that invent or drop activities. |
| **PhaseOverlay** (session step executors) | Transient, phase-specific *prompt* material (if any) outside the parent function’s `prompt_template` from IR. | Be concatenated into **`conversation_transcript`** or be mistaken for canonical `system` history. Today, generated phase functions use an **empty** preamble so FSM is expressed by **narrowed return types** and BAML `@@description` / class docs, not by injected prose in the `prompt` string. |
| **StableHistoryRefResolver** | `RefTable` mapping from `(a2a_activity_anchor, source)` to `#N` for `Message` and `ToolCall` lines; monotonic `insert` for new `@N` archives. | Advance `#N` on a full-graph re-read when the same activities are projected again — [`RefTable::insert_history`](../../crates/baml-rt-tools/src/archive_refs.rs) is idempotent per that key. |

## Boundary map (live A2A)

1. **Write path** — Provenance events become graph nodes; `a2a_event_order` and edges define truth.
2. **Read path** — [`ContextHistoryView`](../../crates/baml-rt-provenance/src/surreal_store/context_reader.rs) applies agent visibility and the newest-tail window in the query, ordered by `event_order DESC, node_id DESC` for prompt reads. `Message`, `ToolCall`, and `SessionStep` ownership is immutable at write time (`SessionStep` carries a direct `WAS_ATTRIBUTED_TO` edge to `AgentRuntimeInstance`, independent of the mutable `WAS_LAST_EXECUTED_BY` task head pointer) and is stored in `context_transcript_index`, read through `(context_id, agent_node_id, event_order)`. Task replay and operator pagination keep forward `event_order ASC, node_id ASC` order; both use the same durable key for ties.
3. **Map** — [`provenance_item_to_projection_item`](../../crates/baml-rt-conversation/src/projection.rs) → [`PromptProjectionItem`](../../crates/baml-rt-tools/src/prompt_projection.rs).
4. **Render** — [`project_prompt_context`](../../crates/baml-rt-tools/src/prompt_projection.rs) assigns `#N` via idempotent `RefTable::insert_history` (stable per activity + source).
5. **Provider** — [`ProjectingConversationContextProvider`](../../crates/baml-rt-a2a/src/a2a_transport.rs) → merged rows → the `conversation_transcript` argument in [`BamlExecutor`](../../crates/baml-rt-quickjs/src/baml_execution.rs).
6. **Intra-turn** — [`baml/intra_turn.rs`](../../crates/baml-rt-quickjs/src/baml/intra_turn.rs) may merge a loop-local supplement with the provider; dedup is by full JSON line equality (stable refs make re-reads match).
7. **Phase executors (codegen)** — [`session_from_ir/mod.rs`](../../crates/baml-rt-builder/src/builder/baml_gen/session_from_ir/mod.rs) generates per-phase BAML with **`Phase: ENTRY` / `ACTIVE` / `STRUCTURED`** cues (not legacy bracket preambles); parent IR `prompt_template` is inlined after [`strip_phase_executor_ir_template`](../../crates/baml-rt-builder/src/builder/baml_gen/session_from_ir/phase_prompt.rs) so duplicate transcript/`output_format`/legacy lines are dropped (error correction — see `../assertions/how-to-write-agents.md` §3.3.1).

## Non-negotiable invariants

- **Temporal order (live):** rows from the store are ordered with a deterministic tie-break (`node_id` after `event_order`). Episode merge uses a stronger key in [`episode/reader.rs`](../../crates/baml-rt-provenance/src/episode/reader.rs); both avoid unstable ordering when ordinals collide.
- **Canonical purity:** projected history rows (JSON array from `project_prompt_context`) are graph-faithful; FSM *phase* instructions are not mixed into that array as if they were user/assistant events.
- **1:1 activity → history lines (for Message/ToolCall):** one `Message` or `ToolCall` activity yields one primary `#N` line each pass; if the same user text appears three times with three `#N` values, the graph has three `Message` activities (or a transport bug) — the projector does not dedupe.
- **Stable `#N` for reprojection:** repeated `project_prompt_context` on the same items with the same `RefTable` produces identical rendered line content for those activities (and thus identical transcript segments).
- **Merge / supplement:** step-executor merge uses graph-backed line objects; with stable refs, provider and supplement lines match when they represent the same activity.
- **Context continuity:** delegation keeps the caller `ContextId`; every delegated session gets a fresh child `TaskId`; the target's prompt reads its own rows across all those tasks.
- **No unfiltered sibling view:** sharing a context never makes another agent's internals visible. The `AgentId` filter is enforced by the provenance read path, not by the caller.
- **Operational state is not history:** lease rows and route bindings are mutable current state. They never appear in graph export, history reads, or prompts; only their semantic decisions are audit rows.

## Live A2A update durability (post-relational-shadow excision)

Live A2A task updates (`StatusChanged`, `ArtifactGenerated`, `MessageReceived`,
`MessageSent`) are delivered to SSE subscribers through an in-process
[`TaskUpdateBroadcaster`](../../crates/baml-rt-a2a/src/task_update_broadcaster.rs)
(`tokio::sync::broadcast` per `(ContextId, TaskId)`). The previous
`a2a_update` SurrealDB table is excised; the provenance graph
(`prov_node` / `prov_edge`) remains the **sole durable** source of truth
for everything an `A2ATaskState` / `Artifact` / `Message` row encodes.

Concrete consequences:

- **In-flight loss window.** A frame that has been committed to the
  graph but not yet flushed through the SSE connection is lost on a
  runner restart. Subscribers that reconnect supply
  `since: ActivityAnchorId` to
  [`TaskUpdateSession::open`](../../crates/baml-rt-a2a/src/task_update_session.rs);
  the session backfills from the durable graph until caught up, then
  joins the live broadcast. No frame committed to the graph is ever
  lost across reconnect.
- **Lag handling.** A subscriber that drains slower than the producer
  fills `capacity` frames (default 256, configurable via
  [`TaskUpdateBroadcaster::with_capacity`](../../crates/baml-rt-a2a/src/task_update_broadcaster.rs))
  observes `RecvError::Lagged` on the live channel; the session
  transparently re-replays from the last successfully delivered anchor
  before resuming live delivery. The consumer never observes a gap.
- **Cross-pod clusters.** The broadcast leg is single-process. In a
  multi-pod runner deployment, live frames committed by pod A do not
  reach a subscriber attached to pod B over the broadcast channel; the
  graph-replay leg of `TaskUpdateSession` covers that gap because the
  graph is shared across pods. SSE clients that reconnect to a
  different pod see the same backfill semantics.

This is the deliberate Phase B durability / latency trade-off: writers
commit once to the durable graph and emit one in-memory frame; readers
get sub-millisecond live latency in the common case and the graph
guarantees zero data loss in the failure case.

### `Task.metadata` and `Task.extra` round-trip drop

Alongside the relational shadow excision, `Task.metadata` and
`Task.extra` are no longer persisted in any store. The graph encodes
identity (`Task` node), scope (`SCOPED_TO` edge to context), wire
status (`A2ATaskState` head-pointer via `WAS_LAST_TRANSITIONED_TO`),
artifacts (`A2A_TASK_ARTIFACT` edges), and history (`A2A_TASK_MESSAGE`
edges). Anything else clients place in `Task.metadata` or `Task.extra`
on the inbound wire is ignored on read and not surfaced by
[`TaskGraphReader::hydrate`](../../crates/baml-rt-provenance/src/task_graph_reader.rs).
Outbound `Task` payloads omit both fields.

Rationale: `Task.metadata` was a free-form bag the previous
`a2a_task.metadata_json` mirror happened to round-trip; no internal
component depended on it surviving a re-hydrate. Re-introducing it as
a graph property would re-introduce the relational-crutch pattern
(graph node carrying opaque JSON instead of typed edges) that the
excision was designed to eliminate. If a future workflow needs to
attach typed information to a task, it must be modelled as a typed
edge (e.g. `Task -[HAS_LABEL]-> Label`) and exposed through
[`TaskGraphReader`](../../crates/baml-rt-provenance/src/task_graph_reader.rs).

## Known fault lines (where bugs surface)

- **Provenance write:** duplicate `Message` nodes or bad `event_order` → wrong order or repeated lines in the graph; fix the write path, not the projector.
- **Host ingress identity:** one UPSERTed graph `Message` per `HostIngressPollKey` / `HostIngressDispatchOutcomeKey` / unit ingress anchor (`host_ingress_identity.rs`); dispatch rejections are written once at the runner boundary; publish records transport failures only. Conversation reads must not collapse duplicate rows — fix writes or rely on idempotent UPSERT.
- **Ref churn (mitigated):** previously, `insert_history` allocated a new `#N` on every full pass, breaking intra-turn `Value` equality; now idempotent per `(activity_anchor, source)`.
- **Builder preambles (mitigated for generated phase tools):** long `[OPEN]` / `[ACT]` / `[CONTINUE]` **lines** or pasted `Phase: SELECT|ACT|CONTINUE` cues in the parent IR template duplicated **PhaseOverlay** material; [`strip_phase_executor_ir_template`](../../crates/baml-rt-builder/src/builder/baml_gen/session_from_ir/phase_prompt.rs) strips them when emitting `__entry` / `__active__*`. Hand-written BAML should still document FSM in `@@description` or comments rather than relying on stripping.
- **Intra-turn async:** `LlmCompleted` can lag; the step executor supplement exists until the graph catches up; this is not non-monotonic *provenance*, but a composite read until sync.

## R9 — Prefix cacheability and host context compaction

The default **projection** appends new rows; it does not rewrite earlier projected history lines on every turn. When a context grows past configured model budget thresholds (or when an operator explicitly triggers compaction), host-owned compaction summarizes only a sealed chronological prefix while leaving raw provenance untouched. This keeps **LLM prefix caches** stable between compaction boundaries.

### Dual compaction contracts: agent-prompt vs. operator audit

Host compaction in [`crates/baml-rt-provenance/src/context_compaction/`](../../crates/baml-rt-provenance/src/context_compaction/mod.rs) separates **agent-prompt compaction** and **operator/audit compaction** at the type, read-authority, prompt-framing, and index-key levels:

| Contract | Request Type | Producer | Source View & Ref Principal | Audience Framing (`SummarizeConversationPrefix`) | Index Key (`context_compaction_index`) | Reader |
|---|---|---|---|---|---|---|
| **Agent prompt** | `AgentCompactionRequest` (`CompactionRequest`) — requires concrete `AgentId` + `CompactionProjectionVersion` | `ContextCompactionSubscriber` (`PostTurn`, `PreModel`, `Manual`) | `conversation_context_for_agent` + `ProvenanceReadPrincipal::Agent(agent_id)` | `CompactionSummaryAudience::AgentSelf` (`is_operator_audit: false`) | `<ctx>\x1fv<ver>\x1fagent:<agent_id>\x1f<task\|context>` (`agent_id = Some(agent)`) | `conversation_context_for_agent_prompt` (`AgentPromptCompacted`) |
| **Operator audit** | `AuditCompactionRequest` — carries `ContextId` + `CompactionProjectionVersion` (no `agent_id`) | `AuditCompactionProducer` (`ManualOperator` only; never wired into `ProjectingContextProvider` or `EffectSubscriber`) | `conversation_context_for_operator` + `ProvenanceReadPrincipal::Operator` | `CompactionSummaryAudience::OperatorAudit` (`is_operator_audit: true`, third-person actor-attributed prose) | `<ctx>\x1fv<ver>\x1faudit\x1f<task\|context>` (`agent_id = None`) | `query_conversation_context` (`OperatorTimeline`) / `latest_audit_compaction_head` |

```mermaid
flowchart LR
  subgraph AGENT_PATH["Agent-Prompt Compaction Path"]
    AREQ["AgentCompactionRequest (ContextId, AgentId, CompactionProjectionVersion)"] --> SUB["ContextCompactionSubscriber"]
    SUB -->|"Agent(agent_id)"| APREP["prepare_compaction"]
    APREP -->|"agent:<id> slot"| IDX[("context_compaction_index (SurrealDB)")]
  end

  subgraph AUDIT_PATH["Operator Audit Compaction Path"]
    OREQ["AuditCompactionRequest (ContextId, CompactionProjectionVersion)"] --> PROD["AuditCompactionProducer"]
    PROD -->|"Operator principal"| OPREP["prepare_audit_compaction"]
    OPREP -->|"audit slot (agent_id = None)"| IDX
  end

  IDX -->|"latest_agent_compaction_head"| APROMPT(["Agent Prompt (Summary + Bounded Tail)"])
  IDX -->|"latest_audit_compaction_head"| OTIMELINE(["Operator Timeline Marker"])
  IDX -.->|"cross-read or version mismatch"| BLOCK{{"Rejected by Disjoint head_key"}}

  classDef allow stroke:#0072B2,stroke-width:2px
  classDef deny stroke:#D55E00,stroke-width:2px
  class IDX,APROMPT,OTIMELINE allow
  class BLOCK deny
```

### Non-negotiable compaction invariants

1. **Raw provenance is immutable.** Compaction never deletes, rewrites, or marks covered graph nodes as unavailable.
2. **Replay remains complete.** Full replay (`TranscriptProjectionProfile::ReplayFull`, `CompactionAudit`, and `conversation_context_for_operator`) ignores compaction heads and returns all original events.
3. **Compaction is additive.** A successful run appends a `ContextCompactionRecorded` provenance event (`ContextCompaction` activity + `CompactionSummary` entity) recording the summary, covered node IDs, covered event-order range, `CompactionProjectionVersion`, `source_render_hash`, and byte/row metrics.
4. **Heads are only materialized indexes.** Updating `context_compaction_index` via laned MVCC `UPSERT` replaces only the latest-head pointer for that `(context_id, projection_version, principal, task)` key; historical provenance and prior compaction events remain intact.
5. **Source & citation authority match the reader.** Agent compaction reads only that agent's actor-or-target participation view and hydrates refs with `ProvenanceReadPrincipal::Agent(agent_id)`; audit compaction reads the complete context across all sibling agents and hydrates `@N` / `@P/N` / `#N` refs with `ProvenanceReadPrincipal::Operator`.
6. **Strict ownership & no cross-read.** Agent compaction always writes `agent_id = Some(agent)`; audit compaction always writes `agent_id = None`. `latest_agent_compaction_head` never returns an audit head, `latest_audit_compaction_head` never returns an agent head, and operator audit compaction leaves all agents' `ref_table_cache` entries (including pending `Send` receipts) untouched.
7. **No agent execution access to audit compaction.** Only explicit operator/admin code paths construct `AuditCompactionRequest` and invoke `AuditCompactionProducer`; agent prompt providers only hold `ContextCompactionSubscriber`.
8. **Sealed-only summarization & atomic failure preservation.** In-flight state and live planning obligations (`item_is_live_planning_obligation`) stay verbatim in the tail; if preparation, wire-citation validation (`COMPACTION_VALIDATION_RETRY_LIMIT`), or persistence fails, the previous head remains active.
9. **Bounded prompt tail & versioned identity.** `conversation_context_for_agent_prompt` caps `summary + newest tail` to `limit` (`DEFAULT_LLM_CONTEXT_ITEM_CAP`), and `CompactionProjectionVersion` (`CURRENT_COMPACTION_PROJECTION_VERSION`) is part of `head_key` so summaries created under an older visibility/projection contract are never reused after the contract changes.

## End-to-end pipeline (A2A + episode)

1. **Graph / store** produces [`ProvenanceConversationContextItem`](../../crates/baml-rt-conversation/src/view.rs) rows.
2. **Map** with [`provenance_item_to_projection_item`](../../crates/baml-rt-conversation/src/projection.rs) → [`PromptProjectionItem`](../../crates/baml-rt-tools/src/prompt_projection.rs).
3. **Render** with [`project_prompt_context`](../../crates/baml-rt-tools/src/prompt_projection.rs) (live A2A: `ProjectingConversationContextProvider` in `crates/baml-rt-a2a/src/a2a_transport.rs`) or [`assemble_session_history`](../../crates/baml-rt-conversation/src/session_history.rs) (episode). Live rendering uses a per-context [`RefTable`](../../crates/baml-rt-tools/src/archive_refs.rs) for `#N` / `@N`; `insert_history` is idempotent per `(activity_anchor, source)` so reprojection is stable. Episode local tables use [`episode_session_history_projection_options`](../../crates/baml-rt-tools/src/prompt_projection.rs).

`crates/baml-rt-conversation` re-exports the alignment types (`ProjectionRenderOptions`, `ProjectedLineRole`, `project_projection_item_to_rows`, `episode_session_history_projection_options`) for importers that prefer a single crate path.

## Live projected history JSON (wire array)

Implemented by [`project_prompt_context`](../../crates/baml-rt-tools/src/prompt_projection.rs) (formatted for BAML as **`conversation_transcript`** only):

- Each element is at least `{ "role", "content" }`.
- Historic **Message**-sourced rows may add `"citations": string[]` when the graph provided non-empty CITED refs (new assistant messages no longer carry them) (wire strings: `#N`, `@K`, line ranges, negation as `!#N` / `!@K`, per `Citation`).
- **Session** steps: each graph row is projected independently except **`SendDone`**, which is **omitted** from this JSON (FSM bookkeeping only; graph rows remain). If a read view must not appear twice, fix the write path; the projector does not dedupe repeated explicit `Read` lines.

## Episode `session_history`

[`assemble_session_history`](../../crates/baml-rt-conversation/src/session_history.rs) must use the **same** [`project_projection_item_to_rows`](../../crates/baml-rt-tools/src/prompt_projection.rs) + [`ProjectionRenderOptions`] rules as `project_prompt_context` (provenance uses [`episode_session_history_projection_options`](../../crates/baml-rt-tools/src/prompt_projection.rs)).

- [`SessionHistoryLine`](../../crates/baml-rt-conversation/src/episode/mod.rs) includes `citations` (episode-prefixed) on message rows; tool/system lines use an empty list.
- The merged timeline (prior + in-task + status + artifacts) is defined in the provenance [`EpisodeReader`](../../crates/baml-rt-provenance/src/episode/reader.rs) — not the task-only `transcript` slice alone.

## `read_replay_lines` and `send_done_replay_payload`

Graph rows may carry:

- `read_replay_lines` on `SearchRead` / `PageRead` — pre-hydrated text; the projection must prefer this over calling the archive reader when non-empty.
- `send_done_replay_payload` on `SendDone` — optional JSON from the graph for **ref-table seeding and episode `@N` replay**; it is **not** rendered into [`project_prompt_context`](../../crates/baml-rt-tools/src/prompt_projection.rs) output. **`SendDone` itself is not a projected history row**; archive lines appear on explicit `SearchRead` / `PageRead` rows.

Types: [`SessionStepContent`](../../crates/baml-rt-conversation/src/view.rs) and [`SessionStepPayload`](../../crates/baml-rt-tools/src/prompt_projection.rs).

## Merged timeline ordering

The episode reader sorts merged status + conversation + artifacts with a **total** key (timestamp / event order, kind, prior-vs-task, activity anchor) so equal timestamps cannot reorder non-deterministically. See `merged.sort_by_cached_key` in [`reader.rs`](../../crates/baml-rt-provenance/src/episode/reader.rs).

## Traceability

| Topic | Location |
|--------|----------|
| **Regression (snapshots)** | `crates/baml-rt-a2a/tests/conversation_history_snapshot.rs` — insta JSON: [`project_prompt_context`](../../crates/baml-rt-tools/src/prompt_projection.rs) (default options, same as runtime) with a **stub** [`ToolRegistry`](../../crates/baml-rt-tools/src/tools.rs) registering `system/discover_agents`; message, execute-phase **ToolCall+ToolResult**, **SessionStep** (Open + **SendDone omitted from output**, SearchRead, PageRead), **`ContextRefTables` + `ArchiveReader`**. `crates/baml-rt-provenance/tests/episode_reader_integration.rs` — `Episode::session_history`. `INSTA_UPDATE=1` when the shape is intentionally changed. |
| View rows | `crates/baml-rt-conversation/src/view.rs` |
| Provenance → `PromptProjectionItem` | `crates/baml-rt-conversation/src/projection.rs` |
| Projected row JSON + transcript formatting | `crates/baml-rt-tools/src/prompt_projection.rs` |
| Episode `session_history` | `crates/baml-rt-conversation/src/session_history.rs` |
| Episode merge + sort | `crates/baml-rt-provenance/src/episode/reader.rs` |
| API DTOs | `crates/baml-rt-api/src/episode.rs`, `conversation_history.rs` |
| Agent-scoped history read | `crates/baml-rt-provenance/src/surreal_store/context_reader.rs` |
| Typed attribution and projection | `crates/baml-rt-conversation/src/view.rs`, `projection.rs` |
| `context_history` retrieval resource | `crates/tools/system/src/provenance_session_tools.rs` |
| Context route bindings | `crates/baml-rt-provenance/src/context_route_bindings.rs` |
| Execution-ownership leases | `crates/baml-rt-provenance/src/context_agent_leases.rs` |
| Host context compaction (agent & operator audit) | `crates/baml-rt-provenance/src/context_compaction/`, `crates/baml-rt-provenance/src/surreal_store/context_compaction_index.rs`, `crates/baml-rt-a2a/src/host_compaction/mod.rs`, `baml_src/host/context_compaction.baml` |
| Cross-runner routing and preconditions | `crates/baml-agent-runner/src/routing.rs`, `cluster.rs` |

## Test gaps and enforced checks

- **Idempotent history refs** — `baml-rt-tools` unit tests: `RefTable::insert_history` and `project_prompt_context` re-run (see `repeat_projection_byte_identical_when_graph_unchanged`).
- **“One user utterance → one row” (product)** — still host/store responsibility; **faithful** projection: three `Message` activities with the same text → three `#N` lines ([Live projected history JSON](#live-projected-history-json-wire-array)). Add integration tests on the **write path** to catch duplicate `Message` emissions.
- **Live ordering** — `ORDER BY event_order ASC, node_id ASC` in [`context_reader.rs`](../../crates/baml-rt-provenance/src/surreal_store/context_reader.rs) for deterministic ties; add a regression test if the store is ever found to assign duplicate `event_order` to distinct nodes in one context.
- **Phase preambles** — generated phase BAML in **builder** uses an empty preamble; see `phase_executor_prompt_body_*` tests in [`phase_prompt.rs`](../../crates/baml-rt-builder/src/builder/baml_gen/session_from_ir/phase_prompt.rs). Re-run `regen_fixtures` / `baml-rt-builder` to refresh committed `agents/**/baml_src/_baml_runtime.baml` and the rendered `agents/**/baml_src/_baml_tool_schema_catalog.txt` (model-facing schema; passed as the host-injected `tool_schema_prelude` parameter — see `../assertions/how-to-write-agents.md` §3.3.2) when the generator changes. Hand-written agent BAML is unchanged by this.
- **Catalog source-free invariant** — `baml-rt-builder` integration tests `catalog_text_is_source_free`, `phase_function_prompts_place_contract_after_history_and_task_body`, and `phase_function_prompts_omit_per_hop_output_format` (in [`catalog_rendering_test.rs`](../../crates/baml-rt-builder/tests/catalog_rendering_test.rs)) enforce that the rendered catalog contains no BAML keywords and that tool-session prompts never duplicate `${ctx.output_format()}`.
- **High `@N` for new archives** — new archive rows still advance the shared per-context counter; only **history** lines are idempotent per activity.
- **Agent participation** — `crates/baml-rt-provenance/tests/context_history_view_test.rs` pins cross-task visibility, sibling exclusion, and window truncation.
- **Local sequential delegation continuity** — `crates/baml-agent-runner/tests/runner_test.rs::test_internal_a2a_sequential_delegation_continuity` drives two real delegated sessions in one caller context and asserts both child tasks appear in the responder's own view while task-scoped reads stay separate.
- **Local fanout completeness** — `test_internal_a2a_parallel_same_context_child_tasks_and_provenance` asserts per-branch inbound/outbound messages, delegation lineage, tool start/completion, and terminal task state under concurrent writes.
- **Pinning and deploy guard** — `crates/baml-rt-provenance/tests/context_route_binding_test.rs` covers concurrent first participation and binding audit rows; `crates/baml-agent-runner/src/lib.rs` covers the recorded-override undeploy guard, rebind, fork, and artifact-bound lease rejection.
- **Cross-runner identity** — `crates/baml-rt-api/tests/api_test.rs` rejects the same `AgentId` with a different artifact hash; the router test asserts both preconditions travel on the forwarded request.
- **Agent vs. operator audit compaction isolation** — [`crates/baml-rt-provenance/tests/context_compaction_isolation_test.rs`](../../crates/baml-rt-provenance/tests/context_compaction_isolation_test.rs) pins per-agent private summaries, multi-agent `AuditCompactionProducer` coverage, strict no-cross-read between `latest_agent_compaction_head` and `latest_audit_compaction_head`, operator vs. agent `@P/N` archive ref hydration authority, head preservation on summarizer failure, bounded compacted prompt tails, and `CompactionProjectionVersion` isolation.

**What existing snapshots still primarily cover:** JSON shape, `SessionStep` Open + reads (SendDone present on graph only), `ArchiveReader` wiring, episode `session_history` goldens, step-executor merged history growth.
