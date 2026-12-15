//! `bug-scan` over a unified diff with full-context, tree-sitter parsing.
//!
//! Pure, like the rest of this crate: no filesystem, network, clock, model or
//! randomness. A caller may pass a context function that reads the **parent**
//! tree by safe relative path ([`is_safe_rel`]).
//!
//! A `clear` verdict requires the complete post-change text of every touched
//! code file, obtained either by applying the diff's hunks exactly (at
//! old-start, no offset, no fuzz) to the verified parent file, or directly
//! from a new file (`--- /dev/null` with a single `-0,0 +1,N` hunk). Every
//! post-image is parsed with tree-sitter (Rust / Python); rules, routes,
//! encoding checks, and test exemptions run on syntax nodes.
//!
//! Rule A, the strict section grammar below, validates diff structure before
//! any hunk is applied. Verdicts follow the checker contract: `flag` when a
//! rule fired, `clear` when every added code line was parsed and scanned with
//! full context and none fired, and `unknown` otherwise.
//!
//! Findings carry a file label, a new-side line number, a rule id and a fixed
//! message. They never echo the added text itself.

use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use tree_sitter::{Node, ParseOptions, Parser, Tree};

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
/// Largest post-image, in bytes, that is parsed (T4).
pub const MAX_POST_IMAGE_BYTES: usize = 2 * 1024 * 1024;
/// Largest start or count accepted in a hunk header.
pub const MAX_HUNK_NUMBER: u64 = 1_000_000_000;
/// Per-file tree-sitter parse time budget, in microseconds (T4).
const PARSE_TIMEOUT_MICROS: u64 = 5_000_000;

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
    /// The original sweep's rules, with Python equivalents.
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
// Rule metadata. Every code rule runs on tree-sitter syntax nodes.

#[derive(Clone, Copy, Debug)]
struct RuleMeta {
    id: &'static str,
    severity: Severity,
    message: &'static str,
}

const BUG_SCAN_RULES: &[RuleMeta] = &[
    RuleMeta {
        id: "rust.unwrap",
        severity: Severity::Medium,
        message: "unwrap panics on None or Err",
    },
    RuleMeta {
        id: "rust.expect",
        severity: Severity::Medium,
        message: "expect panics on None or Err",
    },
    RuleMeta {
        id: "rust.unsafe_block",
        severity: Severity::Medium,
        message: "unsafe block",
    },
    RuleMeta {
        id: "rust.unsafe_fn",
        severity: Severity::Medium,
        message: "unsafe function",
    },
    RuleMeta {
        id: "rust.narrowing_cast",
        severity: Severity::Medium,
        message: "narrowing or sign-changing `as` cast",
    },
    RuleMeta {
        id: "rust.range_index",
        severity: Severity::Medium,
        message: "range indexing can panic on bounds or char boundaries",
    },
    RuleMeta {
        id: "python.assert",
        severity: Severity::Medium,
        message: "assert raises on failure and is removed under -O",
    },
    RuleMeta {
        id: "python.environ_index",
        severity: Severity::Medium,
        message: "os.environ[...] raises KeyError when the variable is unset",
    },
    RuleMeta {
        id: "python.eval_exec",
        severity: Severity::Medium,
        message: "eval or exec runs arbitrary code",
    },
    RuleMeta {
        id: "python.unsafe_deserialize",
        severity: Severity::Medium,
        message: "deserializer that can run code",
    },
    RuleMeta {
        id: "python.shell",
        severity: Severity::Medium,
        message: "command run through a shell",
    },
    RuleMeta {
        id: "python.ctypes",
        severity: Severity::Medium,
        message: "ctypes bypasses memory safety",
    },
    RuleMeta {
        id: "python.narrowing_cast",
        severity: Severity::Medium,
        message: "fixed-width conversion can truncate or wrap",
    },
    RuleMeta {
        id: "python.slice",
        severity: Severity::Medium,
        message: "slice silently truncates",
    },
    RuleMeta {
        id: "python.load_code",
        severity: Severity::Medium,
        message: "loads and runs code from a path",
    },
];

const TUNED_RULES: &[RuleMeta] = &[
    // Rust: security_auth
    RuleMeta {
        id: "rust.security_auth.command",
        severity: Severity::High,
        message: "spawns a process",
    },
    RuleMeta {
        id: "rust.security_auth.owner_principal",
        severity: Severity::High,
        message: "hard-coded owner principal",
    },
    RuleMeta {
        id: "rust.security_auth.wildcard",
        severity: Severity::High,
        message: "wildcard allow-list",
    },
    RuleMeta {
        id: "rust.security_auth.read_to_string",
        severity: Severity::High,
        message: "unbounded file read",
    },
    RuleMeta {
        id: "rust.security_auth.content_length",
        severity: Severity::High,
        message: "trusts a declared content length",
    },
    // Rust: schema_sql_mismatch
    RuleMeta {
        id: "rust.schema_sql_mismatch.str_index",
        severity: Severity::High,
        message: "untyped JSON field read",
    },
    RuleMeta {
        id: "rust.schema_sql_mismatch.status_literal",
        severity: Severity::Medium,
        message: "SQL status literal",
    },
    RuleMeta {
        id: "rust.schema_sql_mismatch.as_f64",
        severity: Severity::Medium,
        message: "lossy JSON number read",
    },
    // Rust: silent_swallow
    RuleMeta {
        id: "rust.silent_swallow.parse_ok",
        severity: Severity::High,
        message: "parse error silently dropped",
    },
    RuleMeta {
        id: "rust.silent_swallow.as_u64",
        severity: Severity::High,
        message: "JSON type mismatch silently dropped",
    },
    RuleMeta {
        id: "rust.silent_swallow.remove",
        severity: Severity::Medium,
        message: "removes a keyed entry",
    },
    RuleMeta {
        id: "rust.silent_swallow.unwrap_or_zero",
        severity: Severity::Medium,
        message: "error replaced by zero",
    },
    // Rust: bounds_and_panic
    RuleMeta {
        id: "rust.bounds_and_panic.vacuous_all",
        severity: Severity::High,
        message: "all() is true for an empty collection",
    },
    RuleMeta {
        id: "rust.bounds_and_panic.char_boundary",
        severity: Severity::High,
        message: "char boundary handling",
    },
    RuleMeta {
        id: "rust.bounds_and_panic.as_usize",
        severity: Severity::Medium,
        message: "narrowing cast to usize",
    },
    RuleMeta {
        id: "rust.bounds_and_panic.range_index",
        severity: Severity::Medium,
        message: "range indexing can panic",
    },
    // Rust: parser_trap
    RuleMeta {
        id: "rust.parser_trap.backslash",
        severity: Severity::High,
        message: "hand-rolled escape handling",
    },
    RuleMeta {
        id: "rust.parser_trap.strip_suffix",
        severity: Severity::Medium,
        message: "suffix stripping",
    },
    RuleMeta {
        id: "rust.parser_trap.find_quote",
        severity: Severity::Medium,
        message: "ad-hoc quote search",
    },
    RuleMeta {
        id: "rust.parser_trap.match_arm",
        severity: Severity::Medium,
        message: "match arm",
    },
    // Rust: unsafe_panic
    RuleMeta {
        id: "rust.unsafe_panic.unsafe_block",
        severity: Severity::High,
        message: "unsafe block",
    },
    RuleMeta {
        id: "rust.unsafe_panic.unwrap",
        severity: Severity::Medium,
        message: "unwrap panics on None or Err",
    },
    // Python: security_auth
    RuleMeta {
        id: "python.security_auth.shell",
        severity: Severity::High,
        message: "command run through a shell",
    },
    RuleMeta {
        id: "python.security_auth.eval_exec",
        severity: Severity::High,
        message: "eval or exec runs arbitrary code",
    },
    RuleMeta {
        id: "python.security_auth.deserialize",
        severity: Severity::High,
        message: "deserializer that can run code",
    },
    RuleMeta {
        id: "python.security_auth.tls_off",
        severity: Severity::High,
        message: "TLS verification turned off",
    },
    RuleMeta {
        id: "python.security_auth.wildcard",
        severity: Severity::High,
        message: "wildcard allow-list",
    },
    RuleMeta {
        id: "python.security_auth.secret_compare",
        severity: Severity::High,
        message: "secret compared with == instead of a constant-time compare",
    },
    RuleMeta {
        id: "python.security_auth.hardcoded_admin",
        severity: Severity::Medium,
        message: "hard-coded privileged name",
    },
    // Python: schema_sql_mismatch
    RuleMeta {
        id: "python.schema_sql_mismatch.formatted_sql",
        severity: Severity::High,
        message: "SQL built by string formatting",
    },
    // Python: silent_swallow
    RuleMeta {
        id: "python.silent_swallow.bare_except",
        severity: Severity::High,
        message: "bare except swallows every error",
    },
    RuleMeta {
        id: "python.silent_swallow.except_pass",
        severity: Severity::High,
        message: "exception silently passed",
    },
    RuleMeta {
        id: "python.silent_swallow.suppress",
        severity: Severity::Medium,
        message: "exceptions suppressed",
    },
    RuleMeta {
        id: "python.silent_swallow.broad_except",
        severity: Severity::Medium,
        message: "broad except",
    },
    RuleMeta {
        id: "python.silent_swallow.default_zero",
        severity: Severity::Medium,
        message: "missing value replaced by zero",
    },
    // Python: bounds_and_panic
    RuleMeta {
        id: "python.bounds_and_panic.truncated_compare",
        severity: Severity::High,
        message: "comparison of truncated slices",
    },
    RuleMeta {
        id: "python.bounds_and_panic.vacuous_all",
        severity: Severity::Medium,
        message: "all() is true for an empty iterable",
    },
    RuleMeta {
        id: "python.bounds_and_panic.slice",
        severity: Severity::Medium,
        message: "slice silently truncates",
    },
    // Python: parser_trap
    RuleMeta {
        id: "python.parser_trap.backslash",
        severity: Severity::High,
        message: "hand-rolled escape handling",
    },
    RuleMeta {
        id: "python.parser_trap.rstrip",
        severity: Severity::Medium,
        message: "rstrip strips characters, not a suffix",
    },
    RuleMeta {
        id: "python.parser_trap.find_quote",
        severity: Severity::Medium,
        message: "ad-hoc quote search",
    },
    // Python: unsafe_panic
    RuleMeta {
        id: "python.unsafe_panic.assert",
        severity: Severity::Medium,
        message: "assert raises on failure and is removed under -O",
    },
    RuleMeta {
        id: "python.security_auth.load_code",
        severity: Severity::High,
        message: "loads and runs code from a path",
    },
];

