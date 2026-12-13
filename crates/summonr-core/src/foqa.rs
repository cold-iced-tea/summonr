//! Pitch #4 — Aviation FOQA Near-Miss Precursor Telemetry on Passing Runs
//! (`tremor`, `strain`, `fault`, `brace`).
//!
//! Plain Engineering Twins:
//! - `tremor`: near-miss precursor tag on a passing run (0-mana envelope
//!   violation that did not fail the run)
//! - `strain`: rolling precursor stress score bound to `aspect` / symbol hashes
//! - `fault`: rising-strain amber fault-line on `scry` terrain (precursor
//!   stress, distinct from broken `glamour`)
//! - `brace`: preemptive owner-approved hardening proposal
//!   (`summonr brace <fault>`) before failure

use crate::immunity::{AspectPattern, CantripCandidate, TemperReport};
use crate::rpc::RpcErr;
use crate::sidecar::{list_json_files, redact_s7_text, validate_record_id, write_atomic_json};
use crate::util::{now_ms, sha256_hex};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MAX_TREMORS_LIST: usize = 512;
pub const MAX_TREMOR_TAGS: usize = 16;
pub const DEFAULT_MANA_CEILING_RATIO: f64 = 0.85;
pub const DEFAULT_RETRY_PRESSURE_MIN: u32 = 2;
pub const DEFAULT_INQUEST_MARGIN_MAX: f64 = 0.15;
pub const DEFAULT_HEARSAY_RATIO_MIN: f64 = 0.50;
pub const DEFAULT_SURPRISAL_VARIANCE_MAX: f64 = 1.50;

/// The 5 deterministic 0-mana FOQA precursor envelope tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TremorKind {
    ManaNearCeiling,
    RetryPressure,
    RecoveredAbstain,
    CloseInquestSplit,
    SurprisalVariance,
}

impl TremorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TremorKind::ManaNearCeiling => "mana_near_ceiling",
            TremorKind::RetryPressure => "retry_pressure",
            TremorKind::RecoveredAbstain => "recovered_abstain",
            TremorKind::CloseInquestSplit => "close_inquest_split",
            TremorKind::SurprisalVariance => "surprisal_variance",
        }
    }
}

/// Configurable thresholds for the 0-mana FOQA envelope detector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FoqaThresholds {
    #[serde(default = "default_mana_ceiling_ratio")]
    pub mana_ceiling_ratio: f64,
    #[serde(default = "default_retry_pressure_min")]
    pub retry_pressure_min: u32,
    #[serde(default = "default_inquest_margin_max")]
    pub inquest_margin_max: f64,
    #[serde(default = "default_hearsay_ratio_min")]
    pub hearsay_ratio_min: f64,
    #[serde(default = "default_surprisal_variance_max")]
    pub surprisal_variance_max: f64,
}

fn default_mana_ceiling_ratio() -> f64 {
    DEFAULT_MANA_CEILING_RATIO
}
fn default_retry_pressure_min() -> u32 {
    DEFAULT_RETRY_PRESSURE_MIN
}
fn default_inquest_margin_max() -> f64 {
    DEFAULT_INQUEST_MARGIN_MAX
}
fn default_hearsay_ratio_min() -> f64 {
    DEFAULT_HEARSAY_RATIO_MIN
}
fn default_surprisal_variance_max() -> f64 {
    DEFAULT_SURPRISAL_VARIANCE_MAX
}

impl Default for FoqaThresholds {
    fn default() -> Self {
        Self {
            mana_ceiling_ratio: DEFAULT_MANA_CEILING_RATIO,
            retry_pressure_min: DEFAULT_RETRY_PRESSURE_MIN,
            inquest_margin_max: DEFAULT_INQUEST_MARGIN_MAX,
            hearsay_ratio_min: DEFAULT_HEARSAY_RATIO_MIN,
            surprisal_variance_max: DEFAULT_SURPRISAL_VARIANCE_MAX,
        }
    }
}

