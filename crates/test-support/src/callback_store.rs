// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! In-memory [`CallbackStore`] with the row semantics of the runner's SurrealDB store.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use async_trait::async_trait;
use baml_rt_core::{
    Result,
    callback_store::{
        CallbackStore, CancelCallbackSelector, ScheduleCallbackRequest, ScheduleCallbackResult,
        StoredCallback,
    },
};

/// In-memory callback rows: `pending` until delivered, cancelled or undeliverable.
#[derive(Clone)]
pub struct MemoryCallbackStore {
    next_id: Arc<AtomicU64>,
    rows: Arc<tokio::sync::Mutex<Vec<MemoryCallbackRow>>>,
}

/// One stored callback and its delivery state.
#[derive(Clone, Debug)]
pub struct MemoryCallbackRow {
    pub callback: StoredCallback,
    pub status: &'static str,
    pub emitted_at_unix_ms: Option<u64>,
    pub last_emitted_at_unix_ms: Option<u64>,
}

impl Default for MemoryCallbackStore {
    fn default() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            rows: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        }
    }
}

impl MemoryCallbackStore {
    /// Every row, in scheduling order.
    pub async fn snapshot(&self) -> Vec<MemoryCallbackRow> {
        self.rows.lock().await.clone()
    }

    /// Status of one callback, if it exists.
    pub async fn status(&self, callback_id: &str) -> Option<&'static str> {
        self.rows
            .lock()
            .await
            .iter()
            .find(|row| row.callback.callback_id == callback_id)
            .map(|row| row.status)
    }

    async fn set_status(&self, callback_ids: &[String], status: &'static str) {
        let mut rows = self.rows.lock().await;
        for row in rows.iter_mut() {
            if row.status == "pending" && callback_ids.contains(&row.callback.callback_id) {
                row.status = status;
            }
        }
    }
}

#[async_trait]
impl CallbackStore for MemoryCallbackStore {
    async fn schedule_callback(
        &self,
        request: ScheduleCallbackRequest,
    ) -> Result<ScheduleCallbackResult> {
        let mut rows = self.rows.lock().await;
        if let Some(dedupe_key) = &request.dedupe_key
            && let Some(existing) = rows.iter().find(|row| {
                row.status == "pending"
                    && row.emitted_at_unix_ms.is_none()
                    && row.callback.source_key == request.source_key
                    && row.callback.dedupe_key.as_deref() == Some(dedupe_key.as_str())
            })
        {
            return Ok(ScheduleCallbackResult {
                callback: existing.callback.clone(),
                created: false,
            });
        }

        let callback = StoredCallback {
            callback_id: format!("cb-{}", self.next_id.fetch_add(1, Ordering::Relaxed)),
            source_key: request.source_key,
            dedupe_key: request.dedupe_key,
            payload: request.payload,
            scheduled_for_unix_ms: request.scheduled_for_unix_ms,
            requested_at_unix_ms: request.requested_at_unix_ms,
            context_id: request.context_id,
            task_id: request.task_id,
            scheduling_context_id: request.scheduling_context_id,
            scheduling_task_id: request.scheduling_task_id,
            requesting_agent_id: request.requesting_agent_id,
            requesting_agent_package: request.requesting_agent_package,
            requesting_message_id: request.requesting_message_id,
        };
        rows.push(MemoryCallbackRow {
            callback: callback.clone(),
            status: "pending",
            emitted_at_unix_ms: None,
            last_emitted_at_unix_ms: None,
        });
        Ok(ScheduleCallbackResult {
            callback,
            created: true,
        })
    }

    async fn cancel_callback(
        &self,
        selector: CancelCallbackSelector,
    ) -> Result<Option<StoredCallback>> {
        let mut rows = self.rows.lock().await;
        let found = rows.iter_mut().find(|row| {
            if row.status != "pending" || row.emitted_at_unix_ms.is_some() {
                return false;
            }
            match &selector {
                CancelCallbackSelector::CallbackId(callback_id) => {
                    row.callback.callback_id == *callback_id
                }
                CancelCallbackSelector::DedupeKey {
                    source_key,
                    dedupe_key,
                } => {
                    row.callback.source_key == *source_key
                        && row.callback.dedupe_key.as_deref() == Some(dedupe_key.as_str())
                }
            }
        });
        match found {
            Some(row) => {
                row.status = "cancelled";
                Ok(Some(row.callback.clone()))
            }
            None => Ok(None),
        }
    }

    async fn list_due_callbacks(
        &self,
        now_unix_ms: u64,
        limit: usize,
    ) -> Result<Vec<StoredCallback>> {
        let mut due = self
            .rows
            .lock()
            .await
            .iter()
            .filter(|row| {
                row.status == "pending" && row.callback.scheduled_for_unix_ms <= now_unix_ms
            })
            .cloned()
            .collect::<Vec<_>>();
        // Never emitted first (`None` sorts first), then least recently emitted.
        due.sort_by(|left, right| {
            left.last_emitted_at_unix_ms
                .cmp(&right.last_emitted_at_unix_ms)
                .then_with(|| {
                    left.callback
                        .scheduled_for_unix_ms
                        .cmp(&right.callback.scheduled_for_unix_ms)
                })
                .then_with(|| left.callback.callback_id.cmp(&right.callback.callback_id))
        });
        due.truncate(limit);
        Ok(due.into_iter().map(|row| row.callback).collect())
    }

    async fn mark_callbacks_emitted(
        &self,
        callback_ids: &[String],
        emitted_at_unix_ms: u64,
    ) -> Result<Vec<String>> {
        let mut rows = self.rows.lock().await;
        let mut emitted_ids = Vec::new();
        for row in rows.iter_mut() {
            if row.status == "pending" && callback_ids.contains(&row.callback.callback_id) {
                if row.emitted_at_unix_ms.is_none() {
                    row.emitted_at_unix_ms = Some(emitted_at_unix_ms);
                }
                row.last_emitted_at_unix_ms = Some(emitted_at_unix_ms);
                emitted_ids.push(row.callback.callback_id.clone());
            }
        }
        Ok(emitted_ids)
    }

    async fn mark_callbacks_delivered(
        &self,
        callback_ids: &[String],
        _delivered_at_unix_ms: u64,
    ) -> Result<()> {
        self.set_status(callback_ids, "delivered").await;
        Ok(())
    }

    async fn mark_callbacks_undeliverable(
        &self,
        callback_ids: &[String],
        _undeliverable_at_unix_ms: u64,
    ) -> Result<()> {
        self.set_status(callback_ids, "undeliverable").await;
        Ok(())
    }
}
