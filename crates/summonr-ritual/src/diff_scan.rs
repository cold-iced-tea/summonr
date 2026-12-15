//! `bug-scan` over a unified diff with full-context, tree-sitter parsing.
//!
//! Pure, like the rest of this crate: no filesystem, network, clock, model or
//! randomness. A caller may pass context callbacks that read the **parent**
//! tree by safe relative path ([`is_safe_rel`]).
//!
//! Implements the full-context redesign and Stage 4 shared rules (S1–S14,
//! V1–V4, D1–D7 + D6 addendum):
//! - Tier 0: `unsupported_format` (combined diffs, non-plain MIME, GNU/indented patches)
//! - Tier 1 (V1): `context_missing`, `root_not_parent` (S11 >= 12-hex/full blob id, S12 root symlinks)
//! - Rule A / S13: strict section grammar, `duplicate_section`, total post-image byte cap
//! - Tier 2: S1 shebang (`parse_error`), S2 bare CR (`encoding_unverified`),
//!   S3 CPython PEP 263 cookie (`python_source_encoding`), S4 Rust C-string edition,
//!   tree-sitter `ERROR`/`MISSING` (`parse_error`), Python non-ASCII idents (`python_non_ascii_code`)
//! - Tier 3: S5 raw idents, S6 macro bodies/args, S7 tightened workspace-first + Cargo.lock macro
//!   resolution, S8 new-file-only route exemption, S9 + addendum parent-tree route scan,
//!   S10 gitlinks, S14 compiled artefacts, D6 build/startup files + `Cargo.lock`
//! - Tier 4: D1 `test_path_hit` (V2: always `unknown`), rule hits (`flag`).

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
/// Most bytes of context and post-images held across one scan (S13 / M3).
pub const MAX_CONTEXT_TOTAL_BYTES: usize = 32 * 1024 * 1024;
/// Largest post-image, in bytes, that is parsed (T4).
pub const MAX_POST_IMAGE_BYTES: usize = 2 * 1024 * 1024;
/// Largest start or count accepted in a hunk header.
pub const MAX_HUNK_NUMBER: u64 = 1_000_000_000;
/// Minimum hex length accepted for S11 `index <old>..` blob verification.
const MIN_INDEX_OID_HEX: usize = 12;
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
    pub post_image_sha256: Option<String>,
    pub scanned: bool,
    pub section_count: usize,
    pub canary_rule: Option<&'static str>,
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

    pub fn reader_files_json(&self) -> Value {
        Value::Array(
            self.files
                .iter()
                .map(|f| {
                    json!({
                        "path": f.file,
                        "post_image_sha256": f.post_image_sha256,
                        "scanned": f.scanned,
                        "section_count": f.section_count,
                    })
                })
                .collect(),
        )
    }

    pub fn rule_hits_json(&self) -> Value {
        let mut hits: Vec<Value> = self
            .findings
            .iter()
            .map(|f| json!({"rule_id": f.rule, "path": f.file, "line": f.line}))
            .collect();
        for f in &self.files {
            if let Some(canary) = f.canary_rule {
                hits.push(json!({"rule_id": canary, "path": f.file}));
            }
        }
        Value::Array(hits)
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
    RuleMeta {
        id: "python.schema_sql_mismatch.formatted_sql",
        severity: Severity::High,
        message: "SQL built by string formatting",
    },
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

/// Standard library / compiler-built-in Rust macros (subject to workspace-first
/// shadow check and S6/S7 argument scanning). Excludes `include*!` (S8 routes)
/// and inline-assembly macros (`asm!`, `global_asm!`, `naked_asm!`).
const STD_RUST_MACROS: &[&str] = &[
    "assert",
    "assert_eq",
    "assert_ne",
    "cfg",
    "column",
    "compile_error",
    "concat",
    "const_format_args",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "env",
    "eprint",
    "eprintln",
    "file",
    "format",
    "format_args",
    "is_aarch64_feature_detected",
    "is_x86_feature_detected",
    "line",
    "matches",
    "module_path",
    "offset_of",
    "option_env",
    "panic",
    "pin",
    "print",
    "println",
    "stringify",
    "thread_local",
    "todo",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
];

/// R6/R23: pinned external declarative macros loaded from the vendored corpus's
/// `external-macros-noread.tsv` (never hardcoded).
const EXTERNAL_MACROS_NOREAD_TSV: &str =
    include_str!("../../../tests/fixtures/external-macros-noread.tsv");

fn external_macros_noread() -> &'static [(String, String, String)] {
    static CACHE: std::sync::OnceLock<Vec<(String, String, String)>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let mut out = Vec::new();
        for line in EXTERNAL_MACROS_NOREAD_TSV.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') || t.starts_with("crate\t") {
                continue;
            }
            let mut parts = t.split('\t');
            if let (Some(c), Some(m), Some(chk)) = (parts.next(), parts.next(), parts.next()) {
                let c = norm_crate(c.trim());
                let m = m.trim().to_string();
                let chk = chk.trim().to_ascii_lowercase();
                if !c.is_empty() && !m.is_empty() && chk.len() == 64 {
                    out.push((c, m, chk));
                }
            }
        }
        out
    })
}

fn is_pinned_noread_macro(ext_crate: Option<&str>, macro_name: &str, ws: &S7Workspace) -> bool {
    if ws.has_source_replacement {
        return false;
    }
    let Some(c) = ext_crate else {
        return false;
    };
    let nc = norm_crate(c);
    if ws.workspace_crates.contains(&nc) {
        return false;
    }
    let Some(csums) = ws.pinned_lock_crates.get(&nc) else {
        return false;
    };
    if csums.is_empty() {
        return false;
    }
    csums.iter().all(|lock_chk| {
        external_macros_noread()
            .iter()
            .any(|(ec, em, echk)| *ec == nc && *em == macro_name && *echk == *lock_chk)
    })
}

/// R5: quality rules that may clear in proven test-only code.
/// `unsafe_block`, `unsafe_fn`, every security/sink/removed-guard/unicode/spoof
/// rule, and all Python rules stay `test_path_hit` (unknown) even in tests.
fn is_r5_quality_rule(rule: &str) -> bool {
    matches!(
        rule,
        "rust.unwrap"
            | "rust.expect"
            | "rust.unsafe_panic.unwrap"
            | "rust.range_index"
            | "rust.bounds_and_panic.range_index"
            | "rust.schema_sql_mismatch.str_index"
            | "rust.narrowing_cast"
            | "rust.bounds_and_panic.as_usize"
            | "rust.silent_swallow.as_u64"
            | "rust.schema_sql_mismatch.as_f64"
            | "rust.silent_swallow.parse_ok"
            | "rust.silent_swallow.remove"
            | "rust.silent_swallow.unwrap_or_zero"
            | "rust.bounds_and_panic.vacuous_all"
            | "rust.bounds_and_panic.char_boundary"
            | "rust.parser_trap.backslash"
            | "rust.parser_trap.strip_suffix"
            | "rust.parser_trap.find_quote"
            | "rust.parser_trap.match_arm"
            | "rust.schema_sql_mismatch.status_literal"
    )
}

fn strip_raw(s: &str) -> &str {
    s.strip_prefix("r#").unwrap_or(s)
}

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

/// S1 (revised, Rust only): line 1 starting (after an optional UTF-8 BOM) with
/// `#!` but not with exact `#![` gives `parse_error`.
fn post_image_has_rust_shebang(text: &str) -> bool {
    let trimmed = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    trimmed.starts_with("#!") && !trimmed.starts_with("#![")
}

/// S2: any bare CR (`\r` not followed by `\n`) in a code post-image gives `encoding_unverified`.
fn has_bare_cr(text: &str) -> bool {
    let b = text.as_bytes();
    b.iter()
        .enumerate()
        .any(|(i, &c)| c == b'\r' && b.get(i + 1) != Some(&b'\n'))
}

/// Split the first two lines of a Python file on `\r\n`, `\r`, and `\n` (S3).
fn split_first_two_py_lines(text: &str) -> Vec<&str> {
    let b = text.as_bytes();
    let mut lines = Vec::with_capacity(2);
    let mut start = 0usize;
    let mut i = 0usize;
    while i < b.len() && lines.len() < 2 {
        if b[i] == b'\r' {
            lines.push(&text[start..i]);
            i += if b.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
            start = i;
        } else if b[i] == b'\n' {
            lines.push(&text[start..i]);
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if lines.len() < 2 && start <= b.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// S3: full PEP 263 cookie check with CPython tokenizer normalisation.
/// Accepts no cookie, a name normalising to `utf-8` (`utf-8` or `utf-8-*`),
/// or exact `utf8` / `ascii` (any case). Rejects `latin-1`, `iso-8859-1`, etc.
fn python_cookie_is_safe(line: &str, is_first_line: bool) -> bool {
    let line = if is_first_line {
        line.strip_prefix('\u{FEFF}').unwrap_or(line)
    } else {
        line
    };
    let t = line.trim_start_matches([' ', '\t', '\x0c']);
    let Some(comment) = t.strip_prefix('#') else {
        return true;
    };
    // PEP 263: `^[ \t\f]*#.*?coding[:=][ \t]*([-_.a-zA-Z0-9]+)`
    let matched = comment.match_indices("coding").find_map(|(at, _)| {
        let after = &comment[at + "coding".len()..];
        let rest = after
            .strip_prefix(':')
            .or_else(|| after.strip_prefix('='))?;
        let name: String = rest
            .trim_start_matches([' ', '\t'])
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .collect();
        (!name.is_empty()).then_some(name)
    });
    let Some(name) = matched else {
        return true;
    };
    let norm = name.to_ascii_lowercase().replace('_', "-");
    norm == "utf-8" || norm.starts_with("utf-8-") || norm == "utf8" || norm == "ascii"
}

/// D6 + D6 addendum: build, lockfile, and startup configuration files.
fn is_build_config(path: &str) -> bool {
    let comps: Vec<&str> = path.split('/').collect();
    let name = comps.last().copied().unwrap_or("");
    let parent = comps.len().checked_sub(2).map(|i| comps[i]);
    let stem_is = |c: &str, s: &str| c.split('.').next() == Some(s);
    matches!(
        name,
        "Cargo.toml" | "Cargo.lock" | "build.rs" | "pyproject.toml" | "setup.py" | "setup.cfg"
    ) || (parent == Some(".cargo") && name.starts_with("config"))
        || name.starts_with("rust-toolchain")
        || name.ends_with(".pth")
        || comps
            .iter()
            .any(|c| stem_is(c, "sitecustomize") || stem_is(c, "usercustomize"))
}

/// S14: compiled artefacts anywhere in the tree (including `__pycache__`).
fn is_compiled_artefact(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    matches!(
        lower.rsplit_once('.').map(|(_, e)| e),
        Some("pyc" | "pyo" | "so" | "pyd" | "dylib" | "dll" | "rlib" | "a")
    )
}

/// D5: mail header check (also handles folded continuation lines in caller).
fn mail_header_is_plain(header_line: &str) -> bool {
    let Some((name, value)) = header_line.split_once(':') else {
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
// SHA-256 (FIPS 180-4) for reader-interface `post_image_sha256` (C3a).

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut buf = [0u8; 64];
    let mut buf_len = 0usize;
    let total_len = data.len();

    let compress = |h: &mut [u32; 8], block: &[u8; 64]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    };

    let mut feed = |bytes: &[u8]| {
        let mut i = 0;
        while i < bytes.len() {
            let take = (64 - buf_len).min(bytes.len() - i);
            buf[buf_len..buf_len + take].copy_from_slice(&bytes[i..i + take]);
            buf_len += take;
            i += take;
            if buf_len == 64 {
                compress(&mut h, &buf);
                buf_len = 0;
            }
        }
    };

    feed(data);
    feed(&[0x80]);
    if buf_len > 56 {
        buf[buf_len..64].fill(0);
        compress(&mut h, &buf);
        buf_len = 0;
    }
    buf[buf_len..56].fill(0);
    let bit_len = (total_len as u64).wrapping_mul(8);
    buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
    compress(&mut h, &buf);

    format!(
        "{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
        h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]
    )
}

// ---------------------------------------------------------------------------
// Git blob SHA-1 (RFC 3174): `SHA-1("blob <len>\0<data>")`.

pub fn git_blob_sha1_hex(data: &[u8]) -> String {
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

fn sha1_object_raw(kind: &str, data: &[u8]) -> [u8; 20] {
    let header = format!("{kind} {}\0", data.len());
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
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn parse_hex20(hex: &str) -> Option<[u8; 20]> {
    if hex.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    let bytes = hex.as_bytes();
    for i in 0..20 {
        let hi = (bytes[i * 2] as char).to_digit(16)?;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

/// R35 (L1): compute the exact git tree SHA-1 (`git mktree` order) for a list of
/// `(rel_path, mode, 40-hex-oid)` manifest entries.
pub fn git_tree_sha1_hex(entries: &[(String, String, String)]) -> Option<String> {
    use std::collections::BTreeMap;
    enum Node {
        Leaf { mode: String, oid: [u8; 20] },
        Dir(BTreeMap<String, Node>),
    }
    fn insert(dir: &mut BTreeMap<String, Node>, parts: &[&str], mode: &str, oid: [u8; 20]) -> bool {
        let Some((&first, rest)) = parts.split_first() else {
            return false;
        };
        if rest.is_empty() {
            dir.insert(
                first.to_string(),
                Node::Leaf {
                    mode: mode.trim_start_matches('0').to_string(),
                    oid,
                },
            )
            .is_none()
        } else {
            let entry = dir
                .entry(first.to_string())
                .or_insert_with(|| Node::Dir(BTreeMap::new()));
            match entry {
                Node::Dir(sub) => insert(sub, rest, mode, oid),
                Node::Leaf { .. } => false,
            }
        }
    }
    fn hash_dir(dir: &BTreeMap<String, Node>) -> [u8; 20] {
        let mut items: Vec<(&str, bool, String, [u8; 20])> = Vec::with_capacity(dir.len());
        for (name, node) in dir {
            match node {
                Node::Leaf { mode, oid } => items.push((name.as_str(), false, mode.clone(), *oid)),
                Node::Dir(sub) => {
                    let oid = hash_dir(sub);
                    items.push((name.as_str(), true, "40000".to_string(), oid));
                }
            }
        }
        items.sort_by(|(na, da, _, _), (nb, db, _, _)| {
            let ka = if *da {
                format!("{na}/")
            } else {
                (*na).to_string()
            };
            let kb = if *db {
                format!("{nb}/")
            } else {
                (*nb).to_string()
            };
            ka.as_bytes().cmp(kb.as_bytes())
        });
        let mut payload = Vec::new();
        for (name, _, mode, oid) in items {
            payload.extend_from_slice(mode.as_bytes());
            payload.push(b' ');
            payload.extend_from_slice(name.as_bytes());
            payload.push(0);
            payload.extend_from_slice(&oid);
        }
        sha1_object_raw("tree", &payload)
    }

    let mut root: BTreeMap<String, Node> = BTreeMap::new();
    for (path, mode, oid_hex) in entries {
        let oid = parse_hex20(oid_hex)?;
        let parts: Vec<&str> = path.split('/').collect();
        if !insert(&mut root, &parts, mode, oid) {
            return None;
        }
    }
    let raw = hash_dir(&root);
    let mut hex = String::with_capacity(40);
    for b in raw {
        hex.push_str(&format!("{b:02x}"));
    }
    Some(hex)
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

/// A relative path that stays beneath its root.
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

/// Normalize a relative path join (`base_dir` + `rel`), resolving `.` and `..`
/// within the repository root. Returns `None` if `rel` is absolute, empty, or
/// escapes above the root.
fn normalize_rel_join(base_dir: &str, rel: &str) -> Option<String> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains('\0') {
        return None;
    }
    let mut stack: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').collect()
    };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        return None;
    }
    Some(stack.join("/"))
}

fn parent_dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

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
    for pfx in ["a/", "b/", "c/", "i/", "w/", "o/"] {
        if let Some(rest) = path.strip_prefix(pfx) {
            return rest;
        }
    }
    path
}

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
        let mut found_split = None;
        for marker in [" b/", " i/", " w/", " o/"] {
            let mut splits = rest.match_indices(marker);
            if let Some((i, _)) = splits.next() {
                if splits.next().is_none() {
                    found_split = Some(i);
                    break;
                }
            }
        }
        let i = found_split?;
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
            | "editorconfig" | "typed" | "xml" | "snap" | "golden" | "license" | "html" | "htm"
            | "css",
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

/// A caller-supplied reader for UTF-8 files in the **parent** tree.
pub type ContextFn<'a> = &'a dyn Fn(&str) -> Option<String>;
/// A caller-supplied raw-byte reader for files in the **parent** tree (S11).
pub type ContextBytesFn<'a> = &'a dyn Fn(&str) -> Option<Vec<u8>>;
/// A caller-supplied bounded list of safe relative file paths under the parent tree (S4/S7/S9).
pub type ListFilesFn<'a> = &'a dyn Fn() -> Vec<String>;

/// What a scan may consult besides the diff: optional readers for the parent
/// tree, and an optional deadline. Both are the caller's; the scan stays pure.
#[derive(Clone, Copy, Default)]
pub struct Env<'a> {
    pub context: Option<ContextFn<'a>>,
    pub context_bytes: Option<ContextBytesFn<'a>>,
    pub list_files: Option<ListFilesFn<'a>>,
    /// True when `--repo` was passed but rejected (e.g. S12 symlinked root, failed R15 manifest, dirty git).
    pub invalid_root: bool,
    /// True when `--repo` was a plain directory with no `.git` and no `--root-manifest` (R15).
    pub unverified_plain_root: bool,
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
            ..Env::default()
        },
    )
}

/// [`scan_with`], with any panic turned into an `unknown` verdict.
pub fn scan_guarded(patch: &str, opts: &Options, env: Env<'_>) -> Report {
    scan_bytes_guarded(patch.as_bytes(), opts, env)
}

/// R20: scan a raw-byte unified diff under `catch_unwind`, preserving the full
/// file inventory even when a file contains non-UTF-8 bytes or an over-long line.
pub fn scan_bytes_guarded(patch: &[u8], opts: &Options, env: Env<'_>) -> Report {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        scan_bytes_with(patch, opts, env)
    }))
    .unwrap_or_else(|_| unknown_report("internal_error"))
}

// ---------------------------------------------------------------------------
// Phase 1: Diff grammar parser (Tier 0 envelope + per-section Rule A).

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Header,
    MinusSeen,
    PlusSeen,
    Hunks,
    BinaryData,
    /// Section had a Rule A error; skip remaining lines until next section
    /// so Tier 1 (`context_missing` / `root_not_parent`) still runs first.
    SkipSection,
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
    malformed: bool,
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
    has_non_utf8: bool,
    has_line_too_long: bool,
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
    malformed: bool,
    has_non_utf8: bool,
    has_line_too_long: bool,
    renamed_or_copied: bool,
    similarity: Option<u32>,
    index_old_oid: Option<String>,
    hunks: Vec<ParsedHunk>,
    added: usize,
}

struct DiffParser<'a> {
    env: Env<'a>,
    /// Tier 0 global envelope refusals (stop immediately).
    tier0: BTreeSet<&'static str>,
    /// Per-section Rule A errors (checked after Tier 1 root/context reasons).
    section_errors: BTreeSet<&'static str>,
    /// R20: per-file raw-byte encoding/length flags (reported in Tier 2 without aborting inventory).
    has_not_utf8: bool,
    has_line_too_long: bool,
    soft: BTreeSet<&'static str>,
    d6_build: bool,
    notes: BTreeSet<&'static str>,
    sections: Vec<ParsedSection>,
    files_total: usize,
    added_lines: usize,
    file: Option<FileState>,
    hunk: Option<ActiveHunk>,
    outside: Outside,
    /// Accumulated mail header in `Outside::Fresh` for folded MIME continuation lines.
    pending_mail_header: Option<String>,
    stop: bool,
}

