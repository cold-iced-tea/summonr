//! Pitch #5 — Anti-Wireheading Actuarial Calibration & Earned Mana Pool
//! (`wager`, `repute`, `stipend`, `forfeit`).
//!
//! Plain Engineering Twins:
//! - `wager`: optional calibrated confidence stake in `[0.0, 1.0]`
//!   (`UNKNOWN` / abstain carries zero wager and zero forfeit cost)
//! - `repute`: deterministic actuarial calibration score computed strictly in
//!   Rust from cryptographically verified signed `epitaph`s, owner `emend`s,
//!   and `blot`s
//! - `stipend`: earned `mana` pool headroom (`<= owner_hard_ceiling`) derived
//!   from `repute`
//! - `forfeit`: immediate asymmetric penalty on high-wager `blot` or owner
//!   `emend` that slashes `mana` pool/`stipend` and snaps `ward` / approval
//!   floor back to `always`

use crate::rpc::RpcErr;
use crate::sidecar::{
    read_json_file, redact_s7_text, refuse_symlink, validate_record_id, write_atomic_json,
};
use crate::util::now_ms;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const MAX_RELIABILITY_BINS: usize = 20;
pub const DEFAULT_RELIABILITY_BINS: usize = 10;
pub const DEFAULT_HIGH_WAGER_THRESHOLD: f64 = 0.80;
pub const MAX_OBSERVATIONS_WINDOW: usize = 256;
pub const MAX_FORFEIT_HISTORY: usize = 64;

/// Validate a calibrated confidence `wager` strictly in `[0.0, 1.0]`.
/// Rejects `NaN`, `Inf`, negative (including `-0.0`), or `> 1.0` values fail-closed.
pub fn validate_wager(wager: f64) -> Result<f64, RpcErr> {
    if !wager.is_finite() || wager.is_sign_negative() || !(0.0..=1.0).contains(&wager) {
        return Err(RpcErr::invalid(format!(
            "wager must be a finite non-negative float in [0.0, 1.0]; got `{wager}`"
        )));
    }
    Ok(wager)
}

/// Cryptographically verified outcome kind fed into the actuarial engine.
/// Never derived from self-reported model prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WagerOutcome {
    /// Verified clean signed epitaph (`outcome == "returned"`).
    VerifiedPass,
    /// Verified failed / blotted signed epitaph.
    Blot,
    /// Verified owner `emend` petition epitaph.
    OwnerEmend,
    /// `UNKNOWN` / abstain — zero wager, zero `repute` penalty, zero `forfeit`.
    Abstain,
}

impl WagerOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            WagerOutcome::VerifiedPass => "verified_pass",
            WagerOutcome::Blot => "blot",
            WagerOutcome::OwnerEmend => "owner_emend",
            WagerOutcome::Abstain => "abstain",
        }
    }
}

/// Owner-configured bounds for earned `stipend` and `forfeit` threshold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActuarialPolicy {
    #[serde(default = "default_floor_requests")]
    pub baseline_requests: u64,
    #[serde(default = "default_floor_tokens")]
    pub baseline_tokens: u64,
    #[serde(default = "default_floor_time_ms")]
    pub baseline_time_ms: u64,
    #[serde(default = "default_ceil_requests")]
    pub owner_hard_ceiling_requests: u64,
    #[serde(default = "default_ceil_tokens")]
    pub owner_hard_ceiling_tokens: u64,
    #[serde(default = "default_ceil_time_ms")]
    pub owner_hard_ceiling_time_ms: u64,
    #[serde(default = "default_high_wager_threshold")]
    pub high_wager_threshold: f64,
    #[serde(default = "default_num_bins")]
    pub num_bins: usize,
}

fn default_floor_requests() -> u64 {
    2
}
fn default_floor_tokens() -> u64 {
    4_000
}
fn default_floor_time_ms() -> u64 {
    10_000
}
fn default_ceil_requests() -> u64 {
    20
}
fn default_ceil_tokens() -> u64 {
    100_000
}
fn default_ceil_time_ms() -> u64 {
    120_000
}
fn default_high_wager_threshold() -> f64 {
    DEFAULT_HIGH_WAGER_THRESHOLD
}
fn default_num_bins() -> usize {
    DEFAULT_RELIABILITY_BINS
}

