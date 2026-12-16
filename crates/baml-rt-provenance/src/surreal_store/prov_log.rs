// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! SurrealDB persistence for the Provenance Log (`prov_log`, `prov_log_head`, `prov_log_pending`).

use std::collections::{BTreeSet, HashMap, HashSet};

use baml_rt_core::ids::ActivityAnchorId;
use serde_json::Value;

use super::{
    SurrealProvenanceStore, WRITE_CONFLICT_MAX_ATTEMPTS,
    helpers::{check_and_take_zero, map_surreal_error},
    is_duplicate_record_write, is_transaction_conflict, jittered_backoff,
    signed_head::{create_signed_head_sql, signed_head_binds},
};
use crate::{
    context_agent_leases::ContextAgentFence,
    error::{ProvenanceError, Result},
    events::ProvEvent,
    prov_log::{
        EncodedLogEvent, EntryHash, EventHash, GENESIS_PREV_HASH, OffloadedLogBlob, ProvLogChainId,
        ProvLogEntry, ProvLogHead, ProvLogPending, compute_entry_hash, decode_event_from_log,
        encode_event_for_log, find_log_blob_refs,
    },
    prov_log_verify::{
        ChainVerificationReport, LogVerificationReport, RawBlobRow, RawChainSnapshot,
        SignatureCheck, verify_chain_raw,
    },
    signed_head::SignedHead,
    surreal_tables::{
        PROV_LOG_ROW_SELECT, TBL_BLOB, TBL_CONTEXT_AGENT_LEASES, TBL_PROV_LOG, TBL_PROV_LOG_HEAD,
        TBL_PROV_LOG_PENDING, TBL_PROV_SIGNED_HEAD,
    },
};

pub(super) fn required_str<'a>(row: &'a Value, field: &str, table: &str) -> Result<&'a str> {
    row.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| ProvenanceError::CorruptLogRow {
            reason: format!("{table} row missing string `{field}`"),
        })
}

pub(super) fn required_u64(row: &Value, field: &str, table: &str) -> Result<u64> {
    row.get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| ProvenanceError::CorruptLogRow {
            reason: format!("{table} row missing u64 `{field}`"),
        })
}

pub(crate) fn decode_log_entry_row(row: &Value) -> Result<ProvLogEntry> {
    let chain_id = ProvLogChainId::try_from_raw(required_str(row, "chain_id", TBL_PROV_LOG)?)?;
    let seq = required_u64(row, "seq", TBL_PROV_LOG)?;
    let event_id = ActivityAnchorId::from(required_str(row, "event_id", TBL_PROV_LOG)?);
    let event_json = required_str(row, "event_json", TBL_PROV_LOG)?.to_string();
    let event_hash = EventHash::parse_hex(required_str(row, "event_hash", TBL_PROV_LOG)?)?;
    let prev_hash = EntryHash::parse_hex(required_str(row, "prev_hash", TBL_PROV_LOG)?)?;
    let entry_hash = EntryHash::parse_hex(required_str(row, "entry_hash", TBL_PROV_LOG)?)?;
    Ok(ProvLogEntry {
        chain_id,
        seq,
        event_id,
        event_json,
        event_hash,
        prev_hash,
        entry_hash,
    })
}

pub(crate) fn decode_log_head_row(row: &Value) -> Result<ProvLogHead> {
    let chain_id = ProvLogChainId::try_from_raw(required_str(row, "chain_id", TBL_PROV_LOG_HEAD)?)?;
    let seq = required_u64(row, "seq", TBL_PROV_LOG_HEAD)?;
    let entry_hash = EntryHash::parse_hex(required_str(row, "entry_hash", TBL_PROV_LOG_HEAD)?)?;
    let stamped_seq = match row.get("stamped_seq") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| ProvenanceError::CorruptLogRow {
            reason: format!("{TBL_PROV_LOG_HEAD} row has non-u64 `stamped_seq`"),
        })?),
    };
    Ok(ProvLogHead {
        chain_id,
        seq,
        entry_hash,
        stamped_seq,
    })
}

pub(crate) fn decode_log_pending_row(row: &Value) -> Result<ProvLogPending> {
    let chain_id =
        ProvLogChainId::try_from_raw(required_str(row, "chain_id", TBL_PROV_LOG_PENDING)?)?;
    let seq = required_u64(row, "seq", TBL_PROV_LOG_PENDING)?;
    let event_id = ActivityAnchorId::from(required_str(row, "event_id", TBL_PROV_LOG_PENDING)?);
    Ok(ProvLogPending {
        chain_id,
        seq,
        event_id,
    })
}