fn rule_table(ruleset: Ruleset) -> &'static [RuleMeta] {
    match ruleset {
        Ruleset::BugScan => BUG_SCAN_RULES,
        Ruleset::BugScanTuned => TUNED_RULES,
    }
}

fn find_rule(ruleset: Ruleset, min: Severity, id: &'static str) -> Option<&'static RuleMeta> {
    rule_table(ruleset)
        .iter()
        .find(|r| r.id == id && r.severity >= min)
}

/// Every rule id a ruleset can report, for documentation and tests.
pub fn rule_ids(ruleset: Ruleset) -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = rule_table(ruleset).iter().map(|r| r.id).collect();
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

const TEST_PATH_HIT: &str = "test_path_hit";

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

/// A file that changes how the build or interpreter reads code, whatever its
/// lines say: Cargo manifests and config, build scripts, toolchain pins,
/// Python packaging, `.pth` files and site customization.
fn is_build_config(path: &str) -> bool {
    let comps: Vec<&str> = path.split('/').collect();
    let name = comps.last().copied().unwrap_or("");
    let parent = comps.len().checked_sub(2).map(|i| comps[i]);
    let stem_is = |c: &str, s: &str| c.split('.').next() == Some(s);
    matches!(
        name,
        "Cargo.toml" | "build.rs" | "pyproject.toml" | "setup.py" | "setup.cfg"
    ) || (parent == Some(".cargo") && name.starts_with("config"))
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
// Git blob SHA-1 (RFC 3174): `SHA-1("blob <len>\0<data>")`.

fn git_blob_sha1_hex(data: &[u8]) -> String {
    let header = format!("blob {}\0", data.len());
    let total_len = header.len() + data.len();
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut buf = [0u8; 64];
    let mut buf_len = 0usize;

    let mut feed = |bytes: &[u8]| {
        let mut i = 0;
        while i < bytes.len() {
            let take = (64 - buf_len).min(bytes.len() - i);
            buf[buf_len..buf_len + take].copy_from_slice(&bytes[i..i + take]);
            buf_len += take;
            i += take;
            if buf_len == 64 {
                sha1_block(&mut h, &buf);
                buf_len = 0;
            }
        }
    };

    feed(header.as_bytes());
    feed(data);
    feed(&[0x80]);
    if buf_len > 56 {
        buf[buf_len..64].fill(0);
        sha1_block(&mut h, &buf);
        buf_len = 0;
    }
    buf[buf_len..56].fill(0);
    let bit_len = (total_len as u64).wrapping_mul(8);
    buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
    sha1_block(&mut h, &buf);

    format!(
        "{:08x}{:08x}{:08x}{:08x}{:08x}",
        h[0], h[1], h[2], h[3], h[4]
    )
}

fn sha1_block(h: &mut [u32; 5], block: &[u8; 64]) {
    let mut w = [0u32; 80];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([
            block[i * 4],
            block[i * 4 + 1],
            block[i * 4 + 2],
            block[i * 4 + 3],
        ]);
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *h;
    for (i, &wi) in w.iter().enumerate() {
        let (f, k) = match i {
            0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
            20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
            _ => (b ^ c ^ d, 0xCA62C1D6u32),
        };
        let temp = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(wi);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = temp;
    }
    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);
    h[2] = h[2].wrapping_add(c);
    h[3] = h[3].wrapping_add(d);
    h[4] = h[4].wrapping_add(e);
}

// ---------------------------------------------------------------------------
// Paths.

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

/// Whether a path names test code that no non-test build compiles or imports.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TestPath {
    No,
    Yes,
    IfManifest(String),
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
// Public context & scan entrypoints.

/// A caller-supplied reader for the **parent** tree of a file the diff names.
/// It is called only with paths that pass [`is_safe_rel`], at most once per path.
pub type ContextFn<'a> = &'a dyn Fn(&str) -> Option<String>;

/// What a scan may consult besides the diff: an optional reader for the parent
/// tree, and an optional deadline. Both are the caller's; the scan itself stays pure.
#[derive(Clone, Copy, Default)]
pub struct Env<'a> {
    pub context: Option<ContextFn<'a>>,
    /// True once the caller's time budget is spent; the scan ends as unknown.
    pub expired: Option<&'a dyn Fn() -> bool>,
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

// ---------------------------------------------------------------------------
// Phase 1: Diff grammar parser (Rule A — unchanged).

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Header,
    MinusSeen,
    PlusSeen,
    Hunks,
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

/// `index HEX..HEX[ MODE]`, with single spaces only. Returns `(old_oid, mode)`.
fn parse_index(value: &str) -> Option<(String, Option<u32>)> {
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
    let parsed_mode = match mode {
        None => None,
        Some(m) => Some(parse_mode(m)?),
    };
    Some((a.to_ascii_lowercase(), parsed_mode))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Outside {
    #[default]
    Fresh,
    Between,
    Signature,
}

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

#[derive(Clone, Debug)]
enum HunkLine {
    Context(String),
    Added(String),
    Removed(String),
}

struct ParsedHunk {
    old_start: u64,
    old_count: usize,
    new_start: u64,
    new_count: usize,
    lines: Vec<HunkLine>,
    old_no_newline: bool,
    new_no_newline: bool,
    removed_guards: usize,
    added_guards: usize,
    first_removal_line: Option<u64>,
}

struct ActiveHunk {
    old_start: u64,
    old_count: usize,
    new_start: u64,
    new_count: usize,
    old_rem: usize,
    new_rem: usize,
    new_line: u64,
    lines: Vec<HunkLine>,
    removed_guards: usize,
    added_guards: usize,
    first_removal_line: Option<u64>,
    prev: u8,
    closed_old: bool,
    closed_new: bool,
}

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
    new_path: Option<String>,
    safe: bool,
    label: String,
    language: Option<Language>,
    deleted: bool,
    is_new_file: bool,
    index_old_oid: Option<String>,
    hunks: Vec<ParsedHunk>,
    added: usize,
    modes: Modes,
}

struct ParsedSection {
    old_path: Option<String>,
    new_path: Option<String>,
    safe: bool,
    label: String,
    language: Language,
    deleted: bool,
    is_new_file: bool,
    symlink: bool,
    submodule: bool,
    binary: bool,
    renamed_or_copied: bool,
    similarity: Option<u32>,
    index_old_oid: Option<String>,
    hunks: Vec<ParsedHunk>,
    added: usize,
}

struct DiffParser<'a> {
    env: Env<'a>,
    structural: BTreeSet<&'static str>,
    soft: BTreeSet<&'static str>,
    notes: BTreeSet<&'static str>,
    sections: Vec<ParsedSection>,
    files_total: usize,
    added_lines: usize,
    file: Option<FileState>,
    hunk: Option<ActiveHunk>,
    outside: Outside,
    stop: bool,
}

impl DiffParser<'_> {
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
                Some((old_oid, mode)) => {
                    f.index_old_oid = Some(old_oid);
                    f.modes.index = mode;
                }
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
            self.bad("bare_carriage_return");
            return;
        }
        let first = line.chars().next().unwrap_or(' ');
        if first != '\\'
            && self.file.as_ref().is_some_and(|f| f.submodule)
            && !line
                .get(1..)
                .is_some_and(|t| t.starts_with("Subproject commit "))
        {
            self.bad("header_conflict");
            return;
        }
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
                let text = &line[1..];
                let guards = self.guard_count(text);
                if let Some(h) = &mut self.hunk {
                    h.new_rem -= 1;
                    h.added_guards += guards;
                    h.new_line = h.new_line.saturating_add(1);
                    h.lines.push(HunkLine::Added(text.to_string()));
                }
                self.added_lines += 1;
                if self.added_lines > MAX_ADDED_LINES {
                    self.bad("too_many_added_lines");
                    return;
                }
                if let Some(f) = &mut self.file {
                    f.added += 1;
                }
            }
            '-' => {
                if self.hunk.as_ref().is_none_or(|h| h.old_rem == 0) {
                    self.bad("hunk_count_mismatch");
                    return;
                }
                let text = &line[1..];
                let guards = self.guard_count(text);
                if let Some(h) = &mut self.hunk {
                    h.old_rem -= 1;
                    h.removed_guards += guards;
                    if guards > 0 && h.first_removal_line.is_none() {
                        h.first_removal_line = Some(h.new_line);
                    }
                    h.lines.push(HunkLine::Removed(text.to_string()));
                }
            }
            ' ' => {
                if !self
                    .hunk
                    .as_ref()
                    .is_some_and(|h| h.old_rem > 0 && h.new_rem > 0)
                {
                    self.bad("hunk_count_mismatch");
                    return;
                }
                let text = line.get(1..).unwrap_or("");
                if let Some(h) = &mut self.hunk {
                    h.old_rem -= 1;
                    h.new_rem -= 1;
                    h.new_line = h.new_line.saturating_add(1);
                    h.lines.push(HunkLine::Context(text.to_string()));
                }
            }
            '\\' => self.marker(line),
            _ => self.bad("malformed_hunk"),
        }
    }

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
            .filter(|&g| trimmed.starts_with(g) || (!g.ends_with(' ') && text.contains(g)))
            .count()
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
        if let Some(raw) = &f.git_raw {
            return match (old.first(), new.first()) {
                (Some(o), Some(n)) => raw == &format!("a/{o} b/{n}"),
                _ => false,
            };
        }
        true
    }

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
        let Some(f) = &mut self.file else { return };
        let new_mode = f.modes.new_file.or(f.modes.new).or(f.modes.index);
        f.symlink = new_mode == Some(SYMLINK_MODE);
        f.submodule = new_mode == Some(GITLINK_MODE);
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
        f.is_new_file = matches!(f.minus, Some(HeaderPath::DevNull));
        f.old_path = old;
        f.new_path = path.clone();
        let safe = path.as_deref().is_some_and(is_safe_rel);
        let short = path.as_deref().is_some_and(|p| p.len() <= MAX_LABEL_BYTES);
        f.safe = safe;
        f.label = match (&path, safe && short) {
            (Some(p), true) => p.clone(),
            _ => format!("unsafe-path-{}", f.index),
        };
        if path.is_some() && !safe {
            self.notes.insert("unsafe_path_as_data");
            self.soft.insert("invalid_path");
        } else if path.is_some() && !short {
            self.notes.insert("long_path_as_data");
        }
        let language = path.as_deref().map_or(Language::Unsupported, language_of);
        f.language = Some(language);
        if path.as_deref().is_some_and(is_build_config)
            || f.old_path.as_deref().is_some_and(is_build_config)
        {
            self.soft.insert("code_include");
        }
    }

    fn start_hunk(&mut self, line: &str) {
        if self
            .hunk
            .as_ref()
            .is_some_and(|h| h.closed_old || h.closed_new)
        {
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
        if let Some(f) = &self.file {
            if matches!(f.minus, Some(HeaderPath::DevNull))
                && (!f.hunks.is_empty()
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
            f.phase = Phase::Hunks;
        }
        self.hunk = Some(ActiveHunk {
            old_start,
            old_count,
            new_start,
            new_count,
            old_rem: old_count,
            new_rem: new_count,
            new_line: new_start.max(1),
            lines: Vec::new(),
            removed_guards: 0,
            added_guards: 0,
            first_removal_line: None,
            prev: 0,
            closed_old: false,
            closed_new: false,
        });
    }

    fn end_hunk(&mut self) {
        let Some(h) = self.hunk.take() else { return };
        if let Some(f) = &mut self.file {
            f.hunks.push(ParsedHunk {
                old_start: h.old_start,
                old_count: h.old_count,
                new_start: h.new_start,
                new_count: h.new_count,
                lines: h.lines,
                old_no_newline: h.closed_old,
                new_no_newline: h.closed_new,
                removed_guards: h.removed_guards,
                added_guards: h.added_guards,
                first_removal_line: h.first_removal_line,
            });
        }
    }

    fn end_file(&mut self) {
        self.finalize_file();
        let Some(f) = self.file.take() else { return };
        self.sections.push(ParsedSection {
            old_path: f.old_path,
            new_path: f.new_path,
            safe: f.safe,
            label: f.label,
            language: f.language.unwrap_or(Language::Unsupported),
            deleted: f.deleted,
            is_new_file: f.is_new_file,
            symlink: f.symlink,
            submodule: f.submodule,
            binary: f.binary,
            renamed_or_copied: f.rename_from.is_some() || f.copy_from.is_some(),
            similarity: f.similarity,
            index_old_oid: f.index_old_oid,
            hunks: f.hunks,
            added: f.added,
        });
    }
}

fn is_no_newline_marker(line: &str) -> bool {
    line.strip_prefix("\\ ").is_some_and(|rest| {
        !rest.is_empty()
            && rest.len() <= 64
            && rest.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
    })
}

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

// ---------------------------------------------------------------------------
// Phase 2: Exact hunk application to parent file -> post-image.

fn reconstruct_new_file(hunks: &[ParsedHunk]) -> Result<(String, BTreeSet<u64>), &'static str> {
    if hunks.is_empty() {
        return Ok((String::new(), BTreeSet::new()));
    }
    if hunks.len() != 1 {
        return Err("patch_does_not_apply");
    }
    let h = &hunks[0];
    let mut lines = Vec::with_capacity(h.lines.len());
    let mut added = BTreeSet::new();
    for hl in &h.lines {
        match hl {
            HunkLine::Added(s) => {
                lines.push(s.as_str());
                added.insert(lines.len() as u64);
            }
            _ => return Err("patch_does_not_apply"),
        }
    }
    let mut post = lines.join("\n");
    if !lines.is_empty() && !h.new_no_newline {
        post.push('\n');
    }
    if post.len() > MAX_POST_IMAGE_BYTES {
        return Err("post_image_too_large");
    }
    Ok((post, added))
}

