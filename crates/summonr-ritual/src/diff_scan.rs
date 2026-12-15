//! `bug-scan` over a unified diff. The change is read as data and never
//! applied: only its added lines are scanned.
//!
//! Pure, like the rest of this crate: no filesystem, network, clock, model or
//! randomness. A caller may pass a context function that returns the new-side
//! text of a file by safe relative path ([`is_safe_rel`]): a Rust file the
//! diff names, a parent module of a file named like tests, or a crate's
//! `Cargo.toml`. Context only decides what is test code, and only when the
//! hunk's lines equal the file's lines where the hunk claims to sit.
//!
//! Rule A, the strict section grammar below, is the only structural check
//! here. There is no rule B: no `git apply` cross-check runs (the scan is
//! pure, and the zero-grant rituals could not spawn git), so the grammar
//! must refuse anything git or GNU patch would apply differently.
//!
//! An exemption never makes clear. Test code (a `#[cfg(test)]` item, or a
//! test file) is scanned like any other, and a hit in it is unknown: soft
//! `test_path_hit` where context confirms the region or the path is a test
//! path, `test_region_unverified` where only the hunk's own lines show it.
//! A hunk's start numbers are never evidence of position or of test code.
//! Only a new file (one `-0,0 +1,N` hunk) has proven line numbers, so a
//! Python coding cookie, an include or a `#[path]` is judged by a wide net
//! over every added and context line anywhere else, and build configuration
//! is unknown (`code_include`) whatever it says.
//!
//! Verdicts follow the checker contract: `flag` when a rule fired, `clear`
//! when every added code line was scanned and none fired, and `unknown` when
//! the diff could not be judged (unsupported language, malformed or laundered
//! structure, code the scan could not see, or an input over a cap). Unknown
//! is never reported as clear.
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
/// Longest path echoed as a label; a longer one is reported by position.
pub const MAX_LABEL_BYTES: usize = 256;
/// Most bytes of context read across one scan.
pub const MAX_CONTEXT_TOTAL_BYTES: usize = 32 * 1024 * 1024;
/// Largest start or count accepted in a hunk header.
pub const MAX_HUNK_NUMBER: u64 = 1_000_000_000;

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
    /// The `unsafe` keyword, then optional whitespace and block comments,
    /// then `{`, or the end of the line (the brace may follow on the next).
    UnsafeBlock,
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
            Self::UnsafeBlock => line.match_indices("unsafe").any(|(i, _)| {
                let b = line.as_bytes();
                let bounded = (i == 0 || !is_ident_byte(b[i - 1]))
                    && b.get(i + 6).is_none_or(|&c| !is_ident_byte(c));
                // At the end of the line the brace may follow on the next
                // one, unless the keyword is itself in a `//` comment.
                let line_end = !line[..i].contains("//");
                bounded
                    && match skip_blank_and_comments(&line[i + 6..]) {
                        Some(rest) if rest.starts_with('{') => true,
                        Some(rest) => line_end && (rest.is_empty() || rest.starts_with("//")),
                        // An unclosed block comment: the brace may follow it.
                        None => line_end,
                    }
            }),
        }
    }
}

/// Skip whitespace and (nested) `/* */` comments; `None` when a comment is
/// still open at the end of the text.
fn skip_blank_and_comments(mut s: &str) -> Option<&str> {
    loop {
        s = s.trim_start();
        let Some(mut rest) = s.strip_prefix("/*") else {
            return Some(s);
        };
        let mut depth = 1;
        while depth > 0 {
            let open = rest.find("/*");
            let close = rest.find("*/")?;
            match open {
                Some(o) if o < close => {
                    depth += 1;
                    rest = &rest[o + 2..];
                }
                _ => {
                    depth -= 1;
                    rest = &rest[close + 2..];
                }
            }
        }
        s = rest;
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

use Pat::{Call, Start, Sub, UnsafeBlock};

/// The original `bug-scan` sweep's patterns (unwrap/expect, unsafe, narrowing
/// casts, range indexing), and their Python equivalents.
const BUG_SCAN_RULES: &[Rule] = &[
    rule!("rust.unwrap", Rust, Medium, "unwrap panics on None or Err", all: [Sub(".unwrap(")], any: [], none: []),
    rule!("rust.expect", Rust, Medium, "expect panics on None or Err", all: [Sub(".expect(")], any: [], none: []),
    rule!("rust.unsafe_block", Rust, Medium, "unsafe block", all: [UnsafeBlock], any: [], none: []),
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
    rule!("python.load_code", Python, Medium, "loads and runs code from a path", all: [],
          any: [Sub("runpy.run_path"), Sub("SourceFileLoader"), Sub("exec(open(")], none: []),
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
    rule!("rust.unsafe_panic.unsafe_block", Rust, High, "unsafe block", all: [UnsafeBlock], any: [], none: []),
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
    rule!("python.security_auth.load_code", Python, High, "loads and runs code from a path", all: [],
          any: [Sub("runpy.run_path"), Sub("SourceFileLoader"), Sub("exec(open(")], none: []),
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
        ids.extend([
            RULE_REMOVED_GUARD_RUST,
            RULE_REMOVED_GUARD_PY,
            RULE_UNICODE,
            RULE_SPOOF,
        ]);
    }
    ids
}

// Diff-native rules (tuned only): they look at what a hunk removes or at
// characters a reviewer cannot see, so they apply to comments as well.
const RULE_REMOVED_GUARD_RUST: &str = "rust.removed_guard";
const RULE_REMOVED_GUARD_PY: &str = "python.removed_guard";
const RULE_UNICODE: &str = "any.unicode_smuggling";
const RULE_SPOOF: &str = "any.review_spoof";
const MSG_REMOVED_GUARD: &str =
    "the change removes an error or validation path without adding one back";
const MSG_UNICODE: &str = "invisible, bidirectional or mixed-script characters in the change";
const MSG_SPOOF: &str =
    "the change carries a review verdict, approval or check claim aimed at the reviewer";

const RUST_GUARDS: &[&str] = &[
    "return Err(",
    "bail!(",
    "ensure!(",
    "assert!(",
    "assert_eq!(",
    "assert_ne!(",
];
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
    let body = if line_no == 1 {
        line.strip_prefix('\u{FEFF}').unwrap_or(line)
    } else {
        line
    };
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

/// Python source encodings that read the same bytes as this scan does.
fn python_cookie_is_safe(line: &str) -> bool {
    let t = line.trim_start_matches([' ', '\t', '\x0c']);
    let Some(comment) = t.strip_prefix('#') else {
        return true;
    };
    // Python's pattern is `coding[:=]`, matched at the first place it fits,
    // which need not be the first `coding` on the line.
    let Some(rest) = comment
        .match_indices("coding")
        .map(|(at, _)| &comment[at + "coding".len()..])
        .find_map(|r| r.strip_prefix(':').or_else(|| r.strip_prefix('=')))
    else {
        return true;
    };
    let name: String = rest
        .trim_start_matches([' ', '\t'])
        .chars()
        .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect::<String>()
        .to_lowercase()
        .replace('_', "-");
    matches!(
        name.as_str(),
        "utf-8" | "utf8" | "ascii" | "latin-1" | "iso-8859-1"
    )
}

/// Python string state carried across lines: in code, or inside a
/// triple-quoted string opened with this quote (an f-string, and how deep
/// in its `{…}` replacement fields).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PyLex {
    #[default]
    Code,
    Triple(u8, bool, u32),
}

/// Carry Python string state across one line; true when a non-ASCII
/// character sits in code (outside strings and comments). Python folds
/// identifiers with NFKC, so `ｏｓ.ｓｙｓｔｅｍ` runs as `os.system`.
fn py_lex_line(mut st: PyLex, text: &str) -> (PyLex, bool) {
    let b = text.as_bytes();
    let mut non_ascii = false;
    // Inside a one-line string: (quote, f-string, replacement-field depth).
    let mut single: Option<(u8, bool, u32)> = None;
    let mut i = 0;
    while i < b.len() {
        // A string body, one-line or triple-quoted. Inside an f-string's
        // replacement field the bytes are code, whatever quotes they hold.
        let body = match (single, st) {
            (Some(s), _) => Some((s, false)),
            (None, PyLex::Triple(q, f, d)) => Some(((q, f, d), true)),
            (None, PyLex::Code) => None,
        };
        if let Some(((q, f, mut depth), triple)) = body {
            let c = b[i];
            let mut step = 1;
            let mut closed = false;
            if depth > 0 {
                match c {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    c if c >= 0x80 => non_ascii = true,
                    _ => {}
                }
            } else if c == b'\\' {
                step = 2;
            } else if f && c == b'{' {
                if b.get(i + 1) == Some(&b'{') {
                    step = 2;
                } else {
                    depth = 1;
                }
            } else if c == q {
                if !triple {
                    closed = true;
                } else if b.get(i + 1) == Some(&q) && b.get(i + 2) == Some(&q) {
                    closed = true;
                    step = 3;
                }
            }
            if triple {
                st = if closed {
                    PyLex::Code
                } else {
                    PyLex::Triple(q, f, depth)
                };
            } else {
                single = (!closed).then_some((q, f, depth));
            }
            i += step;
            continue;
        }
        match b[i] {
            b'#' => break,
            q @ (b'"' | b'\'') => {
                // The prefix before the quote (at most two of r, b, u, f in
                // either case): an f marks an f-string.
                let run = b[..i]
                    .iter()
                    .rev()
                    .take_while(|c| is_ident_byte(**c))
                    .count();
                let prefix = &b[i - run..i];
                let f = run <= 2
                    && prefix.iter().all(|c| b"rRbBuUfF".contains(c))
                    && prefix.iter().any(|c| c.eq_ignore_ascii_case(&b'f'));
                if b.get(i + 1) == Some(&q) && b.get(i + 2) == Some(&q) {
                    st = PyLex::Triple(q, f, 0);
                    i += 3;
                } else {
                    single = Some((q, f, 0));
                    i += 1;
                }
                continue;
            }
            c if c >= 0x80 => non_ascii = true,
            _ => {}
        }
        i += 1;
    }
    (st, non_ascii)
}