fn build_blob_upserts(blobs: &[OffloadedLogBlob]) -> (String, Vec<(String, Value)>) {
    let mut sql = String::new();
    let mut binds = Vec::with_capacity(blobs.len() * 2);
    for (idx, blob) in blobs.iter().enumerate() {
        let hk = format!("b{idx}_h");
        let bk = format!("b{idx}_body");
        sql.push_str(&format!(
            "UPSERT {TBL_BLOB} SET content_hash = ${hk}, body = ${bk} \
             WHERE content_hash = ${hk} RETURN NONE;\n"
        ));
        binds.push((hk, Value::String(blob.content_hash.clone())));
        binds.push((bk, Value::String(blob.body.clone())));
    }
    (sql, binds)
}

fn lease_guard_sql() -> String {
    format!(
        "LET $lease_token = SELECT VALUE fencing_token \
         FROM {TBL_CONTEXT_AGENT_LEASES} \
         WHERE context_id = $fence_ctx \
           AND agent_id = $fence_agent \
           AND boot_event_id = $fence_boot \
           AND fencing_token = $fence_token \
           AND released = false \
         LIMIT 1;"
    )
}

/// `stamped_seq` moves only when the appended entry is signed in the same transaction.
fn update_head_cas_sql(signed: bool) -> String {
    let stamp = if signed { ", stamped_seq = $seq" } else { "" };
    format!(
        "UPDATE type::record('{TBL_PROV_LOG_HEAD}', $chain_id) \
         SET seq = $seq, entry_hash = $entry_hash{stamp} \
         WHERE seq = $prev_seq \
         RETURN seq"
    )
}

fn create_entry_and_pending_sql(blob_sql: &str, signed: bool) -> String {
    let signed_head_sql = if signed {
        create_signed_head_sql()
    } else {
        String::new()
    };
    format!(
        "CREATE type::record('{TBL_PROV_LOG}', [$chain_id, $seq]) CONTENT {{ \
            chain_id: $chain_id, \
            seq: $seq, \
            event_id: $event_id, \
            event_json: $event_json, \
            event_hash: $event_hash, \
            prev_hash: $prev_hash, \
            entry_hash: $entry_hash \
        }} RETURN NONE;\n\
        CREATE type::record('{TBL_PROV_LOG_PENDING}', [$chain_id, $seq]) CONTENT {{ \
            chain_id: $chain_id, \
            seq: $seq, \
            event_id: $event_id \
        }} RETURN NONE;\n\
        {signed_head_sql}{blob_sql}"
    )
}

fn create_head_sql(signed: bool) -> String {
    let stamped_seq = if signed { "$seq" } else { "NONE" };
    format!(
        "CREATE type::record('{TBL_PROV_LOG_HEAD}', $chain_id) CONTENT {{ \
            chain_id: $chain_id, \
            seq: $seq, \
            entry_hash: $entry_hash, \
            stamped_seq: {stamped_seq} \
        }} RETURN NONE;\n"
    )
}

struct AppendLogTxn<'a> {
    chain_id: &'a ProvLogChainId,
    prev_seq: Option<u64>,
    seq: u64,
    event_id: &'a ActivityAnchorId,
    encoded: &'a EncodedLogEvent,
    prev_hash: EntryHash,
    entry_hash: EntryHash,
    signed_head: Option<&'a SignedHead>,
    fence: Option<&'a ContextAgentFence>,
}

enum TxnAppendResult {
    Applied,
    CasMissed,
    StaleFence,
    UnexpectedStatus(String),
}

impl SurrealProvenanceStore {
    /// Read all `prov_log` entries for `chain_id`, ordered by `seq ASC`.
    pub async fn read_log_entries(&self, chain_id: &ProvLogChainId) -> Result<Vec<ProvLogEntry>> {
        let sql = format!(
            "SELECT {PROV_LOG_ROW_SELECT} \
             FROM {TBL_PROV_LOG} WHERE chain_id = $chain_id ORDER BY seq ASC"
        );
        let response = self
            .db()
            .query(&sql)
            .bind(("chain_id", chain_id.as_str().to_string()))
            .await
            .map_err(map_surreal_error)?;
        let rows: Vec<Value> = check_and_take_zero(response, map_surreal_error)?;
        rows.iter().map(decode_log_entry_row).collect()
    }