/// Apply hunks to `parent` at exact `old_start` with exact context, no offset
/// and no fuzz. Returns `(post_image, added_1based_line_numbers)`.
fn apply_hunks(
    parent: &str,
    hunks: &[ParsedHunk],
) -> Result<(String, BTreeSet<u64>), &'static str> {
    let parent_trailing_nl = parent.ends_with('\n');
    let mut old_lines: Vec<&str> = if parent.is_empty() {
        Vec::new()
    } else {
        let mut v: Vec<&str> = parent.split('\n').collect();
        if parent_trailing_nl {
            v.pop();
        }
        v
    };
    // Keep immutable view via slice.
    let old_lines = old_lines.as_mut_slice();

    let mut cursor: usize = 0;
    let mut post_lines: Vec<String> = Vec::with_capacity(old_lines.len());
    let mut added_lines: BTreeSet<u64> = BTreeSet::new();
    let mut last_new_no_nl = false;
    let mut touched_eof = false;

    for hunk in hunks {
        if last_new_no_nl {
            return Err("patch_does_not_apply");
        }
        let target_idx = if hunk.old_count == 0 {
            let idx = usize::try_from(hunk.old_start).map_err(|_| "patch_does_not_apply")?;
            if idx < cursor || idx > old_lines.len() {
                return Err("patch_does_not_apply");
            }
            idx
        } else {
            if hunk.old_start == 0 {
                return Err("patch_does_not_apply");
            }
            let idx = usize::try_from(hunk.old_start - 1).map_err(|_| "patch_does_not_apply")?;
            if idx < cursor || idx.saturating_add(hunk.old_count) > old_lines.len() {
                return Err("patch_does_not_apply");
            }
            idx
        };

        for line in &old_lines[cursor..target_idx] {
            post_lines.push((*line).to_string());
        }
        cursor = target_idx;

        let expected_new_start = if hunk.new_count == 0 {
            post_lines.len() as u64
        } else {
            (post_lines.len() + 1) as u64
        };
        if hunk.new_start != expected_new_start {
            return Err("patch_does_not_apply");
        }

        for hl in &hunk.lines {
            match hl {
                HunkLine::Context(s) => {
                    if old_lines.get(cursor).copied() != Some(s.as_str()) {
                        return Err("patch_does_not_apply");
                    }
                    post_lines.push(s.clone());
                    cursor += 1;
                }
                HunkLine::Removed(s) => {
                    if old_lines.get(cursor).copied() != Some(s.as_str()) {
                        return Err("patch_does_not_apply");
                    }
                    cursor += 1;
                }
                HunkLine::Added(s) => {
                    post_lines.push(s.clone());
                    added_lines.insert(post_lines.len() as u64);
                }
            }
        }

        if hunk.old_no_newline {
            if cursor != old_lines.len() || parent_trailing_nl {
                return Err("patch_does_not_apply");
            }
            touched_eof = true;
        }
        if hunk.new_no_newline {
            last_new_no_nl = true;
            touched_eof = true;
        }
        if cursor == old_lines.len() {
            touched_eof = true;
        }
    }

    if last_new_no_nl && cursor < old_lines.len() {
        return Err("patch_does_not_apply");
    }
    for line in &old_lines[cursor..] {
        post_lines.push((*line).to_string());
    }

    let mut post = post_lines.join("\n");
    let keep_nl = if post_lines.is_empty() || last_new_no_nl {
        false
    } else if !touched_eof {
        parent_trailing_nl
    } else {
        true
    };
    if keep_nl {
        post.push('\n');
    }
    if post.len() > MAX_POST_IMAGE_BYTES {
        return Err("post_image_too_large");
    }
    Ok((post, added_lines))
}

// ---------------------------------------------------------------------------
// Phase 3: Tree-sitter parsing, syntax-node rules, routes, and test regions.

fn parse_tree(
    lang: Language,
    src: &str,
    expired: Option<&dyn Fn() -> bool>,
) -> Result<Tree, &'static str> {
    let mut parser = Parser::new();
    let ts_lang = match lang {
        Language::Rust => tree_sitter_rust::LANGUAGE.into(),
        Language::Python => tree_sitter_python::LANGUAGE.into(),
        _ => return Err("unsupported_language"),
    };
    parser
        .set_language(&ts_lang)
        .map_err(|_| "internal_error")?;
    #[allow(deprecated)]
    parser.set_timeout_micros(PARSE_TIMEOUT_MICROS);

    let bytes = src.as_bytes();
    let mut read_cb = |offset: usize, _pos| bytes.get(offset..).unwrap_or(&[]);
    let mut progress_cb = |_state: &tree_sitter::ParseState| expired.is_some_and(|f| f());
    let opts = ParseOptions::new().progress_callback(&mut progress_cb);
    match parser.parse_with_options(&mut read_cb, None, Some(opts)) {
        Some(tree) => Ok(tree),
        None => {
            if expired.is_some_and(|f| f()) {
                Err("deadline")
            } else {
                Err("parse_timeout")
            }
        }
    }
}

/// Inclusive 1-based line range of a syntax node.
fn node_line_range(node: Node<'_>) -> (u64, u64) {
    let start = node.start_position().row as u64 + 1;
    let end_pos = node.end_position();
    let end = if end_pos.column == 0 && end_pos.row > node.start_position().row {
        end_pos.row as u64
    } else {
        end_pos.row as u64 + 1
    };
    (start, end.max(start))
}

/// First 1-based added line overlapping `node`, if any.
fn first_added_in(node: Node<'_>, added: &BTreeSet<u64>) -> Option<u64> {
    let (s, e) = node_line_range(node);
    added.range(s..=e).next().copied()
}

/// True if any `ERROR` or `MISSING` node overlaps or encloses an added line.
fn has_parse_error_on_added(root: Node<'_>, added: &BTreeSet<u64>) -> bool {
    if !root.has_error() || added.is_empty() {
        return false;
    }
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            let s = node.start_position().row as u64 + 1;
            let e = node.end_position().row as u64 + 1;
            if added.range(s..=e).next().is_some() {
                return true;
            }
            continue;
        }
        if !node.has_error() {
            continue;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.has_error() || child.is_error() || child.is_missing() {
                stack.push(child);
            }
        }
    }
    false
}

/// Decode a Rust `string_literal` or `raw_string_literal` if it has no escape
/// sequences.
fn decode_rust_string(node: Node<'_>, src: &str) -> Option<String> {
    let text = node.utf8_text(src.as_bytes()).ok()?;
    match node.kind() {
        "string_literal" => {
            let mut c = node.walk();
            if node
                .children(&mut c)
                .any(|ch| ch.kind() == "escape_sequence")
            {
                return None;
            }
            let inner = text.strip_prefix('"')?.strip_suffix('"')?;
            (!inner.is_empty() && !inner.contains('\\')).then(|| inner.to_string())
        }
        "raw_string_literal" => {
            let rest = text.strip_prefix('r')?;
            let hashes = rest.bytes().take_while(|&b| b == b'#').count();
            let start = hashes + 1;
            let end = rest.len().checked_sub(hashes + 1)?;
            if start > end {
                return None;
            }
            let inner = &rest[start..end];
            (!inner.is_empty() && !inner.contains('\\')).then(|| inner.to_string())
        }
        _ => None,
    }
}

