# Host-to-Agent Event Delivery

## Overview

Karakara OS separates **event intake** from **event meaning**. The host owns intake, provenance, subscription matching, and delivery. Agents own meaning and downstream decisions.

Every tool is a potential event source. A tool declares what event kinds it can produce via `event_sources` metadata. Agent subscriptions filter by schema version and source kind. The host multiplexes event-producing tools and dispatches to matching agents.

This is the Unix model: a tool is a bidirectional interface (invoke and optionally produce events), the host is `epoll`.

## The Model

Tools have two roles:

1. **Invoke** (agent -> tool): the agent calls the tool through the session FSM (`Open` / `Send` / `SearchRead` / `PageRead` / `Finish` / `Abort`).
2. **Produce events** (tool -> host -> agent): the tool declares `event_sources` in its metadata, the host polls or receives webhooks, and dispatches matching events to subscribed agents.

```mermaid
flowchart LR
    Agent["Agent"] -->|"invoke"| Tool["Tool"]
    Source["External Source"] -->|"poll / webhook"| Tool
    Tool -->|"events"| Host["Host"]
    Host -->|"dispatch"| Agent
```

A tool's `ToolFunctionMetadata.event_sources` field declares which `EventSourceKind` values it can produce. Empty means invoke-only. When a tool declares event sources, the host can poll it and route resulting events to agents whose subscriptions match.

## Subscription Declaration

Agents declare subscriptions in `manifest.json` under `discovery.subscriptions`:

```json
{
  "discovery": {
    "subscriptions": [
      {
        "schema_versions": ["host.source-records.v1"],
        "source_kinds": ["slack", "clickup"]
      }
    ]
  }
}
```

### Matching Rules

- **OR within a field**: any listed schema version or source kind matching is sufficient.
- **AND across fields**: when both `schema_versions` and `source_kinds` are present, a subscription must satisfy both.
- `schema_versions` are case-sensitive.
- `source_kinds` are matched case-insensitively (lowercased on parse).
- `source_keys` and `source_key_prefixes` provide optional narrower matching.
- An entirely empty subscription entry is ignored for event delivery.

See `crates/baml-rt-core/src/event_subscription.rs` for the `EventSubscription` type and matching logic.

## Agent-Emitted Events (Choreography)

An agent emits a typed domain event with the `system/emit_event` host tool (ADR-0001). The agent must list the tool in `tools` and declare every schema it emits in its Outbound Contract, `discovery.emits`:

```json
{
  "tools": ["system/emit_event"],
  "discovery": {
    "emits": ["incident.diagnosed.v1"]
  }
}
```

The host checks every call the same way, whether deterministic TypeScript or the model made it:

- `schemaVersion` must be listed in the calling agent's `emits`. An agent with no `emits` cannot emit.
- Schemas under the runtime prefixes `host.` and `system.` (in any letter case) are refused even when listed.
- A refused call fails the tool session; nothing is stored and nothing is dispatched.

`emits` is surfaced next to `subscriptions` on `GET /agents` and in `system/discover_agents`.

### Addressing and `topic`

Addressing is host-stamped: `source_kind = "agent"`, `source_key = "agent:<package>"`, `routing_key = "agent:event"` and `message_id = "agent-event:<eventId>"`. `source_kind = "agent"` is internal-only: `POST /events/publish`, `POST /agents/{pkg}/dispatch` and the Event Console refuse it, so `system/emit_event` is the only way onto the spine with that kind. The optional `topic` input narrows the key to `agent:<package>/<topic>`, so a subscriber can filter with `source_keys` or `source_key_prefixes` (for example `agent:grafana-investigator/payments`).

A topic is one or more `/`-separated segments of ASCII letters, digits, `_`, `-` and `.`, at most 128 characters. A segment may not start with `.`, which rules out `.` and `..`. Whitespace, `:`, empty segments and leading or trailing `/` are refused. Topics are case-sensitive, as source keys and prefixes are. A prefix is a plain string prefix, so end it with `/` when it must stop at a segment boundary.

### `dedupeKey`

