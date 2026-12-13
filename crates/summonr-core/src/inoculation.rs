//! Pitch #7 — Salted Adversarial Inoculation (`foil`, `feint`, `lapse`, `whet`).
//!
//! Plain Engineering Twins:
//! - `foil`: AST-forged synthetic defect mutant carrying an unforgeable simulation
//!   marker (`@foil sim=true`)
//! - `feint`: bounded `--simulate` inoculation run executing `foil` mutants ahead of
//!   `apert` with zero live side effects
//! - `lapse`: blind spot where existing guards/reviewers failed to catch a `foil`
//!   mutant (surfaced as dead-zone pockets on `scry` Dark Basalt Terrain)
//! - `whet`: inoculation sharpening pipeline feeding caught `lapse`s into synthetic
//!   `bane`s for `summonr temper` (`proof | gilt`)
//!
//! Simulation-Isolation Firewall (`E_FOIL_IN_LIVE_PATH`):
//! Any payload, frame, petition, epitaph, or actuarial observation carrying
//! `@foil`, `sim=true`, or `foil_id` (case-insensitive, nested recursive inspection)
//! is rejected fail-closed before any live write, epitaph insert, or `repute` change.

use crate::immunity::{Aspect, AspectPattern};
use crate::rpc::RpcErr;
use crate::sidecar::{
    list_json_files, read_json_file, redact_s7_text, refuse_symlink, validate_record_id,
    write_atomic_json,
};
use crate::util::{canonical_json, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Locked fail-closed error code whenever a simulation `foil` marker reaches a live path.
pub const E_FOIL_IN_LIVE_PATH: &str = "E_FOIL_IN_LIVE_PATH";

/// Hard cap on mutants per `feint --simulate` run.
pub const MAX_FEINT_MUTANTS: usize = 16;
/// Default wall-clock budget for a `feint --simulate` run (5 seconds).
pub const DEFAULT_FEINT_TIMEOUT_MS: u64 = 5_000;
/// Hard cap on wall-clock timeout for a `feint --simulate` run (30 seconds).
pub const MAX_FEINT_TIMEOUT_MS: u64 = 30_000;
/// Maximum recursion depth for recursive foil marker scanning.
pub const MAX_FOIL_SCAN_DEPTH: usize = 32;
/// Maximum `lapse` records exported in a single `summonr-lapse/1` snapshot.
pub const MAX_LAPSES_EXPORT: usize = 64;

// ------------------------------------------------ Simulation-Isolation Firewall

/// Decode JSON `\uXXXX` unicode escape sequences (including surrogate pairs)
/// into plain UTF-8 characters so escaped markers like `{"\u0073im": true}`
/// cannot bypass the simulation firewall.
fn decode_json_unicode_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        if bytes[i] == b'\\' && i + 6 <= len && (bytes[i + 1] == b'u' || bytes[i + 1] == b'U') {
            if let Ok(code) = u16::from_str_radix(&input[i + 2..i + 6], 16) {
                // Handle UTF-16 surrogate pair `\uD800..\uDBFF` + `\uDC00..\uDFFF`.
                if (0xD800..=0xDBFF).contains(&code)
                    && i + 12 <= len
                    && bytes[i + 6] == b'\\'
                    && (bytes[i + 7] == b'u' || bytes[i + 7] == b'U')
                {
                    if let Ok(low) = u16::from_str_radix(&input[i + 8..i + 12], 16) {
                        if (0xDC00..=0xDFFF).contains(&low) {
                            let cp = 0x10000
                                + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            if let Some(ch) = char::from_u32(cp) {
                                out.push(ch);
                                i += 12;
                                continue;
                            }
                        }
                    }
                }
                if let Some(ch) = char::from_u32(code as u32) {
                    out.push(ch);
                    i += 6;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_ignorable_firewall_ws(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}')
}

fn contains_sim_true_compact(compact: &str) -> bool {
    const EXACT_PATTERNS: &[&str] = &[
        "sim=true",
        "sim=\"true\"",
        "sim='true'",
        "\"sim\"=true",
        "\"sim\"=\"true\"",
        "'sim'=true",
        "'sim'='true'",
        "sim:true",
        "sim:\"true\"",
        "sim:'true'",
        "\"sim\":true",
        "\"sim\":\"true\"",
        "\"sim\":'true'",
        "'sim':true",
        "'sim':\"true\"",
        "'sim':'true'",
    ];
    if EXACT_PATTERNS.iter().any(|p| compact.contains(p)) {
        return true;
    }
    const ONE_PATTERNS: &[&str] = &[
        "sim=1",
        "sim=\"1\"",
        "sim='1'",
        "sim:1",
        "\"sim\":1",
        "\"sim\":\"1\"",
        "'sim':1",
        "'sim':'1'",
    ];
    for pat in ONE_PATTERNS {
        let mut rest = compact;
        while let Some(pos) = rest.find(pat) {
            let after = &rest[pos + pat.len()..];
            let boundary_ok = after
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric());
            if boundary_ok {
                return true;
            }
            rest = &rest[pos + pat.len()..];
        }
    }
    false
}

/// Case-insensitive detection of unforgeable simulation foil markers inside raw text.
/// Detects `@foil`, `foil_id`, and `sim=true`/`sim="true"`/`"sim": "true"`/`sim:1`
/// across Unicode whitespace, zero-width characters, and JSON `\uXXXX` escapes.
/// Uses a zero-allocation ASCII fast path for benign strings.
pub fn detect_foil_marker_str(text: &str) -> Option<&'static str> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    if len < 5 {
        return None;
    }
    let needs_normalize = !text.is_ascii() || bytes.contains(&b'\\');
    if !needs_normalize {
        let mut saw_sim = false;
        let mut i = 0;
        while i < len {
            let b = bytes[i];
            if b == b'@' && i + 5 <= len && bytes[i + 1..i + 5].eq_ignore_ascii_case(b"foil") {
                return Some("@foil");
            }
            if (b == b'f' || b == b'F')
                && i + 7 <= len
                && bytes[i + 1..i + 7].eq_ignore_ascii_case(b"oil_id")
            {
                return Some("foil_id");
            }
            if !saw_sim
                && (b == b's' || b == b'S')
                && i + 3 <= len
                && (bytes[i + 1] == b'i' || bytes[i + 1] == b'I')
                && (bytes[i + 2] == b'm' || bytes[i + 2] == b'M')
            {
                saw_sim = true;
            }
            i += 1;
        }
        if !saw_sim {
            return None;
        }
        let compact: String = text
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .map(|b| b.to_ascii_lowercase() as char)
            .collect();
        if contains_sim_true_compact(&compact) {
            return Some("sim=true");
        }
        return None;
    }

    let decoded = if bytes.contains(&b'\\') {
        decode_json_unicode_escapes(text)
    } else {
        text.to_string()
    };
    let compact: String = decoded
        .chars()
        .filter(|c| !is_ignorable_firewall_ws(*c))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if compact.contains("@foil") {
        return Some("@foil");
    }
    if compact.contains("foil_id") {
        return Some("foil_id");
    }
    if contains_sim_true_compact(&compact) {
        return Some("sim=true");
    }
    None
}