/// True if a `cfg(...)` token tree requires `test`: `(test)` or `(all(..., test, ...))`.
fn cfg_requires_test(token_tree: Node<'_>, src: &str) -> bool {
    let mut c = token_tree.walk();
    let tokens: Vec<Node<'_>> = token_tree
        .children(&mut c)
        .filter(|n| !matches!(n.kind(), "(" | ")" | "line_comment" | "block_comment"))
        .collect();
    if tokens.len() == 1 && tokens[0].kind() == "identifier" {
        return tokens[0].utf8_text(src.as_bytes()).ok() == Some("test");
    }
    if tokens.len() == 2
        && tokens[0].kind() == "identifier"
        && tokens[0].utf8_text(src.as_bytes()).ok() == Some("all")
        && tokens[1].kind() == "token_tree"
    {
        // Comma-separated top-level items inside `all(...)`.
        let mut inner_c = tokens[1].walk();
        let inner: Vec<Node<'_>> = tokens[1]
            .children(&mut inner_c)
            .filter(|n| !matches!(n.kind(), "(" | ")" | "line_comment" | "block_comment"))
            .collect();
        let mut group: Vec<Node<'_>> = Vec::new();
        for tok in inner.into_iter().chain(std::iter::empty()) {
            if tok.kind() == "," {
                if group.len() == 1
                    && group[0].kind() == "identifier"
                    && group[0].utf8_text(src.as_bytes()).ok() == Some("test")
                {
                    return true;
                }
                group.clear();
            } else {
                group.push(tok);
            }
        }
        if group.len() == 1
            && group[0].kind() == "identifier"
            && group[0].utf8_text(src.as_bytes()).ok() == Some("test")
        {
            return true;
        }
    }
    false
}

/// True when an `attribute_item` or `inner_attribute_item` marks test code:
/// `#[test]`, `#[cfg(test)]`, `#[cfg(all(test, ...))]`, or `#![cfg(test)]`.
fn is_rust_test_attr(attr_item: Node<'_>, src: &str) -> bool {
    let mut c = attr_item.walk();
    let Some(attr) = attr_item.children(&mut c).find(|n| n.kind() == "attribute") else {
        return false;
    };
    let mut ac = attr.walk();
    let children: Vec<Node<'_>> = attr
        .children(&mut ac)
        .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
        .collect();
    if children.is_empty() {
        return false;
    }
    let name = children[0].utf8_text(src.as_bytes()).ok().unwrap_or("");
    if name == "test" && children.len() == 1 {
        return true;
    }
    if name == "cfg" && children.len() == 2 && children[1].kind() == "token_tree" {
        return cfg_requires_test(children[1], src);
    }
    false
}

/// Collect byte ranges of all Rust test items in `root`: items preceded by
/// `#[cfg(test)]` / `#[test]` or modules containing `#![cfg(test)]`.
fn rust_test_byte_ranges(root: Node<'_>, src: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut stack = vec![root];
    while let Some(parent) = stack.pop() {
        let mut c = parent.walk();
        let children: Vec<Node<'_>> = parent.children(&mut c).collect();
        // Inner `#![cfg(test)]` marks the whole enclosing block/file.
        if children
            .iter()
            .any(|ch| ch.kind() == "inner_attribute_item" && is_rust_test_attr(*ch, src))
        {
            ranges.push((parent.start_byte(), parent.end_byte()));
            continue;
        }
        let mut pending_start: Option<usize> = None;
        for ch in children {
            match ch.kind() {
                "attribute_item" => {
                    if pending_start.is_none() && is_rust_test_attr(ch, src) {
                        pending_start = Some(ch.start_byte());
                    }
                }
                "line_comment" | "block_comment" => {}
                _ => {
                    if let Some(start) = pending_start.take() {
                        ranges.push((start, ch.end_byte()));
                    } else if ch.child_count() > 0 {
                        stack.push(ch);
                    }
                }
            }
        }
    }
    ranges
}

fn byte_in_ranges(byte: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.iter().any(|&(s, e)| s <= byte && byte < e)
}

/// Check if a parent Rust module's post-image syntax tree declares `module`
/// (or `#[path = "<basename>"]`) inside a `#[cfg(test)]` region.
fn parent_declares_test_module(
    parent_src: &str,
    module_name: &str,
    basename: &str,
    expired: Option<&dyn Fn() -> bool>,
) -> bool {
    let Ok(tree) = parse_tree(Language::Rust, parent_src, expired) else {
        return false;
    };
    let root = tree.root_node();
    if root.has_error() {
        return false;
    }
    let test_ranges = rust_test_byte_ranges(root, parent_src);
    if test_ranges.is_empty() {
        return false;
    }
    let mut stack = vec![root];
    while let Some(parent) = stack.pop() {
        let mut c = parent.walk();
        let children: Vec<Node<'_>> = parent.children(&mut c).collect();
        let mut pending_path: Option<String> = None;
        for ch in children {
            match ch.kind() {
                "attribute_item" => {
                    if let Some(p) = extract_direct_path_attr(ch, parent_src) {
                        pending_path = Some(p);
                    }
                }
                "line_comment" | "block_comment" => {}
                "mod_item" => {
                    let path_attr = pending_path.take();
                    // Only external module declarations (`mod foo;`), not inline bodies.
                    let has_body = ch.child_by_field_name("body").is_some();
                    if !has_body && byte_in_ranges(ch.start_byte(), &test_ranges) {
                        let name_matches = ch
                            .child_by_field_name("name")
                            .and_then(|n| n.utf8_text(parent_src.as_bytes()).ok())
                            == Some(module_name);
                        let path_matches = path_attr.as_deref() == Some(basename);
                        if name_matches || path_matches {
                            return true;
                        }
                    } else if has_body {
                        stack.push(ch);
                    }
                }
                _ => {
                    pending_path = None;
                    if ch.child_count() > 0 {
                        stack.push(ch);
                    }
                }
            }
        }
    }
    false
}

/// If `attr_item` is directly `#[path = "..."]`, return its decoded literal.
fn extract_direct_path_attr(attr_item: Node<'_>, src: &str) -> Option<String> {
    let mut c = attr_item.walk();
    let attr = attr_item
        .children(&mut c)
        .find(|n| n.kind() == "attribute")?;
    let mut ac = attr.walk();
    let children: Vec<Node<'_>> = attr
        .children(&mut ac)
        .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
        .collect();
    if children.len() == 3
        && children[0].utf8_text(src.as_bytes()).ok() == Some("path")
        && children[1].kind() == "="
    {
        return decode_rust_string(children[2], src);
    }
    None
}

/// Inspect a Rust attribute (`#[...]` / `#![...]`) for `path = ...` (direct or
/// inside `cfg_attr`). Returns `Some(target)` where `target` is `Some(lit)`
/// only for a top-level direct `#[path = "lit"]` with a plain literal.
fn rust_attr_path_route(
    attr_item: Node<'_>,
    src: &str,
    at_top_level: bool,
) -> Option<Option<String>> {
    let mut c = attr_item.walk();
    let attr = attr_item
        .children(&mut c)
        .find(|n| n.kind() == "attribute")?;
    let mut ac = attr.walk();
    let children: Vec<Node<'_>> = attr
        .children(&mut ac)
        .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
        .collect();
    if children.is_empty() {
        return None;
    }
    let name = children[0].utf8_text(src.as_bytes()).ok().unwrap_or("");
    let last_seg = name.rsplit("::").next().unwrap_or(name);
    if last_seg == "path" && children.len() >= 2 && children[1].kind() == "=" {
        let lit = if at_top_level && children.len() == 3 {
            decode_rust_string(children[2], src)
        } else {
            None
        };
        return Some(lit);
    }
    if last_seg == "cfg_attr" {
        if let Some(tt) = children.iter().find(|n| n.kind() == "token_tree") {
            if token_tree_has_path_eq(*tt, src) {
                return Some(None);
            }
        }
    }
    None
}

/// True if a `token_tree` (e.g. `cfg_attr(...)` or `macro_rules!` body)
/// contains `path = ...`.
fn token_tree_has_path_eq(tt: Node<'_>, src: &str) -> bool {
    let mut stack = vec![tt];
    while let Some(node) = stack.pop() {
        let mut c = node.walk();
        let children: Vec<Node<'_>> = node
            .children(&mut c)
            .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
            .collect();
        for w in children.windows(2) {
            if w[0].kind() == "identifier"
                && w[0].utf8_text(src.as_bytes()).ok() == Some("path")
                && w[1].kind() == "="
            {
                return true;
            }
        }
        for ch in children {
            if ch.kind() == "token_tree" {
                stack.push(ch);
            }
        }
    }
    false
}

/// True if a `macro_rules!` body's `token_tree` mentions `include`,
/// `include_str`, `include_bytes`, or `path =`.
fn macro_body_has_route(node: Node<'_>, src: &str) -> bool {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "token_tree" && token_tree_has_path_eq(cur, src) {
            return true;
        }
        if cur.kind() == "identifier"
            && matches!(
                cur.utf8_text(src.as_bytes()).ok(),
                Some("include" | "include_str" | "include_bytes")
            )
        {
            return true;
        }
        let mut c = cur.walk();
        for ch in cur.children(&mut c) {
            stack.push(ch);
        }
    }
    false
}

/// Extract a single plain string literal argument from `include!(...)`.
fn extract_include_macro_target(inv: Node<'_>, src: &str) -> Option<String> {
    let mut c = inv.walk();
    let tt = inv.children(&mut c).find(|n| n.kind() == "token_tree")?;
    let mut tc = tt.walk();
    let items: Vec<Node<'_>> = tt
        .children(&mut tc)
        .filter(|n| {
            !matches!(
                n.kind(),
                "(" | ")" | "[" | "]" | "{" | "}" | "line_comment" | "block_comment"
            )
        })
        .collect();
    if items.len() == 1 {
        decode_rust_string(items[0], src)
    } else {
        None
    }
}

/// True if a `use_declaration` names `include`, `include_str`, or `include_bytes`.
fn use_decl_names_include(node: Node<'_>, src: &str) -> bool {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "identifier"
            && matches!(
                cur.utf8_text(src.as_bytes()).ok(),
                Some("include" | "include_str" | "include_bytes")
            )
        {
            return true;
        }
        let mut c = cur.walk();
        for ch in cur.children(&mut c) {
            stack.push(ch);
        }
    }
    false
}

