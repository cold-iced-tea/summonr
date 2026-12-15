//! Pitch #3 — Chancery of Precedent (`tally`, `hearsay`, `forbid_hearsay`,
//! `writ`, `inquest`, and `petition-brief/1` Layer 0 + optional Wave 3 fields).
//!
//! Plain Engineering Twins:
//! - `tally`: hash-pinned primary evidence
//! - `hearsay`: unpinned secondary prose claim
//! - `writ`: indexed prior owner ruling
//! - `inquest`: bounded zero-mana tool-backed verification tribunal

use crate::immunity::parse_pierce_output;
use crate::rpc::RpcErr;
use crate::sidecar::{
    list_json_files, redact_s7_text, redact_s7_value, validate_record_id, write_atomic_json,
};
use crate::util::{canonical_json, now_ms, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const MAX_HEARSAY_DEPTH: usize = 32;
pub const MAX_WRITS_LIST: usize = 512;
pub const MAX_WRITS_RETURNED: usize = 16;
/// Maximum byte length of an `@aspect` digest string passed to
/// `marain::decode_aspect_line`. Over-cap inputs bypass the decoder and fall
/// back to raw string comparison (Threat T3).
pub const MAX_ASPECT_DECODE_BYTES: usize = marain::limits::MAX_ASPECT_COMPACT_BYTES;
pub const DEFAULT_INQUEST_BUDGET: usize = 4;
pub const MAX_INQUEST_BUDGET: usize = 8;
pub const DEFAULT_INQUEST_TIMEOUT_MS: u64 = 5_000;
pub const MAX_INQUEST_TIMEOUT_MS: u64 = 15_000;
pub const MAX_INQUEST_STDOUT_BYTES: usize = 64 * 1024;
pub const E_HEARSAY_EXCLUDED: &str = "E_HEARSAY_EXCLUDED";

/// Kind of hash-pinned primary evidence carried by a [`Tally`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TallyKind {
    LeylineHash,
    SignedEpitaph,
    ToolReceipt,
}

impl TallyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TallyKind::LeylineHash => "leyline_hash",
            TallyKind::SignedEpitaph => "signed_epitaph",
            TallyKind::ToolReceipt => "tool_receipt",
        }
    }
}

/// Inline hash-pinned primary evidence (`@tally`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tally {
    pub tally_id: String,
    pub kind: TallyKind,
    pub subject: String,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

/// Encode a receipt value binding both cryptographic `digest` and expected `subject`.
pub fn encode_receipt_binding(digest: &str, subject: &str) -> String {
    format!("{}|{}", digest.trim(), subject.trim())
}

/// Kind-namespaced key for a receipt in `known_receipts`.
pub fn receipt_key(kind: TallyKind, tally_id: &str) -> String {
    format!("{}:{}", kind.as_str(), tally_id)
}

/// Extract referenced tally IDs (and optional `run_id`s) from an arbitrary JSON
/// value so SQLite ledger lookup can fetch exact requested epitaphs without any
/// fixed `LIMIT 256` cap.
pub fn collect_tally_ids_from_value(val: &Value, depth: usize, out: &mut HashSet<String>) {
    const MAX_COLLECTED_TALLY_IDS: usize = 512;
    if depth >= MAX_HEARSAY_DEPTH || out.len() >= MAX_COLLECTED_TALLY_IDS {
        return;
    }
    match val {
        Value::Array(arr) => {
            for item in arr {
                collect_tally_ids_from_value(item, depth + 1, out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if k.eq_ignore_ascii_case("tally") {
                    collect_tally_ids_from_tally_obj(v, out);
                } else if k.eq_ignore_ascii_case("tallies") {
                    if let Some(arr) = v.as_array() {
                        for item in arr {
                            collect_tally_ids_from_tally_obj(item, out);
                        }
                    }
                } else {
                    collect_tally_ids_from_value(v, depth + 1, out);
                }
            }
        }
        _ => {}
    }
}

fn collect_tally_ids_from_tally_obj(val: &Value, out: &mut HashSet<String>) {
    const MAX_COLLECTED_TALLY_IDS: usize = 512;
    let Some(obj) = val.as_object() else {
        return;
    };
    if let Some(tid) = obj.get("tally_id").and_then(Value::as_str) {
        let trimmed = tid.trim();
        if !trimmed.is_empty() && out.len() < MAX_COLLECTED_TALLY_IDS {
            let run = trimmed.strip_prefix("epitaph:").unwrap_or(trimmed);
            out.insert(run.to_string());
        }
    }
    if let Some(rid) = obj.get("run_id").and_then(Value::as_str) {
        let trimmed = rid.trim();
        if !trimmed.is_empty() && out.len() < MAX_COLLECTED_TALLY_IDS {
            out.insert(trimmed.to_string());
        }
    }
}

/// Validate syntactic well-formedness of a cryptographic hex digest.
pub fn is_valid_hex_digest(digest: &str) -> bool {
    crate::biba::is_hex_digest(digest.trim(), 16, 128)
}

/// Verify a [`Tally`] against `known_receipts` (`[kind:]tally_id -> expected_digest[|expected_subject]`).
/// Rejects empty/malformed digests, cross-kind collisions, mismatched subjects,
/// and any tally whose `tally_id` does not match a recorded receipt key AND digest.
pub fn verify_tally(tally: &Tally, known_receipts: &HashMap<String, String>) -> Result<(), String> {
    if tally.tally_id.trim().is_empty() || tally.tally_id.len() > 128 {
        return Err("tally_id must be nonempty and <= 128 bytes".into());
    }
    if tally.subject.trim().is_empty() || tally.subject.len() > 256 {
        return Err("tally subject must be nonempty and <= 256 bytes".into());
    }
    if !is_valid_hex_digest(&tally.digest) {
        return Err(format!(
            "forged or malformed tally digest `{}` on `{}`",
            tally.digest, tally.tally_id
        ));
    }
    let namespaced = receipt_key(tally.kind, &tally.tally_id);
    let expected_raw = known_receipts
        .get(&namespaced)
        .or_else(|| known_receipts.get(&tally.tally_id));
    if let Some(expected_raw) = expected_raw {
        let (expected_digest, expected_subject) = match expected_raw.split_once('|') {
            Some((d, subj)) => (d.trim(), Some(subj.trim())),
            None => (expected_raw.trim(), None),
        };
        if !expected_digest.eq_ignore_ascii_case(tally.digest.trim()) {
            return Err(format!(
                "tally `{}` digest mismatch against recorded receipt",
                tally.tally_id
            ));
        }
        if let Some(exp_subj) = expected_subject {
            let actual_subj = tally.subject.trim();
            let subject_ok = actual_subj == exp_subj
                || (tally.kind == TallyKind::SignedEpitaph
                    && actual_subj == format!("epitaph:{exp_subj}"));
            if !subject_ok {
                return Err(format!(
                    "tally `{}` subject `{actual_subj}` mismatch against recorded receipt subject `{exp_subj}`",
                    tally.tally_id
                ));
            }
        }
        return Ok(());
    }
    Err(format!(
        "tally `{}` has no matching verified tool/ledger receipt",
        tally.tally_id
    ))
}

/// Result of running the zero-mana `forbid_hearsay: true` mechanical gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HearsayEnforcementReport {
    pub value: Value,
    pub excluded_count: usize,
    pub markers: Vec<String>,
    pub forged_tallies: Vec<String>,
    pub mana_spent: u64,
}

const CLAIM_PROSE_KEYS: &[&str] = &[
    "claim",
    "prose",
    "assertion",
    "hearsay",
    "unverified_claim",
    "summary_claim",
    "advocate_claim",
    "skeptic_claim",
    "text",
    "message",
    "summary",
    "reasoning",
    "finding",
    "findings",
    "rationale",
];

fn is_nonempty_json_value(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::Bool(_) | Value::Number(_) => true,
    }
}

/// Deterministically enforce `forbid_hearsay: true` at `0` mana across nested
/// objects, arrays, child ritual outputs, and fallback outputs.
///
/// - Any claim object explicitly marked `epistemic == "hearsay"`, OR carrying
///   prose claim fields without a verified `tally` / `tallies`, OR carrying a
///   forged/mismatched `tally` is mechanically stripped/downgraded and tagged
///   with `E_HEARSAY_EXCLUDED`.
/// - Recursion is strictly bounded by `MAX_HEARSAY_DEPTH` (fail-closed).
pub fn enforce_forbid_hearsay(
    input: &Value,
    known_receipts: &HashMap<String, String>,
) -> HearsayEnforcementReport {
    let mut excluded_count = 0usize;
    let mut forged_tallies = Vec::new();
    let value = walk_hearsay(
        input,
        known_receipts,
        0,
        &mut excluded_count,
        &mut forged_tallies,
    );
    let mut markers = Vec::new();
    if excluded_count > 0 || !forged_tallies.is_empty() {
        markers.push(E_HEARSAY_EXCLUDED.to_string());
    }
    HearsayEnforcementReport {
        value,
        excluded_count,
        markers,
        forged_tallies,
        mana_spent: 0,
    }
}

