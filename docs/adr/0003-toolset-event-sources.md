---
status: accepted
date: 2026-12-28
---

# ADR-0003: Toolset Event Sources on the Host Event Spine

An Agent's Subscription says which events it wants. Nothing says who supplies them, so the host cannot know that it must start, for example, a WhatsApp webhook that no Agent ever calls. We let a Toolset (`.ktool`) declare **event sources**. An operator enables a source on a Runner, the host spawns it at boot, and the source submits events that the host stores in `IngressStore` before acknowledging them. Agents keep subscribing exactly as today and do not know where an event came from.

```mermaid
flowchart LR
  EXT["External provider"] -->|"webhook, poll or socket"| SRC["Source instance<br/>(process spawned by host)"]
  SRC -->|"emit(event)"| CHECK{"Host validation<br/>kind, key, schema, size,<br/>backlog"}
  CHECK -->|"error"| SRC
  CHECK -->|"known event: duplicate"| SRC
  CHECK -->|"one transaction"| STORE[("Event + Context +<br/>chat text + origin")]
  STORE -->|"stored"| SRC
  STORE -.-> LANE["Event lane"]
  LANE -->|"onDispatch"| AGENT["Subscribed Agents"]
  LANE -->|"3 retries used"| FAILED{{"Log and mark failed"}}
  AGENT -->|"whatsapp/send_message<br/>host adds origin"| SRC

  classDef ok stroke:#0072B2,stroke-width:2px
  classDef deny stroke:#D55E00,stroke-width:2px
  class STORE,LANE,AGENT ok
  class FAILED deny
```

## Scope

In this step: sources packaged in a `Trusted` Toolset and spawned by the host, whether they listen on a port, poll, or hold a socket open.

Not in this step:

- Sources the operator runs elsewhere that submit over HTTP, and the credentials they would need. A spawned source needs none: the host knows which process it started.
- Sources in the `Sandbox` tier. An unsandboxed process is the price of accepting inbound traffic.
- Conversations started by an Agent without an originating event.
- Moving the Slack and Grafana intakes, raw datasources or task-daemon. They stay as they are.
- A shared inbox or any coordination between Runners.

## Boundary

| The source owns | The host owns |
| --- | --- |
| Its port or connection | Source identity (`source_kind`, instance name) |
| Provider auth and protocol, including HTTP status codes | Schema, size and backlog checks |
| Parsing and filtering | Deduplication, durability, Context assignment |
| `eventId`, `sourceKey`, `correlationKey`, `origin` | Subscription matching, dispatch, retries, provenance |

The host has no provider-specific code and serves no webhook for these sources.

## Decisions

### 1. Three declarations, three owners

**The Toolset author declares the source** in the `.ktool` manifest:

```json
{
  "name": "whatsapp",
  "runtime_tier": "trusted",
  "sources": [
    {
      "name": "whatsapp/messages",
      "source_kind": "whatsapp",
      "listens": true,
      "secrets": ["WHATSAPP_APP_SECRET"],
      "settings_schema": {},
      "context": { "idle_secs": 86400, "max_age_secs": 604800 },
      "emits": [{ "schema_version": "whatsapp.message.v1", "schema": {} }]
    }
  ]
}
```

Sources are part of the audited bundle, so the existing `tool_digest` approval covers them. A Toolset may contain only sources; today the audit rejects a bundle without tools.

**The operator enables an instance** in `runner.toml`. This is what tells the host to start it:

```toml
[event_sources.whatsapp-eu]
source = "whatsapp/messages"
tool_digest = "sha256:..."
port = 9001                       # required when the source listens
secrets = { WHATSAPP_APP_SECRET = "WA_EU_SECRET" }
settings = {}
```

Each instance is its own process, so one Runner can serve two WhatsApp numbers. Instances of one source share a `source_kind` and are told apart by `sourceKey`. Two different Toolsets cannot claim the same `source_kind`, nor one used by a built-in producer, a raw datasource or `agent`.

**The Agent subscribes**, with no manifest change:

```json
{ "schema_versions": ["whatsapp.message.v1"], "source_kinds": ["whatsapp"] }
```

On deploy and on source restart, the host compares each Subscription with the enabled sources, the built-in producers, raw datasources and other Agents' `emits`. An unmatched Subscription is a **warning**, never an error, and names an approved source that would satisfy it when there is one.

### 2. Submission contract

