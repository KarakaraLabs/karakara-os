/// One-hop planner for the session-tool-eval loop: returns a **standard** structured plan
/// with exactly one step. The step’s `sub_message` holds a JSON line describing the next
/// tool-session op (Open / Send / SearchRead / PageRead / Finish) for `test/synthetic_session_eval`.
function PlanSessionToolEvalStep(
  objective: string,
  conversation_transcript: string?,
  tool_schema_prelude: string?,
) -> StandardStructuredPlan {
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

Output ONLY one JSON object matching StandardStructuredPlan. No prose. No markdown.

    User objective (seed): ${objective}

    Fill the schema as follows:
    - intent_description: one sentence — the overall eval goal.
    - objective: one sentence — what this single hop should accomplish.
    - plan_steps: **exactly one** StandardAgentPlanStep, the next operation only.

    That step MUST use:
      agent_package: "test/synthetic_session_eval"
      sub_message: a single-line JSON string (valid JSON object) with:
        - "op": one of "Open", "Send", "SearchRead", "PageRead", "Finish"
        - optional "initial_input": object (use on Open when needed)
        - optional "input": object (Send / SearchRead / PageRead payloads)

    Example sub_message values:
      {"op":"Open","initial_input":{}}
      {"op":"Send","input":{"retrieve_ref":null}}
      {"op":"PageRead","input":{"retrieve_ref":"ref:1"}}
      {"op":"Finish"}

    Strategy (reflect in your fields and JSON):
    - Reach goal_id = non_trivial_scope_cache_goal via explicit session reads.
    - Use projection progression: summary → identity → detail before Finish.
    - Minimise wasted reads: once you have data at one projection level, advance to the next.

    The allowed ops and current session state are implied by session history below.
    Read the history to determine what has already been done, then emit the single next step.

${ctx.output_format()}

Return exactly one \`StandardStructuredPlan\` JSON object.
Do not add text before or after the JSON object.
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
