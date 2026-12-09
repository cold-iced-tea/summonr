//! Spoof-proof text sanitization and soft-folding for human review screens.
//!
//! Single-line slots (list rows, headers, targets, evidence IDs, grant
//! descriptions) use `escape_single_line`, which neutralizes C0/C1 controls,
//! newlines, tabs, Unicode line/paragraph separators, bidi formatting, and
//! `⟦` itself.
//!
//! Multi-line slots (diffs, YAML, file contents, captured reads) use
//! `escape_multiline`, which preserves `\n` and `\t` while escaping all other
//! controls, Unicode line/paragraph separators, bidi overrides, and `⟦`.
//! Multi-line displays also soft-fold above 40 lines or 4 KB without
//! truncating the underlying data.

use serde_json::Value;

pub const FOLD_MAX_LINES: usize = 40;
pub const FOLD_MAX_BYTES: usize = 4096;

/// Characters that must never render raw in multi-line text: C0 controls
/// other than `\n` and `\t`, C1 controls, invisible formatting, zero-width,
/// filler, variation-selector, interlinear-annotation, and tag characters,
/// Unicode line/paragraph separators, bidi formatting characters, and `⟦`
/// itself (so untrusted text cannot fake an escape marker).
fn is_hidden_multiline(c: char) -> bool {
    matches!(
        c,
        '\u{0000}'..='\u{0008}'
            | '\u{000B}'..='\u{001F}'
            | '\u{007F}'..='\u{009F}'
            | '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
            | '⟦'
    )
}

/// Characters that must never render raw in single-line text: everything in
/// `is_hidden_multiline` plus `\n` and `\t`.
fn is_hidden_single_line(c: char) -> bool {
    c == '\n' || c == '\t' || is_hidden_multiline(c)
}

