// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Host callback delivery gate: a callback reaches only the revision that scheduled it, and
//! waits until the scheduling A2A turn quiesces.

use std::sync::Arc;

use async_trait::async_trait;
use baml_rt_core::{
    AgentRouteKey, CallbackDeliveryGate, CallbackDeliveryVerdict, Result, StoredCallback,
};

pub(crate) struct RunnerCallbackDeliveryGate {
    pub(crate) runner: Arc<crate::runner::AgentRunner>,
}

#[async_trait]
impl CallbackDeliveryGate for RunnerCallbackDeliveryGate {
    async fn callback_verdict(&self, callback: &StoredCallback) -> Result<CallbackDeliveryVerdict> {
        let route = AgentRouteKey::new(callback.requesting_agent_package.clone());
        let Some(agent) = self.runner.routed_agent(&route) else {
            // Not deployed right now (a redeploy in progress, or a failed restore): emitted,
            // it matches no agent and stays pending until the package is back.
            return Ok(CallbackDeliveryVerdict::Emit);
        };
        if agent.agent_id() != &callback.requesting_agent_id {
            tracing::warn!(
                callback_id = %callback.callback_id,
                agent_package = %callback.requesting_agent_package,
                scheduled_by = %callback.requesting_agent_id,
                deployed = %agent.agent_id(),
                "callback dropped: its package now runs another AgentId"
            );
            return Ok(CallbackDeliveryVerdict::Drop);
        }
        let (Some(context_id), Some(task_id)) = (
            &callback.scheduling_context_id,
            &callback.scheduling_task_id,
        ) else {
            tracing::warn!(
                callback_id = %callback.callback_id,
                source_key = %callback.source_key,
                "callback missing scheduling scope; refusing emit (full cutover)"
            );
            return Ok(CallbackDeliveryVerdict::Defer);
        };
        if agent.has_in_flight_turn(context_id, Some(task_id)).await {
            tracing::debug!(
                callback_id = %callback.callback_id,
                scheduling_context_id = %context_id,
                scheduling_task_id = %task_id,
                "callback delivery deferred: scheduling A2A turn still in flight"
            );
            return Ok(CallbackDeliveryVerdict::Defer);
        }
        Ok(CallbackDeliveryVerdict::Emit)
    }
}
