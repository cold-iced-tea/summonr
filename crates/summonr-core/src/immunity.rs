//! Pitch #2 — Adaptive Immunity & Thymic Cantrips (`bane`, `summonr temper`,
//! `cantrip`, `wane`).
//!
//! Purely deterministic, zero-mana structures, matching, 3-gate Thymic
//! selection (`proof | gilt`), `scry pierce` boundary equivalence verifier
//! seam, and zero-migration sidecar persistence under `state/banes/` and
//! `state/cantrips/`.

use crate::rpc::RpcErr;
use crate::sidecar::{list_json_files, read_json_file, redact_s7_text, validate_record_id, write_atomic_json};
use crate::util::{canonical_json, now_ms, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const MAX_BANES_LIST: usize = 512;
pub const MAX_CANTRIPS_LIST: usize = 256;
pub const MAX_PATTERN_ITEMS: usize = 64;
pub const DEFAULT_HALF_LIFE_MS: i64 = 7 * 24 * 60 * 60 * 1000; // 7 days
pub const MAX_PIERCE_TIMEOUT_MS: u64 = 5_000;
pub const CURRENT_RELEASE_EPOCH: &str = env!("CARGO_PKG_VERSION");

/// Structural surface digest (`leyline aspect` / `@aspect`) for `<1 ms`,
/// zero-mana deterministic matching.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Aspect {
    #[serde(default)]
    pub sigils: Vec<String>,
    #[serde(default)]
    pub taint_edges: Vec<String>,
    #[serde(default)]
    pub motif_hashes: Vec<String>,
    #[serde(default)]
    pub raw_digest: String,
}

impl Aspect {
    /// Deterministic canonical digest of this aspect if `raw_digest` is empty.
    pub fn effective_digest(&self) -> String {
        if !self.raw_digest.trim().is_empty() {
            return self.raw_digest.trim().to_string();
        }
        let mut sigils = self.sigils.clone();
        sigils.sort();
        sigils.dedup();
        let mut taint = self.taint_edges.clone();
        taint.sort();
        taint.dedup();
        let mut motifs = self.motif_hashes.clone();
        motifs.sort();
        motifs.dedup();
        let payload = json!({
            "sigils": sigils,
            "taint_edges": taint,
            "motif_hashes": motifs,
        });
        sha256_hex(canonical_json(&payload).as_bytes())
    }
}

/// Deterministic pattern matching against an incoming [`Aspect`].
/// Every non-empty list in the pattern acts as a required subset (AND across
/// fields, subset match within each field). An empty pattern never matches
/// anything (fail-closed).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AspectPattern {
    #[serde(default)]
    pub sigils: Vec<String>,
    #[serde(default)]
    pub taint_edges: Vec<String>,
    #[serde(default)]
    pub motif_hashes: Vec<String>,
}

impl AspectPattern {
    pub fn validate(&self) -> Result<(), RpcErr> {
        if self.sigils.is_empty() && self.taint_edges.is_empty() && self.motif_hashes.is_empty() {
            return Err(RpcErr::invalid(
                "aspect_pattern must specify at least one sigil, taint_edge, or motif_hash",
            ));
        }
        if self.sigils.len() > MAX_PATTERN_ITEMS
            || self.taint_edges.len() > MAX_PATTERN_ITEMS
            || self.motif_hashes.len() > MAX_PATTERN_ITEMS
        {
            return Err(RpcErr::invalid(format!(
                "aspect_pattern exceeds maximum of {MAX_PATTERN_ITEMS} entries per dimension"
            )));
        }
        for token in self
            .sigils
            .iter()
            .chain(self.taint_edges.iter())
            .chain(self.motif_hashes.iter())
        {
            if token.trim().is_empty() || token.len() > 128 || token.contains('\0') {
                return Err(RpcErr::invalid(
                    "aspect_pattern tokens must be nonempty, <= 128 bytes, and free of NUL bytes",
                ));
            }
        }
        Ok(())
    }