Without `dedupeKey` every call emits a new event. An empty `topic` or `dedupeKey` counts as absent. With one, the event identity is derived from `(context, emitting package, schemaVersion, dedupeKey)`:

- The first call returns `{ eventId, enqueued: true }`.
- A repeat returns the same `eventId` with `enqueued: false` and is not dispatched again, also after the first event was delivered. The payload and topic of the repeat are ignored.
- `topic` is not part of the identity. The same key under another Context, package or schema is a different event.

Delivered agent events stay in the ingress inbox, which is what keeps the dedupe window open.

### Causation metadata and `hopCount`

The host stamps the causation of every emitted event and delivers it as the `metadata` of each subscriber's dispatch request:

```json
{
  "emitterAgent": "grafana-investigator",
  "emitterAgentId": "<AgentId of the emitter>",
  "causationTaskId": "<Task the event was emitted from>",
  "causationMessageId": "<message the emitting Invocation was handling>",
  "hopCount": 1
}
```

- Every field comes from the emitting Invocation. None is read from the tool input: a `hopCount`, `metadata` or emitter field a caller adds to the `system/emit_event` input changes nothing.
- `hopCount` counts the agent-emitted events in the chain up to and including this one. An event emitted from a conversational turn, or while handling an event from an external source, carries `1`. An event emitted while handling an agent-emitted event carries that event's `hopCount + 1`.
- The count travels on the Invocation the host opens for a dispatch and is inherited by its `withTask` units. An event emitted inside a unit is the same hop as one emitted outside it, and names the unit's Task as `causationTaskId`.
- Delegation (`system/internal_a2a`) and `system/callback` open a conversational turn or a new dispatch of their own, which start again at `0`. A chain that passes through one of them is counted from there.

### `max_hops`

`system/emit_event` refuses an emission whose `hopCount` would be greater than the runner's `max_hops` (`--max-hops`, default 16, at least 1). The tool call fails with an error naming the hop and the limit; nothing is stored and nothing is dispatched.

Self-delivery exclusion does not stop a cycle between two agents (A emits to B, B emits back to A), and every hop is an agent turn. `max_hops` is the runtime backstop for that and stays one: a later deploy-time cycle check over `emits` and `subscriptions` would complement it, not replace it. With `max_hops = 3`, the chain A → B → A → B runs and B's next emission is refused.

### Fan-out and delivery guarantees

- **Concurrent fan-out.** Every subscriber matched by an event is dispatched at once; none waits for another's turn.
- **No self-delivery.** The emitting agent is never a target of its own event, even when its subscriptions match it (for example `source_kinds: ["agent"]`). Use `system/callback` for deliberate self-continuation.
- **One dispatch at a time per Context and subscriber.** Agent-emitted events of one Context run one after another in a subscriber, in emit order. Events of other Contexts run in the same subscriber at the same time, and other subscribers are not held back. The order is best-effort: a dispatch that failed and awaits retry does not block later events. A slow `onDispatch` therefore delays later agent events of its own Context for that agent, and no others.
- **At-least-once, per subscriber.** The host writes a delivery record per `(event, subscriber)` when that subscriber accepts. An event is delivered once every matched subscriber has a record. A subscriber that rejects (`accepted: false`) or fails is dispatched again on each sweep of the agent event lane (`--event-poll-interval-secs`, 30 s when unset), and only that subscriber: the ones that accepted are not run again, also across a runner restart.
- **Subscribers must be idempotent.** A redelivery carries the same `task_id` and `message_id` as the first attempt; that pair is the dedupe anchor.
- **One Context, one Task per subscriber.** An emitted event always inherits the emitter's `context_id`; there is no override. Each matched subscriber handles it under a Task of its own, minted by the host from the Context, the event and the subscriber.
- **Dispatch honours the Execution Lease and Revision Pinning.** Before `onDispatch` runs, for every source kind, the host admits the Context's pinned Revision for the subscriber and claims the `(Context, Agent)` Execution Lease, as conversational turns and Delegation do. When another boot holds the pair, the dispatch does not run here and counts as a delivery failure, so it is retried.
- **No retry bound.** A subscriber that never accepts is retried on every sweep for as long as it is deployed and subscribed. Backoff, attempt limits and a dead-letter state are not implemented.

