---
status: proposed
date: 2026-12-06
---

# ADR-0001: Agent-to-Agent Event Choreography on the Host Event Spine

We extend the existing host-to-agent event delivery spine (`ProducedEvent` → `IngressStore` → `EventDispatcher` → `EventSubscription` → `onDispatch`) with a host-mediated `system/emit_event` tool and manifest `emits` allowlist so agents can publish typed domain events to other agents without a coordinator. Keeping one unified, transport-agnostic event bus avoids duplicating subscription/provenance machinery while enforcing strict host-owned addressing, context continuity, and emission boundaries.

```mermaid
flowchart LR
  EMIT["Emitting Agent<br/>(Deterministic TS via openToolSession)"] -->|"system/emit_event<br/>(karakara:tier=1)"| CHECK{"Host Validation<br/>manifest.emits +<br/>non-reserved schema"}
  CHECK -->|"undeclared / reserved"| DENY{{"Reject Tool Call"}}
  CHECK -->|"valid + stamp host fields"| STORE[("IngressStore<br/>(SurrealDB)")]
  STORE -.->|"tokio::sync::Notify"| PROD["AgentEventProducer<br/>(EventDispatcher)"]
  PROD -->|"HostPublishService"| MATCH{"Match Subscriptions<br/>(skip emitting agent)"}
  MATCH -->|"0 matches"| NOOP(["Log & Mark Delivered"])
  MATCH -->|"concurrent fan-out<br/>(same context_id, per-agent task_id)"| SUBA(["Subscriber Agent A<br/>onDispatch"])
  MATCH -->|"concurrent fan-out<br/>(same context_id, per-agent task_id)"| SUBB(["Subscriber Agent B<br/>onDispatch"])

  classDef ok stroke:#0072B2,stroke-width:2px
  classDef deny stroke:#D55E00,stroke-width:2px
  class STORE,NOOP,SUBA,SUBB ok
  class DENY deny
```

## Inner Primitives Contract

### 1. Unified Subscription Spine & Host-Enforced Addressing

Agents reuse `EventSubscription` (`crates/baml-rt-core/src/event_subscription.rs`), `ProducedEvent` (`crates/baml-rt-core/src/event_producer.rs`), and `onDispatch` unchanged. No parallel flow or pub/sub primitive is introduced.

For every agent-emitted event, the host constructs addressing fields from the authenticated calling agent:

| Field | Value | Ownership |
| --- | --- | --- |
| `schema_version` | Domain event name (e.g. `incident.diagnosed.v1`) | Caller-selected, allowlisted by `manifest.json` |
| `source_kind` | `"agent"` | Host-fixed (cannot be spoofed) |
| `source_key` | `"agent:<pkg>"` or `"agent:<pkg>/<topic>"` | Host-constructed from authenticated `agent_package` + optional sanitized `topic` |
| `routing_key` | `"agent:event"` | Host-fixed |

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

The host enforces two invariants on every `system/emit_event` call:
1. `schema_version` must appear in the calling agent's declared `discovery.emits`.
2. Reserved runtime prefixes (`host.*`, `system.*`) are rejected for agent emissions.

`system/discover_agents` surfaces both `subscriptions` and `emits`, exposing the static event topology for discovery, UI visualization, and future deploy-time cycle checks.

### 3. Emission Tool (`system/emit_event`) & Agent Boundary

`system/emit_event` is implemented as a standard host tool in `crates/tools/system` (declaring `event_sources = ["agent"]`) so emission flows through the Rust tool session FSM and records provenance automatically.

- **Invocation boundary**: Callable from deterministic TypeScript via `openToolSession("system/emit_event", ...)`, and **excluded from LLM `tool_schema_prelude` by default**. Deterministic TS validates structured BAML outputs before emitting, preventing LLMs from firing unsolicited events mid-reasoning.
- **Karakara Gate tier**: Tagged `karakara:tier=1` (see `docs/assertions/karakara-gate.md`) so deterministic TS calls without an LLM `ParseArtifact` pass through an enforced gate; external mutating side effects remain behind Tier 2 / Tier 3 gates in downstream subscriber tools.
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
  - When `dedupeKey` is present, the host derives a deterministic `IngressId` from `(context_id, emitter_pkg, schemaVersion, dedupeKey)` so `IngressStore::enqueue` deduplicates replays. When absent, the host mints a fresh ID.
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
  `hopCount` increments from the incoming dispatch request's metadata (defaulting to `0` on external ingress).

### 4. Durable Distribution Pipeline & Fan-Out

