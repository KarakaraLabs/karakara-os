// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Universal authored-prompt rewriter pipeline (BAML v1).
//!
//! Walks every authored `.baml` file under `build_dir/baml_src`, finds top-level function
//! declarations, and — when permitted by the [`PromptRewritePolicy`] — replaces each function's
//! `prompt: \`...\`` body with the canonical structured skeleton from
//! [`crate::builder::baml_gen::PromptCompositor`], ensuring `conversation_transcript: string?`
//! and `tool_schema_prelude: string?` are declared in the function signature.

mod function_scanner;
mod lexer;
pub(crate) mod policy;
mod transform;

use std::{collections::HashMap, fs, path::Path};

use baml_rt_tools::{CONVERSATION_TRANSCRIPT_TAG, TOOL_SCHEMA_PRELUDE_TAG};
use function_scanner::parse_function_declaration;
use lexer::scan_trivia;
pub(crate) use policy::{DefaultPromptRewritePolicy, PromptRewritePolicy};
use transform::{BodyTransformOutcome, transform_function_body};

use crate::builder::{
    baml_gen::GENERATED_BAML_PRELUDE_FILE,
    compiler::atomic_io::atomic_write,
    error::{BamlBuilderError, Result},
    selection_hint::default_selection_hint,
};

/// Aggregate counters returned by [`rewrite_authored_prompts_in_dir`]; useful for build telemetry
/// and for tests asserting that the rewriter touched the expected number of functions.
#[derive(Debug, Default, Clone, Copy)]
pub struct RewriteSummary {
    pub rewritten: usize,
    pub skipped: usize,
    pub no_prompt: usize,
}

impl RewriteSummary {
    fn merge(&mut self, other: RewriteSummary) {
        self.rewritten += other.rewritten;
        self.skipped += other.skipped;
        self.no_prompt += other.no_prompt;
    }
}

/// Walk every authored `.baml` file under `baml_src_build` and rewrite eligible function
/// prompts in place. The generated prelude file (`_baml_runtime.baml`) is excluded.
pub fn rewrite_authored_prompts_in_dir<P: PromptRewritePolicy>(
    baml_src_build: &Path,
    policy: &P,
    selection_hints: &HashMap<String, String>,
) -> Result<RewriteSummary> {
    let mut summary = RewriteSummary::default();
    if !baml_src_build.is_dir() {
        return Ok(summary);
    }
    for entry in fs::read_dir(baml_src_build).map_err(BamlBuilderError::Io)? {
        let entry = entry.map_err(BamlBuilderError::Io)?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".baml") {
            continue;
        }
        if name == GENERATED_BAML_PRELUDE_FILE {
            continue;
        }
        let original = fs::read_to_string(&path).map_err(BamlBuilderError::Io)?;
        let (rewritten, file_summary) = rewrite_baml_source(&original, policy, selection_hints);
        summary.merge(file_summary);
        if rewritten != original {
            atomic_write(&path, rewritten.as_bytes())?;
            tracing::debug!(
                path = %path.display(),
                rewrites = file_summary.rewritten,
                skipped = file_summary.skipped,
                "authored prompt rewriter: file updated"
            );
        }
    }
    Ok(summary)
}

/// Pure string transformation: walk one BAML v1 source body, applying the rewriter to every
/// function declaration the policy admits. Returns the new file text plus per-file summary.
pub(crate) fn rewrite_baml_source<P: PromptRewritePolicy>(
    source: &str,
    policy: &P,
    selection_hints: &HashMap<String, String>,
) -> (String, RewriteSummary) {
    let mut summary = RewriteSummary::default();
    let mut out = String::with_capacity(source.len() + 256);
    let bytes = source.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if let Some(span) = scan_trivia(bytes, i) {
            let region = std::str::from_utf8(&bytes[i..span.end]).expect("utf8");
            out.push_str(region);
            i = span.end;
            continue;
        }
        if let Some(decl) = parse_function_declaration(bytes, i) {
            let body = &source[decl.body_open_brace_inclusive..decl.body_close_brace_exclusive];
            let (header, processed) = if policy.should_rewrite_prompt(&decl.fn_name) {
                let selection_hint = selection_hints
                    .get(&decl.fn_name)
                    .map(String::as_str)
                    .unwrap_or(default_selection_hint());
                match transform_function_body(body, selection_hint) {
                    BodyTransformOutcome::Rewritten(s) => {
                        summary.rewritten += 1;
                        let updated_header = ensure_prompt_context_params(
                            source,
                            i,
                            decl.params_open_paren,
                            decl.params_close_paren,
                            decl.body_open_brace_inclusive,
                        );
                        (updated_header, s)
                    }
                    BodyTransformOutcome::NoPromptLiteral => {
                        summary.no_prompt += 1;
                        (
                            source[i..decl.body_open_brace_inclusive].to_string(),
                            body.to_string(),
                        )
                    }
                }
            } else {
                summary.skipped += 1;
                (
                    source[i..decl.body_open_brace_inclusive].to_string(),
                    body.to_string(),
                )
            };
            out.push_str(&header);
            out.push_str(&processed);
            i = decl.body_close_brace_exclusive;
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }

    (out, summary)
}

