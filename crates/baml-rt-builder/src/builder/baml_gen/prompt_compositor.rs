// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Single owner of canonical model-facing prompt order (BAML v1 backtick templates).
//!
//! Callers describe the **shape** they want — authored non-FSM, unified-primary phase, or
//! tool-session phase (entry / active) — and the compositor emits a `String` whose opening is
//! byte-identical across every shape so OpenAI prefix-cache hits across all prompts in an
//! agent package. No caller pushes prefix / transcript / output-format strings by hand.

use baml_rt_tools::{
    CONVERSATION_TRANSCRIPT_TAG, SESSION_STEP_STABLE_PREFIX_BAML, TOOL_SCHEMA_PRELUDE_TAG,
};

use super::prompt_normalize::AuthorBodySanitizer;

#[derive(Clone, Copy)]
pub(crate) struct StablePrefixSpec;

pub(crate) enum OutputContractSpec<'a> {
    OutputFormat,
    Text(&'a str),
}

pub(crate) struct PostHistorySpec<'a> {
    pub task_body: &'a str,
    pub output_contract: OutputContractSpec<'a>,
    pub selection_hint: &'a str,
    pub phase_policy: Option<&'a str>,
    pub render_archive_receipt: bool,
}

pub(crate) struct PromptLayout<'a> {
    pub stable_prefix: StablePrefixSpec,
    pub post_history: PostHistorySpec<'a>,
}

/// Spec for tool-session phase executor (`__entry` / `__active__*`) prompts.
pub struct ToolSessionPhaseSpec<'a> {
    /// IR `prompt_template` text **after** [`AuthorBodySanitizer::for_phase_ir`] has cleaned it.
    pub stripped_ir_body: &'a str,
    /// Compact post-history contract that references the legal named return members directly.
    pub output_contract: &'a str,
    /// Generated discriminator / shape hint derived from the narrowed return shape.
    pub selection_hint: &'a str,
    /// Compact state-indexed phase policy rendered after the post-history contract.
    pub phase_policy: &'a str,
}

/// Spec for unified-primary phase executor prompts (`__entry` for unified roots).
pub struct UnifiedPrimaryPhaseSpec<'a> {
    pub stripped_ir_body: &'a str,
    pub output_contract: &'a str,
    pub selection_hint: &'a str,
    /// Compact state-indexed phase policy rendered after the post-history contract.
    pub phase_policy: &'a str,
}

/// Escape plain prose for inclusion inside a BAML v1 backtick prompt template.
pub(crate) fn escape_v1_prompt_prose(text: &str) -> String {
    text.replace('`', r"\`")
}

/// Single domain object — all prompt assembly flows through this. Stateless; methods just emit
/// BAML v1 backtick-template strings according to the canonical segment order.
pub struct PromptCompositor;

impl PromptCompositor {
    /// Return the byte-identical canonical opening (stable archive policy + IR-derived tool
    /// vocabulary + canonical transcript block) shared by every prompt the compositor emits.
    pub fn canonical_opening() -> String {
        let layout = PromptLayout {
            stable_prefix: StablePrefixSpec,
            post_history: PostHistorySpec {
                task_body: "",
                output_contract: OutputContractSpec::OutputFormat,
                selection_hint: "",
                phase_policy: None,
                render_archive_receipt: false,
            },
        };
        let mut out = String::with_capacity(
            SESSION_STEP_STABLE_PREFIX_BAML
                .len()
                .saturating_add(TOOL_SCHEMA_PRELUDE_TAG.len().saturating_mul(4))
                .saturating_add(CONVERSATION_TRANSCRIPT_TAG.len().saturating_mul(4))
                .saturating_add(192),
        );
        push_stable_prefix(&mut out, layout.stable_prefix);
        push_transcript_if_block(&mut out);
        out
    }

    /// Render an authored non-FSM function's `prompt: \`...\`` inner body in canonical order:
    /// stable prefix → transcript if-let block → sanitized author body → output binding line →
    /// generated selection hint. Used by the BAML source rewriter on every authored function
    /// except the IR-inlined parents (session-plan + unified-primary).
    pub fn authored_non_fsm(author_inner: &str, selection_hint: &str) -> String {
        let sanitized = AuthorBodySanitizer::for_authored(author_inner);
        let trimmed = sanitized.trim();
        Self::render_layout(PromptLayout {
            stable_prefix: StablePrefixSpec,
            post_history: PostHistorySpec {
                task_body: trimmed,
                output_contract: OutputContractSpec::OutputFormat,
                selection_hint,
                phase_policy: None,
                render_archive_receipt: false,
            },
        })
    }

    /// Render a tool-session phase executor (`__entry` / `__active__*`) prompt body. Same
    /// opening as authored non-FSM, then the IR task body, a compact type-reference contract,
    /// the generated selection hint, and a compact state-indexed phase policy.
    pub fn tool_session_phase(spec: ToolSessionPhaseSpec<'_>) -> String {
        Self::render_layout(PromptLayout {
            stable_prefix: StablePrefixSpec,
            post_history: PostHistorySpec {
                task_body: spec.stripped_ir_body.trim(),
                output_contract: OutputContractSpec::Text(spec.output_contract),
                selection_hint: spec.selection_hint,
                phase_policy: Some(spec.phase_policy),
                render_archive_receipt: true,
            },
        })
    }

