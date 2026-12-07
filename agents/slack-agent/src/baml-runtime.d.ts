/**
 * BAML runtime TypeScript declarations.
 * Auto-generated from BAML runtime IR — do not edit manually.
 * Use these types and function declarations in your agent code (e.g. index.ts).
 */

/** Types for BAML function arguments and return values (classes, enums, aliases). */

export interface AgentCardDto {
  name: string;
  version: string;
  contentHash?: string | null;
  repositoryVersion?: number | null;
  agentPackage: string;
  tools: string[];
  description?: string | null;
  capabilities: string[];
  tags?: string[];
  subscriptions?: AgentEventSubscriptionDto[];
  emits?: string[];
  [key: string]: JsonValue | undefined;
}

export interface AgentEventSubscriptionDto {
  schemaVersions?: string[];
  sourceKinds?: string[];
  sourceKeys?: string[];
  sourceKeyPrefixes?: string[];
  [key: string]: JsonValue | undefined;
}

export interface ArchivePageReadInput { archive_ref: string;
offset: number | null;
limit: number | null;
 }

export interface ArchiveSearchReadInput { archive_ref: string;
grep: string;
offset: number | null;
limit: number | null;
 }

export interface ConversationChunk {
  message?: ConversationMessage | null;
  task?: string | null;
  statusUpdate?: string | null;
  artifactUpdate?: string | null;
  [key: string]: JsonValue | undefined;
}

export interface ConversationMessage {
  role?: string | null;
  parts: ConversationPart[];
  [key: string]: JsonValue | undefined;
}

export interface ConversationPart {
  text?: string | null;
  data?: JsonValue | null;
  raw?: string | null;
  url?: string | null;
  filename?: string | null;
  mediaType?: string | null;
  [key: string]: JsonValue | undefined;
}

export interface DiscoverAgentsNextOutput {
  agents: AgentCardDto[];
  done: boolean;
  historyContext?: HistoryContextV1 | null;
  [key: string]: JsonValue | undefined;
}

export interface DiscoverAgentsOpenInput {
  reason?: string | null;
  [key: string]: JsonValue | undefined;
}

export interface DiscoverAgentsSendInput {
  query?: string | null;
  requiredCapabilities?: string[] | null;
  requiredSchemaVersions?: string[] | null;
  requiredSourceKinds?: string[] | null;
  limit?: number | null;
  offset?: number | null;
  [key: string]: JsonValue | undefined;
}

export interface DiscoverToolsNextOutput {
  tools: ToolDiscoveryRecordDto[];
  done: boolean;
  historyContext?: HistoryContextV1 | null;
  [key: string]: JsonValue | undefined;
}

export interface DiscoverToolsOpenInput {
  reason?: string | null;
  [key: string]: JsonValue | undefined;
}

export interface DiscoverToolsSendInput {
  query?: string | null;
  limit?: number | null;
  [key: string]: JsonValue | undefined;
}

export interface GetConversationHistoryInput {
  channel_id: string;
  cursor?: string | null;
  limit?: number | null;
  oldest?: string | null;
  latest?: string | null;
  inclusive?: boolean | null;
  order?: SlackHistoryOrder | null;
  resolve_users?: SlackUserResolutionMode | null;
  auth?: SlackAuthPreference | null;
}

export interface GetThreadRepliesInput {
  channel_id: string;
  thread_ts: string;
  cursor?: string | null;
  limit?: number | null;
  oldest?: string | null;
  latest?: string | null;
  inclusive?: boolean | null;
  order?: SlackHistoryOrder | null;
  resolve_users?: SlackUserResolutionMode | null;
  auth?: SlackAuthPreference | null;
}

export type HistoryContextSessionOp = "SearchRead" | "PageRead";

export type HistoryContextStatus = "done" | "streaming" | "suspended" | "error";

export interface HistoryContextV1 {
  hop: number;
  op: HistoryContextSessionOp;
  status: HistoryContextStatus;
  truncated?: boolean;
  cursor?: string | null;
  payload?: Record<string, JsonValue> | null;
  [key: string]: JsonValue | undefined;
}

export type InternalA2aCompletion = "DONE" | "COMPLETED" | "FAILED" | "CANCELED" | "REJECTED" | "INPUT_REQUIRED" | "AUTH_REQUIRED";

export interface InternalA2aNextOutput {
  chunks: ConversationChunk[];
  completion?: InternalA2aCompletion | null;
  historyContext?: HistoryContextV1 | null;
  [key: string]: JsonValue | undefined;
}

