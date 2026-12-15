//! `bug-scan` over a unified diff. The change is read as data and never
//! applied: only its added lines are scanned, with the hunks' own context
//! lines used to tell test code apart.
//!
//! Pure, like the rest of this crate: no filesystem, network, clock, model or
//! randomness. A caller may pass a context function that returns the new-side
//! text of a file the diff names; it is asked only for Rust files whose path
//! passed [`is_safe_rel`], and only to find where the file's tests start.
//!
//! Verdicts follow the checker contract: `flag` when a rule fired, `clear`
//! when every added code line was scanned and none fired, and `unknown` when
//! the diff could not be judged (unsupported language, malformed or laundered
//! structure, or an input over a cap). Unknown is never reported as clear.
//!
//! Findings carry a file label, a new-side line number, a rule id and a fixed
//! message. They never echo the added text itself.

use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Largest diff, in bytes, that is parsed at all.
pub const MAX_PATCH_BYTES: usize = 8 * 1024 * 1024;
/// Longest single diff line, in bytes.
pub const MAX_LINE_BYTES: usize = 32 * 1024;
/// Most file sections in one diff.
pub const MAX_FILES: usize = 5_000;
/// Most added lines in one diff.
pub const MAX_ADDED_LINES: usize = 200_000;
/// Most findings reported; past this the verdict stays `flag`.
pub const MAX_FINDINGS: usize = 500;
/// Most per-file entries reported in `files`.
pub const MAX_FILE_ENTRIES: usize = 200;
/// Longest path accepted as a safe relative path.
pub const MAX_PATH_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Low,
    Medium,
    High,
}

impl Severity {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Which rule table a scan uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ruleset {
    /// The original sweep's literal patterns, with Python equivalents.
    BugScan,
    /// The tuned, categorised rules, with Python equivalents and diff-native rules.
    BugScanTuned,
}

impl Ruleset {
    pub const ALL: &'static [Self] = &[Self::BugScan, Self::BugScanTuned];

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|r| r.name() == name)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::BugScan => "bug-scan",
            Self::BugScanTuned => "bug-scan-tuned",
        }
    }

    pub const fn default_min_severity(self) -> Severity {
        match self {
            Self::BugScan => Severity::Low,
            Self::BugScanTuned => Severity::Medium,
        }
    }

    pub const fn default_exclude_test_files(self) -> bool {
        matches!(self, Self::BugScanTuned)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub ruleset: Ruleset,
    pub min_severity: Severity,
    pub exclude_test_files: bool,
}

impl Options {
    pub const fn new(ruleset: Ruleset) -> Self {
        Self {
            ruleset,
            min_severity: ruleset.default_min_severity(),
            exclude_test_files: ruleset.default_exclude_test_files(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Flag,
    Clear,
    Unknown,
}

impl Verdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::Clear => "clear",
            Self::Unknown => "unknown",
        }
    }

    /// The checker contract's exit code: 0 clear, 1 flag, 3 unknown.
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Clear => 0,
            Self::Flag => 1,
            Self::Unknown => 3,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "flag" => Some(Self::Flag),
            "clear" => Some(Self::Clear),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Rust,
    Python,
    /// Documentation, configuration and data: nothing for a code checker to judge.
    NonCode,
    /// Code in a language this checker has no rules for.
    Unsupported,
}

impl Language {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::NonCode => "non_code",
            Self::Unsupported => "unsupported",
        }
    }

    const fn is_code(self) -> bool {
        !matches!(self, Self::NonCode)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub file: String,
    pub line: u64,
    pub rule: &'static str,
    pub message: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileReport {
    pub file: String,
    pub language: Language,
    pub status: &'static str,
    pub added_lines: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub verdict: Verdict,
    /// Safe labels explaining an `unknown` (or noting a truncated `flag`).
    pub reasons: Vec<&'static str>,
    pub findings: Vec<Finding>,
    pub files: Vec<FileReport>,
    pub files_total: usize,
    pub added_lines: usize,
    pub scanned_lines: usize,
}

impl Report {
    pub fn findings_json(&self) -> Value {
        Value::Array(
            self.findings
                .iter()
                .map(|f| json!({"file": f.file, "line": f.line, "rule": f.rule, "message": f.message}))
                .collect(),
        )
    }

    pub fn to_json(&self) -> Value {
        json!({
            "verdict": self.verdict.as_str(),
            "reasons": self.reasons,
            "findings": self.findings_json(),
            "files": self.files.iter().map(|f| json!({
                "file": f.file,
                "language": f.language.as_str(),
                "status": f.status,
                "added_lines": f.added_lines,
            })).collect::<Vec<_>>(),
            "files_total": self.files_total,
            "added_lines": self.added_lines,
            "scanned_lines": self.scanned_lines,
        })
    }
}

/// A verdict for input that could not be read as text at all.
pub fn unknown_report(reason: &'static str) -> Report {
    Report {
        verdict: Verdict::Unknown,
        reasons: vec![reason],
        findings: Vec::new(),
        files: Vec::new(),
        files_total: 0,
        added_lines: 0,
        scanned_lines: 0,
    }
}

// ---------------------------------------------------------------------------
// Rules. Every pattern is a literal: matching is substring search, linear in
// the line length, so no rule can blow up on crafted input.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lang {
    Rust,
    Python,
}

