// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! `system/callback` delivery through the event dispatcher (issue #132): a callback is
//! delivered only to the agent that scheduled it and settled on its own row, so one
//! callback's outcome never redelivers or holds back another.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use baml_rt_a2a::{AgentRegistry, EventDispatcher};
use baml_rt_core::{
    A2aStreamChunk, A2aWireRequest, AgentCard, AgentDiscoveryEntry, AgentDispatchAck,
    AgentDispatchRequest, AgentLister, AgentPackageName, AgentRouteKey, BamlRtError, BusStream,
    ContextId, EventSchemaVersion, EventSourceKind, HostPublishService, Result,
    callback_store::{CallbackStore, ScheduleCallbackRequest},
    event_subscription::{EventSourceKeyPrefix, EventSubscription},
    ids::{AgentId, ExternalId, TaskId, UuidId},
    now_unix_ms,
};
use baml_rt_tools::{EventProducerBuildContext, ProducerCheckpoint};
use baml_tools_system::{
    callback_delivery_gate::clear_callback_delivery_gate,
    callback_producer::{CALLBACK_UNDELIVERABLE_AFTER_MS, build_callback_event_producers},
    callback_store::{clear_callback_store, install_callback_store},
    metadata::system_callback_metadata,
};
use serde_json::json;
use test_support::callback_store::MemoryCallbackStore;

/// Callbacks one poll claims at most (`MAX_CALLBACKS_PER_POLL` in the producer).
const MAX_CALLBACKS_PER_POLL: usize = 100;

/// The callback store and delivery gate are process-wide slots.
fn suite_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Every agent subscribes to all callbacks under `shared:`, so subscriptions alone would
/// fan each callback out to all of them.
const SHARED_SOURCE_KEY_PREFIX: &str = "shared:";

/// One dispatch an agent received.
#[derive(Debug, Clone)]
struct Received {
    agent: String,
    callback_id: String,
    task_id: Option<String>,
}

/// Agents subscribed to the shared callback prefix; records every dispatch and rejects
/// those addressed to the agents in `rejecting`.
struct RecordingRegistry {
    entries: Vec<AgentDiscoveryEntry>,
    rejecting: Vec<String>,
    received: Mutex<Vec<Received>>,
}

impl RecordingRegistry {
    fn new(agents: &[&str], rejecting: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            entries: agents.iter().map(|agent| subscribed_agent(agent)).collect(),
            rejecting: rejecting.iter().map(ToString::to_string).collect(),
            received: Mutex::new(Vec::new()),
        })
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    /// Callback ids `agent` received, in dispatch order.
    fn received_by(&self, agent: &str) -> Vec<String> {
        self.received()
            .into_iter()
            .filter(|received| received.agent == agent)
            .map(|received| received.callback_id)
            .collect()
    }
}

impl AgentLister for RecordingRegistry {
    fn list_agents(&self) -> Vec<AgentDiscoveryEntry> {
        self.entries.clone()
    }
}

#[async_trait]
impl AgentRegistry for RecordingRegistry {
    async fn handle_a2a_stream(
        &self,
        _key: &AgentRouteKey,
        _request: A2aWireRequest,
    ) -> Result<BusStream<A2aStreamChunk>> {
        Err(BamlRtError::InvalidArgument(
            "a2a stream not supported in recording registry".into(),
        ))
    }

    async fn handle_dispatch(
        &self,
        key: &AgentRouteKey,
        request: AgentDispatchRequest,
    ) -> Result<AgentDispatchAck> {
        let agent = key.agent_package.to_string();
        let callback_id = request.messages[0]["callback_id"]
            .as_str()
            .expect("callback envelope carries callback_id")
            .to_string();
        self.received.lock().unwrap().push(Received {
            agent: agent.clone(),
            callback_id,
            task_id: request.task_id.as_ref().map(|id| id.as_str().to_string()),
        });
        let accepted = !self.rejecting.contains(&agent);
        Ok(AgentDispatchAck {
            accepted,
            detail: (!accepted).then(|| "rejected by test agent".to_string()),
            context_id: None,
            task_id: None,
            message_id: None,
        })
    }
}