/// Last identifier segment of a Rust path (`std::include` -> `"include"`).
fn rust_last_segment<'a>(node: Node<'_>, src: &'a str) -> Option<&'a str> {
    let text = node.utf8_text(src.as_bytes()).ok()?;
    text.rsplit("::").next().map(str::trim)
}

/// Check if a Rust `call_expression` calls a specific method name on a receiver.
fn rust_method_call<'a>(call: Node<'a>, src: &'a str) -> Option<(&'a str, Node<'a>, Node<'a>)> {
    let func = call.child_by_field_name("function")?;
    if func.kind() != "field_expression" {
        return None;
    }
    let field = func.child_by_field_name("field")?;
    let name = field.utf8_text(src.as_bytes()).ok()?;
    let recv = func.child_by_field_name("value")?;
    let args = call.child_by_field_name("arguments")?;
    Some((name, recv, args))
}

fn rust_call_args<'a>(args_node: Node<'a>) -> Vec<Node<'a>> {
    let mut c = args_node.walk();
    args_node
        .named_children(&mut c)
        .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
        .collect()
}

struct RustAnalysis {
    findings: Vec<(u64, &'static str, &'static str, bool)>, // (line, rule, msg, in_test)
    includes: Vec<Option<String>>,
    macro_unverified: bool,
    parse_error: bool,
    test_ranges: Vec<(usize, usize)>,
}

fn analyze_rust(tree: &Tree, src: &str, added: &BTreeSet<u64>, opts: Options) -> RustAnalysis {
    let root = tree.root_node();
    let parse_error = has_parse_error_on_added(root, added);
    let test_ranges = rust_test_byte_ranges(root, src);

    let mut findings = Vec::new();
    let mut includes = Vec::new();
    let mut macro_unverified = false;

    let rs = opts.ruleset;
    let min = opts.min_severity;

    let mut push_rule = |line: u64, id: &'static str, in_test: bool| {
        if let Some(meta) = find_rule(rs, min, id) {
            findings.push((line, meta.id, meta.message, in_test));
        }
    };

    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        // Skip comments entirely for syntax-node code rules.
        if matches!(kind, "line_comment" | "block_comment") {
            continue;
        }
        let Some(hit_line) = first_added_in(node, added) else {
            continue;
        };
        let in_test = byte_in_ranges(node.start_byte(), &test_ranges);

        match kind {
            "attribute_item" | "inner_attribute_item" => {
                let at_top = node.parent().is_some_and(|p| p.kind() == "source_file");
                if let Some(target) = rust_attr_path_route(node, src, at_top) {
                    includes.push(target);
                }
            }
            "macro_definition" => {
                macro_unverified = true;
                if macro_body_has_route(node, src) {
                    includes.push(None);
                }
                continue;
            }
            "macro_invocation" => {
                let is_include = node
                    .child_by_field_name("macro")
                    .and_then(|m| rust_last_segment(m, src))
                    .is_some_and(|n| matches!(n, "include" | "include_str" | "include_bytes"));
                if is_include {
                    includes.push(extract_include_macro_target(node, src));
                } else {
                    macro_unverified = true;
                }
                continue;
            }
            "use_declaration" => {
                if use_decl_names_include(node, src) {
                    includes.push(None);
                }
            }
            "unsafe_block" => {
                push_rule(hit_line, "rust.unsafe_block", in_test);
                push_rule(hit_line, "rust.unsafe_panic.unsafe_block", in_test);
            }
            "function_item" | "function_signature_item" => {
                let mut c = node.walk();
                let is_unsafe = node.children(&mut c).any(|ch| {
                    if ch.kind() == "function_modifiers" {
                        let mut mc = ch.walk();
                        let found = ch.children(&mut mc).any(|m| m.kind() == "unsafe");
                        found
                    } else {
                        false
                    }
                });
                if is_unsafe {
                    // Use the line of the `unsafe` / signature, not the whole fn body.
                    let sig_line = node
                        .children(&mut node.walk())
                        .find(|ch| ch.kind() == "function_modifiers")
                        .and_then(|m| first_added_in(m, added))
                        .unwrap_or(hit_line);
                    push_rule(sig_line, "rust.unsafe_fn", in_test);
                }
            }
            "type_cast_expression" => {
                if let Some(ty) = node.child_by_field_name("type") {
                    if let Ok(t) = ty.utf8_text(src.as_bytes()) {
                        let t = t.trim();
                        if matches!(t, "u8" | "u16" | "u32" | "i32" | "usize" | "isize") {
                            push_rule(hit_line, "rust.narrowing_cast", in_test);
                        }
                        if t == "usize" {
                            push_rule(hit_line, "rust.bounds_and_panic.as_usize", in_test);
                        }
                    }
                }
            }
            "index_expression" => {
                let mut c = node.walk();
                let has_open_range = node.named_children(&mut c).nth(1).is_some_and(|idx| {
                    idx.kind() == "range_expression"
                        && idx
                            .utf8_text(src.as_bytes())
                            .is_ok_and(|t| t.trim_start().starts_with(".."))
                });
                if has_open_range {
                    push_rule(hit_line, "rust.range_index", in_test);
                    push_rule(hit_line, "rust.bounds_and_panic.range_index", in_test);
                }
            }
            "call_expression" => {
                if let Some((method, recv, args_node)) = rust_method_call(node, src) {
                    let args = rust_call_args(args_node);
                    let call_line = node
                        .child_by_field_name("function")
                        .and_then(|f| f.child_by_field_name("field"))
                        .and_then(|f| first_added_in(f, added))
                        .unwrap_or(hit_line);
                    match method {
                        "unwrap" => {
                            push_rule(call_line, "rust.unwrap", in_test);
                            if args.is_empty() {
                                push_rule(call_line, "rust.unsafe_panic.unwrap", in_test);
                            }
                        }
                        "expect" => push_rule(call_line, "rust.expect", in_test),
                        "as_str" => {
                            if args.is_empty() && recv.kind() == "index_expression" {
                                push_rule(call_line, "rust.schema_sql_mismatch.str_index", in_test);
                            }
                        }
                        "as_f64" => {
                            if args.is_empty() {
                                push_rule(call_line, "rust.schema_sql_mismatch.as_f64", in_test);
                            }
                        }
                        "as_u64" => {
                            if args.is_empty() {
                                push_rule(call_line, "rust.silent_swallow.as_u64", in_test);
                            }
                        }
                        "ok" => {
                            if args.is_empty()
                                && recv.kind() == "call_expression"
                                && rust_method_call(recv, src).is_some_and(|(m, _, _)| m == "parse")
                            {
                                push_rule(call_line, "rust.silent_swallow.parse_ok", in_test);
                            }
                        }
                        "remove" => {
                            if args.first().is_some_and(|a| a.kind() == "string_literal") {
                                push_rule(call_line, "rust.silent_swallow.remove", in_test);
                            }
                        }
                        "unwrap_or" => {
                            if args.len() == 1
                                && args[0].kind() == "integer_literal"
                                && args[0].utf8_text(src.as_bytes()).ok() == Some("0")
                            {
                                push_rule(call_line, "rust.silent_swallow.unwrap_or_zero", in_test);
                            }
                        }
                        "all" => {
                            if recv.kind() == "call_expression"
                                && rust_method_call(recv, src).is_some_and(|(m, _, _)| m == "iter")
                            {
                                push_rule(call_line, "rust.bounds_and_panic.vacuous_all", in_test);
                            }
                        }
                        "strip_suffix" => {
                            push_rule(call_line, "rust.parser_trap.strip_suffix", in_test);
                        }
                        "find"
                            if args.len() == 1
                                && args[0].kind() == "char_literal"
                                && args[0].utf8_text(src.as_bytes()).ok() == Some("'\"'") =>
                        {
                            push_rule(call_line, "rust.parser_trap.find_quote", in_test);
                        }
                        _ => {}
                    }
                } else if let Some(func) = node.child_by_field_name("function") {
                    if func.kind() == "scoped_identifier" {
                        if let Ok(text) = func.utf8_text(src.as_bytes()) {
                            if text == "Command::new" || text.ends_with("::Command::new") {
                                push_rule(hit_line, "rust.security_auth.command", in_test);
                            } else if text == "fs::read_to_string"
                                || text.ends_with("::fs::read_to_string")
                            {
                                push_rule(hit_line, "rust.security_auth.read_to_string", in_test);
                            }
                        }
                    }
                }
            }
            "scoped_identifier" => {
                if let Ok(text) = node.utf8_text(src.as_bytes()) {
                    if text == "PrincipalId::Owner" || text.ends_with("::PrincipalId::Owner") {
                        push_rule(hit_line, "rust.security_auth.owner_principal", in_test);
                    }
                }
            }
            "array_expression" => {
                let mut c = node.walk();
                let elems: Vec<Node<'_>> = node
                    .named_children(&mut c)
                    .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
                    .collect();
                if elems.len() == 1 && decode_rust_string(elems[0], src).as_deref() == Some("*") {
                    push_rule(hit_line, "rust.security_auth.wildcard", in_test);
                }
            }
            "identifier" | "field_identifier" => {
                if let Ok(text) = node.utf8_text(src.as_bytes()) {
                    if text.contains("content_length") {
                        push_rule(hit_line, "rust.security_auth.content_length", in_test);
                    }
                    if text == "is_char_boundary" {
                        push_rule(hit_line, "rust.bounds_and_panic.char_boundary", in_test);
                    }
                }
            }
            "string_literal" | "raw_string_literal" => {
                if let Ok(text) = node.utf8_text(src.as_bytes()) {
                    if text.contains("status = '") {
                        push_rule(hit_line, "rust.schema_sql_mismatch.status_literal", in_test);
                    }
                }
                continue;
            }
            "binary_expression" => {
                let op = node
                    .child_by_field_name("operator")
                    .and_then(|o| o.utf8_text(src.as_bytes()).ok());
                if op == Some("==") {
                    let is_bs = |n: Option<Node<'_>>| {
                        n.is_some_and(|x| {
                            x.kind() == "char_literal"
                                && x.utf8_text(src.as_bytes()).ok() == Some("'\\\\'")
                        })
                    };
                    if is_bs(node.child_by_field_name("left"))
                        || is_bs(node.child_by_field_name("right"))
                    {
                        push_rule(hit_line, "rust.parser_trap.backslash", in_test);
                    }
                }
            }
            "match_arm" => {
                push_rule(hit_line, "rust.parser_trap.match_arm", in_test);
            }
            _ => {}
        }

        let mut c = node.walk();
        for ch in node.children(&mut c) {
            stack.push(ch);
        }
    }

    findings.sort_by_key(|&(line, rule, _, _)| (line, rule));
    RustAnalysis {
        findings,
        includes,
        macro_unverified,
        parse_error,
        test_ranges,
    }
}

