// Fixture: BAML tool streaming. FSM phase instructions injected by codegen.
function ChooseCalcTool(
  user_message: string,
  session_context: SessionContext?,
) -> SupportCalculateSessionPlan {
  client: DefaultClient()
  prompt: `
    Evaluate this calculation: ${user_message}
  `
}

// Streaming variant for JS invoke/stream tests.
function ChooseCalcToolStream(
  user_message: string,
  conversation_transcript: string?,
  tool_schema_prelude: string?,
) -> string {
  client: DefaultClient()
  prompt: `Archive refs: \`@N\` names a visible tool-result handle, not its content. Read archive content with SearchRead or PageRead before relying on it; \`@N:L\` / \`@N:L1-L2\` address lines inside an archive.
History refs: \`#N\` numbers lines in Session history.

${if let _prelude: string = tool_schema_prelude { `
Tool and operation types:
${_prelude}

` } else { "" }}
${if let _transcript: string = conversation_transcript { `
Session history:
${_transcript}
` } else { "" }}
Current step instructions:

The user says: ${user_message}
    Reply briefly with one word: OK
    ${user_message}

${ctx.output_format()}

Return exactly one output matching the schema below. Do not add extra text before or after it.
`
}

function DefaultClient() -> ai.Client {
  ai.clients.Retry.new(
    inner = openai.OpenRouterClient.new(
      model = env.BAML_TEST_MODEL.get() ?? "openai/gpt-4o-mini",
      api_key = env.OPENROUTER_API_KEY,
    ),
    max_attempts = 3,
  )
}
