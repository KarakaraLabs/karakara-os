// Fixture: Monty Python argument sketch — Cleese side (contradiction).
// Reply with a short "No it isn't" style line. Chat-style prompts; session plan for Chapman is prompt-driven.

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
    Reply with ONLY one short contradiction. Examples: "No it isn't.", "Yes it is.", "I didn't.", "You did."
    No other text. One short sentence.
    They said: ${other_message}. Your one-line contradiction:

${ctx.output_format()}

Return exactly one output matching the schema below. Do not add extra text before or after it.
`
}

// Send Cleese's line to Chapman via internal_a2a. Generated phase executors supply FSM hardness and session history; op shape comes from ${ctx.output_format()} per hop.
function CleeseSendToChapman(
  first_line: string,
  session_context: SessionContext?,
) -> SystemInternalA2aSessionPlan {
  client: DefaultClient()
  prompt: `
    Argue in the style of a Monty Python sketch.

    For Open: set initial_input.target to { agent_package: "argument-chapman" }.

    Cleese line — this is the only text you may send to Chapman on Send (copy it exactly; do not invent substitute sketch lines or alternate wording):
    ${first_line}

    On Send, the message body must be exactly the Cleese line above, character for character. Do not improvise dialogue.

    One round trip only: send Cleese’s line once; when Chapman’s reply appears in session history (or after paging the delegated archive if needed), Finish — do not Send again to Chapman in the same planner turn.

    ${if let sc: SessionContext = session_context { `Current FSM state from the host:
    - status: ${sc.status}
    - session_open: ${sc.session_open}
    - last_step_op: ${sc.last_step_op ?? "none"}
    - last_step_status: ${sc.last_step_status ?? "none"}
    - last_archive_ref: ${sc.last_archive_ref ?? "none"}
    - last_output_header: ${sc.last_output_header ?? "none"}
    - last_completion: ${sc.last_completion ?? "none"}` } else { "" }}

    Deterministic overrides:
    - If status == "just_opened" and last_step_op == "open":
      emit Send. input/message body must be exactly "${first_line}".
      Never emit Finish in this state.
    - If status == "done" and last_step_op == "send":
      emit Finish. The delegated reply has already been returned by Send chunks.
      Do not Send again.
    - If status == "done" and last_step_op == "read":
      emit Finish.
    - If last_completion == "INTERRUPTED":
      emit Abort if Abort is legal.
  `
}

function DefaultClient() -> ai.Client {
  openai.OpenRouterClient.new(
    model = env.BAML_TEST_MODEL.get() ?? "openai/gpt-4o-mini",
    api_key = env.OPENROUTER_API_KEY,
  )
}
