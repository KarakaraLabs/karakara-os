// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Shared host pub/sub: subscription matching and fan-out dispatch to agents.
//!
//! [`matching_subscriber_routes`] and [`deliver_to_subscribers`] are the single
//! delivery primitive used by in-process event dispatch and HTTP publish ingress.
//! Matched subscribers are dispatched concurrently: one subscriber's turn never waits
//! behind another's.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::future::join_all;
use tracing::warn;

use crate::{
    AgentDiscoveryEntry, AgentDispatchAck, AgentDispatchRequest, AgentPackageName, AgentRouteKey,
    DispatchTarget, EventDeliveryOutcome, HostIngressRecorder, ProducedEvent, Result,
    SubscriberAcceptance, SubscriberDeliveryFailure,
    deployed_agent_lookup::DeployedAgentLookup,
    ensure_dispatch_task_scope,
    event_subscription::{PublishedEvent, subscriptions_match_published_event},
};

/// Index of deployable agents for subscription matching.
pub struct SubscriberIndex<'a> {
    entries: &'a [AgentDiscoveryEntry],
}

impl<'a> SubscriberIndex<'a> {
    pub fn new(entries: &'a [AgentDiscoveryEntry]) -> Self {
        Self { entries }
    }

    /// Route keys for agents whose subscriptions match the published event descriptor.
    pub fn matching_routes(&self, event: &PublishedEvent) -> Vec<AgentRouteKey> {
        matching_subscriber_routes(self.entries, event)
    }
}

/// Find agents whose subscriptions match a published event (subscription fields only).
pub fn matching_subscriber_routes(
    entries: &[AgentDiscoveryEntry],
    event: &PublishedEvent,
) -> Vec<AgentRouteKey> {
    entries
        .iter()
        .filter(|entry| subscriptions_match_published_event(&entry.agent_card.subscriptions, event))
        .filter_map(|entry| {
            let package = AgentPackageName::parse(&entry.agent_package);
            match package {
                Some(p) => Some(AgentRouteKey::new(p)),
                None => {
                    warn!(
                        agent_package = %entry.agent_package,
                        "matched subscriber has invalid route key and will be skipped"
                    );
                    None
                }
            }
        })
        .collect()
}

/// Subscribers of an agent-emitted event: every subscription match except the emitter.
///
/// An agent never receives its own emission, so a broad subscription (for example
/// `source_kinds: ["agent"]`) cannot loop back; deliberate self-continuation is
/// `system/callback`.
pub fn matching_subscriber_routes_excluding_emitter(
    entries: &[AgentDiscoveryEntry],
    event: &PublishedEvent,
    emitter: &AgentPackageName,
) -> Vec<AgentRouteKey> {
    let mut routes = matching_subscriber_routes(entries, event);
    routes.retain(|route| &route.agent_package != emitter);
    routes
}

/// Whether a publish is the event's first trip through the spine or a redelivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishAttempt {
    First,
    Retry,
}

/// Port for delivering a dispatch request to one agent route.
#[async_trait]
pub trait AgentDispatchPort: Send + Sync {
    async fn dispatch(
        &self,
        target: &AgentRouteKey,
        request: AgentDispatchRequest,
    ) -> Result<AgentDispatchAck>;
}

/// Publish through the host pub/sub spine: build a subscriber index from discovery
/// entries, match subscriptions, and dispatch to agents.
pub async fn publish_to_subscribers(
    entries: &[AgentDiscoveryEntry],
    event: ProducedEvent,
    port: &dyn AgentDispatchPort,
) -> Result<EventDeliveryOutcome> {
    DiscoveryPublishClient { entries, port }
        .publish(event)
        .await
}

/// Shared publish semantics for HTTP `/events/publish` and in-process dispatch.
#[async_trait]
pub trait HostPublishClient: Send + Sync {
    async fn publish(&self, event: ProducedEvent) -> Result<EventDeliveryOutcome>;
}

