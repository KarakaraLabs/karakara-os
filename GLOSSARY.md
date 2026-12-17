# Karakara

A deployable agent runtime that executes declarative agents across host-mediated tool sessions, coordinates multi-agent work, and records complete provenance inside its boundary.

## Language

### Identity & Packaging

**Agent (`AgentId`)**:
A stable behavioral identity derived from an agent's behavior-defining source, persisting across restarts, relocations, and recompiles.
_Avoid_: Bot, assistant, process, instance

**Agent Artifact (`ArtifactHash`)**:
An immutable packaged snapshot of exact agent bytes; multiple artifacts can share one Agent identity when behavior-defining source is unchanged.
_Avoid_: Bundle, build, image, release

**Agent Package**:
The human-readable routing name under which an Agent is deployed, discovered, and addressed.
_Avoid_: Service name, agent slug, route

**Revision**:
A concrete `(Agent, Agent Artifact)` pair identifying both behavioral identity and exact executable bytes.
_Avoid_: Version, release, deployment

**Boot**:
A single live process lifetime of an Agent Artifact actively serving work inside a Runner.
_Avoid_: Replica, worker, agent instance

**Runner**:
A deployable host runtime process that loads Agent Artifacts, mediates effects, and enforces runtime boundaries.
_Avoid_: Server, daemon, engine

### Execution Scope & Ownership

**Context (`ContextId`)**:
The single execution and correlation window of one complete business operation, opened at ingress and shared by every Task and participating Agent the operation causes. Delegation and Choreography never leave it, so the whole operation is traced and audited as one unit.
_Avoid_: Conversation, thread, chat session

**Task (`TaskId`)**:
A single attributed unit of work owned by one Agent inside a Context, opened per user request, Delegation, or event fan-out.
_Avoid_: Job, run, turn

**Task Ownership**:
The immutable single-Agent binding of a Task from creation; writes from any other Agent are rejected rather than re-scoped.
_Avoid_: Task lock, task assignment

**Invocation**:
One host-initiated entry into an Agent's code (a chat turn, a Dispatch, a `withTask` unit, or a JS tool call), carrying its own Context and Task. Agent code reaches the host only through the object the host hands that entry, so Invocations that interleave inside one Boot never share scope.
_Avoid_: Call, request, frame, ambient scope

**Episode**:
The complete, deterministically ordered narrative of a Task combining prior visible history, in-task events, status transitions, and produced outputs for replay and inspection.
_Avoid_: Transcript, trace, log

**Revision Pinning**:
The binding of `(Context, Agent Package)` to a specific Revision on first participation so subsequent turns cannot silently run under different bytes.
_Avoid_: Version lock, sticky routing

**Execution Lease**:
A mutable operational ownership claim over `(Context, Agent)` that fences concurrent execution without becoming part of history or provenance.
_Avoid_: Lock, mutex, session lock

### Tools, Toolsets & Secret Tiers

**Host Tool**:
Any capability exposed to an Agent whose execution is mediated and recorded by the Runner; agent logic never executes tools directly.
_Avoid_: Plugin, function, action

**Static Tool**:
A first-party Host Tool compiled directly into the Runner and executed in-process.
_Avoid_: Internal tool, built-in, native tool

**Toolset (`.ktool`)**:
A portable, content-addressed bundle packaging one out-of-process MCP server (one or more External Tools) with an interface digest (`descriptor_digest`) and an exact-bytes approval digest (`tool_digest`).
_Avoid_: External package, tool archive, plugin bundle

**External Tool**:
A Host Tool delivered inside a Toolset and executed outside the Runner process under one of three **Tool Runtime Tiers**: `Sandbox` (microVM), `Trusted` (operator-vouched host process), or `Service` (external endpoint).
_Avoid_: Remote tool, sandbox tool, sidecar tool

**Tool Supervisor**:
The isolation boundary that verifies Toolset digests, enforces sandbox limits, and mediates calls between the Runner and an External Tool worker.
_Avoid_: Tool runner, tool daemon, sandbox agent

