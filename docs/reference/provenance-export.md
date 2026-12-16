# Provenance Export

A Provenance Export is a signed file holding the [Provenance Log](../adr/0002-tamper-evident-provenance-log.md) entries of one Context, or of one Task in it. Anyone with the file and the Runner's public key can check it offline, without the Runner or its database.

## Create and verify

The Runner must run with [`--provenance-signing`](agent-runner.md#provenance-signing).

```bash
# Operator: download the export. The token is read from RUNNER_TOKEN.
karak provenance export --context my-context-id --output export.jsonl
karak provenance export --context my-context-id --task my-task-id --output task.jsonl

# Operator: print the public key and give it to the auditor separately from the file
karak provenance public-key --state-dir ./.runner-state

# Auditor: verify offline
karak provenance verify-export export.jsonl --public-key "$KEY"
```

`verify-export` exits non-zero on any failure. `--json` prints the report as JSON. After a key rotation, pass the older public keys too (`--public-key` is repeatable): Signed Heads made before the rotation need them.

The HTTP route is `GET /contexts/{context_id}/provenance-export`, with an optional `task_id` query parameter. It is an operator route (`X-Runner-Token`).

| Status | Meaning |
| --- | --- |
| `200` | The export, as `application/jsonl` |
| `401` | Missing or wrong Runner token. As on the other operator routes, a standalone Runner without `RUNNER_TOKEN` does not ask for one |
| `404` | The log has no entries for the Context or Task |
| `409` | The Runner does not sign |
| `500` | Internal error, or the stored log failed verification |

An export first signs the head of each chain it needs, if that head is not signed yet, as the periodic sweep does. It then verifies the stored chains and refuses to export one that fails. This finds damage and edits made without recomputing the hashes. It does not find a chain that was rewritten together with its hashes while its Signed Heads were deleted.

## What it shows, and what it does not

- **The file is signed, not encrypted.** It holds full event bodies, such as prompts, messages, tool arguments and results. Send it over a channel you trust.
- **Get the public key from the operator, not from the sender of the file.** A forger can sign a false file with their own key.
- **It proves the record was not changed after the Runner signed it**, not that it was true when written. The operator holds the key and could sign a rewritten log ([ADR-0002 §7](../adr/0002-tamper-evident-provenance-log.md#7-trust-in-the-operator)).
- **A Task export cannot show that nothing was left out.** Tasks share the chain of their Context. Entries that do not name the Task appear as hashes only, and the verifier reports how many there are. They include Context-level events that carry no Task id, except the ownership events of Agents that took part in the Task.
- **Other Contexts are not included**, even when an Agent delegated work to them. Export each one.

## Format: `karakara-prov-export/v1`

UTF-8 JSON Lines: one JSON object per line, each ending in `\n`. Every object has a `kind`. Hashes, keys and signatures are lowercase hex. A breaking change gets a new version, and a verifier rejects a version or a field it does not know.

| Order | `kind` | Fields |
| --- | --- | --- |
| First line | `header` | `format`, `scope` (`context_id`, optional `task_id`), `runner_id`, `exported_at_ms` |
| Per chain | `entry` | `chain_id`, `seq`, `prev_hash`, `event_hash`, `entry_hash`, optional `event_json` |
| After the entries of its chain | `signed_head` | `chain_id`, `seq`, `entry_hash`, `signed_at_ms`, `runner_id`, `key_id`, `alg`, `signature` |
| After all chains | `blob` | `sha256`, `body` |
| Last line | `signature` | `alg`, `key_id`, `signature` |

- **`event_json`** is the logged text as a JSON string, so its exact bytes survive. Without it, the event is withheld and only its hash is present.
- **Chains:** the whole chain of the Context, then the part of the Runner's `lifecycle` chain that holds the boots named by the included events. Boots of other Agents appear as hashes.
- **Blobs:** an event field over 16 KiB is logged as `{"$sha256": …, "$bytes": n}`, and its body is in the `blob` line with that hash. A body the Runner no longer has is left out and reported.
- **Entry hashes and Signed Heads** use the layouts in [ADR-0002 §2 and §5](../adr/0002-tamper-evident-provenance-log.md).

The last line signs the exact bytes of all lines before it, including the final `\n`, with Ed25519:

```
signed_bytes = "karakara-prov-export-v1" 0x00 || SHA-256(all lines before the last)
```

The signature line has no whitespace, and its fields are in the order `kind`, `alg`, `key_id`, `signature`.

### Where the facts are

Nothing is summarized in the file, so no summary can disagree with the events. The verifier's report is read from them:

| Fact | Event |
| --- | --- |
| Revision: `agent_id` and `artifact_hash` | `AgentBooted`, named by `TaskExecutionStarted` or by an `AuditDecision` that records which boot owns the Agent in the Context. After a redeploy, only the second names the new Revision |
| Toolset digest | `tool_digest` in `ToolCallStarted` and `ToolCallCompleted`. Only External Tools have one |
| Karakara Gate decision and its principal | `AuditDecision`, with `decision` set to `gate_requested` or `gate_decided`. Outcomes the Gate reached without asking anyone are in the `metadata` of the tool call, and are not in the report |

### What the verifier checks

1. The last line is a valid signature, under a trusted key, of everything before it.
2. Every included event matches its `event_hash`, every entry matches its `entry_hash`, and each entry links to the one before it. The Context chain starts at `seq` 0.
3. Each chain has a Signed Head. Every Signed Head has a valid signature under a trusted key and matches its entry.
4. Each blob matches its hash and size.
5. A Context export withholds no event.

It reports without failing: withheld entries, entries after the last Signed Head (covered by the export signature only), boots that are not in the log, Agents that took part without a recorded Revision, and missing blob bodies.