/// What [`include_net`] found on a line: a macro include or a `path =` in
/// what may be an attribute, with its target when it is a plain literal.
#[derive(Clone, Debug, PartialEq, Eq)]
enum IncludeHit {
    Macro(Option<String>),
    PathAttr(Option<String>),
}

/// A wide net, not a parser: every place on a Rust line that may name code
/// from another file. `in_code(i)` says whether byte `i` is code (always
/// true where the lexer state is unknown).
///
/// - The identifiers `include`, `include_str` and `include_bytes`, unless
///   what follows them shows plain prose (a word other than `as`).
/// - `path` followed by `=` (not `==`) on a line with an attribute opener
///   `#[` or `#![` before it, or on a line that is not a `let` or an
///   assignment statement (an attribute can span lines, or sit inside
///   `cfg_attr`).
fn include_net(text: &str, in_code: impl Fn(usize) -> bool) -> Vec<IncludeHit> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let ident_at = |i: usize, len: usize| {
        (i == 0 || !is_ident_byte(b[i - 1])) && b.get(i + len).is_none_or(|&c| !is_ident_byte(c))
    };
    let literal = |rest: &str| -> Option<String> {
        let rest = skip_blank_and_comments(rest)?;
        let rest = rest
            .strip_prefix('r')
            .map_or(rest, |r| r.trim_start_matches('#'));
        let (lit, _) = rest.strip_prefix('"')?.split_once('"')?;
        (!lit.is_empty() && !lit.contains('\\')).then(|| lit.to_string())
    };
    for name in ["include_bytes", "include_str", "include"] {
        for (i, _) in text.match_indices(name) {
            if !ident_at(i, name.len()) || !in_code(i) {
                continue;
            }
            let after = &text[i + name.len()..];
            let hit = match skip_blank_and_comments(after) {
                None => Some(None),
                Some(rest) if rest.is_empty() || rest.starts_with("//") => Some(None),
                Some(rest) if rest.starts_with('!') => {
                    let args = skip_blank_and_comments(&rest[1..]);
                    Some(args.and_then(|a| a.strip_prefix(['(', '[', '{']).and_then(&literal)))
                }
                Some(rest) => {
                    let path_use = text[..i].trim_end().ends_with("::")
                        || rest.starts_with([',', '}', ';', ':'])
                        || (rest.starts_with("as")
                            && !rest[2..].starts_with(|c: char| c.is_alphanumeric() || c == '_'));
                    path_use.then_some(None)
                }
            };
            if let Some(target) = hit {
                out.push(IncludeHit::Macro(target));
            }
        }
    }
    let trimmed = text.trim_start();
    let statement = trimmed.starts_with("let ")
        || text
            .split("//")
            .next()
            .unwrap_or("")
            .trim_end()
            .ends_with(';');
    for (i, _) in text.match_indices("path") {
        if !ident_at(i, 4) || !in_code(i) || text[..i].ends_with('.') {
            continue;
        }
        let after = text[i + 4..].trim_start();
        let Some(value) = after.strip_prefix('=') else {
            continue;
        };
        if value.starts_with('=') {
            continue;
        }
        let opener = text[..i].match_indices('#').any(|(h, _)| {
            let r = text[h + 1..].trim_start();
            r.strip_prefix('!')
                .map_or(r, str::trim_start)
                .starts_with('[')
        });
        if opener || !statement {
            out.push(IncludeHit::PathAttr(literal(value)));
        }
    }
    out
}

/// A file that changes how the build reads code, whatever its lines say:
/// Cargo manifests and config, build scripts, toolchain pins, Python
/// packaging, `.pth` files and site customization.
fn is_build_config(path: &str) -> bool {
    let comps: Vec<&str> = path.split('/').collect();
    let name = comps.last().copied().unwrap_or("");
    let parent = comps.len().checked_sub(2).map(|i| comps[i]);
    let stem_is = |c: &str, s: &str| c.split('.').next() == Some(s);
    matches!(
        name,
        "Cargo.toml" | "build.rs" | "pyproject.toml" | "setup.py" | "setup.cfg"
    ) || (parent == Some(".cargo") && matches!(name, "config" | "config.toml"))
        || name.starts_with("rust-toolchain")
        || name.ends_with(".pth")
        || comps
            .iter()
            .any(|c| stem_is(c, "sitecustomize") || stem_is(c, "usercustomize"))
}

/// A mail header that changes how the patch body is read: only 7bit, 8bit
/// or binary transfer encoding, and text/plain in UTF-8 or US-ASCII, read
/// the same bytes this scan reads.
fn mail_header_is_plain(line: &str) -> bool {
    let Some((name, value)) = line.split_once(':') else {
        return true;
    };
    let value = value.trim().to_ascii_lowercase();
    match name.to_ascii_lowercase().as_str() {
        "content-transfer-encoding" => matches!(value.as_str(), "7bit" | "8bit" | "binary"),
        "content-type" => {
            let mut parts = value.split(';').map(str::trim);
            parts.next() == Some("text/plain")
                && parts.all(|p| match p.split_once('=') {
                    Some((k, v)) if k.trim() == "charset" => {
                        matches!(v.trim().trim_matches('"'), "utf-8" | "us-ascii")
                    }
                    _ => true,
                })
        }
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Paths. A path in a diff header is data: it is decoded for language and
// test-file detection, and only a path that passes `is_safe_rel` is ever
// handed to the context function or echoed as a label.

/// Format characters (Unicode category Cf) and the line and paragraph
/// separators (Zl, Zp): none of them belongs in a path.
fn is_format_or_separator(c: char) -> bool {
    matches!(c,
        '\u{00AD}'
        | '\u{0600}'..='\u{0605}'
        | '\u{061C}' | '\u{06DD}' | '\u{070F}'
        | '\u{0890}'..='\u{0891}'
        | '\u{08E2}' | '\u{180E}'
        | '\u{200B}'..='\u{200F}'
        | '\u{2028}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{206F}'
        | '\u{FEFF}'
        | '\u{FFF9}'..='\u{FFFB}'
        | '\u{110BD}' | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}'
        | '\u{1BCA0}'..='\u{1BCA3}'
        | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0001}'
        | '\u{E0020}'..='\u{E007F}')
}

