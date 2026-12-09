//! Realm roster loader (`$SUMMONR_HOME/config/realm.yaml`).
//!
//! Presentation-only configuration for the 3D nucleus: daemon names, twins,
//! 7×3 character-cell motifs, optional accent colours, and outer-path
//! adversaries. Never grants authority and never chooses which RPCs run.

use crate::sanitize;
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};

pub const MAX_FILE_BYTES: usize = 64 * 1024;
pub const MAX_DAEMONS: usize = 24;
pub const MAX_ADVERSARIES: usize = 8;
pub const MOTIF_ROWS: usize = 3;
pub const MOTIF_WIDTH: usize = 7;
pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_TWIN_CHARS: usize = 160;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Realm {
    pub name: String,
    pub daemons: Vec<DaemonEntry>,
    pub adversaries: Vec<AdversaryEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonEntry {
    pub name: String,
    pub twin: String,
    pub familiar: String,
    pub motif: [String; 3],
    pub accent: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdversaryEntry {
    pub name: String,
    pub twin: String,
    pub familiar: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RealmLoad {
    pub realm: Option<Realm>,
    pub error: Option<String>,
}

/// Watches `realm.yaml` by modification time (and length) so edits take effect
/// live while the app is open, checked at most once per snapshot poll.
#[derive(Debug, Default)]
pub struct RealmWatcher {
    path: Option<PathBuf>,
    last_mtime: Option<SystemTime>,
    last_len: Option<u64>,
    state: RealmLoad,
    read_count: usize,
}

impl RealmWatcher {
    pub fn poll(&mut self, path: Option<&Path>) -> &RealmLoad {
        let Some(p) = path else {
            self.path = None;
            self.last_mtime = None;
            self.last_len = None;
            self.state = RealmLoad::default();
            return &self.state;
        };

        let same_path = self.path.as_deref() == Some(p);
        if !same_path {
            self.path = Some(p.to_path_buf());
            self.last_mtime = None;
            self.last_len = None;
        }

        match fs::metadata(p) {
            Ok(meta) => {
                let mtime = meta.modified().ok();
                let len = Some(meta.len());
                if same_path && mtime.is_some() && mtime == self.last_mtime && len == self.last_len
                {
                    return &self.state;
                }
                self.last_mtime = mtime;
                self.last_len = len;
                self.read_count += 1;
                self.state = load_realm_file(p);
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                self.last_mtime = None;
                self.last_len = None;
                self.state = RealmLoad::default();
            }
            Err(err) => {
                self.last_mtime = None;
                self.last_len = None;
                self.state = RealmLoad {
                    realm: None,
                    error: Some(sanitize::escape_single_line(&format!(
                        "realm.yaml: cannot read ({err})"
                    ))),
                };
            }
        }
        &self.state
    }

    #[cfg(test)]
    pub fn read_count(&self) -> usize {
        self.read_count
    }
}

pub fn load_realm_file(path: &Path) -> RealmLoad {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == ErrorKind::NotFound => return RealmLoad::default(),
        Err(err) => {
            return RealmLoad {
                realm: None,
                error: Some(sanitize::escape_single_line(&format!(
                    "realm.yaml: cannot open ({err})"
                ))),
            };
        }
    };

    let mut buf = Vec::new();
    if let Err(err) = file
        .take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut buf)
    {
        return RealmLoad {
            realm: None,
            error: Some(sanitize::escape_single_line(&format!(
                "realm.yaml: cannot read ({err})"
            ))),
        };
    }

    if buf.len() > MAX_FILE_BYTES {
        return RealmLoad {
            realm: None,
            error: Some("realm.yaml: file exceeds 64 KiB limit".to_owned()),
        };
    }

    let text = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(_) => {
            return RealmLoad {
                realm: None,
                error: Some("realm.yaml: file is not valid UTF-8".to_owned()),
            };
        }
    };

    match parse_realm(&text) {
        Ok(realm) => RealmLoad {
            realm: Some(realm),
            error: None,
        },
        Err(err) => RealmLoad {
            realm: None,
            error: Some(sanitize::escape_single_line(&err)),
        },
    }
}

#[derive(Clone, Debug)]
struct Line<'a> {
    no: usize,
    indent: usize,
    content: &'a str,
}

fn err_at(line_no: usize, msg: impl std::fmt::Display) -> String {
    sanitize::escape_single_line(&format!("realm.yaml line {line_no}: {msg}"))
}

fn preprocess_lines(input: &str) -> Result<Vec<Line<'_>>, String> {
    let mut out = Vec::new();
    for (idx, raw) in input.split('\n').enumerate() {
        let no = idx + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let mut indent = 0usize;
        for b in line.bytes() {
            match b {
                b' ' => indent += 1,
                b'\t' => return Err(err_at(no, "tabs are not allowed for indentation")),
                _ => break,
            }
        }
        let rest = &line[indent..];
        let trimmed_end = strip_inline_comment(rest).trim_end_matches(' ');
        if trimmed_end.is_empty() {
            continue;
        }
        if indent == 0 && (trimmed_end == "---" || trimmed_end == "...") {
            continue;
        }
        out.push(Line {
            no,
            indent,
            content: trimmed_end,
        });
    }
    Ok(out)
}