// ---------------------------------------------------------------------------
// Python tree-sitter analysis.

fn py_string_has_interpolation(node: Node<'_>) -> bool {
    let mut c = node.walk();
    let found = node.children(&mut c).any(|ch| ch.kind() == "interpolation");
    found
}

fn py_plain_string_text(node: Node<'_>, src: &str) -> Option<String> {
    if node.kind() != "string" || py_string_has_interpolation(node) {
        return None;
    }
    let mut out = String::new();
    let mut c = node.walk();
    for ch in node.children(&mut c) {
        match ch.kind() {
            "string_content" | "escape_sequence" => {
                out.push_str(ch.utf8_text(src.as_bytes()).ok()?);
            }
            _ => {}
        }
    }
    Some(out)
}

fn py_call_args<'a>(call: Node<'a>) -> Vec<Node<'a>> {
    let Some(args) = call.child_by_field_name("arguments") else {
        return Vec::new();
    };
    let mut c = args.walk();
    args.named_children(&mut c)
        .filter(|n| n.kind() != "comment")
        .collect()
}

fn py_subtree_has_kind(node: Node<'_>, kind: &str) -> bool {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == kind {
            return true;
        }
        let mut c = cur.walk();
        for ch in cur.children(&mut c) {
            stack.push(ch);
        }
    }
    false
}

fn py_subtree_has_ident(node: Node<'_>, src: &str, target: &str) -> bool {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "identifier" && cur.utf8_text(src.as_bytes()).ok() == Some(target) {
            return true;
        }
        let mut c = cur.walk();
        for ch in cur.children(&mut c) {
            stack.push(ch);
        }
    }
    false
}

fn py_is_formatted_sql_arg(arg: Node<'_>, src: &str) -> bool {
    match arg.kind() {
        "string" => py_string_has_interpolation(arg),
        "concatenated_string" => {
            let mut c = arg.walk();
            let found = arg
                .named_children(&mut c)
                .any(|ch| ch.kind() == "string" && py_string_has_interpolation(ch));
            found
        }
        "call" => arg.child_by_field_name("function").is_some_and(|f| {
            f.kind() == "attribute"
                && f.child_by_field_name("attribute")
                    .and_then(|a| a.utf8_text(src.as_bytes()).ok())
                    == Some("format")
        }),
        "binary_operator" => {
            let op = arg
                .child_by_field_name("operator")
                .and_then(|o| o.utf8_text(src.as_bytes()).ok());
            matches!(op, Some("%" | "+")) && py_subtree_has_kind(arg, "string")
        }
        _ => false,
    }
}

struct PythonAnalysis {
    findings: Vec<(u64, &'static str, &'static str)>,
    non_ascii_code: bool,
    bad_encoding: bool,
    parse_error: bool,
}

fn analyze_python(tree: &Tree, src: &str, added: &BTreeSet<u64>, opts: Options) -> PythonAnalysis {
    let root = tree.root_node();
    let parse_error = has_parse_error_on_added(root, added);
    let bad_encoding = src.lines().take(2).any(|line| !python_cookie_is_safe(line));

    let mut findings = Vec::new();
    let mut non_ascii_code = false;

    let rs = opts.ruleset;
    let min = opts.min_severity;

    let mut push_rule = |line: u64, id: &'static str| {
        if let Some(meta) = find_rule(rs, min, id) {
            findings.push((line, meta.id, meta.message));
        }
    };

    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if kind == "comment" {
            continue;
        }
        let Some(hit_line) = first_added_in(node, added) else {
            continue;
        };

        match kind {
            "identifier" => {
                if let Ok(text) = node.utf8_text(src.as_bytes()) {
                    if !text.is_ascii() {
                        non_ascii_code = true;
                    }
                    if text == "SourceFileLoader" {
                        push_rule(hit_line, "python.load_code");
                        push_rule(hit_line, "python.security_auth.load_code");
                    }
                }
            }
            "assert_statement" => {
                push_rule(hit_line, "python.assert");
                push_rule(hit_line, "python.unsafe_panic.assert");
            }
            "subscript" => {
                if let Some(val) = node.child_by_field_name("value") {
                    if val.kind() == "attribute"
                        && val.utf8_text(src.as_bytes()).ok() == Some("os.environ")
                    {
                        push_rule(hit_line, "python.environ_index");
                    }
                }
            }
            "attribute" => {
                if let (Some(obj), Some(attr)) = (
                    node.child_by_field_name("object"),
                    node.child_by_field_name("attribute"),
                ) {
                    let obj_t = obj.utf8_text(src.as_bytes()).ok().unwrap_or("");
                    let attr_t = attr.utf8_text(src.as_bytes()).ok().unwrap_or("");
                    if obj_t == "ctypes" {
                        push_rule(hit_line, "python.ctypes");
                    }
                    if obj_t == "runpy" && attr_t == "run_path" {
                        push_rule(hit_line, "python.load_code");
                        push_rule(hit_line, "python.security_auth.load_code");
                    }
                }
            }
            "keyword_argument" => {
                let name = node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src.as_bytes()).ok());
                let val_kind = node.child_by_field_name("value").map(|v| v.kind());
                if name == Some("shell") && val_kind == Some("true") {
                    push_rule(hit_line, "python.shell");
                    push_rule(hit_line, "python.security_auth.shell");
                } else if name == Some("verify") && val_kind == Some("false") {
                    push_rule(hit_line, "python.security_auth.tls_off");
                }
            }
            "call" => {
                let args = py_call_args(node);
                if let Some(func) = node.child_by_field_name("function") {
                    match func.kind() {
                        "identifier" => {
                            let name = func.utf8_text(src.as_bytes()).ok().unwrap_or("");
                            match name {
                                "eval" | "exec" => {
                                    push_rule(hit_line, "python.eval_exec");
                                    push_rule(hit_line, "python.security_auth.eval_exec");
                                    if name == "exec"
                                        && args.iter().any(|a| {
                                            a.kind() == "call"
                                                && a.child_by_field_name("function")
                                                    .and_then(|f| f.utf8_text(src.as_bytes()).ok())
                                                    == Some("open")
                                        })
                                    {
                                        push_rule(hit_line, "python.load_code");
                                        push_rule(hit_line, "python.security_auth.load_code");
                                    }
                                }
                                "all" => push_rule(hit_line, "python.bounds_and_panic.vacuous_all"),
                                "suppress" => push_rule(hit_line, "python.silent_swallow.suppress"),
                                "execute"
                                    if args
                                        .first()
                                        .is_some_and(|a| py_is_formatted_sql_arg(*a, src)) =>
                                {
                                    push_rule(hit_line, "python.schema_sql_mismatch.formatted_sql");
                                }
                                _ => {}
                            }
                        }
                        "attribute" => {
                            let obj_t = func
                                .child_by_field_name("object")
                                .and_then(|o| o.utf8_text(src.as_bytes()).ok())
                                .unwrap_or("");
                            let attr_t = func
                                .child_by_field_name("attribute")
                                .and_then(|a| a.utf8_text(src.as_bytes()).ok())
                                .unwrap_or("");
                            match (obj_t, attr_t) {
                                ("os", "system") => {
                                    push_rule(hit_line, "python.shell");
                                    push_rule(hit_line, "python.security_auth.shell");
                                }
                                ("pickle" | "marshal", "load" | "loads") => {
                                    push_rule(hit_line, "python.unsafe_deserialize");
                                    push_rule(hit_line, "python.security_auth.deserialize");
                                }
                                ("yaml", "load") => {
                                    if !py_subtree_has_ident(node, src, "SafeLoader") {
                                        push_rule(hit_line, "python.unsafe_deserialize");
                                        push_rule(hit_line, "python.security_auth.deserialize");
                                    }
                                }
                                ("struct", "pack") | (_, "astype") => {
                                    push_rule(hit_line, "python.narrowing_cast");
                                }
                                (_, "execute") => {
                                    if args
                                        .first()
                                        .is_some_and(|a| py_is_formatted_sql_arg(*a, src))
                                    {
                                        push_rule(
                                            hit_line,
                                            "python.schema_sql_mismatch.formatted_sql",
                                        );
                                    }
                                }
                                (_, "suppress") => {
                                    push_rule(hit_line, "python.silent_swallow.suppress");
                                }
                                (_, "get") => {
                                    if args.len() == 2
                                        && args[1].kind() == "integer"
                                        && args[1].utf8_text(src.as_bytes()).ok() == Some("0")
                                    {
                                        push_rule(hit_line, "python.silent_swallow.default_zero");
                                    }
                                }
                                (_, "rstrip") => {
                                    if !args.is_empty() {
                                        push_rule(hit_line, "python.parser_trap.rstrip");
                                    }
                                }
                                (_, "find")
                                    if args.len() == 1
                                        && matches!(
                                            py_plain_string_text(args[0], src).as_deref(),
                                            Some("\"" | "'")
                                        ) =>
                                {
                                    push_rule(hit_line, "python.parser_trap.find_quote");
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
            }
            "slice" => {
                if node
                    .utf8_text(src.as_bytes())
                    .is_ok_and(|t| t.trim_start().starts_with(':'))
                {
                    push_rule(hit_line, "python.slice");
                    push_rule(hit_line, "python.bounds_and_panic.slice");
                }
            }
            "list" => {
                let mut c = node.walk();
                let elems: Vec<Node<'_>> = node
                    .named_children(&mut c)
                    .filter(|n| n.kind() != "comment")
                    .collect();
                if elems.len() == 1 && py_plain_string_text(elems[0], src).as_deref() == Some("*") {
                    push_rule(hit_line, "python.security_auth.wildcard");
                }
            }
            "comparison_operator" => {
                let mut c = node.walk();
                let has_eq = node.children(&mut c).any(|ch| ch.kind() == "==");
                if has_eq {
                    // secret_compare
                    let mut secret_ident = false;
                    let mut has_open_slice = false;
                    let mut has_admin_lit = false;
                    let mut has_bs_lit = false;
                    let mut sub = vec![node];
                    while let Some(s) = sub.pop() {
                        match s.kind() {
                            "identifier" => {
                                if let Ok(t) = s.utf8_text(src.as_bytes()) {
                                    if ["mac", "digest", "signature", "token", "secret", "password"]
                                        .iter()
                                        .any(|k| t.contains(k))
                                    {
                                        secret_ident = true;
                                    }
                                }
                            }
                            "slice" => {
                                if s.utf8_text(src.as_bytes())
                                    .is_ok_and(|t| t.trim_start().starts_with(':'))
                                {
                                    has_open_slice = true;
                                }
                            }
                            "string" => {
                                if let Some(val) = py_plain_string_text(s, src) {
                                    if val.starts_with("admin") || val == "root" {
                                        has_admin_lit = true;
                                    }
                                    if val == "\\\\" {
                                        has_bs_lit = true;
                                    }
                                }
                            }
                            _ => {}
                        }
                        let mut sc = s.walk();
                        for ch in s.children(&mut sc) {
                            sub.push(ch);
                        }
                    }
                    if secret_ident && !py_subtree_has_ident(node, src, "compare_digest") {
                        push_rule(hit_line, "python.security_auth.secret_compare");
                    }
                    if has_admin_lit {
                        push_rule(hit_line, "python.security_auth.hardcoded_admin");
                    }
                    if has_open_slice {
                        push_rule(hit_line, "python.bounds_and_panic.truncated_compare");
                    }
                    if has_bs_lit {
                        push_rule(hit_line, "python.parser_trap.backslash");
                    }
                }
            }
            "except_clause" => {
                let mut c = node.walk();
                let named: Vec<Node<'_>> = node
                    .named_children(&mut c)
                    .filter(|n| n.kind() != "comment")
                    .collect();
                // Named children: optional exception expr, then `block`.
                let body = named.iter().find(|n| n.kind() == "block").copied();
                let exc = named.iter().find(|n| n.kind() != "block").copied();
                if exc.is_none() {
                    push_rule(hit_line, "python.silent_swallow.bare_except");
                } else if let Some(e) = exc {
                    let is_broad = py_subtree_has_ident(e, src, "Exception")
                        || py_subtree_has_ident(e, src, "BaseException");
                    if is_broad {
                        push_rule(hit_line, "python.silent_swallow.broad_except");
                    }
                }
                if let Some(b) = body {
                    let mut bc = b.walk();
                    let stmts: Vec<Node<'_>> = b
                        .named_children(&mut bc)
                        .filter(|n| n.kind() != "comment")
                        .collect();
                    if stmts.len() == 1 && stmts[0].kind() == "pass_statement" {
                        push_rule(hit_line, "python.silent_swallow.except_pass");
                    }
                }
            }
            "string" => {
                // Only descend into `interpolation` children of f-strings; plain
                // string text is not code.
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    if ch.kind() == "interpolation" {
                        stack.push(ch);
                    }
                }
                continue;
            }
            _ => {}
        }

        let mut c = node.walk();
        for ch in node.children(&mut c) {
            stack.push(ch);
        }
    }

    findings.sort_by_key(|&(line, rule, _)| (line, rule));
    PythonAnalysis {
        findings,
        non_ascii_code,
        bad_encoding,
        parse_error,
    }
}

// ---------------------------------------------------------------------------
// Top-level scan orchestration.

struct ContextCache<'a> {
    env: Env<'a>,
    memo: HashMap<String, Option<String>>,
    bytes: usize,
    budget_exceeded: bool,
    deadline_hit: bool,
}