export interface InternalA2aOpenInput {
  target: InternalA2aTarget;
  [key: string]: JsonValue | undefined;
}

export interface InternalA2aSendInput {
  parts: ConversationPart[];
  [key: string]: JsonValue | undefined;
}

export interface InternalA2aTarget {
  agent_package: string;
  [key: string]: JsonValue | undefined;
}

export interface ListConversationsInput {
  kinds: SlackConversationKind[];
  cursor?: string | null;
  limit?: number | null;
  exclude_archived?: boolean | null;
  include_num_members?: boolean | null;
  auth?: SlackAuthPreference | null;
}

export interface NeedClarification { kind: "clarify";
question: string;
 }

export interface NotRelevant { kind: "not_relevant";
reason: string;
 }

export interface ReadOnlyResponse { message: string;
next_step: string | null;
 }

export interface ResolveUsersInput {
  user_ids: string[];
  auth?: SlackAuthPreference | null;
}

export interface SearchMessagesInput {
  query: string;
  count?: number | null;
  page?: number | null;
  sort?: SlackSearchSort | null;
  direction?: SlackSearchDirection | null;
  resolve_users?: SlackUserResolutionMode | null;
  auth?: SlackAuthPreference | null;
}

export type SlackAuthPreference = "auto" | "bot" | "user";

export type SlackConversationKind = "public_channel" | "private_channel" | "im" | "mpim";

export interface SlackConversationSummary {
  id: string;
  name?: string | null;
  kind: SlackConversationKind;
  is_archived: boolean;
  is_member?: boolean | null;
  num_members?: number | null;
  [key: string]: JsonValue | undefined;
}

export type SlackHistoryOrder = "latest_first" | "oldest_first";

export type SlackInput = GetThreadRepliesInput | GetConversationHistoryInput | SearchMessagesInput | ResolveUsersInput | ListConversationsInput;

export interface SlackIntent { kind: "intent";
intent: string;
 }

export interface SlackMessageSummary {
  channel_id: string;
  ts: string;
  thread_ts?: string | null;
  user_id?: string | null;
  user_name?: string | null;
  text: string;
  subtype?: string | null;
  source_ref: string;
  permalink?: string | null;
  [key: string]: JsonValue | undefined;
}

export interface SlackOutput {
  conversations?: SlackConversationSummary[];
  messages?: SlackMessageSummary[];
  users?: SlackUserSummary[];
  next_cursor?: string | null;
  has_more: boolean;
  sources?: SlackSource[];
  message: string;
  [key: string]: JsonValue | undefined;
}

export interface SlackPlanStep { agent_package: string;
sub_message: string;
 }

export type SlackSearchDirection = "asc" | "desc";

export type SlackSearchSort = "score" | "timestamp";

export interface SlackSource {
  kind: SlackSourceKind;
  reference: string;
  permalink?: string | null;
  channel_id?: string | null;
  message_ts?: string | null;
  thread_ts?: string | null;
  [key: string]: JsonValue | undefined;
}

export type SlackSourceKind = "conversation" | "message" | "thread_reply" | "search_match" | "user";

export interface SlackStructuredPlan { intent_description: string;
objective: string;
plan_steps: SlackPlanStep[];
 }

export type SlackUserResolutionMode = "none" | "resolve_users";

export interface SlackUserSummary {
  id: string;
  name?: string | null;
  display_name?: string | null;
  real_name?: string | null;
  is_bot: boolean;
  is_deleted: boolean;
  email?: string | null;
  [key: string]: JsonValue | undefined;
}

export interface SupportSlackAbortStep { op: "Abort";
 }

export interface SupportSlackFinishStep { op: "Finish";
 }

export interface SupportSlackOpenStep { op: "Open";
tool_name: "support/slack";
 }

export interface SupportSlackPageReadStep { op: "PageRead";
input: ArchivePageReadInput;
 }

export interface SupportSlackSearchReadStep { op: "SearchRead";
input: ArchiveSearchReadInput;
 }

export interface SupportSlackSendStep { op: "Send";
tool_name: "support/slack";
input: GetThreadRepliesInput | GetConversationHistoryInput | SearchMessagesInput | ResolveUsersInput | ListConversationsInput;
 }

export interface SupportSlackSessionPlan { step: SupportSlackOpenStep | SupportSlackSendStep | SupportSlackSearchReadStep | SupportSlackPageReadStep | SupportSlackFinishStep | SupportSlackAbortStep;
 }

