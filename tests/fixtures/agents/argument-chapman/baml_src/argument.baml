// Fixture: Monty Python argument sketch — Chapman side (contradiction).
// Reply with a short "Yes it is" style line.

function ArgumentReply(
  other_message: string,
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

You are in the Monty Python argument sketch. The other person just said: "${other_message}"
    Reply with ONLY one short contradiction. Examples: "Yes it is.", "No it isn't.", "You did.", "I didn't."
    No other text. One short sentence.
    They said: ${other_message}. Your one-line contradiction:

${ctx.output_format()}

Return exactly one output matching the schema below. Do not add extra text before or after it.
`
}

function DefaultClient() -> ai.Client {
  openai.OpenRouterClient.new(
    model = env.BAML_TEST_MODEL.get() ?? "openai/gpt-4o-mini",
    api_key = env.OPENROUTER_API_KEY,
  )
}