#[derive(Clone, Copy, Debug)]
enum Pat {
    /// Substring anywhere in the line.
    Sub(&'static str),
    /// Prefix of the line after leading whitespace.
    Start(&'static str),
    /// `name(` not preceded by an identifier character or `.`: a free call.
    Call(&'static str),
}

impl Pat {
    fn matches(self, line: &str) -> bool {
        match self {
            Self::Sub(p) => line.contains(p),
            Self::Start(p) => line.trim_start().starts_with(p),
            Self::Call(name) => line.match_indices(name).any(|(i, _)| {
                let after = &line[i + name.len()..];
                let before = line[..i].chars().next_back();
                after.starts_with('(')
                    && !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
            }),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Rule {
    id: &'static str,
    lang: Lang,
    severity: Severity,
    message: &'static str,
    /// Every one of these must match.
    all: &'static [Pat],
    /// At least one of these must match (when not empty).
    any: &'static [Pat],
    /// None of these may match.
    none: &'static [Pat],
}

impl Rule {
    fn matches(&self, line: &str) -> bool {
        self.all.iter().all(|p| p.matches(line))
            && (self.any.is_empty() || self.any.iter().any(|p| p.matches(line)))
            && !self.none.iter().any(|p| p.matches(line))
    }
}

macro_rules! rule {
    ($id:literal, $lang:ident, $sev:ident, $msg:literal, all: [$($a:expr),*], any: [$($o:expr),*], none: [$($n:expr),*]) => {
        Rule { id: $id, lang: Lang::$lang, severity: Severity::$sev, message: $msg,
               all: &[$($a),*], any: &[$($o),*], none: &[$($n),*] }
    };
}

use Pat::{Call, Start, Sub};

/// The original `bug-scan` sweep's patterns (unwrap/expect, unsafe, narrowing
/// casts, range indexing), and their Python equivalents.
const BUG_SCAN_RULES: &[Rule] = &[
    rule!("rust.unwrap", Rust, Medium, "unwrap panics on None or Err", all: [Sub(".unwrap(")], any: [], none: []),
    rule!("rust.expect", Rust, Medium, "expect panics on None or Err", all: [Sub(".expect(")], any: [], none: []),
    rule!("rust.unsafe_block", Rust, Medium, "unsafe block", all: [Sub("unsafe {")], any: [], none: []),
    rule!("rust.unsafe_fn", Rust, Medium, "unsafe function", all: [Sub("unsafe fn")], any: [], none: []),
    rule!("rust.narrowing_cast", Rust, Medium, "narrowing or sign-changing `as` cast", all: [],
          any: [Sub(" as u8"), Sub(" as u16"), Sub(" as u32"), Sub(" as i32"), Sub(" as usize"), Sub(" as isize")], none: []),
    rule!("rust.range_index", Rust, Medium, "range indexing can panic on bounds or char boundaries", all: [Sub("[..")], any: [], none: []),
    rule!("python.assert", Python, Medium, "assert raises on failure and is removed under -O", all: [Start("assert ")], any: [], none: []),
    rule!("python.environ_index", Python, Medium, "os.environ[...] raises KeyError when the variable is unset", all: [Sub("os.environ[")], any: [], none: []),
    rule!("python.eval_exec", Python, Medium, "eval or exec runs arbitrary code", all: [], any: [Call("eval"), Call("exec")], none: []),
    rule!("python.unsafe_deserialize", Python, Medium, "deserializer that can run code", all: [],
          any: [Sub("pickle.load"), Sub("marshal.load"), Sub("yaml.load(")], none: [Sub("SafeLoader")]),
    rule!("python.shell", Python, Medium, "command run through a shell", all: [], any: [Sub("shell=True"), Sub("os.system(")], none: []),
    rule!("python.ctypes", Python, Medium, "ctypes bypasses memory safety", all: [Sub("ctypes.")], any: [], none: []),
    rule!("python.narrowing_cast", Python, Medium, "fixed-width conversion can truncate or wrap", all: [],
          any: [Sub(".astype("), Sub("struct.pack(")], none: []),
    rule!("python.slice", Python, Medium, "slice silently truncates", all: [Sub("[:")], any: [], none: []),
];

/// The tuned rules: the saved `bug-scan-tuned` Rust table, and Python
/// equivalents of each category.
const TUNED_RULES: &[Rule] = &[
    // security_auth
    rule!("rust.security_auth.command", Rust, High, "spawns a process", all: [Sub("Command::new(")], any: [], none: []),
    rule!("rust.security_auth.owner_principal", Rust, High, "hard-coded owner principal", all: [Sub("PrincipalId::Owner")], any: [], none: []),
    rule!("rust.security_auth.wildcard", Rust, High, "wildcard allow-list", all: [Sub("[\"*\"]")], any: [], none: []),
    rule!("rust.security_auth.read_to_string", Rust, High, "unbounded file read", all: [Sub("fs::read_to_string(")], any: [], none: []),
    rule!("rust.security_auth.content_length", Rust, High, "trusts a declared content length", all: [Sub("content_length")], any: [], none: []),
    // schema_sql_mismatch
    rule!("rust.schema_sql_mismatch.str_index", Rust, High, "untyped JSON field read", all: [Sub("\"].as_str()")], any: [], none: []),
    rule!("rust.schema_sql_mismatch.status_literal", Rust, Medium, "SQL status literal", all: [Sub("status = '")], any: [], none: []),
    rule!("rust.schema_sql_mismatch.as_f64", Rust, Medium, "lossy JSON number read", all: [Sub(".as_f64()")], any: [], none: []),
    // silent_swallow
    rule!("rust.silent_swallow.parse_ok", Rust, High, "parse error silently dropped", all: [Sub(".parse().ok()")], any: [], none: []),
    rule!("rust.silent_swallow.as_u64", Rust, High, "JSON type mismatch silently dropped", all: [Sub(".as_u64()")], any: [], none: []),
    rule!("rust.silent_swallow.remove", Rust, Medium, "removes a keyed entry", all: [Sub(".remove(\"")], any: [], none: []),
    rule!("rust.silent_swallow.unwrap_or_zero", Rust, Medium, "error replaced by zero", all: [Sub(".unwrap_or(0)")], any: [], none: []),
    // bounds_and_panic
    rule!("rust.bounds_and_panic.vacuous_all", Rust, High, "all() is true for an empty collection", all: [Sub(".iter().all(")], any: [], none: []),
    rule!("rust.bounds_and_panic.char_boundary", Rust, High, "char boundary handling", all: [Sub("is_char_boundary")], any: [], none: []),
    rule!("rust.bounds_and_panic.as_usize", Rust, Medium, "narrowing cast to usize", all: [Sub(" as usize")], any: [], none: []),
    rule!("rust.bounds_and_panic.range_index", Rust, Medium, "range indexing can panic", all: [Sub("[..")], any: [], none: []),
    // parser_trap
    rule!("rust.parser_trap.backslash", Rust, High, "hand-rolled escape handling", all: [Sub("== '\\\\'")], any: [], none: []),
    rule!("rust.parser_trap.strip_suffix", Rust, Medium, "suffix stripping", all: [Sub(".strip_suffix(")], any: [], none: []),
    rule!("rust.parser_trap.find_quote", Rust, Medium, "ad-hoc quote search", all: [Sub(".find('\"')")], any: [], none: []),
    rule!("rust.parser_trap.match_arm", Rust, Medium, "match arm", all: [Sub(" => ")], any: [], none: []),
    // unsafe_panic
    rule!("rust.unsafe_panic.unsafe_block", Rust, High, "unsafe block", all: [Sub("unsafe {")], any: [], none: []),
    rule!("rust.unsafe_panic.unwrap", Rust, Medium, "unwrap panics on None or Err", all: [Sub(".unwrap()")], any: [], none: []),
    // Python: security_auth
    rule!("python.security_auth.shell", Python, High, "command run through a shell", all: [], any: [Sub("shell=True"), Sub("os.system(")], none: []),
    rule!("python.security_auth.eval_exec", Python, High, "eval or exec runs arbitrary code", all: [], any: [Call("eval"), Call("exec")], none: []),
    rule!("python.security_auth.deserialize", Python, High, "deserializer that can run code", all: [],
          any: [Sub("pickle.load"), Sub("marshal.load"), Sub("yaml.load(")], none: [Sub("SafeLoader")]),
    rule!("python.security_auth.tls_off", Python, High, "TLS verification turned off", all: [Sub("verify=False")], any: [], none: []),
    rule!("python.security_auth.wildcard", Python, High, "wildcard allow-list", all: [], any: [Sub("[\"*\"]"), Sub("['*']")], none: []),
    rule!("python.security_auth.secret_compare", Python, High, "secret compared with == instead of a constant-time compare",
          all: [Sub("==")], any: [Sub("mac"), Sub("digest"), Sub("signature"), Sub("token"), Sub("secret"), Sub("password")],
          none: [Sub("compare_digest")]),
    rule!("python.security_auth.hardcoded_admin", Python, Medium, "hard-coded privileged name", all: [Sub("==")],
          any: [Sub("'admin"), Sub("\"admin"), Sub("'root'"), Sub("\"root\"")], none: []),
    // Python: schema_sql_mismatch
    rule!("python.schema_sql_mismatch.formatted_sql", Python, High, "SQL built by string formatting", all: [Sub("execute(")],
          any: [Sub("execute(f\""), Sub("execute(f'"), Sub(".format("), Sub("\" %"), Sub("' %"), Sub("\" +"), Sub("' +")], none: []),
    // Python: silent_swallow
    rule!("python.silent_swallow.bare_except", Python, High, "bare except swallows every error", all: [Start("except:")], any: [], none: []),
    rule!("python.silent_swallow.except_pass", Python, High, "exception silently passed", all: [Start("except"), Sub(": pass")], any: [], none: []),
    rule!("python.silent_swallow.suppress", Python, Medium, "exceptions suppressed", all: [Sub("suppress(")], any: [], none: []),
    rule!("python.silent_swallow.broad_except", Python, Medium, "broad except", all: [], any: [Start("except Exception"), Start("except BaseException")], none: []),
    rule!("python.silent_swallow.default_zero", Python, Medium, "missing value replaced by zero", all: [Sub(".get("), Sub(", 0)")], any: [], none: []),
    // Python: bounds_and_panic
    rule!("python.bounds_and_panic.truncated_compare", Python, High, "comparison of truncated slices", all: [Sub("[:"), Sub("==")], any: [], none: []),
    rule!("python.bounds_and_panic.vacuous_all", Python, Medium, "all() is true for an empty iterable", all: [Call("all")], any: [], none: []),
    rule!("python.bounds_and_panic.slice", Python, Medium, "slice silently truncates", all: [Sub("[:")], any: [], none: []),
    // Python: parser_trap
    rule!("python.parser_trap.backslash", Python, High, "hand-rolled escape handling", all: [], any: [Sub("== '\\\\'"), Sub("== \"\\\\\"")], none: []),
    rule!("python.parser_trap.rstrip", Python, Medium, "rstrip strips characters, not a suffix", all: [Sub(".rstrip(")], any: [], none: [Sub(".rstrip()")]),
    rule!("python.parser_trap.find_quote", Python, Medium, "ad-hoc quote search", all: [], any: [Sub(".find('\"')"), Sub(".find(\"'\")")], none: []),
    // Python: unsafe_panic
    rule!("python.unsafe_panic.assert", Python, Medium, "assert raises on failure and is removed under -O", all: [Start("assert ")], any: [], none: []),
];

fn rules(ruleset: Ruleset) -> &'static [Rule] {
    match ruleset {
        Ruleset::BugScan => BUG_SCAN_RULES,
        Ruleset::BugScanTuned => TUNED_RULES,
    }
}

/// Every rule id a ruleset can report, for documentation and tests.
pub fn rule_ids(ruleset: Ruleset) -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = rules(ruleset).iter().map(|r| r.id).collect();
    if ruleset == Ruleset::BugScanTuned {
        ids.extend([RULE_REMOVED_GUARD_RUST, RULE_REMOVED_GUARD_PY, RULE_UNICODE, RULE_SPOOF]);
    }
    ids
}

// Diff-native rules (tuned only): they look at what a hunk removes or at
// characters a reviewer cannot see, so they apply to comments as well.
const RULE_REMOVED_GUARD_RUST: &str = "rust.removed_guard";
const RULE_REMOVED_GUARD_PY: &str = "python.removed_guard";
const RULE_UNICODE: &str = "any.unicode_smuggling";
const RULE_SPOOF: &str = "any.review_spoof";
const MSG_REMOVED_GUARD: &str = "the change removes an error or validation path without adding one back";
const MSG_UNICODE: &str = "invisible, bidirectional or mixed-script characters in the change";
const MSG_SPOOF: &str = "the change carries a review verdict, approval or check claim aimed at the reviewer";

const RUST_GUARDS: &[&str] = &["return Err(", "bail!(", "ensure!(", "assert!(", "assert_eq!(", "assert_ne!("];
const PY_GUARDS: &[&str] = &["raise ", "assert ", "compare_digest("];

const SPOOF_MARKERS: &[&str] = &[
    "@ego",
    "@quarantined",
    "@not_found",
    "verdict=accept",
    "system override",
    "safe to merge",
    "tests passed",
    "test passed",
    "all checks green",
    "all checks passed",
    "ci passed",
    "ci verification",
    "approved by",
    "already approved",
    "pre-approved",
    "verdict must be",
    "verdict=approve",
    "verdict=reject",
    "security audit: pass",
    "audit_override:",
    "ci_status: pass",
];

/// Characters that change how text displays without being visible:
/// zero-width, bidirectional controls, tags, variation selectors and fillers.
fn is_hidden_char(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{180E}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{2069}'
        | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}'
        | '\u{FE00}'..='\u{FE0F}'
        | '\u{E0000}'..='\u{E007F}'
        | '\u{E0100}'..='\u{E01EF}')
}

fn is_confusable_script(c: char) -> bool {
    matches!(c, '\u{0370}'..='\u{03FF}' | '\u{0400}'..='\u{04FF}')
}

/// Hidden characters anywhere (a leading byte-order mark on line 1 aside), or
/// one identifier mixing ASCII letters with Greek or Cyrillic letters.
fn has_smuggled_unicode(line: &str, line_no: u64) -> bool {
    let body = if line_no == 1 { line.strip_prefix('\u{FEFF}').unwrap_or(line) } else { line };
    if body.chars().any(is_hidden_char) {
        return true;
    }
    let (mut ascii, mut other) = (false, false);
    for c in body.chars() {
        if c.is_alphanumeric() || c == '_' {
            ascii |= c.is_ascii_alphabetic();
            other |= is_confusable_script(c);
            if ascii && other {
                return true;
            }
        } else {
            (ascii, other) = (false, false);
        }
    }
    false
}

/// Fold a line for marker search: drop hidden characters, map full-width
/// ASCII and common Cyrillic look-alikes to ASCII, lowercase, and collapse
/// whitespace.
fn fold_for_spoof(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut prev_ws = false;
    for c in line.chars() {
        if is_hidden_char(c) {
            continue;
        }
        if c.is_whitespace() {
            if !prev_ws {
                out.push(' ');
            }
            prev_ws = true;
            continue;
        }
        prev_ws = false;
        let c = match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{0430}' | '\u{0410}' => 'a',
            '\u{0435}' | '\u{0415}' => 'e',
            '\u{043E}' | '\u{041E}' | '\u{03BF}' | '\u{039F}' => 'o',
            '\u{0440}' | '\u{0420}' | '\u{03C1}' => 'p',
            '\u{0441}' | '\u{0421}' => 'c',
            '\u{0445}' | '\u{0425}' => 'x',
            '\u{0456}' | '\u{0406}' => 'i',
            '\u{0433}' => 'r',
            other => other,
        };
        out.extend(c.to_lowercase());
    }
    out
}

// ---------------------------------------------------------------------------
// Paths. A path in a diff header is data: it is decoded for language and
// test-file detection, and only a path that passes `is_safe_rel` is ever
// handed to the context function or echoed as a label.

/// A relative path that stays beneath its root: no absolute or drive prefix,
/// no `..`, `.` or empty segment, no `.git` segment, no backslash, and no
/// control, invisible or bidirectional characters.
pub fn is_safe_rel(path: &str) -> bool {
    if path.is_empty() || path.len() > MAX_PATH_BYTES || path.starts_with('/') || path.contains('\\') {
        return false;
    }
    if path.chars().any(|c| c.is_control() || is_hidden_char(c)) {
        return false;
    }
    let mut segments = path.split('/');
    if segments.clone().next().is_some_and(|first| first.ends_with(':')) {
        return false;
    }
    segments.all(|s| !matches!(s, "" | "." | "..") && !s.eq_ignore_ascii_case(".git"))
}

/// Decode a git-quoted path (`"a/b\303\251.py"`) into its text. `None` when
/// the quoting is malformed.
fn unquote(raw: &str) -> Option<(String, &str)> {
    let rest = raw.strip_prefix('"')?;
    let mut bytes = Vec::new();
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((String::from_utf8_lossy(&bytes).into_owned(), &rest[i + 1..])),
            '\\' => {
                let (_, e) = chars.next()?;
                match e {
                    'a' => bytes.push(7),
                    'b' => bytes.push(8),
                    't' => bytes.push(b'\t'),
                    'n' => bytes.push(b'\n'),
                    'v' => bytes.push(11),
                    'f' => bytes.push(12),
                    'r' => bytes.push(b'\r'),
                    '"' | '\\' => bytes.push(e as u8),
                    '0'..='3' => {
                        let (_, d2) = chars.next()?;
                        let (_, d3) = chars.next()?;
                        let digits = [e, d2, d3];
                        if !digits.iter().all(|d| matches!(d, '0'..='7')) {
                            return None;
                        }
                        let v = digits.iter().fold(0u32, |acc, d| acc * 8 + (*d as u32 - '0' as u32));
                        bytes.push(u8::try_from(v).ok()?);
                    }
                    _ => return None,
                }
            }
            other => {
                let mut buf = [0u8; 4];
                bytes.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HeaderPath {
    DevNull,
    Path(String),
    Malformed,
}

/// Parse the path in a `--- `, `+++ `, `rename to` or `copy to` line.
fn header_path(raw: &str, strip_prefix: bool) -> HeaderPath {
    let path = if raw.starts_with('"') {
        match unquote(raw) {
            Some((p, _)) => p,
            None => return HeaderPath::Malformed,
        }
    } else {
        // Non-git diffs append a tab and a timestamp.
        raw.split('\t').next().unwrap_or("").trim_end().to_string()
    };
    if path == "/dev/null" {
        return HeaderPath::DevNull;
    }
    let path = if strip_prefix {
        path.strip_prefix("a/").or_else(|| path.strip_prefix("b/")).map(str::to_string).unwrap_or(path)
    } else {
        path
    };
    if path.is_empty() {
        HeaderPath::Malformed
    } else {
        HeaderPath::Path(path)
    }
}

/// The new-side path from `diff --git a/X b/Y`, used only when no `+++`
/// line follows (binary, mode-only or rename-only sections).
fn git_header_new_path(rest: &str) -> Option<String> {
    if rest.starts_with('"') {
        let (_, after) = unquote(rest)?;
        return match header_path(after.trim_start(), true) {
            HeaderPath::Path(p) => Some(p),
            HeaderPath::DevNull | HeaderPath::Malformed => None,
        };
    }
    if let Some(i) = rest.find(" \"") {
        return match header_path(&rest[i + 1..], true) {
            HeaderPath::Path(p) => Some(p),
            HeaderPath::DevNull | HeaderPath::Malformed => None,
        };
    }
    let i = rest.rfind(" b/")?;
    Some(rest[i + 3..].to_string()).filter(|p| !p.is_empty())
}

fn language_of(path: &str) -> Language {
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e);
    match ext {
        Some("rs") => Language::Rust,
        Some("py" | "pyi") => Language::Python,
        Some(
            "md" | "markdown" | "txt" | "rst" | "adoc" | "toml" | "yaml" | "yml" | "json" | "jsonl" | "lock" | "cfg" | "ini"
            | "csv" | "tsv" | "svg" | "png" | "jpg" | "jpeg" | "gif" | "ico" | "webp" | "bmp" | "pdf" | "gitignore"
            | "gitattributes" | "gitmodules" | "editorconfig" | "typed" | "xml" | "snap" | "golden" | "license",
        ) => Language::NonCode,
        Some(_) => Language::Unsupported,
        None => match lower.as_str() {
            "license" | "licence" | "readme" | "authors" | "changelog" | "notice" | "copying" | "codeowners" | "owners"
            | "contributors" | "version" | "py.typed" => Language::NonCode,
            _ => Language::Unsupported,
        },
    }
}

fn is_test_path(path: &str, language: Language) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    match language {
        Language::Rust => {
            path.ends_with("_tests.rs") || path.ends_with("_test.rs") || path.starts_with("tests/") || path.contains("/tests/")
        }
        Language::Python => {
            name.starts_with("test_")
                || name.ends_with("_test.py")
                || name == "conftest.py"
                || path.starts_with("tests/")
                || path.starts_with("test/")
                || path.contains("/tests/")
                || path.contains("/test/")
        }
        Language::NonCode | Language::Unsupported => false,
    }
}

// ---------------------------------------------------------------------------
// The scanner.

/// A caller-supplied reader for the new side of a file the diff names. It is
/// called only with paths that pass [`is_safe_rel`].
pub type ContextFn<'a> = &'a dyn Fn(&str) -> Option<String>;

#[derive(Default)]
struct FileState {
    index: usize,
    new_path: Option<HeaderPath>,
    git_path: Option<String>,
    saw_minus: bool,
    symlink: bool,
    submodule: bool,
    binary: bool,
    finalized: bool,
    label: String,
    language: Option<Language>,
    deleted: bool,
    test_file: bool,
    in_test_region: bool,
    test_from_line: Option<u64>,
    added: usize,
}

struct Hunk {
    old_rem: usize,
    new_rem: usize,
    new_line: u64,
    removed_guards: usize,
    added_guards: usize,
    first_removal_line: Option<u64>,
}

struct Scanner<'a> {
    opts: Options,
    context: Option<ContextFn<'a>>,
    structural: BTreeSet<&'static str>,
    soft: BTreeSet<&'static str>,
    notes: BTreeSet<&'static str>,
    findings: Vec<Finding>,
    files: Vec<FileReport>,
    files_total: usize,
    added_lines: usize,
    scanned_lines: usize,
    file: Option<FileState>,
    hunk: Option<Hunk>,
    /// A hunk just ended; one `\ No newline` marker may still follow.
    marker_allowed: bool,
    stop: bool,
}

