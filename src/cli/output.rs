use crate::rpc::RpcErr;
use crate::theme::{self, bold, paint, Ink};
use crate::util::fmt_offset;
use serde_json::Value;

/// Print one result via [`crate::finish`], overriding a `0` exit code with
/// `exit_of(&data)` when the RPC succeeded.
pub(crate) fn finish_with_exit(
    res: Result<Value, RpcErr>,
    as_json: bool,
    exit_of: impl FnOnce(&Value) -> i32,
    human: impl FnOnce(&Value),
) -> i32 {
    let code = res.as_ref().map(exit_of).unwrap_or(0);
    let shown = crate::finish(res, as_json, human);
    if shown != 0 {
        shown
    } else {
        code
    }
}

/// Resolve `path` to an absolute path string: canonicalize if it already
/// exists on disk, otherwise join relative paths against `cwd()`.
pub(crate) fn resolve_path(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|x| x.display().to_string())
        .unwrap_or_else(|_| {
            let p = std::path::Path::new(path);
            if p.is_absolute() {
                path.to_string()
            } else {
                std::path::Path::new(&crate::cwd())
                    .join(p)
                    .display()
                    .to_string()
            }
        })
}

/// Render a hash's visual seal when stdout is a terminal.
pub(crate) fn print_seal(hash: &str, indent: &str) {
    if theme::tty() {
        for line in theme::seal(hash).into_iter().flatten() {
            println!("{indent}{}", paint(Ink::Gold, &line));
        }
    }
}

/// Read and parse a JSON file (or `-` for stdin). When `unwrap_envelope` is
/// true, unwraps a CLI JSON envelope (`{"data": ...}`) if present.
pub(crate) fn read_json_file(path: &str, unwrap_envelope: bool) -> Result<Value, RpcErr> {
    let text = if path == "-" {
        use std::io::Read;
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| RpcErr::invalid(format!("stdin: {e}")))?;
        buf
    } else {
        std::fs::read_to_string(path)
            .map_err(|e| RpcErr::invalid(format!("cannot read {path}: {e}")))?
    };
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|e| RpcErr::invalid(format!("invalid JSON in {path}: {e}")))?;
    if unwrap_envelope {
        Ok(parsed.get("data").cloned().unwrap_or(parsed))
    } else {
        Ok(parsed)
    }
}

pub(crate) fn format_rubric(s: &str) -> String {
    bold(Ink::Rubric, &format!("{} {s}", theme::ornament()))
}

pub(crate) fn format_row(key: &str, value: &str) -> String {
    format!("  {} {value}", paint(Ink::Dim, &format!("{key:<10}")))
}

pub(crate) fn print_ledger_event(event: &Value, started: i64) {
    let (mark, ink) = theme::event_mark(crate::s(event, "kind"));
    println!(
        "  {} {} {}",
        paint(Ink::Dim, &fmt_offset(event["ts"].as_i64().unwrap_or(0) - started)),
        paint(ink, mark),
        sanitize_terminal(crate::s(event, "text"))
    );
}

/// Neutralize terminal control sequences and Unicode bidi overrides in untrusted
/// or model-written text before printing to a human terminal.
///
/// Keeps `\n` and `\t` verbatim so multi-line or tabular text stays readable;
/// renders all other C0 controls (including ESC `\x1b` and CR `\r`), DEL/C1
/// controls (including 8-bit CSI `\u{9B}`), Unicode bidi controls, and `⟦`
/// itself as `⟦U+XXXX⟧`. Never applied to `--json` envelopes.
pub(crate) fn sanitize_terminal(text: &str) -> String {
    sanitize_terminal_inner(text, true)
}

/// Strict variant used for raw source review (`proposal show`), which also
/// renders `\t` visibly as `⟦U+0009⟧`.
pub(crate) fn sanitize_terminal_strict(text: &str) -> String {
    sanitize_terminal_inner(text, false)
}