    /// Pure `<1 ms`, zero-mana deterministic match against an incoming [`Aspect`].
    pub fn matches_aspect(&self, aspect: &Aspect) -> bool {
        if self.sigils.is_empty() && self.taint_edges.is_empty() && self.motif_hashes.is_empty() {
            return false;
        }
        let sigils_ok = self
            .sigils
            .iter()
            .all(|req| aspect.sigils.iter().any(|s| s == req));
        let taint_ok = self
            .taint_edges
            .iter()
            .all(|req| aspect.taint_edges.iter().any(|t| t == req));
        let motifs_ok = self
            .motif_hashes
            .iter()
            .all(|req| aspect.motif_hashes.iter().any(|m| m == req));
        sigils_ok && taint_ok && motifs_ok
    }

    /// True if this candidate pattern neutralizes/covers a target `bane`'s
    /// `aspect_pattern` (i.e. matches an aspect carrying the bane's pattern).
    pub fn neutralizes_pattern(&self, bane_pattern: &AspectPattern) -> bool {
        let synthetic = Aspect {
            sigils: bane_pattern.sigils.clone(),
            taint_edges: bane_pattern.taint_edges.clone(),
            motif_hashes: bane_pattern.motif_hashes.clone(),
            raw_digest: String::new(),
        };
        self.matches_aspect(&synthetic)
    }
}

/// Originating source kind for a [`Bane`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaneSourceKind {
    CaughtFailure,
    Blot,
    OwnerEmend,
    OwnerDeny,
    SyntheticLapse,
}

impl BaneSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BaneSourceKind::CaughtFailure => "caught_failure",
            BaneSourceKind::Blot => "blot",
            BaneSourceKind::OwnerEmend => "owner_emend",
            BaneSourceKind::OwnerDeny => "owner_deny",
            BaneSourceKind::SyntheticLapse => "synthetic_lapse",
        }
    }
}

/// Antigenic failure signature stored under `state/banes/<bane_id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bane {
    pub bane_id: String,
    pub source_kind: BaneSourceKind,
    pub aspect_pattern: AspectPattern,
    /// Non-empty cryptographic digest pinned to an existing originating
    /// failure, blot, emend, or deny record in the ledger/graveyard.
    pub provenance_hash: String,
    /// Originating run, epitaph, or petition ID.
    pub provenance_ref: String,
    #[serde(default)]
    pub summary: String,
    pub created_at: i64,
}

impl Bane {
    pub fn sanitized_for_storage(mut self) -> Self {
        self.summary = redact_s7_text(&self.summary);
        self
    }

    pub fn sanitized_for_read(mut self) -> Self {
        self.summary = redact_s7_text(&self.summary);
        self
    }

    pub fn matches_aspect(&self, aspect: &Aspect) -> bool {
        self.aspect_pattern.matches_aspect(aspect)
    }
}

/// Validate that a `provenance_hash` is syntactically non-empty hex (at least
/// 16 hex chars, no whitespace). Existence in SQLite is verified by `Core`.
pub fn validate_provenance_hash_syntax(hash: &str) -> Result<(), RpcErr> {
    let trimmed = hash.trim();
    if trimmed.len() < 16
        || trimmed.len() > 128
        || !trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(RpcErr::invalid(
            "bane provenance_hash must be a non-empty hex digest (16..=128 hex chars)",
        ));
    }
    Ok(())
}

/// Candidate guard submitted to `summonr temper` for 3-gate Thymic selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CantripCandidate {
    pub candidate_id: String,
    pub name: String,
    pub target_banes: Vec<String>,
    pub match_pattern: AspectPattern,
    #[serde(default = "default_candidate_action")]
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pierce_target: Option<String>,
}

fn default_candidate_action() -> String {
    "block".to_string()
}

impl CantripCandidate {
    pub fn validate(&self) -> Result<(), RpcErr> {
        validate_record_id(&self.candidate_id, "candidate")?;
        if self.name.trim().is_empty() || self.name.len() > 128 {
            return Err(RpcErr::invalid(
                "candidate name must be nonempty and at most 128 bytes",
            ));
        }
        if self.target_banes.is_empty() || self.target_banes.len() > 32 {
            return Err(RpcErr::invalid(
                "candidate must target between 1 and 32 banes",
            ));
        }
        for bid in &self.target_banes {
            validate_record_id(bid, "target bane")?;
        }
        self.match_pattern.validate()?;
        if !matches!(self.action.as_str(), "block" | "hold" | "advise") {
            return Err(RpcErr::invalid(
                "candidate action must be one of: block, hold, advise",
            ));
        }
        if let Some(target) = &self.pierce_target {
            validate_pierce_target(target)?;
        }
        Ok(())
    }

