---
status: proposed
date: 2026-12-06
---

# ADR-0001: Agent-to-Agent Event Choreography on the Host Event Spine

We extend the existing host-to-agent event delivery spine (`ProducedEvent` → `IngressStore` → `EventSubscription` → `onDispatch`) with a host-mediated `system/emit_event` tool and manifest `emits` allowlist so agents can publish typed domain events to other agents without a coordinator. Keeping one unified, transport-agnostic spine avoids duplicating subscription/provenance machinery while enforcing host-owned addressing, a single `context_id` per business operation, and emission boundaries. Agent events are delivered by a dedicated concurrent lane inside the runner, at-least-once per subscriber, because the existing serial poll loop blocks on every subscriber's turn.

```mermaid
flowchart LR
  EMIT["Emitting Agent<br/>(TS or LLM tool call)"] -->|"system/emit_event<br/>(karakara:tier=1)"| CHECK{"Host Validation<br/>manifest.emits +<br/>non-reserved schema +<br/>hopCount ≤ max_hops"}
  CHECK -->|"undeclared / reserved / too deep"| DENY{{"Reject Tool Call"}}
  CHECK -->|"valid + stamp host fields"| STORE[("IngressStore<br/>(SurrealDB)")]
  STORE -.->|"tokio::sync::Notify"| LANE["Agent Event Lane<br/>(one tokio task per event,<br/>bounded concurrency)"]
  LANE --> MATCH{"Match Subscriptions<br/>(skip emitting agent,<br/>skip already-delivered)"}
  MATCH -->|"0 matches"| NOOP(["Log & Mark Delivered"])
  MATCH -->|"concurrent fan-out<br/>(same context_id, per-agent task_id)"| SUBA(["Subscriber Agent A<br/>onDispatch"])
  MATCH -->|"concurrent fan-out<br/>(same context_id, per-agent task_id)"| SUBB(["Subscriber Agent B<br/>onDispatch"])
  SUBA -->|"accepted"| REC[("Per-subscriber<br/>delivery record")]
  SUBB -->|"failed → retried alone"| LANE

  classDef ok stroke:#0072B2,stroke-width:2px
  classDef deny stroke:#D55E00,stroke-width:2px
  class STORE,NOOP,SUBA,SUBB,REC ok
  class DENY deny
```

## Inner Primitives Contract

### 1. Unified Subscription Spine & Host-Enforced Addressing

Agents reuse `EventSubscription` (`crates/baml-rt-core/src/event_subscription.rs`), `ProducedEvent` (`crates/baml-rt-core/src/event_producer.rs`), and `onDispatch` unchanged. No parallel flow or pub/sub primitive is introduced. A subscriber knows the event contract (`schema_version` + payload shape); whether the event came from an agent, a webhook, or a poll is abstracted away.

For every agent-emitted event, the host constructs addressing fields from the authenticated calling agent:

| Field | Value | Ownership |
| --- | --- | --- |
| `schema_version` | Domain event name (e.g. `incident.diagnosed.v1`) | Caller-selected, allowlisted by `manifest.json` |
| `source_kind` | `"agent"` | Host-fixed (cannot be spoofed) |
| `source_key` | `"agent:<pkg>"` or `"agent:<pkg>/<topic>"` | Host-constructed from authenticated `agent_package` + optional sanitized `topic` |
| `routing_key` | `"agent:event"` | Host-fixed |
| `message_id` | `"agent-event:<ingress_id>"` | Host-fixed |

`source_kind = "agent"` is **internal-only**. `POST /events/publish` and the Event Console reject any `ProducedEvent` carrying it; the only way onto the spine with that kind is `system/emit_event`. Without this the "host-fixed" guarantee is void, because the HTTP ingress accepts caller-supplied `source_kind` and `metadata`.

Because `EventSubscription::matches_published_event` permits matching on `source_keys` without `source_kinds`, prefixing `source_key` with `agent:` matches existing external producers (`slack:C123`, `grafana:local`, `system/callback:<id>`) and makes cross-kind `source_key` collisions impossible. Subscribers can match producer-agnostically via `schema_versions` alone, or narrow via `source_kinds`, `source_keys`, or `source_key_prefixes` (e.g. `agent:grafana-investigator/`).

### 2. Manifest Symmetry & Host Enforcement

Add `emits: Vec<EventSchemaVersion>` alongside `subscriptions` in `ManifestDiscovery` (`crates/baml-rt-core/src/package.rs`):

```json
{
  "discovery": {
    "subscriptions": [
      { "schema_versions": ["grafana.alert.v1"] }
    ],
    "emits": [
      "incident.diagnosed.v1"
    ]
  }
}
```