export interface ToolDiscoveryRecordDto {
  name: string;
  bundle: string;
  description: string;
  tags: string[];
  eventSources?: string[];
  [key: string]: JsonValue | undefined;
}


/** BAML functions: call these through the invocation your entrypoint receives (e.g. await ctx.baml.MyFunction(args)), so the call belongs to that invocation. */

export interface BamlFunctions {

ChooseSlackAction(args: { goal: string; step_description: string }): Promise<ReadOnlyResponse | SupportSlackSessionPlan>;

InferSlackIntent(args: Record<string, never>): Promise<NeedClarification | NotRelevant | SlackIntent>;

PlanSlackWork(args: { intent: string }): Promise<SlackStructuredPlan>;

ReactToSlackResults(args: { goal: string; user_message: string }): Promise<StructuredReply>;

}

/** Runtime interaction API: A2A task FSM (message-first, typestate rails). */

/**
 * A2A task-only FSM API (message-first).
 *
 * This is the canonical interface for A2A task flows in TypeScript.
 * It intentionally models legal task/session transitions in the type system
 * so invalid transition wiring fails at compile-time.
 */
export type A2aTaskState =
    | "TASK_STATE_SUBMITTED"
    | "TASK_STATE_WORKING"
    | "TASK_STATE_INPUT_REQUIRED"
    | "TASK_STATE_AUTH_REQUIRED"
    | "TASK_STATE_COMPLETED"
    | "TASK_STATE_FAILED"
    | "TASK_STATE_CANCELED"
    | "TASK_STATE_REJECTED";
export type A2aNonTerminalTaskState =
    | "TASK_STATE_SUBMITTED"
    | "TASK_STATE_WORKING"
    | "TASK_STATE_INPUT_REQUIRED"
    | "TASK_STATE_AUTH_REQUIRED";
export type A2aTerminalTaskState =
    | "TASK_STATE_COMPLETED"
    | "TASK_STATE_FAILED"
    | "TASK_STATE_CANCELED"
    | "TASK_STATE_REJECTED";
export type A2aNextStates<S extends A2aTaskState> =
    S extends "TASK_STATE_SUBMITTED"
        ? "TASK_STATE_WORKING" | "TASK_STATE_COMPLETED" | "TASK_STATE_FAILED" | "TASK_STATE_CANCELED" | "TASK_STATE_REJECTED" | "TASK_STATE_INPUT_REQUIRED" | "TASK_STATE_AUTH_REQUIRED"
    : S extends "TASK_STATE_WORKING"
        ? "TASK_STATE_INPUT_REQUIRED" | "TASK_STATE_AUTH_REQUIRED" | "TASK_STATE_COMPLETED" | "TASK_STATE_FAILED" | "TASK_STATE_CANCELED" | "TASK_STATE_REJECTED"
    : S extends "TASK_STATE_INPUT_REQUIRED"
        ? "TASK_STATE_WORKING" | "TASK_STATE_CANCELED" | "TASK_STATE_REJECTED"
    : S extends "TASK_STATE_AUTH_REQUIRED"
        ? "TASK_STATE_WORKING" | "TASK_STATE_CANCELED" | "TASK_STATE_REJECTED"
    : never;
export interface A2aTaskContext<S extends A2aTaskState> {
    taskId: string;
    contextId?: string;
    state: S;
}
export interface A2aTaskView<S extends A2aTaskState = A2aTaskState> extends A2aTaskContext<S> {}
export interface A2aActiveTask<S extends A2aNonTerminalTaskState> extends A2aTaskView<S> {
    onStatus<N extends A2aNextStates<S>>(expected: N, handler: (task: A2aActiveTask<N>) => Promise<void> | void): A2aActiveTask<S>;
    cancel(): Promise<A2aTerminalTask<"TASK_STATE_CANCELED">>;
}
export interface A2aTerminalTask<S extends A2aTerminalTaskState> extends A2aTaskView<S> {}
export interface A2aStateDispatcher<S extends A2aNonTerminalTaskState> {
    on<N extends A2aNextStates<S>>(state: N, handler: (ctx: A2aTaskContext<N>) => Promise<void> | void): A2aStateDispatcher<S>;
}
export type JsonPrimitive = string | number | boolean | null;
export type JsonObject = { [key: string]: JsonValue };
export type JsonArray = JsonValue[];
export type JsonValue = JsonPrimitive | JsonObject | JsonArray;
/** A chunk emitted via `host.yield`. Must be a JSON-serializable object following A2A wire format. */
export type YieldChunk =
  | { message: { parts: Part[]; role?: string; [key: string]: JsonValue | undefined }; [key: string]: JsonValue | undefined }
  | { task: { id?: string; contextId?: string; status?: { state?: A2aTaskState; [key: string]: JsonValue | undefined }; [key: string]: JsonValue | undefined }; [key: string]: JsonValue | undefined }
  | { statusUpdate: JsonObject; [key: string]: JsonValue | undefined }
  | { artifactUpdate: JsonObject; [key: string]: JsonValue | undefined }
  | { final: boolean; [key: string]: JsonValue | undefined }
  | JsonObject;