/// Recursive bounded inspection of any JSON value for simulation `foil` markers
/// (`@foil`, `sim=true`, `foil_id`), case-insensitive on both keys and string values.
pub fn detect_foil_marker_value(val: &Value, depth: usize) -> Option<&'static str> {
    if depth >= MAX_FOIL_SCAN_DEPTH {
        // Fail closed: deeply nested payloads past MAX_FOIL_SCAN_DEPTH cannot
        // smuggle simulation foil markers past the firewall.
        return Some("foil_scan_depth_exceeded");
    }
    match val {
        Value::String(s) => detect_foil_marker_str(s),
        Value::Array(arr) => {
            for item in arr {
                if let Some(m) = detect_foil_marker_value(item, depth + 1) {
                    return Some(m);
                }
            }
            None
        }
        Value::Object(map) => {
            for (k, v) in map {
                let kl = k
                    .chars()
                    .filter(|c| !is_ignorable_firewall_ws(*c))
                    .map(|c| c.to_ascii_lowercase())
                    .collect::<String>();
                if kl == "@foil" {
                    return Some("@foil");
                }
                if kl == "foil_id" {
                    return Some("foil_id");
                }
                if kl == "sim" {
                    let is_true = v.as_bool() == Some(true)
                        || v.as_i64() == Some(1)
                        || v.as_u64() == Some(1)
                        || v.as_str().is_some_and(|s| {
                            let norm: String = s
                                .chars()
                                .filter(|c| !is_ignorable_firewall_ws(*c))
                                .map(|c| c.to_ascii_lowercase())
                                .collect();
                            norm == "true" || norm == "1"
                        });
                    if is_true {
                        return Some("sim=true");
                    }
                }
                if let Some(m) = detect_foil_marker_str(k) {
                    return Some(m);
                }
                if let Some(m) = detect_foil_marker_value(v, depth + 1) {
                    return Some(m);
                }
            }
            None
        }
        _ => None,
    }
}