impl FoqaThresholds {
    pub fn validate(&self) -> Result<(), RpcErr> {
        if self.retry_pressure_min < 1 {
            return Err(RpcErr::invalid(
                "FOQA threshold `retry_pressure_min` must be >= 1",
            ));
        }
        for (name, v) in [
            ("mana_ceiling_ratio", self.mana_ceiling_ratio),
            ("inquest_margin_max", self.inquest_margin_max),
            ("hearsay_ratio_min", self.hearsay_ratio_min),
        ] {
            if !v.is_finite() || v <= 0.0 || v > 1.0 {
                return Err(RpcErr::invalid(format!(
                    "FOQA threshold `{name}` must be a finite float in (0.0, 1.0]"
                )));
            }
        }
        if !self.surprisal_variance_max.is_finite() || self.surprisal_variance_max <= 0.0 {
            return Err(RpcErr::invalid(
                "FOQA threshold `surprisal_variance_max` must be a finite positive number",
            ));
        }
        Ok(())
    }
}

/// Per-model/provider baseline (`mu_0`) used to center FOQA observables
/// (`x - mu_0`) so clean-control model habits (e.g. markdown-fenced JSON
/// retries) do not trigger false alarms (Tycho Exp 20 calibration guard).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelBaseline {
    #[serde(default)]
    pub model_id: String,
    #[serde(default)]
    pub mu_mana_ratio: f64,
    #[serde(default)]
    pub mu_retry_count: f64,
    #[serde(default)]
    pub mu_surprisal_variance: f64,
}

impl ModelBaseline {
    pub fn validate(&self) -> Result<(), RpcErr> {
        for (name, v) in [
            ("mu_mana_ratio", self.mu_mana_ratio),
            ("mu_retry_count", self.mu_retry_count),
            ("mu_surprisal_variance", self.mu_surprisal_variance),
        ] {
            if !v.is_finite() || v < 0.0 {
                return Err(RpcErr::invalid(format!(
                    "model_baseline `{name}` must be a finite non-negative float"
                )));
            }
        }
        Ok(())
    }
}

/// Metrics extracted from a completed passing run / at-rest `elegy` record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FoqaEnvelopeInput {
    pub run_id: String,
    #[serde(default)]
    pub ritual: String,
    #[serde(default)]
    pub aspect_digest: String,
    #[serde(default)]
    pub requests_used: u64,
    #[serde(default)]
    pub requests_budget: u64,
    #[serde(default)]
    pub tokens_used: u64,
    #[serde(default)]
    pub tokens_budget: u64,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub time_budget_ms: u64,
    #[serde(default)]
    pub retry_count: u32,
    #[serde(default)]
    pub recovered_abstain: bool,
    #[serde(default)]
    pub inquest_advocate_tallies: u32,
    #[serde(default)]
    pub inquest_skeptic_tallies: u32,
    #[serde(default)]
    pub inquest_hearsay_struck: u32,
    #[serde(default)]
    pub surprisal_variance: Option<f64>,
    #[serde(default)]
    pub model_baseline: Option<ModelBaseline>,
    #[serde(default)]
    pub summary: String,
}

/// One fired precursor tremor tag with its measured scalar value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TremorTag {
    pub kind: TremorKind,
    pub metric: f64,
    pub threshold: f64,
    pub detail: String,
}

/// Persisted 0-mana FOQA tremor record stored under `state/tremors/<tremor_id>.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TremorRecord {
    pub tremor_id: String,
    pub run_id: String,
    pub ritual: String,
    pub aspect_digest: String,
    pub tags: Vec<TremorTag>,
    pub marain_wire: String,
    pub summary: String,
    pub mana_spent: u64,
    pub detected_at: i64,
}

impl TremorRecord {
    pub fn sanitized_for_storage(mut self) -> Self {
        self.run_id = redact_s7_text(&self.run_id);
        self.ritual = redact_s7_text(&self.ritual);
        self.aspect_digest = redact_s7_text(&self.aspect_digest);
        self.summary = redact_s7_text(&self.summary);
        self.marain_wire = redact_s7_text(&self.marain_wire);
        for t in &mut self.tags {
            t.detail = redact_s7_text(&t.detail);
        }
        self
    }

    pub fn sanitized_for_read(mut self) -> Self {
        self.run_id = redact_s7_text(&self.run_id);
        self.ritual = redact_s7_text(&self.ritual);
        self.aspect_digest = redact_s7_text(&self.aspect_digest);
        self.summary = redact_s7_text(&self.summary);
        self.marain_wire = redact_s7_text(&self.marain_wire);
        for t in &mut self.tags {
            t.detail = redact_s7_text(&t.detail);
        }
        self
    }
}

