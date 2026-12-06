// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Agent event lane: concurrent delivery of agent-emitted events (ADR-0001).
//!
//! `system/emit_event` persists an event in the ingress inbox and signals a wake-up.
//! This lane claims pending agent items and delivers each one in its own task, so a
//! subscriber's turn blocks neither other emitted events nor the serial producer poll
//! loop that serves external sources.
//!
//! Delivery is at-least-once. The lane marks an item delivered itself, right after
//! every matched subscriber accepted it. An item that was claimed but not delivered
//! stays claimed in the inbox: it is retried from memory on each sweep, up to
//! [`MAX_DELIVERY_ATTEMPTS`], and returned to pending when the runner next starts.

use std::{sync::Arc, time::Duration};

use baml_rt_a2a::{AgentRegistry, dispatch_port::RegistryDispatchPort};
use baml_rt_core::{
    EventSourceKind, HostPublishService, IngressStore, clock_events, ingress_store::IngressItem,
    now_unix_ms,
};
use baml_rt_observability::metrics;
use baml_tools_system::emit_event::{
    AgentEventEnvelope, agent_event_source_kind, agent_event_wakeup,
};
use tokio::sync::Semaphore;
use tracing::{debug, error, info, warn};

/// Events delivered at the same time; further claimed events wait for a slot.
const MAX_CONCURRENT_EVENTS: usize = 16;
const CLAIM_BATCH: usize = 100;
/// Deliveries attempted per boot before an event is left claimed for the next boot.
const MAX_DELIVERY_ATTEMPTS: u32 = 5;
/// Metric label for the lane, matching the tool that feeds it.
const LANE_METRIC_KEY: &str = "system/emit_event";

pub(crate) struct AgentEventLane {
    store: Arc<dyn IngressStore>,
    registry: Arc<dyn AgentRegistry>,
    publish: Arc<HostPublishService>,
    slots: Arc<Semaphore>,
    source_kinds: [EventSourceKind; 1],
    /// Claimed items whose delivery failed, with the attempts made so far;
    /// redelivered on the next sweep.
    retry: std::sync::Mutex<Vec<(IngressItem, u32)>>,
}

