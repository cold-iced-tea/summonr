//! Core RPC handlers for Pitch #5 — Anti-Wireheading Actuarial Calibration &
//! Earned Mana Pool (`actuarial_observe`, `actuarial_snapshot`,
//! `actuarial_review_reset`).
//!
//! Security boundaries:
//! - `repute` is computed EXCLUSIVELY from cryptographically verified Ed25519
//!   signed `epitaph`s (`epitaph::check_link` + body SHA-256 + link hash check),
//!   recorded owner `emend`s, and `blot`s. Self-reported model prose or
//!   unsigned/tampered epitaph records are rejected fail-closed.
//! - `stipend` is strictly clamped to `<= owner_hard_ceiling`.
//! - `UNKNOWN` / abstain carries zero wager, zero repute penalty, zero forfeit.
//! - Non-finite / out-of-range `wager` is rejected fail-closed.
//! - `actuarial_observe` and `actuarial_review_reset` are owner-only.

use super::*;
use crate::actuarial::{
    load_actuarial_ledger, save_actuarial_ledger, validate_wager, ActuarialLedger, ActuarialPolicy,
    WagerOutcome,
};
use crate::epitaph;
use crate::sidecar::validate_record_id;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActuarialObserveReq {
    subject: String,
    #[serde(default)]
    epitaph_run: Option<String>,
    outcome: WagerOutcome,
    #[serde(default)]
    wager: Option<f64>,
    #[serde(default)]
    policy: Option<ActuarialPolicy>,
}