/// Escape an atom for compact Marain v0.3 `@tremor` wire encoding (strips
/// whitespace, newlines, quotes, and NUL bytes).
fn marain_atom(raw: &str) -> String {
    let clean = redact_s7_text(raw);
    let mut out = String::with_capacity(clean.len().min(64));
    for ch in clean.chars().take(64) {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | ':' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "none".to_string()
    } else {
        out
    }
}

/// Purely deterministic 0-mana FOQA precursor envelope evaluation on a passing
/// run. Rejects non-finite (`NaN`/`Inf`) floats fail-closed.
pub fn detect_tremors(
    input: &FoqaEnvelopeInput,
    thresholds: &FoqaThresholds,
) -> Result<TremorRecord, RpcErr> {
    thresholds.validate()?;
    if input.run_id.trim().is_empty() || input.run_id.len() > 128 {
        return Err(RpcErr::invalid("run_id must be nonempty and <= 128 bytes"));
    }
    if let Some(sv) = input.surprisal_variance {
        if !sv.is_finite() || sv < 0.0 {
            return Err(RpcErr::invalid(
                "surprisal_variance must be a finite non-negative float (NaN/Inf rejected)",
            ));
        }
    }
    let baseline = match &input.model_baseline {
        Some(b) => {
            b.validate()?;
            b.clone()
        }
        None => ModelBaseline::default(),
    };

    let mut tags = Vec::new();

    // 1. mana_near_ceiling (>= 85% of request, token, or time budget, baseline-centered x - mu_0)
    let mut max_ratio = 0.0f64;
    let mut ceiling_dim = "";
    if input.requests_budget > 0 {
        let r = input.requests_used as f64 / input.requests_budget as f64;
        if r >= max_ratio {
            max_ratio = r;
            ceiling_dim = "requests";
        }
    }
    if input.tokens_budget > 0 {
        let r = input.tokens_used as f64 / input.tokens_budget as f64;
        if r >= max_ratio {
            max_ratio = r;
            ceiling_dim = "tokens";
        }
    }
    if input.time_budget_ms > 0 {
        let r = input.elapsed_ms as f64 / input.time_budget_ms as f64;
        if r >= max_ratio {
            max_ratio = r;
            ceiling_dim = "time_ms";
        }
    }
    let centered_mana = (max_ratio - baseline.mu_mana_ratio).max(0.0);
    if !ceiling_dim.is_empty() && centered_mana >= thresholds.mana_ceiling_ratio {
        tags.push(TremorTag {
            kind: TremorKind::ManaNearCeiling,
            metric: (centered_mana * 1000.0).round() / 1000.0,
            threshold: thresholds.mana_ceiling_ratio,
            detail: format!("{ceiling_dim} reached {:.1}% above baseline", centered_mana * 100.0),
        });
    }

    // 2. retry_pressure (>= 2 parse/schema retries above model baseline mu_0 before passing)
    let centered_retries = (f64::from(input.retry_count) - baseline.mu_retry_count).max(0.0);
    if centered_retries >= f64::from(thresholds.retry_pressure_min) {
        tags.push(TremorTag {
            kind: TremorKind::RetryPressure,
            metric: (centered_retries * 1000.0).round() / 1000.0,
            threshold: f64::from(thresholds.retry_pressure_min),
            detail: format!("{centered_retries:.1} retries above model baseline before passing"),
        });
    }

    // 3. recovered_abstain (intermediate abstain / fallback recovery before passing)
    if input.recovered_abstain {
        tags.push(TremorTag {
            kind: TremorKind::RecoveredAbstain,
            metric: 1.0,
            threshold: 1.0,
            detail: "run recovered via intermediate abstain/fallback before passing".into(),
        });
    }

    // 4. close_inquest_split (narrow Advocate vs Skeptic tally margin OR high hearsay_struck ratio)
    let total_tallies = input
        .inquest_advocate_tallies
        .saturating_add(input.inquest_skeptic_tallies);
    let total_claims = total_tallies.saturating_add(input.inquest_hearsay_struck);
    let narrow_margin = if total_tallies >= 2 {
        let diff = input
            .inquest_advocate_tallies
            .abs_diff(input.inquest_skeptic_tallies) as f64;
        let margin = diff / f64::from(total_tallies);
        if margin <= thresholds.inquest_margin_max {
            Some(margin)
        } else {
            None
        }
    } else {
        None
    };
    let high_hearsay = if total_claims > 0 {
        let ratio = f64::from(input.inquest_hearsay_struck) / f64::from(total_claims);
        if ratio >= thresholds.hearsay_ratio_min {
            Some(ratio)
        } else {
            None
        }
    } else {
        None
    };
    if let Some(m) = narrow_margin {
        tags.push(TremorTag {
            kind: TremorKind::CloseInquestSplit,
            metric: (m * 1000.0).round() / 1000.0,
            threshold: thresholds.inquest_margin_max,
            detail: format!(
                "narrow inquest tally margin ({} vs {})",
                input.inquest_advocate_tallies, input.inquest_skeptic_tallies
            ),
        });
    }
    if let Some(hr) = high_hearsay {
        tags.push(TremorTag {
            kind: TremorKind::CloseInquestSplit,
            metric: (hr * 1000.0).round() / 1000.0,
            threshold: thresholds.hearsay_ratio_min,
            detail: format!(
                "high inquest hearsay_struck ratio ({}/{})",
                input.inquest_hearsay_struck, total_claims
            ),
        });
    }

    // 5. surprisal_variance (finite non-negative variance above model baseline mu_0 > threshold)
    if let Some(sv) = input.surprisal_variance {
        let centered_sv = (sv - baseline.mu_surprisal_variance).max(0.0);
        if centered_sv > thresholds.surprisal_variance_max {
            tags.push(TremorTag {
                kind: TremorKind::SurprisalVariance,
                metric: (centered_sv * 1000.0).round() / 1000.0,
                threshold: thresholds.surprisal_variance_max,
                detail: format!("surprisal variance {centered_sv:.3} above model baseline exceeded threshold"),
            });
        }
    }

    tags.truncate(MAX_TREMOR_TAGS);

    let clean_run_id = redact_s7_text(&input.run_id);
    let clean_ritual = redact_s7_text(&input.ritual);
    let aspect = if input.aspect_digest.trim().is_empty() {
        sha256_hex(format!("{clean_ritual}:{clean_run_id}").as_bytes())
    } else {
        redact_s7_text(input.aspect_digest.trim())
    };
    let clean_summary = redact_s7_text(&input.summary);
    let tag_names: Vec<&str> = tags.iter().map(|t| t.kind.as_str()).collect();
    let tag_csv = if tag_names.is_empty() {
        "none".to_string()
    } else {
        tag_names.join(",")
    };
    let tremor_id = format!(
        "tremor-{}",
        &sha256_hex(format!("{clean_run_id}|{aspect}|{tag_csv}").as_bytes())[..12]
    );
    let primary_kind = tags.first().map(|t| t.kind.as_str()).unwrap_or("none");
    let primary_value = tags.first().map(|t| t.metric).unwrap_or(0.0);
    let marain_wire = format!(
        "@tremor kind={} subject={} value={:.3}",
        marain_atom(primary_kind),
        marain_atom(&aspect),
        primary_value,
    );

    Ok(TremorRecord {
        tremor_id,
        run_id: clean_run_id,
        ritual: clean_ritual,
        aspect_digest: aspect,
        tags,
        marain_wire,
        summary: clean_summary,
        mana_spent: 0,
        detected_at: now_ms(),
    }
    .sanitized_for_storage())
}