export type A2aMessageEvent<S extends A2aTaskState = A2aTaskState> =
    | { kind: "assistantMessage"; text: string; task: A2aTaskView<S> }
    | { kind: "statusChanged"; from?: A2aTaskState; to: S; task: A2aTaskView<S> }
    | { kind: "artifactPublished"; task: A2aTaskView<S>; artifact: JsonValue; append?: boolean; lastChunk?: boolean }
    | { kind: "completed"; task: A2aTerminalTask<Extract<S, A2aTerminalTaskState>> }
    | { kind: "failed"; task: A2aTerminalTask<Extract<S, A2aTerminalTaskState>>; error: ToolFailure };
/**
 * Session typestate rails:
 * - AwaitingInput: only send/abort are legal
 * - Streaming: event consumption + finish/abort
 * - Closed: terminal state, no further operations
 */
export interface A2aSessionAwaitingInput<I> {
    sessionId: string;
    send(input: I): Promise<A2aSessionStreaming<"TASK_STATE_SUBMITTED">>;
    abort(reason?: string): Promise<A2aSessionClosed>;
}
export interface A2aSessionStreaming<S extends A2aTaskState> {
    sessionId: string;
    events(): AsyncIterable<A2aMessageEvent<S | A2aNextStates<S>>>;
    dispatch(task: A2aActiveTask<Extract<S, A2aNonTerminalTaskState>>): A2aStateDispatcher<Extract<S, A2aNonTerminalTaskState>>;
    finish(): Promise<A2aSessionClosed>;
    abort(reason?: string): Promise<A2aSessionClosed>;
}
export interface A2aSessionClosed {
    sessionId: string;
    closed: true;
}
/**
 * Intent/Plan protocol rails (breaking contract):
 * 1) submitIntent(...)
 * 2) submitPlan(...)
 * 3) execute and complete steps with strict evidence references
 *
 * Agent code is an **adversarial** trust boundary: it must not supply sensitive identifiers (e.g. message UUIDs).
 * The Rust host binds execution-session lineage from the **invocation scope only**; it is not part of this
 * TypeScript contract and any `derivedFromMessageIds` in JSON is ignored.
 * `supersession` accepts replaced|refined and snake_case/camelCase aliases (see host parser).
 *
 * **Planning ids are not global provenance identifiers:** `intentId`, `planId`, and per-step `stepId`
 * are task-scoped **aliases** (often agent-chosen or LLM slugs). The host derives canonical graph
 * entity ids by compounding them with the active task scope — never treat these strings as durable
 * global keys.
 */
export interface IntentSubmission {
    intentId: string;
    description: string;
    /** Citation refs grounding this intent — pass the \`citations\` field from the BAML planning function's return value. #N = session history lines, @N = archive refs. Optional. */
    citations?: string[];
    supersession?: "replaced" | "refined";
}
/** One row in `submitPlan.steps`. Use **either** `stepId` (idiomatic TS) **or** `step_id` (BAML-shaped); the host deserializes both, plus `dependsOn` / `depends_on`. */
export type PlanStepSubmission =
    | {
          stepId: string;
          description: string;
          order: number;
          dependsOn?: string[];
          depends_on?: string[];
      }
    | {
          step_id: string;
          description: string;
          order: number;
          dependsOn?: string[];
          depends_on?: string[];
      };
