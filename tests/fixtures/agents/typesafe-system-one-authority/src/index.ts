/// <reference path="./baml-runtime.d.ts" />
import type {
  HostInvocation,
  SystemOneInput,
  SystemOneOutput,
  ToolOutcome,
  ToolStep,
} from "./baml-runtime";

export async function exerciseSystemOneContract(
  host: HostInvocation,
  input: SystemOneInput,
): Promise<SystemOneOutput | null> {
  const toolSession = await host.openToolSession("typesafe/system_one");
  await toolSession.send(input);
  const step: ToolStep<SystemOneOutput> = await toolSession.continue();

  switch (step.status) {
    case "streaming":
      return step.output;
    case "suspended":
      return step.output;
    case "done":
      return step.output;
    case "error": {
      const {
        kind,
        message,
        retryable,
        disposition,
        code,
        hint,
        retry_after_ms,
      } = step.error;
      void [
        kind,
        message,
        retryable,
        disposition,
        code,
        hint,
        retry_after_ms,
      ];
      return null;
    }
  }
}

export async function exerciseSystemOneOneShot(
  host: HostInvocation,
  input: SystemOneInput,
): Promise<SystemOneOutput | null> {
  const outcome: ToolOutcome<SystemOneOutput> = await host.invokeTool(
    "typesafe/system_one",
    input,
  );

  switch (outcome.status) {
    case "done":
      return outcome.result;
    case "error": {
      const {
        kind,
        message,
        retryable,
        disposition,
        code,
        hint,
        retry_after_ms,
      } = outcome.error;
      void [
        kind,
        message,
        retryable,
        disposition,
        code,
        hint,
        retry_after_ms,
      ];
      return null;
    }
  }
}
