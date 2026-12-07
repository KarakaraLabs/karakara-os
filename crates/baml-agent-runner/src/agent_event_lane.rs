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
//! An event fans out to every matched subscriber except its emitter, all at once.
//! Across events the lane runs one dispatch at a time per Context and subscriber agent,
//! in emit order, so a subscriber sees the events of one Context in the order they were
//! emitted. Events of different Contexts run in the same agent at once: every invocation
//! of an agent carries its own Context and Task, so their tool calls cannot be mixed up.
//!
//! Delivery is at-least-once per subscriber. Each acceptance is written to the inbox as
//! a delivery record, and the item is marked delivered once every matched subscriber
//! has one. An item still owed to a subscriber stays claimed: it is retried from memory
//! on every sweep, to the subscribers without a record only, and returned to pending
//! when the runner next starts. Nothing bounds the retries.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use baml_rt_a2a::{AgentRegistry, dispatch_port::RegistryDispatchPort};
use baml_rt_core::{
    AgentDispatchAck, AgentDispatchPort, AgentDispatchRequest, AgentPackageName, AgentRouteKey,
    BamlRtError, ContextId, EventSourceKind, HostPublishService, IngressStore, ProducedEvent,
    PublishAttempt, Result, clock_events,
    ingress_store::{IngressId, IngressItem},
    matching_subscriber_routes_excluding_emitter, now_unix_ms,
};
use baml_rt_observability::metrics;
use baml_tools_system::emit_event::{
    AgentEventEnvelope, agent_event_source_kind, agent_event_wakeup,
};
use tokio::sync::{Semaphore, oneshot};
use tracing::{debug, info, warn};

/// Subscriber dispatches in flight at the same time; further dispatches wait for a slot.
const MAX_CONCURRENT_DISPATCHES: usize = 16;
const CLAIM_BATCH: usize = 100;
/// Metric label for the lane, matching the tool that feeds it.
const LANE_METRIC_KEY: &str = "system/emit_event";

pub(crate) struct AgentEventLane {
    store: Arc<dyn IngressStore>,
    registry: Arc<dyn AgentRegistry>,
    publish: Arc<HostPublishService>,
    slots: Arc<Semaphore>,
    queues: Arc<AgentDispatchQueues>,
    source_kinds: [EventSourceKind; 1],
    /// Claimed items still owed to a subscriber; planned again on the next sweep.
    retry: Mutex<Vec<IngressItem>>,
    /// Items published at least once by this boot, whose arrival is already recorded.
    published: Mutex<HashSet<IngressId>>,
}