    pub fn canonical_hash(&self) -> String {
        let v = serde_json::to_value(self).unwrap_or(Value::Null);
        sha256_hex(canonical_json(&v).as_bytes())
    }
}

/// A healthy `verify`-clean epitaph sample extracted from the graveyard for
/// Thymic negative selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfEpitaph {
    pub epitaph_id: String,
    pub run_id: String,
    pub aspect: Aspect,
}

/// Boundary-equivalence verdict from `scry pierce`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PierceVerdict {
    Clear,
    Glamour,
    Unfathomed,
}

impl PierceVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            PierceVerdict::Clear => "clear",
            PierceVerdict::Glamour => "glamour",
            PierceVerdict::Unfathomed => "unfathomed",
        }
    }
}

/// Seam for invoking `scry pierce` (real CLI subprocess or deterministic test
/// double). Always fails closed to `Unfathomed` on error, timeout, or missing
/// binary.
pub trait PierceVerifier {
    fn pierce(&self, candidate: &CantripCandidate, repo_root: Option<&Path>) -> PierceVerdict;
}

/// Real `scry pierce` CLI verifier. Invokes `scry pierce` with no shell,
/// confined repo path, and bounded wall-clock timeout. Fails closed to
/// `Unfathomed` if the binary is unavailable, errors, or returns anything
/// other than `"clear"`.
#[derive(Debug, Clone)]
pub struct ScryPierceCli {
    pub binary: Option<PathBuf>,
    pub timeout_ms: u64,
}

impl Default for ScryPierceCli {
    fn default() -> Self {
        Self {
            binary: None,
            timeout_ms: MAX_PIERCE_TIMEOUT_MS,
        }
    }
}

impl ScryPierceCli {
    fn resolve_binary(&self) -> Option<PathBuf> {
        if let Some(b) = &self.binary {
            return b.is_file().then(|| b.clone());
        }
        if let Ok(env_bin) = std::env::var("SUMMONR_SCRY_BIN") {
            let p = PathBuf::from(env_bin);
            if p.is_file() {
                return Some(p);
            }
        }
        // Check PATH via `which`-style scan (no shell).
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join("scry");
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
        None
    }
}

/// Validate a `pierce_target` path against CLI flag injection (leading `-`),
/// traversal, absolute paths, URIs, and whitespace/shell metacharacters.
pub fn validate_pierce_target(target: &str) -> Result<(), RpcErr> {
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err(RpcErr::invalid(
            "candidate pierce_target must be 1..=256 bytes",
        ));
    }
    if trimmed.starts_with('-') {
        return Err(RpcErr::invalid(
            "candidate pierce_target must not start with `-` (CLI flag injection refused)",
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || lower.contains("://")
        || lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("ssh:")
        || lower.starts_with("file:")
        || Path::new(trimmed).is_absolute()
        || trimmed.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '&' | '|' | ';' | '$' | '`' | '<' | '>' | '(' | ')' | '{' | '}' | '*' | '?'
                        | '!' | '\'' | '"'
                )
        })
    {
        return Err(RpcErr::invalid(
            "candidate pierce_target must be a safe repo-relative path without traversal, flags, shell metacharacters, or URLs",
        ));
    }
    Ok(())
}

/// Hard cap on `scry pierce` stdout read into memory (64 KiB).
const MAX_PIERCE_STDOUT_BYTES: u64 = 64 * 1024;