The host enforces three invariants on every `system/emit_event` call:
1. `schema_version` must appear in the calling agent's declared `discovery.emits`.
2. Reserved runtime prefixes (`host.*`, `system.*`) are rejected for agent emissions.
3. The stamped `hopCount` must not exceed the host-configured `max_hops` (generous default). Self-delivery skip does not stop an A→B→A cycle, and every hop is an LLM turn.

`system/discover_agents` surfaces both `subscriptions` and `emits`, exposing the static event topology for discovery, UI visualization, and future deploy-time cycle checks.

### 3. Emission Tool (`system/emit_event`) & Agent Boundary

`system/emit_event` is implemented as a standard host tool in `crates/tools/system` (declaring `event_sources = ["agent"]`) so emission flows through the Rust tool session FSM and records provenance automatically.

- **Invocation boundary**: An ordinary host tool. The agent author decides per agent whether events are emitted from deterministic TypeScript (`openToolSession("system/emit_event", ...)`), by the LLM through the tool prelude, or both. The host does not hide the tool from the prelude; the `emits` allowlist, `max_hops`, and host-stamped addressing are the boundary, regardless of who calls.
- **Karakara Gate tier**: Tagged `karakara:tier=1` (see `docs/assertions/karakara-gate.md`) so emission passes an enforced gate without a `ParseArtifact`; external mutating side effects remain behind Tier 2 / Tier 3 gates in downstream subscriber tools.
- **Input contract (single event per call)**:
  ```json
  {
    "schemaVersion": "incident.diagnosed.v1",
    "payload": { "...": "single JSON object" },
    "topic": "payments",
    "dedupeKey": "optional-stable-key"
  }
  ```
  - `payload` is wrapped into `ProducedEvent.messages = [payload]`.
  - When `dedupeKey` is present, the host derives a deterministic `IngressId` from `(context_id, emitter_pkg, schemaVersion, dedupeKey)` so `IngressStore::enqueue` deduplicates replays. When absent, the host mints a fresh ID. Dedupe holds only while the inbox row exists, so delivered agent rows are retained for the lifetime of their Context.
- **Output**: `{ "eventId": "<ingress_id>", "enqueued": true | false }`.
- **Host-stamped `ProducedEvent.metadata`**:
  ```json
  {
    "emitterAgent": "<agent_package>",
    "emitterAgentId": "<agent_id>",
    "causationTaskId": "<task_id>",
    "causationMessageId": "<message_id>",
    "hopCount": 1
  }
  ```
- **Emitter identity plumbing**: `ToolSessionContext` today carries only `agent_id`, `context_id`, and `task_id`. It gains the emitter's `agent_package`, the current `message_id`, and the inbound `hopCount`. `hopCount` travels on the dispatch invocation scope (inherited by `withTask` forks), never on caller input; it is `0` for external ingress and conversational turns, and the emitted event carries `inbound + 1`.

### 4. Durable Distribution Pipeline & Fan-Out

- `system/emit_event` persists an `IngressItem` (`source_kind = "agent"`) into the SurrealDB-backed `IngressStore` (`crates/baml-rt-core/src/ingress_store.rs`, implemented by `DeploymentStateStore`) and signals an in-process `tokio::sync::Notify`.
- **Dedicated agent event lane.** Agent items are not drained by the serial `EventDispatcher::poll_and_deliver` cycle, which awaits every subscriber's `onDispatch` (a full agent turn) before polling the next producer. A separate lane inside the runner wakes on `Notify`, claims pending agent items, and delivers each event in its own tokio task under a bounded concurrency limit. A slow subscriber therefore blocks neither other events, nor other producers, nor the next hop of its own chain. A periodic sweep of the same lane covers restart recovery and cluster nodes that never saw the `Notify`.
- **Fan-out semantics**:
  - **Concurrent fan-out** across all matched subscribers of one event.
  - **Skip self-delivery by default**: the emitting agent package is excluded from matched targets. Deliberate self-continuation continues to use `system/callback`.
  - **Zero-subscriber handling**: log warning, record metric, mark delivered so unconsumed events never stall the queue.