**MCP Server**:
An operator-registered external Model Context Protocol server pinned by an approved registry snapshot and configuration digest rather than packaged as a Toolset.
_Avoid_: External tool, MCP plugin

**Egress-Tier Secret**:
A credential held by the Runner and injected only into a declared outbound credential header on egress, never exposed to tool code.
_Avoid_: Env secret, API token, injected secret

**Reveal-Tier Secret**:
A credential staged directly into an isolated tool worker when the protocol requires local cryptographic signing (such as request-signing credentials) and the secret cannot travel verbatim on the wire.
_Avoid_: Raw secret, plaintext secret, worker secret

### Sessions, History & Refs

**Tool Session**:
A host-mediated state machine (`Open`, `Send`, `SearchRead`, `PageRead`, `Finish`, `Abort`) governing one tool interaction and its archived outputs.
_Avoid_: Session, tool call, RPC

**Execution Session**:
A task-scoped lifecycle inside which an Agent submits Intents, commits Plans, tracks Plan Steps, and submits Grounding artifacts.
_Avoid_: Session, planning session, run

**History Ref (`#N`)**:
A stable, idempotent handle addressing a projected history line within a Context.
_Avoid_: Line number, message index

**Archive**:
A stored tool output held outside inline prompt text so an Agent can inspect it on demand through `SearchRead` or `PageRead`.
_Avoid_: Blob, attachment, payload cache

**Archive Ref (`@N`)**:
An operational handle addressing an Archive (and optional line ranges within it) across a Context.
_Avoid_: File ref, artifact pointer

**Citation**:
An optional reference (`#N`, `@N`, or negated `!#N` / `!@N`) attached to a planning Intent or Plan Step to link decisions back to history or Archives; never attached to replies.
_Avoid_: Footnote, source link, evidence string

### Planning & Multi-Agent Work

**Intent**:
A declared goal derived from incoming context within an Execution Session, identified by a task-scoped planning alias rather than a global provenance key.
_Avoid_: Goal, prompt intent

**Plan**:
A committed sequence of Plan Steps fulfilling an Intent within an Execution Session.
_Avoid_: Workflow, DAG, script

**Plan Step**:
One declared unit of progress inside a Plan, tracked through start and completion transitions.
_Avoid_: Subtask, hop, action

**Coordinator**:
An Agent that classifies incoming requests and orchestrates work across Specialists through Delegation.
_Avoid_: Router, orchestrator, manager

**Specialist**:
An Agent responsible for a bounded domain and tool surface, invoked via Delegation or Choreography.
_Avoid_: Worker, sub-agent, child agent

**Capability**:
A typed, declared operation advertised by a Specialist that callers can target directly without prose re-interpretation.
_Avoid_: Skill, endpoint, command

**Deterministic Specialist Path**:
A model-free resolve → apply → confirm execution path for an unambiguous declared Capability, bypassing the model-driven planning loop.
_Avoid_: Fast path, shortcut, bypass

**Delegation**:
Synchronous, request-response invocation of another Agent that preserves the caller's `ContextId` and opens a fresh child `TaskId` per Tool Session.
_Avoid_: Sub-call, RPC, forwarding

**Choreography**:
Asynchronous, event-driven coordination where an Agent emits a typed domain event onto the Host Event Spine and subscribed Specialists react in isolated per-subscriber Tasks, always under the emitter's `ContextId`. Each subscriber receives the event at least once and must tolerate redelivery.
_Avoid_: Flow, pipeline, pub/sub workflow

**Structured Reply**:
A schema-enforced final response returned by an Agent as a first-class runtime outcome.
_Avoid_: Answer, completion, final message

### Provenance, Views & Compaction

**Provenance Log**:
The append-only, hash-chained record of every accepted provenance event (one chain per Context plus a Runner lifecycle chain) that serves as the source of truth. Tamper-evident only up to its last Signed Head.
_Avoid_: Audit log, write-ahead log, journal

**Signed Head**:
A durable cryptographic signature, made by a Runner with signing turned on, attesting that a Provenance Log chain ended in a specific hash at a given sequence position and time.
_Avoid_: Checkpoint, seal, notarization