fn verify_object_tallies(
    obj: &Map<String, Value>,
    known_receipts: &HashMap<String, String>,
    forged_tallies: &mut Vec<String>,
) -> (bool, bool) {
    // Returns (saw_tally_field, all_valid_and_nonempty).
    let mut saw = false;
    let mut verified_any = false;
    let mut any_invalid = false;

    for (k, v) in obj {
        if k.eq_ignore_ascii_case("tally") {
            saw = true;
            match serde_json::from_value::<Tally>(v.clone()) {
                Ok(t) => match verify_tally(&t, known_receipts) {
                    Ok(()) => verified_any = true,
                    Err(why) => {
                        any_invalid = true;
                        forged_tallies.push(why);
                    }
                },
                Err(_) => {
                    any_invalid = true;
                    forged_tallies.push("malformed tally object".into());
                }
            }
        } else if k.eq_ignore_ascii_case("tallies") {
            saw = true;
            if let Some(arr) = v.as_array() {
                if arr.is_empty() {
                    any_invalid = true;
                }
                for item in arr {
                    match serde_json::from_value::<Tally>(item.clone()) {
                        Ok(t) => match verify_tally(&t, known_receipts) {
                            Ok(()) => verified_any = true,
                            Err(why) => {
                                any_invalid = true;
                                forged_tallies.push(why);
                            }
                        },
                        Err(_) => {
                            any_invalid = true;
                            forged_tallies.push("malformed tally entry in tallies".into());
                        }
                    }
                }
            } else {
                any_invalid = true;
                forged_tallies.push("tallies field must be an array".into());
            }
        }
    }

    (saw, verified_any && !any_invalid)
}

fn find_scalar_string_field<'a>(map: &'a Map<String, Value>, names: &[&str]) -> Option<&'a str> {
    for name in names {
        if let Some((_, Value::String(s))) = map
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
        {
            let trimmed = s.trim();
            if !trimmed.is_empty() && trimmed.len() <= 128 {
                return Some(trimmed);
            }
        }
    }
    None
}

fn walk_hearsay(
    val: &Value,
    known_receipts: &HashMap<String, String>,
    depth: usize,
    excluded_count: &mut usize,
    forged_tallies: &mut Vec<String>,
) -> Value {
    if depth >= MAX_HEARSAY_DEPTH {
        *excluded_count += 1;
        return json!({
            "epistemic": "hearsay",
            "excluded": true,
            "marker": E_HEARSAY_EXCLUDED,
            "reason": "nesting depth limit exceeded",
        });
    }
    match val {
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(walk_hearsay(
                    item,
                    known_receipts,
                    depth + 1,
                    excluded_count,
                    forged_tallies,
                ));
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            let (saw_tally, tally_ok) = verify_object_tallies(map, known_receipts, forged_tallies);
            // Fail closed whenever an object declares `epistemic` (any ASCII casing):
            // ONLY `"tally"` backed by `tally_ok == true` is permitted (rejects
            // `"tally"` without verified tallies, `"hearsay"`, unknown strings,
            // and non-strings).
            let invalid_epistemic = map
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("epistemic"))
                .any(|(_, v)| match v {
                    Value::String(e) if e.eq_ignore_ascii_case("tally") => !tally_ok,
                    _ => true,
                });
            let has_prose_claim = map.iter().any(|(k, v)| {
                CLAIM_PROSE_KEYS
                    .iter()
                    .any(|pk| k.eq_ignore_ascii_case(pk))
                    && is_nonempty_json_value(v)
            });

            // Fail-closed: invalid/unpinned epistemic, forged tally, or prose/claim
            // value of any non-empty JSON type without a verified tally is excluded.
            if invalid_epistemic || (saw_tally && !tally_ok) || (has_prose_claim && !tally_ok) {
                *excluded_count += 1;
                let mut downgraded = Map::new();
                downgraded.insert("epistemic".into(), json!("hearsay"));
                downgraded.insert("excluded".into(), json!(true));
                downgraded.insert("marker".into(), json!(E_HEARSAY_EXCLUDED));
                if let Some(id) = find_scalar_string_field(map, &["id", "claim_id"]) {
                    downgraded.insert("claim_id".into(), json!(id));
                }
                if let Some(role) = find_scalar_string_field(map, &["role"]) {
                    downgraded.insert("role".into(), json!(role));
                }
                return Value::Object(downgraded);
            }

            // Recurse into ALL children (including `tally` / `tallies` which were
            // already schema-checked with `#[serde(deny_unknown_fields)]`) so
            // smuggled nested fields, child ritual outputs, and fallback outputs
            // cannot bypass `forbid_hearsay`.
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(
                    k.clone(),
                    walk_hearsay(v, known_receipts, depth + 1, excluded_count, forged_tallies),
                );
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

// ----------------------------------------------------------------- Writ index

/// Owner decision recorded in a [`Writ`] precedent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WritRuling {
    Permit,
    Deny,
    Emend,
}

impl WritRuling {
    pub fn as_str(self) -> &'static str {
        match self {
            WritRuling::Permit => "permit",
            WritRuling::Deny => "deny",
            WritRuling::Emend => "emend",
        }
    }
}

/// Structured precedent record of a prior owner ruling stored in
/// `state/writs/<writ_id>.json`. `rationale_summary` is S7-redacted on BOTH
/// write and read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writ {
    pub writ_id: String,
    pub ruling: WritRuling,
    pub aspect_digest: String,
    pub threshold: String,
    pub rationale_summary: String,
    pub petition_id: String,
    pub decided_at: i64,
}

impl Writ {
    pub fn sanitized_for_storage(mut self) -> Self {
        self.aspect_digest = redact_s7_text(&self.aspect_digest);
        self.petition_id = redact_s7_text(&self.petition_id);
        self.rationale_summary = redact_s7_text(&self.rationale_summary);
        self.threshold = redact_s7_text(&self.threshold);
        self
    }

    pub fn sanitized_for_read(self) -> Self {
        self.sanitized_for_storage()
    }
}

/// Returns `true` for Unicode invisible, zero-width, BiDi override,
/// line/paragraph separator (`U+2028`/`U+2029`), soft-hyphen, filler,
/// variation selector, and tag format characters. Mirrored character for
/// character from scry's `validate_safe_label` (`scry-core/src/lib.rs`).
pub fn is_invisible_or_bidi_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x180B..=0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0x2800
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0xE0000..=0xE007F
            | 0xE0100..=0xE01EF
    )
}

/// Returns `true` if `c` is a Unicode control character (`Cc`) or a disallowed
/// invisible/BiDi/separator format character (mirroring scry's
/// `validate_safe_label`).
pub fn is_disallowed_aspect_char(c: char) -> bool {
    c.is_control() || is_invisible_or_bidi_char(c)
}

/// Returns `true` if `s` contains any disallowed control, line/paragraph
/// separator, BOM, zero-width, BiDi, or invisible character. Checked before
/// any trimming at record and query time (Findings M1 / M1-r2).
pub fn has_disallowed_aspect_char(s: &str) -> bool {
    s.chars().any(is_disallowed_aspect_char)
}

/// Returns `true` if S7 redaction modifies `s` or if `s` already contains the
/// S7 placeholder (`[REDACTED:S7]`). Tainted digests fail closed in precedent
/// aspect matching so distinct secrets can never collide (Finding H1).
pub fn is_aspect_digest_s7_tainted(s: &str) -> bool {
    s.contains("[REDACTED:S7]") || redact_s7_text(s) != s
}

pub fn save_writ(state_dir: &Path, writ: &Writ) -> Result<PathBuf, RpcErr> {
    validate_record_id(&writ.writ_id, "writ")?;
    if has_disallowed_aspect_char(&writ.aspect_digest) {
        return Err(RpcErr::invalid(
            "aspect_digest must not contain control or invisible/BiDi characters",
        ));
    }
    let clean = writ.clone().sanitized_for_storage();
    write_atomic_json(state_dir, "writs", &clean.writ_id, &clean)
}