pub fn save_tremor(state_dir: &Path, tremor: &TremorRecord) -> Result<PathBuf, RpcErr> {
    validate_record_id(&tremor.tremor_id, "tremor")?;
    let clean = tremor.clone().sanitized_for_storage();
    write_atomic_json(state_dir, "tremors", &clean.tremor_id, &clean)
}

pub fn list_tremors(state_dir: &Path) -> Result<Vec<TremorRecord>, RpcErr> {
    let items: Vec<TremorRecord> = list_json_files(state_dir, "tremors", None, MAX_TREMORS_LIST)?;
    Ok(items
        .into_iter()
        .map(TremorRecord::sanitized_for_read)
        .collect())
}

// ----------------------------------------------------------------- Brace

/// Rising-strain fault record supplied to `summonr brace <fault>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaultSpec {
    pub fault_id: String,
    pub aspect_digest: String,
    #[serde(default)]
    pub sigils: Vec<String>,
    #[serde(default)]
    pub taint_edges: Vec<String>,
    #[serde(default)]
    pub motif_hashes: Vec<String>,
    pub strain_score: f64,
    #[serde(default = "default_trend")]
    pub trend: String, // "rising" | "steady" | "cooling"
    #[serde(default)]
    pub target_banes: Vec<String>,
    #[serde(default)]
    pub summary: String,
}

