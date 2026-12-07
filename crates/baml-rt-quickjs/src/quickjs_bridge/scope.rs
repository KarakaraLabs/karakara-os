// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Per-invocation scope: every host call names the invocation it belongs to.
//!
//! When the host enters an invocation (`onChatMessage`, `onDispatch`, a JS tool, a
//! `withTask` unit) it registers a frame and hands the JS entrypoint an opaque
//! invocation handle. Agent code reaches the host only through the invocation object
//! built from that handle, so every native receives the handle as its first argument
//! and resolves the scope by lookup. Nothing is ambient: however invocations interleave
//! on the JS thread, a host call is attributed to the invocation that made it.
//!
//! A handle is valid from `enter` to `exit`. A call made with a handle that has already
//! exited is rejected rather than attributed to another invocation.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
};

use baml_rt_core::context::RuntimeScope;
use quickjs_runtime::{jsutils::JsError, values::JsValueFacade};

use super::StreamSessionId;

/// Opaque handle for one active invocation. Unguessable, so agent code cannot address
/// an invocation it was not handed.
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub(crate) struct InvocationContextId(pub(crate) String);

pub(crate) fn next_invocation_context_id() -> InvocationContextId {
    InvocationContextId(format!("inv-{}", uuid::Uuid::new_v4().simple()))
}

/// What the host knows about one active invocation.
#[derive(Debug, Clone)]
pub(crate) struct InvocationContextFrame {
    pub(crate) scope: RuntimeScope,
    pub(crate) correlation_id: Option<baml_rt_core::ids::CorrelationId>,
    /// Stream session whose yield channel this invocation writes to, if any.
    pub(crate) stream_session: Option<StreamSessionId>,
    /// Invocation this one was forked from (`withTask` units). Exiting the parent
    /// exits its units.
    parent: Option<InvocationContextId>,
}

/// Per-bridge map of active invocations, keyed by handle.
pub(crate) struct InvocationContextRegistry {
    by_id: HashMap<InvocationContextId, InvocationContextFrame>,
}

impl InvocationContextRegistry {
    pub(crate) fn new() -> Self {
        Self {
            by_id: HashMap::new(),
        }
    }

    /// Enter an invocation and return its handle. Call [`exit`](Self::exit) with the
    /// handle when the invocation ends.
    pub(crate) fn enter(
        &mut self,
        scope: RuntimeScope,
        correlation_id: Option<baml_rt_core::ids::CorrelationId>,
        stream_session: Option<StreamSessionId>,
    ) -> InvocationContextId {
        let id = next_invocation_context_id();
        self.by_id.insert(
            id.clone(),
            InvocationContextFrame {
                scope,
                correlation_id,
                stream_session,
                parent: None,
            },
        );
        id
    }

    /// Enter a unit forked from `parent` under `scope`. Fails when the parent has exited.
    ///
    /// The unit inherits the parent's hop count: a `withTask` unit is the same hop of an
    /// event chain as the Dispatch it was forked from.
    pub(crate) fn enter_unit(
        &mut self,
        parent: &InvocationContextId,
        scope: RuntimeScope,
    ) -> std::result::Result<InvocationContextId, JsError> {
        let parent_frame = self.frame(parent)?;
        let id = next_invocation_context_id();
        self.by_id.insert(
            id.clone(),
            InvocationContextFrame {
                scope: scope.with_hop_count(parent_frame.scope.hop_count()),
                correlation_id: parent_frame.correlation_id,
                stream_session: parent_frame.stream_session,
                parent: Some(parent.clone()),
            },
        );
        Ok(id)
    }

    /// Exit a unit entered with [`enter_unit`](Self::enter_unit). A handle that is not a
    /// unit is left alone, so agent code cannot end its own invocation early.
    pub(crate) fn exit_unit(&mut self, id: &InvocationContextId) {
        if self.by_id.get(id).is_some_and(|f| f.parent.is_some()) {
            self.exit(id);
        }
    }

    /// Exit the invocation for this handle, and any units still open under it.
    pub(crate) fn exit(&mut self, id: &InvocationContextId) {
        self.by_id.remove(id);
        let mut exited = vec![id.clone()];
        while let Some(parent) = exited.pop() {
            let units: Vec<InvocationContextId> = self
                .by_id
                .iter()
                .filter(|(_, frame)| frame.parent.as_ref() == Some(&parent))
                .map(|(unit, _)| unit.clone())
                .collect();
            for unit in units {
                self.by_id.remove(&unit);
                exited.push(unit);
            }
        }
    }

    /// Return the full runtime scope for this handle, if the invocation is active.
    /// Used at teardown to extract context_id and task_id for task-scoped session cleanup.
    pub(crate) fn get_scope(&self, id: &InvocationContextId) -> Option<RuntimeScope> {
        self.by_id.get(id).map(|f| f.scope.clone())
    }

