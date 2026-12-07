// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! A2A runtime shim generator (library code).
//!
//! Produces the JS IIFE prepended to agent dist/index.js. Same for every agent;
//! generated at compile time when the compiler runs. Types agents need are
//! bootstrap-generated in baml-runtime.d.ts, not here.

use std::fmt;

use genco::{fmt::Error as GencoFmtError, lang::js, prelude::*};

use crate::builder::error::{BamlBuilderError, Result};

/// Wrapper so genco fmt errors can be used as [`std::error::Error`] source.
/// genco's fmt::Error does not implement Error; this preserves the chain in BamlRtError.
#[derive(Debug)]
struct GencoRenderError(GencoFmtError);

impl fmt::Display for GencoRenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for GencoRenderError {}

/// Generates the A2A runtime shim (IIFE) that provides session(), dispatch() and
/// __chat_register on globalThis, and extends the host invocation object every
/// entrypoint receives. Emit and message-text logic are internal to the DSL.
pub fn render_a2a_shim() -> Result<String> {
    let shim_js = r#"
/**
 * A2A runtime shim (library code). Prepended to agent dist/index.js.
 * Public surface: session(message, host), dispatch(request, host) and __chat_register.
 * The host calls every entrypoint with an invocation object (`host`); all host calls go
 * through it, so they belong to that invocation however invocations interleave.
 * Session lifecycle: run(fn) executes fn(); { message: string | StructuredReply | wire parts } -> emit message + completed; { error } or throw -> emit failed.
 * Await-input rail: emit.awaitInput(prompt) emits INPUT_REQUIRED, suspends, and resumes on next message with same task/context.
 * Defaults: missing text part yields ""; rejected promise is treated as { error: err.message }.
 */
(function () {
  function newMessage(content) {
    if (content !== null && typeof content === 'object' && Array.isArray(content.parts)) {
      return content;
    }
    return { parts: [{ text: String(content) }] };
  }

  function isStructuredReplyPayload(content) {
    if (content == null || typeof content !== 'object') return false;
    if (!Array.isArray(content.parts) || content.parts.length === 0) return false;
    for (var i = 0; i < content.parts.length; i++) {
      var p = content.parts[i];
      if (p == null || typeof p !== 'object') return false;
      if (p.type !== 'text' && p.type !== 'data') return false;
    }
    return true;
  }

  function structuredReplyToWireMessage(sr) {
    var parts = [];
    for (var i = 0; i < sr.parts.length; i++) {
      var p = sr.parts[i];
      if (p.type === 'text') {
        parts.push({ text: String(p.text != null ? p.text : '') });
      } else if (p.type === 'data') {
        var raw = String(p.data != null ? p.data : '');
        var wirePart = { media_type: p.media_type || 'application/json' };
        try {
          wirePart.data = JSON.parse(raw);
        } catch (e) {
          wirePart.data = raw;
        }
        parts.push(wirePart);
      }
    }
    return { parts: parts };
  }

  function normalizeEmitPayload(content) {
    if (isStructuredReplyPayload(content)) {
      return structuredReplyToWireMessage(content);
    }
    return content;
  }

  function requireHost(host, caller) {
    if (host == null || typeof host !== 'object' || typeof host.__inv !== 'string') {
      throw new Error(caller + ' requires the host invocation object passed to the entrypoint');
    }
    return host;
  }

  // Emit functions for one invocation: every chunk goes to that invocation's stream.
  function makeSink(host) {
    function notifyHandlerResult(kind) {
      if (typeof globalThis.__baml_chat_handler_result_host === 'function') {
        try {
          globalThis.__baml_chat_handler_result_host(host.__inv, kind);
        } catch (e) {}
      }
    }

    function emitMessage(content) {
      var msg = newMessage(normalizeEmitPayload(content));
      host.yield({ message: msg, task: { status: { state: "TASK_STATE_WORKING", message: msg } } });
    }

    function emitCompleted() {
      host.yield({ task: { status: { state: "TASK_STATE_COMPLETED" } } });
    }

    function emitFailed(message, retryable) {
      if (retryable === undefined) retryable = false;
      var msg = newMessage(message);
      host.yield({ task: { status: { state: "TASK_STATE_FAILED", message: msg } } });
    }

    function emitStatusChanged(to) {
      host.yield({ statusUpdate: { status: { state: to } } });
    }

    function emitInputRequired(prompt) {
      var status = { state: "TASK_STATE_INPUT_REQUIRED" };
      if (typeof prompt === 'string' && prompt.length > 0) {
        status.message = newMessage(prompt);
      }
      host.yield({ statusUpdate: { status: status } });
    }

    function emitArtifact(artifact, append, lastChunk) {
      host.yield({ artifactUpdate: { artifact: artifact, append: !!append, lastChunk: !!lastChunk } });
    }

    return {
      notifyHandlerResult: notifyHandlerResult,
      emitMessage: emitMessage,
      emitCompleted: emitCompleted,
      emitFailed: emitFailed,
      emitStatusChanged: emitStatusChanged,
      emitInputRequired: emitInputRequired,
      emitArtifact: emitArtifact
    };
  }

  function sessionKeys(message) {
    var keys = [];
    if (message && typeof message === 'object') {
      if (typeof message.taskId === 'string' && message.taskId.length > 0) keys.push("task:" + message.taskId);
      if (message.task && typeof message.task.id === 'string' && message.task.id.length > 0) {
        var taskKey = "task:" + message.task.id;
        if (keys.indexOf(taskKey) < 0) keys.push(taskKey);
      }
      if (typeof message.contextId === 'string' && message.contextId.length > 0) keys.push("ctx:" + message.contextId);
    }
    if (keys.length === 0) keys.push("__default__");
    return keys;
  }

  var pendingInputResolvers = new Map();

  function messageText(message) {
    if (!message || typeof message !== 'object') return '';
    var parts = message.parts;
    if (!Array.isArray(parts) || parts.length === 0) return '';
    var first = parts[0];
    if (first != null && typeof first.text === 'string') return first.text;
    return '';
  }

  /** Returns a message object with a .text() method (first text part). Used for awaitInput result. */
  function messageWithText(message) {
    if (message != null && typeof message === 'object' && typeof message.text === 'function') return message;
    return Object.assign({}, message, { text: function () { return messageText(message); } });
  }

  function session(message, host) {
    var sink = makeSink(requireHost(host, 'session(message, host)'));
    var notifyHandlerResult = sink.notifyHandlerResult;
    var emitMessage = sink.emitMessage;
    var emitCompleted = sink.emitCompleted;
    var emitFailed = sink.emitFailed;
    var emitStatusChanged = sink.emitStatusChanged;
    var emitInputRequired = sink.emitInputRequired;
    var emitArtifact = sink.emitArtifact;
    var keys = sessionKeys(message);
    var routedToPendingInput = false;
    for (var i = 0; i < keys.length; i++) {
      var key = keys[i];
      if (pendingInputResolvers.has(key)) {
        var resolvePending = pendingInputResolvers.get(key);
        // Delete all aliases for this session so future turns do not double-resolve.
        for (var j = 0; j < keys.length; j++) {
          pendingInputResolvers.delete(keys[j]);
        }
        resolvePending(messageWithText(message));
        routedToPendingInput = true;
        break;
      }
    }
    var onCompletedCb = null;
    var onFailedCb = null;
    return {
      text: function () { return messageText(message); },
      onCompleted: function (fn) { onCompletedCb = fn; return this; },
      onFailed: function (fn) { onFailedCb = fn; return this; },
      run: function (fn) {
        if (routedToPendingInput) return Promise.resolve();
        var emit = {
          message: emitMessage,
          artifact: emitArtifact,
          statusChanged: emitStatusChanged,
          awaitInput: function (prompt) {
            emitInputRequired(prompt);
            return new Promise(function (resolve) {
              for (var i = 0; i < keys.length; i++) {
                pendingInputResolvers.set(keys[i], resolve);
              }
            });
          }
        };
        var work = (typeof fn.length === 'number' && fn.length >= 1) ? function () { return fn(emit); } : fn;
        return Promise.resolve().then(work).then(function (out) {
          if (out != null && typeof out === 'object' && 'error' in out) {
            var errEarly = String(out.error);
            notifyHandlerResult('error');
            if (typeof onFailedCb === 'function') {
              return Promise.resolve(onFailedCb(errEarly)).catch(function () {}).then(function () {
                emitFailed(errEarly, false);
              });
            }
            emitFailed(errEarly, false);
            return;
          }
          if (out != null && typeof out === 'object' && 'message' in out) {
            var m = out.message;
            if (typeof m === 'string') {
              notifyHandlerResult('message');
              if (typeof onCompletedCb === 'function') onCompletedCb(m);
              emitMessage(m);
              emitCompleted();
              return;
            }
            if (m != null && typeof m === 'object') {
              if (isStructuredReplyPayload(m)) {
                notifyHandlerResult('message');
                var wire = structuredReplyToWireMessage(m);
                if (typeof onCompletedCb === 'function') {
                  var summary = messageText(wire);
                  onCompletedCb(summary.length > 0 ? summary : JSON.stringify(m.parts));
                }
                emitMessage(wire);
                emitCompleted();
                return;
              }
              if (Array.isArray(m.parts)) {
                notifyHandlerResult('message');
                if (typeof onCompletedCb === 'function') onCompletedCb(messageText(m) || '');
                emitMessage(m);
                emitCompleted();
                return;
              }
            }
          }
          var err = 'session.run() must return { message: string | StructuredReply | wire message } or { error: string }';
          notifyHandlerResult('invalid');
          if (typeof onFailedCb === 'function') {
            return Promise.resolve(onFailedCb(err)).catch(function () {}).then(function () {
              emitFailed(err, false);
            });
          }
          emitFailed(err, false);
        }).catch(function (err) {
          var msg = (err && err != null && typeof err.message === 'string') ? err.message : String(err);
          notifyHandlerResult('error');
          if (typeof onFailedCb === 'function') {
            return Promise.resolve(onFailedCb(msg)).catch(function () {}).then(function () {
              emitFailed(msg, false);
            });
          }
          emitFailed(msg, false);
        });
      }
    };
  }
  globalThis.session = session;
  globalThis.messageText = messageText;

  /**
   * Step Executor: thin wrapper over Rust-hosted __run_step_executor.
   * All FSM state, policy resolution, polymorphic narrowing, and multi-hop
   * coordination live in the Rust host. JS is only the call-through.
   *
   * Return value is a discriminated envelope (`outcome`: completed | agent_correctable | fatal).
   * On `completed`, `last` / `steps` / `session_context` / `selected_tool` match the legacy flat shape.
   * On `agent_correctable`, use `recovery.code` and `recovery.mistake` — the promise still resolved.
   * When a delegated agent waits for the user, `options.onInputRequired` collects the reply and the
   * run resumes in place; without that callback the run ends as `fatal`, never as a false completion.
   * Do not use this payload as the provenance copy of the user-visible reply — return
   * StructuredReply (or equivalent) from the chat handler as SessionResult.message.
   */
  async function runGeneratedStepExecutor(host, stepExecutor, args, options) {
    if (typeof globalThis.__run_step_executor !== "function") {
      throw new Error("__run_step_executor host helper is not registered");
    }
    var argsJson = JSON.stringify((args != null && typeof args === "object") ? args : {});
    var baseOptions = (options != null && typeof options === "object") ? options : null;
    var invoke = async function (opts) {
      var optionsJson = opts != null ? JSON.stringify(opts) : null;
      var resultJson = await globalThis.__run_step_executor(host.__inv, String(stepExecutor), argsJson, optionsJson);
      var parsed = JSON.parse(resultJson);
      if (parsed == null || typeof parsed !== "object" || typeof parsed.outcome !== "string") {
        throw new Error("runGeneratedStepExecutor: host returned invalid step executor envelope");
      }
      return parsed;
    };
    var envelope = await invoke(baseOptions);
    while (envelope.outcome === "input_required") {
      var onInputRequired = baseOptions != null ? baseOptions.onInputRequired : null;
      if (typeof onInputRequired !== "function") {
        return {
          outcome: "fatal",
          message: "A delegated agent needs user input, but this step cannot collect it: " + envelope.prompt,
          code: "step_executor_input_required"
        };
      }
      var replyText = messageText(await onInputRequired(envelope.prompt)).trim();
      if (replyText.length === 0) {
        return {
          outcome: "fatal",
          message: "A delegated agent requested input but no reply was provided.",
          code: "step_executor_input_required"
        };
      }
      envelope = await invoke(Object.assign({}, baseOptions, {
        resume: { token: envelope.resume_token, text: replyText }
      }));
    }
    return envelope;
  }

  function assertNonEmptyString(value, field) {
    if (typeof value !== "string" || value.trim().length === 0) {
      throw new Error(field + " must be a non-empty string");
    }
  }

  async function openA2aExecutionSession(host) {
    if (typeof globalThis.__execution_session_invoke !== "function") {
      throw new Error("__execution_session_invoke host helper is not registered");
    }
    var invokeExecutionSession = async function(payload) {
      var encoded = await globalThis.__execution_session_invoke(host.__inv, JSON.stringify(payload));
      return JSON.parse(encoded);
    };
    var opened = await invokeExecutionSession({
      action: "open"
    });
    var sessionId = String(opened.sessionId);

    var api = {
      sessionId: sessionId,
      submitIntent: async function(intent) {
        // Message UUID lineage is host-bound in Rust from the invocation scope; agent/JS is untrusted.
        if (intent == null || typeof intent !== "object") {
          throw new Error("submitIntent: intent must be an object");
        }
        await invokeExecutionSession({
          action: "submit_intent",
          session_id: sessionId,
          intent: intent
        });
        return this;
      },
      submitPlan: async function(incomingPlan) {
        await invokeExecutionSession({
          action: "submit_plan",
          session_id: sessionId,
          plan: incomingPlan
        });
        return this;
      },
      startStep: async function(stepId, citations) {
        await invokeExecutionSession({
          action: "start_step",
          session_id: sessionId,
          step_id: stepId,
          citations: Array.isArray(citations) ? citations : []
        });
      },
      completeStep: async function(stepId, citations) {
        await invokeExecutionSession({
          action: "complete_step",
          session_id: sessionId,
          step_id: stepId,
          citations: Array.isArray(citations) ? citations : []
        });
      },
      finish: async function() {
        return invokeExecutionSession({
          action: "finish",
          session_id: sessionId
        });
      },
      abort: async function(reason) {
        return invokeExecutionSession({
          action: "abort",
          session_id: sessionId,
          reason: reason
        });
      }
    };
    host.__executionSessions.push(api);
    return api;
  }

  // Every invocation object the host builds also carries the execution-session and
  // step-executor calls, bound to that invocation like the rest of its surface.
  var baseHostInvocation = globalThis.__host_invocation;
  globalThis.__host_invocation = function (inv) {
    var host = baseHostInvocation(inv);
    host.__executionSessions = [];
    host.openA2aExecutionSession = function () {
      return openA2aExecutionSession(host);
    };
    host.runGeneratedStepExecutor = function (stepExecutor, args, options) {
      return runGeneratedStepExecutor(host, stepExecutor, args, options);
    };
    return host;
  };

  function __chat_register(agent) {
    if (agent.run != null && typeof agent.run === 'function') {
      globalThis.onChatMessage = async function (message, host) {
        var s = session(message, host);
        var executionSessions = host.__executionSessions;
        var abortExecutionSessions = function(reason) {
          var tasks = [];
          for (var i = 0; i < executionSessions.length; i++) {
            var executionSession = executionSessions[i];
            if (executionSession != null && typeof executionSession.abort === "function") {
              tasks.push(Promise.resolve(executionSession.abort(reason)).catch(function() {}));
            }
          }
          if (tasks.length === 0) return Promise.resolve();
          return Promise.all(tasks).then(function() {});
        };
        s.onFailed(function(err) {
          var reason = (typeof err === "string" && err.trim().length > 0) ? err : "chat run failed";
          return abortExecutionSessions("runtime enforced abort: " + reason);
        });
        await s.run(function (emit) {
          return agent.run(Object.assign({}, host, { text: s.text() || '', message: message, emit: emit }));
        });
      };
    } else if (agent.onChatMessage != null) {
      globalThis.onChatMessage = agent.onChatMessage;
    }
    if (agent.onDispatch != null && typeof agent.onDispatch === 'function') {
      globalThis.onDispatch = function(request, host) {
        return dispatch(request, host).run(function(ctx) {
          return agent.onDispatch(ctx);
        });
      };
    }
    if (agent.tools != null && typeof agent.tools === 'object') {
      globalThis.__js_tools = globalThis.__js_tools || {};
      for (var name in agent.tools) {
        if (Object.prototype.hasOwnProperty.call(agent.tools, name)) {
          globalThis.__js_tools[name] = agent.tools[name];
        }
      }
    }
  }
  globalThis.__chat_register = __chat_register;

  function parseHostSourceRecordsBatch(request) {
    var msgs = extractDispatchMessages(request);
    if (!msgs || msgs.length === 0) return null;
    var batch = msgs[0];
    if (batch == null || typeof batch !== 'object') return null;
    var version = batch.schema_version != null ? String(batch.schema_version) : '';
    if (version !== 'host.source-records.v1') return null;
    if (!Array.isArray(batch.records)) return null;
    return batch;
  }

  function buildDispatchRunContext(request, batch, host) {
    return Object.assign({}, host, {
      request: request,
      contextId: request.context_id != null ? String(request.context_id) : undefined,
      taskId: request.task_id != null ? String(request.task_id) : undefined,
      messageId: request.message_id != null ? String(request.message_id) : undefined,
      batch: batch || { schema_version: 'host.source-records.v1', records: [] },
      pollHistoryRef: '#1',
      withTask: function(unit, fn) {
        if (unit == null || typeof unit !== 'object') {
          return Promise.reject(new Error('withTask requires { unitKey, records }'));
        }
        var unitKey = unit.unitKey != null ? String(unit.unitKey).trim() : '';
        if (!unitKey) {
          return Promise.reject(new Error('withTask unitKey must be non-empty'));
        }
        var records = unit.records;
        if (!Array.isArray(records) || records.length === 0) {
          return Promise.reject(new Error('withTask records must be a non-empty array'));
        }
        return globalThis.__dispatch_enter_unit_task(host.__inv, unitKey, JSON.stringify(records))
          .then(function(unitRaw) {
            var unit = typeof unitRaw === 'string' ? JSON.parse(unitRaw) : unitRaw;
            // The unit is its own invocation: host calls made through unitCtx belong to
            // the unit's Task, whatever else is running.
            var unitHost = globalThis.__host_invocation(unit.inv);
            delete unit.inv;
            var unitCtx = Object.assign({}, unitHost, unit);
            return Promise.resolve().then(function() { return fn(unitCtx); }).finally(function() {
              return globalThis.__dispatch_exit_unit_task(unitHost.__inv);
            });
          });
      }
    });
  }

  function dispatch(request, host) {
    requireHost(host, 'dispatch(request, host)');
    return {
      run: function(fn) {
        var batch = parseHostSourceRecordsBatch(request);
        var ctx = buildDispatchRunContext(request, batch, host);
        return Promise.resolve(fn(ctx));
      }
    };
  }
  globalThis.dispatch = dispatch;
  globalThis.parseHostSourceRecordsBatch = parseHostSourceRecordsBatch;

  // extractDispatchMessages: return the messages array from a HostDispatchRequest.
  // Declared in baml-runtime.d.ts; implemented here as a QuickJS global.
  function extractDispatchMessages(request) {
    if (request == null) return [];
    var msgs = request.messages;
    if (!Array.isArray(msgs)) return [];
    return msgs;
  }
  globalThis.extractDispatchMessages = extractDispatchMessages;
})();
"#;

    let mut tokens: js::Tokens = quote!();
    for line in shim_js.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            tokens.line();
        } else {
            quote_in!(tokens => $(trimmed));
            tokens.push();
        }
    }
    tokens
        .to_file_string()
        .map_err(|e| BamlBuilderError::InvalidArgumentWithSource {
            message: "A2A shim render error".into(),
            source: Box::new(GencoRenderError(e)),
        })
}
