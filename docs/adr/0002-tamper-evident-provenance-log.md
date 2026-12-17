---
status: accepted
date: 2026-12-08
---

# ADR-0002: Tamper-Evident Provenance Log with Per-Chain Hashes and Signed Heads

The Provenance Graph is described as append-only and immutable, but the store writes it with `UPSERT` and re-points head edges with `DELETE`, and nothing is hashed or signed. Anyone with database access can rewrite history without a trace. We add an append-only **Provenance Log** beside the graph: every accepted `ProvEvent` becomes one hash-chained entry, and a Runner with signing turned on periodically signs the latest hash of each chain. The log becomes the tamper-evident record; the graph stays the read model and is a projection of the log. This ADR covers the first step for issue #133.

```mermaid
flowchart LR
  EV["ProvEvent"] --> GATES{"Existing gates<br/>(validate, anchor invariant,<br/>step-completion gate)"}
  GATES -->|"rejected"| ERR{{"Error, nothing logged"}}
  GATES -->|"accepted"| APPEND["Append transaction<br/>(under the chain's write lane)"]
  APPEND --> LOG[("prov_log entry<br/>+ head row<br/>+ pending row")]
  LOG --> PROJ["Graph projection<br/>(existing write plans)"]
  PROJ --> DONE(["Delete pending row"])
  LOG -.->|"Task terminal: same transaction<br/>otherwise: periodic sweep"| STAMP[("Signed Head")]
  LOG -.->|"startup: replay pending rows"| PROJ

  classDef ok stroke:#0072B2,stroke-width:2px
  classDef deny stroke:#D55E00,stroke-width:2px
  class LOG,STAMP,DONE ok
  class ERR deny
```

## Scope

In this step:

- One log entry per accepted event, chained per Context, plus one lifecycle chain for the Runner.
- A Signed Head per chain, signed with a key on the Runner's disk behind a small interface. Opt-in per Runner.
- A verify command that walks a chain and checks its Signed Heads.

Not in this step:

- **Single Runner only.** Two `karak serve` processes sharing one database (cluster mode) are a known limit: the append is serialized by an in-process lane.
- **Deferred to #142:** anchoring Signed Heads outside the database, so the record holds up against the operator. It does not need the Merkle tree and comes first.
- **Deferred to #140:** the global Merkle tree with inclusion and consistency proofs, KMS and HSM signers, and recording key rotation as a chained event.
- **Deferred to #141:** replaying the log and comparing the result with the graph.
- **Deferred to #134:** the export file, now described in [`provenance-export.md`](../reference/provenance-export.md).

## Decisions

### 1. Write order: log first, then the graph

`write_event` (`crates/baml-rt-provenance/src/surreal_store/writer.rs`) runs in this order:

1. The existing gates, unchanged. A rejected event never reaches the log.
2. The append, in its own transaction under the chain's write lane (`run_shared_event_write` lanes): create the `prov_log` row, advance the head row, create a pending-projection row. The Context fence guard applies to this transaction, so a Runner that lost the lease cannot append.
3. The graph projection, with the existing write plans, unchanged.
4. Delete the pending row once every plan has committed.

A logged event counts as having happened, even when `add_event` returns an error to its caller because the projection failed. The pending row stays and the entry is replayed.

Crash or failure between append and projection:

- The graph is behind the log by that event, fully or partly.
- At startup the Runner re-projects every entry that still has a pending row. Graph writes are `UPSERT`, so replaying a half-projected event is safe.
- There is one pending row per entry, not one counter per chain, because event-owned plans run outside the lane and several events of one Context can be mid-projection at once.

The append is made safe to retry: the row id is `(chain_id, seq)` and the head update is guarded on the previous `seq`, so a retried transaction either fails cleanly or finds its own row. `run_write_with_retry` assumes idempotent statements and must not be used as is.

### 2. Entry format and hashes

The log row stores the event as one text column: `serde_json::to_value(&event)` passed through `payload_storage::canonical_json_string`. The whole `ProvEvent` is included (id, `context_id`, `task_id`, `timestamp_ms`, `data`). Hashes are computed over that text exactly as stored, never over a re-serialization, so a verifier in any language needs no knowledge of Rust's JSON output.