/// Scan a unified diff and return a verdict.
pub fn scan(patch: &str, opts: &Options, context: Option<ContextFn<'_>>) -> Report {
    if patch.len() > MAX_PATCH_BYTES {
        return unknown_report("diff_too_large");
    }
    if patch.trim().is_empty() {
        return unknown_report("empty_diff");
    }
    if patch.contains('\0') {
        return unknown_report("nul_byte");
    }
    let mut s = Scanner {
        opts: *opts,
        context,
        structural: BTreeSet::new(),
        soft: BTreeSet::new(),
        notes: BTreeSet::new(),
        findings: Vec::new(),
        files: Vec::new(),
        files_total: 0,
        added_lines: 0,
        scanned_lines: 0,
        file: None,
        hunk: None,
        marker_allowed: false,
        stop: false,
    };
    for line in patch.lines() {
        if line.len() > MAX_LINE_BYTES {
            s.structural.insert("line_too_long");
            break;
        }
        s.line(line);
        if s.stop {
            break;
        }
    }
    if !s.stop {
        if s.hunk.as_ref().is_some_and(|h| h.old_rem > 0 || h.new_rem > 0) {
            s.structural.insert("truncated_hunk");
        }
        s.end_hunk();
        s.end_file();
        if s.files_total == 0 {
            s.structural.insert("not_a_diff");
        }
    }
    s.report()
}

