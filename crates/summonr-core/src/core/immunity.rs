//! Core RPC handlers for Pitch #2 — Adaptive Immunity & Thymic Cantrips:
//! `bane_record`, `bane_list`, `temper_candidate`, `cantrip_activate`,
//! `cantrip_emend`, `cantrip_match`, `cantrip_guard_list`.
//!
//! Security boundaries:
//! - Owner-only mutations (`bane_record`, `temper_candidate`,
//!   `cantrip_activate`, `cantrip_emend`) enforce `PrincipalId::Owner`
//!   pre-transaction (`RpcErr::new("not_authorized", 4, ...)`).
//! - `bane_record` verifies non-empty provenance against existing SQLite
//!   failure/blot/emend/deny records (fail-closed against forged banes).
//! - `temper_candidate` runs all 3 Thymic selection gates (positive selection,
//!   negative selection across ALL `verify`-clean graveyard epitaphs, and
//!   `scry pierce` boundary equivalence failing closed on non-`clear`).
//! - `cantrip_activate` refuses untempered, `gilt`, or stale/waned candidates
//!   unless re-tempered to `proof` after the last `wane` + owner-approved.

use super::*;
use crate::immunity::{
    evaluate_temper, list_banes, list_cantrips, load_bane, load_cantrip, load_temper_report,
    match_cantrips, save_bane, save_cantrip, save_temper_report, validate_provenance_hash_syntax,
    Aspect, AspectPattern, Bane, BaneSourceKind, CantripCandidate, GuardTier, PierceVerifier,
    ScryPierceCli, SelfEpitaph, TemperReport, TemperVerdict, TemperedCantrip,
    CURRENT_RELEASE_EPOCH, DEFAULT_HALF_LIFE_MS,
};
use crate::sidecar::{redact_s7_text, validate_record_id};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BaneRecordReq {
    #[serde(default)]
    bane_id: Option<String>,
    source_kind: BaneSourceKind,
    aspect_pattern: AspectPattern,
    provenance_hash: String,
    provenance_ref: String,
    #[serde(default)]
    summary: String,
}