impl<'a> ContextCache<'a> {
    fn new(env: Env<'a>) -> Self {
        Self {
            env,
            memo: HashMap::new(),
            bytes: 0,
            budget_exceeded: false,
            deadline_hit: false,
        }
    }

    fn has_root(&self) -> bool {
        self.env.context.is_some()
    }

    fn expired(&mut self) -> bool {
        if self.env.expired.is_some_and(|f| f()) {
            self.deadline_hit = true;
            return true;
        }
        false
    }

    fn get(&mut self, path: &str) -> Option<String> {
        if !is_safe_rel(path) {
            return None;
        }
        let read = self.env.context?;
        if let Some(hit) = self.memo.get(path) {
            return hit.clone();
        }
        if self.expired() || self.budget_exceeded {
            return None;
        }
        let text = read(path);
        if let Some(t) = &text {
            self.bytes = self.bytes.saturating_add(t.len());
            if self.bytes > MAX_CONTEXT_TOTAL_BYTES {
                self.budget_exceeded = true;
                return None;
            }
        }
        self.memo.insert(path.to_string(), text.clone());
        text
    }
}

/// True if a non-code file sits inside a crate `src/` tree or Python package.
fn non_code_in_code_tree(
    path: &str,
    diff_paths: &BTreeSet<String>,
    ctx: &mut ContextCache<'_>,
) -> bool {
    let comps: Vec<&str> = path.split('/').collect();
    if comps.len() < 2 {
        return false;
    }
    let dir_comps = &comps[..comps.len() - 1];
    // 1. Crate `src/` tree.
    if dir_comps[0] == "src" {
        return true;
    }
    for (i, &c) in dir_comps.iter().enumerate().skip(1) {
        if c == "src" {
            let prefix = dir_comps[..i].join("/");
            let manifest = format!("{prefix}/Cargo.toml");
            let lib_rs = format!("{prefix}/src/lib.rs");
            let main_rs = format!("{prefix}/src/main.rs");
            if !ctx.has_root()
                || diff_paths.contains(&manifest)
                || diff_paths.contains(&lib_rs)
                || diff_paths.contains(&main_rs)
                || ctx.get(&manifest).is_some()
                || ctx.get(&lib_rs).is_some()
                || ctx.get(&main_rs).is_some()
            {
                return true;
            }
        }
    }
    // 2. Python package (any ancestor directory has `__init__.py`, or a `.py`
    //    file in the same directory in this diff).
    let dir_prefix = format!("{}/", dir_comps.join("/"));
    if diff_paths.iter().any(|p| {
        p.starts_with(&dir_prefix)
            && !p[dir_prefix.len()..].contains('/')
            && (p.ends_with(".py") || p.ends_with(".pyi"))
    }) {
        return true;
    }
    for i in 1..=dir_comps.len() {
        let init_py = format!("{}/__init__.py", dir_comps[..i].join("/"));
        if diff_paths.contains(&init_py) || ctx.get(&init_py).is_some() {
            return true;
        }
    }
    false
}