/// Strip a `#` comment outside single or double quotes.
/// In YAML, an unquoted `#` begins a comment when at index 0 or preceded by space/tab.
fn strip_inline_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'#' if i == 0 || bytes[i - 1] == b' ' || bytes[i - 1] == b'\t' => {
                return &s[..i];
            }
            _ => {}
        }
        i += 1;
    }
    s
}

/// Split `key: value` at the first unquoted `:` followed by end-of-line or space.
fn split_key_value(line: &str, line_no: usize) -> Result<(&str, &str), String> {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b':' if i + 1 == bytes.len() || bytes[i + 1] == b' ' => {
                let key = line[..i].trim();
                let val = line[i + 1..].trim_start_matches(' ');
                if key.is_empty() {
                    return Err(err_at(line_no, "missing key before ':'"));
                }
                return Ok((key, val));
            }
            _ => {}
        }
        i += 1;
    }
    Err(err_at(line_no, "expected 'key: value'"))
}

fn parse_scalar(raw: &str, line_no: usize) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(String::new());
    }
    if s.starts_with('&') || s.starts_with('*') {
        return Err(err_at(line_no, "YAML anchors and aliases are not supported"));
    }
    if let Some(rest) = s.strip_prefix('"') {
        return parse_double_quoted(rest, line_no);
    }
    if let Some(rest) = s.strip_prefix('\'') {
        return parse_single_quoted(rest, line_no);
    }
    Ok(s.to_owned())
}

fn parse_single_quoted(rest: &str, line_no: usize) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                if chars.next().is_some() {
                    return Err(err_at(line_no, "unexpected characters after closing quote"));
                }
                return Ok(out);
            }
        } else {
            out.push(c);
        }
    }
    Err(err_at(line_no, "unterminated single-quoted string"))
}

fn parse_hex_escape(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    digits: usize,
    line_no: usize,
) -> Result<char, String> {
    let mut hex = String::with_capacity(digits);
    for _ in 0..digits {
        match chars.next() {
            Some(c) if c.is_ascii_hexdigit() => hex.push(c),
            _ => return Err(err_at(line_no, "invalid hex escape in string")),
        }
    }
    let code = u32::from_str_radix(&hex, 16)
        .map_err(|_| err_at(line_no, "invalid hex escape in string"))?;
    char::from_u32(code).ok_or_else(|| err_at(line_no, "invalid Unicode scalar in escape"))
}

fn parse_double_quoted(rest: &str, line_no: usize) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                if chars.next().is_some() {
                    return Err(err_at(line_no, "unexpected characters after closing quote"));
                }
                return Ok(out);
            }
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('0') => out.push('\0'),
                Some('a') => out.push('\u{0007}'),
                Some('b') => out.push('\u{0008}'),
                Some('e') => out.push('\u{001B}'),
                Some('x') => out.push(parse_hex_escape(&mut chars, 2, line_no)?),
                Some('u') => out.push(parse_hex_escape(&mut chars, 4, line_no)?),
                Some('U') => out.push(parse_hex_escape(&mut chars, 8, line_no)?),
                Some(other) => {
                    return Err(err_at(line_no, format!("unknown escape '\\{other}'")));
                }
                None => return Err(err_at(line_no, "unterminated escape in string")),
            },
            other => out.push(other),
        }
    }
    Err(err_at(line_no, "unterminated double-quoted string"))
}

/// Parse a YAML flow sequence `[a, b, c]` of scalars.
fn parse_flow_list(raw: &str, line_no: usize) -> Result<Vec<String>, String> {
    let s = raw.trim();
    let Some(inner) = s.strip_prefix('[').and_then(|t| t.strip_suffix(']')) else {
        return Err(err_at(line_no, "expected a list '[row1, row2, row3]'"));
    };
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let bytes = inner.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b',' => {
                items.push(parse_scalar(&inner[start..i], line_no)?);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if in_single || in_double {
        return Err(err_at(line_no, "unterminated string in list"));
    }
    items.push(parse_scalar(&inner[start..], line_no)?);
    Ok(items)
}

fn validate_name(raw: &str, field: &str, line_no: usize) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err(err_at(line_no, format!("control character in {field}")));
    }
    if raw.trim().is_empty() {
        return Err(err_at(line_no, format!("{field} cannot be empty")));
    }
    if raw.chars().count() > MAX_NAME_CHARS {
        return Err(err_at(
            line_no,
            format!("{field} exceeds {MAX_NAME_CHARS} characters"),
        ));
    }
    Ok(sanitize::escape_single_line(raw))
}