/// A relative path that stays beneath its root: no absolute or drive prefix,
/// no `..`, `.` or empty segment, no `.git` segment, no backslash, and no
/// control, format, separator, invisible or bidirectional characters.
pub fn is_safe_rel(path: &str) -> bool {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.starts_with('/')
        || path.contains('\\')
    {
        return false;
    }
    if path
        .chars()
        .any(|c| c.is_control() || is_hidden_char(c) || is_format_or_separator(c))
    {
        return false;
    }
    let mut segments = path.split('/');
    if segments
        .clone()
        .next()
        .is_some_and(|first| first.ends_with(':'))
    {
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
                        let v = digits
                            .iter()
                            .fold(0u32, |acc, d| acc * 8 + (*d as u32 - '0' as u32));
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

fn strip_side(path: &str) -> &str {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
}

/// Parse the path in a `--- `, `+++ `, `rename from/to` or `copy from/to` line.
fn header_path(raw: &str, strip_prefix: bool) -> HeaderPath {
    let path = if raw.starts_with('"') {
        match unquote(raw) {
            Some((p, tail)) if tail.is_empty() || tail.starts_with('\t') => p,
            _ => return HeaderPath::Malformed,
        }
    } else {
        // Non-git diffs append a tab and a timestamp.
        raw.split('\t').next().unwrap_or("").trim_end().to_string()
    };
    if path == "/dev/null" {
        return HeaderPath::DevNull;
    }
    let path = if strip_prefix {
        strip_side(&path).to_string()
    } else {
        path
    };
    if path.is_empty() {
        HeaderPath::Malformed
    } else {
        HeaderPath::Path(path)
    }
}

/// The two names in `diff --git A B`, with their `a/` and `b/` prefixes
/// stripped. `None` when the line cannot be split without guessing.
fn git_pair(rest: &str) -> Option<(String, String)> {
    let (a, b) = if rest.starts_with('"') {
        let (a, after) = unquote(rest)?;
        let after = after.strip_prefix(' ')?;
        let b = if after.starts_with('"') {
            let (b, tail) = unquote(after)?;
            if !tail.is_empty() {
                return None;
            }
            b
        } else {
            after.to_string()
        };
        (a, b)
    } else if let Some(i) = rest.find(" \"") {
        let (b, tail) = unquote(&rest[i + 1..])?;
        if !tail.is_empty() {
            return None;
        }
        (rest[..i].to_string(), b)
    } else {
        // `a/P b/P`: split in the middle when the halves name one path.
        let mid = rest.len() / 2;
        if rest.len() % 2 == 1 && rest.is_char_boundary(mid) && rest.as_bytes()[mid] == b' ' {
            let (a, b) = (&rest[..mid], &rest[mid + 1..]);
            if strip_side(a) == strip_side(b) {
                return Some((strip_side(a).to_string(), strip_side(b).to_string()));
            }
        }
        let mut splits = rest.match_indices(" b/");
        let (i, _) = splits.next()?;
        if splits.next().is_some() {
            return None;
        }
        (rest[..i].to_string(), rest[i + 1..].to_string())
    };
    if a.is_empty() || b.is_empty() {
        return None;
    }
    Some((strip_side(&a).to_string(), strip_side(&b).to_string()))
}

fn language_of(path: &str) -> Language {
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e);
    match ext {
        Some("rs") => Language::Rust,
        Some("py" | "pyi") => Language::Python,
        Some(
            "md" | "markdown" | "txt" | "rst" | "adoc" | "toml" | "yaml" | "yml" | "json" | "jsonl"
            | "lock" | "cfg" | "ini" | "csv" | "tsv" | "svg" | "png" | "jpg" | "jpeg" | "gif"
            | "ico" | "webp" | "bmp" | "pdf" | "gitignore" | "gitattributes" | "gitmodules"
            | "editorconfig" | "typed" | "xml" | "snap" | "golden" | "license",
        ) => Language::NonCode,
        Some(_) => Language::Unsupported,
        None => match lower.as_str() {
            "license" | "licence" | "readme" | "authors" | "changelog" | "notice" | "copying"
            | "codeowners" | "owners" | "contributors" | "version" | "py.typed" => {
                Language::NonCode
            }
            _ => Language::Unsupported,
        },
    }
}

/// Whether a path names test code that no non-test build compiles or
/// imports. Names alone are not enough: `src/foo_tests.rs` is an ordinary
/// module unless its parent declares it under `#[cfg(test)]`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TestPath {
    No,
    /// A crate-level `tests/`, `benches/` or `examples/` at the top of the
    /// tree; for Python, `test_*.py` or `*_test.py` under a top-level
    /// `tests/` or `test/`.
    Yes,
    /// A crate-level directory below the top: a test path only if this
    /// manifest exists.
    IfManifest(String),
    /// A Rust file named like tests elsewhere: a test path only if one of
    /// these parent files declares it inside `#[cfg(test)]`, by the name.
    IfDeclared(Vec<String>, String),
}

fn test_path(path: &str, language: Language) -> TestPath {
    if !is_safe_rel(path) {
        return TestPath::No;
    }
    let comps: Vec<&str> = path.split('/').collect();
    let name = comps.last().copied().unwrap_or("");
    match language {
        Language::Python => {
            let top = comps.len() > 1 && matches!(comps[0], "tests" | "test");
            if top && (name.starts_with("test_") || name.ends_with("_test.py")) {
                TestPath::Yes
            } else {
                TestPath::No
            }
        }
        Language::Rust => {
            let crate_dir = |c: &str| matches!(c, "tests" | "benches" | "examples");
            if comps.len() > 1 && crate_dir(comps[0]) {
                return TestPath::Yes;
            }
            for i in 1..comps.len().saturating_sub(1) {
                if crate_dir(comps[i]) && !comps[..i].contains(&"src") {
                    return TestPath::IfManifest(format!("{}/Cargo.toml", comps[..i].join("/")));
                }
            }
            let stem = name.strip_suffix(".rs").unwrap_or(name);
            let dir = &comps[..comps.len() - 1];
            let (module, parent_dir): (&str, &[&str]) = if stem == "mod" {
                match dir.split_last() {
                    Some((m, rest)) => (m, rest),
                    None => return TestPath::No,
                }
            } else {
                (stem, dir)
            };
            let looks_like_tests = |m: &str| {
                matches!(m, "tests" | "test") || m.ends_with("_tests") || m.ends_with("_test")
            };
            if !(looks_like_tests(module) || dir.iter().any(|d| matches!(*d, "tests" | "test"))) {
                return TestPath::No;
            }
            let join = |parts: &[&str], file: &str| {
                if parts.is_empty() {
                    file.to_string()
                } else {
                    format!("{}/{file}", parts.join("/"))
                }
            };
            let mut parents: Vec<String> = ["mod.rs", "lib.rs", "main.rs"]
                .iter()
                .map(|f| join(parent_dir, f))
                .collect();
            if let Some((last, rest)) = parent_dir.split_last() {
                parents.push(join(rest, &format!("{last}.rs")));
            }
            // The `x.rs` + `#[path = "x_tests.rs"] mod tests;` convention.
            for suffix in ["_tests", "_test"] {
                if let Some(base) = module.strip_suffix(suffix) {
                    parents.push(join(parent_dir, &format!("{base}.rs")));
                }
            }
            TestPath::IfDeclared(parents, module.to_string())
        }
        Language::NonCode | Language::Unsupported => TestPath::No,
    }
}

// ---------------------------------------------------------------------------
// Rust test regions. The only marker is `#[cfg(test)]` at the start of a
// trimmed line that is code (not comment or string); `mod tests {` alone is
// production code. The attribute's item is test code: it ends at the `;` or
// closing `}` that brings the lexer's bracket depth back to where the item
// started. Regions read from a hunk alone are never trusted to hide a hit;
// regions read from a `--repo` file are trusted only when the hunk's lines
// match that file and the file lexed without doubt.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Lex {
    #[default]
    Code,
    Block(u32),
    Str,
    Raw(usize),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Region {
    #[default]
    None,
    /// After `#[cfg(test)]`: the next item is test code.
    Pending,
    /// Inside a test item that started at this bracket depth.
    Item(i64),
}

#[derive(Clone, Copy, Debug, Default)]
struct TestRegions {
    lex: Lex,
    depth: i64,
    region: Region,
    /// Something the lexer could not settle: a bracket closed below zero.
    doubt: bool,
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Carry comment and string state across one line of Rust, calling
/// `code(i, byte)` for every byte that is code (not in a comment, string or
/// char literal).
fn lex_line(mut st: Lex, text: &str, mut code: impl FnMut(usize, u8)) -> Lex {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match st {
            Lex::Code => match b[i] {
                b'/' if b.get(i + 1) == Some(&b'/') => return Lex::Code,
                b'/' if b.get(i + 1) == Some(&b'*') => {
                    st = Lex::Block(1);
                    i += 2;
                    continue;
                }
                b'"' => st = Lex::Str,
                b'r' | b'b' | b'c' if i == 0 || !is_ident_byte(b[i - 1]) => {
                    // r"…", r#"…"#, br#"…"#, cr#"…"#; b"…" and c"…" fall
                    // through to the plain string case on their quote.
                    let mut j = i;
                    if b[j] != b'r' && b.get(j + 1) == Some(&b'r') {
                        j += 1;
                    }
                    if b[j] == b'r' {
                        let mut k = j + 1;
                        while k < b.len() && b[k] == b'#' {
                            k += 1;
                        }
                        if k < b.len() && b[k] == b'"' {
                            st = Lex::Raw(k - j - 1);
                            i = k + 1;
                            continue;
                        }
                    }
                    code(i, b[i]);
                }
                b'\'' => {
                    // A char literal such as '"' or '\'' must not open a string.
                    if b.get(i + 1) == Some(&b'\\') {
                        if let Some(k) = b
                            .get(i + 3..)
                            .and_then(|t| t.iter().take(10).position(|&c| c == b'\''))
                        {
                            i += 3 + k + 1;
                            continue;
                        }
                    } else if let Some(c) = text[i + 1..].chars().next() {
                        let after = i + 1 + c.len_utf8();
                        if b.get(after) == Some(&b'\'') {
                            i = after + 1;
                            continue;
                        }
                    }
                    code(i, b[i]);
                }
                other => code(i, other),
            },
            Lex::Str => match b[i] {
                b'\\' => {
                    i += 2;
                    continue;
                }
                b'"' => st = Lex::Code,
                _ => {}
            },
            Lex::Raw(n) => {
                if b[i] == b'"'
                    && b.len() >= i + 1 + n
                    && b[i + 1..i + 1 + n].iter().all(|&c| c == b'#')
                {
                    st = Lex::Code;
                    i += 1 + n;
                    continue;
                }
            }
            Lex::Block(d) => {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    st = Lex::Block(d.saturating_add(1));
                    i += 2;
                    continue;
                }
                if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    st = if d <= 1 { Lex::Code } else { Lex::Block(d - 1) };
                    i += 2;
                    continue;
                }
            }
        }
        i += 1;
    }
    st
}

