/// <reference path="./baml-runtime.d.ts" />
/**
 * Fixture: choreography-emitter
 * -----------------------------
 * Drives the choreography host tools from deterministic TypeScript (no LLM) and
 * reports what the host returned.
 *
 * `emit <schemaVersion> <token> [holdMs] [topic=<topic>] [dedupe=<key>]` emits one
 * typed domain event through `system/emit_event`. `token` and `holdMs` travel in the
 * event payload; `holdMs` asks the subscriber fixture to keep its turn open. `topic`
 * is URI-decoded, so a test can send one the host must refuse (`a%20b`).
 *
 * `discover <agentPackage>` reads one agent's card through `system/discover_agents`
 * and reports the `emits` and subscriptions it declares.
 */
import type { SessionResult } from "./baml-runtime";

type EmitCommand = {
  schemaVersion: string;
  token: string;
  holdMs: number;
  topic?: string;
  dedupeKey?: string;
};

function parseEmitCommand(text: string): EmitCommand | null {
  const match =
    /^emit\s+(\S+)\s+([A-Za-z0-9_-]+)(?:\s+(\d+))?((?:\s+(?:topic|dedupe)=\S+)*)$/.exec(text);
  if (!match) return null;
  const command: EmitCommand = {
    schemaVersion: match[1],
    token: match[2],
    holdMs: match[3] ? Number(match[3]) : 0,
  };
  for (const option of match[4].trim().split(/\s+/).filter(Boolean)) {
    const separator = option.indexOf("=");
    const value = option.slice(separator + 1);
    if (option.slice(0, separator) === "topic") {
      command.topic = decodeURIComponent(value);
    } else {
      command.dedupeKey = value;
    }
  }
  return command;
}

/** Send one input to a one-request host tool and return its terminal output. */
async function callHostTool<Output>(
  toolName: "system/emit_event" | "system/discover_agents",
  input: Record<string, unknown>,
): Promise<Output> {
  const session = await openToolSession(toolName);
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

async function emitEvent(command: EmitCommand): Promise<string> {
  const input: Record<string, unknown> = {
    schemaVersion: command.schemaVersion,
    payload: { token: command.token, holdMs: command.holdMs },
  };
  if (command.topic !== undefined) input.topic = command.topic;
  if (command.dedupeKey !== undefined) input.dedupeKey = command.dedupeKey;
  const output = await callHostTool<{ eventId: string; enqueued: boolean }>(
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

async function discoverAgent(agentPackage: string): Promise<string> {
  const output = await callHostTool<{ agents: DiscoveredCard[] }>("system/discover_agents", {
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
        return { message: await discoverAgent(discover[1]) };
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
            "[topic=<topic>] [dedupe=<key>] | discover <agentPackage>",
        };
      }
      return { message: await emitEvent(command) };
    } catch (error) {
      return {
        message: `emit failed: ${error instanceof Error ? error.message : String(error)}`,
      };
    }
  },
});
