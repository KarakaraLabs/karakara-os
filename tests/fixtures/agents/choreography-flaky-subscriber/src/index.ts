/// <reference path="./baml-runtime.d.ts" />
/**
 * Fixture: choreography-flaky-subscriber
 * --------------------------------------
 * A second subscriber to `choreography.probe.v1`, beside `choreography-subscriber`,
 * that turns a dispatch down on demand so runner tests can watch the host retry it.
 *
 * The payload decides the outcome, so the fixture keeps no state and behaves the same
 * after a runner restart: until the wall clock passes `rejectUntilMs` the dispatch is
 * rejected (`accepted: false`), until it passes `failUntilMs` the handler throws, and
 * otherwise the dispatch is accepted after holding the turn open for `holdMs`.
 *
 * Every attempt first records a `flaky-receipt`, and every accepted one ends with a
 * `flaky-window`: `system/discover_tools` calls whose query carries the outcome, the
 * `task_id` the host handed over and the time the turn was open.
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
  rejectUntilMs?: unknown;
  failUntilMs?: unknown;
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

function numberField(value: unknown): number {
  return typeof value === "number" ? value : 0;
}

__chat_register({
  run: async (): Promise<SessionResult> => {
    return { message: "choreography-flaky-subscriber only handles dispatched events" };
  },

  onDispatch: async (ctx: DispatchRunContext): Promise<HostDispatchAck> => {
    const [payload] = extractDispatchMessages<ProbePayload>(ctx.request);
    const token = payload && typeof payload.token === "string" ? payload.token : "";
    const holdMs = numberField(payload?.holdMs);
    const startedAt = Date.now();
    const outcome =
      startedAt < numberField(payload?.rejectUntilMs)
        ? "reject"
        : startedAt < numberField(payload?.failUntilMs)
          ? "fail"
          : "accept";
    await probeHost(ctx,
      `flaky-receipt token=${token} outcome=${outcome} task_id=${ctx.request.task_id}`,
    );
    if (outcome === "reject") {
      return { accepted: false, detail: `token=${token} rejected on demand` };
    }
    if (outcome === "fail") {
      throw new Error(`token=${token} failed on demand`);
    }
    while (Date.now() - startedAt < holdMs) {
      await probeHost(ctx, `hold token=${token}`);
    }
    await probeHost(ctx, `flaky-window token=${token} started_ms=${startedAt} ended_ms=${Date.now()}`);
    return { accepted: true, detail: `token=${token} held_ms=${Date.now() - startedAt}` };
  },
});