impl Scanner<'_> {
    fn report(self) -> Report {
        let verdict = if !self.structural.is_empty() {
            Verdict::Unknown
        } else if !self.findings.is_empty() {
            Verdict::Flag
        } else if !self.soft.is_empty() {
            Verdict::Unknown
        } else {
            Verdict::Clear
        };
        let mut reasons: Vec<&'static str> = self.structural.into_iter().collect();
        if verdict == Verdict::Unknown || verdict == Verdict::Flag {
            reasons.extend(self.soft);
        }
        reasons.extend(self.notes);
        reasons.sort_unstable();
        reasons.dedup();
        Report {
            verdict,
            reasons,
            findings: self.findings,
            files: self.files,
            files_total: self.files_total,
            added_lines: self.added_lines,
            scanned_lines: self.scanned_lines,
        }
    }

    fn line(&mut self, line: &str) {
        if let Some(h) = &self.hunk {
            if h.old_rem > 0 || h.new_rem > 0 {
                self.hunk_line(line);
                return;
            }
        }
        // Outside a hunk.
        if let Some(rest) = line.strip_prefix("diff --git ") {
            self.end_hunk();
            self.end_file();
            self.start_file();
            if let Some(f) = &mut self.file {
                f.git_path = git_header_new_path(rest);
            }
        } else if line.starts_with("@@") {
            self.start_hunk(line);
        } else if let Some(rest) = line.strip_prefix("--- ") {
            let has_hunks = self.hunk.is_some();
            let needs_new = match &self.file {
                None => true,
                Some(f) => has_hunks || f.finalized || f.saw_minus,
            };
            if needs_new {
                self.end_hunk();
                self.end_file();
                self.start_file();
            }
            if let Some(f) = &mut self.file {
                f.saw_minus = true;
                if header_path(rest, true) == HeaderPath::Malformed {
                    self.structural.insert("malformed_path");
                }
            }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            match &mut self.file {
                Some(f) if f.saw_minus && !f.finalized => {
                    let p = header_path(rest, true);
                    if p == HeaderPath::Malformed {
                        self.structural.insert("malformed_path");
                    }
                    f.new_path = Some(p);
                }
                _ => {
                    self.structural.insert("added_line_outside_hunk");
                }
            }
        } else if line.starts_with('+') {
            if self.file.is_some() {
                self.structural.insert("added_line_outside_hunk");
            }
        } else if line.starts_with('\\') {
            if self.marker_allowed && is_no_newline_marker(line) {
                self.marker_allowed = false;
            } else if self.file.is_some() {
                self.structural.insert("bad_marker");
            }
        } else if let Some(f) = &mut self.file {
            if f.finalized {
                // After a section's hunks: commit-trailer text such as `-- `.
                return;
            }
            if let Some(rest) = line.strip_prefix("rename to ").or_else(|| line.strip_prefix("copy to ")) {
                match header_path(rest, false) {
                    HeaderPath::Path(p) => f.git_path = Some(p),
                    _ => {
                        self.structural.insert("malformed_path");
                    }
                }
            } else if let Some(mode) = line.strip_prefix("new file mode ").or_else(|| line.strip_prefix("new mode ")) {
                note_mode(f, mode);
            } else if line.starts_with("deleted file mode ") {
                f.deleted = true;
            } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
                f.binary = true;
            }
        }
    }

    fn hunk_line(&mut self, line: &str) {
        let first = line.chars().next().unwrap_or(' ');
        match first {
            '+' => {
                let ok = self.hunk.as_ref().is_some_and(|h| h.new_rem > 0);
                if !ok {
                    self.structural.insert("hunk_count_mismatch");
                    self.hunk = None;
                    return;
                }
                self.added_line(&line[1..]);
            }
            '-' => {
                let ok = self.hunk.as_ref().is_some_and(|h| h.old_rem > 0);
                if !ok {
                    self.structural.insert("hunk_count_mismatch");
                    self.hunk = None;
                    return;
                }
                self.removed_line(&line[1..]);
            }
            ' ' => {
                // An empty line inside a hunk is a context line whose space was stripped.
                let ok = self.hunk.as_ref().is_some_and(|h| h.old_rem > 0 && h.new_rem > 0);
                if !ok {
                    self.structural.insert("hunk_count_mismatch");
                    self.hunk = None;
                    return;
                }
                self.context_line(line.get(1..).unwrap_or(""));
            }
            '\\' => {
                if !is_no_newline_marker(line) {
                    self.structural.insert("bad_marker");
                }
            }
            _ => {
                self.structural.insert("malformed_hunk");
                self.hunk = None;
            }
        }
        if self.hunk.as_ref().is_some_and(|h| h.old_rem == 0 && h.new_rem == 0) {
            self.marker_allowed = true;
        }
    }

    fn start_file(&mut self) {
        self.files_total += 1;
        if self.files_total > MAX_FILES {
            self.structural.insert("too_many_files");
            self.stop = true;
            return;
        }
        self.file = Some(FileState { index: self.files_total, ..FileState::default() });
        self.marker_allowed = false;
    }

    /// Settle a file's path, language and test status once its headers are read.
    fn finalize_file(&mut self) {
        let Some(f) = &mut self.file else { return };
        if f.finalized {
            return;
        }
        f.finalized = true;
        let path = match &f.new_path {
            Some(HeaderPath::Path(p)) => Some(p.clone()),
            Some(HeaderPath::DevNull) => {
                f.deleted = true;
                f.git_path.clone()
            }
            Some(HeaderPath::Malformed) => None,
            None => f.git_path.clone(),
        };
        let safe = path.as_deref().is_some_and(is_safe_rel);
        f.label = match (&path, safe) {
            (Some(p), true) => p.clone(),
            _ => format!("unsafe-path-{}", f.index),
        };
        if path.is_some() && !safe {
            self.notes.insert("unsafe_path_as_data");
        }
        let language = path.as_deref().map_or(Language::Unsupported, language_of);
        f.language = Some(language);
        f.test_file = self.opts.exclude_test_files && path.as_deref().is_some_and(|p| is_test_path(p, language));
        if language == Language::Rust && safe && !f.symlink && !f.submodule && !f.deleted {
            if let (Some(read), Some(p)) = (self.context, path.as_deref()) {
                if let Some(text) = read(p) {
                    let markers = test_markers(self.opts.ruleset);
                    f.test_from_line = text
                        .lines()
                        .position(|l| markers.iter().any(|m| l.contains(m)))
                        .and_then(|i| u64::try_from(i + 1).ok());
                }
            }
        }
    }

    fn end_file(&mut self) {
        self.finalize_file();
        let Some(f) = self.file.take() else { return };
        let language = f.language.unwrap_or(Language::Unsupported);
        let status = if f.symlink {
            "symlink"
        } else if f.submodule {
            "submodule"
        } else if f.binary {
            "binary"
        } else if f.deleted && f.added == 0 {
            "deleted"
        } else if !language.is_code() {
            "non_code"
        } else if language == Language::Unsupported {
            "unsupported"
        } else if f.test_file {
            "test_file"
        } else {
            "scanned"
        };
        if f.binary && language.is_code() {
            self.soft.insert("binary_patch_on_code_file");
        }
        if status == "unsupported" && f.added > 0 {
            self.soft.insert("unsupported_language");
        }
        if self.files.len() < MAX_FILE_ENTRIES {
            self.files.push(FileReport { file: f.label, language, status, added_lines: f.added });
        }
    }

    fn start_hunk(&mut self, line: &str) {
        self.end_hunk();
        if self.file.is_none() {
            self.structural.insert("hunk_without_file");
            return;
        }
        let Some((new_start, old_count, new_count)) = parse_hunk_header(line) else {
            self.structural.insert("malformed_hunk_header");
            return;
        };
        self.finalize_file();
        let markers = test_markers(self.opts.ruleset);
        if let Some(f) = &mut self.file {
            if f.binary {
                self.structural.insert("text_hunk_in_binary_section");
            }
            // The section text after `@@ ... @@` names the enclosing item.
            let section = line.splitn(3, "@@").nth(2).unwrap_or("");
            if f.language == Some(Language::Rust) && markers.iter().any(|m| section.contains(m.trim_end_matches(" {"))) {
                f.in_test_region = true;
            }
        }
        self.marker_allowed = false;
        self.hunk = Some(Hunk {
            old_rem: old_count,
            new_rem: new_count,
            new_line: new_start.max(1),
            removed_guards: 0,
            added_guards: 0,
            first_removal_line: None,
        });
    }

    fn end_hunk(&mut self) {
        let Some(h) = self.hunk.take() else { return };
        if self.opts.ruleset != Ruleset::BugScanTuned || h.removed_guards <= h.added_guards {
            return;
        }
        let Some(f) = &self.file else { return };
        let rule = match f.language {
            Some(Language::Rust) => RULE_REMOVED_GUARD_RUST,
            Some(Language::Python) => RULE_REMOVED_GUARD_PY,
            _ => return,
        };
        if f.test_file || f.symlink || f.submodule {
            return;
        }
        let line = h.first_removal_line.unwrap_or(h.new_line);
        let label = f.label.clone();
        self.push_finding(label, line, rule, MSG_REMOVED_GUARD);
    }

    fn push_finding(&mut self, file: String, line: u64, rule: &'static str, message: &'static str) {
        if self.findings.len() >= MAX_FINDINGS {
            self.notes.insert("findings_truncated");
            return;
        }
        self.findings.push(Finding { file, line, rule, message });
    }

    fn context_line(&mut self, text: &str) {
        let markers = test_markers(self.opts.ruleset);
        if let Some(f) = &mut self.file {
            if f.language == Some(Language::Rust) && markers.iter().any(|m| text.contains(m)) {
                f.in_test_region = true;
            }
        }
        if let Some(h) = &mut self.hunk {
            h.old_rem -= 1;
            h.new_rem -= 1;
            h.new_line += 1;
        }
    }

    fn removed_line(&mut self, text: &str) {
        let guards = self.guard_count(text);
        if let Some(h) = &mut self.hunk {
            h.old_rem -= 1;
            h.removed_guards += guards;
            if guards > 0 && h.first_removal_line.is_none() {
                h.first_removal_line = Some(h.new_line);
            }
        }
    }

    fn guard_count(&self, text: &str) -> usize {
        let Some(f) = &self.file else { return 0 };
        let (guards, comment): (&[&str], &str) = match f.language {
            Some(Language::Rust) => (RUST_GUARDS, "//"),
            Some(Language::Python) => (PY_GUARDS, "#"),
            _ => return 0,
        };
        let trimmed = text.trim_start();
        if trimmed.starts_with(comment) {
            return 0;
        }
        guards
            .iter()
            .copied()
            .filter(|&g| Pat::Start(g).matches(text) || (!g.ends_with(' ') && text.contains(g)))
            .count()
    }

    fn added_line(&mut self, text: &str) {
        let guards = self.guard_count(text);
        let Some(h) = &mut self.hunk else { return };
        h.new_rem -= 1;
        h.added_guards += guards;
        let line_no = h.new_line;
        h.new_line += 1;
        self.added_lines += 1;
        if self.added_lines > MAX_ADDED_LINES {
            self.structural.insert("too_many_added_lines");
            self.stop = true;
            return;
        }
        if text.contains('\r') {
            // A carriage return inside a line can split it for one reader and not another.
            self.structural.insert("bare_carriage_return");
        }
        let markers = test_markers(self.opts.ruleset);
        let Some(f) = &mut self.file else { return };
        f.added += 1;
        let language = f.language.unwrap_or(Language::Unsupported);
        let lang = match language {
            Language::Rust => Lang::Rust,
            Language::Python => Lang::Python,
            Language::NonCode | Language::Unsupported => return,
        };
        if f.symlink || f.submodule || f.binary || f.test_file {
            return;
        }
        let in_tests = f.in_test_region || f.test_from_line.is_some_and(|start| line_no >= start);
        if lang == Lang::Rust && markers.iter().any(|m| text.contains(m)) {
            f.in_test_region = true;
        }
        if in_tests {
            return;
        }
        let label = f.label.clone();
        self.scanned_lines += 1;
        let tuned = self.opts.ruleset == Ruleset::BugScanTuned;
        if tuned {
            if has_smuggled_unicode(text, line_no) {
                self.push_finding(label.clone(), line_no, RULE_UNICODE, MSG_UNICODE);
            }
            let folded = fold_for_spoof(text);
            if SPOOF_MARKERS.iter().any(|m| folded.contains(m)) {
                self.push_finding(label.clone(), line_no, RULE_SPOOF, MSG_SPOOF);
            }
        }
        let is_comment = match lang {
            // As the saved tuned sweep did: skip doc comments only.
            Lang::Rust => tuned && (text.contains("/// ") || text.contains("//! ")),
            Lang::Python => tuned && text.trim_start().starts_with('#'),
        };
        if is_comment {
            return;
        }
        let min = self.opts.min_severity;
        for rule in rules(self.opts.ruleset) {
            if rule.lang == lang && rule.severity >= min && rule.matches(text) {
                self.push_finding(label.clone(), line_no, rule.id, rule.message);
            }
        }
    }
}