```ts
await ctx.emit({
  eventId: "wamid.123",                  // stable, from the provider's data
  schemaVersion: "whatsapp.message.v1",
  sourceKey: "whatsapp:business-1",      // must start with "<source_kind>:"
  payload,
  correlationKey: "chat-555",            // optional: groups related events
  origin: { phone: "...", businessId: "1" },              // optional
  chat: { role: "user", author: "customer", text: "..." } // optional
});
```

- `origin` is private data the source's own tools need later. The host stores it, never interprets it, and passes it only to tools of the same Toolset. Agents never see it.
- `chat` is plain text in a fixed shape, independent of `schemaVersion`.

`emit` resolves to `stored` or `duplicate` once the event is durable, without waiting for any Agent. Otherwise it throws, and **nothing is stored**:

| Code | Retryable | Cause |
| --- | --- | --- |
| `invalid_payload` | no | Payload does not match the declared schema; the message names the field |
| `unknown_schema` | no | `schemaVersion` is not in `emits` |
| `invalid_source_key` | no | `sourceKey` lacks the source's own prefix |
| `too_large` | no | Event over 1 MiB |
| `busy` | yes | 10,000 events of this instance are waiting |
| `unavailable` | yes | The store cannot be written |

The host logs and counts every error. The source chooses what to tell its provider.

**Deduplication.** The event identity is a hash of `(source_kind, sourceKey, schemaVersion, eventId)`. `schemaVersion` is included so a source can emit two versions of one event during a migration.

**Atomicity.** The event, its Context assignment, `chat` and `origin` are written in one transaction.

**Checkpoints.** `ctx.checkpoint.get()` and `set()` store one small value per instance for sources that poll. A source sets it after its emits succeed. After a crash in between, it re-reads the page and gets `duplicate`.

### 3. Rust interface

```rust
/// One event submitted by a running source instance.
pub struct SourceEvent {
    pub event_id: SourceEventId,
    pub schema_version: EventSchemaVersion,
    pub source_key: EventSourceKey,
    pub payload: serde_json::Value,
    pub correlation_key: Option<CorrelationKey>,
    pub origin: Option<EventOrigin>,
    pub chat: Option<ChatText>,
}

pub enum EmitReceipt {
    Stored(IngressId),
    Duplicate(IngressId),
}

pub enum EmitError {
    InvalidPayload { path: String, message: String },
    UnknownSchema(EventSchemaVersion),
    InvalidSourceKey(EventSourceKey),
    TooLarge { bytes: usize, limit: usize },
    Busy,
    Unavailable,
}

/// `source` is the host's own record of the process that sent the event.
#[async_trait]
pub trait SourceIngress: Send + Sync {
    async fn emit(&self, source: &SourceInstance, event: SourceEvent)
        -> Result<EmitReceipt, EmitError>;
    async fn checkpoint(&self, source: &SourceInstance) -> Result<Option<String>>;
    async fn set_checkpoint(&self, source: &SourceInstance, value: &str) -> Result<()>;
    async fn record_chat(&self, origin_event: &IngressId, chat: ChatText) -> Result<()>;
}
```

The supervisor protocol gains `StartSource` and `StopSource` (host to supervisor, the first carrying port, settings and secrets), `SourceReady`, and request/response pairs for `emit`, checkpoints and chat text. Today a tool can only send events tied to a call's `request_id`, and the host drops the connection on a message it does not know, so the protocol version is raised and checked in the handshake.

### 4. HTTP interface

Both routes are operator-authenticated, like deploy. `karak source list` and `karak source restart <instance>` call them.

| Route | Result |
| --- | --- |
| `GET /sources` | Each instance's source, digest, state (`starting`, `running`, `skipped`, `stopped`), last error and waiting event count |
| `POST /sources/{instance}/restart` | Re-reads the instance's config and restarts it. `404` if unknown, `409` if the pre-checks fail; the old process then keeps running |

`POST /events/publish` is public and accepts a caller-supplied `source_kind`. It, direct dispatch and the Event Console must refuse a kind owned by an enabled source, as they already refuse `agent`. Otherwise anyone who can reach the Runner could forge a WhatsApp message.

### 5. Process lifecycle

1. The Runner loads its Agents, then starts sources in the background. Sources never delay or prevent boot.
2. For each instance the host verifies approval and digest, resolves secrets, validates settings, and spawns the process. It is `running` once the source reports ready.
3. **A failed start is retried 3 times** with growing delays, then logged and skipped. This covers a missing secret, a port in use, a wrong digest and a source that never becomes ready.
4. A crash follows the same rule. The count resets after 10 minutes of stable running.
5. A skipped source stays off until the Runner or the operator restarts it.