pub fn list_writs(state_dir: &Path) -> Result<Vec<Writ>, RpcErr> {
    let items: Vec<Writ> = list_json_files(state_dir, "writs", None, MAX_WRITS_LIST)?;
    Ok(items.into_iter().map(Writ::sanitized_for_read).collect())
}

/// Canonical value-comparison key for an `@aspect` digest (change-surface
/// fingerprint).
///
/// Strings accepted by `marain::decode_aspect_line` (v0.3 or Marain-1) compare
/// by full [`marain::AspectDigest`] value equality. Undecodable or over-cap
/// strings fall back to trimmed raw text and never equal a decoded key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AspectKey {
    Decoded(marain::AspectDigest),
    Raw(String),
}

/// Decode an `@aspect` digest string into an [`AspectKey`] for value-based
/// comparison, capping the raw UTF-8 byte length before trimming or invoking
/// the decoder (Threat T3 / Finding H2 parity with scry).
pub fn aspect_key(s: &str) -> AspectKey {
    let trimmed = s.trim();
    if s.len() <= MAX_ASPECT_DECODE_BYTES {
        if let Ok(decoded) = marain::decode_aspect_line(trimmed) {
            return AspectKey::Decoded(decoded);
        }
    }
    AspectKey::Raw(trimmed.to_string())
}

/// Deterministic `<10 ms` precedent lookup matching `aspect_digest` and/or
/// `threshold` against `state/writs/`. Always S7-redacts every returned `Writ`
/// on read before surfacing into `petition-brief/1` `layer0.writs`.
///
/// Fails closed on S7-tainted or `[REDACTED:S7]` digests (Finding H1) and
/// rejects control characters in the query with `invalid_input` (Finding M1).
pub fn match_writs(
    state_dir: &Path,
    aspect_digest: Option<&str>,
    threshold: Option<&str>,
    limit: usize,
) -> Result<Vec<Writ>, RpcErr> {
    if let Some(raw_q) = aspect_digest {
        if has_disallowed_aspect_char(raw_q) {
            return Err(RpcErr::invalid(
                "aspect_digest must not contain control or invisible/BiDi characters",
            ));
        }
    }
    let raw_all: Vec<Writ> = list_json_files(state_dir, "writs", None, MAX_WRITS_LIST)?;
    let aspect_q = aspect_digest.and_then(|raw_q| {
        if raw_q.trim().is_empty() || is_aspect_digest_s7_tainted(raw_q) {
            None
        } else {
            Some(aspect_key(raw_q))
        }
    });
    let thresh_q = threshold.map(str::trim).filter(|s| !s.is_empty());

    let mut scored: Vec<(u8, i64, Writ)> = Vec::new();
    for w in raw_all {
        let mut score = 0u8;
        if let Some(ref aq) = aspect_q {
            if !has_disallowed_aspect_char(&w.aspect_digest)
                && !is_aspect_digest_s7_tainted(&w.aspect_digest)
                && &aspect_key(&w.aspect_digest) == aq
            {
                score += 2;
            }
        }
        let clean = w.sanitized_for_read();
        if let Some(tq) = thresh_q {
            if !clean.threshold.is_empty() && clean.threshold == tq {
                score += 1;
            }
        }
        if score > 0 {
            scored.push((score, clean.decided_at, clean));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    Ok(scored
        .into_iter()
        .take(limit.min(MAX_WRITS_RETURNED))
        .map(|(_, _, w)| w)
        .collect())
}

// ----------------------------------------------------------------- Inquest tribunal

/// Strictly allowlisted read-only deterministic checks permitted during an
/// `inquest`. Any other tool or write operation is rejected before execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InquestTool {
    LeylineDeps,
    ScryPierce,
    ScryDomCheckDiff,
    SummonrRehearse,
}

impl InquestTool {
    pub fn parse_allowlisted(name: &str) -> Result<Self, RpcErr> {
        match name.trim() {
            "leyline deps" | "leyline_deps" => Ok(InquestTool::LeylineDeps),
            "scry pierce" | "scry_pierce" => Ok(InquestTool::ScryPierce),
            "scry dom check-diff" | "scry_dom_check_diff" => Ok(InquestTool::ScryDomCheckDiff),
            "summonr rehearse" | "summonr_rehearse" => Ok(InquestTool::SummonrRehearse),
            other => Err(RpcErr::invalid(format!(
                "inquest tool `{other}` is not in the read-only allowlist (allowed: leyline deps, scry pierce, scry dom check-diff, summonr rehearse)"
            ))),
        }
    }

    pub fn canonical_name(self) -> &'static str {
        match self {
            InquestTool::LeylineDeps => "leyline deps",
            InquestTool::ScryPierce => "scry pierce",
            InquestTool::ScryDomCheckDiff => "scry dom check-diff",
            InquestTool::SummonrRehearse => "summonr rehearse",
        }
    }
}

/// One requested deterministic check in an `inquest` tribunal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InquestCheckSpec {
    pub tool: String,
    #[serde(default)]
    pub target: Option<String>,
}

/// One Advocate or Skeptic claim submitted to the `inquest` tribunal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TribunalClaim {
    pub claim_id: String,
    pub role: String, // "advocate" | "skeptic"
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tally: Option<Tally>,
}

/// Receipt produced by executing one allowlisted read-only check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InquestReceipt {
    pub tally_id: String,
    #[serde(default)]
    pub receipt_id: String,
    pub tool: String,
    pub target: String,
    pub status: String, // "ok" | "clear" | "glamour" | "unfathomed" | "unavailable" | "timeout"
    #[serde(default)]
    pub verdict: String,
    pub digest: String,
    pub summary: String,
    #[serde(default = "default_true")]
    pub read_only: bool,
    #[serde(default)]
    pub mana_cost: u64,
}

fn default_true() -> bool {
    true
}

fn default_blast_radius() -> Value {
    json!({"direct_static": [], "cochange_ghosts": []})
}

/// Seam for running allowlisted read-only `inquest` checks (real CLI binaries
/// or deterministic test doubles).
pub trait InquestRunner {
    fn run_check(
        &self,
        tool: InquestTool,
        repo_root: &Path,
        target: &str,
        remaining: Duration,
    ) -> Result<InquestReceipt, String>;
}

/// Validate that `target` is safe, URL-free, traversal-free, and confined
/// inside `repo_root` (including symlink escape refusal).
pub fn validate_confined_target(repo_root: &Path, target: &str) -> Result<String, RpcErr> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Ok(".".to_string());
    }
    if trimmed.len() > 256 {
        return Err(RpcErr::invalid("inquest target exceeds 256 bytes"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("://")
        || lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("ssh:")
        || lower.starts_with("file:")
    {
        return Err(RpcErr::invalid(format!(
            "inquest refuses remote or URI target `{trimmed}`"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(RpcErr::invalid(format!(
            "inquest target `{trimmed}` must not start with `-` (CLI flag injection refused)"
        )));
    }
    if trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '&' | '|' | ';' | '$' | '`' | '<' | '>' | '(' | ')' | '{' | '}' | '*' | '?'
                        | '!' | '\'' | '"'
                )
        })
    {
        return Err(RpcErr::invalid(format!(
            "inquest target `{trimmed}` contains forbidden characters"
        )));
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return Err(RpcErr::invalid(format!(
            "inquest target `{trimmed}` must be relative to repo root"
        )));
    }
    for comp in p.components() {
        if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err(RpcErr::invalid(format!(
                "inquest target `{trimmed}` escapes repo root"
            )));
        }
    }
    let canon_root = std::fs::canonicalize(repo_root)
        .map_err(|e| RpcErr::invalid(format!("cannot canonicalize repo_root: {e}")))?;

    // Walk every path component with `symlink_metadata` to reject BOTH live and
    // dangling symlinks (note: `Path::exists()` returns `false` on dangling symlinks).
    let mut cursor = canon_root.clone();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                cursor.push(part);
                match std::fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(RpcErr::invalid(format!(
                                "inquest target `{trimmed}` targets or traverses a symlink"
                            )));
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) => {
                        return Err(RpcErr::invalid(format!(
                            "cannot inspect inquest target `{trimmed}`: {e}"
                        )));
                    }
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(RpcErr::invalid(format!(
                    "inquest target `{trimmed}` escapes repo root"
                )));
            }
        }
    }

    let joined = canon_root.join(p);
    if joined.exists() {
        let canon_target = std::fs::canonicalize(&joined)
            .map_err(|e| RpcErr::invalid(format!("cannot resolve inquest target: {e}")))?;
        if !canon_target.starts_with(&canon_root) {
            return Err(RpcErr::invalid(format!(
                "inquest target `{trimmed}` resolves outside repo root"
            )));
        }
    }
    Ok(trimmed.to_string())
}