    /// Render a unified-primary phase executor prompt body. Same stable prefix and post-history
    /// schema binding order as tool phases.
    pub fn unified_primary_phase(spec: UnifiedPrimaryPhaseSpec<'_>) -> String {
        Self::render_layout(PromptLayout {
            stable_prefix: StablePrefixSpec,
            post_history: PostHistorySpec {
                task_body: spec.stripped_ir_body.trim(),
                output_contract: OutputContractSpec::Text(spec.output_contract),
                selection_hint: spec.selection_hint,
                phase_policy: Some(spec.phase_policy),
                render_archive_receipt: true,
            },
        })
    }

    fn render_layout(layout: PromptLayout<'_>) -> String {
        let mut out = String::with_capacity(layout.post_history.task_body.len() + 1024);
        push_stable_prefix(&mut out, layout.stable_prefix);
        push_transcript_if_block(&mut out);
        if layout.post_history.render_archive_receipt {
            push_archive_receipt_if_block(&mut out);
        }
        push_task_body(&mut out, layout.post_history.task_body);
        push_output_contract(&mut out, layout.post_history.output_contract);
        push_selection_hint(&mut out, layout.post_history.selection_hint);
        push_phase_policy(&mut out, layout.post_history.phase_policy);
        out
    }
}

fn push_stable_prefix(out: &mut String, _spec: StablePrefixSpec) {
    out.push_str(&escape_v1_prompt_prose(SESSION_STEP_STABLE_PREFIX_BAML));
    push_tool_schema_prelude_if_block(out);
}

const CURRENT_STEP_INSTRUCTIONS_HEADER: &str = "Current step instructions:";

fn push_task_body(out: &mut String, trimmed_body: &str) {
    if !trimmed_body.is_empty() {
        if !trimmed_body.starts_with(CURRENT_STEP_INSTRUCTIONS_HEADER) {
            out.push_str(CURRENT_STEP_INSTRUCTIONS_HEADER);
            out.push_str("\n\n");
        }
        out.push_str(trimmed_body);
        if !trimmed_body.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    }
}

fn push_transcript_if_block(out: &mut String) {
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("${if let _transcript: string = ");
    out.push_str(CONVERSATION_TRANSCRIPT_TAG);
    out.push_str(" { `\nSession history:\n${_transcript}\n` } else { \"\" }}\n");
}

fn push_archive_receipt_if_block(out: &mut String) {
    out.push_str(
        "${if let _sc: SessionContext = session_context { `${if let _receipt: ArchiveReceipt = _sc.last_receipt { `\nCompleted tool result:\n${_receipt.archive_ref} · ${_receipt.tool_name}:${_receipt.action_identity} · ${_receipt.line_count}L · ${_receipt.size_display} · ${_receipt.completion}\nResult body is archived and is not visible yet.\n${if let _hints: string[] = _receipt.search_hints { if (_hints.length() > 0) { `Search hints: ${_hints.join(\", \")}\n` } else { \"\" } } else { \"\" }}Next: SearchRead using this archive ref with a concrete filter, PageRead using this archive ref with a small limit, or finish. Do not repeat the completed Send.\n` } else { \"\" }}${if let _archives: ArchiveLedgerEntry[] = _sc.archives { if (_archives.length() > 0) { `Recent archives:\n${for (let _archive in _archives)}${_archive.archive_ref} · ${_archive.header}\n${endfor}` } else { \"\" } } else { \"\" }}` } else { \"\" }}\n",
    );
}

fn push_output_contract(out: &mut String, contract: OutputContractSpec<'_>) {
    match contract {
        OutputContractSpec::OutputFormat => out.push_str("${ctx.output_format()}\n"),
        OutputContractSpec::Text(text) => {
            let trimmed = text.trim_end();
            if !trimmed.is_empty() {
                out.push_str(&escape_v1_prompt_prose(trimmed));
                out.push('\n');
            }
        }
    }
}

fn push_selection_hint(out: &mut String, selection_hint: &str) {
    if selection_hint.is_empty() {
        return;
    }
    out.push('\n');
    out.push_str(&escape_v1_prompt_prose(selection_hint.trim_end()));
    out.push('\n');
}

fn push_phase_policy(out: &mut String, phase_policy: Option<&str>) {
    if let Some(policy) = phase_policy {
        let trimmed = policy.trim();
        if !trimmed.is_empty() {
            out.push('\n');
            out.push_str(&escape_v1_prompt_prose(trimmed));
            out.push('\n');
        }
    }
}