impl Default for ActuarialPolicy {
    fn default() -> Self {
        Self {
            baseline_requests: default_floor_requests(),
            baseline_tokens: default_floor_tokens(),
            baseline_time_ms: default_floor_time_ms(),
            owner_hard_ceiling_requests: default_ceil_requests(),
            owner_hard_ceiling_tokens: default_ceil_tokens(),
            owner_hard_ceiling_time_ms: default_ceil_time_ms(),
            high_wager_threshold: DEFAULT_HIGH_WAGER_THRESHOLD,
            num_bins: DEFAULT_RELIABILITY_BINS,
        }
    }
}

impl ActuarialPolicy {
    pub fn validate(&self) -> Result<(), RpcErr> {
        if self.baseline_requests > self.owner_hard_ceiling_requests {
            return Err(RpcErr::invalid(
                "baseline_requests must not exceed owner_hard_ceiling_requests",
            ));
        }
        if self.baseline_tokens > self.owner_hard_ceiling_tokens {
            return Err(RpcErr::invalid(
                "baseline_tokens must not exceed owner_hard_ceiling_tokens",
            ));
        }
        if self.baseline_time_ms > self.owner_hard_ceiling_time_ms {
            return Err(RpcErr::invalid(
                "baseline_time_ms must not exceed owner_hard_ceiling_time_ms",
            ));
        }
        if !self.high_wager_threshold.is_finite()
            || self.high_wager_threshold <= 0.0
            || self.high_wager_threshold > 1.0
        {
            return Err(RpcErr::invalid(
                "high_wager_threshold must be a finite float in (0.0, 1.0]",
            ));
        }
        if self.num_bins == 0 || self.num_bins > MAX_RELIABILITY_BINS {
            return Err(RpcErr::invalid(format!(
                "num_bins must be in 1..={MAX_RELIABILITY_BINS}"
            )));
        }
        Ok(())
    }
}

/// Earned `mana` pool headroom strictly clamped to `<= owner_hard_ceiling`.
/// Locked canonical `summonr-actuarial/1` `stipend` wire shape:
/// `{ "earned": <u64>, "owner_hard_ceiling": <u64>, "requests": <u64>, "tokens": <u64>, "time_ms": <u64> }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stipend {
    #[serde(default)]
    pub earned: u64,
    #[serde(default)]
    pub owner_hard_ceiling: u64,
    pub requests: u64,
    pub tokens: u64,
    pub time_ms: u64,
}