/// Canonical host publish spine: arrival lineage recording (a source poll, or an
/// agent's emission), subscriber fan-out, and transport-failure provenance. Single entry for HTTP publish and
/// in-process event dispatcher delivery.
pub struct HostPublishService {
    recorder: Option<Arc<dyn HostIngressRecorder>>,
    deployed_agent_lookup: Option<Arc<dyn DeployedAgentLookup>>,
}

impl HostPublishService {
    pub fn new(
        recorder: Option<Arc<dyn HostIngressRecorder>>,
        deployed_agent_lookup: Option<Arc<dyn DeployedAgentLookup>>,
    ) -> Self {
        Self {
            recorder,
            deployed_agent_lookup,
        }
    }

    pub async fn expire_pending_gates(&self) -> Result<usize> {
        match self.recorder.as_ref() {
            Some(recorder) => recorder.expire_pending_gates().await,
            None => Ok(0),
        }
    }

    /// Publish without provenance recording (tests and minimal dispatchers).
    pub fn without_provenance() -> Arc<Self> {
        Arc::new(Self::new(None, None))
    }

    /// Record poll lineage, fan out to subscribers, and record transport failures.
    pub async fn publish(
        &self,
        entries: &[AgentDiscoveryEntry],
        event: ProducedEvent,
        port: &dyn AgentDispatchPort,
    ) -> Result<EventDeliveryOutcome> {
        let targets = matching_subscriber_routes(entries, &event.as_published_event());
        self.publish_to_targets(&targets, event, port, PublishAttempt::First)
            .await
    }

    /// [`Self::publish`] for a caller that already chose the targets, such as a retry
    /// that reaches only the subscribers still owed the event.
    pub async fn publish_to_targets(
        &self,
        targets: &[AgentRouteKey],
        event: ProducedEvent,
        port: &dyn AgentDispatchPort,
        attempt: PublishAttempt,
    ) -> Result<EventDeliveryOutcome> {
        // The event entered the spine once: a retry must not record its arrival again.
        if attempt == PublishAttempt::First
            && let Some(recorder) = self.recorder.as_ref()
        {
            // An agent's emission is recorded as the emitter's, never as a host poll.
            if event.is_agent_emitted() {
                recorder.record_agent_event_emitted(&event).await?;
            } else {
                recorder.record_source_poll(&event).await?;
            }
        }
        let dispatch_request = event.clone().into_dispatch_request();
        let outcome = deliver_to_targets(targets, event, port).await;
        if let Some(recorder) = self.recorder.as_ref() {
            for (route, failure) in &outcome.failures {
                // Agent rejections are recorded by the runner dispatch boundary; publish
                // only records transport failures where dispatch never returned an ack.
                let SubscriberDeliveryFailure::Dispatch { detail } = failure else {
                    continue;
                };
                let agent_id = self
                    .deployed_agent_lookup
                    .as_ref()
                    .and_then(|lookup| lookup.agent_id_for_route(route));
                let target = DispatchTarget::with_optional_agent(route.clone(), agent_id);
                if let Err(err) = recorder
                    .record_dispatch_rejected(&dispatch_request, target, detail, true)
                    .await
                {
                    warn!(
                        error = %err,
                        agent = %route.agent_package,
                        "host dispatch rejected provenance write failed"
                    );
                }
            }
        }
        Ok(outcome)
    }
}

/// [`HostPublishClient`] backed by a discovery snapshot and [`AgentDispatchPort`].
pub struct DiscoveryPublishClient<'a> {
    pub entries: &'a [AgentDiscoveryEntry],
    pub port: &'a dyn AgentDispatchPort,
}

#[async_trait]
impl HostPublishClient for DiscoveryPublishClient<'_> {
    async fn publish(&self, event: ProducedEvent) -> Result<EventDeliveryOutcome> {
        let index = SubscriberIndex::new(self.entries);
        deliver_to_subscribers(&index, event, self.port).await
    }
}