/// Fail-closed firewall check for RPC / live-path JSON values.
pub fn reject_foil_in_live_value(val: &Value, site: &str) -> Result<(), RpcErr> {
    if let Some(marker) = detect_foil_marker_value(val, 0) {
        return Err(RpcErr::new(
            E_FOIL_IN_LIVE_PATH,
            4,
            format!(
                "{E_FOIL_IN_LIVE_PATH}: simulation foil marker `{marker}` refused in live path `{site}`"
            ),
        ));
    }
    Ok(())
}

/// Fail-closed firewall check for raw text / IDs in live paths.
pub fn reject_foil_in_live_str(text: &str, site: &str) -> Result<(), RpcErr> {
    if let Some(marker) = detect_foil_marker_str(text) {
        return Err(RpcErr::new(
            E_FOIL_IN_LIVE_PATH,
            4,
            format!(
                "{E_FOIL_IN_LIVE_PATH}: simulation foil marker `{marker}` refused in live path `{site}`"
            ),
        ));
    }
    Ok(())
}

// --------------------------------------------------- foil, feint, lapse & whet

/// Parse a canonical Marain `@aspect sig=[...] taint=[...] motif=[...]` wire
/// string emitted by `leyline foil --format json` into a structured [`Aspect`].
/// Quote-aware so quoted atoms containing `,`, spaces, or `]` are preserved intact.
pub fn parse_marain_aspect_str(raw: &str) -> Aspect {
    let mut aspect = Aspect::default();
    let extract_bracket_list = |key: &str| -> Vec<String> {
        let needle = format!("{key}=[");
        // Find `{key}=[` outside quoted strings.
        let bytes = raw.as_bytes();
        let needle_bytes = needle.as_bytes();
        let mut in_quote = false;
        let mut escaped = false;
        let mut list_start = None;
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if in_quote {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_quote = false;
                }
                i += 1;
                continue;
            }
            if b == b'"' {
                in_quote = true;
                i += 1;
                continue;
            }
            if i + needle_bytes.len() <= bytes.len()
                && &bytes[i..i + needle_bytes.len()] == needle_bytes
                && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            {
                list_start = Some(i + needle_bytes.len());
                break;
            }
            i += 1;
        }
        let Some(start) = list_start else {
            return Vec::new();
        };
        let mut items = Vec::new();
        let mut cur = String::new();
        let mut in_q = false;
        let mut esc = false;
        let mut closed = false;
        for ch in raw[start..].chars() {
            if in_q {
                if esc {
                    cur.push(ch);
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    in_q = false;
                } else {
                    cur.push(ch);
                }
                continue;
            }
            match ch {
                '"' => in_q = true,
                ']' => {
                    closed = true;
                    break;
                }
                ',' | ' ' | '\t' | '\n' | '\r' => {
                    let trimmed = cur.trim();
                    if !trimmed.is_empty() {
                        items.push(trimmed.to_string());
                    }
                    cur.clear();
                }
                other => cur.push(other),
            }
        }
        if !closed {
            return Vec::new();
        }
        let trimmed = cur.trim();
        if !trimmed.is_empty() {
            items.push(trimmed.to_string());
        }
        items
    };
    aspect.sigils = extract_bracket_list("sig");
    aspect.taint_edges = extract_bracket_list("taint");
    aspect.motif_hashes = extract_bracket_list("motif");
    if aspect.sigils.is_empty() && aspect.taint_edges.is_empty() && aspect.motif_hashes.is_empty() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            aspect.sigils.push(trimmed.to_string());
        }
    }
    aspect
}