export interface PlanSubmission {
    intentId: string;
    planId: string;
    steps: PlanStepSubmission[];
    supersession?: "replaced" | "refined";
}
export interface A2aExecutionSessionAwaitIntent {
    sessionId: string;
    submitIntent(intent: IntentSubmission): Promise<A2aExecutionSessionAwaitPlan>;
    abort(reason?: string): Promise<A2aSessionClosed>;
}
export interface A2aExecutionSessionAwaitPlan {
    sessionId: string;
    submitPlan(plan: PlanSubmission): Promise<A2aExecutionSessionExecutable>;
    abort(reason?: string): Promise<A2aSessionClosed>;
}
export interface A2aExecutionSessionExecutable {
    sessionId: string;
    /** citations are optional plan-step refs recorded on the step transition. */
    startStep(stepId: string, citations?: string[]): Promise<void>;
    completeStep(stepId: string, citations?: string[]): Promise<void>;
    finish(): Promise<A2aSessionClosed>;
    abort(reason?: string): Promise<A2aSessionClosed>;
}
/**
 * Bootstrap-generated: handler types. Incoming message (parts only; IDs/context are host-managed).
 * Session lifecycle: host invokes onChatMessage(message, host); agent uses session(message, host).run(...) to run work and emit outcomes.
 */
export interface Part { text?: string; data?: JsonValue; [key: string]: JsonValue | undefined; }
export interface Message {
  parts: Part[];
  /** First text part. Present on messages from awaitInput(); for the initial message use session(message, host).text(). */
  text?(): string;
}
export type ChatMessage = Message;
/** Media type for a structured reply data part. */
export type ReplyMediaType = "text/plain" | "text/markdown" | "application/json" | "text/csv";
/** A prose text part of a structured reply. */
export interface TextPart { type: "text"; text: string; }
/** A structured data part of a structured reply (e.g. JSON, CSV). */
export interface DataPart { type: "data"; data: string; media_type: ReplyMediaType; }
/** One part of a structured reply: text or typed data. */
export type ReplyPart = TextPart | DataPart;
/**
 * Structured reply from a synthesis function.
 * Contains ordered reply parts.
 */
export interface StructuredReply {
  parts: ReplyPart[];
}
/**
 * Result shape for session.run() callback. Return { message } on success (runtime emits message and completed);
 * return { error } on failure (runtime emits failed with that error). No need to call emit helpers yourself.
 */
export type SessionResult = { message: string } | { message: StructuredReply } | { error: string };
/**
 * Emitter passed into run(emit => ...) for intermediate emissions (working message, artifact, status).
 * Use when you need to stream artifacts or status before returning the final SessionResult.
 */
export interface SessionEmitter {
  /** Emit a working message (task state remains WORKING). Accepts plain string or StructuredReply. */
  message(content: string | StructuredReply): void;
  /** Emit an artifact chunk (append/lastChunk optional). */
  artifact(artifact: JsonValue, append?: boolean, lastChunk?: boolean): void;
  /** Emit a status transition (e.g. TASK_STATE_WORKING). */
  statusChanged(to: A2aTaskState): void;
  /**
   * Suspend this flow until the next message for the same task/context arrives.
   * Runtime emits TASK_STATE_INPUT_REQUIRED before suspension. Optional prompt is attached to that status.
   */
  awaitInput(prompt?: string): Promise<ChatMessage>;
}
/**
 * Fluent session builder. Entrypoint for agent logic: session(message, host).run(async () => ...).
 * - .text() returns the first text part of the message (no manual extraction).
 * - .run(fn) runs fn(); if it returns { message }, runtime emits that and completed; if { error }, runtime emits failed.
 * - .run(emit => fn(emit)) receives an emitter for intermediate message/artifact/status and await-input suspension.
 * - .onCompleted / .onFailed are optional side-effect callbacks; emission is always done by the runtime.
 */
export interface SessionBuilder {
  /** First text part of the message; use for BAML/tool args. Defaults to "" if missing. */
  text(): string;
  /** Optional: called with the success message before the runtime emits completed. */
  onCompleted(fn: (message: string) => void): SessionBuilder;
  /** Optional: called with the error string before the runtime emits failed. */
  onFailed(fn: (error: string) => void): SessionBuilder;
  /**
   * Run async work. Return { message } to succeed (runtime emits message + completed);
   * return { error } to fail (runtime emits failed). Rejected promise is treated as { error: err.message }.
   * Overload: run(emit => ...) receives SessionEmitter for intermediate emissions.
   */
  run(fn: (emit: SessionEmitter) => Promise<SessionResult>): Promise<void>;
  run(fn: () => Promise<SessionResult>): Promise<void>;
}
/**
 * BAML functions of this agent, bound to one invocation (`ctx.baml.MyFunction(args)`).
 * Members are generated per agent.
 */
export interface BamlFunctions {}
/**
 * Host calls that belong to one invocation of this agent: a chat turn, a dispatch,
 * a `withTask` unit, or a JS tool call. The host passes it to every entrypoint, and it
 * is the only way to reach the host: tool sessions, one-shot tools, BAML functions and
 * execution sessions are recorded under this invocation's Context and Task. Pass it on
 * to your own helpers. Tool and step-executor members are generated per agent.
 */