    /// Read the current `prov_log_head` row for `chain_id`, if any.
    pub async fn read_log_head(&self, chain_id: &ProvLogChainId) -> Result<Option<ProvLogHead>> {
        let sql = format!(
            "SELECT chain_id, seq, entry_hash, stamped_seq \
             FROM {TBL_PROV_LOG_HEAD} WHERE chain_id = $chain_id LIMIT 1"
        );
        let response = self
            .db()
            .query(&sql)
            .bind(("chain_id", chain_id.as_str().to_string()))
            .await
            .map_err(map_surreal_error)?;
        let rows: Vec<Value> = check_and_take_zero(response, map_surreal_error)?;
        rows.first().map(decode_log_head_row).transpose()
    }

    /// Read all `prov_log_pending` rows ordered by `chain_id ASC, seq ASC`.
    pub async fn read_pending_log_entries(&self) -> Result<Vec<ProvLogPending>> {
        let sql = format!(
            "SELECT chain_id, seq, event_id \
             FROM {TBL_PROV_LOG_PENDING} ORDER BY chain_id ASC, seq ASC"
        );
        let response = self.db().query(&sql).await.map_err(map_surreal_error)?;
        let rows: Vec<Value> = check_and_take_zero(response, map_surreal_error)?;
        rows.iter().map(decode_log_pending_row).collect()
    }

    async fn find_existing_same_hash_seq(
        &self,
        chain_id: &ProvLogChainId,
        event_id: &ActivityAnchorId,
        event_hash: EventHash,
    ) -> Result<Option<u64>> {
        let sql = format!(
            "SELECT seq, event_hash FROM {TBL_PROV_LOG} \
             WHERE chain_id = $chain_id AND event_id = $event_id ORDER BY seq ASC"
        );
        let response = self
            .db()
            .query(&sql)
            .bind(("chain_id", chain_id.as_str().to_string()))
            .bind(("event_id", event_id.as_str().to_string()))
            .await
            .map_err(map_surreal_error)?;
        let rows: Vec<Value> = check_and_take_zero(response, map_surreal_error)?;
        for row in rows {
            let row_hash = EventHash::parse_hex(required_str(&row, "event_hash", TBL_PROV_LOG)?)?;
            if row_hash == event_hash {
                let seq = required_u64(&row, "seq", TBL_PROV_LOG)?;
                return Ok(Some(seq));
            }
        }
        Ok(None)
    }