- **At-least-once, per subscriber.** The host keeps a delivery record per `(ingress_id, subscriber package)`, written when that subscriber accepts. An item is marked delivered once every matched subscriber has a record; a retry dispatches only to subscribers without one. Subscribers must be idempotent: the per-subscriber `task_id` is deterministic, so a redelivery lands on the same Task and is the idempotency anchor.
- **One dispatch at a time per `(Context, subscriber Agent)`.** The lane holds at most one in-flight dispatch per Context and subscriber and queues the rest in emit order, so a subscriber sees the events of one Context in the order they were emitted. Events of different Contexts run in the same subscriber at once, and different agents stay fully concurrent. This is safe because the agent runtime carries the scope per invocation: the host hands every `onDispatch`, chat turn, `withTask` unit and JS tool call its own invocation object, and each host call names its invocation, so interleaved invocations of one agent record their tool calls under their own Context and Task (issue #125). Before that the runtime resolved the scope from the invocation entered last, and the lane had to serialise per subscriber whatever the Context. Ordering is best-effort: a failed dispatch awaiting retry does not hold back later events for the same Context and agent.
- **Dispatch honours the Execution Lease and Revision Pinning.** `handle_dispatch_by_key` currently skips both `admit_context_route_binding` and `claim_local_pair_lease`, which the conversational and Delegation paths perform. Host dispatch now does both before running `onDispatch`, for every source kind. When another boot holds the pair, the dispatch does not run locally and is reported as a delivery failure, so at-least-once retry picks it up.
- **Inbox claim ownership.** The lane marks agent items delivered itself, directly after fan-out, instead of carrying IDs in a producer checkpoint for the next poll. `IngressStore::requeue_stale` becomes source-kind scoped so the 60-second stale sweeps run by other producers cannot requeue an agent event whose subscriber turn is still in flight.

### 5. Context Continuity & Causal Provenance

- **One Context per business operation, always.** `system/emit_event` inherits `context_id` from `ToolSessionContext` with no caller override and no opt-out. Intake boundaries (e.g. webhook fingerprinting or `withTask` units) mint Contexts; everything the operation causes downstream stays in that Context so the whole operation is traced and audited as one unit. Sharing a Context shares the audit trail (Context Timeline); what each agent sees in its prompt is still governed by its Agent Participation View.
- **Per-subscriber task isolation**: `ProducedEvent.task_id` is left `None` and `message_id` is host-stamped, so `ensure_dispatch_task_scope` (`crates/baml-rt-core/src/dispatch.rs`) mints one isolated deterministic `task_id` per matched subscriber under the shared `context_id` (preventing `TaskOwnedByAnotherAgent` collisions). Without a `message_id` that function mints nothing.
- **Agent-attributed provenance**: `HostPublishService::publish` and `HostIngressRecorder` (`crates/baml-rt-core/src/host_ingress_recorder.rs`) attribute `source_kind == "agent"` events to the emitting `(agent_id, task_id)` and link each dispatched subscriber task causally back to the emitting task rather than recording an anonymous nil-agent host poll (`record_source_poll`).

## Considered Options

- **Separate "flow" primitive alongside webhook subscriptions**: Rejected. `EventSubscription` and `ProducedEvent` are already transport-agnostic (proven by `system/callback`). Splitting them would double manifest schemas, discovery APIs, and provenance paths, and couple subscribers to producer transport.
- **External broker (Kafka, RabbitMQ, NATS JetStream, MQTT)**: Rejected for now. The queue is not the hard part: the inbox already gives durability and dedupe, and volume is bounded by LLM turns. What is missing is concurrent dispatch into agents, per-subscriber acknowledgement, and provenance attribution, all of which we would still write as a broker consumer. A broker also adds a mandatory service to a single-binary `karak serve` and a second durable log beside the provenance graph. `IngressStore` is the seam: if cross-node fan-out volume ever demands it, a broker-backed implementation slots in there without changing agent contracts.
- **Draining agent events through the shared serial producer poll loop**: Rejected. Every subscriber turn would stall Slack, Grafana, callback, and gate-expiry processing, and a chain's next hop could not start until every sibling subscriber returned.
- **At-most-once delivery (mark delivered regardless of subscriber outcome)**: Rejected. Dropping an event silently breaks the operation; duplicates are the subscriber's job to absorb.
- **Whole-item redelivery on partial failure**: Rejected. With concurrent fan-out to side-effecting subscribers, redelivering to the ones that already succeeded makes duplicates the normal case rather than the edge case.
- **Caller-supplied raw `source_key` or bare `<pkg>` `source_key`**: Rejected. Allowing arbitrary `source_key` values lets an agent spoof external keys (e.g. `slack:C123`), and bare `<pkg>:<topic>` can collide with `<kind>:<id>` keys when subscriptions omit `source_kinds`.
- **In-memory `mpsc` channel or synchronous inline `publish` inside `system/emit_event`**: Rejected. Inline publish blocks the emitting agent on downstream LLM turns and risks deadlocks; an in-memory channel drops in-flight events across restarts and misses the existing `IngressStore` persistence seam.
- **Optional `contextMode: "new"` on `system/emit_event`, or a child Context per hop**: Rejected. A business operation is one Context; forking mid-chain fractures the audit unit. Context boundaries belong at intake.
- **Host-forced hiding of `system/emit_event` from the LLM tool prelude**: Rejected. How an agent decides to emit (deterministic TS, LLM, or a mix) is the agent author's implementation detail, the same way subscribers already choose how to handle inbound event types. The host enforces the contract, not the caller's shape.
- **Unrestricted concurrency into one agent**: Rejected. It maximises throughput but loses emit order for a subscriber within a Context. Across Contexts the lane does run one agent concurrently (see above).
- **One dispatch at a time per subscriber Agent, whatever the Context**: Superseded. It was the rule while the agent runtime resolved the scope of a tool call from the invocation entered last; with the scope carried per invocation it only cost throughput.
- **Sequential fan-out or allowing self-dispatch**: Rejected. Sequential dispatch couples unrelated subscriber latencies; self-dispatch creates accidental infinite loops when `system/callback` already handles intentional self-continuation.

## Consequences

- **Immediate composability**: Any existing or new agent can participate in multi-agent choreography using only `manifest.json` (`subscriptions` + `emits`), `onDispatch`, and `system/emit_event`.
- **Subscribers must be idempotent**: At-least-once is the contract. Agent-author docs must say so and point at the stable per-subscriber `task_id` as the dedupe anchor.
- **Two delivery paths until other producers migrate**: External producers keep the serial poll loop and checkpoint-carried delivery marks; agent events use the concurrent lane. Inbox-backed producers (Grafana, Slack) can move onto the lane later; that migration is not part of this ADR.
- **No retry bound yet**: A subscriber that fails forever is retried forever on the sweep interval. Backoff, attempt limits, and a dead-letter state layer onto the per-subscriber delivery record later, along with deploy-time cycle validation and per-context token budgets.
- **`/events/publish` becomes stricter**: Callers publishing `source_kind = "agent"` (including Event Console drafts) are rejected. Operators simulate an agent-emitted contract by publishing the same `schema_version` under a non-agent `source_kind`; schema-only subscribers still match.
- **Provenance tests change**: Agent-attributed emission replaces the unconditional `record_source_poll` row for agent events.

## Affected Crates & Seams

| Area | Crate / File | Change |
| --- | --- | --- |
| Manifest & discovery | `crates/baml-rt-core/src/package.rs`, `crates/baml-rt-core/src/agent_routing/discovery.rs` | Add `emits: Vec<EventSchemaVersion>` to `ManifestDiscovery` and discovery DTOs |
| Emission tool | `crates/tools/system/src/` (`metadata.rs`, `bundle.rs`, new `emit_event`) | Implement `system/emit_event` (`karakara:tier=1`), allowlist + reserved-prefix + `max_hops` checks |
| Emitter identity | `crates/baml-rt-tools/src/tools.rs` (`ToolSessionContext`), dispatch invocation scope | Surface `agent_package`, `message_id`, inbound `hopCount` to the tool |
| Agent event lane | `crates/baml-agent-runner/src/lib.rs`, `crates/baml-rt-a2a/` | `Notify`-woken lane with bounded per-event tasks and periodic sweep, separate from `run_event_poll_loop` |
| Ingress store | `crates/baml-rt-core/src/ingress_store.rs`, `crates/baml-agent-runner/src/deployment_state.rs` | Per-`(ingress_id, subscriber)` delivery record; source-kind scoped `requeue_stale` |
| Delivery & fan-out | `crates/baml-rt-core/src/event_delivery.rs` | Concurrent subscriber fan-out; skip self-delivery and already-delivered subscribers for `source_kind == "agent"`; one in-flight dispatch per `(Context, subscriber Agent)` |
| Dispatch boundary | `crates/baml-agent-runner/src/runner.rs` (`handle_dispatch_by_key`) | Admit route binding and claim the pair lease before `onDispatch`, for all source kinds |
| HTTP ingress | `crates/baml-rt-api/src/handlers.rs`, `crates/baml-rt-api/src/event_console/` | Reject `source_kind = "agent"` on publish and validate |
| Provenance attribution | `crates/baml-rt-core/src/host_ingress_recorder.rs`, `crates/baml-rt-provenance/` | Record agent-attributed emission + causal edge to spawned subscriber tasks |
| Docs | `docs/assertions/host-to-agent-event-delivery.md`, `docs/assertions/how-to-write-agents.md` | Agent-emitted event invariants; subscriber idempotency contract |