export interface HostInvocation {
  /** BAML functions, run under this invocation. */
  readonly baml: BamlFunctions;
  /** Emit a stream chunk following A2A wire format on this invocation's stream. */
  yield(chunk: YieldChunk): void;
  /** Open an execution session (intent, plan, steps) for this invocation's Task. */
  openA2aExecutionSession(): Promise<A2aExecutionSessionAwaitIntent>;
}
/**
 * Context passed to the run entrypoint when using __chat_register({ run }).
 * The real entrypoint is run(ctx): you receive text, message, emit and the host calls of
 * this invocation; return SessionResult.
 */
export interface RunContext extends HostInvocation {
  /** First text part of the message (same as session(message, host).text()). */
  text: string;
  /** Inbound message (parts, optional .text() from awaitInput). */
  message: ChatMessage;
  /** Emitter for working message, artifact, awaitInput; use when you need to stream or suspend. */
  emit: SessionEmitter;
}
/** Host-to-agent deterministic dispatch request (non-conversational workloads). */
export interface HostDispatchRequest {
  /** Stable route label for the receiving entrypoint (e.g. "slack:intake"). */
  routing_key: string;
  /** Message family / schema identifier for the payload batch. */
  message_type: string;
  /** Opaque payloads delivered to the agent. */
  messages: JsonObject[];
  /** Optional existing context to continue under. */
  context_id?: string | null;
  /** Optional existing task to continue under. */
  task_id?: string | null;
  /** Optional caller-supplied message id for provenance continuity. */
  message_id?: string | null;
  /** Optional transport metadata for the receiving agent. */
  metadata?: JsonObject | null;
}
/** Buffered acknowledgement for deterministic host delivery. */
export interface HostDispatchAck {
  /** True when the receiving agent accepted the delivery. */
  accepted: boolean;
  /** Optional operator-facing detail string. */
  detail?: string | null;
}
/** Parsed `host.source-records.v1` batch from `dispatch.messages[0]`. */
export interface HostSourceRecordsBatch {
  schema_version: string;
  records: JsonObject[];
  source?: JsonObject;
  emitted_at_unix?: number;
  project?: JsonObject;
}
export interface DispatchScopeIds {
  readonly contextId?: string;
  readonly taskId?: string;
  readonly messageId?: string;
}
export interface DispatchWorkUnit {
  readonly unitKey: string;
  readonly records: JsonObject[];
}
/** One `withTask` unit: its own invocation, so its host calls belong to the unit's Task. */
export interface DispatchUnitContext extends DispatchScopeIds, HostInvocation {
  readonly unitKey: string;
  readonly unitHistoryRef: '#1';
}
export interface DispatchRunContext extends DispatchScopeIds, HostInvocation {
  readonly request: HostDispatchRequest;
  readonly batch: HostSourceRecordsBatch;
  readonly pollHistoryRef: '#1';
  withTask<R>(
    unit: DispatchWorkUnit,
    fn: (unit: DispatchUnitContext) => Promise<R>,
  ): Promise<R>;
}
export interface DispatchSession {
  run(fn: (ctx: DispatchRunContext) => Promise<HostDispatchAck>): Promise<HostDispatchAck>;
}
/** Agent contract: register this; host invokes onChatMessage per message. */
export interface BamlAgent {
  /** Optional: run(ctx) is the entrypoint; runtime wraps it into onChatMessage. Prefer this over onChatMessage. */
  run?(ctx: RunContext): Promise<SessionResult>;
  /** Optional: raw handler when run is not used. */
  onChatMessage?(message: ChatMessage, host: HostInvocation): Promise<void>;
  /** Optional: dispatch ingress handler (`ctx` from `dispatch(request, host).run`). */
  onDispatch?(ctx: DispatchRunContext): Promise<HostDispatchAck>;
  /** JS tools; `host` is the invocation the tool was called from. */
  tools?: Record<string, (args: JsonObject, host: HostInvocation) => Promise<JsonValue>>;
}
declare global {
  /** Minimal console interface matching the QuickJS sandbox polyfill (log, info, warn, error, debug). */
  var console: {
    log(...args: unknown[]): void;
    info(...args: unknown[]): void;
    warn(...args: unknown[]): void;
    error(...args: unknown[]): void;
    debug(...args: unknown[]): void;
  };
  /**
   * Global alias for incoming chat messages in agent entrypoints.
   * This keeps bootstrap/index.ts ergonomic without local type shims.
   */
  type ChatMessage = Message;
  /**
   * First text part of a message. Use for any ChatMessage (e.g. from awaitInput).
   * For the initial message you can also use session(message, host).text().
   */
  function messageText(message: ChatMessage | null | undefined): string;
  /**
   * Start a session for this message. Use the returned builder to get .text(), then .run(async () => ...).
   * Legal transitions and emission are handled by the runtime; you only return success or error from run().
   */
  function session(message: ChatMessage | null | undefined, host: HostInvocation): SessionBuilder;
  function __chat_register(agent: BamlAgent): void;
  function openA2aTaskSession<I = Record<string, unknown>>(token: string): Promise<A2aSessionAwaitingInput<I>>;
  /**
   * Extract typed messages from a HostDispatchRequest.
   * Returns the messages array cast to T[]; each element's schema matches message_type.
   */
  function extractDispatchMessages<T = JsonObject>(request: HostDispatchRequest): T[];
  /** Parse `host.source-records.v1` batch from dispatch `messages[0]`, or null. */
  function parseHostSourceRecordsBatch(request: HostDispatchRequest): HostSourceRecordsBatch | null;
  /** Host dispatch DSL: `dispatch(request, host).run(ctx => …)`. */
  function dispatch(request: HostDispatchRequest, host: HostInvocation): DispatchSession;
}
export type ErrorDisposition =
    | "host_retriable"
    | "llm_correctable"
    | "inform_and_continue"
    | "fatal";
