// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Idempotent author-body sanitizer used by both the authored-prompt rewriter and the
//! phase-executor template stripper (BAML v1 backtick templates).
//!
//! Authored BAML files routinely place `${ctx.output_format()}`, conversation-transcript
//! `${if let ... = conversation_transcript { ... } else { "" }}` blocks, or already-injected
//! `tool_schema_prelude` blocks in the middle of a prompt. The compositor needs that text removed
//! before it composes the canonical structure; likewise, generated phase executors need IR text
//! stripped of legacy `Phase: SELECT|ACT|CONTINUE` cues and `[OPEN]`/`[ACT]`/`[CONTINUE]` bracket
//! lines.
//!
//! All strip helpers are pure string transformations and **idempotent**: running them twice
//! produces the same output. That guarantees the rewriter is safe to re-run on already-rewritten
//! files (e.g. when an agent rebuilds without `regen-fixtures`).

use std::sync::LazyLock;

use baml_rt_tools::{LEGACY_SESSION_STEP_STABLE_PREFIX_BAML, SESSION_STEP_STABLE_PREFIX_BAML};
use regex::Regex;

use super::prompt_compositor::escape_v1_prompt_prose;

const AUTHORED_SELECTION_HINT: &str = "Return exactly one output matching the schema below. Do not add extra text before or after it.";
const LEGACY_ARCHIVE_HANDLE_GUIDANCE: &str = "Archive: a `tool: @N` line is a handle, not the body. Read with SearchRead or PageRead before citing line content. Prefer reading an existing @N that could answer the task over another Send to repeat the same ask.";
const LEGACY_OPEN_FIELD_GUIDANCE: &str = "For `op: \"Open\"`, emit `tool_name` as a sibling of `op` in the same JSON object. Do not nest `tool_name` under `input` — `input` is only for Send, SearchRead, and PageRead.";

static EXTRA_BLANK_RUNS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\n{3,}").expect("EXTRA_BLANK_RUNS: fixed \n{3,} pattern"));

static V1_TRANSCRIPT_IF_LET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)\$\{\s*if\s+let\s+[A-Za-z_][A-Za-z0-9_]*\s*:\s*string\s*=\s*conversation_transcript\s*\{.*?\}\s*else\s*\{\s*""\s*\}\s*\}"#,
    )
    .expect("V1_TRANSCRIPT_IF_LET: fixed v1 transcript if-let regex")
});

static V1_PRELUDE_IF_LET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)\$\{\s*if\s+let\s+[A-Za-z_][A-Za-z0-9_]*\s*:\s*string\s*=\s*tool_schema_prelude\s*\{.*?\}\s*else\s*\{\s*""\s*\}\s*\}"#,
    )
    .expect("V1_PRELUDE_IF_LET: fixed v1 prelude if-let regex")
});

static LEGACY_PHASE_CUE_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*Phase:\s*(SELECT|ACT|CONTINUE)\b")
        .expect("LEGACY_PHASE_CUE_LINE: fixed Phase: SELECT|ACT|CONTINUE prefix regex")
});

/// Single owner of the author-body cleanup invariants. Used by:
/// - the universal compositor when wrapping authored non-FSM functions, and
/// - the phase-executor compositor when inlining IR `prompt_template` text.
pub struct AuthorBodySanitizer;

impl AuthorBodySanitizer {
    /// Normalize an authored function's `prompt: \`...\`` inner body so the compositor can place
    /// it in the middle of the canonical skeleton without duplication. Order matters: catalog
    /// stripping runs **first** so a prior canonical block (from a previous build) collapses
    /// before transcript / output_format strips touch it.
    pub fn for_authored(inner: &str) -> String {
        let s = strip_tool_schema_prelude_blocks(inner);
        let s = strip_canonical_archive_prefix_paragraph(&s);
        let s = strip_legacy_archive_guidance_paragraphs(&s);
        let s = strip_authored_selection_hint(&s);
        let s = strip_conversation_transcript_blocks(&s);
        let s = strip_standalone_directive_lines(&s);
        collapse_blank_runs(&s)
    }

    /// Stricter cleanup applied to IR `prompt_template` text inlined into generated phase
    /// executors. Strips author transcript / output_format directives plus legacy bracket /
    /// `Phase: SELECT|ACT|CONTINUE` cues that codegen now owns.
    pub fn for_phase_ir(template: &str) -> String {
        let s = strip_tool_schema_prelude_blocks(template);
        let s = strip_canonical_archive_prefix_paragraph(&s);
        let s = strip_legacy_archive_guidance_paragraphs(&s);
        let s = strip_authored_selection_hint(&s);
        let s = strip_standalone_directive_lines(&s);
        let s = strip_conversation_transcript_blocks(&s);
        let s = strip_legacy_bracket_phase_tag_lines(&s);
        let s = strip_legacy_phase_cue_lines(&s);
        collapse_blank_runs(&s)
    }
}

