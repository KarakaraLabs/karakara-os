// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Conservative byte-level lexer that recognises BAML v1's "skippable" trivia (line + block
//! comments, double-quoted strings, and backtick template literals with nested `${...}` blocks).
//! Production rule: when the lexer reports a region, callers advance past it without inspecting
//! interior bytes — this keeps brace/paren/`prompt`-keyword detection safe inside string literals,
//! comments, and template interpolations.

/// One contiguous region of trivia (comment / string / template literal) the parser must skip over.
#[derive(Debug, Clone, Copy)]
pub(super) struct TriviaSpan {
    /// Byte index just past the trivia. The caller continues scanning from here.
    pub end: usize,
}

/// Try to recognise trivia at `i`. Returns `Some(span)` whose `span.end` lies past the trivia,
/// or `None` if `bytes[i]` is regular code.
pub(super) fn scan_trivia(bytes: &[u8], i: usize) -> Option<TriviaSpan> {
    if i >= bytes.len() {
        return None;
    }
    if let Some(end) = scan_line_comment(bytes, i) {
        return Some(TriviaSpan { end });
    }
    if let Some(end) = scan_block_comment(bytes, i) {
        return Some(TriviaSpan { end });
    }
    if let Some(span) = scan_backtick_template_inner(bytes, i) {
        return Some(TriviaSpan {
            end: span.end_after_close,
        });
    }
    if let Some(end) = scan_double_quoted_string(bytes, i) {
        return Some(TriviaSpan { end });
    }
    None
}

fn scan_line_comment(bytes: &[u8], i: usize) -> Option<usize> {
    if i + 1 >= bytes.len() || bytes[i] != b'/' || bytes[i + 1] != b'/' {
        return None;
    }
    let mut j = i + 2;
    while j < bytes.len() && bytes[j] != b'\n' {
        j += 1;
    }
    Some(j)
}

fn scan_block_comment(bytes: &[u8], i: usize) -> Option<usize> {
    if i + 1 >= bytes.len() || bytes[i] != b'/' || bytes[i + 1] != b'*' {
        return None;
    }
    let mut j = i + 2;
    while j + 1 < bytes.len() && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
        j += 1;
    }
    Some((j + 2).min(bytes.len()))
}

fn scan_double_quoted_string(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes[i] != b'"' {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() && bytes[j] != b'"' {
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        j += 1;
    }
    Some((j + 1).min(bytes.len()))
}

#[derive(Debug, Clone, Copy)]
pub(super) struct BacktickSpan {
    /// Byte index of the first content byte after the opening `` ` ``.
    pub inner_start: usize,
    /// Byte index of the closing `` ` `` (exclusive end of the inner content).
    pub inner_end: usize,
    /// Byte index just past the closing `` ` ``.
    pub end_after_close: usize,
}

/// Recognise a BAML v1 backtick template literal (`` `...` ``), recursively stepping over
/// `${...}` interpolation blocks (which may themselves contain nested backtick templates,
/// double-quoted strings, comments, and `{ ... }` blocks) and `\` escapes.
pub(super) fn scan_backtick_template_inner(bytes: &[u8], i: usize) -> Option<BacktickSpan> {
    if i >= bytes.len() || bytes[i] != b'`' {
        return None;
    }
    let inner_start = i + 1;
    let mut j = inner_start;
    while j < bytes.len() {
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if bytes[j] == b'$' && j + 1 < bytes.len() && bytes[j + 1] == b'{' {
            j = scan_balanced_interpolation(bytes, j + 1)?;
            continue;
        }
        if bytes[j] == b'`' {
            return Some(BacktickSpan {
                inner_start,
                inner_end: j,
                end_after_close: j + 1,
            });
        }
        j += 1;
    }
    None
}

/// Scan from `{` of a `${...}` interpolation to the byte immediately after its matching `}`.
fn scan_balanced_interpolation(bytes: &[u8], open_brace: usize) -> Option<usize> {
    if bytes.get(open_brace) != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut p = open_brace;
    while p < bytes.len() {
        if let Some(span) = scan_trivia(bytes, p) {
            p = span.end;
            continue;
        }
        match bytes[p] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(p + 1);
                }
            }
            _ => {}
        }
        p += 1;
    }
    None
}

#[inline]
pub(super) fn is_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

#[inline]
pub(super) fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_line_comment() {
        let s = b"// hi\nrest";
        let span = scan_trivia(s, 0).expect("trivia");
        assert_eq!(span.end, 5);
    }

    #[test]
    fn skips_block_comment() {
        let s = b"/* a */ rest";
        let span = scan_trivia(s, 0).expect("trivia");
        assert_eq!(span.end, 7);
    }

    #[test]
    fn skips_double_quoted_string() {
        let s = br#""abc" rest"#;
        let span = scan_trivia(s, 0).expect("trivia");
        assert_eq!(span.end, 5);
    }

    #[test]
    fn skips_double_quoted_string_with_escape() {
        let s = br#""a\"b" rest"#;
        let span = scan_trivia(s, 0).expect("trivia");
        assert_eq!(span.end, 6);
    }

    #[test]
    fn skips_backtick_template_with_nested_interpolation() {
        let s = br#"`hello ${if let x: string = y { `nested \`tick\` ${x}` } else { "" }}!` rest"#;
        let inner = scan_backtick_template_inner(s, 0).expect("backtick");
        assert_eq!(
            std::str::from_utf8(&s[inner.end_after_close..]).unwrap(),
            " rest"
        );
    }

    #[test]
    fn returns_none_for_regular_code() {
        let s = b"function";
        assert!(scan_trivia(s, 0).is_none());
    }
}