/// One event's fan-out: the subscribers still owed it and its place in each one's queue.
struct Delivery {
    event: ProducedEvent,
    targets: Vec<AgentRouteKey>,
    queued: HashMap<AgentPackageName, QueuedDispatch>,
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
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT_DISPATCHES)),
            queues: Arc::new(AgentDispatchQueues::default()),
            source_kinds: [agent_event_source_kind()],
            retry: Mutex::new(Vec::new()),
            published: Mutex::new(HashSet::new()),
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
            // Pending items come in emit order, which is the order agents queue them in.
            for item in pending {
                if claimed.contains(&item.ingress_id) {
                    self.start_delivery(item).await;
                }
            }
            if batch_len < CLAIM_BATCH {
                return;
            }
        }
    }

    async fn redeliver_failed(self: &Arc<Self>) {
        let failed = std::mem::take(&mut *self.retry_list());
        for item in failed {
            self.start_delivery(item).await;
        }
    }

    /// Plan one claimed event and deliver it in its own task.
    ///
    /// Only the run loop calls this, one event at a time, so every agent queues the
    /// events of a Context in the order they are started.
    async fn start_delivery(self: &Arc<Self>, item: IngressItem) {
        let Some(delivery) = self.plan(&item).await else {
            return;
        };
        let lane = Arc::clone(self);
        tokio::spawn(async move { lane.deliver(item, delivery).await });
    }

    /// Work out which subscribers the event is still owed to and queue it behind earlier
    /// events of the same Context for the same agents. `None` when nothing is left to dispatch right now.
    async fn plan(&self, item: &IngressItem) -> Option<Delivery> {
        let planned = AgentEventEnvelope::from_ingress_item(item).and_then(|envelope| {
            let emitter = envelope.emitter_agent_package.clone();
            let context_id = envelope.context_id.clone();
            Ok((envelope.produced_event(item)?, emitter, context_id))
        });
        let (event, emitter, context_id) = match planned {
            Ok(planned) => planned,
            Err(error) => {
                warn!(
                    event_id = %item.ingress_id,
                    %error,
                    "agent event lane dropping malformed event"
                );
                self.mark_delivered(item).await;
                return None;
            }
        };

        let matched = matching_subscriber_routes_excluding_emitter(
            &self.registry.list_agents(),
            &event.as_published_event(),
            &emitter,
        );
        if matched.is_empty() {
            warn!(
                event_id = %item.ingress_id,
                schema = %event.schema_version,
                source_key = %item.source_key,
                "no subscribed agents matched emitted event; marking delivered"
            );
            metrics::record_event_dispatch_no_subscribers(LANE_METRIC_KEY);
            self.mark_delivered(item).await;
            return None;
        }

        let delivered = match self.store.delivered_subscribers(&item.ingress_id).await {
            Ok(delivered) => delivered,
            Err(error) => {
                warn!(
                    event_id = %item.ingress_id,
                    %error,
                    "agent event lane failed to read delivery records; event will be retried"
                );
                self.retry_later(item.clone());
                return None;
            }
        };
        let targets = matched
            .into_iter()
            .filter(|route| !delivered.contains(&route.agent_package))
            .collect::<Vec<_>>();
        if targets.is_empty() {
            // Every subscriber accepted before the item itself could be marked.
            self.mark_delivered(item).await;
            return None;
        }

        let queued = targets
            .iter()
            .map(|route| {
                (
                    route.agent_package.clone(),
                    self.queues
                        .reserve((context_id.clone(), route.agent_package.clone())),
                )
            })
            .collect();
        Some(Delivery {
            event,
            targets,
            queued,
        })
    }

    async fn deliver(&self, item: IngressItem, delivery: Delivery) {
        let Delivery {
            event,
            targets,
            queued,
        } = delivery;
        let port = LaneDispatchPort {
            inner: RegistryDispatchPort::new(self.registry.as_ref()),
            store: self.store.as_ref(),
            slots: self.slots.as_ref(),
            ingress_id: &item.ingress_id,
            queued: Mutex::new(queued),
            recorded: Mutex::new(HashSet::new()),
        };
        let attempt = if self.first_publish(&item.ingress_id) {
            PublishAttempt::First
        } else {
            PublishAttempt::Retry
        };
        let outcome = match self
            .publish
            .publish_to_targets(&targets, event, &port, attempt)
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                warn!(
                    event_id = %item.ingress_id,
                    %error,
                    "agent event delivery failed; event will be retried"
                );
                self.retry_later(item);
                return;
            }
        };
        for (target, failure) in &outcome.failures {
            warn!(
                event_id = %item.ingress_id,
                agent_package = %target.agent_package,
                detail = %failure.detail(),
                "subscriber dispatch failed or rejected; event will be retried to it"
            );
        }
        // The delivery record, not the ack, is what a retry goes by.
        let recorded = port
            .recorded
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        let all_recorded = targets
            .iter()
            .all(|target| recorded.contains(&target.agent_package));
        metrics::record_event_dispatch_subscriber_batch(
            LANE_METRIC_KEY,
            outcome.subscribers_matched,
            if all_recorded {
                "all_accepted"
            } else {
                "partial_rejection"
            },
        );
        if all_recorded {
            debug!(
                event_id = %item.ingress_id,
                subscribers = outcome.subscribers_accepted,
                "agent event delivered"
            );
            self.mark_delivered(&item).await;
        } else {
            self.retry_later(item);
        }
    }

    /// True the first time this boot publishes the item.
    fn first_publish(&self, ingress_id: &IngressId) -> bool {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(ingress_id.clone())
    }

    fn forget(&self, ingress_id: &IngressId) {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(ingress_id);
    }

    fn retry_later(&self, item: IngressItem) {
        self.retry_list().push(item);
    }

    fn retry_list(&self) -> MutexGuard<'_, Vec<IngressItem>> {
        self.retry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn mark_delivered(&self, item: &IngressItem) {
        self.forget(&item.ingress_id);
        let now_ms = now_unix_ms(clock_events::AGENT_EVENT_LANE);
        if let Err(error) = self
            .store
            .mark_delivered(std::slice::from_ref(&item.ingress_id), now_ms)
            .await
        {
            // Stays claimed; the next boot hands it out again and finds every
            // subscriber's delivery record.
            warn!(
                event_id = %item.ingress_id,
                %error,
                "agent event lane failed to mark event delivered"
            );
        }
    }
}

/// Dispatch port for one event's fan-out: waits for the subscriber's queue and a free slot,
/// dispatches, and writes the subscriber's delivery record on acceptance.
struct LaneDispatchPort<'a> {
    inner: RegistryDispatchPort<'a>,
    store: &'a dyn IngressStore,
    slots: &'a Semaphore,
    ingress_id: &'a IngressId,
    queued: Mutex<HashMap<AgentPackageName, QueuedDispatch>>,
    /// Subscribers whose delivery record was written during this fan-out.
    recorded: Mutex<HashSet<AgentPackageName>>,
}