impl PierceVerifier for ScryPierceCli {
    fn pierce(&self, candidate: &CantripCandidate, repo_root: Option<&Path>) -> PierceVerdict {
        let Some(bin) = self.resolve_binary() else {
            return PierceVerdict::Unfathomed;
        };
        let mut cmd = Command::new(bin);
        cmd.arg("pierce");
        let verified_root = if let Some(root) = repo_root {
            let Ok(meta) = std::fs::symlink_metadata(root) else {
                return PierceVerdict::Unfathomed;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return PierceVerdict::Unfathomed;
            }
            let Ok(canon_root) = std::fs::canonicalize(root) else {
                return PierceVerdict::Unfathomed;
            };
            cmd.current_dir(&canon_root);
            Some(canon_root)
        } else {
            None
        };
        if let Some(target) = &candidate.pierce_target {
            if validate_pierce_target(target).is_err() {
                return PierceVerdict::Unfathomed;
            }
            if let Some(canon_root) = &verified_root {
                // Reject live or dangling symlinks across path components.
                let mut cursor = canon_root.clone();
                for comp in Path::new(target.trim()).components() {
                    match comp {
                        std::path::Component::CurDir => {}
                        std::path::Component::Normal(part) => {
                            cursor.push(part);
                            match std::fs::symlink_metadata(&cursor) {
                                Ok(meta) if meta.file_type().is_symlink() => {
                                    return PierceVerdict::Unfathomed;
                                }
                                Ok(_) => {}
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                                Err(_) => return PierceVerdict::Unfathomed,
                            }
                        }
                        _ => return PierceVerdict::Unfathomed,
                    }
                }
            }
            cmd.arg(target.trim());
        }
        cmd.arg("--json");
        let Ok(mut child) = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return PierceVerdict::Unfathomed;
        };

        // Drain stdout concurrently on a reader thread with a hard 64 KiB cap
        // (and sink any overflow) to prevent pipe-buffer deadlock and unbounded reads.
        let reader_handle = child.stdout.take().map(|mut stdout| {
            std::thread::spawn(move || {
                use std::io::Read;
                let mut buf = Vec::new();
                let _ = stdout
                    .by_ref()
                    .take(MAX_PIERCE_STDOUT_BYTES)
                    .read_to_end(&mut buf);
                let _ = std::io::copy(&mut stdout, &mut std::io::sink());
                buf
            })
        });

        let deadline =
            Instant::now() + Duration::from_millis(self.timeout_ms.min(MAX_PIERCE_TIMEOUT_MS));
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let buf = reader_handle
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    let code = status.code();
                    // Locked contract: ONLY exit 0 (`clear`) passes.
                    // Exit 1 => glamour, exit 3 => unfathomed, exit 2 / other => unfathomed.
                    if code == Some(1) {
                        return PierceVerdict::Glamour;
                    }
                    if code != Some(0) {
                        return PierceVerdict::Unfathomed;
                    }
                    let out = String::from_utf8_lossy(&buf);
                    return parse_pierce_output(&out);
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        if let Some(h) = reader_handle {
                            let _ = h.join();
                        }
                        return PierceVerdict::Unfathomed;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = reader_handle {
                        let _ = h.join();
                    }
                    return PierceVerdict::Unfathomed;
                }
            }
        }
    }
}

/// Parse `scry pierce` JSON output; anything other than explicit `"clear"`
/// fails closed to `Glamour` or `Unfathomed`.
pub fn parse_pierce_output(raw: &str) -> PierceVerdict {
    let Ok(val) = serde_json::from_str::<Value>(raw.trim()) else {
        return PierceVerdict::Unfathomed;
    };
    let verdict = val
        .get("verdict")
        .and_then(Value::as_str)
        .or_else(|| val.get("data").and_then(|d| d.get("verdict")).and_then(Value::as_str));
    match verdict {
        Some("clear") => PierceVerdict::Clear,
        Some("glamour") => PierceVerdict::Glamour,
        _ => PierceVerdict::Unfathomed,
    }
}

/// Alchemy verdict of `summonr temper`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemperVerdict {
    Proof,
    Gilt,
}

impl TemperVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            TemperVerdict::Proof => "proof",
            TemperVerdict::Gilt => "gilt",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateStatus {
    pub positive_selection: bool,
    pub negative_selection: bool,
    pub boundary_equivalence: bool,
    pub pierce_verdict: String,
    pub healthy_epitaphs_checked: usize,
}

/// Deterministic report emitted by 3-gate Thymic selection (`summonr temper`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemperReport {
    pub candidate_id: String,
    pub candidate_hash: String,
    pub verdict: TemperVerdict,
    pub offering_eligible: bool,
    pub gates: GateStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_gate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub tempered_at: i64,
}