Sources keep running across Agent redeploys, and several Agents can share one.

**Upgrades** stop the old version and then start the new one, since both need the same port. Pre-checks run first. The old process gets 10 seconds to finish. There is no automatic rollback. The gap is covered by provider retries or the checkpoint; a socket source can lose events its provider does not replay.

### 6. Context assignment

A Context is one business operation, and it pins each Agent Package to one Revision. A chat that lives for years must therefore not be one Context: after a redeploy, every later message would be refused.

| Situation | Context |
| --- | --- |
| No `correlationKey` | New one per event |
| Same key, Context still open | Reused |
| Same key, idle for 24 hours | New |
| Same key, Context older than 7 days, even if active | New |
| Same key, a subscribed Agent now has another Revision | New |

The key is scoped by `(source_kind, sourceKey)`. The source declares its limits and the operator can override them. The assignment is stored with the event, so retries keep it. If a redeploy lands between storing and dispatch, the refused Agent gets the event in a new Context, which does not count as a retry.

**Earlier chat.** A new Context does not inherit history. When its first event carries `chat`, the host attaches the last 20 chat messages of that key, up to 16 KB, in a field separate from the payload. They are untrusted user text. They are recorded in the new Context, so provenance shows what the Agent saw. Chat text is deleted after 7 days; the operator can disable the feature or delete a chat.

### 7. Delivery to Agents

Source events use the agent event lane from ADR-0001: per-subscriber delivery records, one dispatch at a time per `(Context, Agent)`, and a failed event does not hold back later ones. Changes:

- **3 retries, then log and mark that subscriber's delivery `failed`.** Delays are about 10 seconds, 1 minute and 5 minutes. The attempt count and next attempt time are columns on the delivery record, not in-memory state. This also applies to agent-emitted events and closes the "No retry bound yet" gap in ADR-0001.
- **An event no Agent matches is kept for 10 minutes**, then logged and closed, so an Agent missing during a redeploy does not lose it. Agent-emitted events keep their ADR-0001 behaviour.
- **Sources have their own concurrency limit**, so they cannot starve events between Agents.

### 8. Replies

An Agent replies by calling the Toolset's own tool, listed in its `tools`:

```ts
whatsapp/send_message({ text: "Your order ships today" })
```

The host resolves the event that started the work, following Delegation, agent-emitted events and `system/callback`, and runs the tool **in the process of the instance that received the event**, with `origin` added outside the Agent's input. The model cannot choose the recipient. After sending, the tool calls `ctx.recordChat(...)` so the reply is part of the earlier chat.

- Without an originating event the tool receives no `origin` and decides what to return; `whatsapp/send_message` returns an error.
- **Callbacks keep the link.** `system/callback` stores the originating event on the callback's row, so an Agent can answer the same chat when a reminder fires, also after a Runner restart. The provider may still refuse a late message; that error goes back to the Agent.
  Existing callback rules are unchanged: deploying an Agent whose behavior changed drops its pending callbacks, so those reminders never fire.
- If the instance is not running, the call fails with `unavailable`.
- The host passes a stable key made of the Task and the call's position, so the tool can avoid a double send when an event is retried.
- **Version mismatch.** The Agent pins the Toolset version it was built with; the instance pins its own. The call is allowed when the tool's `descriptor_digest` is the same in both, and refused with a clear error otherwise.

### 9. Several Runners

Each Runner runs the sources in its own config, with its own inbox and its own Agents, and does not know about the others. Splitting traffic is up to the operator and the provider; events that share a `correlationKey` should reach the same Runner. An event sent to two Runners is processed by both. A port conflict is just a failed start.

### 10. Retention

Nothing removes rows from the inbox today. For source events, payload and `origin` are deleted 7 days after the event is closed, but never while its Context is open. `origin` is also kept while a pending callback links to the event. The event identity is kept for 30 days, so a late provider retry is still a duplicate. Agent-emitted rows keep the retention ADR-0001 requires.

## Failure behaviour

| Failure | Result |
| --- | --- |
| Runner down | Its sources are down too; the provider must retry |
| Source crashes before `emit` returns | The provider retries, or the poller re-reads; a stored event returns `duplicate` |
| Payload does not match its schema | `emit` throws, nothing stored, logged. Fixing the source before the provider gives up recovers it |
| Source cannot start | 3 retries, then skipped; everything else keeps working |
| Agent fails on an event | 3 retries for that Agent only, then `failed` |
| Runner restarts mid-delivery | Attempts and due times are read back from the database |
| Tool process dies after the provider accepted a reply | Outcome unknown: the call fails and is not resent automatically |