#[async_trait]
impl AgentDispatchPort for LaneDispatchPort<'_> {
    async fn dispatch(
        &self,
        target: &AgentRouteKey,
        request: AgentDispatchRequest,
    ) -> Result<AgentDispatchAck> {
        let queued = self
            .queued
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&target.agent_package);
        // Held until this dispatch is over, whatever its outcome: a failure frees the
        // queue for later events instead of holding them back until the retry.
        let _running = match queued {
            Some(queued) => queued.wait().await,
            None => None,
        };
        let _slot = self.slots.acquire().await.map_err(|_| {
            BamlRtError::InvalidArgument("agent event lane is shutting down".into())
        })?;
        let ack = self.inner.dispatch(target, request).await?;
        if ack.accepted {
            let now_ms = now_unix_ms(clock_events::AGENT_EVENT_LANE);
            match self
                .store
                .record_subscriber_delivery(self.ingress_id, &target.agent_package, now_ms)
                .await
            {
                Ok(()) => {
                    self.recorded
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(target.agent_package.clone());
                }
                // Unrecorded, so the subscriber is dispatched again (at-least-once).
                Err(error) => warn!(
                    event_id = %self.ingress_id,
                    agent_package = %target.agent_package,
                    %error,
                    "agent event lane failed to write delivery record"
                ),
            }
        }
        Ok(ack)
    }
}

/// Wait for the dispatch ahead in the queue to end. Nothing is ever sent on the
/// channel: its sender being dropped is the signal, so the receive error is the
/// expected result.
async fn wait_until_over(previous: &mut oneshot::Receiver<()>) {
    match previous.await {
        Ok(()) | Err(_) => {}
    }
}

/// The queue an event waits in: one per Context and subscriber agent.
type QueueKey = (ContextId, AgentPackageName);

/// One queue per Context and subscriber agent: at most one dispatch in flight per queue,
/// the rest waiting in the order they were reserved.
#[derive(Default)]
struct AgentDispatchQueues {
    /// Last reservation of each queue with a dispatch running or waiting.
    tails: Mutex<HashMap<QueueKey, (u64, oneshot::Receiver<()>)>>,
    next_id: AtomicU64,
}

impl AgentDispatchQueues {
    /// Take the next place in the queue.
    fn reserve(self: &Arc<Self>, queue: QueueKey) -> QueuedDispatch {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (finished, next_may_run) = oneshot::channel();
        let previous = self
            .tails()
            .insert(queue.clone(), (id, next_may_run))
            .map(|(_, previous)| previous);
        QueuedDispatch {
            previous,
            held: Some(RunningDispatch {
                queues: Arc::clone(self),
                queue,
                id,
                _finished: finished,
            }),
        }
    }

    fn tails(&self) -> MutexGuard<'_, HashMap<QueueKey, (u64, oneshot::Receiver<()>)>> {
        self.tails.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A place in a queue. Giving it up, waited for or not, lets the next one run,
/// but never before the dispatches ahead of it are over.
struct QueuedDispatch {
    previous: Option<oneshot::Receiver<()>>,
    held: Option<RunningDispatch>,
}

impl QueuedDispatch {
    /// Wait until every earlier reservation of the queue is over.
    async fn wait(mut self) -> Option<RunningDispatch> {
        // `previous` stays in place while awaited: if this future is dropped half-way,
        // `Drop` still sees it and keeps the place until the earlier dispatches finish.
        if let Some(previous) = self.previous.as_mut() {
            wait_until_over(previous).await;
        }
        self.previous = None;
        self.held.take()
    }
}

impl Drop for QueuedDispatch {
    fn drop(&mut self) {
        // Abandoned before it could run: keep the place until the dispatches ahead finish,
        // so the next reservation cannot overtake a dispatch that is still running.
        let (Some(previous), Some(held)) = (self.previous.take(), self.held.take()) else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let mut previous = previous;
                wait_until_over(&mut previous).await;
                drop(held);
            });
        }
    }
}

/// The queue's running dispatch; dropping it hands the queue to the next reservation.
struct RunningDispatch {
    queues: Arc<AgentDispatchQueues>,
    queue: QueueKey,
    id: u64,
    _finished: oneshot::Sender<()>,
}

impl Drop for RunningDispatch {
    fn drop(&mut self) {
        let mut tails = self.queues.tails();
        if tails.get(&self.queue).is_some_and(|(id, _)| *id == self.id) {
            tails.remove(&self.queue);
        }
    }
}