/// Execute strict 3-gate Thymic selection on `candidate`:
/// 1. Positive selection: matches every target `bane` (all verified).
/// 2. Negative selection: bites ZERO healthy `verify`-clean `epitaph`s.
/// 3. Boundary equivalence: `scry pierce` returns `Clear` (fail-closed).
pub fn evaluate_temper(
    candidate: &CantripCandidate,
    target_banes: &[Bane],
    healthy_epitaphs: &[SelfEpitaph],
    pierce: &dyn PierceVerifier,
    repo_root: Option<&Path>,
    now: i64,
) -> TemperReport {
    let candidate_hash = candidate.canonical_hash();

    // Gate 1: Positive selection — every requested target bane must be present
    // and deterministically neutralized by `candidate.match_pattern`.
    for req_id in &candidate.target_banes {
        let Some(bane) = target_banes.iter().find(|b| b.bane_id == *req_id) else {
            return TemperReport {
                candidate_id: candidate.candidate_id.clone(),
                candidate_hash,
                verdict: TemperVerdict::Gilt,
                offering_eligible: false,
                gates: GateStatus {
                    positive_selection: false,
                    negative_selection: false,
                    boundary_equivalence: false,
                    pierce_verdict: "not_run".into(),
                    healthy_epitaphs_checked: 0,
                },
                failing_gate: Some("positive_selection".into()),
                witness_id: Some(req_id.clone()),
                detail: Some(format!("target bane `{req_id}` not found or ungrounded")),
                tempered_at: now,
            };
        };
        if !candidate.match_pattern.neutralizes_pattern(&bane.aspect_pattern) {
            return TemperReport {
                candidate_id: candidate.candidate_id.clone(),
                candidate_hash,
                verdict: TemperVerdict::Gilt,
                offering_eligible: false,
                gates: GateStatus {
                    positive_selection: false,
                    negative_selection: false,
                    boundary_equivalence: false,
                    pierce_verdict: "not_run".into(),
                    healthy_epitaphs_checked: 0,
                },
                failing_gate: Some("positive_selection".into()),
                witness_id: Some(bane.bane_id.clone()),
                detail: Some(format!(
                    "candidate does not deterministically neutralize target bane `{}`",
                    bane.bane_id
                )),
                tempered_at: now,
            };
        }
    }

    // Gate 2: Negative selection — zero autoimmune false rejects across ALL
    // `verify`-clean epitaphs in the graveyard.
    for (idx, ep) in healthy_epitaphs.iter().enumerate() {
        if candidate.match_pattern.matches_aspect(&ep.aspect) {
            return TemperReport {
                candidate_id: candidate.candidate_id.clone(),
                candidate_hash,
                verdict: TemperVerdict::Gilt,
                offering_eligible: false,
                gates: GateStatus {
                    positive_selection: true,
                    negative_selection: false,
                    boundary_equivalence: false,
                    pierce_verdict: "not_run".into(),
                    healthy_epitaphs_checked: idx + 1,
                },
                failing_gate: Some("negative_selection".into()),
                witness_id: Some(ep.epitaph_id.clone()),
                detail: Some(format!(
                    "autoimmune false reject: candidate bit healthy self epitaph `{}` (run `{}`)",
                    ep.epitaph_id, ep.run_id
                )),
                tempered_at: now,
            };
        }
    }

    // Gate 3: Boundary equivalence (`scry pierce`) — MUST return `Clear`.
    let pierce_verdict = pierce.pierce(candidate, repo_root);
    if pierce_verdict != PierceVerdict::Clear {
        return TemperReport {
            candidate_id: candidate.candidate_id.clone(),
            candidate_hash,
            verdict: TemperVerdict::Gilt,
            offering_eligible: false,
            gates: GateStatus {
                positive_selection: true,
                negative_selection: true,
                boundary_equivalence: false,
                pierce_verdict: pierce_verdict.as_str().into(),
                healthy_epitaphs_checked: healthy_epitaphs.len(),
            },
            failing_gate: Some("boundary_equivalence".into()),
            witness_id: Some(pierce_verdict.as_str().into()),
            detail: Some(format!(
                "scry pierce returned `{}` (fail-closed: only `clear` passes)",
                pierce_verdict.as_str()
            )),
            tempered_at: now,
        };
    }

    TemperReport {
        candidate_id: candidate.candidate_id.clone(),
        candidate_hash,
        verdict: TemperVerdict::Proof,
        offering_eligible: true,
        gates: GateStatus {
            positive_selection: true,
            negative_selection: true,
            boundary_equivalence: true,
            pierce_verdict: PierceVerdict::Clear.as_str().into(),
            healthy_epitaphs_checked: healthy_epitaphs.len(),
        },
        failing_gate: None,
        witness_id: None,
        detail: None,
        tempered_at: now,
    }
}

