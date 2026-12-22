function RespondDeployHealthConsumer(
  user_message: string,
  conversation_transcript: string?,
  tool_schema_prelude: string?,
) -> StructuredReply {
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

You are a concise assistant. Answer the user clearly and directly.
    Return StructuredReply JSON exactly.

    ${user_message}

${ctx.output_format()}

Return exactly one \`StructuredReply\` JSON object.
If \`parts[]\` is present, choose each item with discriminator \`type\`:
- \`type: "text"\` -> TextPart
- \`type: "data"\` -> DataPart
Set \`type\` exactly for each \`parts[]\` item.
Do not add text before or after the JSON object.
`
}

function DefaultClient() -> ai.Client {
  openai.OpenRouterClient.new(
    model = "openai/gpt-4o-mini",
    api_key = env.OPENROUTER_API_KEY,
  )
}