impl requests::Validate for BaneRecordReq {
    fn validate(&self) -> Result<(), String> {
        if let Some(id) = &self.bane_id {
            validate_record_id(id, "bane").map_err(|e| e.message)?;
        }
        self.aspect_pattern.validate().map_err(|e| e.message)?;
        validate_provenance_hash_syntax(&self.provenance_hash).map_err(|e| e.message)?;
        if self.provenance_ref.trim().is_empty() || self.provenance_ref.len() > 128 {
            return Err("provenance_ref must be nonempty and at most 128 bytes".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TemperReq {
    candidate: CantripCandidate,
    #[serde(default)]
    repo_root: Option<String>,
}

impl requests::Validate for TemperReq {
    fn validate(&self) -> Result<(), String> {
        self.candidate.validate().map_err(|e| e.message)?;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CantripActivateReq {
    #[serde(default)]
    cantrip_id: Option<String>,
    candidate: CantripCandidate,
    #[serde(default)]
    half_life_ms: Option<i64>,
    #[serde(default)]
    release_epoch: Option<String>,
}

impl requests::Validate for CantripActivateReq {
    fn validate(&self) -> Result<(), String> {
        if let Some(id) = &self.cantrip_id {
            validate_record_id(id, "cantrip").map_err(|e| e.message)?;
        }
        self.candidate.validate().map_err(|e| e.message)?;
        if let Some(hl) = self.half_life_ms {
            if hl <= 0 || hl > 365 * 24 * 60 * 60 * 1000 {
                return Err("half_life_ms must be between 1 ms and 365 days".into());
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CantripEmendReq {
    cantrip_id: String,
    #[serde(default)]
    reason: Option<String>,
}

impl requests::Validate for CantripEmendReq {
    fn validate(&self) -> Result<(), String> {
        validate_record_id(&self.cantrip_id, "cantrip").map_err(|e| e.message)?;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CantripMatchReq {
    aspect: Aspect,
}

impl requests::Validate for CantripMatchReq {
    fn validate(&self) -> Result<(), String> {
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
    /// Verify that `(source_kind, provenance_ref, provenance_hash)` points to
    /// an actual failure, blot, owner emend, or owner deny record in SQLite
    /// (`summons`, `epitaphs`, or `petitions`). Fails closed on any mismatch.
    pub(crate) fn verify_bane_provenance(
        &self,
        source_kind: BaneSourceKind,
        provenance_ref: &str,
        provenance_hash: &str,
    ) -> Result<(), RpcErr> {
        validate_provenance_hash_syntax(provenance_hash)?;
        let db = self.db.lock().unwrap();
        match source_kind {
            BaneSourceKind::CaughtFailure | BaneSourceKind::Blot => {
                // Both `provenance_ref` AND `provenance_hash` must pin an actual
                // failed/blotted ended summon (never a permitted petition epitaph).
                let ep_match: Option<String> = db
                    .query_row(
                        "SELECT e.run FROM epitaphs e
                         INNER JOIN summons s ON s.id = e.run
                         WHERE e.run = ?1 AND e.hash = ?2
                           AND s.status = 'ended'
                           AND s.outcome IS NOT NULL
                           AND s.outcome != 'returned'",
                        params![provenance_ref, provenance_hash],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(storage_error)?;
                if ep_match.is_some() {
                    return Ok(());
                }
                let summon_match: Option<String> = db
                    .query_row(
                        "SELECT id FROM summons
                         WHERE id = ?1 AND hash = ?2 AND status = 'ended'
                           AND outcome IS NOT NULL AND outcome != 'returned'",
                        params![provenance_ref, provenance_hash],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(storage_error)?;
                if summon_match.is_some() {
                    return Ok(());
                }
                Err(RpcErr::invalid(format!(
                    "ungrounded bane provenance: no failed/blotted summon or epitaph matches ref `{provenance_ref}` with hash `{provenance_hash}`"
                )))
            }
            BaneSourceKind::OwnerEmend => {
                // Must match an emended petition (`correction IS NOT NULL`) or
                // its sealed petition epitaph (`run = 'petition:' || id`).
                let pet_row: Option<(String, Option<String>)> = db
                    .query_row(
                        "SELECT id, correction FROM petitions WHERE id = ?1 AND correction IS NOT NULL",
                        params![provenance_ref],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(storage_error)?;
                if let Some((pid, corr)) = pet_row {
                    let expected_ep_run = format!("petition:{pid}");
                    let ep_hash: Option<String> = db
                        .query_row(
                            "SELECT hash FROM epitaphs WHERE run = ?1",
                            params![expected_ep_run],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(storage_error)?;
                    let corr_hash = sha256_hex(corr.unwrap_or_default().as_bytes());
                    if ep_hash.as_deref() == Some(provenance_hash) || corr_hash == provenance_hash {
                        return Ok(());
                    }
                }
                Err(RpcErr::invalid(format!(
                    "ungrounded bane provenance: no owner emend petition matches ref `{provenance_ref}` with hash `{provenance_hash}`"
                )))
            }
            BaneSourceKind::OwnerDeny => {
                let pet_row: Option<(String, String)> = db
                    .query_row(
                        "SELECT id, status FROM petitions WHERE id = ?1 AND status = 'denied'",
                        params![provenance_ref],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(storage_error)?;
                if let Some((pid, _)) = pet_row {
                    let expected_ep_run = format!("petition:{pid}");
                    let ep_hash: Option<String> = db
                        .query_row(
                            "SELECT hash FROM epitaphs WHERE run = ?1",
                            params![expected_ep_run],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(storage_error)?;
                    let id_hash = sha256_hex(format!("deny:{pid}").as_bytes());
                    if ep_hash.as_deref() == Some(provenance_hash) || id_hash == provenance_hash {
                        return Ok(());
                    }
                }
                Err(RpcErr::invalid(format!(
                    "ungrounded bane provenance: no owner deny petition matches ref `{provenance_ref}` with hash `{provenance_hash}`"
                )))
            }
            BaneSourceKind::SyntheticLapse => {
                let lid = provenance_ref.strip_prefix("lapse:").unwrap_or(provenance_ref);
                if let Some(lapse) = crate::inoculation::load_lapse(&self.paths.state, lid)? {
                    if lapse.foil_digest == provenance_hash {
                        return Ok(());
                    }
                }
                Err(RpcErr::invalid(format!(
                    "ungrounded synthetic_lapse bane provenance: no lapse matches ref `{provenance_ref}` with foil_digest `{provenance_hash}`"
                )))
            }
        }
    }

    /// Collect all `verify`-clean healthy *self* epitaphs from the graveyard
    /// for Thymic Gate 2 negative selection. Cryptographically verifies Ed25519
    /// `epitaph::check_link`, `epitaph::hash(&link) == stored_hash`, and body
    /// SHA-256 on every row (failing closed on tampered graveyard rows).
    pub(crate) fn load_healthy_self_epitaphs(&self) -> Result<Vec<SelfEpitaph>, RpcErr> {
        let db = self.db.lock().unwrap();
        let mut stmt = db
            .prepare(
                "SELECT e.hash, e.run, e.link, e.body, e.sig, s.ritual, s.inputs, s.result
                 FROM epitaphs e
                 JOIN summons s ON s.id = e.run
                 WHERE s.status = 'ended' AND s.outcome = 'returned'
                 ORDER BY e.seq ASC",
            )
            .map_err(storage_error)?;
        #[allow(clippy::type_complexity)]
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            })
            .map_err(storage_error)?;

        let mut out = Vec::new();
        for row in rows {
            let (ep_hash, run_id, link, body, sig, ritual_name, inputs, result) =
                row.map_err(storage_error)?;
            // 1. Verify Ed25519 signature over raw link bytes.
            let link_val =
                crate::epitaph::check_link(&link, &sig, &self.key.public()).map_err(|why| {
                    RpcErr::invalid(format!(
                        "tampered graveyard self-epitaph `{run_id}` failed Ed25519 verification: {why}"
                    ))
                })?;
            // 2. Verify link hash matches stored hash.
            if crate::epitaph::hash(&link) != ep_hash {
                return Err(RpcErr::invalid(format!(
                    "tampered graveyard self-epitaph `{run_id}` link hash mismatch"
                )));
            }
            // 3. Verify body SHA-256 matches signed link's `body` digest.
            let expected_body_hash = link_val["body"].as_str().unwrap_or("");
            if sha256_hex(body.as_bytes()) != expected_body_hash {
                return Err(RpcErr::invalid(format!(
                    "tampered graveyard self-epitaph `{run_id}` body SHA-256 mismatch"
                )));
            }
            let aspect = extract_aspect_from_run(&ritual_name, inputs.as_deref(), result.as_deref(), &ep_hash);
            out.push(SelfEpitaph {
                epitaph_id: ep_hash,
                run_id,
                aspect,
            });
        }
        Ok(out)
    }

    /// Owner-only: exhume and persist a provenance-verified `Bane` under
    /// `state/banes/<bane_id>.json`.
    pub(super) fn bane_record(&self, params: Value) -> Result<Value, RpcErr> {
        require_owner_for("bane_record")?;
        let req: BaneRecordReq = decode(params)?;
        self.verify_bane_provenance(req.source_kind, &req.provenance_ref, &req.provenance_hash)?;
        let bane_id = req.bane_id.unwrap_or_else(|| new_id("bane"));
        let bane = Bane {
            bane_id,
            source_kind: req.source_kind,
            aspect_pattern: req.aspect_pattern,
            provenance_hash: req.provenance_hash,
            provenance_ref: req.provenance_ref,
            summary: redact_s7_text(&req.summary),
            created_at: now_ms(),
        };
        save_bane(&self.paths.state, &bane)?;
        self.record_audit(
            "immunity.bane_record",
            &bane.bane_id,
            "recorded",
            json!({
                "source_kind": bane.source_kind.as_str(),
                "provenance_ref": bane.provenance_ref,
                "provenance_hash": bane.provenance_hash,
            }),
        );
        Ok(serde_json::to_value(bane).unwrap_or(Value::Null))
    }

    pub(super) fn bane_list(&self, params: Value) -> Result<Value, RpcErr> {
        let _: requests::Empty = decode(params)?;
        let banes = list_banes(&self.paths.state)?;
        Ok(json!({ "banes": banes }))
    }

    /// Run 3-gate Thymic selection (`summonr temper`) with an injected
    /// [`PierceVerifier`] (used by tests and `temper_candidate`).
    pub fn temper_with_verifier(
        &self,
        candidate: &CantripCandidate,
        pierce: &dyn PierceVerifier,
        repo_root: Option<&Path>,
    ) -> Result<TemperReport, RpcErr> {
        require_owner_for("temper_candidate")?;
        candidate.validate()?;

        // Load and re-verify provenance of every target bane fail-closed.
        let mut verified_banes = Vec::new();
        for bid in &candidate.target_banes {
            if let Ok(bane) = load_bane(&self.paths.state, bid) {
                if self
                    .verify_bane_provenance(
                        bane.source_kind,
                        &bane.provenance_ref,
                        &bane.provenance_hash,
                    )
                    .is_ok()
                {
                    verified_banes.push(bane);
                }
            }
        }

        let healthy = self.load_healthy_self_epitaphs()?;
        let report = evaluate_temper(
            candidate,
            &verified_banes,
            &healthy,
            pierce,
            repo_root,
            now_ms(),
        );
        save_temper_report(&self.paths.state, &report)?;
        self.record_audit(
            "immunity.temper",
            &candidate.candidate_id,
            report.verdict.as_str(),
            json!({
                "candidate_hash": report.candidate_hash,
                "verdict": report.verdict.as_str(),
                "offering_eligible": report.offering_eligible,
                "failing_gate": report.failing_gate,
                "witness_id": report.witness_id,
            }),
        );
        Ok(report)
    }

    /// Confine an optional caller-supplied `repo_root` strictly to configured
    /// `self.cfg.repos`, refusing symlinks and arbitrary host paths.
    pub(crate) fn resolve_confined_repo_root(
        &self,
        op: &str,
        requested: Option<&str>,
    ) -> Result<Option<PathBuf>, RpcErr> {
        let Some(raw) = requested else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(RpcErr::invalid(format!(
                "{op} refuses empty repo_root; omit repo_root or pass a configured repo"
            )));
        }
        if self.cfg.repos.is_empty() {
            return Err(RpcErr::invalid(format!(
                "{op} requires a configured repo in config.repos"
            )));
        }

        let mut configured: Vec<(&str, &Path, PathBuf)> = Vec::new();
        for (name, repo) in &self.cfg.repos {
            if let Ok(canon) = std::fs::canonicalize(&repo.path) {
                configured.push((name.as_str(), Path::new(&repo.path), canon));
            }
        }
        if configured.is_empty() {
            return Err(RpcErr::invalid(format!(
                "{op} cannot resolve any configured repo in config.repos"
            )));
        }

        // Allow passing a configured repo name directly.
        if let Some((_, _, canon)) = configured.iter().find(|(name, _, _)| *name == trimmed) {
            return Ok(Some(canon.clone()));
        }

        let req_path = Path::new(trimmed);
        let meta = std::fs::symlink_metadata(req_path).map_err(|e| {
            RpcErr::invalid(format!("{op} cannot inspect repo_root `{trimmed}`: {e}"))
        })?;
        if meta.file_type().is_symlink() {
            return Err(RpcErr::invalid(format!(
                "{op} refuses symlinked repo_root `{trimmed}`"
            )));
        }
        if !meta.is_dir() {
            return Err(RpcErr::invalid(format!(
                "{op} refuses non-directory repo_root `{trimmed}`"
            )));
        }
        let canon_req = std::fs::canonicalize(req_path).map_err(|e| {
            RpcErr::invalid(format!("{op} cannot canonicalize repo_root `{trimmed}`: {e}"))
        })?;

        for (_, raw_repo, canon_root) in &configured {
            if canon_req == *canon_root || canon_req.starts_with(canon_root) {
                // Reject any symlink component inside the repo prefix.
                if let Ok(rel) = req_path.strip_prefix(raw_repo) {
                    let mut cursor = canon_root.clone();
                    for comp in rel.components() {
                        if let std::path::Component::Normal(part) = comp {
                            cursor.push(part);
                            if let Ok(m) = std::fs::symlink_metadata(&cursor) {
                                if m.file_type().is_symlink() {
                                    return Err(RpcErr::invalid(format!(
                                        "{op} refuses symlink component in repo_root `{trimmed}`"
                                    )));
                                }
                            }
                        }
                    }
                } else if let Ok(rel) = req_path.strip_prefix(canon_root) {
                    let mut cursor = canon_root.clone();
                    for comp in rel.components() {
                        if let std::path::Component::Normal(part) = comp {
                            cursor.push(part);
                            if let Ok(m) = std::fs::symlink_metadata(&cursor) {
                                if m.file_type().is_symlink() {
                                    return Err(RpcErr::invalid(format!(
                                        "{op} refuses symlink component in repo_root `{trimmed}`"
                                    )));
                                }
                            }
                        }
                    }
                }
                return Ok(Some(canon_req));
            }
        }

        Err(RpcErr::invalid(format!(
            "{op} refuses repo_root `{trimmed}` outside configured config.repos"
        )))
    }

    /// Owner-only RPC: `temper_candidate` using the real `ScryPierceCli`
    /// verifier (fails closed to `gilt` if `scry` is missing or non-`clear`).
    pub(super) fn temper_candidate(&self, params: Value) -> Result<Value, RpcErr> {
        require_owner_for("temper_candidate")?;
        let req: TemperReq = decode(params)?;
        let repo_root = self.resolve_confined_repo_root("temper_candidate", req.repo_root.as_deref())?;
        let cli = ScryPierceCli::default();
        let report = self.temper_with_verifier(&req.candidate, &cli, repo_root.as_deref())?;
        Ok(serde_json::to_value(report).unwrap_or(Value::Null))
    }

    /// Owner-only: activate or re-promote a `proof`-tempered candidate into a
    /// live zero-mana `ward` cantrip under `state/cantrips/`.
    ///
    /// Rejects:
    /// - Any non-owner caller (`not_authorized`, exit 4).
    /// - Any untempered candidate or `gilt` verdict.
    /// - Any candidate whose hash does not match the persisted `TemperReport`.
    /// - Re-promotion of a `wane`d cantrip unless re-tempered (`tempered_at > last_waned_at`).
    pub(super) fn cantrip_activate(&self, params: Value) -> Result<Value, RpcErr> {
        require_owner_for("cantrip_activate")?;
        let req: CantripActivateReq = decode(params)?;
        let candidate_hash = req.candidate.canonical_hash();
        let report = load_temper_report(&self.paths.state, &req.candidate.candidate_id).map_err(
            |_| {
                RpcErr::invalid(format!(
                    "candidate `{}` has not been tempered; run `summonr temper` first",
                    req.candidate.candidate_id
                ))
            },
        )?;
        if report.verdict != TemperVerdict::Proof || !report.offering_eligible {
            return Err(RpcErr::invalid(format!(
                "candidate `{}` shattered to `gilt` (gate: {:?}); cannot activate as a ward cantrip",
                req.candidate.candidate_id, report.failing_gate
            )));
        }
        if report.candidate_hash != candidate_hash {
            return Err(RpcErr::invalid(
                "candidate hash mismatch against temper report; re-run `summonr temper`",
            ));
        }

        let cantrip_id = req
            .cantrip_id
            .unwrap_or_else(|| format!("guard-{}", req.candidate.candidate_id));
        if let Ok(existing) = load_cantrip(&self.paths.state, &cantrip_id) {
            if let Some(waned_at) = existing.last_waned_at {
                if report.tempered_at <= waned_at {
                    return Err(RpcErr::invalid(format!(
                        "cantrip `{cantrip_id}` waned at {waned_at}; re-run `summonr temper` (`proof`) before owner re-promotion to `ward`"
                    )));
                }
            }
        }

        let now = now_ms();
        let cantrip = TemperedCantrip {
            cantrip_id: cantrip_id.clone(),
            candidate_id: req.candidate.candidate_id,
            name: req.candidate.name,
            candidate_hash,
            temper_verdict: TemperVerdict::Proof,
            target_banes: req.candidate.target_banes,
            match_pattern: req.candidate.match_pattern,
            action: req.candidate.action,
            tier: GuardTier::Ward,
            approved_by: "owner".to_string(),
            emend_count: 0,
            release_epoch: req
                .release_epoch
                .unwrap_or_else(|| CURRENT_RELEASE_EPOCH.to_string()),
            last_validated_at: report.tempered_at.max(now),
            half_life_ms: req.half_life_ms.unwrap_or(DEFAULT_HALF_LIFE_MS),
            last_waned_at: None,
            waned_reason: None,
        };
        save_cantrip(&self.paths.state, &cantrip)?;
        self.record_audit(
            "immunity.cantrip_activate",
            &cantrip.cantrip_id,
            "ward",
            json!({
                "candidate_hash": cantrip.candidate_hash,
                "release_epoch": cantrip.release_epoch,
                "half_life_ms": cantrip.half_life_ms,
            }),
        );
        Ok(serde_json::to_value(cantrip).unwrap_or(Value::Null))
    }

    /// Owner-only: apply clonal anergy (`wane`: `ward` -> `omen`) immediately
    /// when the owner emends a cantrip firing.
    pub(super) fn cantrip_emend(&self, params: Value) -> Result<Value, RpcErr> {
        require_owner_for("cantrip_emend")?;
        let req: CantripEmendReq = decode(params)?;
        let mut cantrip = load_cantrip(&self.paths.state, &req.cantrip_id)?;
        let now = now_ms();
        cantrip.apply_owner_emend(now);
        save_cantrip(&self.paths.state, &cantrip)?;
        self.record_audit(
            "immunity.cantrip_wane",
            &cantrip.cantrip_id,
            "omen",
            json!({
                "reason": "owner_emend",
                "emend_count": cantrip.emend_count,
                "note": redact_s7_text(req.reason.as_deref().unwrap_or("")),
            }),
        );
        Ok(serde_json::to_value(cantrip).unwrap_or(Value::Null))
    }

    /// Zero-mana `<1 ms` deterministic evaluation of active tempered cantrips
    /// against an incoming [`Aspect`], using the authoritative server clock
    /// and compiled release epoch. Strictly read-only (never persists wane
    /// mutations to disk from this `RpcGate::Open` endpoint).
    pub(super) fn cantrip_match(&self, params: Value) -> Result<Value, RpcErr> {
        let _who = principal::require_principal()?;
        let req: CantripMatchReq = decode(params)?;
        match_cantrips(
            &self.paths.state,
            &req.aspect,
            CURRENT_RELEASE_EPOCH,
            None,
            false,
        )
    }

    pub(super) fn cantrip_guard_list(&self, params: Value) -> Result<Value, RpcErr> {
        let _: requests::Empty = decode(params)?;
        let cantrips = list_cantrips(&self.paths.state)?;
        Ok(json!({ "cantrips": cantrips }))
    }
}

/// Extract a deterministic [`Aspect`] from a graveyard run's stored metadata
/// (supports explicit `aspect` field in inputs/result, plus canonical ritual
/// sigil fallback).
fn extract_aspect_from_run(
    ritual_name: &str,
    inputs: Option<&str>,
    result: Option<&str>,
    ep_hash: &str,
) -> Aspect {
    let mut aspect = Aspect {
        sigils: vec![format!("ritual:{ritual_name}")],
        taint_edges: Vec::new(),
        motif_hashes: Vec::new(),
        raw_digest: ep_hash.to_string(),
    };
    for blob in [inputs, result].into_iter().flatten() {
        if let Ok(val) = serde_json::from_str::<Value>(blob) {
            if let Some(a) = val.get("aspect") {
                if let Ok(parsed) = serde_json::from_value::<Aspect>(a.clone()) {
                    aspect.sigils.extend(parsed.sigils);
                    aspect.taint_edges.extend(parsed.taint_edges);
                    aspect.motif_hashes.extend(parsed.motif_hashes);
                    if !parsed.raw_digest.is_empty() {
                        aspect.raw_digest = parsed.raw_digest;
                    }
                }
            }
        }
    }
    aspect.sigils.sort();
    aspect.sigils.dedup();
    aspect.taint_edges.sort();
    aspect.taint_edges.dedup();
    aspect.motif_hashes.sort();
    aspect.motif_hashes.dedup();
    aspect
}