fn strip_standalone_directive_lines(template: &str) -> String {
    template
        .lines()
        .filter(|line| {
            let t = line.trim_end_matches('\r').trim();
            !is_standalone_output_format_line(t)
                && !is_standalone_conversation_transcript_line(t)
                && !is_standalone_role_directive_line(t)
                && !is_standalone_session_context_line(t)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_standalone_output_format_line(s: &str) -> bool {
    let compact = s.replace(' ', "");
    compact == "${ctx.output_format()}"
}

fn is_standalone_conversation_transcript_line(s: &str) -> bool {
    let compact = s.replace(' ', "");
    compact == "${conversation_transcript}" || compact == "${conversation_transcript??\"\"}"
}

fn is_standalone_role_directive_line(s: &str) -> bool {
    let compact = s.replace(' ', "");
    compact.starts_with("${role(") && compact.ends_with(")}")
}

/// Step-executor FSM wire is injected as a BAML arg; phase prompts must not render it.
fn is_standalone_session_context_line(s: &str) -> bool {
    let compact = s.replace(' ', "");
    compact == "session_context:${session_context}"
}

fn strip_conversation_transcript_blocks(template: &str) -> String {
    V1_TRANSCRIPT_IF_LET.replace_all(template, "").into_owned()
}

fn strip_tool_schema_prelude_blocks(template: &str) -> String {
    V1_PRELUDE_IF_LET.replace_all(template, "").into_owned()
}

fn strip_legacy_bracket_phase_tag_lines(template: &str) -> String {
    template
        .lines()
        .filter(|line| {
            let t = line.trim();
            !t.starts_with("[OPEN]") && !t.starts_with("[ACT]") && !t.starts_with("[CONTINUE]")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn strip_legacy_phase_cue_lines(template: &str) -> String {
    template
        .lines()
        .filter(|line| !LEGACY_PHASE_CUE_LINE.is_match(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Idempotency for repeated rewrites: drop the canonical archive prose paragraph if the body
/// literally starts with it (after leading whitespace). Only the exact canonical prefix is
/// stripped; authored archive prose stays intact.
fn strip_canonical_archive_prefix_paragraph(template: &str) -> String {
    let trimmed_start = template.trim_start_matches(['\r', '\n', ' ', '\t']);
    let escaped_current = escape_v1_prompt_prose(SESSION_STEP_STABLE_PREFIX_BAML);
    let escaped_legacy = escape_v1_prompt_prose(LEGACY_SESSION_STEP_STABLE_PREFIX_BAML);
    if let Some(rest) = trimmed_start
        .strip_prefix(escaped_current.as_str())
        .or_else(|| trimmed_start.strip_prefix(SESSION_STEP_STABLE_PREFIX_BAML))
        .or_else(|| trimmed_start.strip_prefix(escaped_legacy.as_str()))
        .or_else(|| trimmed_start.strip_prefix(LEGACY_SESSION_STEP_STABLE_PREFIX_BAML))
    {
        rest.to_string()
    } else {
        template.to_string()
    }
}

fn strip_legacy_archive_guidance_paragraphs(template: &str) -> String {
    template
        .lines()
        .filter(|line| {
            let unescaped = line.trim().replace(r"\`", "`");
            unescaped != LEGACY_ARCHIVE_HANDLE_GUIDANCE && unescaped != LEGACY_OPEN_FIELD_GUIDANCE
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn strip_authored_selection_hint(template: &str) -> String {
    template
        .lines()
        .filter(|line| {
            let unescaped = line.trim().replace(r"\`", "`");
            unescaped != AUTHORED_SELECTION_HINT && !is_generated_selection_hint_line(&unescaped)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_generated_selection_hint_line(line: &str) -> bool {
    line.starts_with("Return exactly one `")
        || line == "Return exactly one JSON object."
        || line.starts_with("Select the object shape with discriminator `")
        || line == "Choose one object shape:"
        || (line.starts_with("If `") && line.contains("choose each item with discriminator `"))
        || line.starts_with("- `")
        || (line.starts_with("Set `")
            && line.contains("Do not mix fields from different object shapes."))
        || (line.starts_with("Set `") && line.contains("exactly for each `"))
        || line == "Do not mix fields from different object shapes."
        || line == "Do not add text before or after the JSON object."
}

fn collapse_blank_runs(template: &str) -> String {
    EXTRA_BLANK_RUNS.replace_all(template, "\n\n").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn for_authored_strips_standalone_output_format() {
        let s = AuthorBodySanitizer::for_authored("Body.\n\n${ctx.output_format()}\nMore.\n");
        assert!(!s.contains("${ctx.output_format()}"));
        assert!(s.contains("Body."));
        assert!(s.contains("More."));
    }

    #[test]
    fn for_authored_strips_transcript_block() {
        let s = AuthorBodySanitizer::for_authored(
            "Body.\n${if let t: string = conversation_transcript { `Prior:\n${t}` } else { \"\" }}\n",
        );
        assert!(!s.contains("Prior:"));
        assert!(s.contains("Body."));
    }

    #[test]
    fn for_authored_strips_existing_catalog_block() {
        let s = AuthorBodySanitizer::for_authored(
            "${if let p: string = tool_schema_prelude { `Tool and operation types:\n${p}\n\n` } else { \"\" }}\nBody.\n",
        );
        assert!(!s.contains("tool_schema_prelude"));
        assert!(s.contains("Body."));
    }

    #[test]
    fn for_authored_strips_canonical_archive_prefix() {
        let with_prefix = format!(
            "{}Body.\n",
            escape_v1_prompt_prose(SESSION_STEP_STABLE_PREFIX_BAML)
        );
        let s = AuthorBodySanitizer::for_authored(&with_prefix);
        assert!(!s.contains("Archive refs:"));
        assert!(s.contains("Body."));
    }

    #[test]
    fn for_authored_strips_legacy_archive_guidance() {
        let s = AuthorBodySanitizer::for_authored(&format!(
            "{LEGACY_ARCHIVE_HANDLE_GUIDANCE}\n\n{LEGACY_OPEN_FIELD_GUIDANCE}\n\nBody.\n"
        ));
        assert!(!s.contains(LEGACY_ARCHIVE_HANDLE_GUIDANCE));
        assert!(!s.contains(LEGACY_OPEN_FIELD_GUIDANCE));
        assert!(s.contains("Body."));
    }

    #[test]
    fn for_authored_is_idempotent() {
        let once = AuthorBodySanitizer::for_authored("Body.\n");
        let twice = AuthorBodySanitizer::for_authored(&once);
        assert_eq!(once, twice);
    }

    #[test]
    fn for_authored_strips_existing_selection_hint() {
        let s = AuthorBodySanitizer::for_authored(
            "Body.\n\nReturn exactly one output matching the schema below. Do not add extra text before or after it.\n\n",
        );
        assert!(!s.contains(AUTHORED_SELECTION_HINT));
        assert!(s.contains("Body."));
    }

    #[test]
    fn for_authored_strips_generated_tagged_union_hint_block() {
        let s = AuthorBodySanitizer::for_authored(
            r#"Body.
Return exactly one JSON object.
Select the object shape with discriminator \`kind\`:
- \`kind: "ready"\` -> Ready
- \`kind: "meta"\` -> Meta
Set \`kind\` exactly. Do not mix fields from different object shapes.
Do not add text before or after the JSON object.
"#,
        );
        assert!(s.contains("Body."));
        assert!(!s.contains("Select the object shape with discriminator"));
        assert!(!s.contains("Do not add text before or after the JSON object."));
    }

    #[test]
    fn for_phase_ir_strips_legacy_cues_and_brackets() {
        let s = AuthorBodySanitizer::for_phase_ir(
            "Phase: SELECT — pick a tool\n[OPEN] do open\n[ACT] do act\nReal IR text.\n",
        );
        assert!(!s.contains("Phase: SELECT"));
        assert!(!s.contains("[OPEN]"));
        assert!(!s.contains("[ACT]"));
        assert!(s.contains("Real IR text."));
    }

    #[test]
    fn for_phase_ir_strips_standalone_output_format() {
        let s = AuthorBodySanitizer::for_phase_ir("Task.\n${ctx.output_format()}\nMore.\n");
        assert!(!s.contains("${ctx.output_format()}"));
        assert!(s.contains("Task."));
        assert!(s.contains("More."));
    }

    #[test]
    fn for_phase_ir_strips_standalone_session_context_line() {
        let s = AuthorBodySanitizer::for_phase_ir(
            "Task.\n\nsession_context: ${session_context}\n\nMore.\n",
        );
        assert!(!s.contains("session_context:"));
        assert!(s.contains("Task."));
        assert!(s.contains("More."));
    }

    #[test]
    fn for_phase_ir_strips_role_and_output_format_lines() {
        let s = AuthorBodySanitizer::for_phase_ir(
            "Task.\n${ctx.output_format()}\n${role(\"user\")}\n${input}\n",
        );
        assert!(!s.contains("${ctx.output_format()}"));
        assert!(!s.contains("${role(\"user\")}"));
        assert!(s.contains("${input}"));
    }

    #[test]
    fn for_phase_ir_strips_legacy_archive_guidance_and_generated_selection_lines() {
        let s = AuthorBodySanitizer::for_phase_ir(&format!(
            "{LEGACY_ARCHIVE_HANDLE_GUIDANCE}\n\n{LEGACY_OPEN_FIELD_GUIDANCE}\n\nTask.\nReturn exactly one JSON object.\nSelect the object shape with discriminator `kind`:\n- `kind: \"ready\"` -> Ready\nSet `kind` exactly. Do not mix fields from different object shapes.\nDo not add text before or after the JSON object.\n"
        ));
        assert!(!s.contains(LEGACY_ARCHIVE_HANDLE_GUIDANCE));
        assert!(!s.contains(LEGACY_OPEN_FIELD_GUIDANCE));
        assert!(!s.contains("Select the object shape with discriminator"));
        assert!(s.contains("Task."));
    }
}
