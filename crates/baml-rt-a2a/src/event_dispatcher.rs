// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! In-process event dispatch pipeline.
//!
//! [`EventDispatcher`] polls registered [`EventProducer`]s, matches their events
//! against agent subscriptions, and delivers via [`AgentRegistry::handle_dispatch`].
//! Checkpoint cursors advance only after a poll cycle reaches the configured
//! success boundary:
//! - subscriber delivery failures remain sticky and keep the checkpoint pinned
//! - events with no matching subscribers are logged and treated as handled so
//!   the host does not stall an entire source on permanently unconsumed data
//! - events the producer settles on its own rows ([`EventProducer::settle_event`])
//!   never pin the checkpoint: a failed one is retried alone, not with its batch

use std::{sync::Arc, time::Instant};

use baml_rt_core::{
    BamlRtError, EventDeliveryOutcome, ProducedEvent, PublishAttempt, Result,
    matching_subscriber_routes,
};
use baml_rt_observability::metrics;
use baml_rt_tools::{EventProducer, EventSettlement, ProducerCheckpoint, ProducerRegistry};
use tracing::{debug, warn};

use crate::{AgentRegistry, RegistryDispatchPort};

/// In-process event dispatcher: polls producers, matches subscribers, delivers
/// via [`AgentRegistry`].
pub struct EventDispatcher {
    registry: Arc<dyn AgentRegistry>,
    producers: ProducerRegistry,
    publish_service: Arc<baml_rt_core::HostPublishService>,
}

impl EventDispatcher {
    pub fn new(
        registry: Arc<dyn AgentRegistry>,
        publish_service: Arc<baml_rt_core::HostPublishService>,
    ) -> Self {
        Self {
            registry,
            producers: ProducerRegistry::new(),
            publish_service,
        }
    }

    /// Register an event producer. Fails if source_kinds is empty or key is duplicate.
    pub fn register_producer(&mut self, producer: Arc<dyn EventProducer>) -> Result<()> {
        self.producers.register(producer)
    }

    /// Register an event producer with a preloaded checkpoint.
    pub fn register_producer_with_checkpoint(
        &mut self,
        producer: Arc<dyn EventProducer>,
        checkpoint: ProducerCheckpoint,
    ) -> Result<()> {
        self.producers
            .register_with_checkpoint(producer, checkpoint)
    }

    /// Current checkpoint for a registered producer.
    pub fn checkpoint(&self, producer_key: &str) -> ProducerCheckpoint {
        self.producers.checkpoint(producer_key)
    }

    pub async fn expire_pending_gates(&self) -> Result<usize> {
        self.publish_service.expire_pending_gates().await
    }

    /// Deliver a single [`ProducedEvent`] to all matched subscribers.
    ///
    /// Returns a zero-match outcome when no subscribers match.
    pub async fn deliver_event(&self, event: ProducedEvent) -> Result<EventDeliveryOutcome> {
        self.deliver_event_with_producer_key(event, None).await
    }

    /// Same as [`Self::deliver_event`], optionally attributing OTLP metrics to a bounded `producer_key`.
    pub async fn deliver_event_with_producer_key(
        &self,
        event: ProducedEvent,
        producer_key: Option<&str>,
    ) -> Result<EventDeliveryOutcome> {
        self.deliver(event, None, producer_key).await
    }

    /// Deliver one event to its subscribers, narrowed by `producer` when the event came
    /// from one.
    async fn deliver(
        &self,
        mut event: ProducedEvent,
        producer: Option<&dyn EventProducer>,
        producer_key: Option<&str>,
    ) -> Result<EventDeliveryOutcome> {
        if event.producer_key.is_none() {
            event.producer_key = producer_key.map(ToOwned::to_owned);
        }
        let published = event.as_published_event();
        let entries = self.registry.list_agents();
        let matched = matching_subscriber_routes(&entries, &published);
        let targets = match producer {
            Some(producer) => producer.select_targets(&event, matched),
            None => matched,
        };
        let port = RegistryDispatchPort::new(self.registry.as_ref());
        let outcome = self
            .publish_service
            .publish_to_targets(&targets, event, &port, PublishAttempt::First)
            .await?;
        if outcome.subscribers_matched == 0 {
            warn!(
                schema = %published.schema_version,
                source_kind = %published.source_kind,
                source_key = %published.source_key,
                "no subscribed agents matched produced event"
            );
            metrics::record_event_dispatch_no_subscribers(producer_key.unwrap_or("unknown"));
            return Ok(outcome);
        }
        for (target, failure) in &outcome.failures {
            warn!(
                agent_package = %target.agent_package,
                detail = %failure.detail(),
                "subscriber dispatch failed or rejected"
            );
        }

        if let Some(pk) = producer_key {
            let outcome_label = if outcome.all_accepted() {
                "all_accepted"
            } else {
                "partial_rejection"
            };
            metrics::record_event_dispatch_subscriber_batch(
                pk,
                outcome.subscribers_matched,
                outcome_label,
            );
        }

        Ok(outcome)
    }