/// Deliver one produced event to all subscription-matched subscribers.
pub async fn deliver_to_subscribers(
    index: &SubscriberIndex<'_>,
    event: ProducedEvent,
    port: &dyn AgentDispatchPort,
) -> Result<EventDeliveryOutcome> {
    let targets = index.matching_routes(&event.as_published_event());
    Ok(deliver_to_targets(&targets, event, port).await)
}

/// Dispatch one produced event to every target at once and aggregate the outcomes.
///
/// Each target gets its own deterministic task scope. A target that fails or rejects
/// is reported in the outcome and never holds back or cancels its siblings.
pub async fn deliver_to_targets(
    targets: &[AgentRouteKey],
    event: ProducedEvent,
    port: &dyn AgentDispatchPort,
) -> EventDeliveryOutcome {
    let mut outcome = EventDeliveryOutcome {
        subscribers_matched: targets.len(),
        subscribers_accepted: 0,
        acceptances: Vec::new(),
        failures: Vec::new(),
    };
    if targets.is_empty() {
        return outcome;
    }

    let request = event.into_dispatch_request();
    let dispatches = targets.iter().map(|target| {
        let mut request = request.clone();
        ensure_dispatch_task_scope(&mut request, target);
        port.dispatch(target, request)
    });
    // Outcomes are aggregated in target order, whatever order the dispatches finish in.
    for (target, dispatched) in targets.iter().zip(join_all(dispatches).await) {
        match dispatched {
            Ok(ack) if ack.accepted => {
                outcome.subscribers_accepted += 1;
                outcome.acceptances.push(SubscriberAcceptance {
                    agent_package: target.agent_package.to_string(),
                    detail: ack.detail.unwrap_or_else(|| "accepted".to_string()),
                });
            }
            Ok(ack) => {
                let detail = ack.detail.unwrap_or_else(|| "rejected".into());
                outcome.failures.push((
                    target.clone(),
                    SubscriberDeliveryFailure::Rejected { detail },
                ));
            }
            Err(err) => outcome.failures.push((
                target.clone(),
                SubscriberDeliveryFailure::from_dispatch_error(err),
            )),
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::{ProducedEvent, matching_subscriber_routes};
    use crate::{
        AgentCard, AgentDiscoveryEntry, EventSchemaVersion, EventSubscription,
        event_subscription::{EventSourceKey, EventSourceKind, PublishedEvent},
    };

    fn entry(package: &str, subs: Vec<EventSubscription>) -> AgentDiscoveryEntry {
        AgentDiscoveryEntry {
            agent_package: package.into(),
            name: package.into(),
            version: "1".into(),
            agent_card: AgentCard {
                name: package.into(),
                version: "1".into(),
                content_hash: None,
                repository_version: None,
                agent_package: package.into(),
                tools: vec![],
                baml_functions: vec![],
                description: None,
                capabilities: vec![],
                tags: vec![],
                subscriptions: subs,
                emits: vec![],
            },
        }
    }

    #[test]
    fn matching_uses_subscriptions_only() {
        let event = PublishedEvent {
            schema_version: EventSchemaVersion::parse("host.source-records.v1").unwrap(),
            source_kind: EventSourceKind::parse("clickup").unwrap(),
            source_key: EventSourceKey::parse("clickup:list-1").unwrap(),
        };
        let subscribed = entry(
            "coordinator-agent",
            vec![EventSubscription {
                schema_versions: vec![EventSchemaVersion::parse("host.source-records.v1").unwrap()],
                source_kinds: vec![EventSourceKind::parse("clickup").unwrap()],
                ..Default::default()
            }],
        );
        let wrong_schema = entry(
            "other-agent",
            vec![EventSubscription {
                schema_versions: vec![EventSchemaVersion::parse("other.v1").unwrap()],
                source_kinds: vec![EventSourceKind::parse("clickup").unwrap()],
                ..Default::default()
            }],
        );
        let routes = matching_subscriber_routes(&[subscribed, wrong_schema], &event);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].agent_package.as_str(), "coordinator-agent");
    }

    enum MockDispatchResponse {
        Accept,
        Reject(&'static str),
        Fail(&'static str),
    }

    struct MockDispatchPort {
        responses: std::collections::HashMap<String, MockDispatchResponse>,
    }

    #[async_trait::async_trait]
    impl super::AgentDispatchPort for MockDispatchPort {
        async fn dispatch(
            &self,
            target: &crate::AgentRouteKey,
            _request: crate::AgentDispatchRequest,
        ) -> crate::Result<crate::AgentDispatchAck> {
            let key = target.agent_package.as_str();
            match self.responses.get(key) {
                Some(MockDispatchResponse::Accept) => Ok(crate::AgentDispatchAck {
                    accepted: true,
                    detail: None,
                    context_id: None,
                    task_id: None,
                    message_id: None,
                }),
                Some(MockDispatchResponse::Reject(detail)) => Ok(crate::AgentDispatchAck {
                    accepted: false,
                    detail: Some((*detail).to_string()),
                    context_id: None,
                    task_id: None,
                    message_id: None,
                }),
                Some(MockDispatchResponse::Fail(message)) => {
                    Err(crate::BamlRtError::InvalidArgument((*message).to_string()))
                }
                None => Err(crate::BamlRtError::InvalidArgument(format!(
                    "no mock response for {key}"
                ))),
            }
        }
    }

    fn produced_event() -> ProducedEvent {
        ProducedEvent::host_source_records(
            EventSourceKind::parse("clickup").unwrap(),
            EventSourceKey::parse("clickup:list-1").unwrap(),
            serde_json::json!({ "records": [] }),
            None,
            None,
        )
        .expect("test produced event")
    }

    fn subscriber_entry(package: &str) -> AgentDiscoveryEntry {
        entry(
            package,
            vec![EventSubscription {
                schema_versions: vec![EventSchemaVersion::parse("host.source-records.v1").unwrap()],
                source_kinds: vec![EventSourceKind::parse("clickup").unwrap()],
                ..Default::default()
            }],
        )
    }

    #[tokio::test]
    async fn deliver_to_subscribers_records_rejection_and_dispatch_errors() {
        use std::collections::HashMap;

        use super::{SubscriberDeliveryFailure, SubscriberIndex, deliver_to_subscribers};

        let entries = vec![
            subscriber_entry("accept-agent"),
            subscriber_entry("reject-agent"),
            subscriber_entry("error-agent"),
        ];
        let index = SubscriberIndex::new(&entries);
        let port = MockDispatchPort {
            responses: HashMap::from([
                ("accept-agent".into(), MockDispatchResponse::Accept),
                (
                    "reject-agent".into(),
                    MockDispatchResponse::Reject("not now"),
                ),
                ("error-agent".into(), MockDispatchResponse::Fail("boom")),
            ]),
        };

        let outcome = deliver_to_subscribers(&index, produced_event(), &port)
            .await
            .expect("delivery should aggregate partial failures");

        assert_eq!(outcome.subscribers_matched, 3);
        assert_eq!(outcome.subscribers_accepted, 1);
        assert_eq!(outcome.failures.len(), 2);
        assert!(outcome.failures.iter().any(|(route, failure)| {
            route.agent_package.as_str() == "reject-agent"
                && matches!(
                    failure,
                    SubscriberDeliveryFailure::Rejected { detail } if detail == "not now"
                )
        }));
        assert!(outcome.failures.iter().any(|(route, failure)| {
            route.agent_package.as_str() == "error-agent"
                && matches!(
                    failure,
                    SubscriberDeliveryFailure::Dispatch { detail } if detail.contains("boom")
                )
        }));
    }
}
