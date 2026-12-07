/// <reference path="./baml-runtime.d.ts" />
/**
 * Fixture: choreography-emitter
 * -----------------------------
 * Drives the choreography host tools from deterministic TypeScript (no LLM) and
 * reports what the host returned.
 *
 * `emit <schemaVersion> <token> [holdMs] [topic=<topic>] [dedupe=<key>] [reject=<ms>]
 * [fail=<ms>] [hop=<n>]` emits one typed domain event through `system/emit_event`. `token` and
 * `holdMs` travel in the event payload; `holdMs` asks the subscriber fixtures to keep
 * their turn open. `topic` is URI-decoded, so a test can send one the host must refuse
 * (`a%20b`). `reject` and `fail` ask `choreography-flaky-subscriber` to reject or throw
 * for that many milliseconds from now; the payload carries the resulting deadline.
 * `hop` adds a `hopCount` to the tool input, which the host must not take over.
 *
 * `discover <agentPackage>` reads one agent's card through `system/discover_agents`
 * and reports the `emits` and subscriptions it declares.
 *
 * The manifest subscribes to every agent-emitted event, this agent's own included.
 * The host must never dispatch those back to their emitter. `onDispatch` accepts, so
 * a self-delivery that did happen shows up as an accepted host dispatch to this agent.
 *
 * A dispatched `choreography.pong.v1` is answered with a `choreography.ping.v1`, which
 * `choreography-relay` answers with another pong: a cycle only the host can end.
 */
import type {
  DispatchRunContext,
  HostDispatchAck,
  HostInvocation,
  SessionResult,
} from "./baml-runtime";

type EmitCommand = {
  schemaVersion: string;
  token: string;
  holdMs: number;
  topic?: string;
  dedupeKey?: string;
  rejectUntilMs?: number;
  failUntilMs?: number;
  hopCount?: number;
};

function parseEmitCommand(text: string): EmitCommand | null {
  const match =
    /^emit\s+(\S+)\s+([A-Za-z0-9_-]+)(?:\s+(\d+))?((?:\s+(?:topic|dedupe|reject|fail|hop)=\S+)*)$/.exec(
      text,
    );
  if (!match) return null;
  const command: EmitCommand = {
    schemaVersion: match[1],
    token: match[2],
    holdMs: match[3] ? Number(match[3]) : 0,
  };
  for (const option of match[4].trim().split(/\s+/).filter(Boolean)) {
    const separator = option.indexOf("=");
    const value = option.slice(separator + 1);
    switch (option.slice(0, separator)) {
      case "topic":
        command.topic = decodeURIComponent(value);
        break;
      case "reject":
        command.rejectUntilMs = Date.now() + Number(value);
        break;
      case "fail":
        command.failUntilMs = Date.now() + Number(value);
        break;
      case "hop":
        command.hopCount = Number(value);
        break;
      default:
        command.dedupeKey = value;
    }
  }
  return command;
}

/** Send one input to a one-request host tool and return its terminal output. */
async function callHostTool<Output>(
  host: HostInvocation,
  toolName: "system/emit_event" | "system/discover_agents",
  input: Record<string, unknown>,
): Promise<Output> {
  const session = await host.openToolSession(toolName);
  try {
    await session.send(input as never);
    for (let step = 0; step < 8; step += 1) {
      const next = await session.continue();
      if (next.status === "streaming") continue;
      if (next.status === "error") {
        throw new Error(next.error.message || `${toolName} returned error status`);
      }
      await session.finish();
      if (!next.output) {
        throw new Error(`${toolName} returned no output`);
      }
      return next.output as Output;
    }
    throw new Error(`${toolName} exceeded continue step budget`);
  } catch (error) {
    try {
      await session.abort(error instanceof Error ? error.message : String(error));
    } catch {
      // Ignore abort failures while already handling the upstream error.
    }
    throw error;
  }
}

async function emitEvent(host: HostInvocation, command: EmitCommand): Promise<string> {
  const payload: Record<string, unknown> = { token: command.token, holdMs: command.holdMs };
  if (command.rejectUntilMs !== undefined) payload.rejectUntilMs = command.rejectUntilMs;
  if (command.failUntilMs !== undefined) payload.failUntilMs = command.failUntilMs;
  const input: Record<string, unknown> = { schemaVersion: command.schemaVersion, payload };
  if (command.topic !== undefined) input.topic = command.topic;
  if (command.dedupeKey !== undefined) input.dedupeKey = command.dedupeKey;
  if (command.hopCount !== undefined) input.hopCount = command.hopCount;
  const output = await callHostTool<{ eventId: string; enqueued: boolean }>(
    host,
    "system/emit_event",
    input,
  );
  return `emitted eventId=${output.eventId} enqueued=${output.enqueued}`;
}

type DiscoveredCard = {
  agentPackage: string;
  emits?: string[];
  subscriptions?: { schemaVersions?: string[] }[];
};

async function discoverAgent(host: HostInvocation, agentPackage: string): Promise<string> {
  const output = await callHostTool<{ agents: DiscoveredCard[] }>(host, "system/discover_agents", {
    query: agentPackage,
  });
  const card = output.agents.find((agent) => agent.agentPackage === agentPackage);
  if (!card) {
    return `discovered ${agentPackage} missing`;
  }
  const subscribed = (card.subscriptions || []).flatMap(
    (subscription) => subscription.schemaVersions || [],
  );
  return (
    `discovered ${agentPackage} emits=[${(card.emits || []).join(",")}] ` +
    `subscribes=[${subscribed.join(",")}]`
  );
}

__chat_register({
  run: async (ctx): Promise<SessionResult> => {
    const text = (ctx.text || "").trim();
    const discover = /^discover\s+(\S+)$/.exec(text);
    if (discover) {
      try {
        return { message: await discoverAgent(ctx, discover[1]) };
      } catch (error) {
        return {
          message: `discover failed: ${error instanceof Error ? error.message : String(error)}`,
        };
      }
    }
    try {
      const command = parseEmitCommand(text);
      if (!command) {
        return {
          message:
            "choreography-emitter expects: emit <schemaVersion> <token> [holdMs] " +
            "[topic=<topic>] [dedupe=<key>] [reject=<ms>] [fail=<ms>] [hop=<n>] | " +
            "discover <agentPackage>",
        };
      }
      return { message: await emitEvent(ctx, command) };
    } catch (error) {
      return {
        message: `emit failed: ${error instanceof Error ? error.message : String(error)}`,
      };
    }
  },

  onDispatch: async (ctx: DispatchRunContext): Promise<HostDispatchAck> => {
    if (ctx.request.message_type === "choreography.pong.v1") {
      const [payload] = extractDispatchMessages<{ token?: unknown }>(ctx.request);
      const token = payload && typeof payload.token === "string" ? payload.token : "";
      try {
        const reply = await emitEvent(ctx, {
          schemaVersion: "choreography.ping.v1",
          token,
          holdMs: 0,
        });
        return { accepted: true, detail: `pong answered: ${reply}` };
      } catch (error) {
        return {
          accepted: true,
          detail: `pong not answered: ${error instanceof Error ? error.message : String(error)}`,
        };
      }
    }
    return { accepted: true, detail: `dispatched message_id=${ctx.request.message_id}` };
  },
});