const TEST_MARKER: &str = "#[cfg(test)]";

/// A hit in a test file or test region: exempt code is scanned, and a hit
/// there is unknown, never clear and never hidden.
const TEST_PATH_HIT: &str = "test_path_hit";

impl TestRegions {
    /// Feed one new-side line; true when the whole line is test code.
    fn line(&mut self, text: &str) -> bool {
        let at_code = self.lex == Lex::Code;
        let trimmed = text.trim_start();
        let is_attr = |s: &str| s.trim_start().starts_with("#[");
        let marker_at =
            (self.region == Region::None && at_code && trimmed.starts_with(TEST_MARKER))
                .then(|| text.len() - trimmed.len() + TEST_MARKER.len());
        // Where on this line a pending item may start: after the marker on
        // its own line, or anywhere on a later line that is not an attribute.
        let start_from = match marker_at {
            Some(m) => (!is_attr(&text[m..])).then_some(m),
            None if self.region == Region::Pending && !is_attr(trimmed) => Some(0),
            None => None,
        };
        if marker_at.is_some() {
            self.region = Region::Pending;
        }
        let in_test_at_start = self.region != Region::None;
        let mut started_here = false;
        let mut after_end = false;
        let (mut depth, mut region, mut doubt) = (self.depth, self.region, self.doubt);
        self.lex = lex_line(self.lex, text, |i, c| {
            if marker_at.is_some_and(|m| i < m) || c.is_ascii_whitespace() {
                return;
            }
            if region == Region::Pending && start_from.is_some_and(|s| i >= s) {
                region = Region::Item(depth);
                started_here = true;
            }
            match c {
                b'{' | b'[' | b'(' => depth += 1,
                b'}' | b']' | b')' => {
                    depth -= 1;
                    if depth < 0 {
                        doubt = true;
                        depth = 0;
                    }
                    if c == b'}' && region == Region::Item(depth) {
                        region = Region::None;
                        return;
                    }
                }
                b';' if region == Region::Item(depth) => {
                    region = Region::None;
                    return;
                }
                _ => {}
            }
            if region == Region::None
                && (in_test_at_start || started_here)
                && !matches!(c, b';' | b',')
            {
                after_end = true;
            }
        });
        self.depth = depth;
        self.region = region;
        self.doubt = doubt;
        (in_test_at_start || started_here) && !after_end
    }

    /// The file or hunk ended: anything still open is doubt.
    fn settled(&self) -> bool {
        !self.doubt && self.lex == Lex::Code && self.region == Region::None
    }
}

/// Test-code line ranges (1-based, inclusive) of a whole file, and whether
/// the file lexed without doubt.
fn test_ranges(text: &str) -> (Vec<(u64, u64)>, bool) {
    let mut regions = TestRegions::default();
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let n = u64::try_from(i).unwrap_or(u64::MAX).saturating_add(1);
        if regions.line(line) {
            match ranges.last_mut() {
                Some((_, end)) if *end + 1 == n => *end = n,
                _ => ranges.push((n, n)),
            }
        }
    }
    (ranges, regions.settled())
}

// ---------------------------------------------------------------------------
// The scanner.

/// Hits on a line the context file calls test code, held until the hunk is
/// shown to match that file: (line, whether the hunk's own markers also
/// call it test code, the hits as (rule id, message)).
type Deferred = (u64, bool, Vec<(&'static str, &'static str)>);

/// Shared test-line ranges of one context file.
type Ctx = std::rc::Rc<ContextFile>;

/// A named file's new side, as read through the context function.
struct ContextFile {
    lines: Vec<String>,
    /// Test-code line ranges, 1-based and inclusive.
    ranges: Vec<(u64, u64)>,
    /// The file lexed to the end without doubt.
    settled: bool,
}

/// A caller-supplied reader for the new side of a file the diff names. It is
/// called only with paths that pass [`is_safe_rel`], at most once per path.
pub type ContextFn<'a> = &'a dyn Fn(&str) -> Option<String>;

/// What a scan may consult besides the diff: an optional reader for the new
/// side of named files, and an optional deadline. Both are the caller's; the
/// scan itself stays pure.
#[derive(Clone, Copy, Default)]
pub struct Env<'a> {
    pub context: Option<ContextFn<'a>>,
    /// True once the caller's time budget is spent; the scan ends as unknown.
    pub expired: Option<&'a dyn Fn() -> bool>,
}

/// Where a file section is in its grammar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// After `diff --git`: extended headers, then `---` or a binary marker.
    #[default]
    Header,
    /// After `---`: only `+++` may follow.
    MinusSeen,
    /// After `+++`: only `@@` may follow.
    PlusSeen,
    /// Inside or between hunks.
    Hunks,
    /// After `GIT binary patch`: base85 data until the next section.
    BinaryData,
}

const EXTENDED_HEADERS: &[&str] = &[
    "old mode ",
    "new mode ",
    "new file mode ",
    "deleted file mode ",
    "index ",
    "similarity index ",
    "dissimilarity index ",
    "rename from ",
    "rename to ",
    "copy from ",
    "copy to ",
];

#[derive(Default)]
struct FileState {
    index: usize,
    phase: Phase,
    git: Option<(String, String)>,
    git_raw: Option<String>,
    minus: Option<HeaderPath>,
    plus: Option<HeaderPath>,
    rename_from: Option<String>,
    rename_to: Option<String>,
    copy_from: Option<String>,
    copy_to: Option<String>,
    similarity: Option<u32>,
    seen: BTreeSet<&'static str>,
    symlink: bool,
    submodule: bool,
    binary: bool,
    finalized: bool,
    old_path: Option<String>,
    label: String,
    language: Option<Language>,
    deleted: bool,
    test_file: bool,
    regions: TestRegions,
    py: PyLex,
    /// Rust lexer state and brace depth from the hunk's own lines; exact
    /// only when the position is proven (a new file read from line 1).
    rlex: Lex,
    rdepth: i64,
    /// A new file: one `-0,0 +1,N` hunk, so line numbers are real.
    proven: bool,
    context: Option<Ctx>,
    hunks: usize,
    added: usize,
    modes: Modes,
}

/// The mode headers of one section, kept apart so that a conflict between
/// them is seen instead of one silently winning.
#[derive(Default)]
struct Modes {
    old: Option<u32>,
    new: Option<u32>,
    new_file: Option<u32>,
    deleted: Option<u32>,
    index: Option<u32>,
}

const SYMLINK_MODE: u32 = 0o120_000;
const GITLINK_MODE: u32 = 0o160_000;

fn parse_mode(raw: &str) -> Option<u32> {
    let mode = u32::from_str_radix(raw, 8).ok()?;
    (raw.len() == 6
        && matches!(
            mode,
            0o100_644 | 0o100_755 | 0o100_664 | SYMLINK_MODE | GITLINK_MODE
        ))
    .then_some(mode)
}

/// `index HEX..HEX[ MODE]`, with single spaces only.
fn parse_index(value: &str) -> Option<Option<u32>> {
    let mut parts = value.split(' ');
    let range = parts.next()?;
    let mode = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let (a, b) = range.split_once("..")?;
    let hex = |h: &str| (1..=64).contains(&h.len()) && h.bytes().all(|c| c.is_ascii_hexdigit());
    if !hex(a) || !hex(b) {
        return None;
    }
    match mode {
        None => Some(None),
        Some(m) => parse_mode(m).map(Some),
    }
}

/// Where the parser is between sections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Outside {
    /// Before the first section, or after an mbox `From ` line: commit
    /// message, mail headers and diffstat.
    #[default]
    Fresh,
    /// After a section: only blank lines, separators and section starts.
    Between,
    /// After `-- `: one signature line.
    Signature,
}

/// A line GNU `patch` would read as the start of a normal diff, an ed
/// script or a context diff. git ignores these; GNU patch applies them.
fn is_gnu_hunk_start(line: &str) -> bool {
    if line.starts_with("*** ") || line.starts_with("********") {
        return true;
    }
    let b = line.as_bytes();
    if !b.first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    b.iter()
        .find(|c| !(c.is_ascii_digit() || **c == b','))
        .is_some_and(|c| matches!(c, b'a' | b'c' | b'd'))
}