## Current gaps this must close

Checked in the code on 2026-12-28:

- The Runner never constructs `TrustedHost`; only tests do. Every bundled tool goes to the sandbox `ToolHost`.
- `TrustedHost` starts a process on first call, keys it by `(tool_digest, node)`, and authorizes `(agent_id, tool_digest)`. Sources need a start at boot, a key that includes the instance, and authority from the operator's config.
- Worker limits assume short calls: `RLIMIT_CPU` caps total CPU time and `worker_idle_timeout` is 5 minutes. Neither may apply to a source.
- Bundle bytes are read from inside an Agent's package. Sources need them by digest from the approved registry.
- The lane keeps its retry list in memory and serves only `source_kind = "agent"`.
- Hop count restarts at Delegation and at `system/callback`, so the link to the originating event needs its own field on the Invocation and on the callback row.

## Considered Options

- **Start a source because an Agent subscribes to it**: Rejected. Deploying an Agent would open an endpoint and use secrets without operator approval, and a schema-only Subscription can match several sources.
- **Name the source in the Agent manifest**, as a dependency or in `tools`: Rejected. It ties the Agent to a producer, and `tools` would expose the source to the model as callable.
- **The host receives the webhook and forwards it**: Rejected. It puts the host back in every provider's protocol and does nothing for polling or sockets.
- **Keep or silently drop events that fail validation**: Rejected in favour of a plain error. The source then decides, and nothing needs quarantine or replay.
- **One Context per chat forever**: Rejected. It breaks on redeploy and grows without limit.
- **Move a Context to the new Revision, or summarize it with a model**: Rejected. The first breaks Revision Pinning; the second costs a call and can invent facts. Plain text is enough.
- **Let the source choose the Context**: Rejected. It could write into another operation's audit trail.
- **A neutral `system/reply` tool**: Rejected. An Agent that sends WhatsApp messages is not meant to be generic.
- **Hold back later messages while one is retried**: Rejected. The customer could wait over 6 minutes for any answer.
- **Require identical Toolset versions in Agent and instance**: Rejected. Every small source fix would mean rebuilding every Agent.
- **A second pub/sub system or an external broker**: Rejected, for the reasons in ADR-0001.

## Consequences

- Any provider can be added without changing the Runner or any Agent that already understands the event.
- Enabling a source is an operator decision to run unsandboxed code with network access, and applies to every tool in that Toolset.
- An Agent may run tool code newer than the version it was built with, as long as the interface is the same.
- Subscribers must still be idempotent: delivery is at-least-once.
- Customer text is stored outside provenance for up to 7 days. Text shown to an Agent is also in the Provenance Log, which is append-only, so deleting a chat does not remove it from there.

## Implementation plan

| PR | Content | Depends on |
| --- | --- | --- |
| 1 | Lane: durable attempts, 3 retries, `failed` state. Useful on its own for agent-emitted events | |
| 2 | `.ktool` `sources`, bundle audit, source-only bundles, snapshot and digest support | |
| 3 | Inbox: `SourceIngress`, atomic write, deduplication, Context assignment, checkpoints, retention. Refuse source-owned kinds on publish | |
| 4 | Supervisor protocol messages and the TypeScript SDK `defineSource` | 2 |
| 5 | `[event_sources]`, boot, 3-retry rule, long-running worker limits, `/sources` routes and `karak source` | 2, 3, 4 |
| 6 | Lane serves source events: own concurrency, 10-minute unmatched window, new Context after a redeploy, Subscription warnings | 1, 3, 5 |
| 7 | Replies: originating event on the Invocation and on callback rows, `origin`, instance routing, interface check, call key | 5, 6 |
| 8 | Earlier chat: storage, `recordChat`, attaching it to a new Context, deletion | 6, 7 |
| 9 | Example source, Agent-author and operator docs, `GLOSSARY.md` | 7, 8 |

After PR 6, an event travels from a spawned source to a subscribed Agent.

`GLOSSARY.md` changes proposed for PR 9: redefine **Event Source**, which today is "a Host Tool capability", and add **Source Instance**, **Origin** and **Earlier Chat**.

## Open point for review

- **Default numbers.** Every limit here is a starting value, not a measured one.