## Scheduled Callbacks (`system/callback`)

An agent calls `system/callback` during a turn to have the host dispatch a `system.callback.v1` event to it later. Each callback is one row in the runner state store, and that row is the source of truth for scheduling and delivery.

### Delivery

- **Only the scheduling agent receives it.** The row records the Agent Package and the AgentId that scheduled the callback. Only that package is dispatched, provided its own manifest subscriptions match the callback's `sourceKey`. Another agent's subscription matching the same key does not receive it. To wake other agents, emit an event with `system/emit_event` when the callback arrives: that is the fan-out path, with a Task and a delivery record per subscriber.
- **Refused if the agent could never receive it.** `system/callback` fails at schedule time when none of the calling agent's subscriptions match the `sourceKey`.
- **Bound to the scheduling AgentId.** An AgentId digests the agent's behavior: its code, BAML, the tools it uses and their schemas, and its subscriptions. A callback is never handed to another AgentId of its package, whose tools or behavior may differ:
  - Deploying a revision of a package drops the package's pending callbacks scheduled by any other AgentId, before the revision becomes routable. They never reach it, and its own schedules never dedupe against them. A rebuild with unchanged behavior keeps the same AgentId and its callbacks.
  - An undeploy request (`POST /undeploy`) drops all of the package's pending callbacks.
  - A due callback whose package runs another AgentId is dropped instead of dispatched.
- **Settled per callback.** Once the agent accepts the dispatch, its row is marked delivered. One callback that fails or is rejected never causes others due in the same poll to be dispatched again. Each poll takes never-emitted callbacks first, then those retried least recently, so callbacks that keep failing cannot take every slot of a poll.
- **At-least-once.** A callback the agent rejects (`accepted: false`) or fails stays pending and is dispatched again on the next cycle of the producer poll loop (`--event-poll-interval-secs`, 1 s when unset), until it is accepted. A redelivery carries the same `task_id` and `message_id` (`system/callback:<callbackId>`), so handlers must be idempotent.
- **Package briefly absent.** A redeploy removes the old revision before the new one is routable, and a failed restore leaves the package absent until an operator redeploys it. A callback due meanwhile stays pending and is retried, and reaches the new revision if it has the same AgentId. Once it is 24 hours past its due time, it is marked `undeliverable` and no longer retried. The `baml_rt.system_callback.settled_total` counter reports every outcome.
- **`afterMs` is a minimum delay.** A callback fires no earlier than `afterMs`. How much later depends on the poll interval and on what else the poll loop is delivering; issue #131 tracks bounding that.

### Recurring jobs

There is no recurring schedule. A recurring job is a callback whose handler schedules the next one:

- **Make the reschedule idempotent.** Reschedule with a stable `dedupeKey` (for example the job name). A redelivered occurrence then dedupes against the successor it already scheduled instead of adding a second one. Dedupe only compares against callbacks not yet emitted, so the occurrence being handled does not block its own successor.
- **Avoid drift.** `afterMs` counts from the reschedule call, so a job that always passes its period drifts by its handling time and poll lateness on every occurrence. Compute the next delay from the delivered `scheduled_for_unix_ms` instead: `scheduled_for_unix_ms + period - now`.
- **`--max-hops` does not bound it.** Each callback dispatch starts a new chain at `hopCount` `0` (see [Causation metadata and `hopCount`](#causation-metadata-and-hopcount)), so a self-rescheduling handler runs until it stops itself.
- **Stopping the job.** Cancel the pending successor with `op: "cancel"` and its `sourceKey` + `dedupeKey` (or its `callbackId`). An occurrence that is already due can no longer be cancelled, so give the handler its own stop condition as well.

## Dispatch Protocol

The host delivers events to agents via `AgentDispatchRequest`:

```rust
pub struct AgentDispatchRequest {
    pub routing_key: AgentDispatchRoutingKey,  // e.g. "slack:intake"
    pub message_type: EventSchemaVersion,       // e.g. "host.source-records.v1"
    pub messages: Vec<Value>,                   // opaque event payloads
    pub context_id: Option<ContextId>,          // continue existing context
    pub task_id: Option<TaskId>,                // continue existing task
    pub message_id: Option<String>,             // provenance continuity
    pub metadata: Option<DispatchMetadata>,     // structured transport metadata
}
```

The agent responds with `AgentDispatchAck { accepted: bool, detail: Option<String> }`.

**HTTP endpoint**: `POST /agents/{pkg}/dispatch` (single-agent delivery; programmatic and callback paths).

**Publish ingress**: `POST /events/publish` accepts a `ProducedEvent`, records `HostSourcePollRecorded` in provenance, matches all deployed agent subscriptions, and fans out dispatch to each subscriber. Agent-emitted events take the same publish spine from the agent event lane and record `AgentEventEmitted` in its place. **Write ownership (single-writer):**

| Outcome | Writer |
| --- | --- |
| `HostSourcePollRecorded` | Publish handler (`record_source_poll`), every source kind except `agent` |
| `AgentEventEmitted` | Publish spine, first publish of an agent-emitted event (`record_agent_event_emitted`) |
| `HostDispatchAccepted` | Runner dispatch boundary (`record_dispatch_accepted`) |
| `HostDispatchRejected` (agent `accepted: false`) | Runner dispatch boundary (`record_dispatch_rejected`, `failure_kind: rejected`) |
| `HostDispatchRejected` / transport (`dispatch_transport_error`) | Publish handler only when fan-out returns `SubscriberDeliveryFailure::Dispatch` (transport; dispatch never reached an agent ack) |

Each row uses content-addressable identity (`HostIngressPollKey`, `HostIngressDispatchOutcomeKey`) so re-emits UPSERT one graph `Message` node. The accepted dispatch of an agent-emitted event is keyed by the event as well, so each event an emitter sends a subscriber within one Context keeps its own row. **`HOST_DISPATCH_TARGET` edges resolve to the stable `Agent`** identified by `target_agent_id` on the dispatch event (via [`DispatchTarget`](../../crates/baml-rt-core/src/agent_routing/dispatch_target.rs) at write time). The route is the package name alone; it is not used to mint stub agent nodes. When no agent is deployed, transport rejects may omit `target_agent_id` and write the operational row only.

Host poll ingress user messages attach processing to the runner control-plane instance (`RunnerRuntimeInstance`); they do not mint `WAS_EXECUTED_BY` edges to a nil agent id.

See `crates/baml-rt-core/src/dispatch.rs` for types and `crates/baml-rt-api/src/handlers.rs` for the HTTP handlers.

## Event Console (operator simulate)

The web **Event Console** validates drafts via `POST /event-dispatch/validate` (returns `preview_produced_event`) and publishes via `POST /events/publish` — not direct per-agent dispatch. Operator evidence is the **conversation-history transcript** (`profile=full`) at the pinned `context_id`: `operational_event` rows with role `host` for poll, dispatch-accept, and dispatch-reject/transport lines, unit-scoped ingress `user` wire JSON, then agent A2A rows as they arrive.

## Agent Handler

Agents implement dispatch handling via `__chat_register`:

```typescript
__chat_register({
  run: async (ctx): Promise<SessionResult> => {
    // A2A conversational entrypoint
  },
  onDispatch: async (request: HostDispatchRequest): Promise<HostDispatchAck> => {
    // Event delivery entrypoint
    return { accepted: true, detail: "processed" };
  },
});
```

The runtime wires `onDispatch` onto `globalThis`. When a dispatch request arrives, the runtime calls the agent's `onDispatch` handler directly, bypassing the A2A conversational path.

### Reference Fixtures and Product Agents

- **`dispatch-echo`** (`tests/fixtures/agents/dispatch-echo/`): Minimal dispatch handler that echoes routing key and message count.
- **`slack-agent`** (`agents/slack-agent/`): Subscribes to `host.source-records.v1` / `slack`; semantic ingress may delegate PM work via `system/internal_a2a`.
- **`clickup-agent`** (`agents/clickup-agent/`): Subscribes to `host.source-records.v1` / `clickup`; `onDispatch` groups lifecycle rows per unit, runs `withTask` (unit-scoped ingress `#1` + task scope), then `InferClickUpIntent({})` (transcript from the unit prelude) → `PlanClickUpWork` → `runClickUpStructuredPlan` with `openA2aExecutionSession` so **intent/plan/step** provenance matches chat. Clarification during dispatch is rejected (same as slack-agent).
- **`task-lifecycle-demo`** (`tests/fixtures/agents/task-lifecycle-demo/`): Full conversational lifecycle with both `run` and `onDispatch`.

## Provenance

`HostSourcePollRecorded`, `AgentEventEmitted`, `HostDispatchAccepted`, and `HostDispatchRejected` emit **event-level lineage** (ops/Mermaid) and project to **`operational_event` conversation-history rows** (`role: host`, kinds such as `source_poll_recorded`, `agent_event_emitted`, `dispatch_accepted`, `dispatch_rejected`, `dispatch_transport_error`). These rows appear in HTTP `profile=full` only; `profile=compact` strips them. They are **not** included in BAML `conversation_transcript` projection.

For `host.source-records.v1`, actionable ingress text is **also** written per dispatch unit in each `withTask` prelude (task-scoped ingress `user` `Message` with `user_speaker_kind: ingress` and derived activity anchor); publish does **not** also emit a global poll-batch `user` line. Each `withTask` prelude injects the unit’s `records[]` slice as **wire JSON** (delimiter `--- host.source-records.v1 ---` + pretty-printed `{ "records": [...] }`) — the same fields the agent receives in dispatch `messages[0]`; the host does **not** rewrite records into title/description summaries. Agents own interpretation in `onDispatch` / BAML. Dispatch requests carry optional `context_id`, `task_id`, and `message_id`; scope is built via `invocation_scope_for_agent_dispatch` in `crates/baml-rt-core/src/dispatch.rs`.

### Agent-emitted events

An agent's emission is recorded as the emitter's, never as a host poll:

- **No poll row.** An agent-emitted event writes no `source_poll_recorded` row. That also keeps the Karakara Gate's flow origin where the Context's real ingress put it: a chain started from a chat stays a live-chat flow.
- **Emission row.** The first publish writes one `AgentEventEmitted` row (`agent_event_emitted`) per event. It carries the emitter's Agent Package, the event's `hop_count`, and as `task_id` the Task the event was emitted from, and is linked to the emitting Agent (`A2A_AGENT_EVENT_EMITTER`). Its identity is derived from the event, so a publish repeated after a restart overwrites the row.
- **Causal edge.** When a subscriber accepts, its `dispatch_accepted` row carries the subscriber's own Task as `task_id`, the emitting Task as `causation_task_id`, and the `hop_count`. The graph gets one edge per subscriber: dispatch `Task` → emitting `Task`, `WAS_CAUSED_BY`. A chain is read by following those edges from Task to Task.
- **One Context.** Every row and Task of the chain is in the Context of the first emission.

`GET /contexts/{context_id}/conversation-history` (`profile=full`) returns these fields on the `operational_event` rows.

Failed tool calls, LLM failures (`llm_call_failed`), prompt rejections (`prompt_rejected`), and terminal task status transitions (`task_status_changed`) also project as `operational_event` rows with `role: system` when present in the provenance graph.

**Record kinds (wire):** `slack.message`, `clickup.lifecycle_event`, `github.issue_event` — see `crates/tools/*/src/source_records.rs`.

For **`system/callback`** detached continuation, the host mints a **child** dispatch `context_id` / `task_id` on the emitted event while storing the **scheduling** A2A scope separately. Callback delivery deferral uses **only** the scheduling scope (with `requesting_agent_id`), not the minted dispatch ids. When dispatch is accepted, the runner may record a provenance link from the dispatch task to the scheduling task (`WAS_SCHEDULED_FROM`); see `crates/baml-rt-provenance/PROV_MAPPING.md`.

## Discovery

Two system tools surface event-related metadata:

- **`system/discover_tools`**: Returns `ToolDiscoveryRecord` which includes `event_sources` — the event source kinds each tool can produce.
- **`system/discover_agents`**: Returns agent cards with `subscriptions`, filterable by `requiredSchemaVersions` and `requiredSourceKinds`.

## Current State

The **task-daemon** polls external sources (Slack, ClickUp, GitHub) and publishes `host.source-records.v1` via `POST /events/publish`. The runner records provenance and dispatches to agents subscribed on `event:intake`. **`clickup-agent`** is the production subscriber for `source_kinds: ["clickup"]` and processes lifecycle batches in `onDispatch` without requiring a separate ingress-only package.

Production tools can now declare `event_sources` in their metadata and register host-managed producers through inventory. `support/slack` is the first production tool wired through the generic producer path, while `internal-dev/get_weather` remains the minimal metadata/discovery example.

## Slack As A Source Of Work

Slack is a good example of the boundary this system is trying to enforce:

1. The host-managed `support/slack` producer polls configured channels and emits raw `host.source-records.v1` batches. Publish records poll metadata as `operational_event` rows; per-unit actionable text arrives in each `withTask` prelude (see § Provenance above), not as a global poll-batch `user` Message.
2. `slack-agent` `onDispatch` groups raw records into conversation units and calls `withTask({ unitKey, records })` per unit — **no host enrichment** of those records.
3. Inside each unit handler, the agent runs BAML (`InferSlackIntent`, planning) against `conversation_transcript` and may open `support/slack` tool sessions when the model needs thread replies or history.
4. Downstream PM delegation happens only after agent BAML/tool steps, not from host-side pre-interpretation.

The raw poll batch is often not the work unit; the work unit is one conversation slice per `withTask`, with meaning produced by the agent’s LLM and tools.

The coordinator is still downstream of this flow. It is not the universal raw-event sink.

## Task executing-agent binding

Every task scope that will carry agent-attributed work (LLM calls, tool sessions, episode headers) must bind the task to its **booted executing agent** before attribution. Binding is the write-side ceremony:

1. `TaskExists` (idempotent)
2. `TaskExecutionStarted` → repoints `WAS_LAST_EXECUTED_BY` on the `Task` entity to the stable `Agent`

Reads resolve task→agent via that single head pointer (`get_task_agent_id`). There is no read-side multi-hop fallback.

| Scope establishment path | Emits binding? |
| --- | --- |
| A2A chat (`insert_message_with_scope`, task upsert, stream chunk) | Yes — `bind_task_executing_agent_for` |
| `withTask` prelude | Yes — before unit `MessageReceived` |
| `handle_dispatch` when `context_id` + `task_id` present | Yes — before `onDispatch` |
| `CallbackDispatchContextsLinked` | Yes — normalizer repoints dispatch task head |
| Tool/LLM on minted task scope (metadata carries `agent_id`) | Defense-in-depth — normalizer repoints in same batch |
| Poll ingress (task-scoped, nil host agent) | **No** — poll speaker is not an executing agent |

**Invariants:**
- Head pointer is never bound to the nil UUID sentinel.
- Once bound, a task belongs exclusively to its first executing agent (`TaskOwnedByAnotherAgent`); `A2aAgent::handle_live_message_stream` checks `TaskRepository::is_task_owned_by_another_agent` (`get_task_agent_id`) before stale `message.taskId` stripping so foreign writes cannot bypass ownership rejection during the bootstrap window before the owner's first `TaskStatus` commits.
- Episode API returns 404 for unbound tasks (poll ingress, `task_exists`-only) — use observation/ops surfaces instead.

Implementation: [`crates/baml-rt-provenance/src/task_agent_binding.rs`](../../crates/baml-rt-provenance/src/task_agent_binding.rs).

## Adding a New Event Source

1. **Declare `event_sources`** on the tool:
   ```rust
   #[baml_tool(
       name = "support/slack",
       description = "Read Slack messages and channels.",
       tags = ["support", "slack", "read"],
       event_sources = ["slack"],
   )]
   ```
2. **Implement polling or webhook logic** in the tool or a companion daemon.
3. **Produce `AgentDispatchRequest`** with the appropriate `routing_key`, `message_type`, and `messages`.
4. The dispatch path is already source-agnostic — the host matches subscriptions and delivers to agents regardless of which tool produced the event.
