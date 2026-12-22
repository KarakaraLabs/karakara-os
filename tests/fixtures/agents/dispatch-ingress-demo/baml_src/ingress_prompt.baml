class IngressUnitSeen {
  kind "seen"
  unit_label string @description("Short label for the lifecycle unit inferred from Session history.")
}

class IngressNotRelevant {
  kind "not_relevant"
  reason string
}

function ClassifyIngressUnit(
  conversation_transcript: string?,
  tool_schema_prelude: string?,
) -> IngressUnitSeen | IngressNotRelevant {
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

You classify a single host ingress work unit (one lifecycle record slice already in Session history).
    Return seen with a short unit_label when the history describes a ClickUp lifecycle task row.
    Return not_relevant only when the history has no ClickUp task content.

${ctx.output_format()}

Return exactly one JSON object.
Select the object shape with discriminator \`kind\`:
- \`kind: "seen"\` -> IngressUnitSeen
- \`kind: "not_relevant"\` -> IngressNotRelevant
Set \`kind\` exactly. Do not mix fields from different object shapes.
Do not add text before or after the JSON object.
`
}

function DefaultClient() -> ai.Client {
  openai.OpenRouterClient.new(
    model = env.BAML_TEST_MODEL.get() ?? "openai/gpt-4o-mini",
    api_key = env.OPENROUTER_API_KEY,
  )
}