    async fn execute_append_txn(
        &self,
        txn: &AppendLogTxn<'_>,
    ) -> std::result::Result<TxnAppendResult, surrealdb::Error> {
        let signed = txn.signed_head.is_some();
        let (blob_sql, blob_binds) = build_blob_upserts(&txn.encoded.offloaded_blobs);
        let entry_and_pending = create_entry_and_pending_sql(&blob_sql, signed);
        let head_cas = update_head_cas_sql(signed);

        let (sql, expect_status_row) = match (txn.fence.is_some(), txn.prev_seq.is_some()) {
            (false, false) => {
                let head_sql = create_head_sql(signed);
                (
                    format!("BEGIN;\n{head_sql}{entry_and_pending}COMMIT;"),
                    false,
                )
            }
            (false, true) => (
                format!(
                    "BEGIN;\n\
                     LET $updated = ({head_cas});\n\
                     IF array::len($updated) = 1 {{\n\
                         {entry_and_pending}\
                     }};\n\
                     SELECT array::len($updated) AS applied FROM [1];\n\
                     COMMIT;"
                ),
                true,
            ),
            (true, false) => {
                let guard = lease_guard_sql();
                let head_sql = create_head_sql(signed);
                (
                    format!(
                        "BEGIN;\n\
                         {guard}\n\
                         IF array::len($lease_token) = 1 {{\n\
                             {head_sql}{entry_and_pending}\
                         }};\n\
                         SELECT array::len($lease_token) AS lease_ok, array::len($lease_token) AS applied FROM [1];\n\
                         COMMIT;"
                    ),
                    true,
                )
            }
            (true, true) => {
                let guard = lease_guard_sql();
                (
                    format!(
                        "BEGIN;\n\
                         {guard}\n\
                         LET $updated = IF array::len($lease_token) = 1 {{\n\
                             {head_cas}\n\
                         }} ELSE {{\n\
                             []\n\
                         }};\n\
                         IF array::len($updated) = 1 {{\n\
                             {entry_and_pending}\
                         }};\n\
                         SELECT array::len($lease_token) AS lease_ok, array::len($updated) AS applied FROM [1];\n\
                         COMMIT;"
                    ),
                    true,
                )
            }
        };

        let mut query = self
            .db()
            .query(&sql)
            .bind(("chain_id", txn.chain_id.as_str().to_string()))
            .bind(("seq", Value::from(txn.seq)))
            .bind(("event_id", txn.event_id.as_str().to_string()))
            .bind(("event_json", txn.encoded.event_json.clone()))
            .bind(("event_hash", txn.encoded.event_hash.to_hex()))
            .bind(("prev_hash", txn.prev_hash.to_hex()))
            .bind(("entry_hash", txn.entry_hash.to_hex()));
        if let Some(prev) = txn.prev_seq {
            query = query.bind(("prev_seq", Value::from(prev)));
        }
        if let Some(fence) = txn.fence {
            query = query
                .bind(("fence_ctx", fence.context_id.as_str().to_string()))
                .bind(("fence_agent", fence.agent_id.as_str().to_string()))
                .bind(("fence_boot", fence.boot_event_id.as_str().to_string()))
                .bind(("fence_token", Value::from(fence.fencing_token)));
        }
        if let Some(head) = txn.signed_head {
            for (name, val) in signed_head_binds(head) {
                query = query.bind((name, val));
            }
        }
        for (name, val) in blob_binds {
            query = query.bind((name, val));
        }

        let mut checked = query.await?.check()?;
        if !expect_status_row {
            return Ok(TxnAppendResult::Applied);
        }
        // SurrealDB includes `BEGIN` (index 0) and `COMMIT` (last index) in `IndexedResults`,
        // so the trailing `SELECT ... FROM [1]` status statement is always at `num_statements - 2`.
        let Some(status_idx) = checked.num_statements().checked_sub(2) else {
            return Ok(TxnAppendResult::UnexpectedStatus(format!(
                "append txn returned only {} statements",
                checked.num_statements()
            )));
        };
        let rows: Vec<Value> = checked.take(status_idx)?;
        let Some(row) = rows.first().filter(|v| v.is_object()) else {
            return Ok(TxnAppendResult::UnexpectedStatus(format!(
                "append txn status slot {status_idx} was not an object: {rows:?}"
            )));
        };
        if txn.fence.is_some() {
            let Some(lease_ok) = row.get("lease_ok").and_then(Value::as_u64) else {
                return Ok(TxnAppendResult::UnexpectedStatus(format!(
                    "fenced append status missing integer lease_ok: {row}"
                )));
            };
            if lease_ok != 1 {
                return Ok(TxnAppendResult::StaleFence);
            }
        }
        let Some(applied) = row.get("applied").and_then(Value::as_u64) else {
            return Ok(TxnAppendResult::UnexpectedStatus(format!(
                "append status missing integer applied: {row}"
            )));
        };
        if applied == 1 {
            Ok(TxnAppendResult::Applied)
        } else {
            Ok(TxnAppendResult::CasMissed)
        }
    }

