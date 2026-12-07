/// <reference path="./baml-runtime.d.ts" />
/**
 * Fixture: choreography-subscriber
 * --------------------------------
 * Subscribes to `choreography.probe.v1` by schema version alone, so it is agnostic
 * to who emitted the event.
 *
 * Each dispatch first records a receipt: a `system/discover_tools` call whose query
 * spells out the addressing the host stamped on the request, so runner tests can read
 * what the subscriber actually received from the Context's history, the causation
 * metadata the host stamped on an agent-emitted event included. When the payload
 * carries `holdMs`, the turn is then kept open for at least that long by awaiting host
 * tool sessions (the JS thread is not blocked), so deliveries can overlap in time.
 * A last call, `window`, records when the turn started and ended.
 */
import type {
  DispatchRunContext,
  HostDispatchAck,
  HostInvocation,
  SessionResult,
} from "./baml-runtime";

type ProbePayload = {
  token?: unknown;
  holdMs?: unknown;
};

async function probeHost(host: HostInvocation, query: string): Promise<void> {
  const session = await host.openToolSession("system/discover_tools", {
    reason: "choreography hold",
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

__chat_register({
  run: async (ctx): Promise<SessionResult> => {
    // A chat turn leaves a mark too, so tests can see which Context it was recorded in.
    await probeHost(ctx, `chat token=${ctx.text} turn`);
    return { message: "choreography-subscriber only handles dispatched events" };
  },

  onDispatch: async (ctx: DispatchRunContext): Promise<HostDispatchAck> => {
    const [payload] = extractDispatchMessages<ProbePayload>(ctx.request);
    const token = payload && typeof payload.token === "string" ? payload.token : "";
    const holdMs = payload && typeof payload.holdMs === "number" ? payload.holdMs : 0;
    // `source_kind` / `source_key` travel on the wire but are not in the typed request yet.
    const request = ctx.request as typeof ctx.request & {
      source_kind?: string;
      source_key?: string;
    };
    const stamped = request.metadata || {};
    await probeHost(ctx,
      `receipt token=${token} message_id=${request.message_id} task_id=${request.task_id} ` +
        `context_id=${request.context_id} routing_key=${request.routing_key} ` +
        `source_kind=${request.source_kind} source_key=${request.source_key} ` +
        `hop_count=${stamped.hopCount} emitter=${stamped.emitterAgent} ` +
        `emitter_agent_id=${stamped.emitterAgentId} causation_task=${stamped.causationTaskId} ` +
        `causation_message=${stamped.causationMessageId}`,
    );
    const startedAt = Date.now();
    while (Date.now() - startedAt < holdMs) {
      await probeHost(ctx, `hold token=${token}`);
    }
    await probeHost(ctx, `window token=${token} started_ms=${startedAt} ended_ms=${Date.now()}`);
    return {
      accepted: true,
      detail: `message_type=${ctx.request.message_type} token=${token} held_ms=${
        Date.now() - startedAt
      }`,
    };
  },
});