    /// Frame of an active invocation. Errors when the handle is unknown or has exited.
    pub(crate) fn frame(
        &self,
        id: &InvocationContextId,
    ) -> std::result::Result<InvocationContextFrame, JsError> {
        self.by_id.get(id).cloned().ok_or_else(|| {
            JsError::new_str(
                "No invocation context for this handle (the invocation has ended or the handle is invalid)",
            )
        })
    }
}

/// Opaque host token used for eval result tracking.
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub(crate) struct InvocationToken(pub(crate) String);

static INVOCATION_TOKEN_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn next_invocation_token() -> InvocationToken {
    let n = INVOCATION_TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    InvocationToken(format!("inv-{}", n))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClearPolicy {
    Clear,
    Keep,
}

/// A native call resolved to the invocation that made it.
pub(crate) struct InvocationCall {
    pub(crate) id: InvocationContextId,
    pub(crate) frame: InvocationContextFrame,
    /// The native's arguments after the invocation handle.
    pub(crate) args: Vec<JsValueFacade>,
}

/// Split a native's arguments into the calling invocation and the remaining arguments.
///
/// Every scope-resolving native takes the invocation handle as its first argument. Call
/// this synchronously when the native is invoked and keep the returned frame for the
/// whole async operation.
pub(crate) fn take_invocation(
    registry: &Arc<StdMutex<InvocationContextRegistry>>,
    mut args: Vec<JsValueFacade>,
) -> std::result::Result<InvocationCall, JsError> {
    if args.is_empty() || !args[0].is_string() {
        return Err(JsError::new_str(
            "No invocation context (the first argument must be the invocation handle)",
        ));
    }
    let id = InvocationContextId(args.remove(0).get_str().to_string());
    let frame = registry
        .lock()
        .map_err(|_| JsError::new_str("No invocation context (registry lock poisoned)"))?
        .frame(&id)?;
    Ok(InvocationCall { id, frame, args })
}

pub(crate) async fn run_eval_with_scope(
    runtime: &quickjs_runtime::facades::QuickJsRuntimeFacade,
    scope: &baml_rt_core::context::InvocationScope,
    script: quickjs_runtime::jsutils::Script,
    clear_policy: ClearPolicy,
) -> std::result::Result<JsValueFacade, quickjs_runtime::jsutils::JsError> {
    let _ = scope;
    let _ = clear_policy;
    runtime.eval(None, script).await
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use baml_rt_core::{
        context::InvocationScope,
        ids::{AgentId, UuidId},
    };
    use proptest::prelude::*;

    use super::*;

    fn proptest_cfg(cases: u32) -> ProptestConfig {
        let mut cfg = ProptestConfig::with_cases(cases);
        cfg.failure_persistence = None;
        cfg
    }

    proptest! {
        #![proptest_config(proptest_cfg(8))]

        #[test]
        fn prop_invocation_tokens_unique(n in 1u32..64u32) {
            let tokens: HashSet<_> = (0..n).map(|_| next_invocation_token()).collect();
            assert_eq!(
                tokens.len(),
                n as usize,
                "next_invocation_token must yield distinct tokens"
            );
        }
    }

    fn synthetic_scope() -> RuntimeScope {
        let agent = AgentId::from_uuid(UuidId::new(uuid::Uuid::new_v4()));
        InvocationScope::synthetic_message(agent).as_scope().clone()
    }

    #[test]
    fn each_handle_resolves_its_own_scope_whatever_the_exit_order() {
        let scope_a = synthetic_scope();
        let scope_b = synthetic_scope();

        let mut registry = InvocationContextRegistry::new();
        let id_a = registry.enter(scope_a.clone(), None, None);
        let id_b = registry.enter(scope_b.clone(), None, None);
        assert_eq!(registry.frame(&id_a).expect("a is active").scope, scope_a);
        assert_eq!(registry.frame(&id_b).expect("b is active").scope, scope_b);

        // The invocation entered first exits first; the other is unaffected.
        registry.exit(&id_a);
        assert_eq!(registry.frame(&id_b).expect("b is active").scope, scope_b);
        let err = registry
            .frame(&id_a)
            .expect_err("an exited handle must not resolve")
            .to_string();
        assert!(err.contains("No invocation context"), "got: {err}");
    }

    #[test]
    fn exiting_an_invocation_exits_its_open_units() {
        let mut registry = InvocationContextRegistry::new();
        let parent = registry.enter(synthetic_scope(), None, None);
        let unit_scope = synthetic_scope();
        let unit = registry
            .enter_unit(&parent, unit_scope.clone())
            .expect("parent is active");
        assert_eq!(
            registry.frame(&unit).expect("unit is active").scope,
            unit_scope
        );

        // The parent handle is not a unit, so it cannot be ended through the unit exit.
        registry.exit_unit(&parent);
        registry.frame(&parent).expect("parent still active");

        registry.exit(&parent);
        registry
            .frame(&unit)
            .expect_err("unit must exit with its parent");
    }
}