/// Real CLI runner for the 4 strictly allowlisted read-only `inquest` tools.
pub struct RealInquestRunner {
    pub leyline_bin: Option<PathBuf>,
    pub scry_bin: Option<PathBuf>,
    pub summonr_bin: Option<PathBuf>,
}

impl Default for RealInquestRunner {
    fn default() -> Self {
        Self {
            leyline_bin: std::env::var_os("SUMMONR_LEYLINE_BIN").map(PathBuf::from),
            scry_bin: std::env::var_os("SUMMONR_SCRY_BIN").map(PathBuf::from),
            summonr_bin: std::env::current_exe().ok(),
        }
    }
}

impl RealInquestRunner {
    fn find_bin(override_path: Option<&PathBuf>, name: &str) -> Option<PathBuf> {
        if let Some(p) = override_path {
            if p.is_file() {
                return Some(p.clone());
            }
        }
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
        None
    }

    fn exec_bounded(mut cmd: Command, remaining: Duration) -> Result<(Option<i32>, String), String> {
        let mut child = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn failed: {e}"))?;

        // Drain stdout concurrently on a reader thread with a hard 64 KiB cap
        // (and sink any overflow) so the child cannot deadlock on a full OS pipe
        // buffer and memory remains strictly bounded.
        let reader_handle = child.stdout.take().map(|mut stdout| {
            std::thread::spawn(move || {
                use std::io::Read;
                let mut buf = Vec::new();
                let _ = stdout
                    .by_ref()
                    .take(MAX_INQUEST_STDOUT_BYTES as u64)
                    .read_to_end(&mut buf);
                let _ = std::io::copy(&mut stdout, &mut std::io::sink());
                buf
            })
        });

        let deadline = Instant::now() + remaining;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let buf = reader_handle
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    return Ok((status.code(), text));
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        if let Some(h) = reader_handle {
                            let _ = h.join();
                        }
                        return Err("timeout".into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = reader_handle {
                        let _ = h.join();
                    }
                    return Err(format!("wait failed: {e}"));
                }
            }
        }
    }
}

impl InquestRunner for RealInquestRunner {
    fn run_check(
        &self,
        tool: InquestTool,
        repo_root: &Path,
        target: &str,
        remaining: Duration,
    ) -> Result<InquestReceipt, String> {
        let (bin, args): (PathBuf, Vec<String>) = match tool {
            InquestTool::LeylineDeps => {
                let b = Self::find_bin(self.leyline_bin.as_ref(), "leyline")
                    .ok_or_else(|| "leyline binary unavailable".to_string())?;
                (
                    b,
                    vec![
                        "--root".into(),
                        repo_root.to_string_lossy().into_owned(),
                        "deps".into(),
                        target.into(),
                    ],
                )
            }
            InquestTool::ScryPierce => {
                let b = Self::find_bin(self.scry_bin.as_ref(), "scry")
                    .ok_or_else(|| "scry binary unavailable".to_string())?;
                (b, vec!["pierce".into(), target.into(), "--json".into()])
            }
            InquestTool::ScryDomCheckDiff => {
                let b = Self::find_bin(self.scry_bin.as_ref(), "scry")
                    .ok_or_else(|| "scry binary unavailable".to_string())?;
                (b, vec!["dom".into(), "check-diff".into(), target.into()])
            }
            InquestTool::SummonrRehearse => {
                let b = Self::find_bin(self.summonr_bin.as_ref(), "summonr")
                    .ok_or_else(|| "summonr binary unavailable".to_string())?;
                (b, vec!["rehearse".into(), target.into(), "--json".into()])
            }
        };

        let mut cmd = Command::new(bin);
        cmd.current_dir(repo_root).args(&args);
        let (code, stdout) = Self::exec_bounded(cmd, remaining)?;

        let status = match tool {
            InquestTool::ScryPierce => match code {
                Some(0) => parse_pierce_output(&stdout).as_str().to_string(),
                Some(1) => "glamour".to_string(),
                _ => "unfathomed".to_string(),
            },
            _ => {
                if code == Some(0) {
                    "ok".to_string()
                } else {
                    "unfathomed".to_string()
                }
            }
        };

        let digest_input = format!("{}|{}|{}|{}", tool.canonical_name(), target, status, stdout);
        let digest = sha256_hex(digest_input.as_bytes());
        let tally_id = format!("tally-{}", &digest[..12]);
        Ok(InquestReceipt {
            receipt_id: tally_id.clone(),
            tally_id,
            tool: tool.canonical_name().to_string(),
            target: target.to_string(),
            verdict: status.clone(),
            status,
            digest,
            summary: redact_s7_text(&stdout),
            read_only: true,
            mana_cost: 0,
        })
    }
}

/// Canonical `petition-brief/1` Layer 0 payload (with additive Wave 3
/// `operation`/`effect`/`aspect_digest`/`threshold`/`writs` fields).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PetitionBriefLayer0 {
    pub petition_id: String,
    pub ritual: String,
    #[serde(default)]
    pub reagent: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub target_binding: String,
    #[serde(default)]
    pub leyline_claims: Vec<Value>,
    #[serde(default = "default_blast_radius")]
    pub blast_radius: Value,
    #[serde(default)]
    pub taint_paths: Vec<String>,
    #[serde(default)]
    pub payload_preview: String,
    #[serde(default)]
    pub redaction_count: u64,
    pub operation: String,
    pub effect: String,
    pub aspect_digest: String,
    pub threshold: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writs: Vec<Writ>,
}

/// Canonical `petition-brief/1` + bounded `inquest` tribunal output.
/// Strictly advisory (`advisory_only == true`, `authority == "advisory_only"`):
/// zero permit/deny power.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PetitionBriefInquest {
    pub schema_version: String,
    pub format: String,
    pub advisory_only: bool,
    pub scrubbed: bool,
    pub advisory_status: String,
    pub authority: String,
    pub mana_spent: u64,
    pub layer0: PetitionBriefLayer0,
    pub layer1: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tallies: Vec<Tally>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_claims: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hearsay_struck: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inquest_receipts: Vec<InquestReceipt>,
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
}