```
event_hash = SHA-256(event_json_bytes)

entry_hash = SHA-256(
    "karakara-prov-log-v1" 0x00
    || u32_be(len(chain_id)) || chain_id
    || u64_be(seq)
    || prev_hash      (32 bytes)
    || event_hash     (32 bytes)
)
```

- The first entry of a chain has `seq = 0` and a `prev_hash` of 32 zero bytes.
- `chain_id` is `context/<context_id>` for a Context chain and `lifecycle` for the Runner chain. The namespace prevents a free-form `ContextId` from colliding with the reserved chain.
- The version tag lets a later format start as `v2` without touching existing chains.
- `event_hash` is separate so a chain can be checked without event bodies, a body can later be removed for retention without breaking the chain, and it can serve as a Merkle leaf later.
- No append time is hashed: the event carries `timestamp_ms` and the Signed Head carries the signing time.
- Hashes are stored as lowercase hex.

Large values: any top-level field of the event's `data` whose canonical JSON exceeds `PAYLOAD_OFFLOAD_THRESHOLD_BYTES` (16 KiB) is replaced by `{"$sha256": "<hex>", "$bytes": n}` and its body is stored in the existing content-addressed blob table. Chain verification does not need the blob. Replay does; an entry whose blob is gone can be verified but not replayed.

### 3. One entry per emission

Event ids are fresh per emission (`next_activity_anchor_id`); only graph node ids are content-addressed. A re-emit is therefore a new event whose projection lands on existing node ids. The log records emissions, not entities: each accepted event gets its own entry even when the projection changes nothing.

The log is indexed on `(chain_id, event_id)`. Before appending, under the lane:

| Existing entry with this event id | Action |
| --- | --- |
| None | Append |
| Same `event_hash` | No new entry; run the projection again |
| Different `event_hash` | Append as a new entry |

The second row absorbs a caller retrying an event that was logged but whose projection failed. The third row is appended, not rejected, so no current caller starts failing; the verifier reports the shared id as a finding.

### 4. Lifecycle chain

`AgentBooted` and `AgentStopped` have no Context. Both go into one Runner-level chain with `chain_id = lifecycle`. `TaskExecutionStarted` carries a `boot_event_id` inside a hashed event, so boots must be in the log for that reference to be protected. The chain uses the existing "no Context" lane, has no fence, and is stamped by the periodic sweep only.

### 5. Signed Head

A Signed Head states that, at a given time, a chain ended in a given hash. Each one is a row in a new append-only table and is never overwritten.

| Field | Content |
| --- | --- |
| `chain_id`, `seq`, `entry_hash` | The head being signed |
| `signed_at_ms` | Runner clock at signing |
| `runner_id` | The id from the state directory |
| `key_id` | SHA-256 of the public key, hex |
| `alg` | `ed25519` |
| `signature` | Hex |

The signature covers a fixed binary layout: every field except the signature, with hashes as raw bytes rather than hex.

```
signed_bytes =
    "karakara-prov-head-v1" 0x00
    || u32_be(len(chain_id)) || chain_id
    || u64_be(seq)
    || entry_hash     (32 bytes)
    || u64_be(signed_at_ms)
    || u32_be(len(runner_id)) || runner_id
    || key_id         (32 bytes)
    || u32_be(len(alg)) || alg
```

Ed25519 via `ed25519-dalek` is a new workspace dependency.

Signing is opt-in per Runner: `--provenance-signing`, off by default. The hash chain is always written.

- **Off:** no key is loaded or created, no sweep runs, and the Runner logs at startup that the log is hash-chained but not signed. The hashes then show corruption and careless edits only: anyone with database access can recompute them.
- **On:** the Runner refuses to start if the key cannot be loaded or created. A signature that fails later does not reject the event; it is logged as an error and the sweep tries again.
- **Turned on later:** the startup sweep signs the current head of every existing chain. That attests the state found at that moment, not that earlier entries were untouched before it.

When a head is signed:

- **A Task reaches a terminal state:** in the same transaction as that event's append. If the signer fails, the event is still logged, unsigned, and the sweep signs the chain later.
- **Periodically:** the head row holds `seq` and `stamped_seq`; a sweep signs every chain where they differ and runs once at startup. What is owed lives in rows, so a restart loses nothing. Default interval 30 seconds, configurable.

