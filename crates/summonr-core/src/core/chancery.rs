//! Core RPC handlers for Pitch #3 — Chancery of Precedent:
//! `writ_record`, `writ_match`, `writ_list`, `inquest_petition`, and
//! `hearsay_check`.
//!
//! Security boundaries:
//! - `writ_record` is owner-only (`PrincipalId::Owner` checked pre-mutation ->
//!   `RpcErr::new("not_authorized", 4, ...)`).
//! - All `Writ` records are S7-redacted on write AND on Layer 0 read.
//! - `inquest_petition` is strictly read-only, 0-mana, allowlisted, repo-confined,
//!   budget- and timeout-bounded, fails open to Layer 0 + `writs`, and has ZERO
//!   permit/deny authority.

use super::*;
use crate::chancery::{
    build_writ, collect_tally_ids_from_value, encode_receipt_binding, enforce_forbid_hearsay,
    has_disallowed_aspect_char, list_writs, match_writs, petition_aspect_digest, receipt_key,
    run_inquest_tribunal, save_writ,
    InquestCheckSpec, InquestRunner, PetitionBriefInquest, PetitionBriefLayer0, RealInquestRunner,
    TallyKind, TribunalClaim, Writ, WritRuling, DEFAULT_INQUEST_BUDGET, DEFAULT_INQUEST_TIMEOUT_MS,
    MAX_ASPECT_DECODE_BYTES, MAX_INQUEST_BUDGET, MAX_INQUEST_TIMEOUT_MS, MAX_WRITS_RETURNED,
};
use crate::sidecar::{redact_s7_text, validate_record_id};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WritRecordReq {
    #[serde(default)]
    writ_id: Option<String>,
    ruling: WritRuling,
    aspect_digest: String,
    #[serde(default)]
    threshold: String,
    #[serde(default)]
    rationale_summary: String,
    petition_id: String,
}

