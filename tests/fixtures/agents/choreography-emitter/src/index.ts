/// <reference path="./baml-runtime.d.ts" />
/**
 * Fixture: choreography-emitter
 * -----------------------------
 * Emits one typed domain event through `system/emit_event` from deterministic
 * TypeScript (no LLM) and reports what the host returned.
 *
 * Trigger: `emit <schemaVersion> <token> [holdMs]`. `token` and `holdMs` travel in
 * the event payload; `holdMs` asks the subscriber fixture to keep its turn open.
 */
import type { SessionResult } from "./baml-runtime";

type EmitCommand = {
  schemaVersion: string;
  token: string;
  holdMs: number;
};

function parseEmitCommand(text: string | undefined): EmitCommand | null {
  const match = /^emit\s+(\S+)\s+([A-Za-z0-9_-]+)(?:\s+(\d+))?$/.exec((text || "").trim());
  if (!match) return null;
  return {
    schemaVersion: match[1],
    token: match[2],
    holdMs: match[3] ? Number(match[3]) : 0,
  };
}

async function emitEvent(command: EmitCommand): Promise<string> {
  const session = await openToolSession("system/emit_event");
  try {
    await session.send({
      schemaVersion: command.schemaVersion,
      payload: { token: command.token, holdMs: command.holdMs },
    });
    for (let step = 0; step < 8; step += 1) {
      const next = await session.continue();
      if (next.status === "streaming") continue;
      if (next.status === "error") {
        throw new Error(next.error.message || "system/emit_event returned error status");
      }
      await session.finish();
      if (!next.output) {
        throw new Error("system/emit_event returned no output");
      }
      return `emitted eventId=${next.output.eventId} enqueued=${next.output.enqueued}`;
    }
    throw new Error("system/emit_event exceeded continue step budget");
  } catch (error) {
    try {
      await session.abort(error instanceof Error ? error.message : String(error));
    } catch {
      // Ignore abort failures while already handling the upstream error.
    }
    throw error;
  }
}

__chat_register({
  run: async (ctx): Promise<SessionResult> => {
    const command = parseEmitCommand(ctx.text);
    if (!command) {
      return { message: "choreography-emitter expects: emit <schemaVersion> <token> [holdMs]" };
    }
    try {
      return { message: await emitEvent(command) };
    } catch (error) {
      return {
        message: `emit failed: ${error instanceof Error ? error.message : String(error)}`,
      };
    }
  },
});