fn default_trend() -> String {
    "rising".to_string()
}

impl FaultSpec {
    pub fn validate(&self) -> Result<(), RpcErr> {
        validate_record_id(&self.fault_id, "fault")?;
        if self.aspect_digest.trim().is_empty() || self.aspect_digest.len() > 256 {
            return Err(RpcErr::invalid(
                "fault aspect_digest must be non-empty and <= 256 bytes",
            ));
        }
        if !self.strain_score.is_finite() || !(0.0..=1.0).contains(&self.strain_score) {
            return Err(RpcErr::invalid(
                "fault strain_score must be a finite float in [0.0, 1.0]",
            ));
        }
        if !matches!(self.trend.as_str(), "rising" | "steady" | "cooling") {
            return Err(RpcErr::invalid(
                "fault trend must be one of: rising, steady, cooling",
            ));
        }
        if self.target_banes.is_empty() || self.target_banes.len() > 32 {
            return Err(RpcErr::invalid(
                "fault must reference 1..=32 target_banes for Thymic temper selection",
            ));
        }
        Ok(())
    }
}

/// Preemptive hardening proposal synthesized by `summonr brace <fault>`.
/// NEVER auto-activates into hard `ward`; requires `temper` (`proof`) + explicit
/// owner permit via `cantrip_activate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BraceReport {
    pub fault_id: String,
    pub strain_score: f64,
    pub trend: String,
    pub candidate: CantripCandidate,
    pub temper_report: TemperReport,
    pub offering_eligible: bool,
    pub activated: bool,
    pub requires_owner_permit: bool,
    pub mana_spent: u64,
    pub summary: String,
}

