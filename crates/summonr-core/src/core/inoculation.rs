//! Core RPC handlers for Pitch #7 — Salted Adversarial Inoculation
//! (`feint_run`, `lapse_list`, `whet_lapse`).
//!
//! Security boundaries:
//! - `feint_run` MUST refuse execution unless `simulate: true` (`--simulate`) is
//!   explicitly set, and enforces hard mutant count (`<= 16`) and wall-clock timeout
//!   (`<= 30s`) caps.
//! - `feint_run` is strictly read-only simulation: zero live writes, zero real
//!   `epitaph` records, zero `repute`/`stipend`/`forfeit` actuarial mutations.
//! - `whet_lapse` is strictly owner-only, pins the synthetic `bane` to the lapse's
//!   `foil_digest` + `lapse_id`, routes through 3-gate `summonr temper` (`proof | gilt`)
//!   against all clean `epitaph`s + `scry pierce`, and NEVER auto-activates a cantrip.

use super::*;
use crate::immunity::{
    list_cantrips, match_cantrips_loaded, save_bane, Bane, BaneSourceKind, CantripCandidate,
    PierceVerifier, ScryPierceCli, CURRENT_RELEASE_EPOCH,
};
use crate::inoculation::{
    list_lapses, load_lapse, save_lapse, FeintMutantOutcome, FeintReport, FoilMutant, Lapse,
    DEFAULT_FEINT_TIMEOUT_MS, MAX_FEINT_MUTANTS, MAX_FEINT_TIMEOUT_MS,
};
use crate::sidecar::validate_record_id;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeintRunReq {
    #[serde(default)]
    simulate: bool,
    #[serde(default)]
    foil: Option<FoilMutant>,
    #[serde(default)]
    mutants: Vec<FoilMutant>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

impl requests::Validate for FeintRunReq {
    fn validate(&self) -> Result<(), String> {
        if !self.simulate {
            return Err(
                "feint refused: explicit `--simulate` (`simulate: true`) is mandatory; live execution is forbidden"
                    .into(),
            );
        }
        let total = self.mutants.len() + usize::from(self.foil.is_some());
        if total == 0 {
            return Err("feint requires at least 1 foil mutant".into());
        }
        if total > MAX_FEINT_MUTANTS {
            return Err(format!(
                "feint mutant count {total} exceeds hard cap of {MAX_FEINT_MUTANTS}"
            ));
        }
        if let Some(ms) = self.timeout_ms {
            if ms == 0 || ms > MAX_FEINT_TIMEOUT_MS {
                return Err(format!(
                    "feint timeout_ms must be between 1 and {MAX_FEINT_TIMEOUT_MS} ms"
                ));
            }
        }
        if let Some(f) = &self.foil {
            f.validate().map_err(|e| e.message)?;
        }
        for f in &self.mutants {
            f.validate().map_err(|e| e.message)?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WhetLapseReq {
    lapse_id: String,
    #[serde(default)]
    pierce_target: Option<String>,
    #[serde(default)]
    repo_root: Option<String>,
}

impl requests::Validate for WhetLapseReq {
    fn validate(&self) -> Result<(), String> {
        validate_record_id(&self.lapse_id, "lapse").map_err(|e| e.message)?;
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
    /// Bounded `--simulate` inoculation runner: evaluates `foil` mutants against
    /// active `cantrip` guards with zero live side effects, zero real epitaphs,
    /// and zero actuarial (`repute`/`stipend`/`forfeit`) mutations.
    pub(super) fn feint_run(&self, params: Value) -> Result<Value, RpcErr> {
        let req: FeintRunReq = decode(params)?;
        let timeout_ms = req.timeout_ms.unwrap_or(DEFAULT_FEINT_TIMEOUT_MS);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let now = now_ms();

        let mut all_mutants = Vec::with_capacity(req.mutants.len() + 1);
        if let Some(f) = req.foil {
            all_mutants.push(f);
        }
        all_mutants.extend(req.mutants);

        let mut cantrips = list_cantrips(&self.paths.state)?;
        let all_cantrip_ids: Vec<String> = cantrips.iter().map(|c| c.cantrip_id.clone()).collect();

        let mut results = Vec::with_capacity(all_mutants.len());
        let mut lapses = Vec::new();
        let mut caught_count = 0usize;
        let mut timed_out = false;

        for mutant in all_mutants {
            if Instant::now() >= deadline {
                timed_out = true;
                break;
            }
            let aspect = mutant.effective_aspect();
            let foil_digest = mutant.effective_digest();
            let match_res = match_cantrips_loaded(
                &self.paths.state,
                &mut cantrips,
                &aspect,
                CURRENT_RELEASE_EPOCH,
                now,
                false,
            )?;
            let caught_by: Vec<String> = match_res["ward_hits"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|h| h["cantrip_id"].as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();

            if !caught_by.is_empty() {
                caught_count += 1;
                results.push(FeintMutantOutcome {
                    foil_id: mutant.foil_id,
                    foil_digest,
                    target_symbol: mutant.target_symbol,
                    mutation_kind: mutant.mutation_kind,
                    caught: true,
                    caught_by,
                    lapse_id: None,
                });
            } else {
                let short = &foil_digest[..12.min(foil_digest.len())];
                let max_foil_prefix = 96usize.saturating_sub("lapse-".len() + 1 + short.len());
                let foil_prefix = &mutant.foil_id[..mutant.foil_id.len().min(max_foil_prefix)];
                let lapse_id = format!("lapse-{foil_prefix}-{short}");
                let aspect_digest = aspect.effective_digest();
                let missed_by = if all_cantrip_ids.is_empty() {
                    vec!["none".to_string()]
                } else {
                    all_cantrip_ids.clone()
                };
                let lapse = Lapse {
                    sim: true,
                    lapse_id: lapse_id.clone(),
                    foil_id: mutant.foil_id.clone(),
                    foil_digest: foil_digest.clone(),
                    target_symbol: mutant.target_symbol.clone(),
                    mutation_kind: mutant.mutation_kind.clone(),
                    aspect,
                    aspect_digest,
                    missed_by,
                    recorded_at: now,
                };
                save_lapse(&self.paths.state, &lapse)?;
                lapses.push(lapse);
                results.push(FeintMutantOutcome {
                    foil_id: mutant.foil_id,
                    foil_digest,
                    target_symbol: mutant.target_symbol,
                    mutation_kind: mutant.mutation_kind,
                    caught: false,
                    caught_by: Vec::new(),
                    lapse_id: Some(lapse_id),
                });
            }
        }

        let report = FeintReport {
            format: "summonr-lapse/1".to_string(),
            simulate: true,
            live_side_effects: false,
            mutants_evaluated: results.len(),
            caught_count,
            lapse_count: lapses.len(),
            timed_out,
            results,
            lapses,
            executed_at: now,
        };
        Ok(serde_json::to_value(report).unwrap_or(Value::Null))
    }

    /// Read-only RPC: list recorded `lapse` blind spots in `format: "summonr-lapse/1"`.
    pub(super) fn lapse_list(&self, _params: Value) -> Result<Value, RpcErr> {
        let lapses = list_lapses(&self.paths.state)?;
        Ok(json!({
            "format": "summonr-lapse/1",
            "lapse_count": lapses.len(),
            "lapses": lapses,
        }))
    }

    /// Owner-only RPC: sharpen (`whet`) a recorded `lapse` into a pinned synthetic
    /// `bane` (`source_kind: "synthetic_lapse"`) and route a candidate `cantrip`
    /// through 3-gate `summonr temper` (`proof | gilt`). Never auto-activates.
    pub(super) fn whet_lapse(&self, params: Value) -> Result<Value, RpcErr> {
        let cli = ScryPierceCli::default();
        self.whet_lapse_with_verifier(params, &cli)
    }

    pub(crate) fn whet_lapse_with_verifier(
        &self,
        params: Value,
        verifier: &dyn PierceVerifier,
    ) -> Result<Value, RpcErr> {
        require_owner_for("whet_lapse")?;
        let req: WhetLapseReq = decode(params)?;
        let lapse = load_lapse(&self.paths.state, &req.lapse_id)?
            .ok_or_else(|| RpcErr::not_found(format!("lapse `{}` not found", req.lapse_id)))?;

        let now = now_ms();
        let bane_id = format!("bane-{}", lapse.lapse_id);
        let pattern = lapse.to_aspect_pattern();
        pattern.validate()?;

        let bane = Bane {
            bane_id: bane_id.clone(),
            source_kind: BaneSourceKind::SyntheticLapse,
            aspect_pattern: pattern.clone(),
            provenance_hash: lapse.foil_digest.clone(),
            provenance_ref: format!("lapse:{}", lapse.lapse_id),
            summary: format!(
                "Synthetic lapse bane for foil `{}` on `{}` ({})",
                lapse.foil_id, lapse.target_symbol, lapse.mutation_kind
            ),
            created_at: now,
        };
        save_bane(&self.paths.state, &bane)?;

        let candidate = CantripCandidate {
            candidate_id: format!("whet-{}", lapse.lapse_id),
            name: format!("whet-{}-{}", lapse.mutation_kind, lapse.foil_id),
            target_banes: vec![bane_id.clone()],
            match_pattern: pattern,
            action: "hold".to_string(),
            pierce_target: req.pierce_target,
        };
        candidate.validate()?;

        let repo_path = self.resolve_confined_repo_root("whet_lapse", req.repo_root.as_deref())?;
        let report = self.temper_with_verifier(&candidate, verifier, repo_path.as_deref())?;

        self.record_audit(
            "inoculation.whet",
            &lapse.lapse_id,
            report.verdict.as_str(),
            json!({
                "bane_id": bane_id,
                "candidate_id": candidate.candidate_id,
                "foil_id": lapse.foil_id,
                "foil_digest": lapse.foil_digest,
                "verdict": report.verdict,
                "activated": false,
            }),
        );

        Ok(json!({
            "lapse_id": lapse.lapse_id,
            "bane_id": bane_id,
            "source_kind": BaneSourceKind::SyntheticLapse,
            "mutation_kind": lapse.mutation_kind,
            "selective_mutation_kind_only": true,
            "candidate": candidate,
            "temper_report": report,
            "activated": false,
        }))
    }
}
