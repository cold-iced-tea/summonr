use crate::rpc::RpcErr;
use crate::theme::{self, bold, paint, Ink};
use crate::util::fmt_offset;
use serde_json::Value;

/// Checked stdout writer: exits 0 on `BrokenPipe`, or prints a concise error
/// to stderr (ignoring stderr write errors) and exits 1 on `ENOSPC`/`EIO`
/// without panicking.
pub(crate) fn write_stdout_nl(args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    if let Err(e) = writeln!(out, "{args}") {
        handle_stdout_err(e);
    }
}

pub(crate) fn write_stdout(args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    if let Err(e) = write!(out, "{args}") {
        handle_stdout_err(e);
    }
}

/// Checked stderr writer: never panics on `ENOSPC`/`BrokenPipe`/`EIO`.
pub(crate) fn write_stderr_nl(args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr().lock(), "{args}");
}

pub(crate) fn write_stderr(args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = write!(std::io::stderr().lock(), "{args}");
}

fn handle_stdout_err(e: std::io::Error) -> ! {
    use std::io::Write;
    if e.kind() == std::io::ErrorKind::BrokenPipe {
        std::process::exit(0);
    }
    let _ = writeln!(
        std::io::stderr().lock(),
        "error: failed writing to stdout: {e}"
    );
    std::process::exit(1);
}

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

pub(crate) use super::files::{read_regular_file_to_string, MAX_CLI_FILE_BYTES};

/// Read bounded UTF-8 text from stdin (capped at `max_bytes`).
pub(crate) fn read_stdin_to_string(max_bytes: usize) -> Result<String, RpcErr> {
    use std::io::Read;

    let mut buf = Vec::new();
    std::io::stdin()
        .take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| RpcErr::invalid(format!("stdin: {e}")))?;
    if buf.len() > max_bytes {
        return Err(RpcErr::invalid(format!(
            "stdin exceeds maximum allowed size of {max_bytes} bytes"
        )));
    }
    String::from_utf8(buf).map_err(|e| RpcErr::invalid(format!("stdin is not valid UTF-8: {e}")))
}

/// Read and parse a JSON file (or `-` for stdin). When `unwrap_envelope` is
/// true, verifies `ok == true` before unwrapping a CLI JSON envelope
/// (`{"ok": true, "data": ...}`), failing closed on `ok: false`.
pub(crate) fn read_json_file(path: &str, unwrap_envelope: bool) -> Result<Value, RpcErr> {
    let text = if path == "-" {
        read_stdin_to_string(MAX_CLI_FILE_BYTES)?
    } else {
        read_regular_file_to_string(path, MAX_CLI_FILE_BYTES)?
    };
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|e| RpcErr::invalid(format!("invalid JSON in {path}: {e}")))?;
    if unwrap_envelope {
        if let Some(ok_val) = parsed.get("ok") {
            if ok_val.as_bool() != Some(true) {
                let msg = parsed["error"]["message"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("envelope reports ok=false");
                return Err(RpcErr::invalid(format!(
                    "{path}: refusing failed JSON envelope ({msg})"
                )));
            }
            return parsed
                .get("data")
                .cloned()
                .ok_or_else(|| RpcErr::invalid(format!("{path}: JSON envelope missing `data`")));
        }
        Ok(parsed)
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
        paint(
            Ink::Dim,
            &fmt_offset(event["ts"].as_i64().unwrap_or(0).saturating_sub(started))
        ),
        paint(ink, mark),
        sanitize_terminal(crate::s(event, "text"))
    );
}

pub(crate) use summonr_proto::util::{sanitize_terminal, sanitize_terminal_strict};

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

fn is_bidi_or_invisible_shell(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

pub(crate) fn shell_word(value: &str) -> String {
    if !value.is_empty()
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_./:@+-".contains(&c))
    {
        return value.to_owned();
    }
    let needs_ansi_c = value
        .chars()
        .any(|c| c.is_control() || is_bidi_or_invisible_shell(c));
    if !needs_ansi_c {
        return format!("'{}'", value.replace('\'', "'\\''"));
    }
    let mut out = String::with_capacity(value.len() + 8);
    out.push_str("$'");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() && (c as u32) <= 0xFF => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c if c.is_control() || is_bidi_or_invisible_shell(c) => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

/// Measure display width of `s` ignoring ANSI CSI escape sequences (`ESC [ ...`).
fn ansi_aware_width(s: &str) -> usize {
    use unicode_width::UnicodeWidthChar;
    let mut total = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for ch in chars.by_ref() {
                if ('\u{0040}'..='\u{007E}').contains(&ch) {
                    break;
                }
            }
            continue;
        }
        total += UnicodeWidthChar::width(c).unwrap_or(0);
    }
    total
}

pub(crate) fn fit_column(value: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    let actual = ansi_aware_width(value);
    if actual <= width {
        return format!("{value}{}", " ".repeat(width - actual));
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(value.len());
    let mut used = 0usize;
    let mut saw_ansi = false;
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            saw_ansi = true;
            out.push(c);
            out.push(chars.next().unwrap());
            for ch in chars.by_ref() {
                out.push(ch);
                if ('\u{0040}'..='\u{007E}').contains(&ch) {
                    break;
                }
            }
            continue;
        }
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + cw >= width {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    if saw_ansi {
        out.push_str("\x1b[0m");
    }
    out.push_str(&" ".repeat(width.saturating_sub(used + 1)));
    out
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

    #[cfg(unix)]
    #[test]
    fn r24_0005_read_regular_file_refuses_symlinks_and_json_rejects_ok_false() {
        let dir = std::env::temp_dir().join(crate::util::new_id("summonr-r24-0005"));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.json");
        std::fs::write(&target, r#"{"ok":true,"data":{"v":1}}"#).unwrap();
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let err = read_regular_file_to_string(&link.display().to_string(), 1024).unwrap_err();
        assert!(
            err.message.contains("symlink"),
            "expected symlink refusal, got: {}",
            err.message
        );

        let bad_env = dir.join("bad_env.json");
        std::fs::write(&bad_env, r#"{"ok":false,"data":{"x":1},"error":{"message":"boom"}}"#)
            .unwrap();
        let err2 = read_json_file(&bad_env.display().to_string(), true).unwrap_err();
        assert!(
            err2.message.contains("boom"),
            "expected ok:false rejection, got: {}",
            err2.message
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn r24_0005_shell_word_quotes_dashes_controls_and_fit_column_is_ansi_aware() {
        // Leading dashes must be quoted.
        assert_eq!(shell_word("-rf"), "'-rf'");
        assert_eq!(shell_word("--force"), "'--force'");

        // Newlines/ANSI/BiDi/NUL use $'...' ANSI-C quoting with no raw controls or BiDi.
        let q = shell_word("a\nb\x1b[31m\x00\u{202E}c");
        assert!(q.starts_with("$'") && q.ends_with('\''), "got: {q}");
        assert!(!q.contains('\n') && !q.contains('\x1b') && !q.contains('\x00') && !q.contains('\u{202E}'));
        assert!(q.contains("\\n"));
        assert!(q.contains("\\x1b"));
        assert!(q.contains("\\x00"));
        assert!(q.contains("\\u202e"));

        // fit_column must measure visible width ignoring ANSI CSI and never slice mid-escape.
        let colored = "\x1b[31mabcdef\x1b[0m";
        let fitted = fit_column(colored, 5);
        assert_eq!(fitted, "\x1b[31mabcd…\x1b[0m");
        assert_eq!(fit_column("\x1b[32mok\x1b[0m", 5), "\x1b[32mok\x1b[0m   ");
    }
}