    /// Append one accepted [`ProvEvent`] to the Provenance Log before graph projection.
    ///
    /// Runs under the chain's write lane (`shared_write_lanes`). If an entry with the same
    /// `(chain_id, event_id)` and the same `event_hash` already exists, skips the append and
    /// returns that entry's `(chain_id, seq)` so the caller can re-run projection (ADR-0002 §3).
    /// Retries cleanly on MVCC conflicts, duplicate `(chain_id, seq)` races, or head CAS misses
    /// by re-checking `(chain_id, event_id)`, re-reading the head, and recomputing `entry_hash`.
    ///
    /// An event that ends a Task commits with a Signed Head for its entry (ADR-0002 §5).
    pub(super) async fn append_log_entry(
        &self,
        event: &ProvEvent,
        fence: Option<&ContextAgentFence>,
    ) -> Result<(ProvLogChainId, u64)> {
        let encoded = encode_event_for_log(event)?;
        let chain_id = ProvLogChainId::for_event(event);
        let context_id_opt = event.context_id_opt().map(|c| c.as_str());
        let event_id = event.id();

        let lane = self.shared_write_lanes[self.shared_write_lane(context_id_opt)].clone();
        let _guard = lane.lock().await;

        for attempt in 0..WRITE_CONFLICT_MAX_ATTEMPTS {
            if let Some(existing_seq) = self
                .find_existing_same_hash_seq(&chain_id, event_id, encoded.event_hash)
                .await?
            {
                if let Some(fence) = fence {
                    self.ensure_context_agent_fence(fence).await?;
                }
                return Ok((chain_id, existing_seq));
            }

            let head = self.read_log_head(&chain_id).await?;
            let (prev_seq, next_seq, prev_hash) = match head {
                None => (None, 0u64, GENESIS_PREV_HASH),
                Some(h) => {
                    let next =
                        h.seq
                            .checked_add(1)
                            .ok_or_else(|| ProvenanceError::CorruptLogRow {
                                reason: format!("seq overflow on chain {chain_id}"),
                            })?;
                    (Some(h.seq), next, h.entry_hash)
                }
            };
            let entry_hash =
                compute_entry_hash(&chain_id, next_seq, prev_hash, encoded.event_hash)?;
            // Signed per attempt: a retry lands on another `seq` and `entry_hash`.
            let signed_head = if event.ends_task() {
                self.sign_head_for_append(&chain_id, next_seq, entry_hash)
                    .await
            } else {
                None
            };

            let txn = AppendLogTxn {
                chain_id: &chain_id,
                prev_seq,
                seq: next_seq,
                event_id,
                encoded: &encoded,
                prev_hash,
                entry_hash,
                signed_head: signed_head.as_ref(),
                fence,
            };
            match (self.execute_append_txn(&txn).await, fence) {
                (Ok(TxnAppendResult::Applied), _) => return Ok((chain_id, next_seq)),
                (Ok(TxnAppendResult::StaleFence), Some(fence)) => {
                    return Err(ProvenanceError::StaleContextAgentLease {
                        context_id: fence.context_id.as_str().to_string(),
                        agent_id: fence.agent_id.as_str().to_string(),
                        boot_event_id: fence.boot_event_id.as_str().to_string(),
                        fencing_token: fence.fencing_token,
                    });
                }
                (Ok(TxnAppendResult::StaleFence), None) => {
                    return Err(ProvenanceError::CorruptLogRow {
                        reason: "unfenced append transaction reported stale fence".to_string(),
                    });
                }
                (Ok(TxnAppendResult::CasMissed), _) => {
                    if attempt + 1 >= WRITE_CONFLICT_MAX_ATTEMPTS {
                        return Err(ProvenanceError::Contention {
                            details: format!(
                                "prov_log head CAS missed after {WRITE_CONFLICT_MAX_ATTEMPTS} attempts on {chain_id}"
                            ),
                        });
                    }
                    tokio::time::sleep(jittered_backoff(attempt)).await;
                }
                (Ok(TxnAppendResult::UnexpectedStatus(reason)), _) => {
                    return Err(ProvenanceError::CorruptLogRow { reason });
                }
                (Err(error), _)
                    if is_transaction_conflict(&error) || is_duplicate_record_write(&error) =>
                {
                    if attempt + 1 >= WRITE_CONFLICT_MAX_ATTEMPTS {
                        return Err(ProvenanceError::Contention {
                            details: error.message().to_string(),
                        });
                    }
                    tokio::time::sleep(jittered_backoff(attempt)).await;
                }
                (Err(error), _) => return Err(map_surreal_error(error)),
            }
        }
        unreachable!("prov_log append retry loop returns on every iteration")
    }

    /// Delete the pending-projection row once every graph projection plan has committed.
    pub(super) async fn delete_pending_log_entry(
        &self,
        chain_id: &ProvLogChainId,
        seq: u64,
    ) -> Result<()> {
        let sql = format!("DELETE type::record('{TBL_PROV_LOG_PENDING}', [$chain_id, $seq]);");
        self.run_operational_write(
            &sql,
            vec![
                ("chain_id", Value::String(chain_id.as_str().to_string())),
                ("seq", Value::from(seq)),
            ],
        )
        .await
    }

    async fn read_log_entry_by_key(
        &self,
        chain_id: &ProvLogChainId,
        seq: u64,
    ) -> Result<Option<ProvLogEntry>> {
        let sql = format!(
            "SELECT {PROV_LOG_ROW_SELECT} \
             FROM {TBL_PROV_LOG} WHERE chain_id = $chain_id AND seq = $seq LIMIT 1"
        );
        let response = self
            .db()
            .query(&sql)
            .bind(("chain_id", chain_id.as_str().to_string()))
            .bind(("seq", Value::from(seq)))
            .await
            .map_err(map_surreal_error)?;
        let rows: Vec<Value> = check_and_take_zero(response, map_surreal_error)?;
        rows.first().map(decode_log_entry_row).transpose()
    }