Signing sits behind one interface. The first implementation is a key file:

- `<state_dir>/provenance-signing.key`, a 32-byte seed with mode 0600, created on the first start with signing on; the path can be overridden by configuration.
- By default the key is in the same directory as `state.db`. It protects against tampering through database access or on a copied backup, within the limits in §7, not against someone who controls the Runner's disk.

A KMS, an HSM or external publishing are later implementations of the same interface and do not change the chain.

Rotation is manual: replace the key file and restart. New Signed Heads carry the new `key_id`; old ones stay valid under the old key. A table records each key's id, algorithm, public key and first use, and `karak` prints the current public key. That table is a convenience: the verify command takes trusted public keys as input and fails verification on any Signed Head made with a key it was not given (naming its `key_id`, distinct from an invalid signature).

### 6. Verification covers the chain and the Signed Heads

Verification is an on-demand operator command. It never runs on event writes, at startup or in the sweep, and a failure never stops a Runner. A failure is always an error with a non-zero exit; no setting turns it into a pass.

The caller states what to require, and the verifier never learns it from the database, because an attacker could change that:

- **A trusted public key** (`--public-key`, `--public-key-file`): every chain must have a valid Signed Head.
- **`--hashes-only`:** for a log that was never signed. Checks 1, 2 and 4 below; the result says "hashes consistent, NOT tamper-proof".
- **Neither:** an error that explains the choice.

For a chain, the verify command checks:

1. `seq` runs from 0 without gaps, each `prev_hash` matches the entry before, `event_hash` matches the stored event text, `entry_hash` recomputes, and the `event_id` lookup column equals the id inside the hashed event.
2. The head row matches the last entry.
3. With a public key:
   - The chain has at least one Signed Head, and the one recorded by `prov_log_head.stamped_seq` is present. Without this, deleting the Signed Heads and recomputing the hashes would pass.
   - Each Signed Head has a valid signature under a supplied key, and its `seq` and hash match the chain entry at that position. A key that was not supplied fails verification and names its `key_id`, distinct from an invalid signature.
4. Each blob that is present hashes to the reference inside its event. A missing blob is reported as "body unavailable", not as a failure.

It stops at the first failure in a chain and names it. An unknown chain, a chain whose entries are all gone while other rows still refer to it, and a database without chains are failures in every mode. It reports without failing: pending projections, event ids shared by different events, and the number of entries after the last Signed Head, which no signature protects yet.

A new chain on a live database has no Signed Head until the next sweep (30 seconds by default), so requiring signatures can fail until then.

A chain's entries, head row, Signed Heads and pending rows are read in one transaction, so concurrent appends do not make a valid chain look broken. This relies on snapshot isolation, confirmed for SurrealDB 3.0.4 on embedded and remote SurrealKV. The in-memory engine can rarely drop a row from a transaction's snapshot, so checking a `surreal start memory` server under load can report a false failure.

The command does not change provenance records. It is not strictly read-only: opening a SurrealKV directory writes its `LOCK` file and may run recovery. It refuses a directory, namespace or database that does not exist instead of creating it. A backup must be copied while the Runner is stopped.

It does not compare the log with the graph. After this step, an edit to a graph node is not detected.

### 7. Trust in the operator

Left open on purpose. With signing on, this step shows that the entries up to the last remaining Signed Head of a chain are the ones that were signed. With signing off, it holds up against nobody who can write to the database.

Someone with database access, or a copied backup, but no key can still:

- rewrite or remove the entries after the last remaining Signed Head;
- delete newer Signed Heads to make that unprotected tail longer;
- roll the database back to an older state together with its Signed Heads;
- delete a whole chain with all its rows.

None of these is detected from inside the database. Whoever holds the key, which includes the operator of the Runner, can also rewrite a chain and sign new heads with any `signed_at_ms`.

Only a copy of each Signed Head held where the operator cannot rewrite it closes this: a customer's own storage, a public transparency log or a timestamping service. A KMS or an HSM alone does not, because the operator can still ask it to sign a rewritten head; it only stops the key being copied.

Where the private signing key lives changes less than it seems, because the operator also runs the database and the Runner:

| Private key held by | Forge a new Signed Head | Roll back to an older, genuinely signed state | Remove the unsigned tail | Record a false event at write time |
| --- | --- | --- | --- | --- |
| Operator, on disk (this step) | Yes | Yes | Yes | Yes |
| Operator's KMS or HSM (can use, cannot copy) | Yes | Yes | Yes | Yes |
| Another party's signer that signs what it is sent | No | Yes | Yes | Yes |
| Any of the above, plus Signed Heads kept by an outside party | Detected | Detected | Limited to entries since the last anchored head | Yes |

No log design covers the last column: the log proves a record was not changed after it was written, not that it was true when written. That needs independent evidence at the source, such as inputs signed by the party that produced them.

Nothing extra is built for this now. The design keeps it possible: a Signed Head can be checked outside the database with only the public key, it records `key_id` and `alg` so the signer can change without touching the chain, and Signed Heads are durable rows that a later publisher can read and send out. Whether the record must hold up against the operator is decided in #142, the external-anchoring issue.

## Considered Options

- **Graph first, then log.** Rejected. A crash leaves graph facts with no log entry, which verification cannot tell apart from an inserted node.
- **Log entry in the same transaction as the graph write** (the original wording of #133). Rejected as stated: one event already splits into several transactions, so the crash window remains whichever transaction carries the entry.
- **Store the event as a database object and re-serialize to verify.** Rejected. The database may reorder keys and reformat numbers, and every verifier would have to reproduce one serializer.
- **Store every event in full.** Rejected. Prompts, tool arguments and results already live in payload rows; it would roughly double storage.
- **Reject a different event under an existing event id.** Rejected for now. Stricter, but it can break callers that work today.
- **One lifecycle chain per Agent.** Rejected. It multiplies chains and heads to sign for little gain on a single Runner.
- **Replay the log against the graph in this step.** Deferred. Normalization reads the database, concurrent events can project in a different order than they were logged, and head edges are rewritten by design, so a comparison today would raise false alarms.
- **Existence check between log entries and activity nodes.** Not taken. It catches deleted or inserted nodes but not modified ones.

## Consequences

- **The glossary and the runtime thesis change.** The Provenance Graph is no longer "the sole durable source of truth": the Provenance Log is the enforced record and the graph is its projection. "Provenance Log" and "Signed Head" need glossary entries; the glossary currently lists "event log" as a term to avoid for the graph.
- **The serialized shape of `ProvEvent` becomes a durable format.** Old entries always verify, but replaying them requires the types to keep reading old JSON.
- **Every event takes its chain's write lane** and costs one more transaction. Today the lane is held only when the shared plan has real work.
- **Replay is not a pure function of the event.** Normalization reads the database (`get_task_agent_id`, the LLM call ordinal lookup), so a replayed projection is not guaranteed to be identical to the original.
- **Changes after the last remaining Signed Head cannot be detected from inside the database.** While nobody interferes, that window is at most the sweep interval, and zero for a finished Task. Someone with database access can widen it by deleting newer Signed Heads (§7).
- **Acceptance test for this step:** it modifies a log entry, removes one, reorders two and alters a Signed Head, and shows each is detected. Tampering with a graph node belongs to the graph-comparison follow-up.

## Affected Crates & Seams

| Area | Crate / File | Change |
| --- | --- | --- |
| Write path | `crates/baml-rt-provenance/src/surreal_store/writer.rs`, `surreal_store/mod.rs` | Append before projection; pending row; startup replay; retry-safe append |
| Log schema | `crates/baml-rt-provenance/src/surreal_tables.rs` | `prov_log`, head row, pending row, Signed Head table, key table |
| Hashing | `crates/baml-rt-provenance/src/payload_storage.rs` | Reuse canonical JSON and SHA-256; large-value references |
| Signing | `crates/baml-rt-provenance/` (new module) | Signer interface, key-file implementation, sweep |
| Runner | `crates/baml-agent-runner/` | `--provenance-signing`: load or create the key from `state_dir`; start the sweep |
| Verification | `crates/baml-rt-provenance/`, `crates/karakara-os/` | Chain walk and Signed Head check, exposed by `karak provenance verify` and `karak provenance public-key` |
| Docs | `GLOSSARY.md`, `docs/assertions/karakara-runtime-thesis.md` | State what is enforced and what is not |