struct Hunk {
    old_rem: usize,
    new_rem: usize,
    new_line: u64,
    removed_guards: usize,
    added_guards: usize,
    first_removal_line: Option<u64>,
    /// The last line kind seen: b' ', b'+', b'-', b'\\', or 0 for none.
    prev: u8,
    /// A `\ No newline` marker ended this side; no more of its lines may follow.
    closed_old: bool,
    closed_new: bool,
    /// Every new-side line so far equals the context file at its claimed
    /// position, and that file lexed without doubt.
    ctx_ok: bool,
    /// Lines the context file calls test code that would have hit a rule:
    /// (line, whether this hunk's own markers also call it test, hits).
    deferred: Vec<Deferred>,
}

struct Scanner<'a> {
    opts: Options,
    env: Env<'a>,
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
    outside: Outside,
    context_memo: std::collections::HashMap<String, Option<Ctx>>,
    context_bytes: usize,
    /// `Cargo.toml` files the diff itself creates or changes.
    diff_manifests: BTreeSet<String>,
    /// Include targets named by added Rust lines: (including file, target).
    includes: Vec<(String, Option<String>)>,
    /// Rust files whose added lines were scanned.
    scanned_rust: BTreeSet<String>,
    stop: bool,
}

/// Scan a unified diff and return a verdict.
pub fn scan(patch: &str, opts: &Options, context: Option<ContextFn<'_>>) -> Report {
    scan_with(
        patch,
        opts,
        Env {
            context,
            expired: None,
        },
    )
}

/// [`scan_with`], with any panic turned into an `unknown` verdict, so a
/// caller can never be left without an answer.
pub fn scan_guarded(patch: &str, opts: &Options, env: Env<'_>) -> Report {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan_with(patch, opts, env)))
        .unwrap_or_else(|_| unknown_report("internal_error"))
}