/// Active tier of a tempered zero-mana [`TemperedCantrip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardTier {
    /// Hard zero-mana gate before waking an LLM.
    Ward,
    /// Soft advisory (demoted via clonal anergy / half-life `wane`).
    Omen,
}

impl GuardTier {
    pub fn as_str(self) -> &'static str {
        match self {
            GuardTier::Ward => "ward",
            GuardTier::Omen => "omen",
        }
    }
}

/// A `proof`-tempered, owner-accepted zero-mana memory guard stored in
/// `state/cantrips/<cantrip_id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemperedCantrip {
    pub cantrip_id: String,
    pub candidate_id: String,
    pub name: String,
    pub candidate_hash: String,
    pub temper_verdict: TemperVerdict,
    pub target_banes: Vec<String>,
    pub match_pattern: AspectPattern,
    pub action: String,
    pub tier: GuardTier,
    pub approved_by: String,
    pub emend_count: u32,
    pub release_epoch: String,
    pub last_validated_at: i64,
    pub half_life_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_waned_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waned_reason: Option<String>,
}

impl TemperedCantrip {
    /// Immediately demote `ward` -> `omen` on owner `emend` (clonal anergy).
    pub fn apply_owner_emend(&mut self, now: i64) {
        self.emend_count = self.emend_count.saturating_add(1);
        self.tier = GuardTier::Omen;
        self.last_waned_at = Some(now);
        self.waned_reason = Some("owner_emend".to_string());
    }

    /// Check half-life expiration or cross-release staleness; if stale while
    /// in `ward` mode, automatically demote `ward` -> `omen` and return `true`.
    pub fn check_staleness_and_wane(&mut self, current_epoch: &str, now: i64) -> bool {
        if self.tier != GuardTier::Ward {
            return false;
        }
        if self.release_epoch != current_epoch {
            self.tier = GuardTier::Omen;
            self.last_waned_at = Some(now);
            self.waned_reason = Some(format!(
                "release_epoch_changed:{}=>{}",
                self.release_epoch, current_epoch
            ));
            return true;
        }
        let elapsed = now.saturating_sub(self.last_validated_at);
        if self.half_life_ms <= 0 || elapsed >= self.half_life_ms {
            self.tier = GuardTier::Omen;
            self.last_waned_at = Some(now);
            self.waned_reason = Some("half_life_elapsed".to_string());
            return true;
        }
        false
    }
}

// --------------------------------------------------------- sidecar persistence

pub fn save_bane(state_dir: &Path, bane: &Bane) -> Result<PathBuf, RpcErr> {
    let clean = bane.clone().sanitized_for_storage();
    write_atomic_json(state_dir, "banes", &clean.bane_id, &clean)
}

pub fn load_bane(state_dir: &Path, bane_id: &str) -> Result<Bane, RpcErr> {
    validate_record_id(bane_id, "bane")?;
    let path = state_dir.join("banes").join(format!("{bane_id}.json"));
    let bane: Bane = read_json_file(&path)?;
    Ok(bane.sanitized_for_read())
}

pub fn list_banes(state_dir: &Path) -> Result<Vec<Bane>, RpcErr> {
    let items: Vec<Bane> = list_json_files(state_dir, "banes", None, MAX_BANES_LIST)?;
    Ok(items.into_iter().map(Bane::sanitized_for_read).collect())
}

pub fn save_temper_report(state_dir: &Path, report: &TemperReport) -> Result<PathBuf, RpcErr> {
    let id = format!("temper-{}", report.candidate_id);
    write_atomic_json(state_dir, "cantrips", &id, report)
}

pub fn load_temper_report(state_dir: &Path, candidate_id: &str) -> Result<TemperReport, RpcErr> {
    validate_record_id(candidate_id, "candidate")?;
    let path = state_dir
        .join("cantrips")
        .join(format!("temper-{candidate_id}.json"));
    read_json_file(&path)
}