export type ToolFailureKind =
    | "InvalidInput"
    | "ExecutionFailed"
    | "NotAuthorized"
    | "RateLimited"
    | "Cancelled"
    | "Unknown";
export interface ToolFailure {
    kind: ToolFailureKind;
    message: string;
    retryable: boolean;
    disposition: ErrorDisposition;
    code: string;
    hint: string | null;
    retry_after_ms: number | null;
}

/** Tool catalog and imperative tool-session API (schema-graph derived). */

export type ToolName =
  | "support/slack"
  | "system/discover_agents"
  | "system/discover_tools"
  | "system/internal_a2a";

export interface ToolInputMap {
  "support/slack": SlackInput;
  "system/discover_agents": DiscoverAgentsSendInput;
  "system/discover_tools": DiscoverToolsSendInput;
  "system/internal_a2a": InternalA2aSendInput;
}

export interface ToolOutputMap {
  "support/slack": SlackOutput;
  "system/discover_agents": DiscoverAgentsNextOutput;
  "system/discover_tools": DiscoverToolsNextOutput;
  "system/internal_a2a": InternalA2aNextOutput;
}

export interface ToolOpenInputMap {
  "support/slack": Record<string, never>;
  "system/discover_agents": DiscoverAgentsOpenInput;
  "system/discover_tools": DiscoverToolsOpenInput;
  "system/internal_a2a": InternalA2aOpenInput;
}

export type ToolInput<T extends ToolName> = ToolInputMap[T];
export type ToolOutput<T extends ToolName> = ToolOutputMap[T];
export type ToolOpenInput<T extends ToolName> = ToolOpenInputMap[T];

export type ToolWithRequiredOpenInput =
  | "system/internal_a2a";

export type ToolOpenArgs<T extends ToolName> =
  T extends ToolWithRequiredOpenInput
    ? [openInput: ToolOpenInput<T>]
    : [openInput?: ToolOpenInput<T>];

export type OneShotToolName =
  | "support/slack";

export type ToolOutcome<O> =
  | { status: "done"; result: O }
  | { status: "error"; error: ToolFailure };

export interface HostInvocation {
  invokeTool<T extends OneShotToolName>(
    toolName: T,
    input: ToolInput<T>
  ): Promise<ToolOutcome<ToolOutput<T>>>;
}

export type ToolSessionPhase =
  | "Open"
  | "Send"
  | "Continue"
  | "Finish"
  | "Abort";

export type ToolReadInput<I> =
  I extends readonly unknown[]
    ? Record<string, never>
    : I extends object
      ? Partial<I>
      : Record<string, never>;

export type ToolStep<O> =
  | { status: "streaming"; output: O }
  | { status: "suspended"; output: O }
  | { status: "done"; output: O | null }
  | { status: "error"; error: ToolFailure };