impl requests::Validate for ActuarialObserveReq {
    fn validate(&self) -> Result<(), String> {
        validate_record_id(&self.subject, "actuarial subject").map_err(|e| e.message)?;
        if let Some(w) = self.wager {
            validate_wager(w).map_err(|e| e.message)?;
        }
        if let Some(p) = &self.policy {
            p.validate().map_err(|e| e.message)?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActuarialSnapshotReq {
    subject: String,
}

impl requests::Validate for ActuarialSnapshotReq {
    fn validate(&self) -> Result<(), String> {
        validate_record_id(&self.subject, "actuarial subject").map_err(|e| e.message)?;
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
    /// Cryptographically verify that `epitaph_run` exists in `epitaphs`, has a
    /// valid Ed25519 signature by this core's key (`epitaph::check_link`),
    /// matching link hash and body SHA-256, and matches the claimed `outcome`.
    /// Rejects unsigned, missing, or tampered epitaphs fail-closed!
    fn verify_signed_epitaph_for_actuarial(
        &self,
        epitaph_run: &str,
        outcome: WagerOutcome,
    ) -> Result<String, RpcErr> {
        let row: Option<(String, String, String, String)> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT link, body, sig, hash FROM epitaphs WHERE run = ?1",
                params![epitaph_run],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let Some((link, body, sig, stored_hash)) = row else {
            return Err(RpcErr::invalid(format!(
                "anti-wireheading refusal: no signed epitaph exists for `{epitaph_run}`"
            )));
        };

        // 1. Verify Ed25519 signature over raw link bytes.
        let link_val = epitaph::check_link(&link, &sig, &self.key.public()).map_err(|why| {
            RpcErr::invalid(format!(
                "anti-wireheading refusal: epitaph `{epitaph_run}` failed Ed25519 verification: {why}"
            ))
        })?;

        // 2. Verify link hash matches stored hash.
        let computed_hash = epitaph::hash(&link);
        if computed_hash != stored_hash {
            return Err(RpcErr::invalid(format!(
                "anti-wireheading refusal: epitaph `{epitaph_run}` link hash mismatch"
            )));
        }

        // 3. Verify body SHA-256 matches signed link's `body` digest.
        let expected_body_hash = link_val["body"].as_str().unwrap_or("");
        if sha256_hex(body.as_bytes()) != expected_body_hash {
            return Err(RpcErr::invalid(format!(
                "anti-wireheading refusal: epitaph `{epitaph_run}` body was tampered"
            )));
        }

        // 4. Pitch #7 Simulation-Isolation Firewall: reject any simulation `foil`
        //    markers inside epitaph_run or epitaph body before touching repute.
        crate::inoculation::reject_foil_in_live_str(epitaph_run, "actuarial_observe.epitaph_run")?;
        let body_val: Value = serde_json::from_str(&body).map_err(|_| {
            RpcErr::invalid("anti-wireheading refusal: epitaph body is not valid JSON")
        })?;
        crate::inoculation::reject_foil_in_live_value(&body_val, "actuarial_observe.epitaph_body")?;
        match outcome {
            WagerOutcome::VerifiedPass => {
                if body_val["outcome"].as_str() != Some("returned") {
                    return Err(RpcErr::invalid(format!(
                        "anti-wireheading refusal: epitaph `{epitaph_run}` outcome is `{}` (not `returned`)",
                        body_val["outcome"]
                    )));
                }
            }
            WagerOutcome::Blot => {
                if epitaph_run.starts_with("petition:")
                    || body_val["outcome"]
                        .as_str()
                        .is_none_or(|o| o == "returned")
                {
                    return Err(RpcErr::invalid(format!(
                        "anti-wireheading refusal: epitaph `{epitaph_run}` is not a blotted summon (outcome={})",
                        body_val["outcome"]
                    )));
                }
            }
            WagerOutcome::OwnerEmend => {
                // Petition epitaphs carry `correction` (non-null) or `kind == "petition"`.
                let is_emend = body_val.get("correction").is_some_and(|c| !c.is_null())
                    || body_val["status"].as_str() == Some("denied");
                if !is_emend {
                    return Err(RpcErr::invalid(format!(
                        "anti-wireheading refusal: epitaph `{epitaph_run}` is not an owner emend/deny record"
                    )));
                }
            }
            WagerOutcome::Abstain => {}
        }

        Ok(stored_hash)
    }

    /// Owner-only: ingest a cryptographically verified signed epitaph (or
    /// zero-cost `Abstain` / `UNKNOWN`) into `state/actuarial/<subject>.json`
    /// and return the updated `summonr-actuarial/1` snapshot.
    pub(super) fn actuarial_observe(&self, params: Value) -> Result<Value, RpcErr> {
        // Pitch #7 Simulation-Isolation Firewall: reject `@foil`/`sim=true`/`foil_id`
        // on sight before any ledger mutation (zero repute/stipend/forfeit change).
        crate::inoculation::reject_foil_in_live_value(&params, "actuarial_observe")?;
        require_owner_for("actuarial_observe")?;
        let req: ActuarialObserveReq = decode(params)?;

        let ep_hash = if req.outcome == WagerOutcome::Abstain {
            "abstain:zero_wager".to_string()
        } else {
            let run_ref = req.epitaph_run.as_deref().ok_or_else(|| {
                RpcErr::invalid(
                    "anti-wireheading refusal: non-abstain observation requires a signed `epitaph_run`",
                )
            })?;
            self.verify_signed_epitaph_for_actuarial(run_ref, req.outcome)?
        };

        let mut ledger = match load_actuarial_ledger(&self.paths.state, &req.subject)? {
            Some(mut existing) => {
                if let Some(p) = req.policy {
                    p.validate()?;
                    existing.policy = p;
                }
                existing
            }
            None => ActuarialLedger::new(req.subject.clone(), req.policy.unwrap_or_default()),
        };

        let forfeit = ledger.record_verified(ep_hash, req.outcome, req.wager, now_ms())?;
        save_actuarial_ledger(&self.paths.state, &ledger)?;

        if let Some(ev) = &forfeit {
            self.record_audit(
                "actuarial.forfeit",
                &ledger.subject,
                "forfeited",
                json!({
                    "forfeit_id": ev.forfeit_id,
                    "epitaph_hash": ev.epitaph_hash,
                    "wager": ev.wager,
                    "reason": ev.reason,
                    "ward_snapped_to": ev.ward_snapped_to,
                }),
            );
        }

        Ok(serde_json::to_value(ledger.snapshot()).unwrap_or(Value::Null))
    }

    /// Export `format: "summonr-actuarial/1"` calibration snapshot for `subject`.
    /// Returns exit 3 (`not_found`) when no actuarial ledger exists for `subject`.
    pub(super) fn actuarial_snapshot(&self, params: Value) -> Result<Value, RpcErr> {
        let req: ActuarialSnapshotReq = decode(params)?;
        let ledger = load_actuarial_ledger(&self.paths.state, &req.subject)?
            .ok_or_else(|| RpcErr::not_found(format!("no actuarial ledger for `{}`", req.subject)))?;
        Ok(serde_json::to_value(ledger.snapshot()).unwrap_or(Value::Null))
    }

    /// Owner-only: clear a `forfeit` lock after owner review so the subject may
    /// begin re-earning `repute` from the conservative baseline floor.
    pub(super) fn actuarial_review_reset(&self, params: Value) -> Result<Value, RpcErr> {
        require_owner_for("actuarial_review_reset")?;
        let req: ActuarialSnapshotReq = decode(params)?;
        let mut ledger = load_actuarial_ledger(&self.paths.state, &req.subject)?
            .ok_or_else(|| RpcErr::not_found(format!("no actuarial ledger for `{}`", req.subject)))?;
        ledger.forfeited = false;
        ledger.repute = 0.0;
        ledger.ward_floor = "model".to_string();
        ledger.hold = false;
        ledger.observations.clear();
        ledger.updated_at = now_ms();
        save_actuarial_ledger(&self.paths.state, &ledger)?;
        self.record_audit(
            "actuarial.review_reset",
            &ledger.subject,
            "reset",
            json!({"ward_floor": "model"}),
        );
        Ok(serde_json::to_value(ledger.snapshot()).unwrap_or(Value::Null))
    }
}