pub fn save_cantrip(state_dir: &Path, cantrip: &TemperedCantrip) -> Result<PathBuf, RpcErr> {
    validate_record_id(&cantrip.cantrip_id, "cantrip")?;
    if cantrip.cantrip_id.starts_with("temper-") {
        return Err(RpcErr::invalid(
            "cantrip_id cannot start with reserved prefix `temper-`",
        ));
    }
    write_atomic_json(state_dir, "cantrips", &cantrip.cantrip_id, cantrip)
}

pub fn load_cantrip(state_dir: &Path, cantrip_id: &str) -> Result<TemperedCantrip, RpcErr> {
    validate_record_id(cantrip_id, "cantrip")?;
    if cantrip_id.starts_with("temper-") {
        return Err(RpcErr::invalid(
            "cantrip_id cannot start with reserved prefix `temper-`",
        ));
    }
    let path = state_dir.join("cantrips").join(format!("{cantrip_id}.json"));
    read_json_file(&path)
}

pub fn list_cantrips(state_dir: &Path) -> Result<Vec<TemperedCantrip>, RpcErr> {
    let all: Vec<Value> = list_json_files(state_dir, "cantrips", None, MAX_CANTRIPS_LIST * 2)?;
    let mut out = Vec::new();
    for v in all {
        if v.get("cantrip_id").is_some() {
            if let Ok(c) = serde_json::from_value::<TemperedCantrip>(v) {
                out.push(c);
                if out.len() >= MAX_CANTRIPS_LIST {
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// Evaluate all active tempered cantrips against an incoming `aspect` at
/// `<1 ms` / `0` mana. Evaluates half-life expiration and release-epoch
/// staleness (`ward` -> `omen`) in memory, and persists demotions to disk only
/// when `persist_wane` is `true` (never from ungated / non-owner read RPCs).
pub fn match_cantrips(
    state_dir: &Path,
    aspect: &Aspect,
    current_epoch: &str,
    now_override: Option<i64>,
    persist_wane: bool,
) -> Result<Value, RpcErr> {
    let now = now_override.unwrap_or_else(now_ms);
    let mut cantrips = list_cantrips(state_dir)?;
    match_cantrips_loaded(
        state_dir,
        &mut cantrips,
        aspect,
        current_epoch,
        now,
        persist_wane,
    )
}

/// Match `aspect` against a pre-loaded slice of cantrips (avoids redundant disk
/// reads and JSON parses when evaluating batches such as `feint_run`).
/// Only persists wane demotions when `persist_wane` is `true`.
pub fn match_cantrips_loaded(
    state_dir: &Path,
    cantrips: &mut [TemperedCantrip],
    aspect: &Aspect,
    current_epoch: &str,
    now: i64,
    persist_wane: bool,
) -> Result<Value, RpcErr> {
    let mut ward_hits = Vec::new();
    let mut omen_hits = Vec::new();
    let mut waned = Vec::new();

    for c in cantrips.iter_mut() {
        // Strict invariant: only `proof`-tempered, owner-approved cantrips may fire.
        if c.temper_verdict != TemperVerdict::Proof || c.approved_by != "owner" {
            continue;
        }
        if c.check_staleness_and_wane(current_epoch, now) {
            if persist_wane {
                save_cantrip(state_dir, c)?;
            }
            waned.push(json!({
                "cantrip_id": c.cantrip_id,
                "reason": c.waned_reason,
                "tier": c.tier.as_str(),
            }));
        }
        if c.match_pattern.matches_aspect(aspect) {
            let hit = json!({
                "cantrip_id": c.cantrip_id,
                "name": c.name,
                "tier": c.tier.as_str(),
                "action": c.action,
                "target_banes": c.target_banes,
            });
            match c.tier {
                GuardTier::Ward => ward_hits.push(hit),
                GuardTier::Omen => omen_hits.push(hit),
            }
        }
    }

    Ok(json!({
        "mana_spent": 0,
        "blocked": !ward_hits.is_empty(),
        "ward_hits": ward_hits,
        "omen_hits": omen_hits,
        "waned": waned,
    }))
}