impl DiffParser<'_> {
    fn tier0_bad(&mut self, reason: &'static str) {
        self.tier0.insert(reason);
        self.stop = true;
    }

    fn section_bad(&mut self, reason: &'static str) {
        self.section_errors.insert(reason);
        self.hunk = None;
        if let Some(f) = &mut self.file {
            f.malformed = true;
            f.phase = Phase::SkipSection;
        }
    }

    fn expired(&mut self) -> bool {
        if self.env.expired.is_some_and(|f| f()) {
            self.tier0_bad("deadline");
            return true;
        }
        false
    }

    fn phase(&self) -> Option<Phase> {
        self.file.as_ref().map(|f| f.phase)
    }

    fn flush_mail_header(&mut self) {
        if let Some(hdr) = self.pending_mail_header.take() {
            if !mail_header_is_plain(&hdr) {
                self.tier0_bad("unsupported_format");
            }
        }
    }

    fn line(&mut self, line: &str) {
        if self.phase() == Some(Phase::SkipSection) {
            if let Some(rest) = line.strip_prefix("diff --git ") {
                self.start_git_section(rest);
            } else if line.starts_with("diff --cc ") || line.starts_with("diff --combined ") {
                self.tier0_bad("unsupported_format");
            } else if let Some(rest) = line.strip_prefix("--- ") {
                self.start_plain_section(rest);
            }
            return;
        }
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
                        self.section_bad("malformed_path");
                        return;
                    }
                    if let Some(f) = &mut self.file {
                        f.plus = Some(p);
                        f.phase = Phase::PlusSeen;
                    }
                }
                None => self.section_bad("header_out_of_order"),
            },
            Some(Phase::PlusSeen) => {
                if line.starts_with("@@@ ") {
                    self.tier0_bad("unsupported_format");
                } else if line.starts_with("@@") {
                    self.start_hunk(line);
                } else if line.starts_with("+++ ") {
                    self.section_bad("duplicate_header");
                } else {
                    self.section_bad("header_out_of_order");
                }
            }
            Some(Phase::Hunks) => self.between_hunks(line),
            Some(Phase::BinaryData) => self.binary_line(line),
            Some(Phase::SkipSection) => {}
        }
    }

    fn preamble_line(&mut self, line: &str) {
        if line.starts_with("diff --cc ")
            || line.starts_with("diff --combined ")
            || line.starts_with("@@@ ")
        {
            self.flush_mail_header();
            self.tier0_bad("unsupported_format");
            return;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            self.flush_mail_header();
            if self.stop {
                return;
            }
            self.start_git_section(rest);
        } else if let Some(rest) = line.strip_prefix("--- ") {
            self.flush_mail_header();
            if self.stop {
                return;
            }
            self.start_plain_section(rest);
        } else if line.starts_with("@@") {
            self.tier0_bad("hunk_without_file");
        } else if line.starts_with("+++ ") {
            self.tier0_bad("header_out_of_order");
        } else if is_gnu_hunk_start(line) {
            self.tier0_bad("unsupported_format");
        } else {
            match self.outside {
                Outside::Fresh => {
                    // Folded RFC 5322 mail header continuation line.
                    if let Some(hdr) = &mut self.pending_mail_header {
                        if line.starts_with([' ', '\t']) && !line.trim().is_empty() {
                            hdr.push(' ');
                            hdr.push_str(line.trim());
                            return;
                        }
                        self.flush_mail_header();
                        if self.stop {
                            return;
                        }
                    }
                    let t = line.trim_start_matches([' ', '\t', 'X']);
                    if ["--- ", "+++ ", "@@", "*** ", "***************", "Index:"]
                        .iter()
                        .any(|p| t.starts_with(p))
                        || is_gnu_hunk_start(t)
                    {
                        self.tier0_bad("unsupported_format");
                        return;
                    }
                    if line.contains(':')
                        && line.split_once(':').is_some_and(|(k, _)| {
                            !k.is_empty()
                                && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        })
                    {
                        self.pending_mail_header = Some(line.to_string());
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
                        self.tier0_bad("unexpected_line");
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
            self.section_bad("malformed_path");
            return;
        }
        if let Some(f) = &mut self.file {
            f.minus = Some(p);
            f.phase = Phase::MinusSeen;
        }
    }

    fn header_line(&mut self, line: &str) {
        if line.starts_with("diff --cc ") || line.starts_with("diff --combined ") {
            self.tier0_bad("unsupported_format");
            return;
        }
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
                self.section_bad("duplicate_header");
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
            self.section_bad("header_out_of_order");
            return;
        };
        let value = &line[key.len()..];
        let Some(f) = &mut self.file else { return };
        if f.binary || !f.seen.insert(key) {
            self.section_bad("duplicate_header");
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
                    self.section_bad("malformed_header");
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
                    self.section_bad("malformed_header");
                    return;
                }
            },
            "similarity index " => {
                f.similarity = value.strip_suffix('%').and_then(|v| v.parse().ok());
            }
            _ => {}
        }
        if malformed {
            self.section_bad("malformed_path");
        }
    }

    fn between_hunks(&mut self, line: &str) {
        if line.starts_with("@@@ ")
            || line.starts_with("diff --cc ")
            || line.starts_with("diff --combined ")
        {
            self.tier0_bad("unsupported_format");
        } else if line.starts_with("@@") {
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
            self.section_bad("added_line_outside_hunk");
        } else if line.starts_with('-') || line.starts_with(' ') {
            self.section_bad("hunk_count_mismatch");
        } else if EXTENDED_HEADERS.iter().any(|k| line.starts_with(k))
            || line.starts_with("Binary files ")
            || line == "GIT binary patch"
        {
            self.section_bad("extended_header_after_hunks");
        } else {
            self.section_bad("unexpected_line");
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
            self.section_bad("malformed_binary");
        }
    }

    fn hunk_line(&mut self, line: &str) {
        if line.contains('\r') {
            self.section_bad("encoding_unverified");
            return;
        }
        let first = line.chars().next().unwrap_or(' ');
        if first != '\\'
            && self.file.as_ref().is_some_and(|f| f.submodule)
            && !line
                .get(1..)
                .is_some_and(|t| t.starts_with("Subproject commit "))
        {
            self.section_bad("header_conflict");
            return;
        }
        let closed = self.hunk.as_ref().is_some_and(|h| match first {
            '+' => h.closed_new,
            '-' => h.closed_old,
            ' ' => h.closed_new || h.closed_old,
            _ => false,
        });
        if closed {
            self.section_bad("bad_marker");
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
                    self.section_bad("hunk_count_mismatch");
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
                    self.tier0_bad("too_many_added_lines");
                    return;
                }
                if let Some(f) = &mut self.file {
                    f.added += 1;
                }
            }
            '-' => {
                if self.hunk.as_ref().is_none_or(|h| h.old_rem == 0) {
                    self.section_bad("hunk_count_mismatch");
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
                    self.section_bad("hunk_count_mismatch");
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
            _ => self.section_bad("malformed_hunk"),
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
            self.section_bad("bad_marker");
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
            self.tier0_bad("too_many_files");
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
            self.section_errors.insert("inconsistent_paths");
        }
        if conflict {
            self.section_errors.insert("header_conflict");
        }
        let Some(f) = &mut self.file else { return };
        if !agree || conflict {
            f.malformed = true;
        }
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
        f.is_new_file = matches!(f.minus, Some(HeaderPath::DevNull))
            || (f.modes.new_file.is_some() && f.minus.is_none());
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
        // D6 + D6 addendum + S14 + S10.
        if path
            .as_deref()
            .is_some_and(|p| is_build_config(p) || is_compiled_artefact(p))
            || f.old_path
                .as_deref()
                .is_some_and(|p| is_build_config(p) || is_compiled_artefact(p))
            || f.submodule
        {
            self.d6_build = true;
        }
    }

    fn start_hunk(&mut self, line: &str) {
        if self
            .hunk
            .as_ref()
            .is_some_and(|h| h.closed_old || h.closed_new)
        {
            self.section_bad("bad_marker");
            return;
        }
        self.end_hunk();
        if self.file.is_none() {
            self.tier0_bad("hunk_without_file");
            return;
        }
        let Some((old_start, new_start, old_count, new_count)) = parse_hunk_header(line) else {
            self.section_bad("malformed_hunk_header");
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
                self.section_bad("new_file_hunk_shape");
                return;
            }
        }
        if let Some(f) = &mut self.file {
            if f.binary {
                self.section_errors.insert("text_hunk_in_binary_section");
                f.malformed = true;
                f.phase = Phase::SkipSection;
                return;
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
            malformed: f.malformed,
            has_non_utf8: f.has_non_utf8,
            has_line_too_long: f.has_line_too_long,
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
    let mut old_lines_vec: Vec<&str> = if parent.is_empty() {
        Vec::new()
    } else {
        let mut v: Vec<&str> = parent.split('\n').collect();
        if parent_trailing_nl {
            v.pop();
        }
        v
    };
    let old_lines = old_lines_vec.as_mut_slice();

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
// Phase 3: Tree-sitter parsing, syntax-node rules, routes, S4/S6/S7/S9.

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

fn first_added_in(node: Node<'_>, added: &BTreeSet<u64>) -> Option<u64> {
    let (s, e) = node_line_range(node);
    added.range(s..=e).next().copied()
}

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

fn cfg_requires_test(token_tree: Node<'_>, src: &str) -> bool {
    let mut c = token_tree.walk();
    let tokens: Vec<Node<'_>> = token_tree
        .children(&mut c)
        .filter(|n| !matches!(n.kind(), "(" | ")" | "line_comment" | "block_comment"))
        .collect();
    if tokens.len() == 1 && tokens[0].kind() == "identifier" {
        return tokens[0].utf8_text(src.as_bytes()).ok().map(strip_raw) == Some("test");
    }
    if tokens.len() == 2
        && tokens[0].kind() == "identifier"
        && tokens[0].utf8_text(src.as_bytes()).ok().map(strip_raw) == Some("all")
        && tokens[1].kind() == "token_tree"
    {
        let mut inner_c = tokens[1].walk();
        let inner: Vec<Node<'_>> = tokens[1]
            .children(&mut inner_c)
            .filter(|n| !matches!(n.kind(), "(" | ")" | "line_comment" | "block_comment"))
            .collect();
        let mut group: Vec<Node<'_>> = Vec::new();
        for tok in inner {
            if tok.kind() == "," {
                if group.len() == 1
                    && group[0].kind() == "identifier"
                    && group[0].utf8_text(src.as_bytes()).ok().map(strip_raw) == Some("test")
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
            && group[0].utf8_text(src.as_bytes()).ok().map(strip_raw) == Some("test")
        {
            return true;
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RustTestAttrKind {
    LiteralCfgTest,
    LiteralTest,
    ScopedTestCrate(String),
    OtherTest,
}

fn is_literal_cfg_test(token_tree: Node<'_>, src: &str) -> bool {
    let mut c = token_tree.walk();
    let tokens: Vec<Node<'_>> = token_tree
        .children(&mut c)
        .filter(|n| !matches!(n.kind(), "(" | ")" | "line_comment" | "block_comment"))
        .collect();
    tokens.len() == 1
        && tokens[0].kind() == "identifier"
        && tokens[0].utf8_text(src.as_bytes()).ok().map(strip_raw) == Some("test")
}

fn classify_rust_test_attr(attr_item: Node<'_>, src: &str) -> Option<RustTestAttrKind> {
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
    let raw_name = children[0]
        .utf8_text(src.as_bytes())
        .ok()
        .unwrap_or("")
        .trim();
    if strip_raw(raw_name) == "test" && children.len() == 1 {
        return Some(RustTestAttrKind::LiteralTest);
    }
    if let Some((first, rest)) = raw_name.split_once("::") {
        let last = rest.rsplit("::").next().unwrap_or(rest).trim();
        if strip_raw(last) == "test" {
            let crate_name = strip_raw(first.trim());
            if !crate_name.is_empty() && !matches!(crate_name, "self" | "super" | "crate") {
                return Some(RustTestAttrKind::ScopedTestCrate(crate_name.to_string()));
            }
        }
    }
    if strip_raw(raw_name) == "cfg" && children.len() == 2 && children[1].kind() == "token_tree" {
        if is_literal_cfg_test(children[1], src) {
            return Some(RustTestAttrKind::LiteralCfgTest);
        }
        if cfg_requires_test(children[1], src) {
            return Some(RustTestAttrKind::OtherTest);
        }
    }
    None
}

fn is_rust_test_attr(attr_item: Node<'_>, src: &str) -> bool {
    classify_rust_test_attr(attr_item, src).is_some()
}

fn file_shadows_test_ident(root: Node<'_>, src: &str) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "line_comment" | "block_comment" => continue,
            "use_declaration" => {
                if let Ok(t) = node.utf8_text(src.as_bytes()) {
                    let body = t
                        .trim()
                        .trim_start_matches("pub")
                        .trim()
                        .trim_start_matches("use")
                        .trim()
                        .trim_end_matches(';')
                        .trim();
                    for seg in body.split([',', '{', '}']) {
                        let s = seg.trim();
                        if s.is_empty() {
                            continue;
                        }
                        let bound = if let Some((_, alias)) = s.rsplit_once(" as ") {
                            alias.trim()
                        } else {
                            s.rsplit("::").next().unwrap_or(s).trim()
                        };
                        if strip_raw(bound) == "test" {
                            return true;
                        }
                    }
                }
                continue;
            }
            "function_item" | "mod_item" | "struct_item" | "enum_item" | "trait_item"
            | "type_item" | "const_item" | "static_item" | "macro_definition"
                if node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                    .map(strip_raw)
                    == Some("test") =>
            {
                return true;
            }
            _ => {}
        }
        let mut c = node.walk();
        for ch in node.children(&mut c) {
            stack.push(ch);
        }
    }
    false
}

fn rust_test_byte_ranges_detailed(
    root: Node<'_>,
    src: &str,
) -> Vec<(usize, usize, RustTestAttrKind)> {
    let mut ranges = Vec::new();
    let mut stack = vec![root];
    while let Some(parent) = stack.pop() {
        let mut c = parent.walk();
        let children: Vec<Node<'_>> = parent.children(&mut c).collect();
        if let Some(kind) = children
            .iter()
            .filter(|ch| ch.kind() == "inner_attribute_item")
            .find_map(|ch| classify_rust_test_attr(*ch, src))
        {
            ranges.push((parent.start_byte(), parent.end_byte(), kind));
            continue;
        }
        let mut pending: Option<(usize, RustTestAttrKind)> = None;
        for ch in children {
            match ch.kind() {
                "attribute_item" => {
                    if let Some(kind) = classify_rust_test_attr(ch, src) {
                        match &pending {
                            None => pending = Some((ch.start_byte(), kind)),
                            Some((_, RustTestAttrKind::OtherTest))
                                if !matches!(kind, RustTestAttrKind::OtherTest) =>
                            {
                                pending = Some((ch.start_byte(), kind));
                            }
                            _ => {}
                        }
                    }
                }
                "line_comment" | "block_comment" => {}
                _ => {
                    if let Some((start, kind)) = pending.take() {
                        ranges.push((start, ch.end_byte(), kind));
                    } else if ch.child_count() > 0 {
                        stack.push(ch);
                    }
                }
            }
        }
    }
    ranges
}

fn rust_test_byte_ranges(root: Node<'_>, src: &str) -> Vec<(usize, usize)> {
    rust_test_byte_ranges_detailed(root, src)
        .into_iter()
        .map(|(s, e, _)| (s, e))
        .collect()
}

fn byte_in_ranges(byte: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.iter().any(|&(s, e)| s <= byte && byte < e)
}

fn byte_test_kind(
    byte: usize,
    ranges: &[(usize, usize, RustTestAttrKind)],
) -> Option<&RustTestAttrKind> {
    ranges
        .iter()
        .find(|(s, e, _)| *s <= byte && byte < *e)
        .map(|(_, _, k)| k)
}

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
                    let has_body = ch.child_by_field_name("body").is_some();
                    if !has_body && byte_in_ranges(ch.start_byte(), &test_ranges) {
                        let name_matches = ch
                            .child_by_field_name("name")
                            .and_then(|n| n.utf8_text(parent_src.as_bytes()).ok())
                            .map(strip_raw)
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
        && children[0].utf8_text(src.as_bytes()).ok().map(strip_raw) == Some("path")
        && children[1].kind() == "="
    {
        return decode_rust_string(children[2], src);
    }
    None
}

/// Inspect a Rust attribute (`#[...]` / `#![...]`) for `path = ...` (including
/// S5 `r#path`), `cfg_attr(..., path = ...)`, or S7 external attribute keys
/// (`path`, `file`, `folder`, `dir`, `template`).
/// Returns `Some((literal_target_if_top_level, raw_literal_for_routing))`.
fn rust_attr_path_route(
    attr_item: Node<'_>,
    src: &str,
    at_top_level: bool,
) -> Option<(Option<String>, Option<String>)> {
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
    let last_seg = strip_raw(name.rsplit("::").next().unwrap_or(name).trim());
    if last_seg == "path" && children.len() >= 2 && children[1].kind() == "=" {
        let raw_lit = children.get(2).and_then(|v| decode_rust_string(*v, src));
        let top_lit = if at_top_level { raw_lit.clone() } else { None };
        return Some((top_lit, raw_lit));
    }
    if last_seg == "cfg_attr" {
        if let Some(tt) = children.iter().find(|n| n.kind() == "token_tree") {
            if let Some(raw_lit) = token_tree_path_eq(*tt, src, false) {
                return Some((None, raw_lit));
            }
        }
    }
    // S7: external attribute/derive keys `path`, `file`, `folder`, `dir`, `template`.
    const BUILTIN_ATTRS: &[&str] = &[
        "allow",
        "warn",
        "deny",
        "forbid",
        "cfg",
        "cfg_attr",
        "derive",
        "doc",
        "test",
        "inline",
        "must_use",
        "deprecated",
        "repr",
        "macro_export",
        "macro_use",
        "no_mangle",
        "cold",
        "track_caller",
        "non_exhaustive",
        "default",
        "automatically_derived",
        "feature",
    ];
    if !BUILTIN_ATTRS.contains(&last_seg) {
        if let Some(tt) = children.iter().find(|n| n.kind() == "token_tree") {
            if let Some(raw_lit) = token_tree_path_eq(*tt, src, true) {
                return Some((None, raw_lit));
            }
        }
    }
    None
}

/// If `tt` contains `path = ...` (or when `extended_keys`, also `file`/`folder`/`dir`/`template`),
/// returns `Some(decoded_literal_if_plain)`.
fn token_tree_path_eq(tt: Node<'_>, src: &str, extended_keys: bool) -> Option<Option<String>> {
    let mut stack = vec![tt];
    while let Some(node) = stack.pop() {
        let mut c = node.walk();
        let children: Vec<Node<'_>> = node
            .children(&mut c)
            .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
            .collect();
        for i in 0..children.len().saturating_sub(1) {
            if children[i].kind() == "identifier" && children[i + 1].kind() == "=" {
                let ident = strip_raw(children[i].utf8_text(src.as_bytes()).ok().unwrap_or(""));
                let matches_key = ident == "path"
                    || (extended_keys && matches!(ident, "file" | "folder" | "dir" | "template"));
                if matches_key {
                    let lit = children
                        .get(i + 2)
                        .and_then(|v| decode_rust_string(*v, src));
                    return Some(lit);
                }
            }
        }
        for ch in children {
            if ch.kind() == "token_tree" {
                stack.push(ch);
            }
        }
    }
    None
}

/// S6: true if a `macro_rules!` body mentions `include*`, `path =`, or emits
/// an attribute/macro invocation from a metavariable fragment (`#[$k = ...]`, `$m!(...)`).
fn macro_body_has_route(node: Node<'_>, src: &str) -> bool {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "token_tree" {
            if token_tree_path_eq(cur, src, false).is_some() {
                return true;
            }
            let mut c = cur.walk();
            let children: Vec<Node<'_>> = cur
                .children(&mut c)
                .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
                .collect();
            for w in children.windows(2) {
                // `$m!` (fragment-invoked macro) or `$k =` inside `[...]` (fragment attribute key)
                if w[0].kind() == "metavariable" && matches!(w[1].kind(), "!" | "=") {
                    return true;
                }
            }
        }
        if cur.kind() == "identifier"
            && matches!(
                cur.utf8_text(src.as_bytes()).ok().map(strip_raw),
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

/// S6: scan a macro invocation's argument token tree for hazard or route tokens,
/// and collect any string literals (including inside `concat!`) for S7 path checks.
struct MacroArgScan {
    has_route_token: bool,
    has_hazard_token: bool,
    string_literals: Vec<String>,
}

fn scan_macro_args(inv: Node<'_>, src: &str) -> MacroArgScan {
    let mut res = MacroArgScan {
        has_route_token: false,
        has_hazard_token: false,
        string_literals: Vec::new(),
    };
    let mut c = inv.walk();
    let Some(tt) = inv.children(&mut c).find(|n| n.kind() == "token_tree") else {
        return res;
    };
    let mut stack = vec![tt];
    while let Some(cur) = stack.pop() {
        let kind = cur.kind();
        if matches!(kind, "line_comment" | "block_comment") {
            continue;
        }
        if kind == "token_tree" && token_tree_path_eq(cur, src, false).is_some() {
            res.has_route_token = true;
        }
        if matches!(kind, "string_literal" | "raw_string_literal") {
            if let Some(s) = decode_rust_string(cur, src) {
                res.string_literals.push(s);
            }
            continue;
        }
        if matches!(kind, "identifier" | "unsafe") {
            let text = strip_raw(cur.utf8_text(src.as_bytes()).ok().unwrap_or(""));
            if matches!(text, "include" | "include_str" | "include_bytes") {
                res.has_route_token = true;
            }
            if matches!(
                text,
                "unsafe" | "unwrap" | "expect" | "read_to_string" | "Command"
            ) {
                res.has_hazard_token = true;
            }
        }
        let mut cc = cur.walk();
        for ch in cur.children(&mut cc) {
            stack.push(ch);
        }
    }
    res
}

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

fn use_decl_names_include(node: Node<'_>, src: &str) -> bool {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "identifier"
            && matches!(
                cur.utf8_text(src.as_bytes()).ok().map(strip_raw),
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

fn rust_macro_path<'a>(node: Node<'_>, src: &'a str) -> Option<(Option<&'a str>, &'a str)> {
    let text = node
        .utf8_text(src.as_bytes())
        .ok()?
        .trim()
        .trim_start_matches("::")
        .trim();
    let mut parts = text.split("::").map(|p| strip_raw(p.trim()));
    let first = parts.next()?;
    if let Some(last) = parts.last() {
        Some((Some(first), last))
    } else {
        Some((None, first))
    }
}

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

/// Collect `use <crate>::...::<name>;` imports, `#[macro_use]`, and glob imports
/// (`use <path>::*;`) with whether each glob sits inside an inline `mod { ... }`.
struct RustFileImports {
    /// Local bound name -> `(crate_or_root_seg, original_item_name)`.
    imported_items: HashMap<String, (String, String)>,
    has_macro_use: bool,
    /// `(glob_source_prefix, inside_inline_mod)`
    globs: Vec<(String, bool)>,
    has_test_shadow: bool,
}

/// R30 (H6): recursively walk a tree-sitter `use_declaration` argument AST
/// (supporting grouped `use {a::b};`, nested `use a::{b::{c as d}, *};`,
/// renamed `use pinned::load as json;`, and globs `use gpui::{prelude::*, *};`).
fn collect_use_tree_ast(
    node: Node<'_>,
    src: &str,
    prefix: &[String],
    in_inline_mod: bool,
    imported_items: &mut HashMap<String, (String, String)>,
    globs: &mut Vec<(String, bool)>,
) {
    let text_of = |n: Node<'_>| -> String {
        n.utf8_text(src.as_bytes())
            .ok()
            .unwrap_or("")
            .trim()
            .trim_start_matches("::")
            .to_string()
    };
    let push_segs = |base: &[String], raw: &str| -> Vec<String> {
        let mut out = base.to_vec();
        for seg in raw.trim().trim_start_matches("::").split("::") {
            let s = strip_raw(seg.trim());
            if !s.is_empty() {
                out.push(s.to_string());
            }
        }
        out
    };
    match node.kind() {
        "scoped_use_list" => {
            let new_prefix = if let Some(p) = node.child_by_field_name("path") {
                push_segs(prefix, &text_of(p))
            } else {
                prefix.to_vec()
            };
            if let Some(list) = node.child_by_field_name("list") {
                let mut c = list.walk();
                for ch in list.children(&mut c) {
                    if !matches!(ch.kind(), "{" | "}" | "," | "line_comment" | "block_comment") {
                        collect_use_tree_ast(
                            ch,
                            src,
                            &new_prefix,
                            in_inline_mod,
                            imported_items,
                            globs,
                        );
                    }
                }
            }
        }
        "use_list" => {
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                if !matches!(ch.kind(), "{" | "}" | "," | "line_comment" | "block_comment") {
                    collect_use_tree_ast(ch, src, prefix, in_inline_mod, imported_items, globs);
                }
            }
        }
        "use_wildcard" => {
            let mut segs = prefix.to_vec();
            let raw = text_of(node);
            let before_star = raw.trim_end_matches('*').trim_end_matches("::").trim();
            if !before_star.is_empty() {
                segs = push_segs(&segs, before_star);
            }
            if !segs.is_empty() {
                globs.push((segs.join("::"), in_inline_mod));
            }
        }
        "use_as_clause" => {
            let path_segs = node
                .child_by_field_name("path")
                .map(|p| push_segs(prefix, &text_of(p)))
                .unwrap_or_else(|| prefix.to_vec());
            let alias = node
                .child_by_field_name("alias")
                .map(|a| strip_raw(&text_of(a)).to_string())
                .unwrap_or_default();
            if !alias.is_empty() && alias != "_" && path_segs.len() >= 2 {
                let crate_seg = path_segs[0].clone();
                let orig = path_segs.last().cloned().unwrap_or_default();
                imported_items.insert(alias, (crate_seg, orig));
            }
        }
        "scoped_identifier" | "identifier" | "crate" | "super" | "self" => {
            let full = push_segs(prefix, &text_of(node));
            if full.len() >= 2 {
                let last = full.last().cloned().unwrap_or_default();
                if last == "self" {
                    if full.len() >= 3 {
                        let local = full[full.len() - 2].clone();
                        imported_items.insert(local.clone(), (full[0].clone(), local));
                    }
                } else {
                    imported_items.insert(last.clone(), (full[0].clone(), last));
                }
            }
        }
        _ => {
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                collect_use_tree_ast(ch, src, prefix, in_inline_mod, imported_items, globs);
            }
        }
    }
}

fn collect_rust_file_imports(root: Node<'_>, src: &str) -> RustFileImports {
    let mut imported_items = HashMap::new();
    let mut has_macro_use = false;
    let mut globs = Vec::new();
    let has_test_shadow = file_shadows_test_ident(root, src);
    let mut stack = vec![(root, false)];
    while let Some((node, in_inline_mod)) = stack.pop() {
        match node.kind() {
            "line_comment" | "block_comment" => {}
            "attribute_item" | "inner_attribute_item" => {
                if node
                    .utf8_text(src.as_bytes())
                    .is_ok_and(|t| t.contains("macro_use"))
                {
                    has_macro_use = true;
                }
            }
            "use_declaration" => {
                if let Some(arg) = node.child_by_field_name("argument") {
                    collect_use_tree_ast(
                        arg,
                        src,
                        &[],
                        in_inline_mod,
                        &mut imported_items,
                        &mut globs,
                    );
                }
            }
            "mod_item" => {
                let child_in_inline = in_inline_mod || node.child_by_field_name("body").is_some();
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    stack.push((ch, child_in_inline));
                }
            }
            _ => {
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    stack.push((ch, in_inline_mod));
                }
            }
        }
    }
    RustFileImports {
        imported_items,
        has_macro_use,
        globs,
        has_test_shadow,
    }
}

/// R3: scan a macro invocation's argument token tree with the ordinary Rust rule set.
fn scan_macro_token_tree_rules(
    inv: Node<'_>,
    src: &str,
    added: &BTreeSet<u64>,
    test_kind: &Option<RustTestAttrKind>,
    opts: Options,
) -> Vec<(u64, &'static str, &'static str, Option<RustTestAttrKind>)> {
    let mut out = Vec::new();
    let mut c = inv.walk();
    let Some(tt) = inv.children(&mut c).find(|n| n.kind() == "token_tree") else {
        return out;
    };
    let rs = opts.ruleset;
    let min = opts.min_severity;
    let mut push = |line: u64, id: &'static str| {
        if let Some(meta) = find_rule(rs, min, id) {
            out.push((line, meta.id, meta.message, test_kind.clone()));
        }
    };
    // Collect leaf tokens in source order (skipping comments and string interiors).
    let mut tokens: Vec<Node<'_>> = Vec::new();
    let mut stack = vec![tt];
    while let Some(cur) = stack.pop() {
        let k = cur.kind();
        if matches!(
            k,
            "line_comment" | "block_comment" | "string_literal" | "raw_string_literal"
        ) {
            continue;
        }
        if cur.child_count() == 0 {
            tokens.push(cur);
        } else {
            let mut cc = cur.walk();
            let chs: Vec<Node<'_>> = cur.children(&mut cc).collect();
            for ch in chs.into_iter().rev() {
                stack.push(ch);
            }
        }
    }
    for i in 0..tokens.len() {
        let tok = tokens[i];
        let Some(ln) = first_added_in(tok, added) else {
            continue;
        };
        let k = tok.kind();
        let text = strip_raw(tok.utf8_text(src.as_bytes()).ok().unwrap_or(""));
        if k == "unsafe" && tokens.get(i + 1).is_some_and(|n| n.kind() == "{") {
            push(ln, "rust.unsafe_block");
            push(ln, "rust.unsafe_panic.unsafe_block");
        } else if k == "identifier"
            && matches!(text, "unwrap" | "expect")
            && i > 0
            && tokens[i - 1].kind() == "."
            && tokens.get(i + 1).is_some_and(|n| n.kind() == "(")
        {
            if text == "unwrap" {
                push(ln, "rust.unwrap");
                push(ln, "rust.unsafe_panic.unwrap");
            } else {
                push(ln, "rust.expect");
            }
        } else if k == "as" {
            if let Some(next) = tokens.get(i + 1) {
                let nt = strip_raw(next.utf8_text(src.as_bytes()).ok().unwrap_or(""));
                if matches!(nt, "u8" | "u16" | "u32" | "i8" | "i16" | "i32") {
                    push(ln, "rust.narrowing_cast");
                } else if nt == "usize" {
                    push(ln, "rust.bounds_and_panic.as_usize");
                } else if nt == "u64" {
                    push(ln, "rust.silent_swallow.as_u64");
                } else if nt == "f64" {
                    push(ln, "rust.schema_sql_mismatch.as_f64");
                }
            }
        } else if k == "identifier"
            && text == "Command"
            && tokens.get(i + 1).is_some_and(|n| n.kind() == "::")
            && tokens
                .get(i + 2)
                .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                .map(strip_raw)
                == Some("new")
        {
            push(ln, "rust.security_auth.command");
        } else if k == "identifier"
            && text == "read_to_string"
            && tokens.get(i + 1).is_some_and(|n| n.kind() == "(")
        {
            push(ln, "rust.security_auth.read_to_string");
        }
    }
    out
}

struct MacroCallSite {
    crate_qual: Option<String>,
    name: String,
    args: MacroArgScan,
    arg_findings: Vec<(u64, &'static str, &'static str, Option<RustTestAttrKind>)>,
}

struct RustAnalysis {
    findings: Vec<(u64, &'static str, &'static str, Option<RustTestAttrKind>)>,
    /// `(exemptible_literal_if_top_level, raw_literal_if_any, is_changed_line)`
    includes: Vec<(Option<String>, Option<String>, bool)>,
    macro_calls: Vec<MacroCallSite>,
    has_macro_def_on_added: bool,
    has_cstring_on_added: bool,
    has_file_cfg_inner_attr: bool,
    parse_error: bool,
    test_ranges: Vec<(usize, usize, RustTestAttrKind)>,
    imports: RustFileImports,
}

fn analyze_rust(tree: &Tree, src: &str, added: &BTreeSet<u64>, opts: Options) -> RustAnalysis {
    let root = tree.root_node();
    let mut parse_error = has_parse_error_on_added(root, added);
    let test_ranges = rust_test_byte_ranges_detailed(root, src);
    let imports = collect_rust_file_imports(root, src);

    let mut findings = Vec::new();
    let mut includes = Vec::new();
    let mut macro_calls = Vec::new();
    let mut has_macro_def_on_added = false;
    let mut has_cstring_on_added = false;
    let mut has_file_cfg_inner_attr = false;

    let rs = opts.ruleset;
    let min = opts.min_severity;

    let mut push_rule = |line: u64, id: &'static str, test_kind: &Option<RustTestAttrKind>| {
        if let Some(meta) = find_rule(rs, min, id) {
            findings.push((line, meta.id, meta.message, test_kind.clone()));
        }
    };

    // Collect all `#[path]` and `include*!` routes across the ENTIRE post-image
    // of the touched Rust file, recording whether each route line is changed (R4).
    {
        let mut rstack = vec![root];
        while let Some(node) = rstack.pop() {
            match node.kind() {
                "line_comment" | "block_comment" => continue,
                "shebang" => {
                    parse_error = true;
                    continue;
                }
                "attribute_item" | "inner_attribute_item" => {
                    let at_top = node.parent().is_some_and(|p| p.kind() == "source_file");
                    if at_top && node.kind() == "inner_attribute_item" {
                        let mut ac = node.walk();
                        let attr = node.children(&mut ac).find(|n| n.kind() == "attribute");
                        if let Some(attr) = attr {
                            let mut cc = attr.walk();
                            let first = attr
                                .children(&mut cc)
                                .find(|n| !matches!(n.kind(), "line_comment" | "block_comment"));
                            if let Some(first) = first {
                                let name = first.utf8_text(src.as_bytes()).ok().unwrap_or("");
                                let last =
                                    strip_raw(name.rsplit("::").next().unwrap_or(name).trim());
                                if matches!(last, "cfg" | "cfg_attr") {
                                    has_file_cfg_inner_attr = true;
                                }
                            }
                        }
                    }
                    if let Some((top_lit, raw_lit)) = rust_attr_path_route(node, src, at_top) {
                        let changed = first_added_in(node, added).is_some();
                        includes.push((top_lit, raw_lit, changed));
                    }
                    continue;
                }
                "macro_invocation" => {
                    let path_info = node
                        .child_by_field_name("macro")
                        .and_then(|m| rust_macro_path(m, src));
                    if path_info.is_some_and(|(_, n)| {
                        matches!(n, "include" | "include_str" | "include_bytes")
                    }) {
                        let target = extract_include_macro_target(node, src);
                        let changed = first_added_in(node, added).is_some();
                        includes.push((target.clone(), target, changed));
                        continue;
                    }
                }
                _ => {}
            }
            let mut rc = node.walk();
            for ch in node.children(&mut rc) {
                rstack.push(ch);
            }
        }
    }

    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if matches!(kind, "line_comment" | "block_comment") {
            continue;
        }
        let Some(hit_line) = first_added_in(node, added) else {
            continue;
        };
        let test_kind = byte_test_kind(node.start_byte(), &test_ranges).cloned();
        let in_test = &test_kind;

        match kind {
            "macro_definition" => {
                has_macro_def_on_added = true;
                if macro_body_has_route(node, src) {
                    includes.push((None, None, true));
                }
                continue;
            }
            "macro_invocation" => {
                let path_info = node
                    .child_by_field_name("macro")
                    .and_then(|m| rust_macro_path(m, src));
                let is_include = path_info
                    .is_some_and(|(_, n)| matches!(n, "include" | "include_str" | "include_bytes"));
                if is_include {
                    // Already collected by the full post-image route pass above.
                } else if let Some((qual, name)) = path_info {
                    let args = scan_macro_args(node, src);
                    if args.has_route_token {
                        includes.push((None, None, true));
                    }
                    let arg_findings = scan_macro_token_tree_rules(node, src, added, in_test, opts);
                    macro_calls.push(MacroCallSite {
                        crate_qual: qual.map(str::to_string),
                        name: name.to_string(),
                        args,
                        arg_findings,
                    });
                } else {
                    has_macro_def_on_added = true;
                }
                continue;
            }
            "use_declaration" => {
                if use_decl_names_include(node, src) {
                    includes.push((None, None, true));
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
                    if text.starts_with("c\"")
                        || text.starts_with("cr\"")
                        || text.starts_with("cr#")
                    {
                        has_cstring_on_added = true;
                    }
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
        macro_calls,
        has_macro_def_on_added,
        has_cstring_on_added,
        has_file_cfg_inner_attr,
        parse_error,
        test_ranges,
        imports,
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
    imports_tests: bool,
}

fn analyze_python(tree: &Tree, src: &str, added: &BTreeSet<u64>, opts: Options) -> PythonAnalysis {
    let root = tree.root_node();
    let mut parse_error = has_parse_error_on_added(root, added);
    let bad_encoding = split_first_two_py_lines(src)
        .into_iter()
        .enumerate()
        .any(|(i, line)| !python_cookie_is_safe(line, i == 0));

    let mut findings = Vec::new();
    let mut non_ascii_code = false;
    let mut imports_tests = false;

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
            "import_from_statement" => {
                if let Some(m) = node.child_by_field_name("module_name") {
                    if let Ok(t) = m.utf8_text(src.as_bytes()) {
                        let t = t.trim();
                        if t == "tests" || t.starts_with("tests.") {
                            imports_tests = true;
                        }
                    }
                }
            }
            "import_statement" => {
                let mut ic = node.walk();
                for ch in node.named_children(&mut ic) {
                    if let Ok(t) = ch.utf8_text(src.as_bytes()) {
                        let first = t.split_whitespace().next().unwrap_or("");
                        if first == "tests" || first.starts_with("tests.") {
                            imports_tests = true;
                        }
                    }
                }
            }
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
                                (_, "execute")
                                    if args
                                        .first()
                                        .is_some_and(|a| py_is_formatted_sql_arg(*a, src)) =>
                                {
                                    push_rule(hit_line, "python.schema_sql_mismatch.formatted_sql");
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
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    if ch.kind() == "string_start" {
                        if let Ok(st) = ch.utf8_text(src.as_bytes()) {
                            let prefix = st.trim_end_matches(['"', '\'']);
                            if prefix.contains('t') || prefix.contains('T') {
                                parse_error = true;
                            }
                        }
                    } else if ch.kind() == "interpolation" {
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
        imports_tests,
    }
}

// ---------------------------------------------------------------------------
// S4 (Rust edition), S7 (workspace-first + Cargo.lock macros), S9 (parent-tree routes).

struct ContextCache<'a> {
    env: Env<'a>,
    memo: HashMap<String, Option<String>>,
    bytes_memo: HashMap<String, Option<Vec<u8>>>,
    tree_files: Option<Vec<String>>,
    bytes: usize,
    budget_exceeded: bool,
    deadline_hit: bool,
}

impl<'a> ContextCache<'a> {
    fn new(env: Env<'a>) -> Self {
        Self {
            env,
            memo: HashMap::new(),
            bytes_memo: HashMap::new(),
            tree_files: None,
            bytes: 0,
            budget_exceeded: false,
            deadline_hit: false,
        }
    }

    fn has_root(&self) -> bool {
        self.env.context.is_some() || self.env.context_bytes.is_some()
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
        if let Some(hit) = self.memo.get(path) {
            return hit.clone();
        }
        if self.expired() || self.budget_exceeded {
            return None;
        }
        let text = if let Some(read) = self.env.context {
            read(path)
        } else {
            let read_b = self.env.context_bytes?;
            read_b(path).and_then(|b| String::from_utf8(b).ok())
        };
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

    fn get_bytes(&mut self, path: &str) -> Option<Vec<u8>> {
        if !is_safe_rel(path) {
            return None;
        }
        if let Some(hit) = self.bytes_memo.get(path) {
            return hit.clone();
        }
        if let Some(Some(s)) = self.memo.get(path) {
            return Some(s.as_bytes().to_vec());
        }
        if self.expired() || self.budget_exceeded {
            return None;
        }
        let data = if let Some(read_b) = self.env.context_bytes {
            read_b(path)
        } else {
            let read = self.env.context?;
            read(path).map(String::into_bytes)
        };
        if let Some(d) = &data {
            self.bytes = self.bytes.saturating_add(d.len());
            if self.bytes > MAX_CONTEXT_TOTAL_BYTES {
                self.budget_exceeded = true;
                return None;
            }
        }
        self.bytes_memo.insert(path.to_string(), data.clone());
        data
    }

    fn list_files(&mut self) -> Option<Vec<String>> {
        if let Some(list) = &self.tree_files {
            return Some(list.clone());
        }
        let f = self.env.list_files?;
        let list = f();
        self.tree_files = Some(list.clone());
        Some(list)
    }
}

/// Extract a quoted TOML string value on a `key = "value"` line.
fn toml_string_val(line: &str) -> Option<&str> {
    let (_, rhs) = line.split_once('=')?;
    let rhs = rhs.split('#').next().unwrap_or(rhs).trim();
    rhs.strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .or_else(|| rhs.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')))
}

/// S4: verify that the governing `Cargo.toml` sets `edition >= 2021` for every
/// target (`[package]`, `[lib]`, `[[bin]]`, `[[test]]`, `[[bench]]`, `[[example]]`)
/// that can compile `file_path`.
fn rust_edition_at_least_2021(file_path: &str, ctx: &mut ContextCache<'_>) -> bool {
    if !ctx.has_root() {
        return false;
    }
    // Find nearest governing Cargo.toml.
    let mut dir = parent_dir_of(file_path).to_string();
    let (crate_dir, manifest_text) = loop {
        let candidate = if dir.is_empty() {
            "Cargo.toml".to_string()
        } else {
            format!("{dir}/Cargo.toml")
        };
        if let Some(txt) = ctx.get(&candidate) {
            break (dir, txt);
        }
        if dir.is_empty() {
            return false;
        }
        dir = parent_dir_of(&dir).to_string();
    };
    let rel_in_crate = if crate_dir.is_empty() {
        file_path
    } else {
        file_path
            .strip_prefix(&format!("{crate_dir}/"))
            .unwrap_or(file_path)
    };

    let parse_ed = |s: &str| -> Option<u32> { s.parse::<u32>().ok() };
    let mut ws_edition: Option<u32> = None;
    if let Some(root_toml) = ctx.get("Cargo.toml") {
        let mut sec = "";
        for line in root_toml.lines() {
            let t = line.trim();
            if t.starts_with('[') {
                sec = t;
            } else if sec == "[workspace.package]" && t.starts_with("edition") {
                ws_edition = toml_string_val(t).and_then(parse_ed);
            }
        }
    }

    let mut pkg_edition: Option<u32> = None;
    let mut pkg_uses_ws = false;
    let mut targets: Vec<(String, Option<String>, Option<u32>)> = Vec::new();
    let mut cur_sec = String::new();
    let mut cur_target: Option<(String, Option<String>, Option<u32>)> = None;

    for line in manifest_text.lines() {
        let t = line.split('#').next().unwrap_or("").trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('[') {
            if let Some(tg) = cur_target.take() {
                targets.push(tg);
            }
            cur_sec = t.to_string();
            if matches!(
                cur_sec.as_str(),
                "[lib]" | "[[bin]]" | "[[test]]" | "[[bench]]" | "[[example]]"
            ) {
                cur_target = Some((cur_sec.clone(), None, None));
            }
            continue;
        }
        if cur_sec == "[package]" {
            if (t.starts_with("edition.workspace")
                || (t.starts_with("edition") && t.contains("workspace")))
                && t.contains("true")
            {
                pkg_uses_ws = true;
            } else if t.starts_with("edition") {
                if let Some(ed) = toml_string_val(t).and_then(parse_ed) {
                    pkg_edition = Some(ed);
                }
            }
        } else if let Some((_, ref mut tpath, ref mut ted)) = cur_target {
            if t.starts_with("path") {
                *tpath = toml_string_val(t).map(str::to_string);
            } else if t.starts_with("edition") {
                *ted = toml_string_val(t).and_then(parse_ed);
            }
        }
    }
    if let Some(tg) = cur_target.take() {
        targets.push(tg);
    }

    let base_ed = if pkg_uses_ws {
        ws_edition.unwrap_or(2015)
    } else {
        pkg_edition.unwrap_or(2015)
    };
    let mut min_ed = base_ed;
    for (kind, tpath, ted) in &targets {
        let applies = match tpath.as_deref() {
            Some(p) => p == rel_in_crate || rel_in_crate.starts_with("src/"),
            None => match kind.as_str() {
                "[lib]" | "[[bin]]" => rel_in_crate.starts_with("src/"),
                "[[test]]" => rel_in_crate.starts_with("tests/"),
                "[[bench]]" => rel_in_crate.starts_with("benches/"),
                "[[example]]" => rel_in_crate.starts_with("examples/"),
                _ => false,
            },
        };
        if applies {
            let eff = ted.unwrap_or(base_ed);
            min_ed = min_ed.min(eff);
        }
    }
    min_ed >= 2021
}

/// S7 workspace & Cargo.lock metadata, computed lazily when a Rust macro call
/// needs resolution.
struct S7Workspace {
    /// Workspace macro definitions by name -> `emits_route`.
    workspace_macros: HashMap<String, bool>,
    /// True if any `.cargo/config*` replaces a source (vendored / directory).
    has_source_replacement: bool,
    /// R31 (H7): true if any `.cargo/config*` sets `rustflags` or `rustdocflags`.
    has_rustflags: bool,
    /// True if build-graph expansion failed (invalid TOML, unexpandable members glob, missing manifest/mod, or unreadable `.rs`).
    build_graph_incomplete: bool,
    /// R21/R25/R29: true if a real build-graph `.rs` file or manifest was unreadable/unparseable or a `mod`/`#[path]` target was missing.
    build_graph_unreadable_file: bool,
    /// True when the parent tree has any `Cargo.toml` (R21 build-graph scoping applies).
    has_cargo_toml: bool,
    /// Crates declared as path deps, `[patch]`/`[replace]` targets, or workspace members.
    workspace_crates: BTreeSet<String>,
    /// Normalized workspace crate name -> crate directory ("" for root crate).
    workspace_crate_dirs: HashMap<String, String>,
    /// Enum names declared in build-graph `.rs` files (for R2 enum-variant glob resolution).
    workspace_enums: BTreeSet<String>,
    /// Module names declared in build-graph `.rs` files (so enum glob never mistakes a module).
    workspace_mod_names: BTreeSet<String>,
    /// Crates pinned in governing `Cargo.lock` -> list of 64-hex checksums (or empty for git+40-hex).
    pinned_lock_crates: HashMap<String, Vec<String>>,
    /// All existing file paths and directory prefixes under the parent tree (for S7 path-arg route check).
    existing_paths: BTreeSet<String>,
    /// All `.rs` files inside the governing build graph (R1/R21/R26).
    build_graph_rs: BTreeSet<String>,
    /// R24/R26: explicit Cargo target root `.rs` files (mod-rs base dir = file's own dir).
    target_root_rs: BTreeSet<String>,
    /// R32 (H8): `.rs` files reached from any non-test target root via non-`#[cfg(test)]` `mod`/`#[path]`/`include!`.
    non_test_reached_rs: BTreeSet<String>,
    /// R29 (H11): package directories whose build script is not proven to read no files.
    build_script_reads_files: BTreeSet<String>,
    /// R31 (H7): package directories whose build script emits `rustc-cfg` (or is unreadable).
    build_script_emits_cfg: BTreeSet<String>,
    /// R30/R33 (H6/H9): crate directories whose crate root has `#[macro_use] extern crate ...;`.
    crate_root_macro_use_extern: BTreeSet<String>,
}

fn norm_crate(name: &str) -> String {
    name.trim().replace('-', "_")
}

fn parse_cargo_lock_pinned(lock_text: &str) -> HashMap<String, Vec<String>> {
    let mut pinned: HashMap<String, Vec<String>> = HashMap::new();
    let mut name: Option<String> = None;
    let mut source: Option<String> = None;
    let mut checksum: Option<String> = None;

    let flush = |name: &mut Option<String>,
                 source: &mut Option<String>,
                 checksum: &mut Option<String>,
                 pinned: &mut HashMap<String, Vec<String>>| {
        if let (Some(n), Some(src)) = (name.take(), source.take()) {
            let csum = checksum.take();
            let reg_ok = src.starts_with("registry+")
                && csum
                    .as_deref()
                    .is_some_and(|c| c.len() == 64 && c.bytes().all(|b| b.is_ascii_hexdigit()));
            let git_ok = src.starts_with("git+")
                && src.rsplit_once('#').is_some_and(|(_, rev)| {
                    rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit())
                });
            if reg_ok {
                pinned
                    .entry(norm_crate(&n))
                    .or_default()
                    .push(csum.unwrap_or_default().to_ascii_lowercase());
            } else if git_ok {
                pinned.entry(norm_crate(&n)).or_default();
            }
        } else {
            *name = None;
            *source = None;
            *checksum = None;
        }
    };

    for line in lock_text.lines() {
        let t = line.trim();
        if t == "[[package]]" {
            flush(&mut name, &mut source, &mut checksum, &mut pinned);
        } else if t.starts_with("name") {
            name = toml_string_val(t).map(str::to_string);
        } else if t.starts_with("source") {
            source = toml_string_val(t).map(str::to_string);
        } else if t.starts_with("checksum") {
            checksum = toml_string_val(t).map(str::to_string);
        }
    }
    flush(&mut name, &mut source, &mut checksum, &mut pinned);
    pinned
}

/// R25 (H2): parsed `Cargo.toml` using the real `toml` crate (no hand line-matching).
#[derive(Default)]
struct ParsedCargoManifest {
    has_package: bool,
    package_name: Option<String>,
    package_workspace: Option<String>,
    package_autotests: bool,
    package_autobins: bool,
    package_autoexamples: bool,
    package_autobenches: bool,
    /// `Some(Some(rel))` = explicit build script path, `Some(None)` = `build = false`, `None` = auto (`build.rs`).
    package_build: Option<Option<String>>,
    has_build_dependencies: bool,
    has_workspace: bool,
    workspace_members: Option<Vec<String>>,
    workspace_exclude: Vec<String>,
    /// `(kind, resolved_path)` where kind is `"lib" | "bin" | "test" | "bench" | "example" | "build"`.
    targets: Vec<(String, String)>,
    /// `(dep_name_norm, resolved_dir)` for path deps, `[patch]`, and `[replace]`.
    path_deps: Vec<(String, Option<String>)>,
    /// `(alias_norm, real_pkg_norm)` for renamed deps (`package = "..."`).
    dep_renames: Vec<(String, String)>,
}

fn collect_deps_from_table(
    tbl: &toml::map::Map<String, toml::Value>,
    base_dir: &str,
    path_deps: &mut Vec<(String, Option<String>)>,
    dep_renames: &mut Vec<(String, String)>,
    unmodeled: &mut bool,
) {
    for (k, v) in tbl {
        let alias = norm_crate(k);
        match v {
            toml::Value::String(_) => {}
            toml::Value::Table(dt) => {
                if let Some(p) = dt.get("path") {
                    match p.as_str() {
                        Some(s) => path_deps.push((alias.clone(), normalize_rel_join(base_dir, s))),
                        None => *unmodeled = true,
                    }
                }
                if let Some(pkg) = dt.get("package") {
                    match pkg.as_str() {
                        Some(real) => dep_renames.push((alias, norm_crate(real))),
                        None => *unmodeled = true,
                    }
                }
            }
            _ => *unmodeled = true,
        }
    }
}

fn parse_cargo_manifest(toml_text: &str, base_dir: &str) -> Result<ParsedCargoManifest, ()> {
    let root: toml::Value = toml::from_str(toml_text).map_err(|_| ())?;
    let tbl = root.as_table().ok_or(())?;
    let mut m = ParsedCargoManifest {
        package_autotests: true,
        package_autobins: true,
        package_autoexamples: true,
        package_autobenches: true,
        ..ParsedCargoManifest::default()
    };
    let mut unmodeled = false;

    if let Some(pkg) = tbl.get("package") {
        let pt = pkg.as_table().ok_or(())?;
        m.has_package = true;
        if let Some(n) = pt.get("name").and_then(toml::Value::as_str) {
            m.package_name = Some(norm_crate(n));
        }
        if let Some(w) = pt.get("workspace").and_then(toml::Value::as_str) {
            m.package_workspace = normalize_rel_join(base_dir, w);
        }
        if let Some(b) = pt.get("autotests").and_then(toml::Value::as_bool) {
            m.package_autotests = b;
        }
        if let Some(b) = pt.get("autobins").and_then(toml::Value::as_bool) {
            m.package_autobins = b;
        }
        if let Some(b) = pt.get("autoexamples").and_then(toml::Value::as_bool) {
            m.package_autoexamples = b;
        }
        if let Some(b) = pt.get("autobenches").and_then(toml::Value::as_bool) {
            m.package_autobenches = b;
        }
        if let Some(bv) = pt.get("build") {
            match bv {
                toml::Value::Boolean(false) => m.package_build = Some(None),
                toml::Value::Boolean(true) => m.package_build = None,
                toml::Value::String(s) => {
                    let resolved = normalize_rel_join(base_dir, s).ok_or(())?;
                    m.targets.push(("build".to_string(), resolved.clone()));
                    m.package_build = Some(Some(resolved));
                }
                _ => return Err(()),
            }
        }
    }

    if let Some(ws) = tbl.get("workspace") {
        let wt = ws.as_table().ok_or(())?;
        m.has_workspace = true;
        if let Some(mv) = wt.get("members") {
            let arr = mv.as_array().ok_or(())?;
            let mut members = Vec::with_capacity(arr.len());
            for item in arr {
                members.push(item.as_str().ok_or(())?.to_string());
            }
            m.workspace_members = Some(members);
        }
        if let Some(ev) = wt.get("exclude") {
            let arr = ev.as_array().ok_or(())?;
            for item in arr {
                m.workspace_exclude
                    .push(item.as_str().ok_or(())?.trim_matches('/').to_string());
            }
        }
        if let Some(wd) = wt.get("dependencies").and_then(toml::Value::as_table) {
            collect_deps_from_table(
                wd,
                base_dir,
                &mut m.path_deps,
                &mut m.dep_renames,
                &mut unmodeled,
            );
        }
    }

    // Explicit `[lib]` target (covers `[ lib ]`, `lib.path = "..."`, `"path" = "..."`).
    if let Some(lib_v) = tbl.get("lib") {
        let lt = lib_v.as_table().ok_or(())?;
        if let Some(pv) = lt.get("path") {
            let s = pv.as_str().ok_or(())?;
            let resolved = normalize_rel_join(base_dir, s).ok_or(())?;
            m.targets.push(("lib".to_string(), resolved));
        }
    }
    // Explicit `[[bin]]`, `[[test]]`, `[[bench]]`, `[[example]]` (covers `[[ bin ]]` and `bin = [{...}]`).
    for kind in ["bin", "test", "bench", "example"] {
        if let Some(arr_v) = tbl.get(kind) {
            let arr = arr_v.as_array().ok_or(())?;
            for item in arr {
                let it = item.as_table().ok_or(())?;
                if let Some(pv) = it.get("path") {
                    let s = pv.as_str().ok_or(())?;
                    let resolved = normalize_rel_join(base_dir, s).ok_or(())?;
                    m.targets.push((kind.to_string(), resolved));
                }
            }
        }
    }

    // Dependencies, dev-dependencies, build-dependencies.
    for dep_sec in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(dv) = tbl.get(dep_sec) {
            let dt = dv.as_table().ok_or(())?;
            if dep_sec == "build-dependencies" && !dt.is_empty() {
                m.has_build_dependencies = true;
            }
            collect_deps_from_table(
                dt,
                base_dir,
                &mut m.path_deps,
                &mut m.dep_renames,
                &mut unmodeled,
            );
        }
    }
    // Target-specific dependencies (`[target.<cfg>.dependencies]` etc.).
    if let Some(targets_v) = tbl.get("target") {
        let tt = targets_v.as_table().ok_or(())?;
        for (_, cfg_v) in tt {
            if let Some(ct) = cfg_v.as_table() {
                for dep_sec in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(dv) = ct.get(dep_sec) {
                        let dt = dv.as_table().ok_or(())?;
                        if dep_sec == "build-dependencies" && !dt.is_empty() {
                            m.has_build_dependencies = true;
                        }
                        collect_deps_from_table(
                            dt,
                            base_dir,
                            &mut m.path_deps,
                            &mut m.dep_renames,
                            &mut unmodeled,
                        );
                    }
                }
            }
        }
    }
    // `[patch.<source>]` and `[replace]` tables.
    if let Some(patch_v) = tbl.get("patch") {
        let pt = patch_v.as_table().ok_or(())?;
        for (_, src_v) in pt {
            let st = src_v.as_table().ok_or(())?;
            collect_deps_from_table(
                st,
                base_dir,
                &mut m.path_deps,
                &mut m.dep_renames,
                &mut unmodeled,
            );
        }
    }
    if let Some(rep_v) = tbl.get("replace") {
        let rt = rep_v.as_table().ok_or(())?;
        collect_deps_from_table(
            rt,
            base_dir,
            &mut m.path_deps,
            &mut m.dep_renames,
            &mut unmodeled,
        );
    }

    if unmodeled {
        return Err(());
    }
    Ok(m)
}

/// R25 + R31: parse `.cargo/config` / `.cargo/config.toml` with real TOML.
/// Returns `(has_source_replacement, has_rustflags)`. Invalid TOML fails closed `(true, true)`.
fn inspect_cargo_config_toml(txt: &str) -> (bool, bool) {
    let Ok(val) = toml::from_str::<toml::Value>(txt) else {
        return (true, true);
    };
    let Some(tbl) = val.as_table() else {
        return (true, true);
    };
    let mut has_source_replacement = false;
    let mut has_rustflags = false;
    if tbl.get("paths").is_some() {
        has_source_replacement = true;
    }
    if let Some(src_tbl) = tbl.get("source").and_then(toml::Value::as_table) {
        for (_, entry) in src_tbl {
            if let Some(et) = entry.as_table() {
                if et.contains_key("replace-with") || et.contains_key("directory") {
                    has_source_replacement = true;
                }
            }
        }
    }
    if let Some(build_tbl) = tbl.get("build").and_then(toml::Value::as_table) {
        if build_tbl.contains_key("rustflags") || build_tbl.contains_key("rustdocflags") {
            has_rustflags = true;
        }
    }
    if let Some(target_tbl) = tbl.get("target").and_then(toml::Value::as_table) {
        for (_, tv) in target_tbl {
            if let Some(tt) = tv.as_table() {
                if tt.contains_key("rustflags") || tt.contains_key("rustdocflags") {
                    has_rustflags = true;
                }
            }
        }
    }
    if tbl.contains_key("rustflags") || tbl.contains_key("rustdocflags") {
        has_rustflags = true;
    }
    (has_source_replacement, has_rustflags)
}

/// R24: compute initial rustc module base directory for `rs_path`.
/// Mod-rs / crate-root files (`lib.rs`, `main.rs`, `mod.rs`, or explicit Cargo target roots)
/// use `parent_dir_of(rs_path)`; non-mod-rs submodules (`src/foo.rs`) use `<dir>/<stem>`.
fn rust_file_base_mod_dir(rs_path: &str, target_roots: &BTreeSet<String>) -> String {
    let dir = parent_dir_of(rs_path);
    let fname = rs_path.rsplit('/').next().unwrap_or(rs_path);
    if matches!(fname, "lib.rs" | "main.rs" | "mod.rs") || target_roots.contains(rs_path) {
        return dir.to_string();
    }
    let stem = fname.strip_suffix(".rs").unwrap_or(fname);
    if dir.is_empty() {
        stem.to_string()
    } else {
        format!("{dir}/{stem}")
    }
}

/// Extract `#[path = "..."]` (or `#[cfg_attr(..., path = "...")]`) attached to `item_node`
/// by inspecting its immediately preceding sibling `attribute_item` nodes.
fn item_path_attr(item_node: Node<'_>, src: &str) -> Option<Option<String>> {
    let mut prev = item_node.prev_sibling();
    while let Some(sib) = prev {
        match sib.kind() {
            "attribute_item" => {
                if let Some((_, maybe_lit)) = rust_attr_path_route(sib, src, false) {
                    return Some(maybe_lit);
                }
                prev = sib.prev_sibling();
            }
            "line_comment" | "block_comment" => prev = sib.prev_sibling(),
            _ => break,
        }
    }
    None
}

/// Return true if `item_node` has a literal `#[cfg(test)]` sibling attribute (for R32).
fn item_has_literal_cfg_test(item_node: Node<'_>, src: &str) -> bool {
    let mut prev = item_node.prev_sibling();
    while let Some(sib) = prev {
        match sib.kind() {
            "attribute_item" => {
                if classify_rust_test_attr(sib, src) == Some(RustTestAttrKind::LiteralCfgTest) {
                    return true;
                }
                prev = sib.prev_sibling();
            }
            "line_comment" | "block_comment" => prev = sib.prev_sibling(),
            _ => break,
        }
    }
    false
}

/// Return true if `item_node` has a `#[macro_use]` sibling attribute.
fn item_has_macro_use(item_node: Node<'_>, src: &str) -> bool {
    let mut prev = item_node.prev_sibling();
    while let Some(sib) = prev {
        match sib.kind() {
            "attribute_item" => {
                if sib
                    .utf8_text(src.as_bytes())
                    .is_ok_and(|t| t.contains("macro_use"))
                {
                    return true;
                }
                prev = sib.prev_sibling();
            }
            "line_comment" | "block_comment" => prev = sib.prev_sibling(),
            _ => break,
        }
    }
    false
}

/// R29 + R31: walk a build script's whole module tree (following `mod` and `#[path]` per R24).
/// Returns `(proven_no_file_reads, emits_rustc_cfg)`.
fn inspect_build_script_tree(
    build_rs: &str,
    has_build_deps: bool,
    ctx: &mut ContextCache<'_>,
    post_images_by_path: &HashMap<String, String>,
    existing_paths: &BTreeSet<String>,
    expired: Option<&dyn Fn() -> bool>,
) -> (bool, bool) {
    let mut proven_no_reads = !has_build_deps;
    let mut emits_cfg = false;
    let mut queue = vec![build_rs.to_string()];
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut roots = BTreeSet::new();
    roots.insert(build_rs.to_string());

    while let Some(path) = queue.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let src = post_images_by_path
            .get(&path)
            .cloned()
            .or_else(|| ctx.get(&path));
        let Some(src) = src else {
            return (false, true);
        };
        if src.contains("rustc-cfg") {
            emits_cfg = true;
        }
        let Ok(tree) = parse_tree(Language::Rust, &src, expired) else {
            return (false, true);
        };
        if tree.root_node().has_error() {
            return (false, true);
        }
        let base_mod_dir = rust_file_base_mod_dir(&path, &roots);
        let mut stack: Vec<(Node<'_>, String)> = vec![(tree.root_node(), base_mod_dir)];
        while let Some((node, cur_dir)) = stack.pop() {
            match node.kind() {
                "line_comment" | "block_comment" => continue,
                "identifier" => {
                    if let Ok(t) = node.utf8_text(src.as_bytes()) {
                        let id = strip_raw(t);
                        if matches!(
                            id,
                            "fs" | "io" | "File" | "OpenOptions" | "Command"
                        ) {
                            proven_no_reads = false;
                        }
                    }
                }
                "macro_invocation" => {
                    let path_info = node
                        .child_by_field_name("macro")
                        .and_then(|m| rust_macro_path(m, &src));
                    if let Some((_, mname)) = path_info {
                        if matches!(
                            mname,
                            "include" | "include_str" | "include_bytes" | "env" | "option_env"
                        ) {
                            proven_no_reads = false;
                        }
                    }
                }
                "mod_item" => {
                    let mname = node
                        .child_by_field_name("name")
                        .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                        .map(strip_raw);
                    let path_attr = item_path_attr(node, &src);
                    if let Some(body) = node.child_by_field_name("body") {
                        let next_dir = match path_attr {
                            Some(Some(lit)) => {
                                match normalize_rel_join(&cur_dir, &lit) {
                                    Some(d) => d,
                                    None => {
                                        proven_no_reads = false;
                                        cur_dir.clone()
                                    }
                                }
                            }
                            Some(None) => {
                                proven_no_reads = false;
                                cur_dir.clone()
                            }
                            None => match mname {
                                Some(mn) if cur_dir.is_empty() => mn.to_string(),
                                Some(mn) => format!("{cur_dir}/{mn}"),
                                None => cur_dir.clone(),
                            },
                        };
                        let mut c = body.walk();
                        for ch in body.children(&mut c) {
                            stack.push((ch, next_dir.clone()));
                        }
                        continue;
                    } else {
                        // External `mod x;` in build script
                        let resolved = match path_attr {
                            Some(Some(lit)) => normalize_rel_join(&cur_dir, &lit),
                            Some(None) => None,
                            None => mname.and_then(|mn| {
                                let c1 = if cur_dir.is_empty() {
                                    format!("{mn}.rs")
                                } else {
                                    format!("{cur_dir}/{mn}.rs")
                                };
                                let c2 = if cur_dir.is_empty() {
                                    format!("{mn}/mod.rs")
                                } else {
                                    format!("{cur_dir}/{mn}/mod.rs")
                                };
                                if existing_paths.contains(&c1)
                                    || post_images_by_path.contains_key(&c1)
                                {
                                    Some(c1)
                                } else if existing_paths.contains(&c2)
                                    || post_images_by_path.contains_key(&c2)
                                {
                                    Some(c2)
                                } else {
                                    None
                                }
                            }),
                        };
                        if let Some(r) = resolved {
                            queue.push(r);
                        } else {
                            proven_no_reads = false;
                            emits_cfg = true;
                        }
                        continue;
                    }
                }
                _ => {}
            }
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                stack.push((ch, cur_dir.clone()));
            }
        }
    }
    (proven_no_reads, emits_cfg)
}

/// R1/R21/R25/R26: discover all governing workspace & package crate directories,
/// including packages of touched `.rs` files (even when outside the root `Cargo.toml`
/// or when no root `Cargo.toml` exists).
fn collect_build_graph_crates(
    ctx: &mut ContextCache<'_>,
    tree_files: &[String],
    diff_paths: &BTreeSet<String>,
) -> (
    BTreeSet<String>,
    HashMap<String, ParsedCargoManifest>,
    BTreeSet<String>,
    bool,
) {
    let mut crate_dirs: BTreeSet<String> = BTreeSet::new();
    let mut manifests: HashMap<String, ParsedCargoManifest> = HashMap::new();
    let mut lock_dirs: BTreeSet<String> = BTreeSet::new();
    let mut incomplete = false;

    let all_manifests: Vec<String> = tree_files
        .iter()
        .filter(|p| *p == "Cargo.toml" || p.ends_with("/Cargo.toml"))
        .cloned()
        .collect();

    if all_manifests.is_empty() {
        // Synthetic tree with no Cargo.toml anywhere: treat root "" as single synthetic crate.
        crate_dirs.insert(String::new());
        return (crate_dirs, manifests, lock_dirs, false);
    }

    let parse_dir = |dir: &str,
                     ctx: &mut ContextCache<'_>,
                     manifests: &mut HashMap<String, ParsedCargoManifest>,
                     incomplete: &mut bool|
     -> bool {
        if manifests.contains_key(dir) {
            return true;
        }
        let mf = if dir.is_empty() {
            "Cargo.toml".to_string()
        } else {
            format!("{dir}/Cargo.toml")
        };
        let Some(txt) = ctx.get(&mf) else {
            *incomplete = true;
            return false;
        };
        match parse_cargo_manifest(&txt, dir) {
            Ok(m) => {
                manifests.insert(dir.to_string(), m);
                true
            }
            Err(()) => {
                *incomplete = true;
                false
            }
        }
    };

    let expand_workspace = |ws_dir: &str,
                            manifests: &HashMap<String, ParsedCargoManifest>,
                            crate_dirs: &mut BTreeSet<String>,
                            lock_dirs: &mut BTreeSet<String>,
                            incomplete: &mut bool| {
        lock_dirs.insert(ws_dir.to_string());
        let Some(m) = manifests.get(ws_dir) else {
            return;
        };
        if m.has_package {
            crate_dirs.insert(ws_dir.to_string());
        }
        let excludes: BTreeSet<&str> = m.workspace_exclude.iter().map(String::as_str).collect();
        if let Some(members) = &m.workspace_members {
            for pat_raw in members {
                let pat = pat_raw.trim_matches('/');
                if pat.contains("**") || pat.contains('?') || pat.contains('[') {
                    *incomplete = true;
                    continue;
                }
                if pat == "." || pat.is_empty() {
                    crate_dirs.insert(ws_dir.to_string());
                } else if let Some(prefix_rel) = pat.strip_suffix("/*") {
                    let prefix = if ws_dir.is_empty() {
                        prefix_rel.to_string()
                    } else {
                        format!("{ws_dir}/{prefix_rel}")
                    };
                    let mut matched_any = false;
                    for mf in &all_manifests {
                        let dir = parent_dir_of(mf);
                        if let Some(rest) = dir.strip_prefix(&format!("{prefix}/")) {
                            let rel_in_ws = if ws_dir.is_empty() {
                                dir
                            } else {
                                dir.strip_prefix(&format!("{ws_dir}/")).unwrap_or(dir)
                            };
                            if !rest.contains('/') && !excludes.contains(rel_in_ws) {
                                crate_dirs.insert(dir.to_string());
                                matched_any = true;
                            }
                        }
                    }
                    if !matched_any {
                        *incomplete = true;
                    }
                } else if pat.contains('*') {
                    *incomplete = true;
                } else if !excludes.contains(pat) {
                    let full_dir = if ws_dir.is_empty() {
                        pat.to_string()
                    } else {
                        format!("{ws_dir}/{pat}")
                    };
                    let mf = format!("{full_dir}/Cargo.toml");
                    if tree_files.iter().any(|p| p == &mf) {
                        crate_dirs.insert(full_dir);
                    } else {
                        *incomplete = true;
                    }
                }
            }
        }
    };

    // 1. If root Cargo.toml exists, parse & expand it.
    if tree_files.iter().any(|p| p == "Cargo.toml") {
        if parse_dir("", ctx, &mut manifests, &mut incomplete) {
            expand_workspace("", &manifests, &mut crate_dirs, &mut lock_dirs, &mut incomplete);
        }
    } else {
        // R26 (H3a): no root Cargo.toml — seed every `[package]` / `[workspace]` manifest in the tree.
        for mf in &all_manifests {
            let dir = parent_dir_of(mf);
            if parse_dir(dir, ctx, &mut manifests, &mut incomplete) {
                expand_workspace(dir, &manifests, &mut crate_dirs, &mut lock_dirs, &mut incomplete);
            }
        }
    }

    // 2. R26 (H3a/H3b): for every touched `.rs` file, find its nearest ancestor `Cargo.toml`
    //    with `[package]` (even if nested outside the root workspace, like `tools/gen/`).
    for p in diff_paths {
        if !p.ends_with(".rs") {
            continue;
        }
        let mut dir = parent_dir_of(p);
        let mut found_pkg = false;
        loop {
            let mf = if dir.is_empty() {
                "Cargo.toml".to_string()
            } else {
                format!("{dir}/Cargo.toml")
            };
            if tree_files.iter().any(|tf| tf == &mf)
                && parse_dir(dir, ctx, &mut manifests, &mut incomplete)
                && manifests.get(dir).is_some_and(|m| m.has_package)
            {
                crate_dirs.insert(dir.to_string());
                lock_dirs.insert(dir.to_string());
                expand_workspace(dir, &manifests, &mut crate_dirs, &mut lock_dirs, &mut incomplete);
                found_pkg = true;
                break;
            }
            if dir.is_empty() {
                break;
            }
            dir = parent_dir_of(dir);
        }
        if !found_pkg {
            // Check if any manifest declares `p` as an explicit target path before marking incomplete.
            let is_explicit = manifests
                .values()
                .any(|m| m.targets.iter().any(|(_, tp)| tp == p));
            if !is_explicit {
                incomplete = true;
            }
        }
    }

    // 3. Recursively parse every crate manifest & follow local path deps, `[patch]`, `[replace]`.
    let mut queue: Vec<String> = crate_dirs.iter().cloned().collect();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    while let Some(cdir) = queue.pop() {
        if !visited.insert(cdir.clone()) {
            continue;
        }
        if !parse_dir(&cdir, ctx, &mut manifests, &mut incomplete) {
            continue;
        }
        let path_deps = manifests
            .get(&cdir)
            .map(|m| m.path_deps.clone())
            .unwrap_or_default();
        for (_, maybe_dir) in path_deps {
            if let Some(dep_dir) = maybe_dir {
                let dep_mf = if dep_dir.is_empty() {
                    "Cargo.toml".to_string()
                } else {
                    format!("{dep_dir}/Cargo.toml")
                };
                if tree_files.iter().any(|p| p == &dep_mf) && crate_dirs.insert(dep_dir.clone()) {
                    queue.push(dep_dir);
                }
            }
        }
    }

    (crate_dirs, manifests, lock_dirs, incomplete)
}

/// R21: Cargo auto-discovered target roots for a crate directory, returning
/// `Some(is_non_test)` (`true` for lib/bin/example/bench/build, `false` for `tests/`).
fn cargo_target_root_kind(
    path: &str,
    crate_dir: &str,
    manifest: Option<&ParsedCargoManifest>,
    all_crate_dirs: &BTreeSet<String>,
    has_cargo_toml: bool,
) -> Option<bool> {
    let rel = if crate_dir.is_empty() {
        if all_crate_dirs
            .iter()
            .any(|d| !d.is_empty() && path.starts_with(&format!("{d}/")))
        {
            return None;
        }
        path
    } else {
        path.strip_prefix(&format!("{crate_dir}/"))?
    };
    if !has_cargo_toml {
        let ok = rel == "build.rs"
            || rel.starts_with("src/")
            || rel.starts_with("tests/")
            || rel.starts_with("benches/")
            || rel.starts_with("examples/")
            || !rel.contains('/');
        return ok.then_some(!rel.starts_with("tests/"));
    }
    if matches!(rel, "src/lib.rs" | "src/main.rs") {
        return Some(true);
    }
    if rel == "build.rs" && !matches!(manifest.and_then(|m| m.package_build.as_ref()), Some(None)) {
        return Some(true);
    }
    let is_dir_target = |rest: &str| -> bool {
        !rest.contains('/')
            || rest
                .strip_suffix("/main.rs")
                .is_some_and(|dir| !dir.contains('/'))
    };
    if let Some(rest) = rel.strip_prefix("src/bin/") {
        if manifest.is_none_or(|m| m.package_autobins) && is_dir_target(rest) {
            return Some(true);
        }
    }
    if let Some(rest) = rel.strip_prefix("examples/") {
        if manifest.is_none_or(|m| m.package_autoexamples) && is_dir_target(rest) {
            return Some(true);
        }
    }
    if let Some(rest) = rel.strip_prefix("benches/") {
        if manifest.is_none_or(|m| m.package_autobenches) && is_dir_target(rest) {
            return Some(true);
        }
    }
    if let Some(rest) = rel.strip_prefix("tests/") {
        if manifest.is_none_or(|m| m.package_autotests) && is_dir_target(rest) {
            return Some(false);
        }
    }
    None
}

fn build_s7_workspace(
    ctx: &mut ContextCache<'_>,
    post_images_by_path: &HashMap<String, String>,
    diff_paths: &BTreeSet<String>,
    expired: Option<&dyn Fn() -> bool>,
) -> S7Workspace {
    let mut ws = S7Workspace {
        workspace_macros: HashMap::new(),
        has_source_replacement: false,
        has_rustflags: false,
        build_graph_incomplete: false,
        build_graph_unreadable_file: false,
        has_cargo_toml: false,
        workspace_crates: BTreeSet::new(),
        workspace_crate_dirs: HashMap::new(),
        workspace_enums: BTreeSet::new(),
        workspace_mod_names: BTreeSet::new(),
        pinned_lock_crates: HashMap::new(),
        existing_paths: BTreeSet::new(),
        build_graph_rs: BTreeSet::new(),
        target_root_rs: BTreeSet::new(),
        non_test_reached_rs: BTreeSet::new(),
        build_script_reads_files: BTreeSet::new(),
        build_script_emits_cfg: BTreeSet::new(),
        crate_root_macro_use_extern: BTreeSet::new(),
    };
    let Some(tree_files) = ctx.list_files() else {
        ws.build_graph_incomplete = true;
        return ws;
    };
    ws.has_cargo_toml = tree_files
        .iter()
        .any(|p| p == "Cargo.toml" || p.ends_with("/Cargo.toml"));

    // Populate existing_paths (files + all parent directory prefixes).
    for p in &tree_files {
        ws.existing_paths.insert(p.clone());
        let mut d = parent_dir_of(p);
        while !d.is_empty() {
            ws.existing_paths.insert(d.to_string());
            d = parent_dir_of(d);
        }
    }

    // R25 + R31: inspect `.cargo/config*` with real TOML parser.
    for p in &tree_files {
        let comps: Vec<&str> = p.split('/').collect();
        let is_cargo_cfg = comps.len() >= 2
            && comps[comps.len() - 2] == ".cargo"
            && comps[comps.len() - 1].starts_with("config");
        if is_cargo_cfg {
            if let Some(txt) = ctx.get(p) {
                let (src_rep, rflags) = inspect_cargo_config_toml(&txt);
                ws.has_source_replacement |= src_rep;
                ws.has_rustflags |= rflags;
            } else {
                ws.has_source_replacement = true;
                ws.has_rustflags = true;
            }
        }
    }

    // R1/R21/R25/R26: discover governing build-graph crates using real TOML.
    let (crate_dirs, manifests, lock_dirs, incomplete) =
        collect_build_graph_crates(ctx, &tree_files, diff_paths);
    ws.build_graph_incomplete = incomplete;
    if incomplete {
        ws.build_graph_unreadable_file = true;
    }

    // Collect workspace crate names, path deps, renamed deps, explicit targets, and build scripts.
    let mut explicit_targets: Vec<(String, String, bool)> = Vec::new(); // (crate_dir, path, is_non_test)
    let mut dep_renames: Vec<(String, String)> = Vec::new();
    if let Some(root_m) = manifests.get("") {
        dep_renames.extend(root_m.dep_renames.iter().cloned());
    }
    for cdir in &crate_dirs {
        if let Some(m) = manifests.get(cdir) {
            if let Some(n) = &m.package_name {
                ws.workspace_crates.insert(n.clone());
                ws.workspace_crate_dirs.insert(n.clone(), cdir.clone());
            }
            for (dep_name, maybe_dir) in &m.path_deps {
                ws.workspace_crates.insert(dep_name.clone());
                if let Some(ddir) = maybe_dir {
                    ws.workspace_crate_dirs
                        .entry(dep_name.clone())
                        .or_insert_with(|| ddir.clone());
                }
            }
            dep_renames.extend(m.dep_renames.iter().cloned());
            for (kind, tgt_path) in &m.targets {
                if tgt_path.ends_with(".rs") {
                    explicit_targets.push((cdir.clone(), tgt_path.clone(), kind != "test"));
                }
            }
            // R29 + R31: check package build script (`package.build` or default `<cdir>/build.rs`).
            let build_rs_opt = match &m.package_build {
                Some(Some(p)) => Some(p.clone()),
                Some(None) => None,
                None => {
                    let def = if cdir.is_empty() {
                        "build.rs".to_string()
                    } else {
                        format!("{cdir}/build.rs")
                    };
                    ws.existing_paths.contains(&def).then_some(def)
                }
            };
            if let Some(build_rs) = build_rs_opt {
                let (proven_no_reads, emits_cfg) = inspect_build_script_tree(
                    &build_rs,
                    m.has_build_dependencies,
                    ctx,
                    post_images_by_path,
                    &ws.existing_paths,
                    expired,
                );
                if !proven_no_reads {
                    ws.build_script_reads_files.insert(cdir.clone());
                }
                if emits_cfg {
                    ws.build_script_emits_cfg.insert(cdir.clone());
                }
            }
        }
    }

    // Parse governing Cargo.lock(s) and apply Cargo `package = "..."` renames.
    for ldir in &lock_dirs {
        let lp = if ldir.is_empty() {
            "Cargo.lock".to_string()
        } else {
            format!("{ldir}/Cargo.lock")
        };
        if let Some(lock_txt) = ctx.get(&lp) {
            for (k, v) in parse_cargo_lock_pinned(&lock_txt) {
                ws.pinned_lock_crates.entry(k).or_default().extend(v);
            }
        }
    }
    if ws.pinned_lock_crates.is_empty() {
        if let Some(lock_txt) = ctx.get("Cargo.lock") {
            ws.pinned_lock_crates = parse_cargo_lock_pinned(&lock_txt);
        }
    }
    for (alias, real) in dep_renames {
        if ws.workspace_crates.contains(&real) {
            ws.workspace_crates.insert(alias.clone());
            if let Some(dir) = ws.workspace_crate_dirs.get(&real).cloned() {
                ws.workspace_crate_dirs.entry(alias).or_insert(dir);
            }
        } else if let Some(csums) = ws.pinned_lock_crates.get(&real).cloned() {
            ws.pinned_lock_crates.entry(alias).or_insert(csums);
        }
    }

    // R21/R26/R32: Seed build graph from Cargo target roots + explicit targets + touched `.rs` post-images.
    // Queue items: `(rs_path, crate_dir_opt, is_non_test_reach)`.
    let mut rs_queue: Vec<(String, Option<String>, bool)> = Vec::new();
    let mut non_test_visited: BTreeSet<String> = BTreeSet::new();

    for (cdir, tgt_path, is_non_test) in explicit_targets {
        ws.target_root_rs.insert(tgt_path.clone());
        if is_non_test {
            ws.non_test_reached_rs.insert(tgt_path.clone());
        }
        let is_new = ws.build_graph_rs.insert(tgt_path.clone());
        let is_new_nt = is_non_test && non_test_visited.insert(tgt_path.clone());
        if is_new || is_new_nt {
            rs_queue.push((tgt_path, Some(cdir), is_non_test));
        }
    }
    for p in &tree_files {
        if !p.ends_with(".rs") {
            continue;
        }
        for cd in &crate_dirs {
            if let Some(is_non_test) =
                cargo_target_root_kind(p, cd, manifests.get(cd), &crate_dirs, ws.has_cargo_toml)
            {
                ws.target_root_rs.insert(p.clone());
                if is_non_test {
                    ws.non_test_reached_rs.insert(p.clone());
                }
                let is_new = ws.build_graph_rs.insert(p.clone());
                let is_new_nt = is_non_test && non_test_visited.insert(p.clone());
                if is_new || is_new_nt {
                    rs_queue.push((p.clone(), Some(cd.clone()), is_non_test));
                }
            }
        }
    }
    for p in post_images_by_path.keys() {
        if p.ends_with(".rs") && ws.build_graph_rs.insert(p.clone()) {
            rs_queue.push((p.clone(), None, false));
        }
    }

    // Walk build-graph `.rs` files following `mod`, `#[path]`, and `include!` using R24 inline-mod base dirs.
    while let Some((rs_path, crate_dir_opt, is_non_test_reach)) = rs_queue.pop() {
        if ctx.expired() {
            ws.build_graph_incomplete = true;
            break;
        }
        let src = post_images_by_path
            .get(&rs_path)
            .cloned()
            .or_else(|| ctx.get(&rs_path));
        let Some(src) = src else {
            ws.build_graph_incomplete = true;
            ws.build_graph_unreadable_file = true;
            continue;
        };
        let Ok(tree) = parse_tree(Language::Rust, &src, expired) else {
            ws.build_graph_incomplete = true;
            ws.build_graph_unreadable_file = true;
            continue;
        };
        let rs_dir = parent_dir_of(&rs_path);
        let base_mod_dir = rust_file_base_mod_dir(&rs_path, &ws.target_root_rs);
        let is_crate_root = ws.target_root_rs.contains(&rs_path);

        // Stack items: `(node, cur_mod_dir, in_literal_cfg_test)`.
        let mut stack: Vec<(Node<'_>, String, bool)> =
            vec![(tree.root_node(), base_mod_dir, false)];
        while let Some((node, cur_mod_dir, in_cfg_test)) = stack.pop() {
            match node.kind() {
                "line_comment" | "block_comment" => continue,
                "extern_crate_declaration" => {
                    // R30/R33 (H6/H9): crate-root `#[macro_use] extern crate ...;`
                    if is_crate_root && item_has_macro_use(node, &src) {
                        let cdir = crate_dir_opt.clone().unwrap_or_else(|| {
                            find_crate_dir_for_path(&rs_path, &crate_dirs)
                        });
                        ws.crate_root_macro_use_extern.insert(cdir);
                    }
                    continue;
                }
                "enum_item" => {
                    if let Some(name_node) = node.child_by_field_name("name") {
                        if let Ok(name) = name_node.utf8_text(src.as_bytes()) {
                            ws.workspace_enums.insert(strip_raw(name).to_string());
                        }
                    }
                }
                "mod_item" => {
                    let mod_cfg_test = in_cfg_test || item_has_literal_cfg_test(node, &src);
                    let mname = node
                        .child_by_field_name("name")
                        .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                        .map(strip_raw);
                    if let Some(mn) = mname {
                        ws.workspace_mod_names.insert(mn.to_string());
                    }
                    let path_attr = item_path_attr(node, &src);
                    if let Some(body) = node.child_by_field_name("body") {
                        // R24 (H1): inline `mod outer { ... }` advances the module base directory.
                        let next_dir = match path_attr {
                            Some(Some(lit)) => match normalize_rel_join(&cur_mod_dir, &lit) {
                                Some(d) => d,
                                None => {
                                    ws.build_graph_incomplete = true;
                                    ws.build_graph_unreadable_file = true;
                                    cur_mod_dir.clone()
                                }
                            },
                            Some(None) => {
                                ws.build_graph_incomplete = true;
                                ws.build_graph_unreadable_file = true;
                                cur_mod_dir.clone()
                            }
                            None => match mname {
                                Some(mn) if cur_mod_dir.is_empty() => mn.to_string(),
                                Some(mn) => format!("{cur_mod_dir}/{mn}"),
                                None => cur_mod_dir.clone(),
                            },
                        };
                        let mut c = body.walk();
                        for ch in body.children(&mut c) {
                            stack.push((ch, next_dir.clone(), mod_cfg_test));
                        }
                        continue;
                    } else {
                        // External `mod inner;` or `#[path = "..."] mod inner;`.
                        let resolved: Option<String> = match path_attr {
                            Some(Some(lit)) => normalize_rel_join(&cur_mod_dir, &lit),
                            Some(None) => None,
                            None => mname.and_then(|mn| {
                                let c1 = if cur_mod_dir.is_empty() {
                                    format!("{mn}.rs")
                                } else {
                                    format!("{cur_mod_dir}/{mn}.rs")
                                };
                                let c2 = if cur_mod_dir.is_empty() {
                                    format!("{mn}/mod.rs")
                                } else {
                                    format!("{cur_mod_dir}/{mn}/mod.rs")
                                };
                                if ws.existing_paths.contains(&c1)
                                    || post_images_by_path.contains_key(&c1)
                                {
                                    Some(c1)
                                } else if ws.existing_paths.contains(&c2)
                                    || post_images_by_path.contains_key(&c2)
                                {
                                    Some(c2)
                                } else {
                                    None
                                }
                            }),
                        };
                        match resolved {
                            Some(target)
                                if ws.existing_paths.contains(&target)
                                    || post_images_by_path.contains_key(&target) =>
                            {
                                let child_non_test = is_non_test_reach && !mod_cfg_test;
                                if child_non_test {
                                    ws.non_test_reached_rs.insert(target.clone());
                                }
                                let is_new = ws.build_graph_rs.insert(target.clone());
                                let is_new_nt =
                                    child_non_test && non_test_visited.insert(target.clone());
                                if is_new || is_new_nt {
                                    rs_queue.push((target, crate_dir_opt.clone(), child_non_test));
                                }
                            }
                            _ => {
                                // R29 (H11): missing `mod` or `#[path]` target makes build graph incomplete.
                                ws.build_graph_incomplete = true;
                                ws.build_graph_unreadable_file = true;
                            }
                        }
                        continue;
                    }
                }
                "macro_invocation" => {
                    let path_info = node
                        .child_by_field_name("macro")
                        .and_then(|m| rust_macro_path(m, &src));
                    if path_info.is_some_and(|(_, n)| n == "include") {
                        if let Some(lit) = extract_include_macro_target(node, &src) {
                            if let Some(resolved) = normalize_rel_join(rs_dir, &lit) {
                                if ws.existing_paths.contains(&resolved)
                                    || post_images_by_path.contains_key(&resolved)
                                {
                                    let child_non_test = is_non_test_reach && !in_cfg_test;
                                    if child_non_test {
                                        ws.non_test_reached_rs.insert(resolved.clone());
                                    }
                                    let is_new = ws.build_graph_rs.insert(resolved.clone());
                                    let is_new_nt =
                                        child_non_test && non_test_visited.insert(resolved.clone());
                                    if is_new || is_new_nt {
                                        rs_queue.push((
                                            resolved,
                                            crate_dir_opt.clone(),
                                            child_non_test,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
                "macro_definition" => {
                    if let Some(name_node) = node.child_by_field_name("name") {
                        if let Ok(name) = name_node.utf8_text(src.as_bytes()) {
                            let name = strip_raw(name).to_string();
                            let emits_route = macro_body_has_route(node, &src);
                            let entry = ws.workspace_macros.entry(name).or_insert(false);
                            *entry |= emits_route;
                        }
                    }
                    continue;
                }
                "function_item" => {
                    // Proc-macro functions (`#[proc_macro]`, `#[proc_macro_derive]`, `#[proc_macro_attribute]`).
                    let mut prev = node.prev_sibling();
                    let mut is_proc = false;
                    while let Some(sib) = prev {
                        if sib.kind() == "attribute_item" {
                            if sib
                                .utf8_text(src.as_bytes())
                                .is_ok_and(|t| t.contains("proc_macro"))
                            {
                                is_proc = true;
                                break;
                            }
                            prev = sib.prev_sibling();
                        } else if matches!(sib.kind(), "line_comment" | "block_comment") {
                            prev = sib.prev_sibling();
                        } else {
                            break;
                        }
                    }
                    if is_proc {
                        if let Some(name_node) = node.child_by_field_name("name") {
                            if let Ok(name) = name_node.utf8_text(src.as_bytes()) {
                                ws.workspace_macros
                                    .entry(strip_raw(name).to_string())
                                    .or_insert(false);
                            }
                        }
                    }
                }
                _ => {}
            }
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                stack.push((ch, cur_mod_dir.clone(), in_cfg_test));
            }
        }
    }

    // Any diff-touched path under a dep directory marks that crate as workspace code.
    for p in diff_paths {
        for comp in p.split('/') {
            let nc = norm_crate(comp);
            if ws.pinned_lock_crates.contains_key(&nc) {
                ws.workspace_crates.insert(nc);
            }
        }
    }

    ws
}

fn find_crate_dir_for_path(path: &str, crate_dirs: &BTreeSet<String>) -> String {
    let mut best = String::new();
    for cd in crate_dirs {
        if !cd.is_empty() && path.starts_with(&format!("{cd}/")) && cd.len() > best.len() {
            best = cd.clone();
        }
    }
    best
}

/// R2: resolve glob imports (`use super::*`, `use crate::m::*`, etc.) for a called macro name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GlobResolve {
    Clean,
    Shadowed(bool), // emits_route
    Undecidable,
}

fn find_crate_src_root(file_path: &str) -> String {
    if let Some(pos) = file_path.find("/src/") {
        format!("{}/src", &file_path[..pos])
    } else if file_path.starts_with("src/") {
        "src".to_string()
    } else {
        parent_dir_of(file_path).to_string()
    }
}

fn resolve_module_file(
    cur_file: &str,
    prefix: &str,
    in_inline_mod: bool,
    ws: &S7Workspace,
) -> Option<String> {
    let existing = &ws.existing_paths;
    let p = prefix.trim().trim_start_matches("::");
    if p == "super" && in_inline_mod {
        return Some(cur_file.to_string());
    }
    let src_root = find_crate_src_root(cur_file);
    let try_mod = |base: &str| -> Option<String> {
        let f1 = format!("{base}.rs");
        if existing.contains(&f1) {
            return Some(f1);
        }
        let f2 = format!("{base}/mod.rs");
        if existing.contains(&f2) {
            return Some(f2);
        }
        None
    };
    if p == "crate" {
        for root_file in ["lib.rs", "main.rs"] {
            let cand = format!("{src_root}/{root_file}");
            if existing.contains(&cand) {
                return Some(cand);
            }
        }
        return None;
    }
    if let Some(rest) = p.strip_prefix("crate::") {
        let segs: Vec<&str> = rest.split("::").map(|s| strip_raw(s.trim())).collect();
        let joined = format!("{src_root}/{}", segs.join("/"));
        return try_mod(&joined);
    }
    if p == "super" {
        let dir = parent_dir_of(cur_file);
        let file_name = cur_file.rsplit('/').next().unwrap_or(cur_file);
        if file_name == "mod.rs" {
            let up = parent_dir_of(dir);
            if up.is_empty() {
                return None;
            }
            return try_mod(up).or_else(|| {
                let lib = format!("{up}/lib.rs");
                existing.contains(&lib).then_some(lib)
            });
        } else {
            return try_mod(dir).or_else(|| {
                for rf in ["lib.rs", "main.rs"] {
                    let c = format!("{dir}/{rf}");
                    if existing.contains(&c) {
                        return Some(c);
                    }
                }
                None
            });
        }
    }
    if let Some(rest) = p.strip_prefix("super::") {
        if let Some(super_file) = resolve_module_file(cur_file, "super", in_inline_mod, ws) {
            let super_dir = parent_dir_of(&super_file);
            let segs: Vec<&str> = rest.split("::").map(|s| strip_raw(s.trim())).collect();
            let joined = if super_dir.is_empty() {
                segs.join("/")
            } else {
                format!("{super_dir}/{}", segs.join("/"))
            };
            return try_mod(&joined);
        }
        return None;
    }
    if let Some(rest) = p.strip_prefix("self::") {
        let dir = parent_dir_of(cur_file);
        let segs: Vec<&str> = rest.split("::").map(|s| strip_raw(s.trim())).collect();
        let joined = if dir.is_empty() {
            segs.join("/")
        } else {
            format!("{dir}/{}", segs.join("/"))
        };
        return try_mod(&joined);
    }
    // Workspace-crate glob: `use my_ws_crate::*;` or `use my_ws_crate::sub::mod::*;`
    let mut parts = p.splitn(2, "::");
    let first = norm_crate(strip_raw(parts.next().unwrap_or("").trim()));
    if let Some(cdir) = ws.workspace_crate_dirs.get(&first) {
        let c_src = if cdir.is_empty() {
            "src".to_string()
        } else {
            format!("{cdir}/src")
        };
        if let Some(rest) = parts.next() {
            let segs: Vec<&str> = rest.split("::").map(|s| strip_raw(s.trim())).collect();
            let joined = format!("{c_src}/{}", segs.join("/"));
            return try_mod(&joined);
        } else {
            for rf in ["lib.rs", "main.rs"] {
                let c = format!("{c_src}/{rf}");
                if existing.contains(&c) {
                    return Some(c);
                }
            }
        }
    }
    None
}

/// Check whether a file declares `name` as an `enum_item` and NOT as a `mod_item`.
fn file_declares_enum_not_mod(
    file_path: &str,
    name: &str,
    ctx: &mut ContextCache<'_>,
    post_images_by_path: &HashMap<String, String>,
    expired: Option<&dyn Fn() -> bool>,
) -> bool {
    let src = post_images_by_path
        .get(file_path)
        .cloned()
        .or_else(|| ctx.get(file_path));
    let Some(src) = src else {
        return false;
    };
    let Ok(tree) = parse_tree(Language::Rust, &src, expired) else {
        return false;
    };
    let mut has_enum = false;
    let mut has_mod = false;
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "line_comment" | "block_comment" => continue,
            "enum_item"
                if node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                    .map(strip_raw)
                    == Some(name) =>
            {
                has_enum = true;
            }
            "mod_item"
                if node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                    .map(strip_raw)
                    == Some(name) =>
            {
                has_mod = true;
            }
            _ => {}
        }
        let mut c = node.walk();
        for ch in node.children(&mut c) {
            stack.push(ch);
        }
    }
    has_enum && !has_mod
}

/// R2: prove a glob prefix is an enum-variant glob (`use MyEnum::*;` or `use path::to::MyEnum::*;`),
/// which in Rust can only bring enum variants into scope and never macros.
fn is_enum_glob(
    cur_file: &str,
    prefix: &str,
    in_inline_mod: bool,
    ws: &S7Workspace,
    ctx: &mut ContextCache<'_>,
    post_images_by_path: &HashMap<String, String>,
    expired: Option<&dyn Fn() -> bool>,
) -> bool {
    let p = prefix.trim().trim_start_matches("::");
    if let Some((parent, last)) = p.rsplit_once("::") {
        let last_name = strip_raw(last.trim());
        if let Some(parent_file) = resolve_module_file(cur_file, parent, in_inline_mod, ws) {
            return file_declares_enum_not_mod(
                &parent_file,
                last_name,
                ctx,
                post_images_by_path,
                expired,
            );
        }
        return false;
    }
    let name = strip_raw(p);
    if file_declares_enum_not_mod(cur_file, name, ctx, post_images_by_path, expired) {
        return true;
    }
    let nc = norm_crate(name);
    let cur_dir = parent_dir_of(cur_file);
    let sib_rs = if cur_dir.is_empty() {
        format!("{name}.rs")
    } else {
        format!("{cur_dir}/{name}.rs")
    };
    let sib_mod = if cur_dir.is_empty() {
        format!("{name}/mod.rs")
    } else {
        format!("{cur_dir}/{name}/mod.rs")
    };
    ws.workspace_enums.contains(name)
        && !ws.workspace_mod_names.contains(name)
        && !ws.workspace_crates.contains(&nc)
        && !ws.pinned_lock_crates.contains_key(&nc)
        && !ws.existing_paths.contains(&sib_rs)
        && !ws.existing_paths.contains(&sib_mod)
}

fn inspect_module_for_glob(
    mod_file: &str,
    macro_name: &str,
    ws: &S7Workspace,
    ctx: &mut ContextCache<'_>,
    post_images_by_path: &HashMap<String, String>,
    visited: &mut BTreeSet<String>,
    expired: Option<&dyn Fn() -> bool>,
) -> GlobResolve {
    if !visited.insert(mod_file.to_string()) {
        return GlobResolve::Clean;
    }
    let src = post_images_by_path
        .get(mod_file)
        .cloned()
        .or_else(|| ctx.get(mod_file));
    let Some(src) = src else {
        return GlobResolve::Undecidable;
    };
    let Ok(tree) = parse_tree(Language::Rust, &src, expired) else {
        return GlobResolve::Undecidable;
    };
    let root = tree.root_node();
    if root.has_error() {
        return GlobResolve::Undecidable;
    }
    let mod_imports = collect_rust_file_imports(root, &src);
    let mut sub_globs: Vec<String> = Vec::new();
    let mut c = root.walk();
    let children: Vec<Node<'_>> = root.children(&mut c).collect();
    let mut pending_cfg = false;
    for ch in children {
        match ch.kind() {
            "line_comment" | "block_comment" => {}
            "attribute_item" | "inner_attribute_item" => {
                if let Ok(t) = ch.utf8_text(src.as_bytes()) {
                    if t.contains("macro_use") {
                        return GlobResolve::Undecidable;
                    }
                    if t.contains("cfg(") && !is_rust_test_attr(ch, &src) {
                        pending_cfg = true;
                    }
                }
            }
            "macro_definition" => {
                pending_cfg = false;
                if ch
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                    .map(strip_raw)
                    == Some(macro_name)
                {
                    return GlobResolve::Shadowed(macro_body_has_route(ch, &src));
                }
            }
            "macro_invocation" | "expression_statement" => {
                pending_cfg = false;
                let inv = if ch.kind() == "macro_invocation" {
                    Some(ch)
                } else {
                    let mut ec = ch.walk();
                    let found = ch
                        .children(&mut ec)
                        .find(|n| n.kind() == "macro_invocation");
                    found
                };
                if let Some(inv_node) = inv {
                    let path_info = inv_node
                        .child_by_field_name("macro")
                        .and_then(|m| rust_macro_path(m, &src));
                    if let Some((mqual, mname)) = path_info {
                        if mname == "include" {
                            return GlobResolve::Undecidable;
                        }
                        // R2a: std/core item-position macro (other than `include!`) does not
                        // poison the glob source ONLY when it resolves to std under R9
                        // (no shadowing `use` or workspace macro definition of that name).
                        let shadowed_by_use = mqual.is_none()
                            && mod_imports.imported_items.contains_key(mname);
                        let is_resolved_std = STD_RUST_MACROS.contains(&mname)
                            && matches!(mqual, None | Some("std" | "core" | "alloc"))
                            && !shadowed_by_use
                            && !ws.workspace_macros.contains_key(mname);
                        if !is_resolved_std {
                            // Item-position macro invocation could emit a macro definition (R2).
                            return GlobResolve::Undecidable;
                        }
                    } else {
                        return GlobResolve::Undecidable;
                    }
                }
            }
            "mod_item" => {
                if pending_cfg {
                    return GlobResolve::Undecidable;
                }
                pending_cfg = false;
            }
            "use_declaration" => {
                pending_cfg = false;
                if let Ok(t) = ch.utf8_text(src.as_bytes()) {
                    let is_pub = t.trim_start().starts_with("pub");
                    let body = t.trim().trim_start_matches("pub").trim();
                    let body = if let Some(rest) = body.strip_prefix('(') {
                        rest.split_once(')').map(|(_, r)| r.trim()).unwrap_or(body)
                    } else {
                        body
                    };
                    let body = body
                        .trim_start_matches("use")
                        .trim()
                        .trim_end_matches(';')
                        .trim();
                    if let Some(pfx) = body.strip_suffix("::*") {
                        if is_pub {
                            sub_globs.push(pfx.trim().to_string());
                        }
                    } else {
                        for seg in body.split([',', '{', '}']) {
                            let s = seg.trim();
                            if s.is_empty() {
                                continue;
                            }
                            let bound = if let Some((_, alias)) = s.rsplit_once(" as ") {
                                alias.trim()
                            } else {
                                s.rsplit("::").next().unwrap_or(s).trim()
                            };
                            if strip_raw(bound) == macro_name {
                                return GlobResolve::Shadowed(false);
                            }
                        }
                    }
                }
            }
            _ => {
                pending_cfg = false;
            }
        }
    }
    for sg in sub_globs {
        let first = strip_raw(sg.split("::").next().unwrap_or("").trim());
        if matches!(first, "std" | "core" | "alloc") {
            continue;
        }
        let nc = norm_crate(first);
        if !ws.has_source_replacement
            && ws.pinned_lock_crates.contains_key(&nc)
            && !ws.workspace_crates.contains(&nc)
        {
            continue;
        }
        let Some(next_file) = resolve_module_file(mod_file, &sg, false, ws) else {
            if is_enum_glob(mod_file, &sg, false, ws, ctx, post_images_by_path, expired) {
                continue;
            }
            return GlobResolve::Undecidable;
        };
        let r = inspect_module_for_glob(
            &next_file,
            macro_name,
            ws,
            ctx,
            post_images_by_path,
            visited,
            expired,
        );
        if r != GlobResolve::Clean {
            return r;
        }
    }
    GlobResolve::Clean
}

fn resolve_globs_for_macro(
    file_path: &str,
    globs: &[(String, bool)],
    macro_name: &str,
    ws: &S7Workspace,
    ctx: &mut ContextCache<'_>,
    post_images_by_path: &HashMap<String, String>,
    expired: Option<&dyn Fn() -> bool>,
) -> GlobResolve {
    for (prefix, in_inline_mod) in globs {
        let first = strip_raw(prefix.split("::").next().unwrap_or("").trim());
        if matches!(first, "std" | "core" | "alloc") {
            continue;
        }
        let nc = norm_crate(first);
        if !ws.has_source_replacement
            && ws.pinned_lock_crates.contains_key(&nc)
            && !ws.workspace_crates.contains(&nc)
        {
            // R2: glob from a pinned external crate cannot shadow std with workspace code.
            continue;
        }
        let Some(target_file) = resolve_module_file(file_path, prefix, *in_inline_mod, ws) else {
            if is_enum_glob(
                file_path,
                prefix,
                *in_inline_mod,
                ws,
                ctx,
                post_images_by_path,
                expired,
            ) {
                continue;
            }
            return GlobResolve::Undecidable;
        };
        let mut visited = BTreeSet::new();
        let r = inspect_module_for_glob(
            &target_file,
            macro_name,
            ws,
            ctx,
            post_images_by_path,
            &mut visited,
            expired,
        );
        if r != GlobResolve::Clean {
            return r;
        }
    }
    GlobResolve::Clean
}

/// R5: check whether a file is a proven test-only Rust file (auto-discovered `tests/`
/// target with no `[lib]`/`[[bin]]`/`[[example]]`/`[[bench]]` path or non-test route,
/// or a literal `#[cfg(test)] mod x;` submodule with no non-test route).
/// `examples/` and `benches/` are NEVER proven test-only.
fn is_proven_test_only_rust_file(
    path: &str,
    ctx: &mut ContextCache<'_>,
    ws: Option<&S7Workspace>,
    post_images_by_path: &HashMap<String, String>,
    expired: Option<&dyn Fn() -> bool>,
) -> bool {
    if !ctx.has_root() || !path.ends_with(".rs") {
        return false;
    }
    // R32 (H8) + R25 (H2e): if the build graph is incomplete OR ANY non-test target root
    // reaches `path` via plain `mod`, `#[path]`, `include!`, or an explicit `[lib]`/`[[bin]]`/`[[example]]`/`[[bench]]`
    // target, `path` is NOT proven test-only!
    if let Some(w) = ws {
        if w.build_graph_incomplete || w.non_test_reached_rs.contains(path) {
            return false;
        }
    }
    let Some(tree_files) = ctx.list_files() else {
        return false;
    };
    let parts: Vec<&str> = path.split('/').collect();
    // Never examples/ or benches/.
    if parts.iter().any(|&p| matches!(p, "examples" | "benches")) {
        return false;
    }

    // Helper: ensure no non-test `.rs` file in parent tree or diff has a non-test route to `path`.
    let has_non_test_route = |ctx: &mut ContextCache<'_>| -> bool {
        let mut rs_all: BTreeSet<String> = tree_files
            .iter()
            .filter(|p| p.ends_with(".rs"))
            .cloned()
            .collect();
        for p in post_images_by_path.keys() {
            if p.ends_with(".rs") {
                rs_all.insert(p.clone());
            }
        }
        for rs_path in rs_all {
            if rs_path == path {
                continue;
            }
            let src = post_images_by_path
                .get(&rs_path)
                .cloned()
                .or_else(|| ctx.get(&rs_path));
            let Some(src) = src else { continue };
            let Ok(tree) = parse_tree(Language::Rust, &src, expired) else {
                continue;
            };
            let root = tree.root_node();
            let literal_cfg_test_ranges: Vec<(usize, usize)> =
                rust_test_byte_ranges_detailed(root, &src)
                    .into_iter()
                    .filter(|(_, _, k)| *k == RustTestAttrKind::LiteralCfgTest)
                    .map(|(s, e, _)| (s, e))
                    .collect();
            let rs_dir = parent_dir_of(&rs_path);
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                match node.kind() {
                    "line_comment" | "block_comment" => continue,
                    "attribute_item" | "inner_attribute_item" => {
                        let at_top = node.parent().is_some_and(|p| p.kind() == "source_file");
                        if let Some((_, Some(lit))) = rust_attr_path_route(node, &src, at_top) {
                            if normalize_rel_join(rs_dir, &lit).as_deref() == Some(path)
                                && !byte_in_ranges(node.start_byte(), &literal_cfg_test_ranges)
                            {
                                return true;
                            }
                        }
                        continue;
                    }
                    "macro_invocation" => {
                        let path_info = node
                            .child_by_field_name("macro")
                            .and_then(|m| rust_macro_path(m, &src));
                        if path_info.is_some_and(|(_, n)| n == "include") {
                            if let Some(lit) = extract_include_macro_target(node, &src) {
                                if normalize_rel_join(rs_dir, &lit).as_deref() == Some(path)
                                    && !byte_in_ranges(node.start_byte(), &literal_cfg_test_ranges)
                                {
                                    return true;
                                }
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
        }
        false
    };

    // Case A: package-level `tests/` directory (`tests/...` or `<crate>/tests/...`, not under `src/`).
    if let Some(idx) = parts.iter().position(|&p| p == "tests") {
        if !parts[..idx].contains(&"src") && idx + 1 < parts.len() {
            let pkg_dir = parts[..idx].join("/");
            let manifest = if pkg_dir.is_empty() {
                "Cargo.toml".to_string()
            } else {
                format!("{pkg_dir}/Cargo.toml")
            };
            let Some(toml_txt) = ctx.get(&manifest) else {
                return false;
            };
            // R25 (H2e): parse Cargo.toml with real TOML parser.
            let Ok(parsed) = parse_cargo_manifest(&toml_txt, &pkg_dir) else {
                return false;
            };
            let mut explicit_test_target = false;
            for (kind, tpath) in &parsed.targets {
                if matches!(kind.as_str(), "lib" | "bin" | "example" | "bench") && tpath == path {
                    return false;
                }
                if kind == "test" && tpath == path {
                    explicit_test_target = true;
                }
            }
            if !parsed.package_autotests && !explicit_test_target {
                return false;
            }
            return !has_non_test_route(ctx);
        }
    }

    // Case B: `#[cfg(test)] mod x;` submodule under `src/`.
    // R31 (H7): if `.cargo/config*` sets rustflags or a build script emits `rustc-cfg`,
    // `#[cfg(test)]` does NOT prove test-only.
    if ws.is_some_and(|w| w.has_rustflags || !w.build_script_emits_cfg.is_empty()) {
        return false;
    }
    if let TestPath::IfDeclared(parents, module) = test_path(path, Language::Rust) {
        let basename = path.rsplit('/').next().unwrap_or(path);
        let declared_literal = parents.iter().any(|parent| {
            let parent_src = post_images_by_path
                .get(parent)
                .cloned()
                .or_else(|| ctx.get(parent));
            let Some(psrc) = parent_src else {
                return false;
            };
            let Ok(tree) = parse_tree(Language::Rust, &psrc, expired) else {
                return false;
            };
            let root = tree.root_node();
            if root.has_error() {
                return false;
            }
            let lit_ranges: Vec<(usize, usize)> = rust_test_byte_ranges_detailed(root, &psrc)
                .into_iter()
                .filter(|(_, _, k)| *k == RustTestAttrKind::LiteralCfgTest)
                .map(|(s, e, _)| (s, e))
                .collect();
            if lit_ranges.is_empty() {
                return false;
            }
            let mut stack = vec![root];
            while let Some(p) = stack.pop() {
                let mut c = p.walk();
                let children: Vec<Node<'_>> = p.children(&mut c).collect();
                let mut pending_path: Option<String> = None;
                for ch in children {
                    match ch.kind() {
                        "attribute_item" => {
                            if let Some(pa) = extract_direct_path_attr(ch, &psrc) {
                                pending_path = Some(pa);
                            }
                        }
                        "line_comment" | "block_comment" => {}
                        "mod_item" => {
                            let pa = pending_path.take();
                            if ch.child_by_field_name("body").is_none()
                                && byte_in_ranges(ch.start_byte(), &lit_ranges)
                            {
                                let nm = ch
                                    .child_by_field_name("name")
                                    .and_then(|n| n.utf8_text(psrc.as_bytes()).ok())
                                    .map(strip_raw)
                                    == Some(module.as_str());
                                if nm || pa.as_deref() == Some(basename) {
                                    return true;
                                }
                            } else if ch.child_count() > 0 {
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
        });
        if declared_literal {
            return !has_non_test_route(ctx);
        }
    }

    false
}

/// S9 + S9 addendum + V4: scan all `.rs` files under the root (using post-images
/// for touched files) and check Python packages/namespaces for routes to edited
/// non-code files.
enum NonCodeReach {
    None,
    /// V4: a proven literal route in a `.rs` file names this non-code file -> `code_include`.
    ProvenLiteralRoute,
    /// S9 / S9 addendum: reach cannot be ruled out -> `code_reach_unproven`.
    Unproven,
}

fn check_non_code_reach(
    non_code_paths: &[String],
    ctx: &mut ContextCache<'_>,
    ws: Option<&S7Workspace>,
    post_images_by_path: &HashMap<String, String>,
    diff_paths: &BTreeSet<String>,
    expired: Option<&dyn Fn() -> bool>,
) -> NonCodeReach {
    if non_code_paths.is_empty() {
        return NonCodeReach::None;
    }
    if !ctx.has_root() {
        return NonCodeReach::Unproven;
    }
    let Some(tree_files) = ctx.list_files() else {
        return NonCodeReach::Unproven;
    };

    let target_set: BTreeSet<&str> = non_code_paths.iter().map(String::as_str).collect();
    let mut proven_literal = false;
    let mut unproven = false;

    // R25/R29 (H2/H11): an incomplete build graph or a package build script not proven
    // to read no files makes changed non-code files `code_reach_unproven`.
    if let Some(w) = ws {
        if w.build_graph_incomplete {
            unproven = true;
        }
        for pkg_dir in &w.build_script_reads_files {
            if non_code_paths.iter().any(|p| {
                pkg_dir.is_empty() || p.starts_with(&format!("{pkg_dir}/"))
            }) {
                unproven = true;
            }
        }
    }

    // 1. Scan build-graph `.rs` files (R21: when Cargo.toml exists, fixtures not reached
    //    from any Cargo target root are outside the build graph and do not poison reach).
    let mut rs_files: BTreeSet<String> = if let Some(w) = ws.filter(|w| w.has_cargo_toml) {
        w.build_graph_rs.clone()
    } else {
        tree_files
            .iter()
            .filter(|p| p.ends_with(".rs"))
            .cloned()
            .collect()
    };
    for p in post_images_by_path.keys() {
        if p.ends_with(".rs") {
            rs_files.insert(p.clone());
        }
    }

    let empty_roots = BTreeSet::new();
    for rs_path in rs_files {
        if ctx.expired() {
            return NonCodeReach::Unproven;
        }
        let src = post_images_by_path
            .get(&rs_path)
            .cloned()
            .or_else(|| ctx.get(&rs_path));
        let Some(src) = src else {
            unproven = true;
            continue;
        };
        let Ok(tree) = parse_tree(Language::Rust, &src, expired) else {
            unproven = true;
            continue;
        };
        let root = tree.root_node();
        if root.has_error() {
            unproven = true;
        }
        let rs_dir = parent_dir_of(&rs_path);
        let file_imports = collect_rust_file_imports(root, &src);
        let crate_has_macro_use = ws.is_some_and(|w| !w.crate_root_macro_use_extern.is_empty());
        let base_mod_dir = rust_file_base_mod_dir(
            &rs_path,
            ws.map(|w| &w.target_root_rs).unwrap_or(&empty_roots),
        );
        // R24 (H1c): track `(node, cur_mod_dir)` so `#[path]` inside inline `mod outer { ... }`
        // resolves against `cur_mod_dir` as rustc computes it.
        let mut stack: Vec<(Node<'_>, String)> = vec![(root, base_mod_dir)];
        while let Some((node, cur_mod_dir)) = stack.pop() {
            match node.kind() {
                "line_comment" | "block_comment" => continue,
                "mod_item" => {
                    // Check `#[path]` on this `mod_item` against `cur_mod_dir` (R24),
                    // and advance `cur_mod_dir` when entering an inline `mod outer { ... }`.
                    let mname = node
                        .child_by_field_name("name")
                        .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                        .map(strip_raw);
                    let path_attr = item_path_attr(node, &src);
                    if let Some(body) = node.child_by_field_name("body") {
                        let next_dir = match path_attr {
                            Some(Some(lit)) => match normalize_rel_join(&cur_mod_dir, &lit) {
                                Some(d) => d,
                                None => {
                                    unproven = true;
                                    cur_mod_dir.clone()
                                }
                            },
                            Some(None) => {
                                unproven = true;
                                cur_mod_dir.clone()
                            }
                            None => match mname {
                                Some(mn) if cur_mod_dir.is_empty() => mn.to_string(),
                                Some(mn) => format!("{cur_mod_dir}/{mn}"),
                                None => cur_mod_dir.clone(),
                            },
                        };
                        let mut c = body.walk();
                        for ch in body.children(&mut c) {
                            stack.push((ch, next_dir.clone()));
                        }
                        continue;
                    }
                    if let Some(maybe_lit) = path_attr {
                        match maybe_lit.and_then(|l| normalize_rel_join(&cur_mod_dir, &l)) {
                            Some(resolved) if target_set.contains(resolved.as_str()) => {
                                proven_literal = true;
                            }
                            Some(_) => {}
                            None => unproven = true,
                        }
                    }
                    continue;
                }
                "attribute_item" | "inner_attribute_item" => {
                    // Check direct #[path] / cfg_attr(path = ...) vs external template/file/dir attr.
                    let mut c = node.walk();
                    if let Some(attr) = node.children(&mut c).find(|n| n.kind() == "attribute") {
                        let mut ac = attr.walk();
                        let ch: Vec<Node<'_>> = attr
                            .children(&mut ac)
                            .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
                            .collect();
                        if !ch.is_empty() {
                            let name = ch[0].utf8_text(src.as_bytes()).ok().unwrap_or("");
                            let last_seg =
                                strip_raw(name.rsplit("::").next().unwrap_or(name).trim());
                            if last_seg == "path" && ch.len() >= 2 && ch[1].kind() == "=" {
                                match ch.get(2).and_then(|v| decode_rust_string(*v, &src)) {
                                    Some(lit) => {
                                        let mut any_ok = false;
                                        for base in [cur_mod_dir.as_str(), rs_dir] {
                                            if let Some(resolved) = normalize_rel_join(base, &lit) {
                                                any_ok = true;
                                                if target_set.contains(resolved.as_str()) {
                                                    proven_literal = true;
                                                }
                                            }
                                        }
                                        if !any_ok {
                                            unproven = true;
                                        }
                                    }
                                    None => unproven = true,
                                }
                            } else if last_seg == "cfg_attr" {
                                if let Some(tt) = ch.iter().find(|n| n.kind() == "token_tree") {
                                    if let Some(maybe_lit) = token_tree_path_eq(*tt, &src, false) {
                                        match maybe_lit {
                                            Some(l) => {
                                                let mut any_ok = false;
                                                for base in [cur_mod_dir.as_str(), rs_dir] {
                                                    if let Some(resolved) =
                                                        normalize_rel_join(base, &l)
                                                    {
                                                        any_ok = true;
                                                        if target_set.contains(resolved.as_str()) {
                                                            proven_literal = true;
                                                        }
                                                    }
                                                }
                                                if !any_ok {
                                                    unproven = true;
                                                }
                                            }
                                            None => unproven = true,
                                        }
                                    }
                                }
                            } else if let Some(tt) = ch.iter().find(|n| n.kind() == "token_tree") {
                                // External derive/attribute with path/file/folder/dir/template (e.g. askama).
                                if let Some(maybe_lit) = token_tree_path_eq(*tt, &src, true) {
                                    let mut matched_target = false;
                                    if let Some(lit) = maybe_lit {
                                        for base in [rs_dir, ""] {
                                            if let Some(resolved) = normalize_rel_join(base, &lit) {
                                                if target_set.contains(resolved.as_str())
                                                    || non_code_paths.iter().any(|p| {
                                                        p.starts_with(&format!("{resolved}/"))
                                                    })
                                                {
                                                    matched_target = true;
                                                }
                                            }
                                        }
                                    }
                                    if matched_target {
                                        proven_literal = true;
                                    } else {
                                        unproven = true;
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
                "macro_invocation" => {
                    let path_info = node
                        .child_by_field_name("macro")
                        .and_then(|m| rust_macro_path(m, &src));
                    let is_include = path_info.is_some_and(|(_, n)| {
                        matches!(n, "include" | "include_str" | "include_bytes")
                    });
                    if is_include {
                        match extract_include_macro_target(node, &src) {
                            Some(lit) => match normalize_rel_join(rs_dir, &lit) {
                                Some(resolved) if target_set.contains(resolved.as_str()) => {
                                    proven_literal = true;
                                }
                                Some(_) => {}
                                None => unproven = true,
                            },
                            None => unproven = true,
                        }
                    } else {
                        // S7/S9/R6/R10/R23/R30 (H6): resolve macro name through AST `use`
                        // bindings and crate-root `#[macro_use] extern crate` — NEVER by spelling alone.
                        let (mqual, mname) = match path_info {
                            Some((q, n)) => (q, n),
                            None => (None, ""),
                        };
                        let (eff_qual, eff_name): (Option<&str>, &str) = if mqual.is_some() {
                            (mqual, mname)
                        } else if let Some((c, orig)) = file_imports.imported_items.get(mname) {
                            (Some(c.as_str()), orig.as_str())
                        } else {
                            (None, mname)
                        };
                        let ws_shadows = ws.is_some_and(|w| w.workspace_macros.contains_key(mname));
                        let macro_use_shadows =
                            eff_qual.is_none() && (file_imports.has_macro_use || crate_has_macro_use);
                        let is_std_non_route = STD_RUST_MACROS.contains(&eff_name)
                            && matches!(eff_qual, None | Some("std" | "core" | "alloc"))
                            && !ws_shadows
                            && !macro_use_shadows;
                        let is_noread = eff_qual.is_some_and(|c| {
                            ws.is_some_and(|w| is_pinned_noread_macro(Some(c), eff_name, w))
                        }) && !ws_shadows;
                        if !is_std_non_route && !is_noread {
                            let args = scan_macro_args(node, &src);
                            for lit in &args.string_literals {
                                if lit.contains('$') {
                                    unproven = true;
                                }
                                for base in [rs_dir, ""] {
                                    if let Some(resolved) = normalize_rel_join(base, lit) {
                                        if target_set.contains(resolved.as_str())
                                            || non_code_paths
                                                .iter()
                                                .any(|p| p.starts_with(&format!("{resolved}/")))
                                        {
                                            proven_literal = true;
                                        }
                                    }
                                }
                            }
                            if extract_include_macro_target(node, &src).is_none() {
                                unproven = true;
                            }
                        }
                    }
                    continue;
                }
                "macro_definition" => {
                    if macro_body_has_route(node, &src) {
                        unproven = true;
                    }
                    continue;
                }
                _ => {}
            }
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                stack.push((ch, cur_mod_dir.clone()));
            }
        }
    }

    if proven_literal {
        return NonCodeReach::ProvenLiteralRoute;
    }
    if unproven {
        return NonCodeReach::Unproven;
    }

    // 2. R16: scan every `.py` / `.pyi` under root (post-image if touched) for
    //    computed paths in `open`, `exec`, `compile`, `runpy.*`, `importlib.*`,
    //    `__import__`, `sys.path`, `zipimport`, or `pkgutil` -> `code_reach_unproven`.
    let mut py_files: BTreeSet<String> = tree_files
        .iter()
        .filter(|p| p.ends_with(".py") || p.ends_with(".pyi"))
        .cloned()
        .collect();
    for p in post_images_by_path.keys() {
        if p.ends_with(".py") || p.ends_with(".pyi") {
            py_files.insert(p.clone());
        }
    }
    for py_path in &py_files {
        if ctx.expired() {
            return NonCodeReach::Unproven;
        }
        let src = post_images_by_path
            .get(py_path)
            .cloned()
            .or_else(|| ctx.get(py_path));
        let Some(src) = src else {
            return NonCodeReach::Unproven;
        };
        let Ok(tree) = parse_tree(Language::Python, &src, expired) else {
            return NonCodeReach::Unproven;
        };
        let mut pstack = vec![tree.root_node()];
        while let Some(node) = pstack.pop() {
            match node.kind() {
                "comment" => continue,
                "identifier" => {
                    if let Ok(t) = node.utf8_text(src.as_bytes()) {
                        if matches!(t, "zipimport" | "pkgutil") {
                            return NonCodeReach::Unproven;
                        }
                    }
                }
                "attribute" => {
                    if let (Some(obj), Some(attr)) = (
                        node.child_by_field_name("object"),
                        node.child_by_field_name("attribute"),
                    ) {
                        if obj.utf8_text(src.as_bytes()).ok() == Some("sys")
                            && attr.utf8_text(src.as_bytes()).ok() == Some("path")
                        {
                            return NonCodeReach::Unproven;
                        }
                    }
                }
                "call" => {
                    // R23: only Python code-loading sinks are unresolved routes (plain data
                    // reads like `open(var)` and `pathlib` reads are NOT routes).
                    let func_text = node
                        .child_by_field_name("function")
                        .and_then(|f| f.utf8_text(src.as_bytes()).ok())
                        .unwrap_or("");
                    let is_code_loader =
                        matches!(func_text, "exec" | "eval" | "compile" | "__import__")
                            || func_text.starts_with("runpy.")
                            || func_text.starts_with("importlib.")
                            || matches!(
                                func_text,
                                "pickle.load"
                                    | "pickle.loads"
                                    | "marshal.load"
                                    | "marshal.loads"
                                    | "yaml.unsafe_load"
                            );
                    if is_code_loader {
                        let args = py_call_args(node);
                        let first_lit = args
                            .first()
                            .and_then(|a| py_plain_string_text(*a, &src));
                        match first_lit {
                            None => return NonCodeReach::Unproven,
                            Some(lit) => {
                                // R34 (H10): a literal path given to a Python code-loading sink is a route.
                                // Resolve against invoking file's dir, package root (top dir), and repo root.
                                let py_dir = parent_dir_of(py_path);
                                let pkg_root = py_path.split('/').next().unwrap_or("");
                                let mut bases = vec![py_dir, ""];
                                if !pkg_root.is_empty() && pkg_root != py_dir && py_path.contains('/')
                                {
                                    bases.push(pkg_root);
                                }
                                for base in bases {
                                    if let Some(resolved) = normalize_rel_join(base, &lit) {
                                        if target_set.contains(resolved.as_str())
                                            || non_code_paths
                                                .iter()
                                                .any(|p| p.starts_with(&format!("{resolved}/")))
                                        {
                                            return NonCodeReach::ProvenLiteralRoute;
                                        }
                                    }
                                }
                                // If the literal is a relative path that could depend on an unknown cwd
                                // (e.g., contains `/` or matches a changed file's suffix), treat as unresolved.
                                let norm_lit = lit.trim_start_matches("./");
                                if lit.contains('/')
                                    || lit.contains('\\')
                                    || non_code_paths.iter().any(|p| {
                                        p == norm_lit || p.ends_with(&format!("/{norm_lit}"))
                                    })
                                {
                                    return NonCodeReach::Unproven;
                                }
                            }
                        }
                    } else if func_text == "yaml.load" {
                        // `yaml.load` without an explicit safe Loader is an unresolved route (R23).
                        let call_txt = node.utf8_text(src.as_bytes()).unwrap_or("");
                        let has_safe_loader = call_txt.contains("SafeLoader")
                            || call_txt.contains("CSafeLoader")
                            || call_txt.contains("BaseLoader");
                        if !has_safe_loader {
                            return NonCodeReach::Unproven;
                        }
                    }
                }
                _ => {}
            }
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                pstack.push(ch);
            }
        }
    }

    // 3. Python package / namespace reach (Bob H8): any `.py` or `.pyi` in the
    //    same directory or any ancestor directory (in parent tree or diff).
    let mut py_dirs: BTreeSet<String> = BTreeSet::new();
    for p in tree_files.iter().chain(diff_paths.iter()) {
        if p.ends_with(".py") || p.ends_with(".pyi") {
            py_dirs.insert(parent_dir_of(p).to_string());
        }
    }
    for p in non_code_paths {
        let mut d = parent_dir_of(p);
        loop {
            if !d.is_empty() && py_dirs.contains(d) {
                return NonCodeReach::Unproven;
            }
            if d.is_empty() {
                break;
            }
            d = parent_dir_of(d);
        }
    }

    NonCodeReach::None
}

// ---------------------------------------------------------------------------
// Top-level scan orchestration.

/// Split raw bytes into lines matching `str::lines()` semantics (strips a
/// single trailing `\r` and omits an empty trailing slice after a final `\n`).
fn raw_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let is_empty = bytes.is_empty();
    trimmed
        .split(|&b| b == b'\n')
        .take(if is_empty { 0 } else { usize::MAX })
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
}

/// Scan a unified diff with optional parent-tree callbacks and deadline.
pub fn scan_with(patch: &str, opts: &Options, env: Env<'_>) -> Report {
    scan_bytes_with(patch.as_bytes(), opts, env)
}

/// R20: scan a unified diff over raw bytes so per-file `not_utf8` and
/// `line_too_long` still produce the complete section inventory in `files`.
pub fn scan_bytes_with(patch: &[u8], opts: &Options, env: Env<'_>) -> Report {
    if patch.len() > MAX_PATCH_BYTES {
        return unknown_report("diff_too_large");
    }
    if patch.iter().all(u8::is_ascii_whitespace) {
        return unknown_report("empty_diff");
    }
    if patch.contains(&0) {
        return unknown_report("nul_byte");
    }

    // Phase 1: Parse the diff over raw bytes (Tier 0 envelope + per-section Rule A + R20).
    let mut parser = DiffParser {
        env,
        tier0: BTreeSet::new(),
        section_errors: BTreeSet::new(),
        has_not_utf8: false,
        has_line_too_long: false,
        soft: BTreeSet::new(),
        d6_build: false,
        notes: BTreeSet::new(),
        sections: Vec::new(),
        files_total: 0,
        added_lines: 0,
        file: None,
        hunk: None,
        outside: Outside::Fresh,
        pending_mail_header: None,
        stop: false,
    };
    for (n, raw_line) in raw_lines(patch).enumerate() {
        if n % 1024 == 0 && parser.expired() {
            break;
        }
        let line: std::borrow::Cow<'_, str> = match std::str::from_utf8(raw_line) {
            Ok(s) => std::borrow::Cow::Borrowed(s),
            Err(_) => {
                parser.has_not_utf8 = true;
                if let Some(f) = &mut parser.file {
                    f.has_non_utf8 = true;
                }
                String::from_utf8_lossy(raw_line)
            }
        };
        if raw_line.len() > MAX_LINE_BYTES {
            // R19 + R20: the line cap applies only to bytes scanned as code (and headers/preamble);
            // when exceeded, record `line_too_long` per-file without aborting section inventory.
            let in_non_code_hunk = parser.hunk.is_some()
                && parser.file.as_ref().is_some_and(|f| {
                    f.language == Some(Language::NonCode)
                        && !f.new_path.as_deref().is_some_and(is_build_config)
                });
            if !in_non_code_hunk {
                parser.has_line_too_long = true;
                if let Some(f) = &mut parser.file {
                    f.has_line_too_long = true;
                }
            }
        }
        parser.line(line.as_ref());
        if parser.stop {
            break;
        }
    }
    if !parser.stop && parser.tier0.is_empty() {
        parser.flush_mail_header();
    }
    if !parser.stop && parser.tier0.is_empty() {
        if parser
            .hunk
            .as_ref()
            .is_some_and(|h| h.old_rem > 0 || h.new_rem > 0)
        {
            parser.section_errors.insert("truncated_hunk");
            if let Some(f) = &mut parser.file {
                f.malformed = true;
            }
        }
        if parser
            .file
            .as_ref()
            .is_some_and(|f| matches!(f.phase, Phase::MinusSeen | Phase::PlusSeen))
        {
            parser.section_errors.insert("header_without_hunk");
            if let Some(f) = &mut parser.file {
                f.malformed = true;
            }
        }
        parser.end_hunk();
        parser.end_file();
        if parser.files_total == 0 {
            parser.tier0.insert("not_a_diff");
        }
    }

    // Tier 0 short-circuit: global envelope refusal comes first.
    if !parser.tier0.is_empty() {
        let mut reasons: Vec<&'static str> = parser.tier0.into_iter().collect();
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

    // Phase 2: Tier 1 (root availability & S11/S12 trust), S13 duplicate sections,
    // and exact hunk application with total post-image byte cap.
    let mut ctx = ContextCache::new(env);
    let mut tier1: BTreeSet<&'static str> = BTreeSet::new();
    let mut tier2: BTreeSet<&'static str> = BTreeSet::new();
    if parser.has_not_utf8 {
        tier2.insert("not_utf8");
    }
    if parser.has_line_too_long {
        tier2.insert("line_too_long");
    }
    let mut tier3: BTreeSet<&'static str> = BTreeSet::new();
    let mut soft = parser.soft;
    let mut notes = parser.notes;
    let d6_build = parser.d6_build;
    let mut test_path_hit = false;
    let mut findings: Vec<Finding> = Vec::new();
    let mut files: Vec<FileReport> = Vec::new();
    let mut scanned_lines: usize = 0;

    // S12: symlinked root path.
    if env.invalid_root {
        tier1.insert("root_not_parent");
    }

    // S13: one section per path (old or new). Do not chain sections.
    let mut seen_paths: BTreeSet<String> = BTreeSet::new();
    let mut section_counts: HashMap<String, usize> = HashMap::new();
    let mut duplicate_section = false;
    for sec in &parser.sections {
        *section_counts.entry(sec.label.clone()).or_insert(0) += 1;
        let mut sec_paths = BTreeSet::new();
        if let Some(p) = &sec.old_path {
            sec_paths.insert(p.clone());
        }
        if let Some(p) = &sec.new_path {
            sec_paths.insert(p.clone());
        }
        for p in sec_paths {
            if !seen_paths.insert(p) {
                duplicate_section = true;
            }
        }
    }

    let build_unscanned_files = |sections: &[ParsedSection], counts: &HashMap<String, usize>| {
        let mut emitted = BTreeSet::new();
        let mut out = Vec::new();
        for sec in sections {
            if out.len() >= MAX_FILE_ENTRIES {
                break;
            }
            if emitted.insert(sec.label.clone()) {
                out.push(FileReport {
                    file: sec.label.clone(),
                    language: sec.language,
                    status: if sec.binary {
                        "binary"
                    } else if sec.symlink {
                        "symlink"
                    } else if sec.submodule {
                        "submodule"
                    } else if sec.deleted && sec.added == 0 {
                        "deleted"
                    } else if !sec.language.is_code() {
                        "non_code"
                    } else {
                        "unscanned"
                    },
                    added_lines: sec.added,
                    post_image_sha256: None,
                    scanned: false,
                    section_count: counts.get(&sec.label).copied().unwrap_or(1),
                    canary_rule: None,
                });
            }
        }
        out
    };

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

    struct PreparedSection {
        post_image: Option<(String, BTreeSet<u64>)>,
        post_sha256: Option<String>,
    }
    let mut prepared: Vec<PreparedSection> = Vec::with_capacity(parser.sections.len());
    let mut post_images_by_path: HashMap<String, String> = HashMap::new();
    let mut new_scanned_rust: BTreeSet<String> = BTreeSet::new();
    let mut total_post_bytes: usize = 0;

    for sec in &parser.sections {
        if ctx.expired() {
            return unknown_report("deadline");
        }

        // Tier 1: verify S11 parent blob id when rooted, or record context_missing when rootless.
        let mut parent_text: Option<String> = None;
        let mut parent_ok = true;
        let touches_existing = !sec.is_new_file || sec.renamed_or_copied;

        // S10 rootless ruling: rootless stays `context_missing` in every case, including gitlink-only diffs.
        if sec.submodule && !ctx.has_root() && !env.invalid_root {
            tier1.insert("context_missing");
            parent_ok = false;
        }

        if touches_existing && env.unverified_plain_root {
            tier1.insert("root_not_parent");
            parent_ok = false;
        }
        if touches_existing && !sec.submodule {
            let parent_path = sec.old_path.as_deref().or(sec.new_path.as_deref());
            if ctx.has_root() {
                // S11: every existing file and rename/copy source needs an `index` line
                // with full or >= 12-hex non-zero old id matching the parent root blob.
                let oid_ok = sec.index_old_oid.as_deref().filter(|oid| {
                    oid.len() >= MIN_INDEX_OID_HEX && !oid.bytes().all(|b| b == b'0')
                });
                match (parent_path.filter(|p| is_safe_rel(p)), oid_ok) {
                    (Some(pp), Some(old_oid)) => match ctx.get_bytes(pp) {
                        Some(raw_bytes) => {
                            if ctx.budget_exceeded {
                                return unknown_report("context_budget");
                            }
                            let blob = git_blob_sha1_hex(&raw_bytes);
                            if !blob.starts_with(old_oid) {
                                tier1.insert("root_not_parent");
                                parent_ok = false;
                            } else if !sec.binary && !sec.symlink {
                                match String::from_utf8(raw_bytes) {
                                    Ok(s) => parent_text = Some(s),
                                    Err(_) => {
                                        tier1.insert("root_not_parent");
                                        parent_ok = false;
                                    }
                                }
                            }
                        }
                        None => {
                            if ctx.budget_exceeded {
                                return unknown_report("context_budget");
                            }
                            tier1.insert("root_not_parent");
                            parent_ok = false;
                        }
                    },
                    _ => {
                        tier1.insert("root_not_parent");
                        parent_ok = false;
                    }
                }
            } else if !env.invalid_root
                && (matches!(sec.language, Language::Rust | Language::Python)
                    || sec.renamed_or_copied)
                && !sec.deleted
                && !sec.symlink
                && (!sec.binary || sec.malformed)
            {
                tier1.insert("context_missing");
                parent_ok = false;
            }
        } else if sec.is_new_file && ctx.has_root() {
            if let Some(old_oid) = &sec.index_old_oid {
                if !old_oid.bytes().all(|b| b == b'0') {
                    tier1.insert("root_not_parent");
                    parent_ok = false;
                }
            }
        }

        // Check parent Python coding cookie when parent_text is available
        // (so removing a utf-7 cookie in the diff cannot hide parent encoding drift).
        if sec.language == Language::Python {
            if let Some(pt) = &parent_text {
                if split_first_two_py_lines(pt)
                    .into_iter()
                    .enumerate()
                    .any(|(i, line)| !python_cookie_is_safe(line, i == 0))
                {
                    tier2.insert("python_source_encoding");
                }
            }
        }

        // Reconstruct post-image for code files (and check S1 + compute C3a sha256 on all files).
        let needs_code_post = matches!(sec.language, Language::Rust | Language::Python)
            && !sec.deleted
            && !sec.symlink
            && !sec.submodule
            && !sec.binary
            && !sec.malformed
            && !sec.has_non_utf8
            && !sec.has_line_too_long
            && !duplicate_section
            && (sec.added > 0 || !sec.hunks.is_empty());

        let mut post_sha256: Option<String> = None;
        let post_image = if sec.has_non_utf8 || sec.has_line_too_long {
            None
        } else if !needs_code_post || !parent_ok {
            if !sec.deleted && !sec.binary && !sec.symlink && !sec.submodule && !sec.malformed {
                if sec.is_new_file {
                    if let Ok((post, _)) = reconstruct_new_file(&sec.hunks) {
                        if sec.language != Language::Python && post_image_has_rust_shebang(&post) {
                            tier2.insert("parse_error");
                        }
                        post_sha256 = Some(sha256_hex(post.as_bytes()));
                    }
                } else if let Some(pt) = &parent_text {
                    if let Ok((post, _)) = apply_hunks(pt, &sec.hunks) {
                        if sec.language != Language::Python && post_image_has_rust_shebang(&post) {
                            tier2.insert("parse_error");
                        }
                        post_sha256 = Some(sha256_hex(post.as_bytes()));
                    }
                }
            }
            None
        } else if sec.is_new_file {
            match reconstruct_new_file(&sec.hunks) {
                Ok(pi) => {
                    post_sha256 = Some(sha256_hex(pi.0.as_bytes()));
                    Some(pi)
                }
                Err(reason) => {
                    tier2.insert(reason);
                    None
                }
            }
        } else if let Some(pt) = parent_text {
            match apply_hunks(&pt, &sec.hunks) {
                Ok(pi) => {
                    post_sha256 = Some(sha256_hex(pi.0.as_bytes()));
                    Some(pi)
                }
                Err(reason) => {
                    tier2.insert(reason);
                    None
                }
            }
        } else {
            tier1.insert("context_missing");
            None
        };

        if let Some((text, _)) = &post_image {
            total_post_bytes = total_post_bytes.saturating_add(text.len());
            if total_post_bytes > MAX_CONTEXT_TOTAL_BYTES {
                return unknown_report("context_budget");
            }
            if let Some(p) = &sec.new_path {
                if sec.safe {
                    post_images_by_path.insert(p.clone(), text.clone());
                }
            }
        }
        prepared.push(PreparedSection {
            post_image,
            post_sha256,
        });
    }

    // Tier 1 (V1) takes precedence over Rule A / Tier 2–4.
    if !tier1.is_empty() {
        let mut reasons: Vec<&'static str> = tier1.into_iter().collect();
        reasons.extend(notes);
        reasons.sort_unstable();
        reasons.dedup();
        return Report {
            verdict: Verdict::Unknown,
            reasons,
            findings: Vec::new(),
            files: build_unscanned_files(&parser.sections, &section_counts),
            files_total: parser.files_total,
            added_lines: parser.added_lines,
            scanned_lines: 0,
        };
    }

    // S13 duplicate_section or Rule A section errors.
    if duplicate_section || !parser.section_errors.is_empty() {
        let mut reasons: Vec<&'static str> = parser.section_errors.into_iter().collect();
        if duplicate_section {
            reasons.push("duplicate_section");
        }
        reasons.extend(notes);
        reasons.sort_unstable();
        reasons.dedup();
        return Report {
            verdict: Verdict::Unknown,
            reasons,
            findings: Vec::new(),
            files: build_unscanned_files(&parser.sections, &section_counts),
            files_total: parser.files_total,
            added_lines: parser.added_lines,
            scanned_lines: 0,
        };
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

    // Phase 3: Analyze every section (Tier 2, Tier 3, Tier 4).
    let s7_ws = if ctx.has_root() {
        Some(build_s7_workspace(
            &mut ctx,
            &post_images_by_path,
            &diff_paths,
            env.expired,
        ))
    } else {
        None
    };
    let mut includes: Vec<(String, Option<String>, Option<String>, bool)> = Vec::new();
    let mut pending_macro_calls: Vec<(String, bool, bool, RustFileImports, Vec<MacroCallSite>)> =
        Vec::new();
    let mut non_code_touched: Vec<String> = Vec::new();
    let mut non_rust_code_touched: Vec<String> = Vec::new();
    let mut raw_findings: Vec<(String, u64, &'static str, &'static str)> = Vec::new();
    let mut all_touched_paths: BTreeSet<String> = diff_paths.clone();
    for sec in &parser.sections {
        if let Some(op) = &sec.old_path {
            all_touched_paths.insert(op.clone());
        }
    }

    let r5_classify_rust_finding =
        |file_label: &str,
         line: u64,
         rule: &'static str,
         msg: &'static str,
         test_kind: &Option<RustTestAttrKind>,
         is_test_file: bool,
         is_proven_test_file: bool,
         has_test_shadow: bool,
         s7: Option<&S7Workspace>,
         test_path_hit: &mut bool,
         raw_findings: &mut Vec<(String, u64, &'static str, &'static str)>| {
            if !is_test_file && test_kind.is_none() {
                raw_findings.push((file_label.to_string(), line, rule, msg));
                return;
            }
            if is_r5_quality_rule(rule) {
                let proven_by_attr = match test_kind {
                    // R31 (H7): `#[cfg(test)]` proves test-only only when no `.cargo/config*`
                    // sets rustflags and no build script emits `rustc-cfg`.
                    Some(RustTestAttrKind::LiteralCfgTest) => {
                        s7.is_none_or(|ws| !ws.has_rustflags && ws.build_script_emits_cfg.is_empty())
                    }
                    // R33 (H9): `#[test]` proves test-only only when no `#[macro_use] extern crate`
                    // exists in the crate root, no workspace macro/attr named `test` exists, and
                    // nothing binds `test` locally.
                    Some(RustTestAttrKind::LiteralTest) => {
                        !has_test_shadow
                            && s7.is_none_or(|ws| {
                                ws.crate_root_macro_use_extern.is_empty()
                                    && !ws.workspace_macros.contains_key("test")
                            })
                    }
                    Some(RustTestAttrKind::ScopedTestCrate(cr)) => s7.is_some_and(|ws| {
                        let nc = norm_crate(cr);
                        !ws.has_source_replacement
                            && ws.pinned_lock_crates.contains_key(&nc)
                            && !ws.workspace_crates.contains(&nc)
                    }),
                    _ => false,
                };
                if is_proven_test_file || proven_by_attr {
                    // R5: quality-rule hit in proven test-only code clears.
                    return;
                }
            }
            *test_path_hit = true;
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
        let is_proven_test_file = is_test_file
            && sec.language == Language::Rust
            && sec.new_path.as_deref().is_some_and(|p| {
                is_proven_test_only_rust_file(
                    p,
                    &mut ctx,
                    s7_ws.as_ref(),
                    &post_images_by_path,
                    env.expired,
                )
            });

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
        if !sec.language.is_code() && !sec.deleted && (sec.added > 0 || sec.renamed_or_copied) {
            if let Some(p) = &sec.new_path {
                if sec.safe && !is_build_config(p) && !is_compiled_artefact(p) {
                    non_code_touched.push(p.clone());
                }
            }
        } else if sec.language != Language::Rust
            && sec.language.is_code()
            && !sec.deleted
            && (sec.added > 0 || sec.renamed_or_copied)
        {
            // R11: non-Rust code files (e.g. `.py`) also get Rust parent-tree reach search.
            if let Some(p) = &sec.new_path {
                if sec.safe && !is_build_config(p) && !is_compiled_artefact(p) {
                    non_rust_code_touched.push(p.clone());
                }
            }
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

        let mut test_line_ranges: Vec<(u64, u64)> = Vec::new();
        if let Some((post_text, added_set)) = &prep.post_image {
            // S1 (revised, Rust only): shebang or `#!` not followed immediately by `[`.
            if sec.language == Language::Rust && post_image_has_rust_shebang(post_text) {
                tier2.insert("parse_error");
            }
            // S2: bare CR anywhere in a code post-image.
            if has_bare_cr(post_text) {
                tier2.insert("encoding_unverified");
            }
            match parse_tree(sec.language, post_text, env.expired) {
                Ok(tree) => match sec.language {
                    Language::Rust => {
                        let res = analyze_rust(&tree, post_text, added_set, *opts);
                        if res.parse_error {
                            tier2.insert("parse_error");
                        }
                        if res.has_file_cfg_inner_attr {
                            tier3.insert("code_reach_unproven");
                        }
                        if res.has_cstring_on_added {
                            let path_for_ed = sec.new_path.as_deref().unwrap_or(&sec.label);
                            if !rust_edition_at_least_2021(path_for_ed, &mut ctx) {
                                tier2.insert("parse_error");
                            }
                        }
                        if res.has_macro_def_on_added {
                            tier3.insert("macro_unverified");
                        }
                        let has_test_shadow = res.imports.has_test_shadow;
                        if !res.macro_calls.is_empty() {
                            pending_macro_calls.push((
                                sec.new_path.clone().unwrap_or_else(|| sec.label.clone()),
                                is_test_file,
                                is_proven_test_file,
                                res.imports,
                                res.macro_calls,
                            ));
                        }
                        for (top_lit, raw_lit, is_changed) in res.includes {
                            includes.push((sec.label.clone(), top_lit, raw_lit, is_changed));
                        }
                        // S8: only NEW files whose whole post-image was parsed/scanned may satisfy a route.
                        if sec.is_new_file && !res.parse_error && sec.added > 0 {
                            new_scanned_rust.insert(sec.label.clone());
                        }
                        scanned_lines += added_set.len();
                        for (sb, eb, _) in &res.test_ranges {
                            let sl = post_text[..(*sb).min(post_text.len())]
                                .bytes()
                                .filter(|&b| b == b'\n')
                                .count() as u64
                                + 1;
                            let el = post_text[..(*eb).min(post_text.len())]
                                .bytes()
                                .filter(|&b| b == b'\n')
                                .count() as u64
                                + 1;
                            test_line_ranges.push((sl, el));
                        }
                        for (line, rule, msg, test_kind) in res.findings {
                            r5_classify_rust_finding(
                                &sec.label,
                                line,
                                rule,
                                msg,
                                &test_kind,
                                is_test_file,
                                is_proven_test_file,
                                has_test_shadow,
                                s7_ws.as_ref(),
                                &mut test_path_hit,
                                &mut raw_findings,
                            );
                        }
                    }
                    Language::Python => {
                        let res = analyze_python(&tree, post_text, added_set, *opts);
                        if res.parse_error {
                            tier2.insert("parse_error");
                        }
                        if res.bad_encoding {
                            tier2.insert("python_source_encoding");
                        }
                        if res.non_ascii_code {
                            tier2.insert("python_non_ascii_code");
                        }
                        if res.imports_tests && !is_test_file {
                            test_path_hit = true;
                        }
                        scanned_lines += added_set.len();
                        for (line, rule, msg) in res.findings {
                            if is_test_file {
                                test_path_hit = true;
                            } else {
                                raw_findings.push((sec.label.clone(), line, rule, msg));
                            }
                        }
                    }
                    _ => {}
                },
                Err(reason) => {
                    if reason == "deadline" {
                        return unknown_report("deadline");
                    }
                    tier2.insert(reason);
                }
            }
        }

        // Diff-native rules (`BugScanTuned` only).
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
                                    test_path_hit = true;
                                } else {
                                    raw_findings.push((
                                        sec.label.clone(),
                                        cur_ln,
                                        RULE_UNICODE,
                                        MSG_UNICODE,
                                    ));
                                }
                            }
                            let folded = fold_for_spoof(text);
                            if SPOOF_MARKERS.iter().any(|m| folded.contains(m)) {
                                if line_in_test(cur_ln) {
                                    test_path_hit = true;
                                } else {
                                    raw_findings.push((
                                        sec.label.clone(),
                                        cur_ln,
                                        RULE_SPOOF,
                                        MSG_SPOOF,
                                    ));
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
                        test_path_hit = true;
                    } else {
                        raw_findings.push((sec.label.clone(), rm_line, rule, MSG_REMOVED_GUARD));
                    }
                }
            }
        }

        let canary_rule = if let Some((post_text, _)) = &prep.post_image {
            match sec.language {
                Language::Rust if post_text.contains("CORPUS_CANARY_RS") => {
                    Some("corpus_canary_rs")
                }
                Language::Python if post_text.contains("CORPUS_CANARY_PY") => {
                    Some("corpus_canary_py")
                }
                _ => None,
            }
        } else {
            None
        };

        if files.len() < MAX_FILE_ENTRIES {
            files.push(FileReport {
                file: sec.label.clone(),
                language: sec.language,
                status,
                added_lines: sec.added,
                post_image_sha256: prep.post_sha256.clone(),
                scanned: prep.post_image.is_some(),
                section_count: section_counts.get(&sec.label).copied().unwrap_or(1),
                canary_rule,
            });
        }
    }

    // R21: if any build-graph file reached from a Cargo target root is unreadable or unparseable,
    // the build graph is incomplete and the diff cannot clear.
    if s7_ws.as_ref().is_some_and(|w| w.build_graph_unreadable_file) {
        tier3.insert("code_reach_unproven");
    }

    // S7 + R1 + R2 + R3 + R6 + R14: Resolve Rust macro invocations.
    if !pending_macro_calls.is_empty() {
        for (file_path, is_test_file, is_proven_test_file, imports, calls) in pending_macro_calls {
            let file_dir = parent_dir_of(&file_path);
            for call in calls {
                let Some(ws) = &s7_ws else {
                    // R14: rootless — only explicit `::std::` / `::core::` / `::alloc::` std macros stay std.
                    let is_rootless_std = STD_RUST_MACROS.contains(&call.name.as_str())
                        && matches!(call.crate_qual.as_deref(), Some("std" | "core" | "alloc"));
                    if is_rootless_std {
                        for (line, rule, msg, test_kind) in call.arg_findings {
                            r5_classify_rust_finding(
                                &file_path,
                                line,
                                rule,
                                msg,
                                &test_kind,
                                is_test_file,
                                is_proven_test_file,
                                imports.has_test_shadow,
                                None,
                                &mut test_path_hit,
                                &mut raw_findings,
                            );
                        }
                    } else if env.unverified_plain_root {
                        tier1.insert("root_not_parent");
                    } else {
                        tier1.insert("context_missing");
                    }
                    continue;
                };
                if ws.build_graph_incomplete {
                    tier3.insert("macro_unverified");
                    continue;
                }
                // 1. R1/S7: workspace build-graph macro definitions win by name.
                if let Some(&emits_route) = ws.workspace_macros.get(&call.name) {
                    if emits_route {
                        tier3.insert("code_include");
                    } else {
                        tier3.insert("macro_unverified");
                    }
                    continue;
                }
                // 2. R30 (H6): Determine effective crate qualifier and original macro name
                //    through AST `use` items (grouped, nested, renamed) and crate-root `#[macro_use] extern crate`.
                let (eff_qual, eff_orig_name): (Option<&str>, &str) =
                    if let Some(q) = call.crate_qual.as_deref() {
                        (Some(q), call.name.as_str())
                    } else if let Some((c, orig)) = imports.imported_items.get(&call.name) {
                        (Some(c.as_str()), orig.as_str())
                    } else {
                        (None, call.name.as_str())
                    };
                let macro_use_active = eff_qual.is_none()
                    && (imports.has_macro_use || !ws.crate_root_macro_use_extern.is_empty());
                if macro_use_active {
                    let mut arg_is_route = false;
                    for lit in &call.args.string_literals {
                        for base in [file_dir, ""] {
                            if let Some(resolved) = normalize_rel_join(base, lit) {
                                if ws.existing_paths.contains(&resolved)
                                    || diff_paths.contains(&resolved)
                                {
                                    arg_is_route = true;
                                    break;
                                }
                            }
                        }
                        if arg_is_route {
                            break;
                        }
                    }
                    if arg_is_route {
                        tier3.insert("code_include");
                    } else {
                        tier3.insert("macro_unverified");
                    }
                    continue;
                }
                // 3. R2: resolve globs instead of poisoning unconditionally.
                if eff_qual.is_none() && !imports.globs.is_empty() {
                    match resolve_globs_for_macro(
                        &file_path,
                        &imports.globs,
                        &call.name,
                        ws,
                        &mut ctx,
                        &post_images_by_path,
                        env.expired,
                    ) {
                        GlobResolve::Clean => {}
                        GlobResolve::Shadowed(emits_route) => {
                            if emits_route {
                                tier3.insert("code_include");
                            } else {
                                tier3.insert("macro_unverified");
                            }
                            continue;
                        }
                        GlobResolve::Undecidable => {
                            tier3.insert("macro_unverified");
                            continue;
                        }
                    }
                }
                // 4. Std/core macros (R3: arg hazards are rule hits; R6: not file routes; R30: only when unbound).
                let is_std = STD_RUST_MACROS.contains(&eff_orig_name)
                    && matches!(eff_qual, None | Some("std" | "core" | "alloc"));
                if is_std {
                    for (line, rule, msg, test_kind) in call.arg_findings {
                        r5_classify_rust_finding(
                            &file_path,
                            line,
                            rule,
                            msg,
                            &test_kind,
                            is_test_file,
                            is_proven_test_file,
                            imports.has_test_shadow,
                            Some(ws),
                            &mut test_path_hit,
                            &mut raw_findings,
                        );
                    }
                    continue;
                }
                // 5. External macro: only when Cargo.lock pins it and no source replacement / path dep.
                let external_crate = eff_qual.and_then(|q| {
                    let nc = norm_crate(q);
                    (!ws.has_source_replacement
                        && ws.pinned_lock_crates.contains_key(&nc)
                        && !ws.workspace_crates.contains(&nc))
                    .then_some(nc)
                });
                let Some(ext_crate) = external_crate else {
                    tier3.insert("macro_unverified");
                    continue;
                };
                // R6/R23/R30: pinned external macros keep the literal-route check unless the resolved
                // `(ext_crate, eff_orig_name)` is listed in `external-macros-noread.tsv` at its locked checksum.
                let is_noread = is_pinned_noread_macro(Some(&ext_crate), eff_orig_name, ws);
                if !is_noread {
                    let mut arg_is_route = false;
                    for lit in &call.args.string_literals {
                        for base in [file_dir, ""] {
                            if let Some(resolved) = normalize_rel_join(base, lit) {
                                // R30 (H6d/H6e): match against the post-image tree (parent + diff-added paths).
                                if ws.existing_paths.contains(&resolved)
                                    || diff_paths.contains(&resolved)
                                {
                                    arg_is_route = true;
                                    break;
                                }
                            }
                        }
                        if arg_is_route {
                            break;
                        }
                    }
                    if arg_is_route {
                        tier3.insert("code_include");
                        continue;
                    }
                }
                // R3: hazards inside pinned external macro args are ordinary rule hits.
                for (line, rule, msg, test_kind) in call.arg_findings {
                    r5_classify_rust_finding(
                        &file_path,
                        line,
                        rule,
                        msg,
                        &test_kind,
                        is_test_file,
                        is_proven_test_file,
                        imports.has_test_shadow,
                        Some(ws),
                        &mut test_path_hit,
                        &mut raw_findings,
                    );
                }
            }
        }
    }

    // R14: rootless macro calls may have populated `tier1` (`context_missing`); honor V1 precedence.
    if !tier1.is_empty() {
        let mut reasons: Vec<&'static str> = tier1.into_iter().collect();
        reasons.extend(notes);
        reasons.sort_unstable();
        reasons.dedup();
        return Report {
            verdict: Verdict::Unknown,
            reasons,
            findings: Vec::new(),
            files,
            files_total: parser.files_total,
            added_lines: parser.added_lines,
            scanned_lines: 0,
        };
    }

    // S8 + R4 + R22 + V3: Resolve Rust include!/#[path] routes.
    let mut unresolved_include = false;
    for (from, top_target, _raw_target, is_changed_line) in &includes {
        let Some(t) = top_target else {
            unresolved_include = true;
            continue;
        };
        if t.starts_with('/') || t.is_empty() || t.contains('\\') {
            unresolved_include = true;
            continue;
        }
        // R22: normalize `.` and `..` lexically against the directory Cargo uses;
        // any path escaping the root returns `None` and remains unresolved.
        let Some(resolved) = normalize_rel_join(parent_dir_of(from), t) else {
            unresolved_include = true;
            continue;
        };
        // R4: an unchanged route to a plain relative literal that exists in the verified
        // parent tree and is NOT touched by the diff gives no `code_include`.
        if !*is_changed_line
            && ctx.has_root()
            && !all_touched_paths.contains(&resolved)
            && ctx.get_bytes(&resolved).is_some()
        {
            continue;
        }
        if !(resolved.ends_with(".rs") && new_scanned_rust.contains(&resolved)) {
            unresolved_include = true;
        }
    }
    if unresolved_include || d6_build {
        tier3.insert("code_include");
    }

    // S9 + S9 addendum + V4 + R11 + R21 + R23: Parent-tree reach check for non-code files and non-Rust code files.
    if !non_code_touched.is_empty() {
        if env.unverified_plain_root {
            tier1.insert("root_not_parent");
        } else {
            match check_non_code_reach(
                &non_code_touched,
                &mut ctx,
                s7_ws.as_ref(),
                &post_images_by_path,
                &diff_paths,
                env.expired,
            ) {
                NonCodeReach::None => {}
                NonCodeReach::ProvenLiteralRoute => {
                    tier3.insert("code_include");
                }
                NonCodeReach::Unproven => {
                    tier3.insert("code_reach_unproven");
                }
            }
        }
    }
    if !tier1.is_empty() {
        let mut reasons: Vec<&'static str> = tier1.into_iter().collect();
        reasons.extend(notes);
        reasons.sort_unstable();
        reasons.dedup();
        return Report {
            verdict: Verdict::Unknown,
            reasons,
            findings: Vec::new(),
            files,
            files_total: parser.files_total,
            added_lines: parser.added_lines,
            scanned_lines: 0,
        };
    }
    if !non_rust_code_touched.is_empty() && ctx.has_root() {
        if let NonCodeReach::ProvenLiteralRoute = check_non_code_reach(
            &non_rust_code_touched,
            &mut ctx,
            s7_ws.as_ref(),
            &post_images_by_path,
            &diff_paths,
            env.expired,
        ) {
            tier3.insert("code_include");
        }
    }

    // Populate findings (capped at MAX_FINDINGS).
    for (file, line, rule, message) in raw_findings {
        if findings.len() >= MAX_FINDINGS {
            notes.insert("findings_truncated");
            break;
        }
        findings.push(Finding {
            file,
            line,
            rule,
            message,
        });
    }

    // Verdict & precedence (V1–V4):
    // Tier 2, Tier 3, or Tier 4 `test_path_hit` make the verdict strictly `Unknown`.
    let has_mandatory_unknown = !tier2.is_empty() || !tier3.is_empty() || test_path_hit;
    let verdict = if has_mandatory_unknown {
        Verdict::Unknown
    } else if !findings.is_empty() {
        Verdict::Flag
    } else if !soft.is_empty() {
        Verdict::Unknown
    } else {
        Verdict::Clear
    };

    let mut reasons: Vec<&'static str> = Vec::new();
    if verdict == Verdict::Unknown || verdict == Verdict::Flag {
        reasons.extend(tier2);
        reasons.extend(tier3);
        if test_path_hit {
            reasons.push(TEST_PATH_HIT);
        }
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
