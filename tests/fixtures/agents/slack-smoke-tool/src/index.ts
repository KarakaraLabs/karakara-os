/// <reference path="./baml-runtime.d.ts" />
import type { HostInvocation, ToolInput, ToolOutput, ToolSession } from "./baml-runtime";

function isObject(value: unknown): value is Record<string, unknown> {
  return value != null && typeof value === "object";
}

function countConversations(output: unknown): number {
  if (!isObject(output)) return 0;
  const conversations = output.conversations;
  return Array.isArray(conversations) ? conversations.length : 0;
}

async function onChatMessage(message: ChatMessage, host: HostInvocation): Promise<void> {
  const s = session(message, host);
  await s.run(async () => {
    let toolSession: ToolSession<
      ToolInput<"support/slack">,
      ToolOutput<"support/slack">
    > | null = null;
    try {
      toolSession = await host.openToolSession("support/slack");
      await toolSession.send({
        kinds: ["public_channel"],
        limit: 5,
      });
      const next = await toolSession.continue();
      await toolSession.finish();
      toolSession = null;
      const output = "output" in next && isObject(next.output) ? next.output : next;
      const count = countConversations(output);
      return { message: `Slack smoke fixture fetched ${count} conversation(s).` };
    } catch (error) {
      if (toolSession) {
        try {
          await toolSession.abort(error instanceof Error ? error.message : String(error));
        } catch {
          // Ignore abort failure on error path.
        }
      }
      return {
        message: `Slack smoke fixture encountered an error: ${
          error instanceof Error ? error.message : String(error)
        }`,
      };
    }
  });
}

__chat_register({ onChatMessage });
