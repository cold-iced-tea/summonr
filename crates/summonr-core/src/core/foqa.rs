//! Core RPC handlers for Pitch #4 — 0-Mana FOQA `tremor` detector &
//! preemptive `summonr brace <fault>` hardening proposals.
//!
//! Security boundaries:
//! - `tremor_detect` runs strictly at `0` mana (zero model calls), S7-redacts
//!   all persisted text, and writes to `0o700`/`0o600` symlink-safe
//!   `state/tremors/`.
//! - `brace_fault` is owner-only, routes the synthesized candidate through
//!   `temper_with_verifier` (`proof | gilt`), and NEVER auto-activates a hard
//!   `ward` or mutates ritual/policy files (`activated: false`,
//!   `requires_owner_permit: true`).

use super::*;
use crate::foqa::{
    detect_tremors, list_tremors, save_tremor, synthesize_brace_candidate, BraceReport, FaultSpec,
    FoqaEnvelopeInput, FoqaThresholds,
};
use crate::immunity::{PierceVerifier, ScryPierceCli, TemperVerdict};
use crate::sidecar::redact_s7_text;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TremorDetectReq {
    input: FoqaEnvelopeInput,
    #[serde(default)]
    thresholds: FoqaThresholds,
    #[serde(default = "default_persist")]
    persist: bool,
}

fn default_persist() -> bool {
    true
}

impl requests::Validate for TremorDetectReq {
    fn validate(&self) -> Result<(), String> {
        self.thresholds.validate().map_err(|e| e.message)?;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BraceFaultReq {
    fault: FaultSpec,
    #[serde(default)]
    repo_root: Option<String>,
}

impl requests::Validate for BraceFaultReq {
    fn validate(&self) -> Result<(), String> {
        self.fault.validate().map_err(|e| e.message)?;
        Ok(())
    }
}

fn require_owner_for(method: &str) -> Result<(), RpcErr> {
    let who = principal::require_principal()?;
    if !matches!(who, principal::PrincipalId::Owner) {
        return Err(RpcErr::new(
            "not_authorized",
            4,
            format!("`{method}` requires the owner principal; non-owner `{who}` is denied"),
        ));
    }
    Ok(())
}

impl Core {
    /// 0-mana deterministic FOQA precursor detector on passing run records.
    pub(super) fn tremor_detect(&self, params: Value) -> Result<Value, RpcErr> {
        let req: TremorDetectReq = decode(params)?;
        let record = detect_tremors(&req.input, &req.thresholds)?;
        if req.persist && !record.tags.is_empty() {
            save_tremor(&self.paths.state, &record)?;
        }
        Ok(serde_json::to_value(record.sanitized_for_read()).unwrap_or(Value::Null))
    }

    pub(super) fn tremor_list(&self, params: Value) -> Result<Value, RpcErr> {
        let _: requests::Empty = decode(params)?;
        let tremors = list_tremors(&self.paths.state)?;
        Ok(json!({ "tremors": tremors }))
    }

    /// Synthesize a preemptive `offering` candidate from a rising-strain
    /// `fault`, route it through `temper_with_verifier` (`proof | gilt`), and
    /// return an **unactivated** [`BraceReport`] (`activated: false`).
    pub fn brace_fault_with_verifier(
        &self,
        fault: &FaultSpec,
        pierce: &dyn PierceVerifier,
        repo_root: Option<&Path>,
    ) -> Result<BraceReport, RpcErr> {
        require_owner_for("brace_fault")?;
        let candidate = synthesize_brace_candidate(fault)?;
        let temper_report = self.temper_with_verifier(&candidate, pierce, repo_root)?;
        let offering_eligible =
            temper_report.verdict == TemperVerdict::Proof && temper_report.offering_eligible;
        self.record_audit(
            "foqa.brace_fault",
            &fault.fault_id,
            temper_report.verdict.as_str(),
            json!({
                "candidate_id": candidate.candidate_id,
                "offering_eligible": offering_eligible,
                "activated": false,
            }),
        );
        Ok(BraceReport {
            fault_id: fault.fault_id.clone(),
            strain_score: fault.strain_score,
            trend: fault.trend.clone(),
            candidate,
            temper_report,
            offering_eligible,
            activated: false,
            requires_owner_permit: true,
            mana_spent: 0,
            summary: redact_s7_text(&fault.summary),
        })
    }

    /// Owner-only RPC: `brace_fault` using the real `ScryPierceCli` verifier.
    pub(super) fn brace_fault(&self, params: Value) -> Result<Value, RpcErr> {
        require_owner_for("brace_fault")?;
        let req: BraceFaultReq = decode(params)?;
        let repo_root = self.resolve_confined_repo_root("brace_fault", req.repo_root.as_deref())?;
        let cli = ScryPierceCli::default();
        let report = self.brace_fault_with_verifier(&req.fault, &cli, repo_root.as_deref())?;
        Ok(serde_json::to_value(report).unwrap_or(Value::Null))
    }
}
