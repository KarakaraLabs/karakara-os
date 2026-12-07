/// <reference path="./baml-runtime.d.ts" />
/**
 * Fixture: choreography-relay
 * ---------------------------
 * The middle hop of an event chain. Each dispatched event is answered with another
 * one, emitted from inside a `withTask` unit:
 *
 * - `choreography.chain.v1` is answered with `choreography.probe.v1`, which the
 *   subscriber fixtures handle, so a chain emitter → relay → subscriber is three agents.
 * - `choreography.ping.v1` is answered with `choreography.pong.v1`, which
 *   `choreography-emitter` answers with another ping: a cycle only the host can end.
 *
 * A token starting with `oneshot` is answered through the host's one-shot tool
 * execution instead of a tool session: the path a tool call chosen by the model takes.
 *
 * Every dispatch ends with a `relay` mark: a `system/discover_tools` call, made from
 * the unit, whose query carries the `hopCount` the host stamped on the delivered event,
 * the dispatch Task, the unit's Task, and either the id of the event the relay emitted
 * or the error the host refused it with.
 */
import type {
  DispatchRunContext,
  HostDispatchAck,
  HostInvocation,
  SessionResult,
} from "./baml-runtime";

const ANSWERS: Record<string, string> = {
  "choreography.chain.v1": "choreography.probe.v1",
  "choreography.ping.v1": "choreography.pong.v1",
};

async function probeHost(host: HostInvocation, query: string): Promise<void> {
  const session = await host.openToolSession("system/discover_tools", {
    reason: "choreography relay",
  });
  try {
    await session.send({ query, limit: 1 });
    for (let step = 0; step < 8; step += 1) {
      const next = await session.continue();
      if (next.status === "streaming") continue;
      break;
    }
    await session.finish();
  } catch (error) {
    try {
      await session.abort(error instanceof Error ? error.message : String(error));
    } catch {
      // Ignore abort failures while already handling the upstream error.
    }
    throw error;
  }
}

/** Emit one event and return its id; throws with the host's message when it is refused. */
async function emitEvent(
  host: HostInvocation,
  schemaVersion: string,
  payload: Record<string, unknown>,
): Promise<string> {
  const session = await host.openToolSession("system/emit_event");
  try {
    await session.send({ schemaVersion, payload } as never);
    for (let step = 0; step < 8; step += 1) {
      const next = await session.continue();
      if (next.status === "streaming") continue;
      if (next.status === "error") {
        throw new Error(next.error.message || "system/emit_event returned error status");
      }
      await session.finish();
      const output = next.output as { eventId?: string } | undefined;
      if (!output?.eventId) {
        throw new Error("system/emit_event returned no event id");
      }
      return output.eventId;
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

type OneShotInvoke = (inv: unknown, tool: string, argsJson: string) => Promise<unknown>;

/** As `emitEvent`, through the one-shot execution a model's tool call goes through. */
async function emitEventOneShot(
  host: HostInvocation,
  schemaVersion: string,
  payload: Record<string, unknown>,
): Promise<string> {
  const invoke = (globalThis as unknown as { __tool_invoke: OneShotInvoke }).__tool_invoke;
  const inv = (host as unknown as { __inv: unknown }).__inv;
  const raw = await invoke(inv, "system/emit_event", JSON.stringify({ schemaVersion, payload }));
  const output = (typeof raw === "string" ? JSON.parse(raw) : raw) as { eventId?: string };
  if (!output?.eventId) {
    throw new Error("system/emit_event returned no event id");
  }
  return output.eventId;
}

__chat_register({
  run: async (): Promise<SessionResult> => {
    return { message: "choreography-relay only handles dispatched events" };
  },

  onDispatch: async (ctx: DispatchRunContext): Promise<HostDispatchAck> => {
    const [payload] = extractDispatchMessages<{ token?: unknown }>(ctx.request);
    const token = payload && typeof payload.token === "string" ? payload.token : "";
    const hopCount = ctx.request.metadata?.hopCount;
    const answer = ANSWERS[ctx.request.message_type];
    if (!answer) {
      return { accepted: false, detail: `no answer to ${ctx.request.message_type}` };
    }
    const outcome = await ctx.withTask(
      { unitKey: `relay:${ctx.request.message_id}`, records: [{ token }] },
      async (unit) => {
        let emitted: string;
        try {
          const emit = token.startsWith("oneshot") ? emitEventOneShot : emitEvent;
          emitted = `emitted=${await emit(unit, answer, { token, holdMs: 0 })}`;
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          // One whitespace-free field, so the mark stays space-separated.
          emitted = `error=${message.replace(/\s+/g, "_")}`;
        }
        await probeHost(
          unit,
          `relay token=${token} hop_count=${hopCount} task_id=${ctx.request.task_id} ` +
            `unit_task_id=${unit.taskId} ${emitted}`,
        );
        return emitted;
      },
    );
    return { accepted: true, detail: `token=${token} ${outcome}` };
  },
});