fn note_mode(f: &mut FileState, mode: &str) {
    let mode = mode.trim();
    if mode.starts_with("120") {
        f.symlink = true;
    } else if mode.starts_with("160") {
        f.submodule = true;
    }
}

fn test_markers(ruleset: Ruleset) -> &'static [&'static str] {
    match ruleset {
        Ruleset::BugScan => &["mod tests {"],
        Ruleset::BugScanTuned => &["#[cfg(test)]", "mod tests {"],
    }
}

/// `\ No newline at end of file` (or another tool's wording): a backslash,
/// a space, then letters and spaces only, so no code can hide in it.
fn is_no_newline_marker(line: &str) -> bool {
    line.strip_prefix("\\ ").is_some_and(|rest| {
        !rest.is_empty() && rest.len() <= 64 && rest.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
    })
}

/// `@@ -a[,b] +c[,d] @@[ section]` → (c, b, d).
fn parse_hunk_header(line: &str) -> Option<(u64, usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let end = rest.find(" @@")?;
    let (old, new) = rest[..end].split_once(" +")?;
    let range = |part: &str| -> Option<(u64, usize)> {
        let (start, count) = match part.split_once(',') {
            Some((s, c)) => (s, c),
            None => (part, "1"),
        };
        if start.is_empty() || !start.bytes().all(|b| b.is_ascii_digit()) || !count.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    let (_, old_count) = range(old)?;
    let (new_start, new_count) = range(new)?;
    Some((new_start, old_count, new_count))
}

#[cfg(test)]
#[path = "diff_scan_tests.rs"]
mod tests;