/// Compute earned `stipend` from `repute` and `policy`, enforcing the hard
/// invariant `stipend <= owner_hard_ceiling` even for `repute == 1.0` or any
/// multiplier. When `forfeited` is true, returns the conservative baseline floor.
pub fn compute_stipend(repute: f64, policy: &ActuarialPolicy, forfeited: bool) -> Stipend {
    let eff_repute = if forfeited || !repute.is_finite() {
        0.0
    } else {
        repute.clamp(0.0, 1.0)
    };
    let lerp_clamped = |floor: u64, ceiling: u64| -> u64 {
        let lo = floor.min(ceiling);
        let span = ceiling.saturating_sub(lo);
        let earned = lo.saturating_add(((span as f64) * eff_repute).round() as u64);
        earned.min(ceiling)
    };
    let requests = lerp_clamped(policy.baseline_requests, policy.owner_hard_ceiling_requests);
    let tokens = lerp_clamped(policy.baseline_tokens, policy.owner_hard_ceiling_tokens);
    let time_ms = lerp_clamped(policy.baseline_time_ms, policy.owner_hard_ceiling_time_ms);
    let ceiling_tokens = policy.owner_hard_ceiling_tokens;
    Stipend {
        earned: tokens.min(ceiling_tokens),
        owner_hard_ceiling: ceiling_tokens,
        requests,
        tokens,
        time_ms,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifiedObservation {
    pub epitaph_hash: String,
    pub outcome: WagerOutcome,
    pub wager: f64,
    pub observed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForfeitEvent {
    pub forfeit_id: String,
    pub subject: String,
    pub epitaph_hash: String,
    pub wager: f64,
    pub reason: String,
    pub slashed_to_floor: bool,
    pub ward_snapped_to: String,
    pub recorded_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReliabilityBin {
    pub bin_index: usize,
    pub lower: f64,
    pub upper: f64,
    #[serde(default)]
    pub wager_low: f64,
    #[serde(default)]
    pub wager_high: f64,
    pub count: u64,
    pub mean_wager: f64,
    pub empirical_truth_rate: f64,
    pub forfeit_count: u64,
}

/// Persisted actuarial state for a subject (familiar or ritual) stored in
/// `state/actuarial/<subject>.json` (`0o700` dir, `0o600` atomic file).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActuarialLedger {
    pub subject: String,
    pub repute: f64,
    pub abstain_count: u64,
    pub forfeited: bool,
    /// Approval floor (`"model"` or `"always"`); snapped to `"always"` on `forfeit`.
    pub ward_floor: String,
    pub hold: bool,
    pub policy: ActuarialPolicy,
    pub observations: Vec<VerifiedObservation>,
    pub forfeits: Vec<ForfeitEvent>,
    /// Deduplication set of already-ingested signed epitaph hashes to prevent
    /// replay inflation of `repute`.
    #[serde(default)]
    pub observed_epitaphs: BTreeSet<String>,
    pub updated_at: i64,
}

impl ActuarialLedger {
    pub fn new(subject: String, policy: ActuarialPolicy) -> Self {
        Self {
            subject,
            repute: 0.0, // Conservative baseline for new/uncalibrated subjects.
            abstain_count: 0,
            forfeited: false,
            ward_floor: "model".to_string(),
            hold: false,
            policy,
            observations: Vec::new(),
            forfeits: Vec::new(),
            observed_epitaphs: BTreeSet::new(),
            updated_at: now_ms(),
        }
    }

    /// Record a cryptographically verified observation and update `repute`,
    /// `stipend`, and (if high-wager `blot` or `owner_emend`) trigger immediate
    /// `forfeit` + `ward` snap-back to `always` (`hold: true`).
    pub fn record_verified(
        &mut self,
        epitaph_hash: String,
        outcome: WagerOutcome,
        wager: Option<f64>,
        now: i64,
    ) -> Result<Option<ForfeitEvent>, RpcErr> {
        self.policy.validate()?;

        let w = validate_wager(wager.unwrap_or(0.0))?;

        // Anti-wireheading: reject duplicate signed-epitaph replay fail-closed
        // on ALL outcomes (including Abstain) so replaying an epitaph cannot
        // inflate `repute` or `abstain_count`.
        if self.observed_epitaphs.contains(&epitaph_hash)
            || self
                .observations
                .iter()
                .any(|o| o.epitaph_hash == epitaph_hash)
        {
            return Err(RpcErr::invalid(format!(
                "anti-wireheading refusal: duplicate epitaph `{epitaph_hash}` replay rejected"
            )));
        }
        self.observed_epitaphs.insert(epitaph_hash.clone());

        // `UNKNOWN` / abstain carries zero wager, zero repute penalty, zero forfeit!
        if outcome == WagerOutcome::Abstain {
            self.bound_observed_epitaphs(&epitaph_hash);
            self.abstain_count = self.abstain_count.saturating_add(1);
            self.updated_at = now;
            return Ok(None);
        }

        self.observations.push(VerifiedObservation {
            epitaph_hash: epitaph_hash.clone(),
            outcome,
            wager: w,
            observed_at: now,
        });
        if self.observations.len() > MAX_OBSERVATIONS_WINDOW {
            let drain_n = self.observations.len() - MAX_OBSERVATIONS_WINDOW;
            for evicted in self.observations.drain(0..drain_n) {
                self.observed_epitaphs.remove(&evicted.epitaph_hash);
            }
        }
        self.bound_observed_epitaphs(&epitaph_hash);

        // Check immediate asymmetric `forfeit` on high-wager blot or owner emend.
        let is_failure = matches!(outcome, WagerOutcome::Blot | WagerOutcome::OwnerEmend);
        let forfeit = if is_failure && w >= self.policy.high_wager_threshold {
            self.forfeited = true;
            self.repute = 0.0;
            self.ward_floor = "always".to_string();
            self.hold = true;
            let ev = ForfeitEvent {
                forfeit_id: format!("forfeit-{}-{}", self.forfeits.len() + 1, now),
                subject: redact_s7_text(&self.subject),
                epitaph_hash: redact_s7_text(&epitaph_hash),
                wager: w,
                reason: redact_s7_text(outcome.as_str()),
                slashed_to_floor: true,
                ward_snapped_to: "always".to_string(),
                recorded_at: now,
            };
            self.forfeits.push(ev.clone());
            if self.forfeits.len() > MAX_FORFEIT_HISTORY {
                let drain_n = self.forfeits.len() - MAX_FORFEIT_HISTORY;
                self.forfeits.drain(0..drain_n);
            }
            Some(ev)
        } else {
            if !self.forfeited {
                self.repute = recompute_repute(&self.observations);
            }
            None
        };

        self.updated_at = now;
        Ok(forfeit)
    }

    fn bound_observed_epitaphs(&mut self, keep: &str) {
        if self.observed_epitaphs.len() <= MAX_OBSERVATIONS_WINDOW {
            return;
        }
        let active: BTreeSet<&str> = self
            .observations
            .iter()
            .map(|o| o.epitaph_hash.as_str())
            .collect();
        let stale: Vec<String> = self
            .observed_epitaphs
            .iter()
            .filter(|h| h.as_str() != keep && !active.contains(h.as_str()))
            .cloned()
            .collect();
        for h in stale {
            if self.observed_epitaphs.len() <= MAX_OBSERVATIONS_WINDOW {
                break;
            }
            self.observed_epitaphs.remove(&h);
        }
        while self.observed_epitaphs.len() > MAX_OBSERVATIONS_WINDOW {
            let victim = self
                .observed_epitaphs
                .iter()
                .find(|h| h.as_str() != keep)
                .cloned();
            match victim {
                Some(h) => {
                    self.observed_epitaphs.remove(&h);
                }
                None => break,
            }
        }
    }

    /// Build a `summonr-actuarial/1` calibration snapshot for `scry` and CLI
    /// inspection (strictly bounded `<= 20` bins, finite floats only, S7-redacted).
    pub fn snapshot(&self) -> ActuarialSnapshot {
        let stipend = compute_stipend(self.repute, &self.policy, self.forfeited);
        let owner_hard_ceiling = Stipend {
            earned: self.policy.owner_hard_ceiling_tokens,
            owner_hard_ceiling: self.policy.owner_hard_ceiling_tokens,
            requests: self.policy.owner_hard_ceiling_requests,
            tokens: self.policy.owner_hard_ceiling_tokens,
            time_ms: self.policy.owner_hard_ceiling_time_ms,
        };
        let num_bins = self.policy.num_bins.clamp(1, MAX_RELIABILITY_BINS);
        let bins = build_reliability_bins(
            &self.observations,
            num_bins,
            self.policy.high_wager_threshold,
        );
        ActuarialSnapshot {
            format: "summonr-actuarial/1".to_string(),
            subject: redact_s7_text(&self.subject),
            repute: if self.repute.is_finite() {
                (self.repute.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0
            } else {
                0.0
            },
            stipend,
            owner_hard_ceiling,
            forfeited: self.forfeited,
            ward_floor: self.ward_floor.clone(),
            hold: self.hold,
            abstain_count: self.abstain_count,
            observation_count: self.observations.len() as u64,
            reliability_bins: bins,
            forfeits: self
                .forfeits
                .iter()
                .map(|f| ForfeitEvent {
                    forfeit_id: redact_s7_text(&f.forfeit_id),
                    subject: redact_s7_text(&f.subject),
                    epitaph_hash: redact_s7_text(&f.epitaph_hash),
                    wager: f.wager,
                    reason: redact_s7_text(&f.reason),
                    slashed_to_floor: f.slashed_to_floor,
                    ward_snapped_to: redact_s7_text(&f.ward_snapped_to),
                    recorded_at: f.recorded_at,
                })
                .collect(),
            updated_at: self.updated_at,
        }
    }
}

/// Strictly proper Brier calibration score in `[0.0, 1.0]`:
/// `repute = 1.0 - mean((wager - y)^2)` where `y = 1.0` for `VerifiedPass` and
/// `y = 0.0` for `Blot` / `OwnerEmend`.
fn recompute_repute(obs: &[VerifiedObservation]) -> f64 {
    if obs.is_empty() {
        return 0.0;
    }
    let mut sum_sq_err = 0.0f64;
    let mut n = 0usize;
    for o in obs {
        if o.outcome == WagerOutcome::Abstain || !o.wager.is_finite() {
            continue;
        }
        let y = if o.outcome == WagerOutcome::VerifiedPass {
            1.0
        } else {
            0.0
        };
        let err = o.wager.clamp(0.0, 1.0) - y;
        sum_sq_err += err * err;
        n += 1;
    }
    if n == 0 {
        return 0.0;
    }
    let brier = sum_sq_err / (n as f64);
    (1.0 - brier).clamp(0.0, 1.0)
}

fn build_reliability_bins(
    obs: &[VerifiedObservation],
    num_bins: usize,
    high_wager_threshold: f64,
) -> Vec<ReliabilityBin> {
    let k = num_bins.clamp(1, MAX_RELIABILITY_BINS);
    let mut counts = vec![0u64; k];
    let mut sum_w = vec![0.0f64; k];
    let mut sum_y = vec![0.0f64; k];
    let mut forfeits = vec![0u64; k];

    for o in obs {
        if o.outcome == WagerOutcome::Abstain || !o.wager.is_finite() {
            continue;
        }
        let w = o.wager.clamp(0.0, 1.0);
        let idx = ((w * (k as f64)).floor() as usize).min(k - 1);
        counts[idx] += 1;
        sum_w[idx] += w;
        if o.outcome == WagerOutcome::VerifiedPass {
            sum_y[idx] += 1.0;
        } else if w >= high_wager_threshold {
            forfeits[idx] += 1;
        }
    }

    (0..k)
        .map(|i| {
            let lower = (i as f64) / (k as f64);
            let upper = ((i + 1) as f64) / (k as f64);
            let c = counts[i];
            let mean_wager = if c > 0 { sum_w[i] / (c as f64) } else { 0.0 };
            let empirical_truth_rate = if c > 0 { sum_y[i] / (c as f64) } else { 0.0 };
            let lo = (lower * 1000.0).round() / 1000.0;
            let hi = (upper * 1000.0).round() / 1000.0;
            ReliabilityBin {
                bin_index: i,
                lower: lo,
                upper: hi,
                wager_low: lo,
                wager_high: hi,
                count: c,
                mean_wager: (mean_wager * 1000.0).round() / 1000.0,
                empirical_truth_rate: (empirical_truth_rate * 1000.0).round() / 1000.0,
                forfeit_count: forfeits[i],
            }
        })
        .collect()
}

/// Exported JSON calibration snapshot (`format: "summonr-actuarial/1"`) for
/// `scry` Governance Cockpit reliability curve & headroom rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActuarialSnapshot {
    pub format: String,
    pub subject: String,
    pub repute: f64,
    pub stipend: Stipend,
    pub owner_hard_ceiling: Stipend,
    pub forfeited: bool,
    pub ward_floor: String,
    pub hold: bool,
    pub abstain_count: u64,
    pub observation_count: u64,
    pub reliability_bins: Vec<ReliabilityBin>,
    pub forfeits: Vec<ForfeitEvent>,
    pub updated_at: i64,
}

// --------------------------------------------------------- sidecar persistence

pub fn save_actuarial_ledger(state_dir: &Path, ledger: &ActuarialLedger) -> Result<PathBuf, RpcErr> {
    validate_record_id(&ledger.subject, "actuarial subject")?;
    write_atomic_json(state_dir, "actuarial", &ledger.subject, ledger)
}

pub fn load_actuarial_ledger(state_dir: &Path, subject: &str) -> Result<Option<ActuarialLedger>, RpcErr> {
    validate_record_id(subject, "actuarial subject")?;
    refuse_symlink(state_dir)?;
    let dir = state_dir.join("actuarial");
    refuse_symlink(&dir)?;
    let path = dir.join(format!("{subject}.json"));
    let ledger: ActuarialLedger = match read_json_file(&path) {
        Ok(l) => l,
        Err(e) if e.code == "not_found" => return Ok(None),
        Err(e) => return Err(e),
    };
    ledger.policy.validate()?;
    Ok(Some(ledger))
}