fn subscribed_agent(package: &str) -> AgentDiscoveryEntry {
    AgentDiscoveryEntry {
        agent_package: package.into(),
        name: package.into(),
        version: "1.0.0".into(),
        agent_card: AgentCard {
            name: package.into(),
            version: "1.0.0".into(),
            content_hash: None,
            repository_version: None,
            agent_package: package.into(),
            tools: vec![],
            baml_functions: vec![],
            description: None,
            capabilities: vec![],
            tags: vec![],
            emits: vec![],
            subscriptions: vec![EventSubscription {
                schema_versions: vec![EventSchemaVersion::parse("system.callback.v1").unwrap()],
                source_kinds: vec![EventSourceKind::parse("system/callback").unwrap()],
                source_key_prefixes: vec![
                    EventSourceKeyPrefix::parse(SHARED_SOURCE_KEY_PREFIX).unwrap(),
                ],
                ..Default::default()
            }],
        },
    }
}

/// Dispatcher over `registry` with the real `system/callback` producer reading `store`.
async fn callback_dispatcher(
    registry: Arc<RecordingRegistry>,
    store: Arc<MemoryCallbackStore>,
) -> EventDispatcher {
    clear_callback_delivery_gate();
    install_callback_store(store);
    let producers = build_callback_event_producers(EventProducerBuildContext {
        metadata: system_callback_metadata(),
        config: None,
        persisted_checkpoints: Arc::default(),
        ingress_store: None,
    })
    .await
    .expect("build callback producer");
    let mut dispatcher = EventDispatcher::new(registry, HostPublishService::without_provenance());
    for producer in producers {
        dispatcher
            .register_producer_with_checkpoint(producer, ProducerCheckpoint::none())
            .expect("register callback producer");
    }
    dispatcher
}

/// Schedule a callback from `agent`, due at `due_at_unix_ms`, resuming the scheduling Task.
async fn schedule(
    store: &MemoryCallbackStore,
    agent: &str,
    label: &str,
    due_at_unix_ms: u64,
) -> String {
    let task_id = TaskId::from_external(ExternalId::new(format!("task-{agent}-{label}")));
    let context_id = ContextId::new(132, 1);
    store
        .schedule_callback(ScheduleCallbackRequest {
            source_key: format!("{SHARED_SOURCE_KEY_PREFIX}{label}"),
            dedupe_key: None,
            payload: json!({ "label": label }),
            scheduled_for_unix_ms: due_at_unix_ms,
            requested_at_unix_ms: due_at_unix_ms,
            context_id: Some(context_id.clone()),
            task_id: Some(task_id.clone()),
            scheduling_context_id: Some(context_id),
            scheduling_task_id: Some(task_id),
            requesting_agent_id: agent_id(agent),
            requesting_agent_package: AgentPackageName::parse(agent).unwrap(),
            requesting_message_id: None,
        })
        .await
        .expect("schedule callback")
        .callback
        .callback_id
}

/// A stable AgentId per test agent name.
fn agent_id(agent: &str) -> AgentId {
    let digest = agent.bytes().fold(0u64, |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(u64::from(byte))
    }) & 0xffff_ffff_ffff;
    AgentId::from_uuid(
        UuidId::parse_str(&format!("00000000-0000-0000-0000-{digest:012x}")).unwrap(),
    )
}

async fn run_cycles(dispatcher: &mut EventDispatcher, cycles: usize) {
    for _ in 0..cycles {
        for (producer_key, result) in dispatcher.poll_and_deliver().await {
            result.unwrap_or_else(|err| panic!("{producer_key} poll failed: {err}"));
        }
    }
}

fn now_ms() -> u64 {
    now_unix_ms("callback_delivery_test")
}