    /// Re-project every Provenance Log entry that still has a `prov_log_pending` row.
    ///
    /// Called at Runner startup to repair crashes between log append and graph projection
    /// (ADR-0002 §1). Replays `lifecycle` entries first, then Context chains in `seq ASC` order.
    /// Fails closed (preserving the pending row) if a referenced offloaded blob is missing or
    /// corrupt so a chain is never projected out of order with missing entries.
    pub async fn replay_pending_log_entries(&self) -> Result<usize> {
        let mut pending_rows = self.read_pending_log_entries().await?;
        if pending_rows.is_empty() {
            return Ok(0);
        }
        // Replay Runner lifecycle events (e.g. AgentBooted) before Context events that
        // reference their boot_event_id, preserving `seq ASC` within every chain.
        pending_rows.sort_by(|a, b| {
            let a_rank = if a.chain_id.is_lifecycle() { 0u8 } else { 1u8 };
            let b_rank = if b.chain_id.is_lifecycle() { 0u8 } else { 1u8 };
            (a_rank, &a.chain_id, a.seq).cmp(&(b_rank, &b.chain_id, b.seq))
        });

        // Clear the in-process reference coalesce cache so every reference node/edge
        // of a pending entry is guaranteed to be upserted into the graph.
        self.write_coalesce.clear();

        let mut replayed = 0usize;
        for pending in pending_rows {
            let entry = self
                .read_log_entry_by_key(&pending.chain_id, pending.seq)
                .await?
                .ok_or_else(|| ProvenanceError::CorruptLogRow {
                    reason: format!(
                        "pending row ({}, {}) has no matching {TBL_PROV_LOG} entry",
                        pending.chain_id, pending.seq
                    ),
                })?;

            let blob_refs = find_log_blob_refs(&entry.event_json)?;
            let blobs: HashMap<String, String> = if blob_refs.is_empty() {
                HashMap::new()
            } else {
                let hashes: Vec<String> = blob_refs
                    .into_iter()
                    .map(|r| r.sha256)
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                self.read_payload_blob_bodies(&hashes).await?
            };

            let event = decode_event_from_log(&entry.event_json, &blobs)?;
            self.ensure_agent_boot_registrations(&event).await?;
            self.project_event(&event, None).await?;
            self.delete_pending_log_entry(&pending.chain_id, pending.seq)
                .await?;
            replayed += 1;
        }
        Ok(replayed)
    }

    /// List every `chain_id` present in any Provenance Log table, sorted lexicographically.
    ///
    /// Includes chains appearing only in `prov_log_head`, `prov_signed_head`, or `prov_log_pending`
    /// so a chain whose `prov_log` rows were deleted is still surfaced during verification.
    pub async fn list_log_chain_ids(&self) -> Result<Vec<String>> {
        let mut chain_ids = BTreeSet::new();
        for table in [
            TBL_PROV_LOG,
            TBL_PROV_LOG_HEAD,
            TBL_PROV_SIGNED_HEAD,
            TBL_PROV_LOG_PENDING,
        ] {
            let sql = format!("SELECT chain_id FROM {table} GROUP BY chain_id");
            let rows = self.query_sql_rows(&sql).await?;
            for row in rows {
                if let Some(chain_id) = row.get("chain_id").and_then(Value::as_str) {
                    chain_ids.insert(chain_id.to_string());
                }
            }
        }
        Ok(chain_ids.into_iter().collect())
    }