    /// Deliver one polled event and let its producer settle it.
    ///
    /// A settlement error leaves the producer's row unsettled, so the event is emitted again
    /// (at-least-once). It stays the producer's to settle: it never pins the checkpoint of a
    /// producer that settles its own rows.
    async fn deliver_polled(
        &self,
        producer: &dyn EventProducer,
        event: ProducedEvent,
        key: &str,
    ) -> Result<(EventDeliveryOutcome, EventSettlement)> {
        let settled_event = event.clone();
        let outcome = self.deliver(event, Some(producer), Some(key)).await?;
        let settlement = match producer.settle_event(&settled_event, &outcome).await {
            Ok(settlement) => settlement,
            Err(err) => {
                warn!(
                    producer_key = %key,
                    error = %err,
                    "producer failed to settle delivered event; it will be emitted again"
                );
                EventSettlement::ByProducer
            }
        };
        Ok((outcome, settlement))
    }

    /// Poll all registered producers and deliver their events.
    ///
    /// Returns one `(producer_key, Result<EventDeliveryOutcome>)` per producer.
    ///
    /// - `Err` means the poll failed or delivery hit a hard failure.
    /// - `Ok(outcome)` with non-empty `outcome.failures` means some subscribers
    ///   rejected or errored (partial failure). The checkpoint is **not** advanced
    ///   in this case, unless every failed event was settled by its producer.
    pub async fn poll_and_deliver(
        &mut self,
    ) -> Vec<(
        String,
        std::result::Result<EventDeliveryOutcome, BamlRtError>,
    )> {
        let cycle_start = Instant::now();
        let mut results = Vec::new();
        // Snapshot producer list so we can mutate checkpoints after.
        let producers: Vec<Arc<dyn EventProducer>> = self.producers.producers().to_vec();

        for producer in &producers {
            let key = producer.producer_key().to_string();
            let checkpoint = self.producers.checkpoint(&key);
            let producer_start = Instant::now();

            let poll_result = match producer.poll(&checkpoint).await {
                Ok(poll) => poll,
                Err(err) => {
                    warn!(producer_key = %key, error = %err, "producer poll failed");
                    metrics::record_event_poll_producer(
                        &key,
                        "poll_error",
                        producer_start.elapsed(),
                        0,
                    );
                    results.push((key, Err(err)));
                    continue;
                }
            };

            if poll_result.events.is_empty() {
                self.producers
                    .advance_checkpoint(&key, poll_result.checkpoint.clone());
                debug!(producer_key = %key, "producer poll returned no events");
                metrics::record_event_poll_producer(&key, "empty", producer_start.elapsed(), 0);
                results.push((
                    key,
                    Ok(EventDeliveryOutcome {
                        subscribers_matched: 0,
                        subscribers_accepted: 0,
                        acceptances: Vec::new(),
                        failures: Vec::new(),
                    }),
                ));
                continue;
            }

            let batch_len = poll_result.events.len() as u64;
            let baml_rt_tools::ProducerPoll {
                events,
                checkpoint: poll_checkpoint,
            } = poll_result;

            let mut aggregate = EventDeliveryOutcome {
                subscribers_matched: 0,
                subscribers_accepted: 0,
                acceptances: Vec::new(),
                failures: Vec::new(),
            };
            let mut short_circuit: Option<(BamlRtError, &'static str)> = None;
            let mut checkpoint_pinned = false;

            let declared_kinds = producer.source_kinds();
            for event in events {
                if !declared_kinds.contains(&event.source_kind) {
                    let err = BamlRtError::InvalidArgument(format!(
                        "producer {key} declared source_kinds {declared:?} but emitted \
                         event with source_kind={actual}",
                        declared = declared_kinds
                            .iter()
                            .map(|k| k.as_str())
                            .collect::<Vec<_>>(),
                        actual = event.source_kind,
                    ));
                    warn!(
                        producer_key = %key,
                        error = %err,
                        "source kind mismatch"
                    );
                    short_circuit = Some((err, "validation_error"));
                    break;
                }
                match self.deliver_polled(producer.as_ref(), event, &key).await {
                    Ok((outcome, settlement)) => {
                        // Only an event left to the checkpoint holds it back on failure.
                        checkpoint_pinned |= settlement == EventSettlement::ByCheckpoint
                            && !outcome.failures.is_empty();
                        aggregate.subscribers_matched += outcome.subscribers_matched;
                        aggregate.subscribers_accepted += outcome.subscribers_accepted;
                        aggregate.acceptances.extend(outcome.acceptances);
                        aggregate.failures.extend(outcome.failures);
                    }
                    Err(err) => {
                        warn!(
                            producer_key = %key,
                            error = %err,
                            "event delivery failed"
                        );
                        short_circuit = Some((err, "delivery_error"));
                        break;
                    }
                }
            }

            if let Some((err, kind)) = short_circuit {
                metrics::record_event_poll_producer(&key, kind, producer_start.elapsed(), 0);
                results.push((key, Err(err)));
            } else {
                // Advance unless an event left to the checkpoint failed delivery.
                if !checkpoint_pinned {
                    self.producers.advance_checkpoint(&key, poll_checkpoint);
                }
                let outcome_label = if aggregate.failures.is_empty() {
                    "success"
                } else {
                    "partial_rejection"
                };
                metrics::record_event_poll_producer(
                    &key,
                    outcome_label,
                    producer_start.elapsed(),
                    batch_len,
                );
                results.push((key, Ok(aggregate)));
            }
        }

        metrics::record_event_poll_cycle(cycle_start.elapsed());
        results
    }
}