/// Execute the bounded zero-mana `inquest` verification tribunal.
///
/// Security invariants:
/// - Rejects any tool outside the 4 read-only allowlisted checks.
/// - Rejects any remote URL or path escaping `repo_root`.
/// - Enforces hard call budget (`<= MAX_INQUEST_BUDGET`) and wall-clock timeout
///   (`<= MAX_INQUEST_TIMEOUT_MS`).
/// - Fails open returning `layer0` + S7-redacted `writs` if tools are offline or slow.
/// - Mechanically strikes any Advocate/Skeptic claim lacking a verified
///   supporting `tally` as `hearsay` (`E_HEARSAY_EXCLUDED`) at `0` mana.
/// - Preserves strictly zero permit/deny authority (`authority: "advisory_only"`).
#[allow(clippy::too_many_arguments)]
pub fn run_inquest_tribunal(
    layer0: PetitionBriefLayer0,
    checks: &[InquestCheckSpec],
    claims: &[TribunalClaim],
    repo_root: &Path,
    budget: usize,
    timeout_ms: u64,
    runner: &dyn InquestRunner,
    extra_known_receipts: &HashMap<String, String>,
) -> Result<PetitionBriefInquest, RpcErr> {
    if budget == 0 || budget > MAX_INQUEST_BUDGET {
        return Err(RpcErr::invalid(format!(
            "inquest budget must be 1..={MAX_INQUEST_BUDGET} tool calls"
        )));
    }
    if checks.len() > budget {
        return Err(RpcErr::invalid(format!(
            "inquest requested {} checks, exceeding budget of {budget}",
            checks.len()
        )));
    }
    let clamped_timeout = timeout_ms.clamp(1, MAX_INQUEST_TIMEOUT_MS);

    // Pre-validate every check's tool allowlist and repo-confined target
    // BEFORE executing any subprocess.
    let mut validated = Vec::with_capacity(checks.len());
    for spec in checks {
        let tool = InquestTool::parse_allowlisted(&spec.tool)?;
        let target = validate_confined_target(repo_root, spec.target.as_deref().unwrap_or("."))?;
        validated.push((tool, target));
    }

    let deadline = Instant::now() + Duration::from_millis(clamped_timeout);
    let mut tallies = Vec::new();
    let mut receipts = Vec::new();
    let mut known_receipts = extra_known_receipts.clone();
    let mut degraded = false;
    let mut degraded_reasons = Vec::new();

    for (tool, target) in validated {
        let now = Instant::now();
        if now >= deadline {
            degraded = true;
            degraded_reasons.push("wall-clock timeout budget reached".to_string());
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        match runner.run_check(tool, repo_root, &target, remaining) {
            Ok(receipt) => {
                let tally = Tally {
                    tally_id: receipt.tally_id.clone(),
                    kind: TallyKind::ToolReceipt,
                    subject: receipt.target.clone(),
                    digest: receipt.digest.clone(),
                    tool: Some(receipt.tool.clone()),
                    run_id: None,
                };
                known_receipts.insert(
                    receipt_key(tally.kind, &tally.tally_id),
                    encode_receipt_binding(&tally.digest, &tally.subject),
                );
                tallies.push(tally);
                receipts.push(receipt);
            }
            Err(why) => {
                // Fail-open to Layer 0 + writs when a tool is offline/slow.
                degraded = true;
                degraded_reasons.push(format!("{}: {}", tool.canonical_name(), redact_s7_text(&why)));
            }
        }
    }

    // Verify every Advocate/Skeptic claim against produced + known tallies.
    // Any claim lacking a verified supporting tally is mechanically struck as
    // `hearsay` with `E_HEARSAY_EXCLUDED` at 0 mana.
    let mut verified_claims = Vec::new();
    let mut hearsay_struck = Vec::new();
    let mut seen_ids = HashSet::new();

    for claim in claims {
        if !seen_ids.insert(claim.claim_id.clone()) {
            continue;
        }
        let clean_text = redact_s7_text(&claim.text);
        let tally_valid = claim
            .tally
            .as_ref()
            .is_some_and(|t| verify_tally(t, &known_receipts).is_ok());
        if tally_valid {
            verified_claims.push(json!({
                "claim_id": claim.claim_id,
                "role": claim.role,
                "epistemic": "tally",
                "text": clean_text,
                "tally": claim.tally,
            }));
        } else {
            hearsay_struck.push(json!({
                "claim_id": claim.claim_id,
                "role": claim.role,
                "epistemic": "hearsay",
                "excluded": true,
                "marker": E_HEARSAY_EXCLUDED,
                "reason": "claim lacks a verified hash-pinned tally",
            }));
        }
    }

    // S7-redact Layer 0 writs on read before returning.
    let mut clean_layer0 = layer0;
    clean_layer0.writs = clean_layer0
        .writs
        .into_iter()
        .map(Writ::sanitized_for_read)
        .collect();
    let degraded_reason = if degraded_reasons.is_empty() {
        None
    } else {
        Some(redact_s7_text(&degraded_reasons.join("; ")))
    };
    let advisory_status = if !degraded {
        "ok".to_string()
    } else if !receipts.is_empty() || !verified_claims.is_empty() {
        "partial".to_string()
    } else {
        "unavailable".to_string()
    };
    let layer1 = if advisory_status == "unavailable" {
        None
    } else {
        let summary_text = match &degraded_reason {
            Some(reason) => format!("inquest advisory ({advisory_status}): {reason}"),
            None => format!(
                "inquest verified {} receipt(s), {} claim(s), struck {} hearsay claim(s)",
                receipts.len(),
                verified_claims.len(),
                hearsay_struck.len(),
            ),
        };
        let plain_primer: String = summary_text.chars().take(280).collect();
        let pros: Vec<Value> = verified_claims
            .iter()
            .take(4)
            .map(|c| {
                let mut bullet = json!({
                    "text": c["text"].as_str().unwrap_or(""),
                    "grounded": true,
                    "epistemic": "tally",
                });
                if let Some(t) = c.get("tally").filter(|v| !v.is_null()) {
                    bullet["tallies"] = json!([t]);
                }
                bullet
            })
            .collect();
        Some(json!({
            "plain_primer": plain_primer,
            "pros": pros,
            "cons": [],
            "open_questions": [],
            "advocate_family": "inquest-tribunal",
            "skeptic_family": "inquest-tribunal",
            "verdict": if hearsay_struck.is_empty() { "clean" } else { "hearsay_excluded" },
            "summary": summary_text,
            "verified_claim_count": verified_claims.len(),
            "hearsay_struck_count": hearsay_struck.len(),
            "receipt_count": receipts.len(),
        }))
    };
    let brief = PetitionBriefInquest {
        schema_version: "petition-brief/1".to_string(),
        format: "petition-brief/1".to_string(),
        advisory_only: true,
        scrubbed: true,
        advisory_status,
        authority: "advisory_only".to_string(),
        mana_spent: 0,
        layer0: clean_layer0,
        layer1,
        tallies,
        verified_claims,
        hearsay_struck,
        inquest_receipts: receipts,
        degraded,
        degraded_reason,
    };
    Ok(brief)
}

/// Compute a deterministic `aspect_digest` for a petition from its ritual,
/// operation, effect, and arguments (S7-redacted before hashing if needed).
pub fn petition_aspect_digest(ritual: &str, operation: &str, effect: &str, args: &Value) -> String {
    let mut clean_args = args.clone();
    redact_s7_value(&mut clean_args, 0);
    let payload = json!({
        "ritual": ritual,
        "operation": operation,
        "effect": effect,
        "arguments": clean_args,
    });
    sha256_hex(canonical_json(&payload).as_bytes())
}

/// Helper to create a `Writ` from an owner petition decision.
///
/// Validates `aspect_digest` with [`has_disallowed_aspect_char`] before S7
/// redaction so control or invisible/BiDi characters are refused with
/// `invalid_input` rather than silently stripped (Finding L2-r3).
pub fn build_writ(
    writ_id: String,
    ruling: WritRuling,
    aspect_digest: String,
    threshold: String,
    rationale_summary: String,
    petition_id: String,
) -> Result<Writ, RpcErr> {
    if has_disallowed_aspect_char(&aspect_digest) {
        return Err(RpcErr::invalid(
            "aspect_digest must not contain control or invisible/BiDi characters",
        ));
    }
    Ok(Writ {
        writ_id,
        ruling,
        aspect_digest: redact_s7_text(&aspect_digest),
        threshold: redact_s7_text(&threshold),
        rationale_summary: redact_s7_text(&rationale_summary),
        petition_id: redact_s7_text(&petition_id),
        decided_at: now_ms(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use marain::{encode_aspect_compact, encode_aspect_compact_v1, AspectDigest};

    fn temp_state_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "summonr-chancery-aspect-{label}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).expect("create temp state dir");
        dir
    }

    fn sample_digest(sigils: &[&str], taint: &[&str], motifs: &[&str], truncated: bool) -> AspectDigest {
        AspectDigest {
            sigils: sigils.iter().map(|s| (*s).to_string()).collect(),
            taint: taint.iter().map(|s| (*s).to_string()).collect(),
            motifs: motifs.iter().map(|s| (*s).to_string()).collect(),
            truncated,
        }
    }

    /// T1: Property test that distinct `AspectDigest` values always produce
    /// distinct `AspectKey` values across v0.3 and Marain-1 encodings, and
    /// that dropping or altering any single field changes the key.
    #[test]
    fn t1_distinct_aspect_digests_stay_distinct_property() {
        let sigil_pool = [
            vec!["fn:auth"],
            vec!["fn:auth", "fn:verify"],
            vec!["fn:verify", "fn:auth"],
            vec!["fn:login"],
            vec![],
        ];
        let taint_pool = [
            vec!["source"],
            vec!["source", "sink"],
            vec!["guard"],
            vec![],
        ];
        let motif_pool = [
            vec!["a1b2c3d4"],
            vec!["a1b2c3d4", "e5f60718"],
            vec!["deadbeef"],
            vec![],
        ];

        let mut corpus: Vec<(AspectDigest, String, String)> = Vec::new();
        for sigs in &sigil_pool {
            for taints in &taint_pool {
                for motifs in &motif_pool {
                    for truncated in [false, true] {
                        let d = sample_digest(sigs, taints, motifs, truncated);
                        let Ok(v03) = encode_aspect_compact(&d) else {
                            continue;
                        };
                        let Ok(v1) = encode_aspect_compact_v1(&d) else {
                            continue;
                        };
                        assert_ne!(
                            v03, v1,
                            "v0.3 and Marain-1 encodings should differ in wire text"
                        );
                        let k_v03 = aspect_key(&v03);
                        let k_v1 = aspect_key(&v1);
                        assert_eq!(k_v03, AspectKey::Decoded(d.clone()));
                        assert_eq!(k_v03, k_v1);
                        corpus.push((d, v03, v1));
                    }
                }
            }
        }
        assert!(
            corpus.len() >= 100,
            "expected substantial corpus, got {}",
            corpus.len()
        );

        for (i, (da, v03_a, v1_a)) in corpus.iter().enumerate() {
            let ka03 = aspect_key(v03_a);
            let ka1 = aspect_key(v1_a);
            for (j, (db, v03_b, v1_b)) in corpus.iter().enumerate() {
                if i == j {
                    continue;
                }
                assert_ne!(da, db, "corpus entries must be distinct");
                let kb03 = aspect_key(v03_b);
                let kb1 = aspect_key(v1_b);
                assert_ne!(ka03, kb03, "T1 false match (v0.3 vs v0.3) for {da:?} vs {db:?}");
                assert_ne!(ka1, kb1, "T1 false match (v1 vs v1) for {da:?} vs {db:?}");
                assert_ne!(ka03, kb1, "T1 false match (v0.3 vs v1) for {da:?} vs {db:?}");
                assert_ne!(ka1, kb03, "T1 false match (v1 vs v0.3) for {da:?} vs {db:?}");
            }
        }
    }

    /// T2: Malformed `@aspect` strings fall back to `AspectKey::Raw`, never
    /// equal a decoded key, and never wildcard-match another malformed string.
    #[test]
    fn t2_malformed_aspect_falls_back_to_raw_only() {
        let valid = sample_digest(&["fn:auth"], &["guard"], &["a1b2c3d4"], false);
        let valid_v03 = encode_aspect_compact(&valid).expect("encode v0.3");
        let valid_v1 = encode_aspect_compact_v1(&valid).expect("encode v1");
        let decoded_key = aspect_key(&valid_v03);
        assert_eq!(decoded_key, aspect_key(&valid_v1));
        assert!(matches!(decoded_key, AspectKey::Decoded(_)));

        let malformed_cases = [
            "@aspect sig=[unclosed",
            "@aspect sig=[fn:auth] sig=[fn:auth]",
            "@aspect unknown=[fn:auth]",
            "@aspect sig=[fn:auth]\nextra",
            "not-an-aspect-line",
            "deadbeef01234567",
        ];

        for (idx, bad) in malformed_cases.iter().enumerate() {
            let key = aspect_key(bad);
            assert_eq!(
                key,
                AspectKey::Raw(bad.trim().to_string()),
                "malformed input `{bad}` must stay raw"
            );
            assert_ne!(
                key, decoded_key,
                "malformed input `{bad}` must never match a decoded key"
            );
            // Trimmed identical malformed string matches itself only.
            assert_eq!(key, aspect_key(&format!("  {bad}  ")));
            for (other_idx, other_bad) in malformed_cases.iter().enumerate() {
                if idx != other_idx {
                    assert_ne!(
                        key,
                        aspect_key(other_bad),
                        "distinct malformed inputs `{bad}` and `{other_bad}` must not match"
                    );
                }
            }
        }

        // End-to-end through match_writs: malformed query must not match a
        // decoded writ or a different malformed writ.
        let dir = temp_state_dir("t2");
        let w_valid = build_writ(
            "writ-valid".into(),
            WritRuling::Permit,
            valid_v03,
            "r:op".into(),
            "ok".into(),
            "pet-1".into(),
        )
        .expect("build valid writ");
        let w_bad = build_writ(
            "writ-bad".into(),
            WritRuling::Deny,
            malformed_cases[0].into(),
            "r:op".into(),
            "bad".into(),
            "pet-2".into(),
        )
        .expect("build bad writ");
        save_writ(&dir, &w_valid).expect("save valid writ");
        save_writ(&dir, &w_bad).expect("save bad writ");

        let hits = match_writs(&dir, Some(malformed_cases[0]), None, 10).expect("match bad");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].writ_id, "writ-bad");

        let other_hits =
            match_writs(&dir, Some(malformed_cases[1]), None, 10).expect("match other bad");
        assert!(other_hits.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T3: Over-cap aspect strings bypass the decoder and are treated as raw.
    #[test]
    fn t3_over_cap_aspect_bypasses_decoder_as_raw() {
        let valid = sample_digest(&["fn:a"], &["guard"], &["01234567"], false);
        let valid_v03 = encode_aspect_compact(&valid).expect("encode v0.3");
        assert!(valid_v03.len() <= MAX_ASPECT_DECODE_BYTES);
        assert!(matches!(aspect_key(&valid_v03), AspectKey::Decoded(_)));

        // Padding a valid @aspect line past MAX_ASPECT_DECODE_BYTES forces raw
        // fallback before the decoder is ever invoked, so it never matches the
        // decoded key.
        let pad_len = MAX_ASPECT_DECODE_BYTES + 1 - valid_v03.len();
        let over_cap_padded = format!("{}{}", " ".repeat(pad_len), valid_v03);
        assert_eq!(over_cap_padded.len(), MAX_ASPECT_DECODE_BYTES + 1);
        let padded_key = aspect_key(&over_cap_padded);
        assert_eq!(padded_key, AspectKey::Raw(valid_v03.clone()));
        assert_ne!(padded_key, aspect_key(&valid_v03));

        // Huge hostile payload (100 KB) stays raw and completes cleanly.
        let huge = format!("@aspect sig=[{}]", "a".repeat(100_000));
        let huge_key = aspect_key(&huge);
        assert_eq!(huge_key, AspectKey::Raw(huge.clone()));
        assert_ne!(huge_key, aspect_key(&valid_v03));

        let dir = temp_state_dir("t3");
        let w_valid = build_writ(
            "writ-valid".into(),
            WritRuling::Permit,
            valid_v03,
            "r:op".into(),
            "ok".into(),
            "pet-1".into(),
        )
        .expect("build valid writ");
        save_writ(&dir, &w_valid).expect("save valid writ");

        let hits = match_writs(&dir, Some(&huge), None, 10).expect("match huge");
        assert!(hits.is_empty());
        let padded_hits =
            match_writs(&dir, Some(&over_cap_padded), None, 10).expect("match padded");
        assert!(padded_hits.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T4: Mixed v0.3 / Marain-1 writ store matches in both directions while
    /// keeping the stored and returned `aspect_digest` strings untouched.
    #[test]
    fn t4_mixed_v03_and_marain1_writs_match_both_directions() {
        let dir = temp_state_dir("t4");
        let surface_a = sample_digest(&["fn:auth", "fn:verify"], &["guard"], &["a1b2c3d4"], false);
        let surface_b = sample_digest(&["fn:pay"], &["source", "sink"], &["deadbeef"], true);
        let surface_c = sample_digest(&["fn:other"], &[], &["11223344"], false);

        let a_v03 = encode_aspect_compact(&surface_a).expect("encode a v0.3");
        let a_v1 = encode_aspect_compact_v1(&surface_a).expect("encode a v1");
        let b_v03 = encode_aspect_compact(&surface_b).expect("encode b v0.3");
        let b_v1 = encode_aspect_compact_v1(&surface_b).expect("encode b v1");
        let c_v03 = encode_aspect_compact(&surface_c).expect("encode c v0.3");
        let hex_digest = petition_aspect_digest("r", "op", "read", &json!({"k": "v"}));

        assert_ne!(a_v03, a_v1);
        assert_ne!(b_v03, b_v1);

        save_writ(
            &dir,
            &build_writ(
                "writ-a-v03".into(),
                WritRuling::Permit,
                a_v03.clone(),
                "r:a".into(),
                "stored v0.3".into(),
                "pet-a".into(),
            )
            .expect("build writ-a-v03"),
        )
        .expect("save writ-a-v03");
        save_writ(
            &dir,
            &build_writ(
                "writ-b-v1".into(),
                WritRuling::Deny,
                b_v1.clone(),
                "r:b".into(),
                "stored v1".into(),
                "pet-b".into(),
            )
            .expect("build writ-b-v1"),
        )
        .expect("save writ-b-v1");
        save_writ(
            &dir,
            &build_writ(
                "writ-c-v03".into(),
                WritRuling::Emend,
                c_v03,
                "r:c".into(),
                "other".into(),
                "pet-c".into(),
            )
            .expect("build writ-c-v03"),
        )
        .expect("save writ-c-v03");
        save_writ(
            &dir,
            &build_writ(
                "writ-hex".into(),
                WritRuling::Permit,
                hex_digest.clone(),
                "r:hex".into(),
                "petition sha256".into(),
                "pet-hex".into(),
            )
            .expect("build writ-hex"),
        )
        .expect("save writ-hex");

        // Direction 1: stored as v0.3, queried as Marain-1.
        let hits_a = match_writs(&dir, Some(&a_v1), None, 10).expect("query a with v1");
        assert_eq!(hits_a.len(), 1);
        assert_eq!(hits_a[0].writ_id, "writ-a-v03");
        assert_eq!(
            hits_a[0].aspect_digest, a_v03,
            "stored/displayed v0.3 string must remain unchanged"
        );

        // Direction 2: stored as Marain-1, queried as v0.3.
        let hits_b = match_writs(&dir, Some(&b_v03), None, 10).expect("query b with v0.3");
        assert_eq!(hits_b.len(), 1);
        assert_eq!(hits_b[0].writ_id, "writ-b-v1");
        assert_eq!(
            hits_b[0].aspect_digest, b_v1,
            "stored/displayed Marain-1 string must remain unchanged"
        );

        // Legacy SHA-256 hex digest from petition_aspect_digest still matches.
        let hits_hex = match_writs(&dir, Some(&hex_digest), None, 10).expect("query hex");
        assert_eq!(hits_hex.len(), 1);
        assert_eq!(hits_hex[0].writ_id, "writ-hex");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// H1: Fail closed when S7 redaction changes a digest (stored or queried)
    /// or when a digest contains `[REDACTED:S7]`. Stored text remains S7-redacted,
    /// and tainted digests never match any precedent.
    #[test]
    fn h1_s7_tainted_and_placeholder_digests_fail_closed() {
        let dir = temp_state_dir("h1");
        let stored_v03 =
            r#"@aspect sig=["fn sk-live-secret9876543210"] taint=[guard] motif=[cafebabe]"#;
        let query_same_v1 = r#"@aspect ["fn sk-live-secret9876543210"] [guard] [cafebabe]"#;
        let query_diff_v1 = r#"@aspect ["fn sk-live-secret9876543211"] [guard] [cafebabe]"#;
        let query_placeholder_v1 = r#"@aspect ["fn [REDACTED:S7]"] [guard] [cafebabe]"#;

        let writ_aspect = build_writ(
            "writ-h1-aspect".into(),
            WritRuling::Permit,
            stored_v03.into(),
            "r:h1-aspect".into(),
            "aspect secret".into(),
            "pet-h1-1".into(),
        )
        .expect("build writ-h1-aspect");
        assert!(writ_aspect.aspect_digest.contains("[REDACTED:S7]"));
        assert!(!writ_aspect.aspect_digest.contains("sk-live-secret9876543210"));
        save_writ(&dir, &writ_aspect).expect("save writ-h1-aspect");

        for q in [stored_v03, query_same_v1, query_diff_v1, query_placeholder_v1] {
            let hits = match_writs(&dir, Some(q), None, 10).expect("match_writs");
            assert!(
                hits.is_empty(),
                "H1 fail-closed: S7-tainted or placeholder query `{q}` must return 0 hits, got {hits:?}"
            );
        }

        // Raw secret digest also fails closed while staying S7-redacted on disk.
        let unredacted_raw = "aspect-sk-live-secret1234567890";
        let writ_raw = build_writ(
            "writ-h1-raw".into(),
            WritRuling::Deny,
            unredacted_raw.into(),
            "r:h1-raw".into(),
            "raw secret".into(),
            "pet-h1-2".into(),
        )
        .expect("build writ-h1-raw");
        assert!(writ_raw.aspect_digest.contains("[REDACTED:S7]"));
        assert!(!writ_raw.aspect_digest.contains("sk-live-secret1234567890"));
        save_writ(&dir, &writ_raw).expect("save writ-h1-raw");

        assert!(
            match_writs(&dir, Some(unredacted_raw), None, 10)
                .expect("match raw secret")
                .is_empty()
        );
        assert!(
            match_writs(&dir, Some("aspect-[REDACTED:S7]"), None, 10)
                .expect("match raw placeholder")
                .is_empty()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// H2: Cap parity with scry — test raw UTF-8 byte length before any trimming
    /// using the four cross-repo mismatch vectors.
    #[test]
    fn h2_pre_trim_cap_parity_with_scry_mismatch_vectors() {
        let a = "@aspect sig=[a] taint=[] motif=[]";
        let b = "@aspect [a] [] []";
        let c = "@aspect sig=[fn:a] taint=[guard] motif=[01234567]";

        let v1_118_spaces_a = format!("{}{a}", " ".repeat(118));
        let v2_spaces_c_151 = format!("{}{c}", " ".repeat(151 - c.len()));
        let v3_b_134_spaces = format!("{b}{}", " ".repeat(134));
        let v4_45_emspace_b = format!("{}{b}", "\u{2003}".repeat(45));

        assert_eq!(v1_118_spaces_a.len(), 151);
        assert_eq!(v2_spaces_c_151.len(), 151);
        assert_eq!(v3_b_134_spaces.len(), 151);
        assert_eq!(v4_45_emspace_b.len(), 152);

        assert_eq!(aspect_key(&v1_118_spaces_a), AspectKey::Raw(a.to_string()));
        assert_eq!(aspect_key(&v2_spaces_c_151), AspectKey::Raw(c.to_string()));
        assert_eq!(aspect_key(&v3_b_134_spaces), AspectKey::Raw(b.to_string()));
        assert_eq!(aspect_key(&v4_45_emspace_b), AspectKey::Raw(b.to_string()));

        // Exact 150-byte padded inputs still decode.
        let a_150 = format!("{}{a}", " ".repeat(150 - a.len()));
        let b_150 = format!("{b}{}", " ".repeat(150 - b.len()));
        assert_eq!(a_150.len(), 150);
        assert_eq!(b_150.len(), 150);
        assert_eq!(aspect_key(&a_150), aspect_key(a));
        assert_eq!(aspect_key(&b_150), aspect_key(a));
        assert!(matches!(aspect_key(&a_150), AspectKey::Decoded(_)));

        let dir = temp_state_dir("h2");
        save_writ(
            &dir,
            &build_writ(
                "writ-h2-a".into(),
                WritRuling::Permit,
                a.into(),
                "r:h2-a".into(),
                "a".into(),
                "pet-h2-a".into(),
            )
            .expect("build a"),
        )
        .expect("save a");
        save_writ(
            &dir,
            &build_writ(
                "writ-h2-c".into(),
                WritRuling::Permit,
                c.into(),
                "r:h2-c".into(),
                "c".into(),
                "pet-h2-c".into(),
            )
            .expect("build c"),
        )
        .expect("save c");

        // Unpadded B and 150-byte padded B match A.
        assert_eq!(match_writs(&dir, Some(b), None, 10).unwrap().len(), 1);
        assert_eq!(match_writs(&dir, Some(&b_150), None, 10).unwrap().len(), 1);

        // All four over-cap mismatch vectors stay raw and return 0 hits.
        for vec_q in [
            &v1_118_spaces_a,
            &v2_spaces_c_151,
            &v3_b_134_spaces,
            &v4_45_emspace_b,
        ] {
            let hits = match_writs(&dir, Some(vec_q), None, 10).expect("match_writs");
            assert!(
                hits.is_empty(),
                "H2 over-cap padded query (len={}) must not match decoded writ",
                vec_q.len()
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M1: Aspect digests containing any control character are refused with
    /// `invalid_input` at record time and query time, never silently stripped.
    #[test]
    fn m1_control_characters_refused_at_record_and_query_time() {
        let dir = temp_state_dir("m1");
        let a = "@aspect sig=[a] taint=[] motif=[]";
        let b = "@aspect [a] [] []";
        let b_with_nul = "@aspect [a] [] []\0";
        let b_with_lf = "@aspect [a] [] []\n";
        let b_with_tab = "\t@aspect [a] [] []";
        let b_with_c1 = "@aspect [a] [] []\u{0085}";

        // Record time: save_writ refuses any control character with invalid_input.
        for bad in [b_with_nul, b_with_lf, b_with_tab, b_with_c1] {
            let w = Writ {
                writ_id: "writ-m1-bad".into(),
                ruling: WritRuling::Permit,
                aspect_digest: bad.into(),
                threshold: "r:m1".into(),
                rationale_summary: "bad".into(),
                petition_id: "pet-m1".into(),
                decided_at: now_ms(),
            };
            let err = save_writ(&dir, &w).expect_err("save_writ must refuse control chars");
            assert_eq!(err.code, "invalid_input");
        }

        // Store valid A, then query with control-bearing B (no threshold).
        save_writ(
            &dir,
            &build_writ(
                "writ-m1-a".into(),
                WritRuling::Permit,
                a.into(),
                "r:m1".into(),
                "ok".into(),
                "pet-m1-a".into(),
            )
            .expect("build valid A"),
        )
        .expect("save valid A");

        for bad in [b_with_nul, b_with_lf, b_with_tab, b_with_c1] {
            let err =
                match_writs(&dir, Some(bad), None, 10).expect_err("match_writs must refuse control chars");
            assert_eq!(err.code, "invalid_input");
        }

        // Even if a JSON file on disk has a raw control char in aspect_digest,
        // match_writs must not silently strip it into a decoded match.
        let disk_dir = temp_state_dir("m1-disk");
        let raw_writ = Writ {
            writ_id: "writ-m1-disk".into(),
            ruling: WritRuling::Permit,
            aspect_digest: b_with_nul.into(),
            threshold: "r:m1".into(),
            rationale_summary: "disk".into(),
            petition_id: "pet-m1-disk".into(),
            decided_at: now_ms(),
        };
        write_atomic_json(&disk_dir, "writs", &raw_writ.writ_id, &raw_writ)
            .expect("write raw json");
        assert!(
            match_writs(&disk_dir, Some(b), None, 10)
                .expect("query clean B")
                .is_empty()
        );
        assert!(
            match_writs(&disk_dir, Some(a), None, 10)
                .expect("query clean A")
                .is_empty()
        );

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&disk_dir);
    }

    /// M1-r2 parity test: verifies `is_disallowed_aspect_char` matches scry's
    /// `validate_safe_label` character-for-character across all 1,112,064
    /// Unicode scalar values, and pins the exact set size so any divergence on
    /// either side fails this test immediately.
    #[test]
    fn m1_r2_disallowed_aspect_char_matches_scry_validate_safe_label_parity() {
        // Mirror of scry-core/src/lib.rs (`is_invisible_or_bidi_char` +
        // `validate_safe_label`, rev b26b32a).
        const SCRY_RANGES: &[(u32, u32)] = &[
            (0x0000, 0x001F),   // C0 controls
            (0x007F, 0x009F),   // DEL + C1 controls
            (0x00AD, 0x00AD),   // soft hyphen
            (0x034F, 0x034F),   // combining grapheme joiner
            (0x061C, 0x061C),   // Arabic letter mark
            (0x115F, 0x1160),   // Hangul fillers
            (0x180B, 0x180E),   // Mongolian free variation selectors + vowel sep
            (0x200B, 0x200F),   // zero-width space/joiners + LRM/RLM
            (0x2028, 0x202E),   // line/paragraph separators + BiDi overrides
            (0x2060, 0x206F),   // word joiner + invisible ops + BiDi isolates
            (0x2800, 0x2800),   // Braille pattern blank
            (0x3164, 0x3164),   // Hangul filler
            (0xFE00, 0xFE0F),   // variation selectors 1..16
            (0xFEFF, 0xFEFF),   // BOM / ZWNBSP
            (0xFFA0, 0xFFA0),   // halfwidth Hangul filler
            (0xFFF9, 0xFFFB),   // interlinear annotation controls
            (0xE0000, 0xE007F), // Unicode tag characters
            (0xE0100, 0xE01EF), // variation selectors supplement
        ];
        let scry_refuses = |c: char| -> bool {
            let cp = c as u32;
            SCRY_RANGES.iter().any(|&(lo, hi)| (lo..=hi).contains(&cp))
        };

        let expected_count: usize = SCRY_RANGES
            .iter()
            .map(|&(lo, hi)| (hi - lo + 1) as usize)
            .sum();
        let mut actual_count = 0usize;

        for cp in 0x0000u32..=0x10FFFFu32 {
            let Some(ch) = char::from_u32(cp) else {
                continue;
            };
            let ours = is_disallowed_aspect_char(ch);
            let scrys = scry_refuses(ch);
            assert_eq!(
                ours, scrys,
                "parity mismatch at U+{cp:04X}: summonr={ours}, scry={scrys}"
            );
            if ours {
                actual_count += 1;
            }
        }
        assert_eq!(
            actual_count, expected_count,
            "total disallowed scalar count drifted from scry validate_safe_label"
        );
    }

    /// M1-r2 regression test: `"@aspect [a] [] [] "` followed by U+2028 (and
    /// leading/trailing U+2028/U+2029, BOM, zero-width, BiDi, soft hyphen)
    /// must be refused with `invalid_input` before any trimming. On 5117460,
    /// `trim()` stripped U+2028/U+2029 and returned a false decoded match.
    #[test]
    fn m1_r2_trailing_u2028_and_invisible_bidi_refused_before_trim() {
        let dir = temp_state_dir("m1-r2");
        let a = "@aspect sig=[a] taint=[] motif=[]";
        let b = "@aspect [a] [] []";

        save_writ(
            &dir,
            &build_writ(
                "writ-m1r2-a".into(),
                WritRuling::Permit,
                a.into(),
                "r:m1r2".into(),
                "clean".into(),
                "pet-m1r2-a".into(),
            )
            .expect("build clean A"),
        )
        .expect("save clean A");

        let disallowed_samples = [
            "@aspect [a] [] [] \u{2028}", // exact round 2 regression vector
            "@aspect [a] [] []\u{2028}",
            "\u{2029}@aspect [a] [] []",
            "\u{FEFF}@aspect [a] [] []",
            "@aspect [a] [] []\u{200B}",
            "@aspect [a] [] []\u{202E}",
            "@aspect [a] [] []\u{2066}",
            "@aspect [a] [] []\u{061C}",
            "@aspect [a] [] []\u{00AD}",
            "@aspect [a] [] []\u{FE0F}",
            "@aspect [a] [] []\u{E0001}",
        ];

        for bad in disallowed_samples {
            let q_err = match_writs(&dir, Some(bad), None, 10)
                .expect_err("match_writs must refuse U+2028/invisible/BiDi before trim");
            assert_eq!(q_err.code, "invalid_input", "query `{bad:?}`");

            let w = Writ {
                writ_id: "writ-m1r2-bad".into(),
                ruling: WritRuling::Permit,
                aspect_digest: bad.into(),
                threshold: "r:m1r2".into(),
                rationale_summary: "bad".into(),
                petition_id: "pet-m1r2".into(),
                decided_at: now_ms(),
            };
            let s_err = save_writ(&dir, &w)
                .expect_err("save_writ must refuse U+2028/invisible/BiDi before trim");
            assert_eq!(s_err.code, "invalid_input", "record `{bad:?}`");
        }

        // Raw JSON file on disk with trailing U+2028 must not match clean A/B.
        let disk_dir = temp_state_dir("m1-r2-disk");
        let raw_writ = Writ {
            writ_id: "writ-m1r2-disk".into(),
            ruling: WritRuling::Permit,
            aspect_digest: "@aspect [a] [] [] \u{2028}".into(),
            threshold: "r:m1r2".into(),
            rationale_summary: "disk".into(),
            petition_id: "pet-m1r2-disk".into(),
            decided_at: now_ms(),
        };
        write_atomic_json(&disk_dir, "writs", &raw_writ.writ_id, &raw_writ)
            .expect("write raw json");
        assert!(match_writs(&disk_dir, Some(b), None, 10).unwrap().is_empty());
        assert!(match_writs(&disk_dir, Some(a), None, 10).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&disk_dir);
    }

    /// L2-r3 regression test: `build_writ` must refuse disallowed control and
    /// invisible/BiDi characters BEFORE running `redact_s7_text` so NUL and
    /// C0/C1 controls cannot be silently stripped into a clean writ.
    #[test]
    fn l2_r3_build_writ_refuses_disallowed_chars_before_redaction() {
        for bad in [
            "@aspect [a] [] []\0",
            "@aspect [a] [] []\u{0001}",
            "@aspect [a] [] []\u{007F}",
            "@aspect [a] [] [] \u{2028}",
            "\u{FEFF}@aspect [a] [] []",
        ] {
            let err = build_writ(
                "writ-l2r3-bad".into(),
                WritRuling::Permit,
                bad.into(),
                "r:op".into(),
                "probe".into(),
                "pet-l2r3".into(),
            )
            .expect_err("build_writ must refuse disallowed chars before S7 redaction");
            assert_eq!(err.code, "invalid_input", "input `{bad:?}`");
        }
    }
}