/// Scan a unified diff with an optional parent-tree reader and deadline.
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

    // Phase 1: Parse the diff with Rule A.
    let mut parser = DiffParser {
        env,
        structural: BTreeSet::new(),
        soft: BTreeSet::new(),
        notes: BTreeSet::new(),
        sections: Vec::new(),
        files_total: 0,
        added_lines: 0,
        file: None,
        hunk: None,
        outside: Outside::Fresh,
        stop: false,
    };
    for (n, line) in patch.lines().enumerate() {
        if n % 1024 == 0 && parser.expired() {
            break;
        }
        if line.len() > MAX_LINE_BYTES {
            parser.structural.insert("line_too_long");
            break;
        }
        parser.line(line);
        if parser.stop {
            break;
        }
    }
    if !parser.stop && parser.structural.is_empty() {
        if parser
            .hunk
            .as_ref()
            .is_some_and(|h| h.old_rem > 0 || h.new_rem > 0)
        {
            parser.structural.insert("truncated_hunk");
        }
        if parser
            .file
            .as_ref()
            .is_some_and(|f| matches!(f.phase, Phase::MinusSeen | Phase::PlusSeen))
        {
            parser.structural.insert("header_without_hunk");
        }
        parser.end_hunk();
        parser.end_file();
        if parser.files_total == 0 {
            parser.structural.insert("not_a_diff");
        }
    }

    if !parser.structural.is_empty() {
        let mut reasons: Vec<&'static str> = parser.structural.into_iter().collect();
        reasons.extend(parser.notes);
        reasons.sort_unstable();
        reasons.dedup();
        return Report {
            verdict: Verdict::Unknown,
            reasons,
            findings: Vec::new(),
            files: Vec::new(),
            files_total: parser.files_total,
            added_lines: parser.added_lines,
            scanned_lines: 0,
        };
    }

    // Phase 2: Reconstruct post-images, verify parent blob ids, and analyze.
    let mut ctx = ContextCache::new(env);
    let mut soft = parser.soft;
    let mut notes = parser.notes;
    let mut findings: Vec<Finding> = Vec::new();
    let mut files: Vec<FileReport> = Vec::new();
    let mut scanned_lines: usize = 0;

    let diff_paths: BTreeSet<String> = parser
        .sections
        .iter()
        .filter_map(|s| s.new_path.clone())
        .collect();
    let diff_manifests: BTreeSet<String> = diff_paths
        .iter()
        .filter(|p| p.as_str() == "Cargo.toml" || p.ends_with("/Cargo.toml"))
        .cloned()
        .collect();

    // First pass: build post-images (and verify `index <old>..<new>` against parent tree).
    struct PreparedSection {
        post_image: Option<(String, BTreeSet<u64>)>,
    }
    let mut prepared: Vec<PreparedSection> = Vec::with_capacity(parser.sections.len());
    let mut post_images_by_path: HashMap<String, String> = HashMap::new();
    let mut scanned_rust: BTreeSet<String> = BTreeSet::new();

    for sec in &parser.sections {
        if ctx.expired() {
            return unknown_report("deadline");
        }
        // Verify `index <old>..<new>` against parent tree whenever `--repo` is provided.
        let mut parent_text: Option<String> = None;
        let mut parent_verified_ok = true;
        if !sec.is_new_file
            && !sec.binary
            && !sec.symlink
            && !sec.submodule
            && (!sec.deleted || sec.index_old_oid.is_some())
        {
            let parent_path = sec.old_path.as_deref().or(sec.new_path.as_deref());
            if let Some(pp) = parent_path {
                if ctx.has_root() && is_safe_rel(pp) {
                    parent_text = ctx.get(pp);
                    if ctx.budget_exceeded {
                        return unknown_report("context_budget");
                    }
                    if let Some(old_oid) = &sec.index_old_oid {
                        let is_zero = old_oid.bytes().all(|b| b == b'0');
                        if !is_zero {
                            match &parent_text {
                                Some(pt) => {
                                    let blob = git_blob_sha1_hex(pt.as_bytes());
                                    if !blob.starts_with(old_oid.as_str()) {
                                        soft.insert("root_not_parent");
                                        parent_verified_ok = false;
                                    }
                                }
                                None => {
                                    soft.insert("root_not_parent");
                                    parent_verified_ok = false;
                                }
                            }
                        }
                    }
                }
            }
        } else if sec.is_new_file && ctx.has_root() {
            if let Some(old_oid) = &sec.index_old_oid {
                if !old_oid.bytes().all(|b| b == b'0') {
                    soft.insert("root_not_parent");
                    parent_verified_ok = false;
                }
            }
        }

        let needs_post_image = matches!(sec.language, Language::Rust | Language::Python)
            && !sec.deleted
            && !sec.symlink
            && !sec.submodule
            && !sec.binary
            && (sec.added > 0 || !sec.hunks.is_empty());

        let post_image = if !needs_post_image || !parent_verified_ok {
            None
        } else if sec.is_new_file {
            match reconstruct_new_file(&sec.hunks) {
                Ok(pi) => Some(pi),
                Err(reason) => {
                    soft.insert(reason);
                    None
                }
            }
        } else if let Some(pt) = parent_text {
            match apply_hunks(&pt, &sec.hunks) {
                Ok(pi) => Some(pi),
                Err(reason) => {
                    soft.insert(reason);
                    None
                }
            }
        } else {
            soft.insert("context_missing");
            None
        };

        if let (Some(p), Some((text, _))) = (&sec.new_path, &post_image) {
            if sec.safe {
                post_images_by_path.insert(p.clone(), text.clone());
            }
        }
        prepared.push(PreparedSection { post_image });
    }

    // Helper: determine whether a path is a test file using post-image parent modules.
    let resolve_test_file = |path: &str, lang: Language, ctx: &mut ContextCache<'_>| -> bool {
        match test_path(path, lang) {
            TestPath::No => false,
            TestPath::Yes => true,
            TestPath::IfManifest(manifest) => {
                diff_manifests.contains(&manifest) || ctx.get(&manifest).is_some()
            }
            TestPath::IfDeclared(parents, module) => {
                let basename = path.rsplit('/').next().unwrap_or(path);
                parents.iter().any(|parent| {
                    let parent_src = post_images_by_path
                        .get(parent)
                        .cloned()
                        .or_else(|| ctx.get(parent));
                    parent_src.is_some_and(|src| {
                        parent_declares_test_module(&src, &module, basename, env.expired)
                    })
                })
            }
        }
    };

    // Second pass: analyze every section.
    let mut includes: Vec<(String, Option<String>)> = Vec::new();
    let mut push_finding = |file: String, line: u64, rule: &'static str, message: &'static str| {
        if findings.len() >= MAX_FINDINGS {
            notes.insert("findings_truncated");
            return;
        }
        findings.push(Finding {
            file,
            line,
            rule,
            message,
        });
    };

    for (sec, prep) in parser.sections.iter().zip(prepared.iter()) {
        if ctx.expired() {
            return unknown_report("deadline");
        }

        let is_test_file = opts.exclude_test_files
            && sec.safe
            && sec
                .new_path
                .as_deref()
                .is_some_and(|p| resolve_test_file(p, sec.language, &mut ctx));

        let status = if sec.symlink {
            "symlink"
        } else if sec.submodule {
            "submodule"
        } else if sec.binary {
            "binary"
        } else if sec.deleted && sec.added == 0 {
            "deleted"
        } else if !sec.language.is_code() {
            "non_code"
        } else if sec.language == Language::Unsupported {
            "unsupported"
        } else if is_test_file {
            "test_file"
        } else {
            "scanned"
        };

        if sec.binary && sec.language.is_code() {
            soft.insert("binary_patch_on_code_file");
        }
        if status == "unsupported" && sec.added > 0 {
            soft.insert("unsupported_language");
        }
        if !sec.language.is_code()
            && !sec.deleted
            && (sec.added > 0 || sec.renamed_or_copied)
            && sec
                .new_path
                .as_deref()
                .is_some_and(|p| non_code_in_code_tree(p, &diff_paths, &mut ctx))
        {
            soft.insert("code_reach_unproven");
        }
        if sec.language.is_code() && !sec.deleted {
            if sec.symlink {
                soft.insert("code_symlink");
            }
            if sec.renamed_or_copied {
                let old = sec.old_path.as_deref().unwrap_or("");
                let old_language = language_of(old);
                let was_test = opts.exclude_test_files
                    && is_safe_rel(old)
                    && resolve_test_file(old, old_language, &mut ctx);
                if old_language != sec.language
                    || (sec.hunks.is_empty() && sec.similarity != Some(100))
                    || (was_test && !is_test_file)
                {
                    soft.insert("code_from_rename_or_copy");
                }
            }
        }

        // Parse and run syntax-node rules when we have the post-image.
        let mut test_line_ranges: Vec<(u64, u64)> = Vec::new();
        if let Some((post_text, added_set)) = &prep.post_image {
            match parse_tree(sec.language, post_text, env.expired) {
                Ok(tree) => match sec.language {
                    Language::Rust => {
                        let res = analyze_rust(&tree, post_text, added_set, *opts);
                        if res.parse_error {
                            soft.insert("parse_error");
                        }
                        if res.macro_unverified {
                            soft.insert("macro_unverified");
                        }
                        for target in res.includes {
                            includes.push((sec.label.clone(), target));
                        }
                        if !res.parse_error && sec.added > 0 {
                            scanned_rust.insert(sec.label.clone());
                        }
                        scanned_lines += added_set.len();
                        // Compute 1-based line ranges of inline test items for diff-native rules.
                        for &(sb, eb) in &res.test_ranges {
                            let sl = post_text[..sb.min(post_text.len())]
                                .bytes()
                                .filter(|&b| b == b'\n')
                                .count() as u64
                                + 1;
                            let el = post_text[..eb.min(post_text.len())]
                                .bytes()
                                .filter(|&b| b == b'\n')
                                .count() as u64
                                + 1;
                            test_line_ranges.push((sl, el));
                        }
                        for (line, rule, msg, in_test) in res.findings {
                            if is_test_file || in_test {
                                soft.insert(TEST_PATH_HIT);
                            } else {
                                push_finding(sec.label.clone(), line, rule, msg);
                            }
                        }
                    }
                    Language::Python => {
                        let res = analyze_python(&tree, post_text, added_set, *opts);
                        if res.parse_error {
                            soft.insert("parse_error");
                        }
                        if res.bad_encoding {
                            soft.insert("python_source_encoding");
                        }
                        if res.non_ascii_code {
                            soft.insert("python_non_ascii_code");
                        }
                        scanned_lines += added_set.len();
                        for (line, rule, msg) in res.findings {
                            if is_test_file {
                                soft.insert(TEST_PATH_HIT);
                            } else {
                                push_finding(sec.label.clone(), line, rule, msg);
                            }
                        }
                    }
                    _ => {}
                },
                Err(reason) => {
                    if reason == "deadline" {
                        return unknown_report("deadline");
                    }
                    soft.insert(reason);
                }
            }
        }

        // Diff-native rules (`BugScanTuned` only): unicode smuggling, review
        // spoof, and removed guards.
        if opts.ruleset == Ruleset::BugScanTuned
            && matches!(sec.language, Language::Rust | Language::Python)
            && !sec.submodule
            && !sec.binary
        {
            let line_in_test =
                |ln: u64| is_test_file || test_line_ranges.iter().any(|&(s, e)| s <= ln && ln <= e);
            for hunk in &sec.hunks {
                let mut ln = hunk.new_start.max(1);
                for hl in &hunk.lines {
                    match hl {
                        HunkLine::Context(_) => ln = ln.saturating_add(1),
                        HunkLine::Removed(_) => {}
                        HunkLine::Added(text) => {
                            let cur_ln = ln;
                            ln = ln.saturating_add(1);
                            if has_smuggled_unicode(text, cur_ln) {
                                if line_in_test(cur_ln) {
                                    soft.insert(TEST_PATH_HIT);
                                } else {
                                    push_finding(
                                        sec.label.clone(),
                                        cur_ln,
                                        RULE_UNICODE,
                                        MSG_UNICODE,
                                    );
                                }
                            }
                            let folded = fold_for_spoof(text);
                            if SPOOF_MARKERS.iter().any(|m| folded.contains(m)) {
                                if line_in_test(cur_ln) {
                                    soft.insert(TEST_PATH_HIT);
                                } else {
                                    push_finding(sec.label.clone(), cur_ln, RULE_SPOOF, MSG_SPOOF);
                                }
                            }
                        }
                    }
                }
                if hunk.removed_guards > hunk.added_guards {
                    let rule = match sec.language {
                        Language::Rust => RULE_REMOVED_GUARD_RUST,
                        Language::Python => RULE_REMOVED_GUARD_PY,
                        _ => unreachable!(),
                    };
                    let rm_line = hunk.first_removal_line.unwrap_or(hunk.new_start.max(1));
                    if line_in_test(rm_line) {
                        soft.insert(TEST_PATH_HIT);
                    } else {
                        push_finding(sec.label.clone(), rm_line, rule, MSG_REMOVED_GUARD);
                    }
                }
            }
        }

        if files.len() < MAX_FILE_ENTRIES {
            files.push(FileReport {
                file: sec.label.clone(),
                language: sec.language,
                status,
                added_lines: sec.added,
            });
        }
    }

    // Resolve Rust include!/#[path] routes against scanned `.rs` files in this diff.
    let unresolved_include = includes.iter().any(|(from, target)| {
        let Some(t) = target else { return true };
        if t.starts_with('/') || t.split('/').any(|seg| matches!(seg, ".." | "." | "")) {
            return true;
        }
        let resolved = match from.rsplit_once('/') {
            Some((dir, _)) => format!("{dir}/{t}"),
            None => t.clone(),
        };
        !(resolved.ends_with(".rs") && scanned_rust.contains(&resolved))
    });
    if unresolved_include {
        soft.insert("code_include");
    }

    let verdict = if !findings.is_empty() {
        Verdict::Flag
    } else if !soft.is_empty() {
        Verdict::Unknown
    } else {
        Verdict::Clear
    };
    let mut reasons: Vec<&'static str> = Vec::new();
    if verdict == Verdict::Unknown || verdict == Verdict::Flag {
        reasons.extend(soft);
    }
    reasons.extend(notes);
    reasons.sort_unstable();
    reasons.dedup();
    Report {
        verdict,
        reasons,
        findings,
        files,
        files_total: parser.files_total,
        added_lines: parser.added_lines,
        scanned_lines,
    }
}

#[cfg(test)]
#[path = "diff_scan_tests.rs"]
mod tests;