fn deserialize_aspect_flexible<'de, D>(deserializer: D) -> Result<Aspect, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    match val {
        Value::Null => Ok(Aspect::default()),
        Value::String(s) => Ok(parse_marain_aspect_str(&s)),
        Value::Object(_) => serde_json::from_value(val).map_err(serde::de::Error::custom),
        other => Err(serde::de::Error::custom(format!(
            "expected Aspect object or Marain @aspect string, got {other}"
        ))),
    }
}

fn default_sim_true() -> bool {
    true
}

/// AST-forged synthetic defect mutant carrying unforgeable `sim: true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoilMutant {
    pub foil_id: String,
    pub sim: bool,
    pub target_symbol: String,
    #[serde(default = "default_mutation_kind")]
    pub mutation_kind: String,
    #[serde(default)]
    pub foil_digest: String,
    #[serde(default, deserialize_with = "deserialize_aspect_flexible")]
    pub aspect: Aspect,
    #[serde(default)]
    pub description: String,
}

fn default_mutation_kind() -> String {
    "flipped_guard".to_string()
}

impl FoilMutant {
    pub fn validate(&self) -> Result<(), RpcErr> {
        validate_record_id(&self.foil_id, "foil")?;
        if !self.sim {
            return Err(RpcErr::invalid(format!(
                "foil `{}` MUST carry `sim: true` (fail-closed against live mutants)",
                self.foil_id
            )));
        }
        if self.target_symbol.trim().is_empty() || self.target_symbol.len() > 256 {
            return Err(RpcErr::invalid(
                "foil target_symbol must be nonempty and at most 256 bytes",
            ));
        }
        if self.mutation_kind.trim().is_empty() || self.mutation_kind.len() > 128 {
            return Err(RpcErr::invalid(
                "foil mutation_kind must be nonempty and at most 128 bytes",
            ));
        }
        Ok(())
    }

    /// Deterministic cryptographic digest pinned to this foil mutant.
    pub fn effective_digest(&self) -> String {
        let trimmed = self.foil_digest.trim();
        if trimmed.len() >= 16 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return trimmed.to_ascii_lowercase();
        }
        let payload = json!({
            "foil_id": self.foil_id,
            "sim": self.sim,
            "target_symbol": self.target_symbol,
            "mutation_kind": self.mutation_kind,
            "aspect_digest": self.aspect.effective_digest(),
        });
        sha256_hex(canonical_json(&payload).as_bytes())
    }

    /// Derive a non-empty deterministic `Aspect` for matching active cantrips,
    /// always pinning the observed `mut:<mutation_kind>` sigil so `whet`
    /// activates synthetic guards strictly on the observed mutation class.
    pub fn effective_aspect(&self) -> Aspect {
        let mut aspect = self.aspect.clone();
        let mut_sigil = format!("mut:{}", self.mutation_kind.trim());
        if !aspect.sigils.iter().any(|s| s == &mut_sigil) {
            aspect.sigils.push(mut_sigil);
        }
        if aspect.sigils.len() == 1
            && aspect.taint_edges.is_empty()
            && aspect.motif_hashes.is_empty()
        {
            aspect
                .sigils
                .insert(0, format!("sym:{}", self.target_symbol.trim()));
        }
        aspect
    }
}

/// Recorded blind spot (`state/lapses/<lapse_id>.json`) where existing guards
/// failed to catch a `foil` mutant during a `--simulate` `feint` run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lapse {
    #[serde(default = "default_sim_true")]
    pub sim: bool,
    pub lapse_id: String,
    pub foil_id: String,
    pub foil_digest: String,
    pub target_symbol: String,
    pub mutation_kind: String,
    pub aspect: Aspect,
    pub aspect_digest: String,
    pub missed_by: Vec<String>,
    pub recorded_at: i64,
}