fn validate_familiar(raw: &str, line_no: usize) -> Result<String, String> {
    if raw.chars().any(char::is_control) || sanitize::has_controls_single_line(raw) {
        return Err(err_at(line_no, "control or hidden character in familiar"));
    }
    if raw.trim().is_empty() {
        return Err(err_at(line_no, "familiar cannot be empty"));
    }
    if raw.chars().count() > MAX_NAME_CHARS {
        return Err(err_at(
            line_no,
            format!("familiar exceeds {MAX_NAME_CHARS} characters"),
        ));
    }
    Ok(raw.to_owned())
}

fn validate_twin(raw: &str, line_no: usize) -> Result<String, String> {
    if raw.chars().count() > MAX_TWIN_CHARS {
        return Err(err_at(
            line_no,
            format!("twin exceeds {MAX_TWIN_CHARS} characters"),
        ));
    }
    Ok(sanitize::escape_single_line(raw))
}

/// Returns true for Dingbats (U+2700–U+27BF) that have Emoji_Presentation=Yes
/// in Unicode and therefore render double-wide in terminals/fonts.
fn is_dingbat_emoji_presentation(c: char) -> bool {
    matches!(
        c,
        '\u{2705}'
            | '\u{270A}'..='\u{270B}'
            | '\u{2728}'
            | '\u{274C}'
            | '\u{274E}'
            | '\u{2753}'..='\u{2755}'
            | '\u{2757}'
            | '\u{2795}'..='\u{2797}'
            | '\u{27B0}'
            | '\u{27BF}'
    )
}

/// Conservative single-cell allowlist for 7×3 seal motifs: printable ASCII,
/// printable Latin-1 (excluding soft hyphen), Arrows (U+2190–21FF),
/// Mathematical Operators (U+2200–22FF), Box Drawing (U+2500–257F),
/// Block Elements (U+2580–259F), Geometric Shapes (U+25A0–25FF),
/// non-emoji-presentation Dingbats (U+2700–27BF), and style-guide symbols.
/// Rejects CJK, emoji, combining marks, zero-width, full-width, and controls.
fn is_single_cell_motif_char(c: char) -> bool {
    match c {
        ' '..='~'
        | '\u{00A1}'..='\u{00AC}'
        | '\u{00AE}'..='\u{00FF}'
        | '\u{2190}'..='\u{21FF}'
        | '\u{2200}'..='\u{22FF}'
        | '\u{2500}'..='\u{257F}'
        | '\u{2580}'..='\u{259F}'
        | '\u{25A0}'..='\u{25FC}'
        | '\u{25FF}'
        | '☾'
        | '☽'
        | '⸸'
        | '†'
        | '‡'
        | '•'
        | '…'
        | '—'
        | '–' => true,
        '\u{2700}'..='\u{27BF}' => !is_dingbat_emoji_presentation(c),
        _ => false,
    }
}

fn validate_motif(rows: Vec<String>, line_no: usize) -> Result<[String; 3], String> {
    if rows.len() != MOTIF_ROWS {
        return Err(err_at(
            line_no,
            format!("motif must have {MOTIF_ROWS} rows, got {}", rows.len()),
        ));
    }
    for (idx, row) in rows.iter().enumerate() {
        if row.chars().any(char::is_control) || sanitize::has_controls_single_line(row) {
            return Err(err_at(
                line_no,
                format!("control or hidden character in motif row {}", idx + 1),
            ));
        }
        if let Some(bad) = row.chars().find(|&c| !is_single_cell_motif_char(c)) {
            return Err(err_at(
                line_no,
                format!(
                    "motif row {} contains non-single-cell character U+{:04X}",
                    idx + 1,
                    bad as u32
                ),
            ));
        }
        let width = row.chars().count();
        if width != MOTIF_WIDTH {
            return Err(err_at(
                line_no,
                format!(
                    "motif row {} has {width} cells, expected {MOTIF_WIDTH}",
                    idx + 1
                ),
            ));
        }
    }
    let mut iter = rows.into_iter();
    Ok([
        sanitize::escape_single_line(&iter.next().unwrap()),
        sanitize::escape_single_line(&iter.next().unwrap()),
        sanitize::escape_single_line(&iter.next().unwrap()),
    ])
}

fn parse_accent(raw: &str, line_no: usize) -> Result<u32, String> {
    let Some(hex) = raw.strip_prefix('#') else {
        return Err(err_at(line_no, "invalid accent colour (expected #rrggbb)"));
    };
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(err_at(line_no, "invalid accent colour (expected #rrggbb)"));
    }
    u32::from_str_radix(hex, 16)
        .map_err(|_| err_at(line_no, "invalid accent colour (expected #rrggbb)"))
}

#[derive(Default)]
struct RawDaemon {
    start_line: usize,
    name: Option<(String, usize)>,
    twin: Option<(String, usize)>,
    familiar: Option<(String, usize)>,
    motif: Option<(Vec<String>, usize)>,
    accent: Option<(String, usize)>,
}

#[derive(Default)]
struct RawAdversary {
    start_line: usize,
    name: Option<(String, usize)>,
    twin: Option<(String, usize)>,
    familiar: Option<(String, usize)>,
}

