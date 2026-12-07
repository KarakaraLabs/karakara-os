/// <reference path="./baml-runtime.d.ts" />
import type { HostInvocation, JsonValue } from "./baml-runtime";

async function useStaticTool(host: HostInvocation): Promise<void> {
  const session = await host.openToolSession("system/callback");
  await session.send({ op: "cancel", sourceKey: "mixed-origin" });
  await session.finish();
}

async function useExternalTool(host: HostInvocation): Promise<void> {
  const session = await host.openToolSession("external/echo");
  await session.send({ message: "hello", detail: { value: "detail" } });
  const step = await session.continue();
  if (step.status === "error") {
    throw new Error(step.error.message);
  }
  if (step.status === "done") {
    const output = step.output;
    void output;
  }
  await session.finish();
}

async function useTypedMcpTool(host: HostInvocation): Promise<void> {
  const session = await host.openToolSession("mcp/typed");
  await session.send({ query: "hello" });
  await session.finish();
}

async function useOpaqueMcpTool(host: HostInvocation): Promise<void> {
  const payload: JsonValue = { arbitrary: true };
  const session = await host.openToolSession("mcp/opaque");
  await session.send(payload);
  await session.finish();
}

export async function useMixedOriginTools(host: HostInvocation): Promise<void> {
  await useStaticTool(host);
  await useExternalTool(host);
  await useTypedMcpTool(host);
  await useOpaqueMcpTool(host);
}