- `system/emit_event` persists an `IngressItem` (`source_kind = "agent"`) into the SurrealDB-backed `IngressStore` (`crates/baml-rt-core/src/ingress_store.rs`, implemented by `DeploymentStateStore`) and signals an in-process `tokio::sync::Notify` wake-up on the runner's `EventDispatcher` loop.
- A companion `AgentEventProducer` (same push→drain pattern as `crates/tools/grafana-alerts`) drains pending `source_kind = "agent"` items immediately into `HostPublishService::publish` (`crates/baml-rt-core/src/event_delivery.rs`).
- **Fan-out semantics** in `deliver_to_subscribers`:
  - **Concurrent fan-out** across all matched subscribers (independent subscribers do not serialize behind each other's LLM turns).
  - **Skip self-delivery by default**: the emitting agent package is excluded from matched targets. Deliberate self-continuation continues to use `system/callback`.
  - **Zero-subscriber handling**: unchanged from `EventDispatcher::deliver_event` (log warning, record metric, mark delivered so unconsumed events never stall the queue).

### 5. Context Continuity & Causal Provenance

- **Strict `context_id` inheritance**: `system/emit_event` always inherits `context_id` from `ToolSessionContext` with no caller override. Intake boundaries (e.g. webhook fingerprinting or `withTask` units) mint contexts; downstream event choreography stays under one provenance umbrella.
- **Per-subscriber task isolation**: `ProducedEvent.task_id` is left `None` so `ensure_dispatch_task_scope` (`crates/baml-rt-core/src/dispatch.rs`) mints one isolated deterministic `task_id` per matched subscriber under the shared `context_id` (preventing `TaskOwnedByAnotherAgent` collisions).
- **Agent-attributed provenance**: `HostPublishService::publish` and `HostIngressRecorder` (`crates/baml-rt-core/src/host_ingress_recorder.rs`) attribute `source_kind == "agent"` events to the emitting `(agent_id, task_id)` and link each dispatched subscriber task causally back to the emitting task rather than recording an anonymous nil-agent host poll (`record_source_poll`).

## Considered Options

- **Separate "flow" primitive alongside webhook subscriptions**: Rejected. `EventSubscription` and `ProducedEvent` are already transport-agnostic (proven by `system/callback`). Splitting them would double manifest schemas, discovery APIs, and provenance paths, and couple subscribers to producer transport.
- **Caller-supplied raw `source_key` or bare `<pkg>` `source_key`**: Rejected. Allowing arbitrary `source_key` values lets an agent spoof external keys (e.g. `slack:C123`), and bare `<pkg>:<topic>` can collide with `<kind>:<id>` keys when subscriptions omit `source_kinds`.
- **In-memory `mpsc` channel or synchronous inline `publish` inside `system/emit_event`**: Rejected. Inline publish blocks the emitting agent on downstream LLM turns and risks deadlocks; an in-memory channel drops in-flight events across restarts and misses the existing `IngressStore` persistence seam.
- **Optional `contextMode: "new"` on `system/emit_event`**: Rejected. Letting mid-chain agents unilaterally fork new contexts fractures the single-`context_id` provenance umbrella. Context boundaries belong at intake.
- **Exposing `system/emit_event` in LLM `tool_schema_prelude` by default**: Rejected. Event emission is a contract boundary; deterministic TS should validate BAML structured outputs before emitting rather than letting an LLM trigger arbitrary downstream workflows mid-thought.
- **Sequential fan-out or allowing self-dispatch**: Rejected. Sequential dispatch couples unrelated subscriber latencies; self-dispatch creates accidental infinite loops when `system/callback` already handles intentional self-continuation.

## Consequences

- **Immediate composability**: Any existing or new agent can participate in multi-agent choreography using only `manifest.json` (`subscriptions` + `emits`), `onDispatch`, and `openToolSession("system/emit_event", ...)`.
- **Clean operational guardrail seams**: Because `IngressStore`, `dedupeKey`, `emits`, and `metadata.hopCount` are in place from day one, future operational guardrails—hard `max_hops` rejection, deploy-time cycle validation, per-subscriber retry/backoff/DLQ, and per-context token budgets—layer onto the host without breaking agent contracts.
- **Existing `HostPublishService` behavior change**: Switching `deliver_to_subscribers` from sequential to concurrent fan-out and adding agent-attributed provenance alongside `record_source_poll` will require updating delivery and provenance tests that assume sequential ordering or unconditional poll rows.
- **Per-subscriber delivery tracking deferred**: `IngressStore::mark_delivered` currently tracks delivery per `IngressItem`, not per `(IngressItem, subscriber)`. Partial fan-out failure semantics remain aligned with current `EventDispatcher` behavior until per-subscriber outbox/DLQ tracking is added.

## Affected Crates & Seams

| Area | Crate / File | Change |
| --- | --- | --- |
| Manifest & discovery | `crates/baml-rt-core/src/package.rs`, `crates/baml-rt-core/src/agent_routing/discovery.rs` | Add `emits: Vec<EventSchemaVersion>` to `ManifestDiscovery` and discovery DTOs |
| Event tool & producer | `crates/tools/system/src/` (`metadata.rs`, `bundle.rs`, new `emit_event` + `agent_event_producer`) | Implement `system/emit_event` (`karakara:tier=1`, hidden from LLM prelude by default) and `AgentEventProducer` |
| Delivery & fan-out | `crates/baml-rt-core/src/event_delivery.rs` | Concurrent subscriber fan-out; skip self-delivery for `source_kind == "agent"` |
| Provenance attribution | `crates/baml-rt-core/src/host_ingress_recorder.rs`, `crates/baml-rt-provenance/` | Record agent-attributed emission + causal edge to spawned subscriber tasks |
| Runner wake-up | `crates/baml-agent-runner/src/lib.rs`, `crates/baml-rt-a2a/src/event_dispatcher.rs` | Wire `Notify` wake-up from `system/emit_event` enqueue into the dispatcher loop |
| Docs | `docs/assertions/host-to-agent-event-delivery.md` | Capture agent-emitted event invariants when implemented |