**Provenance Export**:
A signed file holding the Provenance Log entries of one Context or Task, verifiable offline with only the Runner's public key.
_Avoid_: Bundle, audit report, evidence package

**Provenance Graph**:
The graph of observed runtime facts and causal edges projected from the Provenance Log as the runtime's read model; all reads traverse edges rather than parsing identifier strings.
_Avoid_: Event log, audit table, database

**Canonical History**:
The graph-faithful sequence of observed messages, tool calls, and session steps projected without transient prompt instructions or invented merges.
_Avoid_: Chat history, prompt buffer

**Phase Overlay**:
Transient, phase-specific guidance shown to the model during an execution phase that never enters Canonical History.
_Avoid_: System prompt, preamble

**Context Timeline**:
The complete, unfiltered operator view of every event in a Context across all Agents, including operator-only audit decisions.
_Avoid_: Full log, global history

**Agent Participation View**:
The full durable record of events in a Context where a given Agent is actor or target, excluding sibling Agents' private internals.
_Avoid_: Agent history, full transcript

**Context History View**:
The bounded, prompt-facing projection over an Agent's Participation View, carrying a truncation marker and cursor for lossless pagination.
_Avoid_: Prompt window, context window

**Task View**:
The complete view of a single Task's status, history, and outputs for replay and operator inspection.
_Avoid_: Task status, task log

**Agent Compaction**:
Private, additive summarization of a sealed chronological prefix of one Agent's Participation View to stay within prompt budgets without mutating raw provenance.
_Avoid_: Summarization, history pruning, truncation

**Audit Compaction**:
Operator-only, additive summarization of a complete Context Timeline across all participating Agents, strictly isolated from Agent Compaction and never readable by Agents.
_Avoid_: Global compaction, admin summary

### Events & Grounding (Karakara Gate)

**Host Event Spine**:
The unified, durable ingress-and-dispatch pipeline carrying both external source events and agent-emitted events to subscribed Agents.
_Avoid_: Event bus, message queue, webhook router

**Event Source**:
A Host Tool capability that produces inbound events for the Host Event Spine via polling, webhooks, or agent emission.
_Avoid_: Trigger, webhook, listener

**Subscription**:
A declarative manifest filter specifying which inbound event schemas and sources an Agent accepts.
_Avoid_: Listener, route, hook

**Outbound Contract (`emits`)**:
A declarative manifest allowlist specifying which non-reserved domain event schemas an Agent is permitted to emit.
_Avoid_: Event schema, publisher config

**Dispatch**:
Host delivery of a matched event to a subscribed Agent's non-conversational event handler.
_Avoid_: Webhook call, push, notification

**Karakara Gate**:
Deterministic pre-action grounding enforced by the host before consequential tool calls execute.
_Avoid_: Guardrail, policy engine, validator

**Gate Tier**:
The consequence classification of a tool call governing Karakara Gate enforcement: `Tier 0` (Read), `Tier 1` (low-risk / internal signaling), `Tier 2` (Mutating, requires grounding), and `Tier 3` (Irreversible, requires grounding plus human authorization).
_Avoid_: Risk level, permission level, tool tier

**Parse Artifact**:
A short-lived, task-scoped grounding record produced by the model before a Tier 2 or Tier 3 call, binding the intended action, target, scope, and Postconditions; never inherited across Delegation.
_Avoid_: Grounding plan, approval token, justification

**Sign**:
An evidentiary anchor class inside a Parse Artifact (`symbol`, `index`, `icon`, `verify`, `free`) measuring how tightly a claim is pinned to reality.
_Avoid_: Tag, proof, label

**Trojan Veto**:
A Karakara Gate rule reducing a symbol-only anchor on an ambiguous or flagged node to zero strength unless backed by an `index`, `icon`, or `verify` Sign.
_Avoid_: Symbol block, ambiguity penalty

**Postcondition**:
A falsifiable condition declared in a Parse Artifact stating what must hold after a gated tool call succeeds.
_Avoid_: Assertion, check, expectation