fn push_tool_schema_prelude_if_block(out: &mut String) {
    out.push_str("${if let _prelude: string = ");
    out.push_str(TOOL_SCHEMA_PRELUDE_TAG);
    out.push_str(" { `\nTool and operation types:\n${_prelude}\n\n` } else { \"\" }}\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_opening_is_byte_identical_across_shapes() {
        let opening = PromptCompositor::canonical_opening();
        let authored = PromptCompositor::authored_non_fsm(
            "Body.",
            "Return exactly one output matching the schema below.\n",
        );
        let tool_session = PromptCompositor::tool_session_phase(ToolSessionPhaseSpec {
            stripped_ir_body: "IR body.",
            output_contract: "Return exactly one JSON object of type `XOpenStep | ArchiveSearchReadStep`.\n",
            selection_hint: "Use `op` as the discriminator: \"Open\" | \"SearchRead\".\nDo not add text before or after the JSON object.\n",
            phase_policy: "Phase policy:\n- Entry excludes Send.\n",
        });
        let unified = PromptCompositor::unified_primary_phase(UnifiedPrimaryPhaseSpec {
            stripped_ir_body: "IR body.",
            output_contract: "Return exactly one JSON object of type `WorkflowPlan | CoordinatorStructuredAskUser`.\n",
            selection_hint: "Choose the matching object type.\nDo not add text before or after the JSON object.\n",
            phase_policy: "Phase policy:\n- Structured only.\n",
        });
        assert!(authored.starts_with(&opening));
        assert!(tool_session.starts_with(&opening));
        assert!(unified.starts_with(&opening));
    }

    #[test]
    fn authored_non_fsm_emits_one_output_format_binding() {
        let s = PromptCompositor::authored_non_fsm(
            "Plan things.",
            "Return exactly one output matching the schema below.\n",
        );
        assert_eq!(s.matches("${ctx.output_format()}").count(), 1);
        assert!(s.contains("Plan things."));
        let hist_pos = s.find("Session history:").expect("history");
        let task_pos = s.find("Plan things.").expect("task");
        assert!(hist_pos < task_pos, "history must precede task body");
    }

    #[test]
    fn tool_session_phase_includes_compact_contract_after_history() {
        let s = PromptCompositor::tool_session_phase(ToolSessionPhaseSpec {
            stripped_ir_body: "IR body.",
            output_contract: "Return exactly one JSON object of type `XOpenStep | ArchiveSearchReadStep`.\n",
            selection_hint: "Use `op` as the discriminator: \"Open\" | \"SearchRead\".\nDo not add text before or after the JSON object.\n",
            phase_policy: "Phase policy:\n- Entry excludes Send.\n",
        });
        assert_eq!(s.matches("${ctx.output_format()}").count(), 0);
        assert!(s.contains(
            r"Return exactly one JSON object of type \`XOpenStep | ArchiveSearchReadStep\`."
        ));
        assert!(s.contains("Phase policy:"));
        assert!(s.contains("Current step instructions:"));
        let hist_pos = s.find("Session history:").expect("history");
        let task_pos = s.find("IR body.").expect("task");
        let contract_pos = s
            .find(r"Return exactly one JSON object of type \`XOpenStep | ArchiveSearchReadStep\`.")
            .expect("contract");
        assert!(hist_pos < task_pos, "history must precede task body");
        assert!(
            task_pos < contract_pos,
            "task body must precede output contract"
        );
    }

    #[test]
    fn tool_session_phase_renders_conditional_bounded_archive_receipt_after_history() {
        let s = PromptCompositor::tool_session_phase(ToolSessionPhaseSpec {
            stripped_ir_body: "IR body.",
            output_contract: "Return one object.\n",
            selection_hint: "Choose the matching object.\n",
            phase_policy: "Phase policy:\n- Consume.\n",
        });
        let history = s.find("Session history:").expect("history");
        let receipt = s.find("Completed tool result:").expect("receipt");
        let task = s.find("IR body.").expect("task");
        assert!(
            history < receipt && receipt < task,
            "receipt placement: {s}"
        );
        assert!(s.contains("_receipt.archive_ref"));
        assert!(s.contains("Result body is archived and is not visible yet."));
        assert!(s.contains("Do not repeat the completed Send."));
        assert!(!s.contains("${session_context}"));
    }

    #[test]
    fn unified_primary_includes_compact_contract_after_history() {
        let s = PromptCompositor::unified_primary_phase(UnifiedPrimaryPhaseSpec {
            stripped_ir_body: "IR body.",
            output_contract: "Return exactly one JSON object of type `WorkflowPlan | CoordinatorStructuredAskUser`.\n",
            selection_hint: "Choose the matching object type.\nDo not add text before or after the JSON object.\n",
            phase_policy: "Phase policy:\n- Structured only.\n",
        });
        assert_eq!(s.matches("${ctx.output_format()}").count(), 0);
        assert!(s.contains("Phase policy:"));
        let hist_pos = s.find("Session history:").expect("history");
        let task_pos = s.find("IR body.").expect("task");
        let contract_pos = s
            .find(
                r"Return exactly one JSON object of type \`WorkflowPlan | CoordinatorStructuredAskUser\`.",
            )
            .expect("contract present");
        assert!(hist_pos < task_pos, "history must precede task body");
        assert!(
            task_pos < contract_pos,
            "task body must precede output contract"
        );
    }
}