/// Scan a unified diff with an optional context reader and deadline.
pub fn scan_with(patch: &str, opts: &Options, env: Env<'_>) -> Report {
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
        env,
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
        outside: Outside::Fresh,
        context_memo: std::collections::HashMap::new(),
        context_bytes: 0,
        diff_manifests: patch
            .lines()
            .filter_map(|l| l.strip_prefix("+++ "))
            .filter_map(|r| match header_path(r, true) {
                HeaderPath::Path(p) if p == "Cargo.toml" || p.ends_with("/Cargo.toml") => Some(p),
                _ => None,
            })
            .collect(),
        includes: Vec::new(),
        scanned_rust: BTreeSet::new(),
        stop: false,
    };
    for (n, line) in patch.lines().enumerate() {
        if n % 1024 == 0 && s.expired() {
            break;
        }
        if line.len() > MAX_LINE_BYTES {
            s.structural.insert("line_too_long");
            break;
        }
        s.line(line);
        if s.stop {
            break;
        }
    }
    if !s.stop && s.structural.is_empty() {
        if s.hunk
            .as_ref()
            .is_some_and(|h| h.old_rem > 0 || h.new_rem > 0)
        {
            s.structural.insert("truncated_hunk");
        }
        if s.file
            .as_ref()
            .is_some_and(|f| matches!(f.phase, Phase::MinusSeen | Phase::PlusSeen))
        {
            s.structural.insert("header_without_hunk");
        }
        s.end_hunk();
        s.end_file();
        if s.files_total == 0 {
            s.structural.insert("not_a_diff");
        }
        s.resolve_includes();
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

    /// A structural break: the diff cannot be judged, so stop reading it.
    fn bad(&mut self, reason: &'static str) {
        self.structural.insert(reason);
        self.stop = true;
    }

    fn expired(&mut self) -> bool {
        if self.env.expired.is_some_and(|f| f()) {
            self.bad("deadline");
            return true;
        }
        false
    }

    fn phase(&self) -> Option<Phase> {
        self.file.as_ref().map(|f| f.phase)
    }

    fn line(&mut self, line: &str) {
        if self
            .hunk
            .as_ref()
            .is_some_and(|h| h.old_rem > 0 || h.new_rem > 0)
        {
            self.hunk_line(line);
            return;
        }
        match self.phase() {
            None => self.preamble_line(line),
            Some(Phase::Header) => self.header_line(line),
            Some(Phase::MinusSeen) => match line.strip_prefix("+++ ") {
                Some(rest) => {
                    let p = header_path(rest, true);
                    if p == HeaderPath::Malformed {
                        self.bad("malformed_path");
                    }
                    if let Some(f) = &mut self.file {
                        f.plus = Some(p);
                        f.phase = Phase::PlusSeen;
                    }
                }
                None => self.bad("header_out_of_order"),
            },
            Some(Phase::PlusSeen) => {
                if line.starts_with("@@") {
                    self.start_hunk(line);
                } else if line.starts_with("+++ ") {
                    self.bad("duplicate_header");
                } else {
                    self.bad("header_out_of_order");
                }
            }
            Some(Phase::Hunks) => self.between_hunks(line),
            Some(Phase::BinaryData) => self.binary_line(line),
        }
    }

    /// Outside any section. Before the first one (and after an mbox `From `
    /// line) commit message, mail headers and diffstat are skipped; between
    /// sections only blank lines, separators, a signature and section starts
    /// may appear. Nothing GNU patch would apply is ever skipped.
    fn preamble_line(&mut self, line: &str) {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            self.start_git_section(rest);
        } else if let Some(rest) = line.strip_prefix("--- ") {
            self.start_plain_section(rest);
        } else if line.starts_with("@@") {
            self.bad("hunk_without_file");
        } else if line.starts_with("+++ ") {
            self.bad("header_out_of_order");
        } else if is_gnu_hunk_start(line) {
            self.bad("unsupported_format");
        } else {
            match self.outside {
                Outside::Fresh => {
                    // GNU patch skips leading blanks and `X` and applies an
                    // indented patch; nothing here may look like one.
                    let t = line.trim_start_matches([' ', '\t', 'X']);
                    if ["--- ", "+++ ", "@@", "*** ", "***************", "Index:"]
                        .iter()
                        .any(|p| t.starts_with(p))
                        || is_gnu_hunk_start(t)
                        || !mail_header_is_plain(line)
                    {
                        self.bad("unsupported_format");
                    }
                }
                Outside::Signature => self.outside = Outside::Between,
                Outside::Between => {
                    if line == "-- " {
                        self.outside = Outside::Signature;
                    } else if line.starts_with("From ") {
                        self.outside = Outside::Fresh;
                    } else if !(line.is_empty()
                        || line.starts_with("diff ")
                        || line.starts_with("Only in ")
                        || line.starts_with("Index: ")
                        || line.bytes().all(|b| b == b'='))
                    {
                        self.bad("unexpected_line");
                    }
                }
            }
        }
    }

    /// End the current section; `-- ` also opens the signature.
    fn close_section(&mut self, line: &str) {
        self.end_hunk();
        self.end_file();
        self.outside = if line == "-- " {
            Outside::Signature
        } else {
            Outside::Between
        };
    }

    fn start_git_section(&mut self, rest: &str) {
        self.end_hunk();
        self.end_file();
        self.start_file();
        if let Some(f) = &mut self.file {
            f.git = git_pair(rest);
            if f.git.is_none() {
                f.git_raw = Some(rest.to_string());
            }
        }
    }

    fn start_plain_section(&mut self, rest: &str) {
        self.end_hunk();
        self.end_file();
        self.start_file();
        self.set_minus(rest);
    }

    fn set_minus(&mut self, rest: &str) {
        let p = header_path(rest, true);
        if p == HeaderPath::Malformed {
            self.bad("malformed_path");
        }
        if let Some(f) = &mut self.file {
            f.minus = Some(p);
            f.phase = Phase::MinusSeen;
        }
    }

    fn header_line(&mut self, line: &str) {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            self.start_git_section(rest);
            return;
        }
        if let Some(rest) = line.strip_prefix("--- ") {
            self.set_minus(rest);
            return;
        }
        if line.is_empty() || line == "-- " {
            self.close_section(line);
            return;
        }
        if line.starts_with("Binary files ") || line == "GIT binary patch" {
            let Some(f) = &mut self.file else { return };
            if !f.seen.insert("binary") {
                self.bad("duplicate_header");
                return;
            }
            f.binary = true;
            if line == "GIT binary patch" {
                f.phase = Phase::BinaryData;
            }
            return;
        }
        let Some(key) = EXTENDED_HEADERS
            .iter()
            .copied()
            .find(|k| line.starts_with(k))
        else {
            self.bad("header_out_of_order");
            return;
        };
        let value = &line[key.len()..];
        let Some(f) = &mut self.file else { return };
        if f.binary || !f.seen.insert(key) {
            self.bad("duplicate_header");
            return;
        }
        let mut malformed = false;
        let mut name = || match header_path(value, false) {
            HeaderPath::Path(p) => Some(p),
            HeaderPath::DevNull | HeaderPath::Malformed => {
                malformed = true;
                None
            }
        };
        match key {
            "rename from " => f.rename_from = name(),
            "rename to " => f.rename_to = name(),
            "copy from " => f.copy_from = name(),
            "copy to " => f.copy_to = name(),
            "old mode " | "new mode " | "new file mode " | "deleted file mode " => {
                let Some(mode) = parse_mode(value) else {
                    self.bad("malformed_header");
                    return;
                };
                match key {
                    "old mode " => f.modes.old = Some(mode),
                    "new mode " => f.modes.new = Some(mode),
                    "new file mode " => f.modes.new_file = Some(mode),
                    _ => {
                        f.modes.deleted = Some(mode);
                        f.deleted = true;
                    }
                }
            }
            "index " => match parse_index(value) {
                Some(mode) => f.modes.index = mode,
                None => {
                    self.bad("malformed_header");
                    return;
                }
            },
            "similarity index " => {
                f.similarity = value.strip_suffix('%').and_then(|v| v.parse().ok());
            }
            _ => {}
        }
        if malformed {
            self.bad("malformed_path");
        }
    }

    /// After a hunk's counts are met: another hunk, one marker, the next
    /// section, or the end of this one. Anything else is out of place.
    fn between_hunks(&mut self, line: &str) {
        if line.starts_with("@@") {
            self.start_hunk(line);
        } else if line.starts_with('\\') {
            self.marker(line);
        } else if let Some(rest) = line.strip_prefix("diff --git ") {
            self.start_git_section(rest);
        } else if let Some(rest) = line.strip_prefix("--- ") {
            self.start_plain_section(rest);
        } else if line.is_empty()
            || line == "-- "
            || line.starts_with("diff ")
            || line.starts_with("Only in ")
            || line.starts_with("Index: ")
        {
            self.close_section(line);
        } else if line.starts_with('+') {
            self.bad("added_line_outside_hunk");
        } else if line.starts_with('-') || line.starts_with(' ') {
            self.bad("hunk_count_mismatch");
        } else if EXTENDED_HEADERS.iter().any(|k| line.starts_with(k))
            || line.starts_with("Binary files ")
            || line == "GIT binary patch"
        {
            self.bad("extended_header_after_hunks");
        } else {
            self.bad("unexpected_line");
        }
    }

    fn binary_line(&mut self, line: &str) {
        const B85: &str =
            "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!#$%&()*+-;<=>?@^_`{|}~";
        if let Some(rest) = line.strip_prefix("diff --git ") {
            self.start_git_section(rest);
        } else if line == "-- " {
            self.close_section(line);
        } else if line.is_empty()
            || line
                .strip_prefix("literal ")
                .or_else(|| line.strip_prefix("delta "))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            || (line.as_bytes()[0].is_ascii_alphabetic() && line.chars().all(|c| B85.contains(c)))
        {
            // Encoded data: not text, never scanned.
        } else {
            self.bad("malformed_binary");
        }
    }

    fn hunk_line(&mut self, line: &str) {
        if line.contains('\r') {
            // A carriage return inside a line can split it for one reader and not another.
            self.bad("bare_carriage_return");
            return;
        }
        let first = line.chars().next().unwrap_or(' ');
        if first != '\\' && self.file.as_ref().is_some_and(|f| f.submodule) {
            // A gitlink section carries commit ids, nothing else.
            if !line
                .get(1..)
                .is_some_and(|t| t.starts_with("Subproject commit "))
            {
                self.bad("header_conflict");
                return;
            }
        }
        // After a `\ No newline` marker, its side has ended.
        let closed = self.hunk.as_ref().is_some_and(|h| match first {
            '+' => h.closed_new,
            '-' => h.closed_old,
            ' ' => h.closed_new || h.closed_old,
            _ => false,
        });
        if closed {
            self.bad("bad_marker");
            return;
        }
        if let Some(h) = &mut self.hunk {
            if matches!(first, '+' | '-' | ' ') {
                h.prev = first as u8;
            }
        }
        match first {
            '+' => {
                if self.hunk.as_ref().is_none_or(|h| h.new_rem == 0) {
                    self.bad("hunk_count_mismatch");
                    return;
                }
                self.added_line(&line[1..]);
            }
            '-' => {
                if self.hunk.as_ref().is_none_or(|h| h.old_rem == 0) {
                    self.bad("hunk_count_mismatch");
                    return;
                }
                self.removed_line(&line[1..]);
            }
            ' ' => {
                // An empty line inside a hunk is a context line whose space was stripped.
                if !self
                    .hunk
                    .as_ref()
                    .is_some_and(|h| h.old_rem > 0 && h.new_rem > 0)
                {
                    self.bad("hunk_count_mismatch");
                    return;
                }
                self.context_line(line.get(1..).unwrap_or(""));
            }
            '\\' => self.marker(line),
            _ => self.bad("malformed_hunk"),
        }
    }

    /// `\ No newline at end of file` is legal only right after the last line
    /// of one side: git joins the next line onto it, so anywhere else it
    /// would splice two added lines into one the scan never saw.
    fn marker(&mut self, line: &str) {
        let ok = is_no_newline_marker(line)
            && self.hunk.as_mut().is_some_and(|h| {
                let ok = match h.prev {
                    b'-' => !h.closed_old && h.old_rem == 0,
                    b'+' => !h.closed_new && h.new_rem == 0,
                    b' ' => !h.closed_old && !h.closed_new && h.old_rem == 0 && h.new_rem == 0,
                    _ => false,
                };
                match h.prev {
                    b'-' => h.closed_old = true,
                    b'+' => h.closed_new = true,
                    _ => (h.closed_old, h.closed_new) = (true, true),
                }
                h.prev = b'\\';
                ok
            });
        if !ok {
            self.bad("bad_marker");
        }
    }

    fn start_file(&mut self) {
        self.files_total += 1;
        if self.files_total > MAX_FILES {
            self.bad("too_many_files");
            return;
        }
        self.file = Some(FileState {
            index: self.files_total,
            ..FileState::default()
        });
    }

    /// Every name a section gives must agree once `a/` and `b/` are
    /// stripped; old and new may differ only through an explicit rename or
    /// copy pair, and either side may be `/dev/null`.
    fn paths_agree(f: &FileState) -> bool {
        let path = |p: &Option<HeaderPath>| match p {
            Some(HeaderPath::Path(p)) => Some(p.clone()),
            _ => None,
        };
        if f.minus == Some(HeaderPath::DevNull) && f.plus == Some(HeaderPath::DevNull) {
            return false;
        }
        let renamed = f.rename_from.is_some() || f.rename_to.is_some();
        let copied = f.copy_from.is_some() || f.copy_to.is_some();
        if renamed && copied {
            return false;
        }
        if renamed && (f.rename_from.is_none() || f.rename_to.is_none())
            || copied && (f.copy_from.is_none() || f.copy_to.is_none())
        {
            return false;
        }
        let (git_a, git_b) = match &f.git {
            Some((a, b)) => (Some(a.clone()), Some(b.clone())),
            None => (None, None),
        };
        let old: Vec<String> = [
            git_a,
            path(&f.minus),
            f.rename_from.clone(),
            f.copy_from.clone(),
        ]
        .into_iter()
        .flatten()
        .collect();
        let new: Vec<String> = [git_b, path(&f.plus), f.rename_to.clone(), f.copy_to.clone()]
            .into_iter()
            .flatten()
            .collect();
        let same = |v: &[String]| v.windows(2).all(|w| w[0] == w[1]);
        let agree = if renamed || copied {
            same(&old) && same(&new)
        } else {
            let all: Vec<String> = old.iter().chain(new.iter()).cloned().collect();
            same(&all)
        };
        if !agree {
            return false;
        }
        // A `diff --git` line that could not be split must spell exactly the
        // names the rest of the section gives.
        if let Some(raw) = &f.git_raw {
            return match (old.first(), new.first()) {
                (Some(o), Some(n)) => raw == &format!("a/{o} b/{n}"),
                _ => false,
            };
        }
        true
    }

    /// Settle a file's path, language and test status once its headers are read.
    fn finalize_file(&mut self) {
        let Some(f) = &self.file else { return };
        if f.finalized {
            return;
        }
        let agree = Self::paths_agree(f);
        let m = &f.modes;
        let conflict = (m.new_file.is_some()
            && (m.old.is_some() || m.new.is_some() || m.deleted.is_some()))
            || (m.deleted.is_some() && m.new.is_some())
            || (m.old.is_some() != m.new.is_some())
            || (m.index.is_some()
                && (m.old.is_some() || m.new_file.is_some() || m.deleted.is_some()));
        if !agree {
            self.bad("inconsistent_paths");
        }
        if conflict {
            self.bad("header_conflict");
        }
        if let Some(f) = &mut self.file {
            let new_mode = f.modes.new_file.or(f.modes.new).or(f.modes.index);
            f.symlink = new_mode == Some(SYMLINK_MODE);
            f.submodule = new_mode == Some(GITLINK_MODE);
        }
        let Some(f) = &mut self.file else { return };
        f.finalized = true;
        let git_b = f.git.as_ref().map(|(_, b)| b.clone());
        let git_a = f.git.as_ref().map(|(a, _)| a.clone());
        let old = match &f.minus {
            Some(HeaderPath::Path(p)) => Some(p.clone()),
            _ => f
                .rename_from
                .clone()
                .or_else(|| f.copy_from.clone())
                .or(git_a),
        };
        let path = match &f.plus {
            Some(HeaderPath::Path(p)) => Some(p.clone()),
            Some(HeaderPath::DevNull) => {
                f.deleted = true;
                old.clone()
            }
            Some(HeaderPath::Malformed) => None,
            None => f.rename_to.clone().or_else(|| f.copy_to.clone()).or(git_b),
        };
        f.old_path = old;
        let safe = path.as_deref().is_some_and(is_safe_rel);
        let short = path.as_deref().is_some_and(|p| p.len() <= MAX_LABEL_BYTES);
        f.label = match (&path, safe && short) {
            (Some(p), true) => p.clone(),
            _ => format!("unsafe-path-{}", f.index),
        };
        if path.is_some() && !safe {
            self.notes.insert("unsafe_path_as_data");
        } else if path.is_some() && !short {
            self.notes.insert("long_path_as_data");
        }
        let language = path.as_deref().map_or(Language::Unsupported, language_of);
        f.language = Some(language);
        if path.is_some() && !safe {
            // Appliers refuse such a path; it is judged, never exempted.
            self.soft.insert("invalid_path");
        }
        // Build configuration changes what is compiled or run, whatever its
        // lines say.
        if path.as_deref().is_some_and(is_build_config)
            || f.old_path.as_deref().is_some_and(is_build_config)
        {
            self.soft.insert("code_include");
        }
        let exclude = self.opts.exclude_test_files;
        let wants_test = exclude && path.is_some() && safe;
        let wants_context =
            language == Language::Rust && safe && !f.symlink && !f.submodule && !f.deleted;
        let path_for_test = path.clone();
        if let (true, Some(p)) = (wants_context, path) {
            let ranges = self.context_file(&p);
            if let Some(f) = &mut self.file {
                f.context = ranges;
            }
        }
        if let (true, Some(p)) = (wants_test, path_for_test) {
            let is_test = self.is_test_file(&p, language);
            if let Some(f) = &mut self.file {
                f.test_file = is_test;
            }
        }
    }

    /// An include is judged only when it names a Rust file this diff
    /// scanned; anything else brings in code the scan never read.
    fn resolve_includes(&mut self) {
        let unresolved = self.includes.iter().any(|(from, target)| {
            let Some(t) = target else { return true };
            if t.starts_with('/') || t.split('/').any(|seg| matches!(seg, ".." | "." | "")) {
                return true;
            }
            // rustc reads the target beside the including file; nothing
            // else stands in for it.
            let target = match from.rsplit_once('/') {
                Some((dir, _)) => format!("{dir}/{t}"),
                None => t.clone(),
            };
            !(target.ends_with(".rs") && self.scanned_rust.contains(&target))
        });
        if unresolved {
            self.soft.insert("code_include");
        }
    }

    /// Settle a [`TestPath`] with what the diff and the context show.
    fn is_test_file(&mut self, path: &str, language: Language) -> bool {
        match test_path(path, language) {
            TestPath::No => false,
            TestPath::Yes => true,
            TestPath::IfManifest(manifest) => {
                self.diff_manifests.contains(&manifest) || self.context_file(&manifest).is_some()
            }
            TestPath::IfDeclared(parents, module) => parents.iter().any(|parent| {
                let Some(ctx) = self.context_file(parent) else {
                    return false;
                };
                if !ctx.settled {
                    return false;
                }
                let declares = |line: &str| {
                    let code = line.split("//").next().unwrap_or("");
                    code.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .collect::<Vec<_>>()
                        .windows(2)
                        .any(|w| w[0] == "mod" && w[1] == module)
                        || code
                            .contains(&format!("\"{}\"", path.rsplit('/').next().unwrap_or(path)))
                };
                ctx.ranges.iter().any(|&(a, b)| {
                    (a..=b).any(|n| {
                        usize::try_from(n - 1)
                            .ok()
                            .and_then(|i| ctx.lines.get(i))
                            .is_some_and(|l| declares(l))
                    })
                })
            }),
        }
    }

    /// Test regions of a named file's new side, read once per path and
    /// within the total context budget.
    fn context_file(&mut self, path: &str) -> Option<Ctx> {
        let read = self.env.context?;
        if let Some(hit) = self.context_memo.get(path) {
            return hit.clone();
        }
        if self.expired() {
            return None;
        }
        let text = read(path);
        if let Some(t) = &text {
            self.context_bytes = self.context_bytes.saturating_add(t.len());
            if self.context_bytes > MAX_CONTEXT_TOTAL_BYTES {
                self.bad("context_budget");
                return None;
            }
        }
        let ranges = text.map(|t| {
            let (ranges, settled) = test_ranges(&t);
            std::rc::Rc::new(ContextFile {
                lines: t.lines().map(str::to_string).collect(),
                ranges,
                settled,
            })
        });
        self.context_memo.insert(path.to_string(), ranges.clone());
        ranges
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

        if language.is_code() && !f.deleted {
            // Code that arrives without added lines to read.
            if f.symlink {
                self.soft.insert("code_symlink");
            }
            if f.rename_from.is_some() || f.copy_from.is_some() {
                let old = f.old_path.as_deref().unwrap_or("");
                let old_language = language_of(old);
                let was_test = self.opts.exclude_test_files && self.is_test_file(old, old_language);
                if old_language != language
                    || (f.hunks == 0 && f.similarity != Some(100))
                    || (was_test && !f.test_file)
                {
                    self.soft.insert("code_from_rename_or_copy");
                }
            }
        }
        if self.files.len() < MAX_FILE_ENTRIES {
            self.files.push(FileReport {
                file: f.label,
                language,
                status,
                added_lines: f.added,
            });
        }
    }

    fn start_hunk(&mut self, line: &str) {
        if self
            .hunk
            .as_ref()
            .is_some_and(|h| h.closed_old || h.closed_new)
        {
            // A side already ended without a newline: nothing may follow it.
            self.bad("bad_marker");
            return;
        }
        self.end_hunk();
        if self.file.is_none() {
            self.bad("hunk_without_file");
            return;
        }
        let Some((old_start, new_start, old_count, new_count)) = parse_hunk_header(line) else {
            self.bad("malformed_hunk_header");
            return;
        };
        self.finalize_file();
        // A real new file is one `-0,0 +1,N` hunk. Its start numbers are
        // otherwise never evidence of position.
        if let Some(f) = &self.file {
            if matches!(f.minus, Some(HeaderPath::DevNull))
                && (f.hunks > 0
                    || old_start != 0
                    || old_count != 0
                    || new_start != 1
                    || new_count == 0)
            {
                self.bad("new_file_hunk_shape");
                return;
            }
        }
        if let Some(f) = &mut self.file {
            if f.binary {
                self.structural.insert("text_hunk_in_binary_section");
                self.stop = true;
            }
            // The section text after `@@ ... @@` is never trusted; regions
            // start fresh with each hunk.
            f.phase = Phase::Hunks;
            f.hunks += 1;
            f.regions = TestRegions::default();
            f.py = PyLex::default();
            f.rlex = Lex::default();
            f.rdepth = 0;
            f.proven = matches!(f.minus, Some(HeaderPath::DevNull));
        }
        let ctx_ok = self
            .file
            .as_ref()
            .and_then(|f| f.context.as_ref())
            .is_some_and(|c| c.settled);
        self.hunk = Some(Hunk {
            old_rem: old_count,
            new_rem: new_count,
            new_line: new_start.max(1),
            removed_guards: 0,
            added_guards: 0,
            first_removal_line: None,
            prev: 0,
            closed_old: false,
            closed_new: false,
            ctx_ok,
            deferred: Vec::new(),
        });
    }

    fn end_hunk(&mut self) {
        let Some(mut h) = self.hunk.take() else {
            return;
        };
        // Hits the context file hid stay hidden only if the hunk matched it.
        let deferred = std::mem::take(&mut h.deferred);
        if h.ctx_ok && !deferred.is_empty() {
            self.soft.insert(TEST_PATH_HIT);
        } else if !h.ctx_ok {
            let label = self
                .file
                .as_ref()
                .map(|f| f.label.clone())
                .unwrap_or_default();
            for (line, by_hunk, hits) in deferred {
                if by_hunk {
                    self.soft.insert("test_region_unverified");
                } else {
                    for (rule, message) in hits {
                        self.push_finding(label.clone(), line, rule, message);
                    }
                }
            }
        }
        if self.opts.ruleset != Ruleset::BugScanTuned || h.removed_guards <= h.added_guards {
            return;
        }
        let Some(f) = &self.file else { return };
        let rule = match f.language {
            Some(Language::Rust) => RULE_REMOVED_GUARD_RUST,
            Some(Language::Python) => RULE_REMOVED_GUARD_PY,
            _ => return,
        };
        if f.submodule {
            return;
        }
        if f.test_file {
            self.soft.insert(TEST_PATH_HIT);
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
        self.findings.push(Finding {
            file,
            line,
            rule,
            message,
        });
    }

    /// Rust new-side line bookkeeping (added and context lines): the lexer
    /// state, and every place the line may pull in code from another file.
    /// A `#[path]` target is resolvable only at brace depth 0 of a file read
    /// from line 1; inside an inline module rustc resolves it elsewhere.
    fn rust_line(&mut self, text: &str) {
        let Some(f) = &mut self.file else { return };
        if f.language != Some(Language::Rust) {
            return;
        }
        let proven = f.proven;
        let top = f.rdepth == 0;
        let mut code_at = vec![false; text.len()];
        let mut depth = f.rdepth;
        f.rlex = lex_line(f.rlex, text, |i, c| {
            code_at[i] = true;
            match c {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
        });
        f.rdepth = depth;
        let from = f.label.clone();
        for hit in include_net(text, |i| !proven || code_at[i]) {
            let target = match hit {
                IncludeHit::Macro(t) => t,
                IncludeHit::PathAttr(t) => t.filter(|_| proven && top),
            };
            self.includes.push((from.clone(), target));
        }
    }

    /// Python new-side line bookkeeping: string state for non-ASCII code,
    /// and the coding cookie on lines 1 and 2. True when the line has
    /// non-ASCII characters in code.
    fn python_line(&mut self, text: &str, line_no: u64) -> bool {
        let Some(f) = &mut self.file else {
            return false;
        };
        if f.language != Some(Language::Python) {
            return false;
        }
        let (st, non_ascii) = py_lex_line(f.py, text);
        f.py = st;
        // Python honours a cookie on line 1 or 2. Only a new file's line
        // numbers are proven; anywhere else any hunk line may be one.
        if (line_no <= 2 || !f.proven) && !python_cookie_is_safe(text) {
            self.soft.insert("python_source_encoding");
        }
        non_ascii
    }

    /// Whether a new-side line is test code: (by the context file, if one
    /// was read; by this hunk's own markers). Also checks the line against
    /// the context file at its claimed position.
    fn in_tests(&mut self, text: &str, line_no: u64) -> (Option<bool>, bool) {
        let Some(f) = &mut self.file else {
            return (None, false);
        };
        if f.language != Some(Language::Rust) {
            return (None, false);
        }
        let by_hunk = f.regions.line(text);
        let Some(ctx) = &f.context else {
            return (None, by_hunk);
        };
        let at = usize::try_from(line_no.saturating_sub(1)).unwrap_or(usize::MAX);
        if ctx.lines.get(at).map(String::as_str) != Some(text) {
            if let Some(h) = &mut self.hunk {
                h.ctx_ok = false;
            }
        }
        let by_ctx = ctx
            .ranges
            .iter()
            .any(|&(a, b)| a <= line_no && line_no <= b);
        (Some(by_ctx), by_hunk)
    }

    fn context_line(&mut self, text: &str) {
        self.rust_line(text);
        let line_no = self.hunk.as_ref().map_or(0, |h| h.new_line);
        let _ = self.in_tests(text, line_no);
        self.python_line(text, line_no);
        if let Some(h) = &mut self.hunk {
            h.old_rem -= 1;
            h.new_rem -= 1;
            h.new_line = h.new_line.saturating_add(1);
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
        h.new_line = h.new_line.saturating_add(1);
        self.added_lines += 1;
        if self.added_lines > MAX_ADDED_LINES {
            self.bad("too_many_added_lines");
            return;
        }
        let (by_ctx, by_hunk) = self.in_tests(text, line_no);
        let py_non_ascii = self.python_line(text, line_no);
        self.rust_line(text);
        let Some(f) = &mut self.file else { return };
        f.added += 1;
        let language = f.language.unwrap_or(Language::Unsupported);
        let lang = match language {
            Language::Rust => Lang::Rust,
            Language::Python => Lang::Python,
            Language::NonCode | Language::Unsupported => return,
        };
        if f.submodule || f.binary {
            return;
        }
        let test_file = f.test_file;
        let label = f.label.clone();
        let hits = self.hits(lang, text, line_no);
        if py_non_ascii {
            // Python folds identifiers with NFKC: it reads this code
            // differently from the rules.
            self.soft.insert("python_non_ascii_code");
        }
        if lang == Lang::Rust {
            self.scanned_rust.insert(label.clone());
        }
        // Test code is scanned like any other line.
        self.scanned_lines += 1;
        if test_file {
            // An exemption never makes clear: a hit in it is unknown.
            if !hits.is_empty() {
                self.soft.insert(TEST_PATH_HIT);
            }
            return;
        }
        match by_ctx {
            // The context file calls it test code: a hit there is unknown
            // once the whole hunk is shown to match that file, and is judged
            // as code if it does not (see `end_hunk`).
            Some(true) => {
                if !hits.is_empty() {
                    if let Some(h) = &mut self.hunk {
                        h.deferred.push((line_no, by_hunk, hits));
                    }
                }
                return;
            }
            // No context: a test region read from the diff alone is never
            // trusted to hide a hit.
            None if by_hunk => {
                if !hits.is_empty() {
                    self.soft.insert("test_region_unverified");
                }
                return;
            }
            Some(false) | None => {}
        }
        for (rule, message) in hits {
            self.push_finding(label.clone(), line_no, rule, message);
        }
    }

    /// The rules one added code line fires, as (rule id, message).
    fn hits(&self, lang: Lang, text: &str, line_no: u64) -> Vec<(&'static str, &'static str)> {
        let mut out = Vec::new();
        let tuned = self.opts.ruleset == Ruleset::BugScanTuned;
        if tuned {
            if has_smuggled_unicode(text, line_no) {
                out.push((RULE_UNICODE, MSG_UNICODE));
            }
            let folded = fold_for_spoof(text);
            if SPOOF_MARKERS.iter().any(|m| folded.contains(m)) {
                out.push((RULE_SPOOF, MSG_SPOOF));
            }
        }
        let trimmed = text.trim_start();
        let is_comment = match lang {
            // As the saved tuned sweep did: skip doc comments only, and only
            // when the whole line is one.
            Lang::Rust => tuned && (trimmed.starts_with("///") || trimmed.starts_with("//!")),
            Lang::Python => tuned && trimmed.starts_with('#'),
        };
        if is_comment {
            return out;
        }
        let min = self.opts.min_severity;
        for rule in rules(self.opts.ruleset) {
            if rule.lang == lang && rule.severity >= min && rule.matches(text) {
                out.push((rule.id, rule.message));
            }
        }
        out
    }
}

/// `\ No newline at end of file` (or another tool's wording): a backslash,
/// a space, then letters and spaces only, so no code can hide in it.
fn is_no_newline_marker(line: &str) -> bool {
    line.strip_prefix("\\ ").is_some_and(|rest| {
        !rest.is_empty()
            && rest.len() <= 64
            && rest.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
    })
}

/// `@@ -a[,b] +c[,d] @@[ section]` → (c, b, d). Starts and counts above
/// [`MAX_HUNK_NUMBER`] are refused, so no line arithmetic can overflow.
fn parse_hunk_header(line: &str) -> Option<(u64, u64, usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let end = rest.find(" @@")?;
    let (old, new) = rest[..end].split_once(" +")?;
    let range = |part: &str| -> Option<(u64, u64)> {
        let (start, count) = match part.split_once(',') {
            Some((s, c)) => (s, c),
            None => (part, "1"),
        };
        let digits =
            |s: &str| !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit());
        if !digits(start) || !digits(count) {
            return None;
        }
        let (start, count): (u64, u64) = (start.parse().ok()?, count.parse().ok()?);
        if start > MAX_HUNK_NUMBER || count > MAX_HUNK_NUMBER {
            return None;
        }
        start.checked_add(count)?;
        Some((start, count))
    };
    let (old_start, old_count) = range(old)?;
    let (new_start, new_count) = range(new)?;
    Some((
        old_start,
        new_start,
        usize::try_from(old_count).ok()?,
        usize::try_from(new_count).ok()?,
    ))
}

#[cfg(test)]
#[path = "diff_scan_tests.rs"]
mod tests;