export interface ToolSession<I, O> {
  sessionId: string;
  phase(): ToolSessionPhase;
  send(input: I): Promise<void>;
  continue(readInput?: ToolReadInput<I>): Promise<ToolStep<O>>;
  finish(): Promise<void>;
  abort(reason?: string): Promise<void>;
}

export interface HostInvocation {
  openToolSession<T extends ToolName>(
    toolName: T,
    ...args: ToolOpenArgs<T>
  ): Promise<ToolSession<ToolInput<T>, ToolOutput<T>>>;
}

/** Generated Step Executor bindings (function -> typed step-executor args/result). */

export type StepExecutorFunctionName = "ChooseSlackAction" | "ChooseSlackAction__active__support_slack" | "ChooseSlackAction__consume__support_slack" | "ChooseSlackAction__entry";

export interface SessionContext {
    contract_version: "session_context_v5";
    session_open: boolean;
    status: "awaiting_open" | "just_opened" | "result_ready" | "done";
    last_step_op?: "open" | "send" | "duplicate_send" | "read" | "finish" | "abort";
    last_step_status?: "open" | "done" | "duplicate" | "finished" | "aborted";
    last_archive_ref?: string;
    last_output_header?: string;
    last_completion?: string;
    last_receipt?: { archive_ref: string; tool_name: string; action_identity: string; line_count: number; byte_count: number; size_display: string; completion: string; search_hints?: string[] };
    archives?: Array<{ archive_ref: string; header: string }>;
}

/** Last archive read op for this hop (`StepExecutorStateInput.history_context`); distinct from tool-session `SessionStepOp` in Rust provenance. */

export type HistoryContextSessionOp = "SearchRead" | "PageRead";

export type HistoryContextStatus = "done" | "streaming" | "suspended" | "error";

export interface HistoryContext {
    hop: number;
    op: HistoryContextSessionOp;
    status: HistoryContextStatus;
    truncated: boolean;
    cursor: string | null;
    payload: Record<string, unknown> | null;
}

export interface StepExecutorStateInput {
    session_context?: SessionContext | null;
    history_context?: HistoryContext | null;
}

export interface StepExecutorRunOptions {
    max_steps?: number;
    onInputRequired?: (prompt: string) => Promise<ChatMessage>;
}

export interface StepPlanRecovery {
    code: string;
    disposition: ErrorDisposition;
    mistake: string;
    invariant: string;
    fix_steps?: string[];
}

export type StepExecutorRunEnvelope<R = unknown> = { outcome: "completed", last: R, steps: R[], session_context: SessionContext, selected_tool: string | null } | { outcome: "agent_correctable", recovery: StepPlanRecovery } | { outcome: "fatal", message: string, code?: string | null };

/**
 * Result of runGeneratedStepExecutor: discriminated envelope (`outcome`).
 * On `completed`, fields match the former flat telemetry shape.
 * `agent_correctable` carries structured recovery — not a thrown JS error.
 * User-facing replies are still SessionResult.message from the chat handler.
 */

export type StepExecutorRunResult<R = unknown> = StepExecutorRunEnvelope<R>;

export interface StepExecutorFunctionMap {
  ChooseSlackAction: { args: Parameters<BamlFunctions["ChooseSlackAction"]>[0] & StepExecutorStateInput; result: Awaited<ReturnType<BamlFunctions["ChooseSlackAction"]>>; };
  ChooseSlackAction__active__support_slack: { args: Parameters<BamlFunctions["ChooseSlackAction__active__support_slack"]>[0] & StepExecutorStateInput; result: Awaited<ReturnType<BamlFunctions["ChooseSlackAction__active__support_slack"]>>; };
  ChooseSlackAction__consume__support_slack: { args: Parameters<BamlFunctions["ChooseSlackAction__consume__support_slack"]>[0] & StepExecutorStateInput; result: Awaited<ReturnType<BamlFunctions["ChooseSlackAction__consume__support_slack"]>>; };
  ChooseSlackAction__entry: { args: Parameters<BamlFunctions["ChooseSlackAction__entry"]>[0] & StepExecutorStateInput; result: Awaited<ReturnType<BamlFunctions["ChooseSlackAction__entry"]>>; };
}

export interface HostInvocation {
  runGeneratedStepExecutor<F extends StepExecutorFunctionName>(
    stepExecutor: F,
    args: Omit<StepExecutorFunctionMap[F]["args"], keyof StepExecutorStateInput>,
    options?: StepExecutorRunOptions
  ): Promise<StepExecutorRunEnvelope<StepExecutorFunctionMap[F]["result"]>>;
}