fn sanitize_terminal_inner(text: &str, keep_tab: bool) -> String {
    let hidden = |c: char| -> bool {
        if keep_tab && c == '\t' {
            return false;
        }
        matches!(
            c,
            '\u{0}'..='\u{9}'
                | '\u{B}'..='\u{1F}'
                | '\u{7F}'..='\u{9F}'
                | '\u{61C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '⟦'
        )
    };
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if hidden(c) {
            out.push_str(&format!("⟦U+{:04X}⟧", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

pub(crate) fn grant_scope(grant: &Value) -> String {
    let mut scope = String::new();
    for clause in ["on", "into"] {
        for (key, value) in grant[clause].as_object().into_iter().flatten() {
            let literal = value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
            scope.push_str(&format!(" {clause} {key}={}", shell_word(&literal)));
        }
    }
    if grant["hold"].as_str() == Some("always") {
        scope.push_str(" hold=always");
    }
    if grant["open_targets"].as_bool() == Some(true) {
        scope.push_str(" targets=open");
    }
    scope
}

fn shell_word(value: &str) -> String {
    if !value.is_empty() && value.bytes().all(|c| c.is_ascii_alphanumeric() || b"_./:@+-".contains(&c)) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''").replace('\n', "\\n").replace('\r', "\\r"))
    }
}

pub(crate) fn fit_column(value: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    let display_width = UnicodeWidthStr::width;
    let actual = display_width(value);
    if actual <= width {
        return format!("{value}{}", " ".repeat(width - actual));
    }
    if width == 0 {
        return String::new();
    }
    let (end, used) = value.char_indices()
        .map(|(end, _)| (end, display_width(&value[..end])))
        .take_while(|&(_, used)| used < width)
        .last().unwrap_or((0, 0));
    format!("{}…{}", &value[..end], " ".repeat(width - used - 1))
}

pub(crate) fn count(n: u64, singular: &str, plural: &str) -> String {
    format!("{} {}", crate::util::thousands(n), if n == 1 { singular } else { plural })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn counts_use_singular_only_for_one() {
        assert_eq!(count(0, "request", "requests"), "0 requests");
        assert_eq!(count(1, "request", "requests"), "1 request");
        assert_eq!(count(1_000, "entry", "entries"), "1,000 entries");
    }

    #[test]
    fn scopes_use_assignment_syntax_and_omit_empty_clauses() {
        assert_eq!(grant_scope(&json!({"on": {}, "into": {}})), "");
        assert_eq!(grant_scope(&json!({"on":{"folder":"Inbox"}, "into":{}})), " on folder=Inbox");
        assert_eq!(
            grant_scope(&json!({"on":{"root":"/tmp/alice's files"}, "into":{"folder":"Done"}})),
            " on root='/tmp/alice'\\''s files' into folder=Done"
        );
    }

    #[test]
    fn sanitize_terminal_escapes_controls_and_keeps_newlines_and_tabs() {
        let raw = "ok\tcol\nnext\x1b[2J\r\u{0007}\u{009B}31m\u{202E}evil⟦";
        let clean = sanitize_terminal(raw);
        assert_eq!(
            clean,
            "ok\tcol\nnext⟦U+001B⟧[2J⟦U+000D⟧⟦U+0007⟧⟦U+009B⟧31m⟦U+202E⟧evil⟦U+27E6⟧"
        );
        assert!(!clean.contains('\x1b'));
        assert!(!clean.contains('\r'));
        assert!(!clean.contains('\u{009B}'));
        assert!(!clean.contains('\u{202E}'));
        assert!(clean.contains("ok\tcol\nnext"));
    }

    #[test]
    fn fit_column_handles_ascii_wide_and_combining_chars() {
        assert_eq!(fit_column("abc", 5), "abc  ");
        assert_eq!(fit_column("abcdef", 5), "abcd…");
        assert_eq!(fit_column("abcdef", 0), "");
        // Wide CJK characters have display width 2 each.
        assert_eq!(fit_column("日本", 5), "日本 ");
        assert_eq!(fit_column("日本語", 5), "日本…");
        assert_eq!(fit_column("日本語", 4), "日… ");
        // Combining acute accent adds 0 display width (`e\u{0301}` is width 1).
        assert_eq!(fit_column("cafe\u{0301}", 5), "cafe\u{0301} ");
        assert_eq!(fit_column("cafe\u{0301}s", 5), "cafe\u{0301}s");
        assert_eq!(fit_column("cafe\u{0301}shop", 5), "cafe\u{0301}…");
    }

    #[test]
    fn resolve_path_handles_existing_and_nonexistent_paths() {
        let dir = std::env::temp_dir().join(crate::util::new_id("summonr-resolve"));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.json");
        std::fs::write(&file, "{}").unwrap();
        let got = resolve_path(&file.display().to_string());
        assert_eq!(got, std::fs::canonicalize(&file).unwrap().display().to_string());

        let missing_abs = dir.join("missing.json");
        assert_eq!(
            resolve_path(&missing_abs.display().to_string()),
            missing_abs.display().to_string()
        );
        let missing_rel = resolve_path("summonr-definitely-missing-rel.json");
        assert!(std::path::Path::new(&missing_rel).is_absolute());
        assert!(missing_rel.ends_with("summonr-definitely-missing-rel.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_json_file_reads_raw_and_unwraps_envelopes() {
        let dir = std::env::temp_dir().join(crate::util::new_id("summonr-jsonfile"));
        std::fs::create_dir_all(&dir).unwrap();
        let env_path = dir.join("env.json");
        std::fs::write(&env_path, r#"{"schema_version":1,"ok":true,"data":{"a":42}}"#).unwrap();
        let p = env_path.display().to_string();
        assert_eq!(read_json_file(&p, true).unwrap(), json!({"a": 42}));
        assert_eq!(read_json_file(&p, false).unwrap()["ok"], json!(true));

        let plain_path = dir.join("plain.json");
        std::fs::write(&plain_path, r#"{"b":7}"#).unwrap();
        let p2 = plain_path.display().to_string();
        assert_eq!(read_json_file(&p2, true).unwrap(), json!({"b": 7}));
        assert!(read_json_file(&dir.join("nope.json").display().to_string(), false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