fn parse_block_string_list(
    lines: &[Line<'_>],
    idx: &mut usize,
    parent_indent: usize,
) -> Result<Vec<String>, String> {
    let mut rows = Vec::new();
    let mut item_indent: Option<usize> = None;
    while *idx < lines.len() {
        let l = &lines[*idx];
        if l.indent < parent_indent {
            break;
        }
        if l.indent == parent_indent && !l.content.starts_with('-') {
            break;
        }
        let Some(after_dash) = l
            .content
            .strip_prefix("- ")
            .or_else(|| (l.content == "-").then_some(""))
        else {
            break;
        };
        if let Some(expected) = item_indent {
            if l.indent != expected {
                return Err(err_at(l.no, "inconsistent indentation in motif list"));
            }
        } else {
            item_indent = Some(l.indent);
        }
        rows.push(parse_scalar(after_dash, l.no)?);
        *idx += 1;
    }
    Ok(rows)
}

fn parse_daemon_field(
    raw: &mut RawDaemon,
    key: &str,
    val: &str,
    line_no: usize,
    field_indent: usize,
    lines: &[Line<'_>],
    idx: &mut usize,
) -> Result<(), String> {
    match key {
        "name" => {
            if raw.name.is_some() {
                return Err(err_at(line_no, "duplicate 'name' key"));
            }
            raw.name = Some((parse_scalar(val, line_no)?, line_no));
        }
        "twin" => {
            if raw.twin.is_some() {
                return Err(err_at(line_no, "duplicate 'twin' key"));
            }
            raw.twin = Some((parse_scalar(val, line_no)?, line_no));
        }
        "familiar" => {
            if raw.familiar.is_some() {
                return Err(err_at(line_no, "duplicate 'familiar' key"));
            }
            raw.familiar = Some((parse_scalar(val, line_no)?, line_no));
        }
        "accent" => {
            if raw.accent.is_some() {
                return Err(err_at(line_no, "duplicate 'accent' key"));
            }
            raw.accent = Some((parse_scalar(val, line_no)?, line_no));
        }
        "motif" => {
            if raw.motif.is_some() {
                return Err(err_at(line_no, "duplicate 'motif' key"));
            }
            let rows = if val.is_empty() {
                parse_block_string_list(lines, idx, field_indent)?
            } else {
                parse_flow_list(val, line_no)?
            };
            raw.motif = Some((rows, line_no));
        }
        other => {
            return Err(err_at(line_no, format!("unknown daemon key '{other}'")));
        }
    }
    Ok(())
}

fn parse_adversary_field(
    raw: &mut RawAdversary,
    key: &str,
    val: &str,
    line_no: usize,
) -> Result<(), String> {
    match key {
        "name" => {
            if raw.name.is_some() {
                return Err(err_at(line_no, "duplicate 'name' key"));
            }
            raw.name = Some((parse_scalar(val, line_no)?, line_no));
        }
        "twin" => {
            if raw.twin.is_some() {
                return Err(err_at(line_no, "duplicate 'twin' key"));
            }
            raw.twin = Some((parse_scalar(val, line_no)?, line_no));
        }
        "familiar" => {
            if raw.familiar.is_some() {
                return Err(err_at(line_no, "duplicate 'familiar' key"));
            }
            let parsed = parse_scalar(val, line_no)?;
            if parsed != "null" && parsed != "~" && !parsed.is_empty() {
                raw.familiar = Some((parsed, line_no));
            }
        }
        other => {
            return Err(err_at(line_no, format!("unknown adversary key '{other}'")));
        }
    }
    Ok(())
}

fn parse_daemons_section(
    lines: &[Line<'_>],
    idx: &mut usize,
    inline_val: &str,
    section_line: usize,
) -> Result<Vec<RawDaemon>, String> {
    if !inline_val.is_empty() {
        return match inline_val {
            "[]" | "null" | "~" => Ok(Vec::new()),
            _ => Err(err_at(
                section_line,
                "expected a sequence of daemons or '[]'",
            )),
        };
    }

    let mut out = Vec::new();
    let mut item_indent: Option<usize> = None;

    while *idx < lines.len() {
        let l = &lines[*idx];
        if l.indent == 0 && !l.content.starts_with('-') {
            break;
        }
        let Some(after_dash) = l
            .content
            .strip_prefix("- ")
            .or_else(|| (l.content == "-").then_some(""))
        else {
            return Err(err_at(l.no, "expected '-' to start a daemon entry"));
        };
        if let Some(expected) = item_indent {
            if l.indent != expected {
                return Err(err_at(l.no, "inconsistent indentation in daemons list"));
            }
        } else {
            item_indent = Some(l.indent);
        }
        if out.len() >= MAX_DAEMONS {
            return Err(err_at(
                l.no,
                format!("too many daemons (max {MAX_DAEMONS})"),
            ));
        }

        let dash_indent = l.indent;
        let mut raw = RawDaemon {
            start_line: l.no,
            ..RawDaemon::default()
        };
        let first_line_no = l.no;
        *idx += 1;

        let after_trimmed = after_dash.trim_start_matches(' ');
        if !after_trimmed.is_empty() {
            let (k, v) = split_key_value(after_trimmed, first_line_no)?;
            parse_daemon_field(&mut raw, k, v, first_line_no, dash_indent + 2, lines, idx)?;
        }

        while *idx < lines.len() {
            let fl = &lines[*idx];
            if fl.indent <= dash_indent {
                break;
            }
            if fl.content.starts_with("- ") || fl.content == "-" {
                return Err(err_at(fl.no, "unexpected list item inside daemon entry"));
            }
            let (k, v) = split_key_value(fl.content, fl.no)?;
            let fl_no = fl.no;
            let fl_indent = fl.indent;
            *idx += 1;
            parse_daemon_field(&mut raw, k, v, fl_no, fl_indent, lines, idx)?;
        }

        out.push(raw);
    }

    Ok(out)
}

fn parse_adversaries_section(
    lines: &[Line<'_>],
    idx: &mut usize,
    inline_val: &str,
    section_line: usize,
) -> Result<Vec<RawAdversary>, String> {
    if !inline_val.is_empty() {
        return match inline_val {
            "[]" | "null" | "~" => Ok(Vec::new()),
            _ => Err(err_at(
                section_line,
                "expected a sequence of adversaries or '[]'",
            )),
        };
    }

    let mut out = Vec::new();
    let mut item_indent: Option<usize> = None;

    while *idx < lines.len() {
        let l = &lines[*idx];
        if l.indent == 0 && !l.content.starts_with('-') {
            break;
        }
        let Some(after_dash) = l
            .content
            .strip_prefix("- ")
            .or_else(|| (l.content == "-").then_some(""))
        else {
            return Err(err_at(l.no, "expected '-' to start an adversary entry"));
        };
        if let Some(expected) = item_indent {
            if l.indent != expected {
                return Err(err_at(l.no, "inconsistent indentation in adversaries list"));
            }
        } else {
            item_indent = Some(l.indent);
        }
        if out.len() >= MAX_ADVERSARIES {
            return Err(err_at(
                l.no,
                format!("too many adversaries (max {MAX_ADVERSARIES})"),
            ));
        }

        let dash_indent = l.indent;
        let mut raw = RawAdversary {
            start_line: l.no,
            ..RawAdversary::default()
        };
        let first_line_no = l.no;
        *idx += 1;

        let after_trimmed = after_dash.trim_start_matches(' ');
        if !after_trimmed.is_empty() {
            let (k, v) = split_key_value(after_trimmed, first_line_no)?;
            parse_adversary_field(&mut raw, k, v, first_line_no)?;
        }

        while *idx < lines.len() {
            let fl = &lines[*idx];
            if fl.indent <= dash_indent {
                break;
            }
            if fl.content.starts_with("- ") || fl.content == "-" {
                return Err(err_at(fl.no, "unexpected list item inside adversary entry"));
            }
            let (k, v) = split_key_value(fl.content, fl.no)?;
            let fl_no = fl.no;
            *idx += 1;
            parse_adversary_field(&mut raw, k, v, fl_no)?;
        }

        out.push(raw);
    }

    Ok(out)
}

pub fn parse_realm(input: &str) -> Result<Realm, String> {
    if input.len() > MAX_FILE_BYTES {
        return Err("realm.yaml: file exceeds 64 KiB limit".to_owned());
    }

    let lines = preprocess_lines(input)?;
    let mut realm_name: Option<String> = None;
    let mut raw_daemons: Option<Vec<RawDaemon>> = None;
    let mut raw_adversaries: Option<Vec<RawAdversary>> = None;

    let mut idx = 0usize;
    while idx < lines.len() {
        let l = &lines[idx];
        if l.indent != 0 {
            return Err(err_at(l.no, "unexpected indentation at top level"));
        }
        let (key, val) = split_key_value(l.content, l.no)?;
        let line_no = l.no;
        idx += 1;
        match key {
            "realm" => {
                if realm_name.is_some() {
                    return Err(err_at(line_no, "duplicate 'realm' key"));
                }
                let parsed = parse_scalar(val, line_no)?;
                realm_name = Some(validate_name(&parsed, "realm", line_no)?);
            }
            "daemons" => {
                if raw_daemons.is_some() {
                    return Err(err_at(line_no, "duplicate 'daemons' key"));
                }
                raw_daemons = Some(parse_daemons_section(&lines, &mut idx, val, line_no)?);
            }
            "adversaries" => {
                if raw_adversaries.is_some() {
                    return Err(err_at(line_no, "duplicate 'adversaries' key"));
                }
                raw_adversaries = Some(parse_adversaries_section(&lines, &mut idx, val, line_no)?);
            }
            "adversary" => {
                return Err(err_at(
                    line_no,
                    "unknown key 'adversary' (use 'adversaries')",
                ));
            }
            other => {
                return Err(err_at(line_no, format!("unknown key '{other}'")));
            }
        }
    }

    let mut seen_familiars = HashSet::new();
    let mut daemons = Vec::new();
    for raw in raw_daemons.unwrap_or_default() {
        let (name_raw, name_line) = raw
            .name
            .ok_or_else(|| err_at(raw.start_line, "daemon is missing 'name'"))?;
        let name = validate_name(&name_raw, "name", name_line)?;

        let twin = match raw.twin {
            Some((t, ln)) => validate_twin(&t, ln)?,
            None => String::new(),
        };

        let (fam_raw, fam_line) = raw
            .familiar
            .ok_or_else(|| err_at(raw.start_line, "daemon is missing 'familiar'"))?;
        let familiar = validate_familiar(&fam_raw, fam_line)?;
        if !seen_familiars.insert(familiar.to_ascii_lowercase()) {
            return Err(err_at(
                fam_line,
                format!("duplicate familiar '{familiar}'"),
            ));
        }

        let (motif_raw, motif_line) = raw
            .motif
            .ok_or_else(|| err_at(raw.start_line, "daemon is missing 'motif'"))?;
        let motif = validate_motif(motif_raw, motif_line)?;

        let accent = match raw.accent {
            Some((a, ln)) => Some(parse_accent(&a, ln)?),
            None => None,
        };

        daemons.push(DaemonEntry {
            name,
            twin,
            familiar,
            motif,
            accent,
        });
    }

    let mut adversaries = Vec::new();
    for raw in raw_adversaries.unwrap_or_default() {
        let (name_raw, name_line) = raw
            .name
            .ok_or_else(|| err_at(raw.start_line, "adversary is missing 'name'"))?;
        let name = validate_name(&name_raw, "name", name_line)?;

        let twin = match raw.twin {
            Some((t, ln)) => validate_twin(&t, ln)?,
            None => String::new(),
        };

        let familiar = match raw.familiar {
            Some((f, ln)) => {
                let slug = validate_familiar(&f, ln)?;
                if !seen_familiars.insert(slug.to_ascii_lowercase()) {
                    return Err(err_at(ln, format!("duplicate familiar '{slug}'")));
                }
                Some(slug)
            }
            None => None,
        };

        adversaries.push(AdversaryEntry {
            name,
            twin,
            familiar,
        });
    }

    Ok(Realm {
        name: realm_name.unwrap_or_default(),
        daemons,
        adversaries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_REALM: &str = r##"
realm: Hearth
daemons:
  - name: Bram
    twin: tends the kiln
    familiar: bram
    motif: ["  ╱^╲  ", " ▄███▄ ", "  ▀█▀  "]
    accent: "#d8a478"
  - name: Cinder
    twin: sweeps ash
    familiar: cinder
    motif:
      - " ╲ │ ╱ "
      - " ─(◎)─ "
      - " ╱ │ ╲ "
adversaries:
  - name: Wraith
    twin: tests the wards
    familiar: wraith
  - name: Frost
    twin: creeps at the sill
"##;

    #[test]
    fn parses_valid_realm_with_daemons_adversaries_and_accents() {
        let realm = parse_realm(SAMPLE_REALM).unwrap();
        assert_eq!(realm.name, "Hearth");
        assert_eq!(realm.daemons.len(), 2);
        assert_eq!(realm.daemons[0].name, "Bram");
        assert_eq!(realm.daemons[0].twin, "tends the kiln");
        assert_eq!(realm.daemons[0].familiar, "bram");
        assert_eq!(realm.daemons[0].accent, Some(0xd8a478));
        assert_eq!(realm.daemons[1].name, "Cinder");
        assert_eq!(realm.daemons[1].accent, None);
        assert_eq!(realm.adversaries.len(), 2);
        assert_eq!(realm.adversaries[0].familiar.as_deref(), Some("wraith"));
        assert_eq!(realm.adversaries[1].familiar, None);
    }

    #[test]
    fn rejects_legacy_adversary_key() {
        let yaml = "realm: Hearth\nadversary:\n  name: Wraith\n";
        let err = parse_realm(yaml).unwrap_err();
        assert!(err.contains("adversary"), "unexpected error: {err}");
        assert!(err.contains("adversaries"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_wrong_width_motif_and_wrong_row_count() {
        let narrow = r#"
realm: Hearth
daemons:
  - name: Bram
    familiar: bram
    motif: ["  ╱^╲  ", "short", "  ▀█▀  "]
"#;
        let err = parse_realm(narrow).unwrap_err();
        assert!(err.contains("line 6"), "error should cite line: {err}");
        assert!(err.contains("5 cells"), "unexpected error: {err}");

        let two_rows = r#"
realm: Hearth
daemons:
  - name: Bram
    familiar: bram
    motif: ["  ╱^╲  ", " ▄███▄ "]
"#;
        let err = parse_realm(two_rows).unwrap_err();
        assert!(err.contains("3 rows"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_wide_characters_emoji_and_combining_marks_in_motif() {
        // 7 scalar values, but CJK ideograph occupies 2 cells.
        let cjk = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"       \", \"   中   \", \"       \"]\n";
        let err = parse_realm(cjk).unwrap_err();
        assert!(err.contains("non-single-cell"), "{err}");

        // 7 scalar values, but emoji occupies 2 cells.
        let emoji = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"       \", \"   🔥   \", \"       \"]\n";
        let err = parse_realm(emoji).unwrap_err();
        assert!(err.contains("non-single-cell"), "{err}");

        // 7 scalar values, but combining acute accent occupies 0 cells.
        let combining = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"       \", \"   e\\u0301  \", \"       \"]\n";
        let err = parse_realm(combining).unwrap_err();
        assert!(err.contains("non-single-cell"), "{err}");

        // Style-guide box drawing + crescent still accepted.
        let ok = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\" ▲ ▲ ▲ \", \" ╰─☾─╯ \", \"  ╱ ╲  \"]\n";
        assert!(parse_realm(ok).is_ok());

        // Dingbats with Emoji_Presentation=Yes must still be rejected.
        let dingbat_emoji = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"       \", \"   ✅   \", \"       \"]\n";
        assert!(parse_realm(dingbat_emoji).is_err());

        let sparkles = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"       \", \"   ✨   \", \"       \"]\n";
        assert!(parse_realm(sparkles).is_err());

        // Geometric shapes with Emoji_Presentation=Yes (◽ U+25FD, ◾ U+25FE) must be rejected.
        let white_med_small_sq = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"       \", \"   \\u25fd   \", \"       \"]\n";
        assert!(parse_realm(white_med_small_sq).is_err());

        let black_med_small_sq = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"       \", \"   \\u25fe   \", \"       \"]\n";
        assert!(parse_realm(black_med_small_sq).is_err());

        // Full-width ASCII must be rejected.
        let fullwidth = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"       \", \"   Ａ   \", \"       \"]\n";
        assert!(parse_realm(fullwidth).is_err());
    }

    #[test]
    fn accepts_all_required_motif_glyphs() {
        // Every glyph required by real realm files, using made-up daemon names:
        // ↓ ≡ ─ ━ │ ┃ ┌ ┐ └ ┘ ┬ ┴ ╋ ═ ╘ ╛ ╯ ╰ ╱ ╲ ▀ ▄ █ ▲ ▸ ▽ ▾ ◂ ◎ ◯ ☾ ✓ ✚
        let yaml = r#"
realm: Hearth
daemons:
  - name: Bram
    twin: checks marks
    familiar: bram
    motif:
      - "↓≡─━│┃┌"
      - "┐└┘┬┴╋═"
      - "╘╛╯╰╱╲▀"
  - name: Cinder
    twin: tends embers
    familiar: cinder
    motif:
      - "▄█▲▸▽▾◂"
      - "◎◯☾✓✚  "
      - "       "
"#;
        let realm = parse_realm(yaml).expect("all required motif glyphs must be accepted");
        assert_eq!(realm.daemons.len(), 2);
        let combined: String = realm
            .daemons
            .iter()
            .flat_map(|d| d.motif.iter())
            .cloned()
            .collect();
        for ch in [
            '↓', '≡', '─', '━', '│', '┃', '┌', '┐', '└', '┘', '┬', '┴', '╋', '═', '╘', '╛', '╯',
            '╰', '╱', '╲', '▀', '▄', '█', '▲', '▸', '▽', '▾', '◂', '◎', '◯', '☾', '✓', '✚',
        ] {
            assert!(combined.contains(ch), "missing required glyph {ch}");
        }
    }

    #[test]
    fn rejects_duplicate_familiar_across_daemons_and_adversaries() {
        let dup_daemon = r#"
realm: Hearth
daemons:
  - name: Bram
    familiar: bram
    motif: ["       ", "   B   ", "       "]
  - name: Bramble
    familiar: BRAM
    motif: ["       ", "   R   ", "       "]
"#;
        let err = parse_realm(dup_daemon).unwrap_err();
        assert!(err.contains("duplicate familiar"), "{err}");

        let dup_adv = r#"
realm: Hearth
daemons:
  - name: Bram
    familiar: bram
    motif: ["       ", "   B   ", "       "]
adversaries:
  - name: Wraith
    familiar: bram
"#;
        let err = parse_realm(dup_adv).unwrap_err();
        assert!(err.contains("duplicate familiar"), "{err}");
    }

    #[test]
    fn rejects_control_characters_in_name_and_motif() {
        let ctrl_name = "realm: Hearth\ndaemons:\n  - name: \"Bram\\x1b[31m\"\n    familiar: bram\n    motif: [\"       \", \"   B   \", \"       \"]\n";
        let err = parse_realm(ctrl_name).unwrap_err();
        assert!(err.contains("control character in name"), "{err}");
        assert!(err.contains("line 3"), "{err}");
        assert!(!sanitize::has_controls_single_line(&err));

        let newline_name = "realm: Hearth\ndaemons:\n  - name: \"Bram\\nFAKE\"\n    familiar: bram\n    motif: [\"       \", \"   B   \", \"       \"]\n";
        let err = parse_realm(newline_name).unwrap_err();
        assert!(err.contains("control character in name"), "{err}");

        let ctrl_motif = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"       \", \"  \\x1bB   \", \"       \"]\n";
        let err = parse_realm(ctrl_motif).unwrap_err();
        assert!(err.contains("motif row 2"), "{err}");
    }

    #[test]
    fn escapes_bidi_and_spoof_markers_in_display_text() {
        let bidi_yaml = "realm: \"Hearth\\u202e\"\ndaemons:\n  - name: \"Bram\\u202eevil\\u202c\"\n    twin: \"tends\\nFAKE LINE ⟦U+202E⟧\"\n    familiar: bram\n    motif: [\"       \", \"   B   \", \"       \"]\n";
        let realm = parse_realm(bidi_yaml).unwrap();
        assert!(!realm.name.contains('\u{202e}'));
        assert!(realm.name.contains("⟦U+202E⟧"));
        assert!(!realm.daemons[0].name.contains('\u{202e}'));
        assert!(realm.daemons[0].name.contains("⟦U+202E⟧"));
        assert!(!realm.daemons[0].twin.contains('\n'));
        assert!(realm.daemons[0].twin.contains("⟦U+000A⟧"));
        assert!(realm.daemons[0].twin.contains("⟦U+27E6⟧U+202E⟧"));

        let bidi_motif = "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"       \", \"  \\u202eB   \", \"       \"]\n";
        assert!(parse_realm(bidi_motif).is_err());
    }

    #[test]
    fn rejects_huge_rows_and_oversized_file() {
        let huge_motif = format!(
            "realm: Hearth\ndaemons:\n  - name: Bram\n    familiar: bram\n    motif: [\"{}\", \"   B   \", \"       \"]\n",
            "x".repeat(4000)
        );
        let err = parse_realm(&huge_motif).unwrap_err();
        assert!(err.contains("4000 cells"), "{err}");

        let huge_name = format!(
            "realm: Hearth\ndaemons:\n  - name: {}\n    familiar: bram\n    motif: [\"       \", \"   B   \", \"       \"]\n",
            "A".repeat(500)
        );
        let err = parse_realm(&huge_name).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");

        let huge_file = " ".repeat(MAX_FILE_BYTES + 10);
        let err = parse_realm(&huge_file).unwrap_err();
        assert!(err.contains("64 KiB"), "{err}");
    }

    #[test]
    fn rejects_ten_thousand_daemons_and_over_cap_adversaries() {
        // 10,000 daemons hits the 64 KiB cap (and even under 64 KiB hits MAX_DAEMONS=24).
        let mut ten_k = String::from("realm: Hearth\ndaemons:\n");
        for i in 0..10_000 {
            ten_k.push_str(&format!(
                "  - name: D{i}\n    familiar: f{i}\n    motif: [\"       \", \"   D   \", \"       \"]\n"
            ));
        }
        assert!(parse_realm(&ten_k).is_err());

        let mut twenty_five = String::from("realm: Hearth\ndaemons:\n");
        for i in 0..=MAX_DAEMONS {
            twenty_five.push_str(&format!(
                "  - name: D{i}\n    familiar: f{i}\n    motif: [\"       \", \"   D   \", \"       \"]\n"
            ));
        }
        let err = parse_realm(&twenty_five).unwrap_err();
        assert!(err.contains("too many daemons"), "{err}");

        let mut nine_adv = String::from("realm: Hearth\nadversaries:\n");
        for i in 0..=MAX_ADVERSARIES {
            nine_adv.push_str(&format!("  - name: A{i}\n"));
        }
        let err = parse_realm(&nine_adv).unwrap_err();
        assert!(err.contains("too many adversaries"), "{err}");
    }

    #[test]
    fn watcher_reloads_only_when_mtime_changes_and_handles_removal() {
        let dir = std::env::temp_dir().join(format!(
            "summonr-realm-watch-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("realm.yaml");

        let mut watcher = RealmWatcher::default();
        assert_eq!(watcher.poll(Some(&path)), &RealmLoad::default());
        assert_eq!(watcher.read_count(), 0);

        fs::write(&path, SAMPLE_REALM).unwrap();
        let first = watcher.poll(Some(&path)).clone();
        assert!(first.error.is_none());
        assert_eq!(first.realm.as_ref().unwrap().name, "Hearth");
        assert_eq!(watcher.read_count(), 1);

        // Second poll with unchanged file does not re-read.
        let second = watcher.poll(Some(&path)).clone();
        assert_eq!(second, first);
        assert_eq!(watcher.read_count(), 1);

        // Editing the file changes length/mtime and triggers a reload.
        fs::write(&path, "realm: UpdatedHearth\ndaemons: []\n").unwrap();
        let third = watcher.poll(Some(&path)).clone();
        assert_eq!(third.realm.as_ref().unwrap().name, "UpdatedHearth");
        assert_eq!(watcher.read_count(), 2);

        // Removing the file falls back cleanly to no-file view.
        fs::remove_file(&path).unwrap();
        let fourth = watcher.poll(Some(&path)).clone();
        assert_eq!(fourth, RealmLoad::default());

        let _ = fs::remove_dir_all(&dir);
    }
}