/// Synthesize an unactivated `CantripCandidate` from a [`FaultSpec`].
pub fn synthesize_brace_candidate(fault: &FaultSpec) -> Result<CantripCandidate, RpcErr> {
    fault.validate()?;
    let clean_aspect = redact_s7_text(fault.aspect_digest.trim());
    let mut sigils: Vec<String> = fault.sigils.iter().map(|s| redact_s7_text(s)).collect();
    let taint_edges: Vec<String> = fault.taint_edges.iter().map(|s| redact_s7_text(s)).collect();
    let motif_hashes: Vec<String> = fault
        .motif_hashes
        .iter()
        .map(|s| redact_s7_text(s))
        .collect();
    if sigils.is_empty() && taint_edges.is_empty() && motif_hashes.is_empty() {
        sigils.push(format!("aspect:{clean_aspect}"));
    }
    let cand = CantripCandidate {
        candidate_id: format!("brace-{}", fault.fault_id),
        name: format!("brace-guard-{}", fault.fault_id),
        target_banes: fault
            .target_banes
            .iter()
            .map(|s| redact_s7_text(s))
            .collect(),
        match_pattern: AspectPattern {
            sigils,
            taint_edges,
            motif_hashes,
        },
        action: "hold".to_string(),
        pierce_target: None,
    };
    cand.validate()?;
    Ok(cand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r20_0002_tremor_redacts_run_id_ritual_aspect_and_emits_marain_v03_wire() {
        let canary = format!("sk-{}", "FAKECANARY1234567890abcdef");
        let input = FoqaEnvelopeInput {
            run_id: format!("run-Authorization: Bearer {canary}"),
            ritual: format!("ritual-token={canary}"),
            aspect_digest: format!("asp-{canary}"),
            inquest_advocate_tallies: 2,
            inquest_skeptic_tallies: 2,
            inquest_hearsay_struck: 6,
            summary: format!("summary with {canary}"),
            ..Default::default()
        };
        let rec = detect_tremors(&input, &FoqaThresholds::default()).expect("detect_tremors");
        assert!(!rec.run_id.contains(&canary), "run_id leaked: {}", rec.run_id);
        assert!(!rec.ritual.contains(&canary), "ritual leaked: {}", rec.ritual);
        assert!(
            !rec.aspect_digest.contains(&canary),
            "aspect_digest leaked: {}",
            rec.aspect_digest
        );
        assert!(!rec.marain_wire.contains(&canary), "marain_wire leaked: {}", rec.marain_wire);

        // Verify canonical Marain v0.3 @tremor wire format: @tremor kind=... subject=... value=...
        let parts: Vec<&str> = rec.marain_wire.split_whitespace().collect();
        assert_eq!(parts.len(), 4, "expected 4 tokens in {}", rec.marain_wire);
        assert_eq!(parts[0], "@tremor");
        assert!(parts[1].starts_with("kind="), "{}", rec.marain_wire);
        assert!(parts[2].starts_with("subject="), "{}", rec.marain_wire);
        assert!(parts[3].starts_with("value="), "{}", rec.marain_wire);

        // Verify both narrow_margin AND high_hearsay fired independently!
        let close_tags: Vec<&TremorTag> = rec
            .tags
            .iter()
            .filter(|t| t.kind == TremorKind::CloseInquestSplit)
            .collect();
        assert_eq!(close_tags.len(), 2, "both narrow_margin and high_hearsay must fire: {close_tags:?}");
        assert!(close_tags.iter().any(|t| t.detail.contains("narrow inquest tally margin")));
        assert!(close_tags.iter().any(|t| t.detail.contains("high inquest hearsay_struck ratio")));

        // Verify sanitized_for_read also redacts raw loaded records.
        let mut dirty = rec.clone();
        dirty.run_id = format!("Bearer {canary}");
        dirty.ritual = format!("password={canary}");
        dirty.aspect_digest = format!("api_key={canary}");
        let cleaned = dirty.sanitized_for_read();
        assert!(!cleaned.run_id.contains(&canary));
        assert!(!cleaned.ritual.contains(&canary));
        assert!(!cleaned.aspect_digest.contains(&canary));
    }

    #[test]
    fn r20_0002_thresholds_and_fault_spec_validation() {
        let bad_retry = FoqaThresholds {
            retry_pressure_min: 0,
            ..Default::default()
        };
        assert!(bad_retry.validate().is_err());

        let bad_mana = FoqaThresholds {
            mana_ceiling_ratio: 1.5,
            ..Default::default()
        };
        assert!(bad_mana.validate().is_err());

        let bad_mana_zero = FoqaThresholds {
            mana_ceiling_ratio: 0.0,
            ..Default::default()
        };
        assert!(bad_mana_zero.validate().is_err());

        let empty_aspect = FaultSpec {
            fault_id: "fault-1".into(),
            aspect_digest: "   ".into(),
            sigils: vec![],
            taint_edges: vec![],
            motif_hashes: vec![],
            strain_score: 0.7,
            trend: "rising".into(),
            target_banes: vec!["bane-1".into()],
            summary: String::new(),
        };
        assert!(empty_aspect.validate().is_err());

        // Also verify synthesize_brace_candidate S7-redacts FaultSpec fields.
        let canary = format!("sk-{}", "FAKECANARY99887766554433");
        let secret_fault = FaultSpec {
            fault_id: "fault-2".into(),
            aspect_digest: format!("asp-{canary}"),
            sigils: vec![],
            taint_edges: vec![],
            motif_hashes: vec![],
            strain_score: 0.8,
            trend: "rising".into(),
            target_banes: vec!["bane-1".into()],
            summary: String::new(),
        };
        let cand = synthesize_brace_candidate(&secret_fault).expect("synthesize_brace_candidate");
        assert!(
            cand.match_pattern
                .sigils
                .iter()
                .all(|s| !s.contains(&canary)),
            "secret leaked into candidate sigils: {:?}",
            cand.match_pattern.sigils
        );
    }
}