#[tokio::test]
async fn callback_failure_redelivers_only_the_failed_callback() {
    let _suite = suite_lock().lock().await;
    let store = Arc::new(MemoryCallbackStore::default());
    let registry = RecordingRegistry::new(&["agent-a", "agent-b"], &["agent-b"]);
    let accepted = schedule(&store, "agent-a", "accepted", 0).await;
    let rejected = schedule(&store, "agent-b", "rejected", 0).await;
    let mut dispatcher = callback_dispatcher(registry.clone(), store.clone()).await;

    run_cycles(&mut dispatcher, 3).await;

    assert_eq!(
        registry.received_by("agent-a"),
        vec![accepted.clone()],
        "an accepted callback is dispatched once, whatever its batch-mates do"
    );
    assert_eq!(
        registry.received_by("agent-b"),
        vec![rejected.clone(); 3],
        "a rejected callback is retried alone, every cycle"
    );
    assert_eq!(store.status(&accepted).await, Some("delivered"));
    assert_eq!(store.status(&rejected).await, Some("pending"));
    clear_callback_store();
}

#[tokio::test]
async fn callbacks_that_keep_failing_hold_back_no_newer_callback() {
    let _suite = suite_lock().lock().await;
    let store = Arc::new(MemoryCallbackStore::default());
    let registry = RecordingRegistry::new(&["agent-a", "agent-b"], &["agent-b"]);
    // A full poll's worth of callbacks that agent-b rejects, all due before the new one.
    for index in 0..MAX_CALLBACKS_PER_POLL {
        schedule(&store, "agent-b", &format!("failing-{index}"), 0).await;
    }
    let newer = schedule(&store, "agent-a", "newer", 1).await;
    let mut dispatcher = callback_dispatcher(registry.clone(), store.clone()).await;

    run_cycles(&mut dispatcher, 2).await;

    assert_eq!(
        registry.received_by("agent-a"),
        vec![newer.clone()],
        "retried callbacks rotate behind ones never emitted"
    );
    assert_eq!(store.status(&newer).await, Some("delivered"));
    clear_callback_store();
}

#[tokio::test]
async fn callback_without_a_receiving_agent_holds_back_no_other_callback() {
    let _suite = suite_lock().lock().await;
    let store = Arc::new(MemoryCallbackStore::default());
    let registry = RecordingRegistry::new(&["agent-a"], &[]);
    let deliverable = schedule(&store, "agent-a", "deliverable", 0).await;
    // Scheduled by an agent that is not deployed: inside its grace period, then past it.
    let awaiting = schedule(&store, "undeployed-agent", "awaiting", now_ms()).await;
    let expired = schedule(
        &store,
        "undeployed-agent",
        "expired",
        now_ms() - CALLBACK_UNDELIVERABLE_AFTER_MS - 1,
    )
    .await;
    let mut dispatcher = callback_dispatcher(registry.clone(), store.clone()).await;

    run_cycles(&mut dispatcher, 2).await;

    assert_eq!(registry.received_by("agent-a"), vec![deliverable.clone()]);
    assert_eq!(store.status(&deliverable).await, Some("delivered"));
    assert_eq!(
        store.status(&awaiting).await,
        Some("pending"),
        "kept pending through a redeploy window"
    );
    assert_eq!(store.status(&expired).await, Some("undeliverable"));
    clear_callback_store();
}

#[tokio::test]
async fn callback_reaches_only_the_scheduling_agent() {
    let _suite = suite_lock().lock().await;
    let store = Arc::new(MemoryCallbackStore::default());
    let registry = RecordingRegistry::new(&["agent-a", "agent-b"], &[]);
    let callback_id = schedule(&store, "agent-a", "own-timer", 0).await;
    let mut dispatcher = callback_dispatcher(registry.clone(), store.clone()).await;

    run_cycles(&mut dispatcher, 2).await;

    let received = registry.received();
    assert_eq!(
        received.len(),
        1,
        "agent-b subscribes to the same source key but did not schedule the callback: {received:?}"
    );
    assert_eq!(received[0].agent, "agent-a");
    assert_eq!(received[0].callback_id, callback_id);
    assert_eq!(
        received[0].task_id.as_deref(),
        Some("task-agent-a-own-timer"),
        "the callback resumes the scheduling Task"
    );
    assert_eq!(store.status(&callback_id).await, Some("delivered"));
    clear_callback_store();
}