/// Sanitize text for a single-line UI slot. Escapes C0/C1 controls, newlines,
/// tabs, Unicode line/paragraph separators, bidi overrides, and `⟦` as
/// `⟦U+XXXX⟧`.
pub fn escape_single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden_single_line(c) {
            out.push_str(&format!("⟦U+{:04X}⟧", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Sanitize text for a multi-line UI slot. Preserves `\n` and `\t`, and
/// escapes all other C0/C1 controls, Unicode line/paragraph separators, bidi
/// overrides, and `⟦` as `⟦U+XXXX⟧`.
pub fn escape_multiline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden_multiline(c) {
            out.push_str(&format!("⟦U+{:04X}⟧", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether `text` contains any character that `escape_single_line` escapes.
pub fn has_controls_single_line(text: &str) -> bool {
    text.chars().any(is_hidden_single_line)
}

/// Whether `text` contains any character that `escape_multiline` escapes.
pub fn has_controls_multiline(text: &str) -> bool {
    text.chars().any(is_hidden_multiline)
}

/// A multi-line text block prepared for display, optionally soft-folded above
/// `FOLD_MAX_LINES` (40 lines) or `FOLD_MAX_BYTES` (4 KB).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldedText {
    /// Escaped lines to render right now.
    pub lines: Vec<String>,
    /// Exact total number of lines in the underlying text.
    pub total_lines: usize,
    /// Exact byte length of the underlying text before escaping.
    pub total_bytes: usize,
    /// True when the preview was folded (more lines or bytes exist).
    pub folded: bool,
    /// True when the underlying text contained any escaped control/bidi/`⟦`.
    pub had_controls: bool,
}

impl FoldedText {
    /// Human-readable expand cue, e.g. `Show all 214 lines · 18.4 KB`.
    pub fn expand_label(&self) -> String {
        format!(
            "Show all {} lines · {}",
            self.total_lines,
            format_bytes(self.total_bytes)
        )
    }
}

/// Format a byte count for display (`9 B`, `4.2 KB`, `1.5 MB`).
pub fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Sanitize and soft-fold a multi-line string.
///
/// When `expanded` is `true`, every escaped line is returned whole. When
/// `expanded` is `false` and the text exceeds `FOLD_MAX_LINES` or
/// `FOLD_MAX_BYTES`, only a bounded preview is returned while preserving exact
/// `total_lines` and `total_bytes`.
pub fn soft_fold(text: &str, expanded: bool) -> FoldedText {
    let total_bytes = text.len();
    let had_controls = has_controls_multiline(text);
    let escaped = escape_multiline(text);
    let all_lines: Vec<String> = escaped.split('\n').map(String::from).collect();
    let total_lines = all_lines.len();

    if expanded || (total_lines <= FOLD_MAX_LINES && total_bytes <= FOLD_MAX_BYTES) {
        return FoldedText {
            lines: all_lines,
            total_lines,
            total_bytes,
            folded: false,
            had_controls,
        };
    }

    let mut preview = Vec::new();
    let mut used_bytes = 0usize;
    for (idx, line) in all_lines.into_iter().enumerate() {
        if idx >= FOLD_MAX_LINES {
            break;
        }
        let next_bytes = used_bytes + line.len() + usize::from(idx > 0);
        if next_bytes > FOLD_MAX_BYTES {
            if preview.is_empty() {
                // Single very long line: clip preview safely on a char boundary.
                let mut end = FOLD_MAX_BYTES.min(line.len());
                while end > 0 && !line.is_char_boundary(end) {
                    end -= 1;
                }
                preview.push(format!("{}…", &line[..end]));
            }
            break;
        }
        used_bytes = next_bytes;
        preview.push(line);
    }

    FoldedText {
        lines: preview,
        total_lines,
        total_bytes,
        folded: true,
        had_controls,
    }
}

/// Convert a JSON value into escaped lines (string as-is line by line; any
/// other value as pretty JSON). Never truncates.
#[allow(dead_code)]
pub fn value_lines(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => s.split('\n').map(escape_multiline).collect(),
        other => serde_json::to_string_pretty(other)
            .unwrap_or_default()
            .lines()
            .map(escape_multiline)
            .collect(),
    }
}

/// Sanitize and soft-fold a JSON value for multi-line display.
pub fn soft_fold_value(v: &Value, expanded: bool) -> FoldedText {
    match v {
        Value::String(s) => soft_fold(s, expanded),
        other => {
            let pretty = serde_json::to_string_pretty(other).unwrap_or_default();
            soft_fold(&pretty, expanded)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn single_line_escapes_newlines_tabs_bidi_controls_and_bracket() {
        let hostile = "safe\nFAKE VERDICT\r\t\u{202E}evil\u{202C}\u{001B}[31m⟦U+202E⟧";
        let escaped = escape_single_line(hostile);
        assert!(!escaped.contains('\n'), "newline must not survive single-line escape");
        assert!(!escaped.contains('\r'), "CR must not survive single-line escape");
        assert!(!escaped.contains('\t'), "tab must not survive single-line escape");
        assert!(!escaped.contains('\u{202E}'), "bidi RLO must be escaped");
        assert!(escaped.contains("⟦U+000A⟧"));
        assert!(escaped.contains("⟦U+000D⟧"));
        assert!(escaped.contains("⟦U+0009⟧"));
        assert!(escaped.contains("⟦U+202E⟧"));
        assert!(escaped.contains("⟦U+001B⟧"));
        assert!(escaped.contains("⟦U+27E6⟧U+202E⟧"));
        assert!(has_controls_single_line(hostile));
        assert!(!has_controls_single_line("plain text 123"));
    }

    #[test]
    fn multiline_preserves_newlines_and_tabs_but_escapes_bidi_and_bracket() {
        let hostile = "line1\n\u{202E}evil\u{202C} \u{1b}[2J\tok\u{2028}sep\n⟦fake⟧";
        let escaped = escape_multiline(hostile);
        let lines: Vec<&str> = escaped.split('\n').collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "line1");
        assert_eq!(lines[1], "⟦U+202E⟧evil⟦U+202C⟧ ⟦U+001B⟧[2J\tok⟦U+2028⟧sep");
        assert_eq!(lines[2], "⟦U+27E6⟧fake⟧");
        assert!(has_controls_multiline(hostile));
        assert!(!has_controls_multiline("normal\n\tindented"));
    }

    #[test]
    fn invisible_characters_and_tags_are_escaped_in_single_and_multiline() {
        let cases = [
            ('\u{00AD}', "⟦U+00AD⟧"),
            ('\u{034F}', "⟦U+034F⟧"),
            ('\u{115F}', "⟦U+115F⟧"),
            ('\u{1160}', "⟦U+1160⟧"),
            ('\u{180E}', "⟦U+180E⟧"),
            ('\u{200B}', "⟦U+200B⟧"),
            ('\u{200C}', "⟦U+200C⟧"),
            ('\u{200D}', "⟦U+200D⟧"),
            ('\u{2060}', "⟦U+2060⟧"),
            ('\u{2061}', "⟦U+2061⟧"),
            ('\u{2064}', "⟦U+2064⟧"),
            ('\u{206A}', "⟦U+206A⟧"),
            ('\u{206F}', "⟦U+206F⟧"),
            ('\u{3164}', "⟦U+3164⟧"),
            ('\u{FE00}', "⟦U+FE00⟧"),
            ('\u{FE0F}', "⟦U+FE0F⟧"),
            ('\u{FEFF}', "⟦U+FEFF⟧"),
            ('\u{FFF9}', "⟦U+FFF9⟧"),
            ('\u{FFFB}', "⟦U+FFFB⟧"),
            ('\u{E0001}', "⟦U+E0001⟧"),
            ('\u{E0041}', "⟦U+E0041⟧"),
        ];
        for (ch, expected) in cases {
            let s = format!("a{ch}b");
            assert_eq!(escape_single_line(&s), format!("a{expected}b"));
            assert_eq!(escape_multiline(&s), format!("a{expected}b"));
            assert!(has_controls_single_line(&s));
            assert!(has_controls_multiline(&s));
        }
    }

    #[test]
    fn bracket_cannot_spoof_escape_marker() {
        assert_eq!(escape_single_line("⟦U+202E⟧"), "⟦U+27E6⟧U+202E⟧");
        assert_eq!(escape_multiline("⟦U+000A⟧"), "⟦U+27E6⟧U+000A⟧");
        assert!(has_controls_single_line("⟦"));
        assert!(has_controls_multiline("⟦"));
    }

    #[test]
    fn soft_fold_folds_above_40_lines_or_4kb_and_preserves_counts() {
        let many_lines = (1..=60)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let folded = soft_fold(&many_lines, false);
        assert!(folded.folded);
        assert_eq!(folded.total_lines, 60);
        assert_eq!(folded.total_bytes, many_lines.len());
        assert_eq!(folded.lines.len(), FOLD_MAX_LINES);
        assert!(folded.expand_label().contains("Show all 60 lines"));

        let expanded = soft_fold(&many_lines, true);
        assert!(!expanded.folded);
        assert_eq!(expanded.lines.len(), 60);

        let huge_single_line = "x".repeat(10_000);
        let folded_bytes = soft_fold(&huge_single_line, false);
        assert!(folded_bytes.folded);
        assert_eq!(folded_bytes.total_lines, 1);
        assert_eq!(folded_bytes.total_bytes, 10_000);
        assert_eq!(folded_bytes.lines.len(), 1);
        assert!(folded_bytes.lines[0].len() < 10_000);

        let expanded_bytes = soft_fold(&huge_single_line, true);
        assert!(!expanded_bytes.folded);
        assert_eq!(expanded_bytes.lines[0].len(), 10_000);
    }

    #[test]
    fn small_text_is_not_folded() {
        let small = "groceries";
        let f = soft_fold(small, false);
        assert!(!f.folded);
        assert_eq!(f.total_lines, 1);
        assert_eq!(f.total_bytes, 9);
        assert_eq!(f.lines, vec!["groceries"]);
        assert!(!f.had_controls);
    }

    #[test]
    fn value_lines_handles_strings_and_json_objects() {
        let lines = value_lines(&json!({"root": "/srv/out", "under": null}));
        assert!(lines.iter().any(|l| l.contains("\"root\": \"/srv/out\"")));
        assert!(lines.iter().any(|l| l.contains("\"under\": null")));
    }
}