impl AgentEventLane {
    pub(crate) fn new(
        store: Arc<dyn IngressStore>,
        registry: Arc<dyn AgentRegistry>,
        publish: Arc<HostPublishService>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            registry,
            publish,
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT_EVENTS)),
            source_kinds: [agent_event_source_kind()],
            retry: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// Run until aborted. Wakes on every emission; `sweep_interval` only paces retries.
    pub(crate) async fn run(self: Arc<Self>, sweep_interval: Duration) {
        self.recover_claimed_items().await;
        // A fixed schedule: emissions waking the lane must not postpone the sweep.
        let mut sweep =
            tokio::time::interval_at(tokio::time::Instant::now() + sweep_interval, sweep_interval);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            self.drain_pending().await;
            tokio::select! {
                () = agent_event_wakeup().notified() => {}
                _ = sweep.tick() => {
                    self.redeliver_failed().await;
                }
            }
        }
    }

    /// Items claimed by a previous boot were in flight when it stopped: hand them back out.
    async fn recover_claimed_items(&self) {
        let now_ms = now_unix_ms(clock_events::AGENT_EVENT_LANE);
        match self.store.requeue_stale(&self.source_kinds, now_ms).await {
            Ok(0) => {}
            Ok(recovered) => info!(
                recovered,
                "agent event lane recovered events left in flight by a previous boot"
            ),
            Err(error) => warn!(%error, "agent event lane failed to recover in-flight events"),
        }
    }

    async fn drain_pending(self: &Arc<Self>) {
        loop {
            let pending = match self
                .store
                .list_pending(&self.source_kinds, CLAIM_BATCH)
                .await
            {
                Ok(pending) => pending,
                Err(error) => {
                    warn!(%error, "agent event lane failed to list pending events");
                    return;
                }
            };
            if pending.is_empty() {
                return;
            }
            let batch_len = pending.len();
            let ids = pending
                .iter()
                .map(|item| item.ingress_id.clone())
                .collect::<Vec<_>>();
            let now_ms = now_unix_ms(clock_events::AGENT_EVENT_LANE);
            let claimed = match self.store.mark_emitted(&ids, now_ms).await {
                Ok(claimed) => claimed,
                Err(error) => {
                    warn!(%error, "agent event lane failed to claim pending events");
                    return;
                }
            };
            for item in pending {
                if claimed.contains(&item.ingress_id) {
                    self.spawn_delivery(item, 1).await;
                }
            }
            if batch_len < CLAIM_BATCH {
                return;
            }
        }
    }

    async fn redeliver_failed(self: &Arc<Self>) {
        let failed = std::mem::take(&mut *self.retry_list());
        for (item, attempts) in failed {
            self.spawn_delivery(item, attempts + 1).await;
        }
    }

    /// Deliver one claimed event in its own task once a concurrency slot is free.
    async fn spawn_delivery(self: &Arc<Self>, item: IngressItem, attempt: u32) {
        let Ok(slot) = Arc::clone(&self.slots).acquire_owned().await else {
            return;
        };
        let lane = Arc::clone(self);
        tokio::spawn(async move {
            lane.deliver(item, attempt).await;
            drop(slot);
        });
    }

    async fn deliver(&self, item: IngressItem, attempt: u32) {
        let event = match AgentEventEnvelope::into_produced_event(&item) {
            Ok(event) => event,
            Err(error) => {
                warn!(
                    event_id = %item.ingress_id,
                    %error,
                    "agent event lane dropping malformed event"
                );
                self.mark_delivered(&item).await;
                return;
            }
        };
        let schema = event.schema_version.clone();
        let entries = self.registry.list_agents();
        let port = RegistryDispatchPort::new(self.registry.as_ref());
        match self.publish.publish(&entries, event, &port).await {
            Ok(outcome) if outcome.subscribers_matched == 0 => {
                warn!(
                    event_id = %item.ingress_id,
                    %schema,
                    source_key = %item.source_key,
                    "no subscribed agents matched emitted event; marking delivered"
                );
                metrics::record_event_dispatch_no_subscribers(LANE_METRIC_KEY);
                self.mark_delivered(&item).await;
            }
            Ok(outcome) if outcome.failures.is_empty() => {
                debug!(
                    event_id = %item.ingress_id,
                    %schema,
                    subscribers = outcome.subscribers_accepted,
                    "agent event delivered"
                );
                metrics::record_event_dispatch_subscriber_batch(
                    LANE_METRIC_KEY,
                    outcome.subscribers_matched,
                    "all_accepted",
                );
                self.mark_delivered(&item).await;
            }
            Ok(outcome) => {
                for (target, failure) in &outcome.failures {
                    warn!(
                        event_id = %item.ingress_id,
                        agent_package = %target.agent_package,
                        detail = %failure.detail(),
                        "subscriber dispatch failed or rejected; event will be retried"
                    );
                }
                metrics::record_event_dispatch_subscriber_batch(
                    LANE_METRIC_KEY,
                    outcome.subscribers_matched,
                    "partial_rejection",
                );
                self.retry_later(item, attempt);
            }
            Err(error) => {
                warn!(
                    event_id = %item.ingress_id,
                    %error,
                    "agent event delivery failed; event will be retried"
                );
                self.retry_later(item, attempt);
            }
        }
    }

    fn retry_later(&self, item: IngressItem, attempt: u32) {
        if attempt >= MAX_DELIVERY_ATTEMPTS {
            // Stays claimed in the inbox; the next boot hands it out again.
            error!(
                event_id = %item.ingress_id,
                attempts = attempt,
                "agent event undelivered after repeated attempts; giving up until restart"
            );
            return;
        }
        self.retry_list().push((item, attempt));
    }

    fn retry_list(&self) -> std::sync::MutexGuard<'_, Vec<(IngressItem, u32)>> {
        self.retry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn mark_delivered(&self, item: &IngressItem) {
        let now_ms = now_unix_ms(clock_events::AGENT_EVENT_LANE);
        if let Err(error) = self
            .store
            .mark_delivered(std::slice::from_ref(&item.ingress_id), now_ms)
            .await
        {
            // Stays claimed; the next boot hands it out again (at-least-once).
            warn!(
                event_id = %item.ingress_id,
                %error,
                "agent event lane failed to mark event delivered"
            );
        }
    }
}