/// Ensure the rewritten function's parameter list declares `conversation_transcript: string?` and
/// `tool_schema_prelude: string?` so BAML v1 resolves the template variables emitted by
/// [`PromptCompositor::authored_non_fsm`].
fn ensure_prompt_context_params(
    source: &str,
    fn_start: usize,
    params_open: usize,
    params_close: usize,
    body_open: usize,
) -> String {
    let params_inner = &source[params_open + 1..params_close];
    let mut missing = Vec::new();
    for param in [CONVERSATION_TRANSCRIPT_TAG, TOOL_SCHEMA_PRELUDE_TAG] {
        if !declares_param_name(params_inner, param) {
            missing.push(format!("{param}: string?"));
        }
    }
    if missing.is_empty() {
        return source[fn_start..body_open].to_string();
    }

    let mut out = String::with_capacity(body_open - fn_start + 64);
    out.push_str(&source[fn_start..=params_open]);
    let trimmed = params_inner.trim();
    if trimmed.is_empty() {
        out.push_str(&missing.join(", "));
    } else if params_inner.contains('\n') {
        let without_trailing_ws = params_inner.trim_end();
        out.push_str(without_trailing_ws);
        if !without_trailing_ws.ends_with(',') {
            out.push(',');
        }
        for param in &missing {
            out.push_str("\n  ");
            out.push_str(param);
            out.push(',');
        }
        out.push('\n');
    } else {
        let without_trailing = trimmed.trim_end_matches(',').trim_end();
        out.push_str(without_trailing);
        out.push_str(", ");
        out.push_str(&missing.join(", "));
    }
    out.push_str(&source[params_close..body_open]);
    out
}

fn declares_param_name(params_inner: &str, name: &str) -> bool {
    let bytes = params_inner.as_bytes();
    let needle = name.as_bytes();
    let mut pos = 0;
    while let Some(rel) = params_inner[pos..].find(name) {
        let start = pos + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !lexer::is_ident_byte(bytes[start - 1]);
        let mut look = end;
        while look < bytes.len() && lexer::is_whitespace(bytes[look]) {
            look += 1;
        }
        let right_ok = look < bytes.len() && bytes[look] == b':';
        if left_ok && right_ok {
            return true;
        }
        pos = end;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use policy::AllowAllPolicy;

    use super::*;
    use crate::builder::baml_gen::CATALOG_FUNCTION_NAME;

    #[test]
    fn rewrites_simple_authored_function() {
        let src = r#"function Greet(name: string) -> string {
  client: DefaultClient()
  prompt: `
    Hello ${name}.
    ${ctx.output_format()}
  `
}
"#;
        let (out, summary) = rewrite_baml_source(src, &AllowAllPolicy, &HashMap::new());
        assert_eq!(summary.rewritten, 1);
        assert!(out.contains("conversation_transcript: string?"));
        assert!(out.contains("tool_schema_prelude: string?"));
        assert!(out.contains("Hello ${name}"));
        assert!(out.contains("tool_schema_prelude"));
        assert!(out.contains("Session history:"));
        assert!(out.contains("Return exactly one output matching the schema below."));
        assert_eq!(out.matches("${ctx.output_format()}").count(), 1);
    }

    #[test]
    fn handles_multiple_functions_in_one_file() {
        let src = r#"function A(x: string) -> string {
  client: C()
  prompt: `
    A body.
  `
}

function B(y: string) -> string {
  client: C()
  prompt: `
    B body.
  `
}
"#;
        let (out, summary) = rewrite_baml_source(src, &AllowAllPolicy, &HashMap::new());
        assert_eq!(summary.rewritten, 2);
        assert!(out.contains("A body"));
        assert!(out.contains("B body"));
    }

    #[test]
    fn ignores_classes_and_clients() {
        let src = r#"class Foo {
  field string
}

function X() -> ai.Client {
  openai.ChatClient.new(model = "gpt-4o-mini")
}

function F(x: string) -> string {
  client: X()
  prompt: `
    Body.
  `
}
"#;
        let (out, summary) = rewrite_baml_source(src, &AllowAllPolicy, &HashMap::new());
        assert_eq!(summary.rewritten, 1);
        assert_eq!(summary.no_prompt, 1);
        assert!(out.contains("class Foo"));
        assert!(out.contains("function X() -> ai.Client"));
    }

    #[test]
    fn idempotent_across_rewrites() {
        let src = r#"function F(x: string) -> string {
  client: C()
  prompt: `
    Body.
  `
}
"#;
        let (once, _) = rewrite_baml_source(src, &AllowAllPolicy, &HashMap::new());
        let (twice, _) = rewrite_baml_source(&once, &AllowAllPolicy, &HashMap::new());
        assert_eq!(once, twice);
    }

    #[test]
    fn function_without_prompt_is_left_alone() {
        let src = r#"function NoPrompt(x: string) -> string {
  openai.ChatClient.new(model = "gpt-4o-mini")
}
"#;
        let (out, summary) = rewrite_baml_source(src, &AllowAllPolicy, &HashMap::new());
        assert_eq!(summary.no_prompt, 1);
        assert_eq!(out, src);
    }

    #[test]
    fn allow_all_excludes_catalog() {
        let src = format!(
            "function {name}(x: string) -> string {{\n  client: C()\n  prompt: `\n    Catalog body.\n  `\n}}\n",
            name = CATALOG_FUNCTION_NAME,
        );
        let (out, summary) = rewrite_baml_source(&src, &AllowAllPolicy, &HashMap::new());
        assert_eq!(summary.skipped, 1);
        assert_eq!(summary.rewritten, 0);
        assert_eq!(out, src);
    }
}