impl Lapse {
    pub fn sanitized_for_storage(mut self) -> Self {
        self.foil_id = redact_s7_text(&self.foil_id);
        self.foil_digest = redact_s7_text(&self.foil_digest);
        self.target_symbol = redact_s7_text(&self.target_symbol);
        self.mutation_kind = redact_s7_text(&self.mutation_kind);
        self.aspect.sigils = self
            .aspect
            .sigils
            .into_iter()
            .map(|s| redact_s7_text(&s))
            .collect();
        self.aspect.taint_edges = self
            .aspect
            .taint_edges
            .into_iter()
            .map(|s| redact_s7_text(&s))
            .collect();
        self.aspect.motif_hashes = self
            .aspect
            .motif_hashes
            .into_iter()
            .map(|s| redact_s7_text(&s))
            .collect();
        self.aspect.raw_digest = redact_s7_text(&self.aspect.raw_digest);
        self.aspect_digest = redact_s7_text(&self.aspect_digest);
        self.missed_by = self
            .missed_by
            .into_iter()
            .map(|s| redact_s7_text(&s))
            .collect();
        self
    }

    pub fn sanitized_for_read(self) -> Self {
        self.sanitized_for_storage()
    }

    /// Derive an `AspectPattern` for synthesizing a `bane` during `whet`,
    /// strictly pinned to the observed `mutation_kind` (`mut:<mutation_kind>`)
    /// so unrelated mutation classes are never enabled wholesale (Exp 23).
    pub fn to_aspect_pattern(&self) -> AspectPattern {
        let mut pat = AspectPattern {
            sigils: self.aspect.sigils.clone(),
            taint_edges: self.aspect.taint_edges.clone(),
            motif_hashes: self.aspect.motif_hashes.clone(),
        };
        let mut_sigil = format!("mut:{}", self.mutation_kind.trim());
        if !pat.sigils.iter().any(|s| s == &mut_sigil) {
            pat.sigils.push(mut_sigil);
        }
        if pat.sigils.len() == 1 && pat.taint_edges.is_empty() && pat.motif_hashes.is_empty() {
            pat.sigils.insert(0, format!("sym:{}", self.target_symbol));
        }
        pat
    }
}

/// Per-mutant evaluation result inside a `feint --simulate` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeintMutantOutcome {
    pub foil_id: String,
    pub foil_digest: String,
    pub target_symbol: String,
    pub mutation_kind: String,
    pub caught: bool,
    pub caught_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lapse_id: Option<String>,
}

/// Exported `format: "summonr-lapse/1"` report for `scry` Dark Basalt Terrain
/// dead-zone pocket rendering and CLI inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeintReport {
    pub format: String,
    pub simulate: bool,
    pub live_side_effects: bool,
    pub mutants_evaluated: usize,
    pub caught_count: usize,
    pub lapse_count: usize,
    pub timed_out: bool,
    pub results: Vec<FeintMutantOutcome>,
    pub lapses: Vec<Lapse>,
    pub executed_at: i64,
}

// --------------------------------------------------------- sidecar persistence

pub fn save_lapse(state_dir: &Path, lapse: &Lapse) -> Result<PathBuf, RpcErr> {
    validate_record_id(&lapse.lapse_id, "lapse")?;
    if !lapse.sim {
        return Err(RpcErr::invalid(format!(
            "lapse `{}` MUST carry `sim: true`",
            lapse.lapse_id
        )));
    }
    let clean = lapse.clone().sanitized_for_storage();
    write_atomic_json(state_dir, "lapses", &clean.lapse_id, &clean)
}

pub fn load_lapse(state_dir: &Path, lapse_id: &str) -> Result<Option<Lapse>, RpcErr> {
    validate_record_id(lapse_id, "lapse")?;
    refuse_symlink(state_dir)?;
    let dir = state_dir.join("lapses");
    refuse_symlink(&dir)?;
    let path = dir.join(format!("{lapse_id}.json"));
    let l: Lapse = match read_json_file(&path) {
        Ok(l) => l,
        Err(e) if e.code == "not_found" => return Ok(None),
        Err(e) => return Err(e),
    };
    if !l.sim {
        return Err(RpcErr::invalid(format!(
            "lapse `{lapse_id}` refused: `sim` must be true"
        )));
    }
    Ok(Some(l.sanitized_for_read()))
}

pub fn list_lapses(state_dir: &Path) -> Result<Vec<Lapse>, RpcErr> {
    let items: Vec<Lapse> = list_json_files(state_dir, "lapses", None, MAX_LAPSES_EXPORT)?;
    Ok(items
        .into_iter()
        .filter(|l| l.sim)
        .map(Lapse::sanitized_for_read)
        .collect())
}