    /// Read raw stored Provenance Log rows for `chain_id` without failing on corrupt row payloads.
    ///
    /// The rows come from one transaction, because an append or a signature landing between
    /// separate queries would make a valid chain look broken. SurrealDB runs `BEGIN..COMMIT` in one
    /// storage transaction, and SurrealKV, the engine that stores real logs, serves that
    /// transaction from the snapshot taken when it began.
    pub async fn read_raw_chain_snapshot(&self, chain_id: &str) -> Result<RawChainSnapshot> {
        let sql = format!(
            "BEGIN;\n\
             SELECT {PROV_LOG_ROW_SELECT} \
             FROM {TBL_PROV_LOG} WHERE chain_id = $chain_id ORDER BY seq ASC;\n\
             SELECT chain_id, seq, entry_hash, stamped_seq \
             FROM {TBL_PROV_LOG_HEAD} WHERE chain_id = $chain_id;\n\
             SELECT chain_id, seq, entry_hash, signed_at_ms, runner_id, key_id, alg, signature \
             FROM {TBL_PROV_SIGNED_HEAD} WHERE chain_id = $chain_id ORDER BY seq ASC;\n\
             SELECT chain_id, seq, event_id \
             FROM {TBL_PROV_LOG_PENDING} WHERE chain_id = $chain_id ORDER BY seq ASC;\n\
             COMMIT;"
        );
        let mut response = self
            .db()
            .query(&sql)
            .bind(("chain_id", chain_id.to_string()))
            .await
            .and_then(surrealdb::IndexedResults::check)
            .map_err(map_surreal_error)?;
        // Index 0 is `BEGIN`.
        let mut rows = |index: usize| -> Result<Vec<Value>> {
            response.take(index).map_err(map_surreal_error)
        };
        let (entries, heads, signed_heads, pending) = (rows(1)?, rows(2)?, rows(3)?, rows(4)?);

        // Blobs need no snapshot: they commit with the entry that refers to them, and their key is
        // the hash of their content.
        let mut blob_hashes = HashSet::new();
        for row in &entries {
            if let Some(event_json) = row.get("event_json").and_then(Value::as_str)
                && let Ok(refs) = find_log_blob_refs(event_json)
            {
                for blob_ref in refs {
                    blob_hashes.insert(blob_ref.sha256);
                }
            }
        }
        let hashes: Vec<String> = blob_hashes.into_iter().collect();
        let blobs = self.read_raw_payload_blobs(&hashes).await?;

        Ok(RawChainSnapshot {
            entries,
            heads,
            signed_heads,
            pending,
            blobs,
        })
    }

    async fn read_raw_payload_blobs(
        &self,
        content_hashes: &[String],
    ) -> Result<HashMap<String, RawBlobRow>> {
        let mut out = HashMap::new();
        for chunk in content_hashes.chunks(100) {
            if chunk.is_empty() {
                continue;
            }
            let in_list = chunk
                .iter()
                .map(|h| format!("'{h}'"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT content_hash, body FROM {TBL_BLOB} WHERE content_hash IN [{in_list}]"
            );
            let rows = self.query_sql_rows(&sql).await?;
            for row in rows {
                let Some(hash) = row.get("content_hash").and_then(Value::as_str) else {
                    continue;
                };
                let entry = match row.get("body").and_then(Value::as_str) {
                    Some(body) => RawBlobRow::Body(body.to_string()),
                    None => RawBlobRow::CorruptBody {
                        reason: format!("blob row {hash} has missing or non-string `body`"),
                    },
                };
                out.insert(hash.to_string(), entry);
            }
        }
        Ok(out)
    }

    /// On-demand verification of a single Provenance Log chain (ADR-0002 §6).
    ///
    /// Trust comes solely from `signatures`; `prov_signing_key` is never consulted.
    pub async fn verify_chain(
        &self,
        chain_id: &ProvLogChainId,
        signatures: SignatureCheck<'_>,
    ) -> Result<ChainVerificationReport> {
        self.verify_chain_by_raw_id(chain_id.as_str(), signatures)
            .await
    }

    /// Takes the stored id as is, so that a chain whose id is malformed is reported, not skipped.
    async fn verify_chain_by_raw_id(
        &self,
        chain_id: &str,
        signatures: SignatureCheck<'_>,
    ) -> Result<ChainVerificationReport> {
        let snapshot = self.read_raw_chain_snapshot(chain_id).await?;
        Ok(verify_chain_raw(chain_id, &snapshot, signatures))
    }

    /// On-demand verification of every Provenance Log chain in this store (ADR-0002 §6).
    pub async fn verify_all_chains(
        &self,
        signatures: SignatureCheck<'_>,
    ) -> Result<LogVerificationReport> {
        let chain_ids = self.list_log_chain_ids().await?;
        let mut chains = Vec::with_capacity(chain_ids.len());
        for chain_id in chain_ids {
            chains.push(self.verify_chain_by_raw_id(&chain_id, signatures).await?);
        }
        Ok(LogVerificationReport {
            mode: signatures.into(),
            chains,
        })
    }
}