impl requests::Validate for WritRecordReq {
    fn validate(&self) -> Result<(), String> {
        if let Some(id) = &self.writ_id {
            validate_record_id(id, "writ").map_err(|e| e.message)?;
        }
        if has_disallowed_aspect_char(&self.aspect_digest) {
            return Err(
                "aspect_digest must not contain control or invisible/BiDi characters".into(),
            );
        }
        if self.aspect_digest.trim().is_empty()
            || self.aspect_digest.len() > MAX_ASPECT_DECODE_BYTES
        {
            return Err(format!(
                "aspect_digest must be nonempty and at most {MAX_ASPECT_DECODE_BYTES} bytes"
            ));
        }
        if self.petition_id.trim().is_empty() || self.petition_id.len() > 128 {
            return Err("petition_id must be nonempty and at most 128 bytes".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WritMatchReq {
    #[serde(default)]
    aspect_digest: Option<String>,
    #[serde(default)]
    threshold: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

impl requests::Validate for WritMatchReq {
    fn validate(&self) -> Result<(), String> {
        if self
            .aspect_digest
            .as_deref()
            .is_some_and(has_disallowed_aspect_char)
        {
            return Err(
                "aspect_digest must not contain control or invisible/BiDi characters".into(),
            );
        }
        if self.aspect_digest.as_deref().unwrap_or("").trim().is_empty()
            && self.threshold.as_deref().unwrap_or("").trim().is_empty()
        {
            return Err("writ_match requires at least one of aspect_digest or threshold".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InquestReq {
    petition_id: String,
    #[serde(default)]
    repo_root: Option<String>,
    #[serde(default)]
    checks: Vec<InquestCheckSpec>,
    #[serde(default)]
    claims: Vec<TribunalClaim>,
    #[serde(default)]
    budget: Option<usize>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

impl requests::Validate for InquestReq {
    fn validate(&self) -> Result<(), String> {
        if self.petition_id.trim().is_empty() || self.petition_id.len() > 128 {
            return Err("petition_id must be nonempty and at most 128 bytes".into());
        }
        if let Some(b) = self.budget {
            if b == 0 || b > MAX_INQUEST_BUDGET {
                return Err(format!("budget must be 1..={MAX_INQUEST_BUDGET}"));
            }
        }
        if let Some(t) = self.timeout_ms {
            if t == 0 || t > MAX_INQUEST_TIMEOUT_MS {
                return Err(format!("timeout_ms must be 1..={MAX_INQUEST_TIMEOUT_MS}"));
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HearsayCheckReq {
    payload: Value,
    #[serde(default)]
    known_receipts: HashMap<String, String>,
}

impl requests::Validate for HearsayCheckReq {
    fn validate(&self) -> Result<(), String> {
        Ok(())
    }
}

impl Core {
    /// Automatically record an S7-redacted `Writ` precedent when the owner
    /// permits, denies, or emends a petition. Propagates storage errors.
    pub(super) fn record_petition_writ(
        &self,
        pet: &Petition,
        ruling: WritRuling,
        rationale_summary: &str,
    ) -> Result<(), RpcErr> {
        let aspect_digest =
            petition_aspect_digest(&pet.ritual, &pet.operation, &pet.effect, &pet.arguments);
        let threshold = format!("{}:{}", pet.ritual, pet.operation);
        let writ_id = format!("writ-{}", pet.id.replace([':', '/', '.'], "_"));
        let writ = build_writ(
            writ_id,
            ruling,
            aspect_digest,
            threshold,
            rationale_summary.to_string(),
            pet.id.clone(),
        )?;
        save_writ(&self.paths.state, &writ)?;
        Ok(())
    }

    /// Filter writs according to the calling principal's scope.
    /// Owners (and principals with `can_see_all`) see all writs; familiars see
    /// only writs whose `<ritual>:<operation>` threshold belongs to a ritual
    /// the familiar is authorized to invoke; all other non-owner principals are
    /// denied fail-closed.
    fn scope_writs_for_principal(
        &self,
        who: &principal::PrincipalId,
        writs: Vec<Writ>,
    ) -> Result<Vec<Writ>, RpcErr> {
        if matches!(who, principal::PrincipalId::Owner) || self.can_see_all(who) {
            return Ok(writs);
        }
        if matches!(who, principal::PrincipalId::Familiar(_)) {
            // Fail closed if the familiar is unknown, revoked, or inactive.
            let _ = self.effective_principal(who)?;
            let scoped = writs
                .into_iter()
                .filter(|w| {
                    w.threshold
                        .split_once(':')
                        .map(|(ritual, _)| ritual.trim())
                        .filter(|r| !r.is_empty())
                        .is_some_and(|ritual| {
                            self.authorize(who, &principal::Act::Run { ritual }).is_ok()
                        })
                })
                .collect();
            return Ok(scoped);
        }
        Err(RpcErr::new(
            "not_authorized",
            4,
            format!("writ access requires owner or authorized familiar; `{who}` is denied"),
        ))
    }

    /// Owner-only: record a structured `Writ` precedent into `state/writs/`.
    pub(super) fn writ_record(&self, params: Value) -> Result<Value, RpcErr> {
        require_owner_for("writ_record")?;
        let req: WritRecordReq = decode(params)?;
        let writ_id = req.writ_id.unwrap_or_else(|| new_id("writ"));
        let writ = build_writ(
            writ_id,
            req.ruling,
            req.aspect_digest,
            req.threshold,
            req.rationale_summary,
            req.petition_id,
        )?
        .sanitized_for_storage();
        save_writ(&self.paths.state, &writ)?;
        self.record_audit(
            "chancery.writ_record",
            &writ.writ_id,
            writ.ruling.as_str(),
            json!({
                "petition_id": writ.petition_id,
                "aspect_digest": writ.aspect_digest,
                "threshold": writ.threshold,
            }),
        );
        Ok(serde_json::to_value(writ.sanitized_for_read()).unwrap_or(Value::Null))
    }

    /// Deterministic `<10 ms` precedent lookup against `state/writs/` (S7-redacted on read,
    /// scoped to calling principal/familiar).
    pub(super) fn writ_match(&self, params: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let req: WritMatchReq = decode(params)?;
        let writs = match_writs(
            &self.paths.state,
            req.aspect_digest.as_deref(),
            req.threshold.as_deref(),
            req.limit.unwrap_or(MAX_WRITS_RETURNED),
        )?;
        let writs = self.scope_writs_for_principal(&who, writs)?;
        Ok(json!({
            "format": "leyline-writ-match/1",
            "mana_spent": 0,
            "writs": writs,
        }))
    }

    pub(super) fn writ_list(&self, params: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let _: requests::Empty = decode(params)?;
        let writs = list_writs(&self.paths.state)?;
        let writs = self.scope_writs_for_principal(&who, writs)?;
        Ok(json!({ "writs": writs }))
    }

    /// Collect verified epitaph/ledger receipt hashes from SQLite for the exact
    /// requested tally/run IDs (no `LIMIT 256` cap) with kind-namespaced keys
    /// (`signed_epitaph:...`) and subject binding (`hash|run`) so `ToolReceipt`
    /// tallies cannot collide with SQLite run IDs.
    pub(crate) fn collect_ledger_receipts_for_ids(
        &self,
        ids: &std::collections::HashSet<String>,
    ) -> HashMap<String, String> {
        let mut receipts = HashMap::new();
        if ids.is_empty() {
            return receipts;
        }
        let db = self.db.lock().unwrap();
        if let Ok(mut stmt) = db.prepare("SELECT run, hash FROM epitaphs WHERE run = ?1") {
            for id in ids {
                let run_id = id.strip_prefix("epitaph:").unwrap_or(id);
                if let Ok(rows) = stmt.query_map(params![run_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                }) {
                    for (run, hash) in rows.flatten() {
                        let bound = encode_receipt_binding(&hash, &run);
                        receipts.insert(
                            receipt_key(TallyKind::SignedEpitaph, &format!("epitaph:{run}")),
                            bound.clone(),
                        );
                        receipts.insert(receipt_key(TallyKind::SignedEpitaph, &run), bound);
                    }
                }
            }
        }
        receipts
    }

    /// Build `petition-brief/1` Layer 0 (with auto-surfaced S7-redacted `writs`)
    /// and run the bounded zero-mana `inquest` tribunal using an injected
    /// [`InquestRunner`]. Strictly read-only, zero permit/deny authority.
    #[allow(clippy::too_many_arguments)]
    pub fn inquest_petition_with_runner(
        &self,
        petition_id: &str,
        repo_root: &Path,
        checks: &[InquestCheckSpec],
        claims: &[TribunalClaim],
        budget: usize,
        timeout_ms: u64,
        runner: &dyn InquestRunner,
    ) -> Result<PetitionBriefInquest, RpcErr> {
        let (ritual, operation, effect, args_raw): (String, String, String, String) = {
            let db = self.db.lock().unwrap();
            db.query_row(
                "SELECT ritual, operation, effect, arguments FROM petitions WHERE id = ?1",
                params![petition_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(storage_error)?
            .ok_or_else(|| RpcErr::not_found(format!("petition `{petition_id}` not found")))?
        };
        let args: Value = serde_json::from_str(&args_raw).unwrap_or(Value::Null);
        let aspect_digest = petition_aspect_digest(&ritual, &operation, &effect, &args);
        let threshold = format!("{ritual}:{operation}");
        let writs = match_writs(
            &self.paths.state,
            Some(&aspect_digest),
            Some(&threshold),
            MAX_WRITS_RETURNED,
        )?;
        let (reagent, action) = match operation.split_once('.') {
            Some((r, a)) => (r.to_string(), a.to_string()),
            None => ("core".to_string(), operation.clone()),
        };
        let raw_preview = redact_s7_text(&args_raw);
        let redaction_count = raw_preview.matches("[REDACTED:S7]").count() as u64
            + writs
                .iter()
                .map(|w| w.rationale_summary.matches("[REDACTED:S7]").count() as u64)
                .sum::<u64>();
        let payload_preview: String = raw_preview.chars().take(512).collect();
        let target_binding = threshold.clone();
        let layer0 = PetitionBriefLayer0 {
            petition_id: petition_id.to_string(),
            ritual,
            reagent,
            action,
            target_binding,
            leyline_claims: Vec::new(),
            blast_radius: json!({"direct_static": [], "cochange_ghosts": []}),
            taint_paths: Vec::new(),
            payload_preview,
            redaction_count,
            operation,
            effect,
            aspect_digest,
            threshold,
            writs,
        };
        let mut wanted_ids = std::collections::HashSet::new();
        for claim in claims {
            if let Some(t) = &claim.tally {
                let tid = t.tally_id.trim();
                if !tid.is_empty() {
                    wanted_ids.insert(tid.strip_prefix("epitaph:").unwrap_or(tid).to_string());
                }
                if let Some(rid) = &t.run_id {
                    let r = rid.trim();
                    if !r.is_empty() {
                        wanted_ids.insert(r.to_string());
                    }
                }
            }
        }
        let ledger_receipts = self.collect_ledger_receipts_for_ids(&wanted_ids);
        run_inquest_tribunal(
            layer0,
            checks,
            claims,
            repo_root,
            budget,
            timeout_ms,
            runner,
            &ledger_receipts,
        )
    }

    /// Resolve `inquest_petition` `repo_root` strictly against configured
    /// `self.cfg.repos`, rejecting arbitrary paths outside configured repos
    /// and refusing symlinked roots.
    fn resolve_configured_inquest_repo_root(
        &self,
        requested: Option<&str>,
    ) -> Result<PathBuf, RpcErr> {
        if self.cfg.repos.is_empty() {
            return Err(RpcErr::invalid(
                "inquest requires a configured repo in config.repos",
            ));
        }

        // Collect canonical directory roots for all configured repos.
        let mut configured: Vec<(&str, PathBuf, PathBuf)> = Vec::new();
        for (name, repo) in &self.cfg.repos {
            if let Ok(canon) = std::fs::canonicalize(&repo.path) {
                if canon.is_dir() {
                    configured.push((name.as_str(), PathBuf::from(&repo.path), canon));
                }
            }
        }
        if configured.is_empty() {
            return Err(RpcErr::invalid(
                "inquest cannot resolve any configured repo in config.repos",
            ));
        }

        let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
            if configured.len() == 1 {
                return Ok(configured[0].2.clone());
            }
            if let Ok(cwd) = std::env::current_dir().and_then(std::fs::canonicalize) {
                if let Some((_, _, root)) = configured
                    .iter()
                    .find(|(_, _, r)| cwd == *r || cwd.starts_with(r))
                {
                    return Ok(root.clone());
                }
            }
            return Err(RpcErr::invalid(
                "inquest requires repo_root matching a configured repo in config.repos",
            ));
        };

        // Allow passing a configured repo name directly.
        if let Some((_, _, canon)) = configured.iter().find(|(name, _, _)| *name == raw) {
            return Ok(canon.clone());
        }

        let req_path = Path::new(raw);
        // Walk every ancestor/component of `req_path` with `symlink_metadata` to
        // reject symlinks on the final component OR any intermediate ancestor.
        let mut prefix = PathBuf::new();
        for comp in req_path.components() {
            prefix.push(comp);
            match std::fs::symlink_metadata(&prefix) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        // Allow OS-level symlinks only if they are a strict prefix
                        // of a configured repo's own declared path (e.g. /var -> /private/var).
                        let part_of_configured_prefix = configured
                            .iter()
                            .any(|(_, raw_cfg, _)| raw_cfg.starts_with(&prefix) && *raw_cfg != prefix);
                        if !part_of_configured_prefix {
                            return Err(RpcErr::invalid(format!(
                                "inquest refuses symlinked repo_root or ancestor `{raw}`"
                            )));
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let canon_req = std::fs::canonicalize(req_path)
            .map_err(|e| RpcErr::invalid(format!("cannot canonicalize inquest repo_root `{raw}`: {e}")))?;
        if !canon_req.is_dir() {
            return Err(RpcErr::invalid(format!(
                "inquest refuses non-directory repo_root `{raw}`"
            )));
        }

        if configured
            .iter()
            .any(|(_, _, root)| canon_req == *root || canon_req.starts_with(root))
        {
            return Ok(canon_req);
        }

        Err(RpcErr::invalid(format!(
            "inquest refuses repo_root `{raw}` outside configured config.repos"
        )))
    }

    /// RPC handler: `inquest_petition` — strictly read-only, 0 mana, zero
    /// permit/deny authority.
    pub(super) fn inquest_petition(&self, params: Value) -> Result<Value, RpcErr> {
        let req: InquestReq = decode(params)?;
        let repo_root = self.resolve_configured_inquest_repo_root(req.repo_root.as_deref())?;
        let runner = RealInquestRunner::default();
        let brief = self.inquest_petition_with_runner(
            &req.petition_id,
            &repo_root,
            &req.checks,
            &req.claims,
            req.budget.unwrap_or(DEFAULT_INQUEST_BUDGET),
            req.timeout_ms.unwrap_or(DEFAULT_INQUEST_TIMEOUT_MS),
            &runner,
        )?;
        Ok(serde_json::to_value(brief).unwrap_or(Value::Null))
    }

    /// RPC handler: `hearsay_check` — deterministic 0-mana mechanical gate for
    /// `forbid_hearsay: true` payload sanitization. Verifies tallies strictly
    /// against server-side SQLite receipts and rejects caller-supplied receipts.
    pub(super) fn hearsay_check(&self, params: Value) -> Result<Value, RpcErr> {
        let req: HearsayCheckReq = decode(params)?;
        if !req.known_receipts.is_empty() {
            return Err(RpcErr::invalid(
                "hearsay_check refuses caller-supplied known_receipts; tallies are verified strictly against server-side ledger receipts",
            ));
        }
        let mut wanted_ids = std::collections::HashSet::new();
        collect_tally_ids_from_value(&req.payload, 0, &mut wanted_ids);
        let receipts = self.collect_ledger_receipts_for_ids(&wanted_ids);
        let report = enforce_forbid_hearsay(&req.payload, &receipts);
        Ok(serde_json::to_value(report).unwrap_or(Value::Null))
    }

    /// Helper used by `petitions.rs` to build a concise, S7-redacted rationale
    /// summary from a petition decision.
    pub(super) fn petition_rationale_summary(
        pet: &Petition,
        correction: Option<&Value>,
    ) -> String {
        let raw = if let Some(c) = correction {
            format!("emended {}: {}", pet.operation, c)
        } else if !pet.because.is_null() {
            format!("{} {}: {}", pet.ritual, pet.operation, pet.because)
        } else {
            format!("{} {}", pet.ritual, pet.operation)
        };
        redact_s7_text(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requests::Validate;

    #[test]
    fn m1_rpc_validators_refuse_control_characters_in_aspect_digest() {
        for bad in [
            "@aspect [a] [] []\0",
            "@aspect [a] [] []\n",
            "\t@aspect [a] [] []",
            "@aspect [a] [] []\u{0085}",
            "@aspect [a] [] [] \u{2028}",
            "\u{2029}@aspect [a] [] []",
            "\u{FEFF}@aspect [a] [] []",
            "@aspect [a] [] []\u{200B}",
            "@aspect [a] [] []\u{202E}",
            "@aspect [a] [] []\u{00AD}",
        ] {
            let rec = WritRecordReq {
                writ_id: None,
                ruling: WritRuling::Permit,
                aspect_digest: bad.to_string(),
                threshold: "r:op".to_string(),
                rationale_summary: "ok".to_string(),
                petition_id: "pet-1".to_string(),
            };
            assert!(
                rec.validate().is_err(),
                "WritRecordReq must refuse control chars in `{bad:?}`"
            );

            let m = WritMatchReq {
                aspect_digest: Some(bad.to_string()),
                threshold: None,
                limit: None,
            };
            assert!(
                m.validate().is_err(),
                "WritMatchReq must refuse control chars in `{bad:?}`"
            );
        }
    }
}
