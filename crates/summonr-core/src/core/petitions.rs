//! petitions service.
use super::*;
use crate::held_integrity::{check_held_dispatch_integrity, petition_approval_digest};
use summonr_authority::biba;

/// Output fields that carry the model's reasoning. A correction says what
/// the answer is, never why, so these are never corrected.
const REASONING_FIELDS: &[&str] = &["because", "reason", "basis"];

/// How long an approved write (and its digest re-check) may take.
const APPROVED_WRITE_TIME: std::time::Duration = std::time::Duration::from_secs(600);

/// Normalize and confine a relative target path from a held write payload.
/// Rejects empty paths, NUL bytes, leading `/`, backslash traversal, and `..`.
pub(crate) fn normalize_confined_target_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("target path is empty".into());
    }
    if trimmed.contains('\0') {
        return Err("target path contains NUL byte".into());
    }
    if trimmed.starts_with('/') || trimmed.contains('\\') {
        return Err(format!("target path `{trimmed}` escapes repository root"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                return Err(format!(
                    "target path `{trimmed}` contains disallowed parent traversal `..`"
                ));
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return Err(format!("target path `{trimmed}` resolves to empty path"));
    }
    Ok(parts.join("/"))
}

/// Validate a symbol suffix for Leyline claims: reject control chars,
/// whitespace, path separators, quotes, and shell/prompt delimiter chars.
fn validate_claim_symbol(sym: &str) -> Result<&str, String> {
    let trimmed = sym.trim();
    if trimmed.is_empty() {
        return Err("symbol must not be empty".into());
    }
    if trimmed.len() > 256 {
        return Err("symbol exceeds maximum length (256)".into());
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                '\0' | '<' | '>' | ';' | '|' | '$' | '`' | '\\' | '/' | '"' | '\''
            )
    }) {
        return Err(format!(
            "symbol `{trimmed}` contains disallowed control or delimiter characters"
        ));
    }
    Ok(trimmed)
}

/// Verify that `norm` under `root` does not traverse any symlink escaping `root`.
fn check_no_escaping_symlink(root_str: &str, norm: &str) -> Result<(), String> {
    let root_path = std::path::Path::new(root_str);
    if !root_path.exists() {
        return Ok(());
    }
    let canonical_root = std::fs::canonicalize(root_path)
        .map_err(|e| format!("cannot canonicalize root `{root_str}`: {e}"))?;
    let mut cur = root_path.to_path_buf();
    for seg in norm.split('/') {
        cur.push(seg);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                match std::fs::canonicalize(&cur) {
                    Ok(resolved) if resolved.starts_with(&canonical_root) => {}
                    _ => {
                        return Err(format!(
                            "target path `{norm}` traverses escaping symlink under root"
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Deterministically infer Leyline claim targets from a held write payload.
/// Returns `Ok(map)` of `claim_id -> symbol_id` (where `claim_id` is
/// `auto:<normalized_path>`), or `Err(reason)` if a path is missing,
/// ambiguous, attempts traversal, uses an invalid symbol, or escapes via symlink.
pub(crate) fn infer_leyline_claims_from_payload(
    operation: &str,
    args: &Value,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut inferred = std::collections::BTreeMap::new();
    let mut raw_paths: Vec<String> = Vec::new();
    for key in ["path", "file", "target_path"] {
        if let Some(v) = args.get(key) {
            match v.as_str() {
                Some(s) => raw_paths.push(s.to_string()),
                None => return Err(format!("target field `{key}` must be a string")),
            }
        }
    }
    if let Some(patch) = args.get("patch").and_then(Value::as_str) {
        for line in patch.lines() {
            let parsed = line
                .strip_prefix("+++ ")
                .map(|rest| (rest, "b/"))
                .or_else(|| line.strip_prefix("--- ").map(|rest| (rest, "a/")));
            if let Some((rest, prefix)) = parsed {
                let candidate = rest.trim().split('\t').next().unwrap_or("").trim();
                if candidate.is_empty() || candidate == "/dev/null" {
                    continue;
                }
                let stripped = candidate.strip_prefix(prefix).unwrap_or(candidate);
                raw_paths.push(stripped.to_string());
            }
        }
    }
    if raw_paths.is_empty() {
        return Err(format!(
            "cannot auto-infer Leyline claim target for `{operation}`: missing target path field"
        ));
    }
    let symbol_suffix = match args.get("symbol") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(validate_claim_symbol(s)?),
        Some(_) => return Err("symbol field must be a string".into()),
    };
    let root_opt = args
        .get("root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    for raw in raw_paths {
        let norm = normalize_confined_target_path(&raw)?;
        if let Some(root_str) = root_opt {
            check_no_escaping_symlink(root_str, &norm)?;
        }
        let symbol_id = match symbol_suffix {
            Some(sym) => format!("{norm}:{sym}"),
            None => norm.clone(),
        };
        inferred.insert(format!("auto:{norm}"), symbol_id);
    }
    Ok(inferred)
}

impl Core {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn propose(
        &self,
        summon: &str,
        ritual: &str,
        step: &str,
        operation: &str,
        effect: &str,
        args: &Value,
        check: Option<&reagent::Check>,
        selection: &[String],
        because: &Value,
        authority: &[Grant],
        digest: Option<&str>,
        unbound: bool,
        pact: Option<(&super::pacts::PactTag, bool, bool)>,
        step_ttl: Option<u64>,
        held_by: &[&str],
    ) -> Result<String, RpcErr> {
        self.propose_with_evidence(
            summon, ritual, step, operation, effect, args, check, selection, because, authority,
            digest, unbound, pact, step_ttl, held_by, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn propose_with_evidence(
        &self,
        summon: &str,
        ritual: &str,
        step: &str,
        operation: &str,
        effect: &str,
        args: &Value,
        check: Option<&reagent::Check>,
        selection: &[String],
        because: &Value,
        authority: &[Grant],
        digest: Option<&str>,
        unbound: bool,
        pact: Option<(&super::pacts::PactTag, bool, bool)>,
        step_ttl: Option<u64>,
        held_by: &[&str],
        evidence: Option<&str>,
    ) -> Result<String, RpcErr> {
        self.propose_with_evidence_and_sealed(
            summon, ritual, step, operation, effect, args, None, check, None, selection, because,
            authority, digest, None, unbound, pact, step_ttl, held_by, evidence, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn propose_with_evidence_and_sealed(
        &self,
        summon: &str,
        ritual: &str,
        step: &str,
        operation: &str,
        effect: &str,
        args: &Value,
        sealed_args: Option<&Value>,
        check: Option<&reagent::Check>,
        sealed_check: Option<&reagent::Check>,
        selection: &[String],
        because: &Value,
        authority: &[Grant],
        digest: Option<&str>,
        sealed_digest: Option<&str>,
        unbound: bool,
        pact: Option<(&super::pacts::PactTag, bool, bool)>,
        step_ttl: Option<u64>,
        held_by: &[&str],
        evidence: Option<&str>,
        sealed_evidence: Option<&str>,
    ) -> Result<String, RpcErr> {
        let id = new_id("p");
        let (tag, needs_callee, needs_caller) = match pact {
            Some((t, callee, caller)) => (Some(t), callee, caller),
            None => (None, true, false),
        };
        let now = now_ms();
        let default_expires = self.cfg.petition_expires_for(now, step_ttl).map_err(RpcErr::invalid)?;
        let expires = tag.map(|t| t.expires).or(default_expires);
        let held_by_json = if held_by.is_empty() {
            None
        } else {
            Some(serde_json::to_string(held_by).unwrap_or_default())
        };
        let (principal_id, on_behalf): (Option<String>, Option<String>) = if summon.is_empty() {
            (None, None)
        } else {
            self.db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT principal_id, on_behalf FROM summons WHERE id=?1",
                    params![summon],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(storage_error)?
                .unwrap_or((None, None))
        };
        self.persisted(self.db.lock().unwrap().execute(
            "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, verify, selection, because, status, created, authority, digest,
               pact, pact_call, needs_callee, needs_caller, expires, unbound, held_by, principal_id, on_behalf, evidence_digests, sealed_arguments, sealed_evidence_digests, sealed_verify, sealed_digest)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27)",
            params![id, summon, ritual, step, operation, effect, args.to_string(), check.map(|c| serde_json::to_string(c).unwrap_or_default()),
                serde_json::to_string(selection).unwrap_or_default(), because.to_string(), now, serde_json::to_string(authority).unwrap(), digest,
                tag.map(|t| t.pact.clone()), tag.map(|t| t.call), needs_callee, needs_caller, expires, unbound, held_by_json, principal_id, on_behalf, evidence,
                sealed_args.map(Value::to_string), sealed_evidence, sealed_check.map(|c| serde_json::to_string(c).unwrap_or_default()), sealed_digest],
        ));
        self.storage_health()?;
        Ok(id)
    }

    pub(super) fn petitions(&self, p: &requests::Petitions) -> Result<Vec<Petition>, RpcErr> {
        let who = principal::require_principal()?;
        let now = now_ms();
        self.expire_due(now);
        let expired_ids: Vec<String> = {
            let db = self.db.lock().unwrap();
            let ids: Vec<String> = db
                .prepare("SELECT id FROM petitions WHERE pact IS NULL AND status='pending' AND expires IS NOT NULL AND expires <= ?1")
                .and_then(|mut st| {
                    st.query_map(params![now], |r| r.get(0))?
                        .collect::<rusqlite::Result<Vec<String>>>()
                })
                .unwrap_or_default();
            self.persisted(db.execute(
                "UPDATE petitions SET status='expired', decided=?1, result=?2 WHERE pact IS NULL AND status='pending' AND expires IS NOT NULL AND expires <= ?1",
                params![now, json!({"error": "petition TTL expired before owner decided; nothing was done"}).to_string()],
            ));
            ids
        };
        for eid in expired_ids {
            self.pin_table.remove(&eid);
        }
        let status = p.status.as_str();
        let resolved_summon = match p.summon.as_deref() {
            Some(raw) => self.resolve_summon_filter_visible(raw, &who, true)?,
            None => String::new(),
        };
        let summon = resolved_summon.as_str();
        let sql_vis = self.sql_visibility(&who, true);
        let (vis_clause, vis_params) = match &sql_vis {
            principal::SqlVisibility::All => ("1=1".to_string(), Vec::new()),
            principal::SqlVisibility::None => ("0=1".to_string(), Vec::new()),
            principal::SqlVisibility::Principals {
                familiar_name: Some(_),
                ..
            } => {
                let (s_clause, s_params) = sql_vis.summon_sql_clause("s.", 3);
                (
                    format!("(p.principal_id = ?3 OR p.on_behalf = ?3 OR {s_clause})"),
                    s_params,
                )
            }
            principal::SqlVisibility::Principals {
                ids,
                familiar_name: None,
            } => {
                if ids.is_empty() {
                    ("0=1".to_string(), Vec::new())
                } else {
                    let placeholders: Vec<String> =
                        (0..ids.len()).map(|i| format!("?{}", 3 + i)).collect();
                    let list = placeholders.join(", ");
                    (
                        format!(
                            "(p.principal_id IN ({list}) OR p.on_behalf IN ({list}) OR (p.principal_id IS NULL AND (s.principal_id IN ({list}) OR s.on_behalf IN ({list}) OR (s.principal_id IS NULL AND s.familiar IN ({list})))))"
                        ),
                        ids.clone(),
                    )
                }
            }
        };
        let db = self.db.lock().unwrap();
        let sql = format!(
            "SELECT p.id, p.summon, p.ritual, p.step, p.operation, p.effect, p.arguments, p.verify, p.because, p.status, p.created, p.decided, p.result, p.selection, p.authority, p.digest, p.unbound, s.familiar, p.correction, p.held_by, p.evidence_digests
             FROM petitions p LEFT JOIN summons s ON s.id = p.summon
             WHERE (?1 = 'all' OR p.status = ?1) AND (?2 = '' OR p.summon = ?2)
               AND {vis_clause}
             ORDER BY p.created, p.rowid"
        );
        let mut st = db.prepare(&sql).map_err(storage_error)?;
        let mut all_params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(2 + vis_params.len());
        all_params.push(&status);
        all_params.push(&summon);
        for vp in &vis_params {
            all_params.push(vp);
        }
        let rows = st
            .query_map(rusqlite::params_from_iter(all_params), |r| {
                let operation: String = r.get(4)?;
                let digest: Option<String> = r.get(15)?;
                let explicit: bool = r.get(16)?;
                let familiar: Option<String> = r.get(17)?;
                let correction = parse_json(r.get::<_, Option<String>>(18)?)?;
                let held_by: Vec<String> = match r.get::<_, Option<String>>(19)? {
                    Some(raw) => serde_json::from_str(&raw).unwrap_or_default(),
                    None => Vec::new(),
                };
                let evidence_digests = crate::store::petition_evidence(r.get(20)?)?;
                let arguments = parse_json(Some(r.get::<_, String>(6)?))?;
                let relayed = operation == "pact.decide";
                let digest = digest.or_else(|| {
                    if relayed { arguments["digest"].as_str().map(String::from) } else { None }
                });
                let held_write = !matches!(operation.as_str(),
                    "authority.grant" | "pact.decide" | "pact.accept" | "rite.gate");
                let unbound = (held_write || relayed) && digest.is_none();
                let requires_unbound = (held_write && digest.is_none() && !explicit)
                    || (relayed && digest.is_none() && arguments["requires_unbound"].as_bool().unwrap_or(true));
                serde_json::from_value(json!({
                    "id": r.get::<_, String>(0)?, "summon": r.get::<_, String>(1)?, "ritual": r.get::<_, String>(2)?,
                    "step": r.get::<_, String>(3)?, "operation": operation, "effect": r.get::<_, String>(5)?,
                    "arguments": arguments, "verify": parse_json(r.get::<_, Option<String>>(7)?)?,
                    "because": parse_json(Some(r.get::<_, String>(8)?))?, "status": r.get::<_, String>(9)?,
                    "created": r.get::<_, i64>(10)?, "decided": r.get::<_, Option<i64>>(11)?,
                    "result": parse_json(r.get::<_, Option<String>>(12)?)?, "selection": parse_json(Some(r.get::<_, String>(13)?))?,
                    "authority": parse_json(r.get::<_, Option<String>>(14)?)?,
                    "digest": digest, "unbound": unbound, "requires_unbound": requires_unbound,
                    "familiar": familiar,
                    "correction": (!correction.is_null()).then_some(correction),
                    "held_by": held_by,
                    "evidence_digests": evidence_digests,
                })).map_err(|e|rusqlite::Error::FromSqlConversionFailure(0,rusqlite::types::Type::Text,Box::new(e)))
            })
            .map_err(storage_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)
    }

    pub(super) fn petition_decide(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let p: requests::Decide = decode(p)?;
        self.petition_decide_as(p, false)
    }

    /// Decide petitions as this core's owner, or (`by_caller`) as the caller
    /// of the pact a petition was filed under. A pact petition is performed
    /// only once every side it needs has permitted; a deny from either is final.
    pub(super) fn petition_decide_as(self: &Arc<Self>, p: requests::Decide, by_caller: bool) -> Result<Value, RpcErr> {
        self.expire_due(now_ms());
        let permit = p.permit;
        let pending = self.petitions(&requests::Petitions::default())?;
        let chosen: Vec<Petition> = if p.all {
            let only = p.ritual.as_deref();
            let visible: Vec<Petition> = pending
                .into_iter()
                .filter(|x| only.is_none_or(|r| x.ritual == r))
                .collect();
            if let Some(through) = p.through.as_deref() {
                let Some(pos) = visible.iter().position(|x| x.id == through) else {
                    return Err(RpcErr::conflict(format!(
                        "snapshot `{through}` is not a pending petition; run `summonr petition` again before deciding all"
                    )));
                };
                if pos + 1 < visible.len() {
                    let newer = visible.len() - (pos + 1);
                    return Err(RpcErr::conflict(format!(
                        "{newer} newer pending petition(s) arrived after `{through}`; review with `summonr petition` or permit specific IDs"
                    )));
                }
                visible
            } else if permit {
                return Err(RpcErr::invalid(
                    "permitting all petitions requires a snapshot (`--through ID` / `through ID`) from `summonr petition`",
                ));
            } else {
                visible
            }
        } else {
            let ids = p.ids;
            if ids.is_empty() {
                return Err(RpcErr::invalid(
                    "name the petitions to decide, or say `all`",
                ));
            }
            // Every named petition must be pending before any is acted on.
            let mut out = Vec::new();
            for id in &ids {
                match pending.iter().find(|x| x.id == *id) {
                    Some(x) => out.push(x.clone()),
                    None => {
                        return Err(RpcErr::not_found(format!(
                            "`{id}` is not a pending petition; nothing was decided"
                        )))
                    }
                }
            }
            out
        };
        let mut seen = HashSet::new();
        if chosen.iter().any(|pet| !seen.insert(pet.id.as_str())) {
            return Err(RpcErr::invalid(
                "duplicate petition IDs; nothing was decided",
            ));
        }
        // An emend is checked in full, for every named petition, before any is decided.
        let corrections: Vec<Option<Value>> = match &p.correction {
            Some(fields) => chosen.iter().map(|pet| self.emend_target(pet, fields).map(Some)).collect::<Result<_, _>>()?,
            None => vec![None; chosen.len()],
        };
        let mut corrections: HashMap<String, Value> = chosen
            .iter()
            .zip(corrections)
            .filter_map(|(pet, c)| Some((pet.id.clone(), c?)))
            .collect();
        if permit && !p.unbound {
            if let Some(pet) = chosen.iter().find(|pet| pet.requires_unbound) {
                return Err(RpcErr::conflict(format!(
                    "petition `{}` is not bound to a resource version. Review it and explicitly allow it with `petition permit {} --unbound`.",
                    pet.id, pet.id,
                )));
            }
        }
        // Pact parts: who must decide, and whether this decision completes it.
        let parts: Vec<Option<super::pacts::PactPart>> = chosen.iter().map(|pet| self.pact_part(&pet.id)).collect::<Result<_, _>>()?;
        for (pet, part) in chosen.iter().zip(&parts) {
            match part {
                Some(part) if !by_caller && !part.needs_callee => {
                    return Err(RpcErr::new("not_authorized", 4, format!("`{}` is held for the pact's caller to decide, not this core's owner; nothing was decided", pet.id)))
                }
                None if by_caller => return Err(RpcErr::new("not_authorized", 4, "the caller decides only petitions filed under its pact")),
                _ => {}
            }
            if permit && !by_caller && self.cfg.petitions.independent_reviewer {
                if let Ok(ref decider @ super::principal::PrincipalId::Operator(ref op_name)) =
                    super::principal::require_principal()
                {
                    match self.petition_involves_principal(&pet.id, &pet.summon, decider) {
                        Ok(false) => {}
                        Ok(true) => {
                            self.record_audit(
                                "rbac.self_approval_refused",
                                &pet.id,
                                "denied",
                                json!({"summon": pet.summon, "operator": op_name}),
                            );
                            return Err(RpcErr::new(
                                "not_authorized",
                                4,
                                format!(
                                    "separation of duties: operator `{op_name}` originated or is on_behalf of summon `{}` and cannot permit its petition `{}`",
                                    pet.summon, pet.id
                                ),
                            ));
                        }
                        Err(reason) => {
                            self.record_audit(
                                "rbac.self_approval_refused",
                                &pet.id,
                                "denied",
                                json!({"summon": pet.summon, "operator": op_name, "reason": reason}),
                            );
                            return Err(RpcErr::new("not_authorized", 4, reason));
                        }
                    }
                }
            }
        }
        let decided_by = if by_caller {
            "pact:caller".to_string()
        } else {
            let actor = super::audit::current_actor();
            if actor.starts_with("local:") {
                "owner".to_string()
            } else {
                actor
            }
        };
        if permit {
            if by_caller {
                for pet in &chosen {
                    if pet.operation == "cantrip.cutover" {
                        return Err(RpcErr::new(
                            "not_authorized",
                            4,
                            format!(
                                "cantrip cutover petition `{}` requires explicit owner permit",
                                pet.id
                            ),
                        ));
                    }
                }
            } else {
                let decider = super::principal::require_principal()?;
                let org_active = !matches!(
                    self.org_mode(),
                    Ok(org::OrgMode::Off | org::OrgMode::Initialized)
                );
                for pet in &chosen {
                    if pet.operation == "cantrip.cutover"
                        && decider != super::principal::PrincipalId::Owner
                    {
                        return Err(RpcErr::new(
                            "not_authorized",
                            4,
                            format!(
                                "cantrip cutover petition `{}` requires explicit owner permit",
                                pet.id
                            ),
                        ));
                    }
                    if pet.operation == "authority.grant" {
                        if org_active {
                            self.authorize(
                                &decider,
                                &super::principal::Act::Rpc { method: "grant" },
                            )?;
                        }
                        let reagent = pet.arguments["reagent"].as_str().unwrap_or("");
                        let action = pet.arguments["action"].as_str().unwrap_or("");
                        let on = pet.arguments.get("on").cloned().unwrap_or_else(|| json!({}));
                        let into = pet.arguments.get("into").cloned().unwrap_or_else(|| json!({}));
                        let grant_req: requests::Grant = decode(json!({
                            "ritual": pet.ritual,
                            "scopes": [{"reagent": reagent, "select": [action]}],
                            "on": on,
                            "into": into,
                        }))?;
                        let effective_atoms = self.compute_effective_grant_atoms(&grant_req)?;
                        self.authorize(
                            &decider,
                            &super::principal::Act::Grant {
                                ritual: &pet.ritual,
                                atoms: &effective_atoms,
                            },
                        )?;
                    }
                }
            }
        }
        let mut waiting = Vec::new();
        let mut ready = Vec::new();
        let mut relayed = Vec::new();
        let mut decided = Vec::new();
        // Atomically record part decisions, re-read the other party's decision
        // inside the same transaction (eliminating the concurrent double-permit
        // race), finalize non-relayed denies in the same transaction (so a
        // failed epitaph or audit write rolls the petition back to `pending`),
        // and claim ready local permits as `executing`.
        let denied_in_tx = self.db.tx(|tx| {
            let mut denied_in_tx = Vec::new();
            for (pet, part) in chosen.into_iter().zip(parts) {
                let is_relayed = pet.operation == "pact.decide"
                    || pet.operation == "pact.accept"
                    || pet.operation == "rite.gate";
                if let Some(_part) = part {
                    let column = if by_caller { "caller_decision" } else { "callee_decision" };
                    let n = tx.execute(
                        &format!("UPDATE petitions SET {column}=?2 WHERE id=?1 AND status='pending'"),
                        params![pet.id.as_str(), if permit { "permit" } else { "deny" }],
                    )?;
                    if n != 1 {
                        return Err(RpcErr::conflict(
                            "petition already claimed; nothing was decided",
                        ));
                    }
                    let (needs_callee, needs_caller, callee_dec, caller_dec): (i64, i64, Option<String>, Option<String>) = tx
                        .query_row(
                            "SELECT needs_callee, needs_caller, callee_decision, caller_decision FROM petitions WHERE id=?1",
                            params![pet.id.as_str()],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                        )?;
                    let other_permitted = if by_caller {
                        needs_callee == 0 || callee_dec.as_deref() == Some("permit")
                    } else {
                        needs_caller == 0 || caller_dec.as_deref() == Some("permit")
                    };
                    if permit && !other_permitted {
                        waiting.push(pet.id.clone());
                        continue;
                    }
                }
                if is_relayed {
                    relayed.push(pet);
                } else if !permit {
                    let id = pet.id.as_str().to_string();
                    let decided_ms = now_ms();
                    let status = PetitionState::Denied;
                    let result = json!(null);
                    let correction = corrections.remove(&id).map(|mut c| {
                        c["by"] = json!(decided_by);
                        c["at"] = json!(decided_ms);
                        c
                    });
                    let n = tx.execute(
                        "UPDATE petitions SET status=?2, decided=?3, result=?4, decided_by=?5, correction=?6, sealed_arguments=NULL, sealed_evidence_digests=NULL, sealed_verify=NULL, sealed_digest=NULL WHERE id=?1 AND status='pending'",
                        params![id, status.as_str(), decided_ms, result.to_string(), decided_by.as_str(),
                            correction.as_ref().map(Value::to_string)],
                    )?;
                    if n != 1 {
                        return Err(RpcErr::conflict(
                            "petition already claimed; nothing was decided",
                        ));
                    }
                    super::epitaphs::write_petition_epitaph(
                        tx,
                        &self.key,
                        &id,
                        &pet.summon,
                        status.as_str(),
                        decided_ms,
                        &decided_by,
                        &result,
                        correction.as_ref(),
                    )?;
                    let mut detail = json!({
                        "summon": pet.summon,
                        "ritual": pet.ritual,
                        "operation": pet.operation,
                        "permit": false,
                        "decided_by": decided_by,
                    });
                    if let Some(c) = &correction {
                        detail["correction"] = c.clone();
                    }
                    super::audit::append_audit_tx(
                        tx,
                        &self.key,
                        &decided_by,
                        if correction.is_some() { "petition.emended" } else { "petition.decide" },
                        &id,
                        status.as_str(),
                        &detail,
                    )?;
                    let rationale = Self::petition_rationale_summary(&pet, correction.as_ref());
                    let ruling = if correction.is_some() {
                        crate::chancery::WritRuling::Emend
                    } else {
                        crate::chancery::WritRuling::Deny
                    };
                    self.record_petition_writ(&pet, ruling, &rationale)?;
                    let mut entry = json!({
                        "id": id,
                        "status": status,
                        "decided_by": decided_by,
                        "operation": pet.operation,
                        "arguments": pet.arguments,
                        "result": result,
                        "warning": Value::Null,
                    });
                    if let Some(c) = correction {
                        entry["correction"] = c;
                    }
                    denied_in_tx.push(entry);
                } else {
                    let n = tx.execute(
                        "UPDATE petitions SET status='executing' WHERE id=?1 AND status='pending'",
                        params![pet.id.as_str()],
                    )?;
                    if n != 1 {
                        return Err(RpcErr::conflict(
                            "petition already claimed; nothing was decided",
                        ));
                    }
                    ready.push(pet);
                }
            }
            Ok(denied_in_tx)
        })?;
        decided.extend(denied_in_tx);
        for d in &decided {
            if let Some(id) = d["id"].as_str() {
                self.pin_table.remove(id);
            }
        }
        let chosen = ready;
        for pet in relayed {
            decided.push(if pet.operation == "pact.accept" {
                self.decide_delivery(&pet, permit, None)?
            } else if pet.operation == "rite.gate" {
                self.decide_rite_gate(&pet, permit)?
            } else {
                self.relay_decision(&pet, permit, p.unbound)?
            });
        }
        for pet in chosen {
            let id = pet.id.as_str().to_string();
            let warning = (permit && pet.unbound)
                .then_some("petition is not bound to a resource version");
            // An approved write is bounded like any run: a hung program
            // fails it instead of holding this call (and the petition) forever.
            let deadline = std::time::Instant::now() + APPROVED_WRITE_TIME;
            let (status, result) = if pet.operation == "authority.grant" {
                // The petition names the ritual that receives the standing grant.
                // No held tool call is performed by this branch.
                let reagent = pet.arguments["reagent"].as_str().unwrap_or("");
                let action = pet.arguments["action"].as_str().unwrap_or("");
                let on = pet.arguments.get("on").cloned().unwrap_or_else(|| json!({}));
                let into = pet.arguments.get("into").cloned().unwrap_or_else(|| json!({}));
                match pet.arguments["ritual_hash"].as_str() {
                    Some(hash) => match self.grant_for_hash(json!({
                        "ritual": pet.ritual,
                        "scopes": [{"reagent": reagent, "select": [action]}],
                        "on": on,
                        "into": into,
                    }), Some(hash)) {
                        Ok(granted) => (PetitionState::Applied, json!({"granted": granted})),
                        Err(e) if e.exit == 5 => (PetitionState::Stale, json!({"error": e.message})),
                        Err(e) => (PetitionState::Failed, json!({"error": e.message})),
                    },
                    None => (PetitionState::Stale, json!({
                        "error": "this authority petition has no ritual content hash. File a new request."
                    })),
                }
            } else if pet.operation == "cantrip.cutover" {
                let outcome = self.apply_cantrip_cutover(&pet);
                self.pin_table.remove(&id);
                outcome
            } else {
                let outcome = self.apply_held_write(&pet, deadline);
                self.pin_table.remove(&id);
                outcome
            };
            let decided_ms = now_ms();
            let correction = corrections.remove(&id).map(|mut c| {
                c["by"] = json!(decided_by);
                c["at"] = json!(decided_ms);
                c
            });
            let write_res: rusqlite::Result<usize> = (|| {
                let mut db = self.db.lock().unwrap();
                let tx = db.transaction()?;
                let n = tx.execute(
                    "UPDATE petitions SET status=?2, decided=?3, result=?4, decided_by=?5, correction=?6, sealed_arguments=NULL, sealed_evidence_digests=NULL, sealed_verify=NULL, sealed_digest=NULL WHERE id=?1 AND status='executing'",
                    params![id, status.as_str(), decided_ms, result.to_string(), decided_by.as_str(),
                        correction.as_ref().map(Value::to_string)],
                )?;
                super::epitaphs::write_petition_epitaph(
                    &tx,
                    &self.key,
                    &id,
                    &pet.summon,
                    status.as_str(),
                    decided_ms,
                    &decided_by,
                    &result,
                    correction.as_ref(),
                )?;
                let mut detail = json!({
                    "summon": pet.summon,
                    "ritual": pet.ritual,
                    "operation": pet.operation,
                    "permit": permit,
                    "decided_by": decided_by,
                });
                if let Some(c) = &correction {
                    detail["correction"] = c.clone();
                }
                super::audit::append_audit_tx(
                    &tx,
                    &self.key,
                    &decided_by,
                    if correction.is_some() { "petition.emended" } else { "petition.decide" },
                    &id,
                    status.as_str(),
                    &detail,
                )?;
                tx.commit()?;
                Ok(n)
            })();
            self.persisted(write_res);
            let rationale = Self::petition_rationale_summary(&pet, correction.as_ref());
            let ruling = if correction.is_some() {
                crate::chancery::WritRuling::Emend
            } else if permit {
                crate::chancery::WritRuling::Permit
            } else {
                crate::chancery::WritRuling::Deny
            };
            self.record_petition_writ(&pet, ruling, &rationale)?;
            let mut entry = json!({"id": id, "status": status, "decided_by": decided_by, "operation": pet.operation, "arguments": pet.arguments, "result": result, "warning": warning});
            if let Some(c) = correction {
                entry["correction"] = c;
            }
            decided.push(entry);
        }
        self.storage_health()?;
        for d in &decided {
            if let Some(id) = d["id"].as_str() {
                self.settle_if_pact(id)?;
            }
        }
        Ok(json!({"decided": decided, "waiting": waiting}))
    }

    /// Check an owner's correction of `pet` and return `{step, fields}`.
    ///
    /// The target is the model step the held write depends on, found with the
    /// same straight-line rule as `dataset export`. Each field must be in that
    /// step's output schema, and the model's recorded output with the fields
    /// replaced must still match it. Reasoning fields are never corrected.
    fn emend_target(&self, pet: &Petition, fields: &Map<String, Value>) -> Result<Value, RpcErr> {
        let id = pet.id.as_str();
        let refuse = |why: String| RpcErr::invalid(format!("`{id}`: {why}; nothing was decided"));
        if matches!(pet.operation.as_str(), "authority.grant" | "pact.decide" | "pact.accept" | "rite.gate") {
            return Err(refuse(format!("only a held write can be corrected, not `{}`", pet.operation)));
        }
        let db = self.db.lock().unwrap();
        let def: Option<String> = db
            .query_row(
                "SELECT r.def FROM summons s JOIN rituals r ON r.name=s.ritual AND r.version=s.version AND r.hash=s.hash WHERE s.id=?1",
                params![pet.summon],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        let def = def.ok_or_else(|| refuse("the run's ritual definition is not recorded".into()))?;
        let deps = super::dataset::linear_dependencies(&def).ok_or_else(|| {
            refuse(format!(
                "ritual `{}` is not a straight-line ritual, so the model step its held write depends on cannot be determined",
                pet.ritual
            ))
        })?;
        let sources: Vec<&String> = deps.get(&pet.step).map(|s| s.iter().collect()).unwrap_or_default();
        if sources.is_empty() {
            return Err(refuse(format!(
                "the held write `{}` depends on no model step, so there is nothing to correct",
                pet.step
            )));
        }
        let listed = sources.iter().map(|s| format!("`{s}`")).collect::<Vec<_>>().join(", ");
        // `step.field=value` names the step; a bare field uses the only one.
        let mut named: BTreeSet<&str> = BTreeSet::new();
        let mut wanted: Vec<(&str, &Value)> = Vec::new();
        for (key, value) in fields {
            let field = match key.split_once('.') {
                Some((step, field)) => {
                    named.insert(step);
                    field
                }
                None => key.as_str(),
            };
            if wanted.iter().any(|(f, _)| *f == field) {
                return Err(refuse(format!("field `{field}` is corrected more than once")));
            }
            wanted.push((field, value));
        }
        if named.len() > 1 {
            let steps = named.iter().map(|s| format!("`{s}`")).collect::<Vec<_>>().join(", ");
            return Err(refuse(format!("a correction names one step, not {steps}")));
        }
        let step = match named.first() {
            Some(step) if sources.iter().any(|s| s == step) => step.to_string(),
            Some(step) => {
                return Err(refuse(format!(
                    "the held write `{}` does not depend on model step `{step}`; it depends on {listed}",
                    pet.step
                )))
            }
            None if sources.len() == 1 => sources[0].clone(),
            None => {
                return Err(refuse(format!(
                    "the held write `{}` depends on several model steps ({listed}); name one as STEP.FIELD=VALUE, e.g. `{}.{}=…`",
                    pet.step,
                    sources[0],
                    wanted.first().map(|(f, _)| *f).unwrap_or("field"),
                )))
            }
        };
        if let Some((field, _)) = wanted.iter().find(|(f, _)| REASONING_FIELDS.contains(f)) {
            return Err(refuse(format!(
                "`{field}` is a reasoning field; a correction says what the answer is, not why"
            )));
        }
        let def: Value = serde_json::from_str(&def).map_err(|e| refuse(e.to_string()))?;
        let schema = def["steps"]
            .as_array()
            .and_then(|steps| steps.iter().find(|s| s["id"] == step.as_str()))
            .map(|s| s["model"]["schema"].clone())
            .unwrap_or(Value::Null);
        let props = schema["properties"]
            .as_object()
            .ok_or_else(|| refuse(format!("model step `{step}` declares no output schema with fields")))?;
        if let Some((field, _)) = wanted.iter().find(|(f, _)| !props.contains_key(*f)) {
            let known = props.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
            return Err(refuse(format!(
                "`{field}` is not a field of model step `{step}`'s output schema ({known})"
            )));
        }
        let (recorded, _) = super::dataset::model_steps(&db, &pet.summon)?;
        drop(db);
        let output = recorded
            .iter()
            .rev()
            .find(|r| r["step"] == step.as_str() && r["site"].as_str().is_none_or(|site| site == step))
            .and_then(|r| super::dataset::parsed(r["response"].as_str()?, &schema, r))
            .ok_or_else(|| refuse(format!("model step `{step}` has no recorded output in run `{}`", pet.summon)))?;
        // A value is taken as text when the schema accepts text there,
        // otherwise as JSON (`confidence=3`, `flagged=true`).
        let mut corrected = output.clone();
        let mut changed = Map::new();
        for (field, value) in wanted {
            let mut candidates = vec![value.clone()];
            if let Some(Ok(parsed)) = value.as_str().map(serde_json::from_str::<Value>) {
                candidates.push(parsed);
            }
            let fits = |v: &Value| {
                let mut trial = output.clone();
                trial[field] = v.clone();
                crate::schema::check(&schema, &trial, "").is_ok()
            };
            let chosen = candidates.iter().find(|v| fits(v)).unwrap_or(&candidates[0]).clone();
            corrected[field] = chosen.clone();
            changed.insert(field.to_string(), chosen);
        }
        crate::schema::check(&schema, &corrected, "").map_err(|e| {
            refuse(format!("the corrected output of `{step}` does not match its schema: {e}"))
        })?;
        Ok(json!({"step": step, "fields": changed}))
    }

    fn apply_held_write(&self, pet: &Petition, deadline: Instant) -> (PetitionState, Value) {
        use reagent::Fail;
        let mut sealed_dispatch = false;
        // Pitch #7 Simulation-Isolation Firewall: fail-closed reject on sight any
        // `@foil` / `sim=true` / `foil_id` payload before any live write occurs.
        if let Some(marker) = crate::inoculation::detect_foil_marker_value(&pet.arguments, 0)
            .or_else(|| crate::inoculation::detect_foil_marker_value(&pet.because, 0))
            .or_else(|| {
                pet.correction
                    .as_ref()
                    .and_then(|c| crate::inoculation::detect_foil_marker_value(c, 0))
            })
            .or_else(|| crate::inoculation::detect_foil_marker_str(&pet.summon))
            .or_else(|| crate::inoculation::detect_foil_marker_str(&pet.ritual))
            .or_else(|| crate::inoculation::detect_foil_marker_str(&pet.id))
            .or_else(|| crate::inoculation::detect_foil_marker_str(&pet.operation))
        {
            return (
                PetitionState::Failed,
                json!({
                    "code": crate::inoculation::E_FOIL_IN_LIVE_PATH,
                    "error": format!(
                        "{}: simulation foil marker `{marker}` refused in apply_held_write for petition `{}`",
                        crate::inoculation::E_FOIL_IN_LIVE_PATH,
                        pet.id
                    ),
                }),
            );
        }
        // The sealed forecast this write carries, opened against its seal,
        // and the arguments actually dispatched (once dispatch is reached).
        let mut efference_state = super::efference::ForecastState::None;
        let mut dispatched: Option<Value> = None;
        let applied = (|| {
            let current = self.held_grants(pet).map_err(|e| Fail::Failed(e.message))?;
            let snapshot = pet.authority.as_ref().ok_or_else(|| {
                Fail::Denied("petition has no authority snapshot. Reconcile or deny it.".into())
            })?;
            let grants = ritual::intersect_grants(&current, snapshot);
            type SealedRow = (
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            );
            let (
                principal_raw,
                on_behalf_raw,
                sealed_args_raw,
                sealed_ev_raw,
                sealed_verify_raw,
                sealed_digest_raw,
            ): SealedRow = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT principal_id, on_behalf, sealed_arguments, sealed_evidence_digests, sealed_verify, sealed_digest FROM petitions WHERE id=?1",
                    params![pet.id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
                )
                .map_err(|e| Fail::Failed(e.to_string()))?;
            sealed_dispatch = sealed_args_raw.is_some()
                || sealed_ev_raw.is_some()
                || sealed_verify_raw.is_some()
                || sealed_digest_raw.is_some();
            let dispatch_args: Value = match sealed_args_raw {
                Some(raw) => serde_json::from_str(&raw)
                    .map_err(|e| Fail::Failed(format!("corrupt sealed arguments: {e}")))?,
                None => pet.arguments.clone(),
            };
            // Pitch #7 firewall over the S7 sealed copy: the public arguments
            // scanned above are redacted when sealed, so the arguments that
            // will actually be dispatched are scanned too. The marker is a
            // fixed name, never sealed content.
            if sealed_dispatch {
                if let Some(marker) = crate::inoculation::detect_foil_marker_value(&dispatch_args, 0)
                {
                    return Err(Fail::Failed(format!(
                        "{}: simulation foil marker `{marker}` refused in apply_held_write for petition `{}`",
                        crate::inoculation::E_FOIL_IN_LIVE_PATH,
                        pet.id
                    )));
                }
            }
            // Biba gate: model-authored dispatch arguments reach the
            // `tool_dispatch_args` sink only on the approval's endorsement.
            let approval = petition_approval_digest(&pet.id, &pet.operation, &dispatch_args);
            check_held_dispatch_integrity(
                biba::IntegrityEnvelope::new(&dispatch_args, biba::IntegrityLevel::UntrustedProse),
                &approval,
            )
            .map_err(|e| Fail::Denied(e.to_string()))?;
            // The approval digest above covers the sealed forecast; the
            // reagent is dispatched without it.
            let mut dispatch_args = dispatch_args;
            let sealed_forecast = super::efference::take_sealed(&mut dispatch_args);
            efference_state = self.open_sealed(&pet.summon, &pet.step, &pet.operation, sealed_forecast.as_ref());
            let dispatch_verify: Option<reagent::Check> = match sealed_verify_raw {
                Some(raw) => Some(
                    serde_json::from_str(&raw)
                        .map_err(|e| Fail::Failed(format!("corrupt sealed verify: {e}")))?,
                ),
                None => pet.verify.clone(),
            };
            if dispatch_verify.as_ref().is_some_and(|c| {
                c.observe.starts_with("file.")
                    && c.arguments["root"].as_str().is_some_and(|r| {
                        let dir_op = matches!(c.observe.as_str(), "file.list" | "file.walk");
                        self.cfg
                            .file_path_classification(r, c.arguments["path"].as_str(), dir_op)
                            == summonr_proto::config::Classification::Secret
                    })
            }) {
                sealed_dispatch = true;
            }
            let dispatch_digest: Option<String> = sealed_digest_raw.or_else(|| pet.digest.clone());
            let dispatch_evidence: BTreeMap<String, Value> = match sealed_ev_raw {
                Some(raw) => crate::store::petition_evidence(Some(raw))
                    .map_err(|e| Fail::Failed(format!("corrupt sealed evidence: {e}")))?,
                None => pet.evidence_digests.clone(),
            };
            let Some(principal) = principal_raw
                .as_deref()
                .and_then(principal::PrincipalId::parse)
            else {
                return Err(Fail::Stale {
                    current: None,
                    message: "petition has no recorded originating principal".into(),
                });
            };
            let on_behalf = match on_behalf_raw.as_deref() {
                None => None,
                Some(raw) => match principal::PrincipalId::parse(raw) {
                    Some(p) => Some(p),
                    None => {
                        return Err(Fail::Stale {
                            current: None,
                            message: format!("petition has unparseable on_behalf principal `{raw}`"),
                        });
                    }
                },
            };
            let step_ritual: String = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT ritual FROM summons WHERE id=?1",
                    params![pet.summon],
                    |row| row.get(0),
                )
                .map_err(|e| Fail::Failed(e.to_string()))?;
            let (reagent_name, op_action) = pet
                .operation
                .split_once('.')
                .ok_or_else(|| Fail::Failed(format!("bad operation `{}`", pet.operation)))?;
            let audit = principal::OpAuditCtx {
                summon: &pet.summon,
                ritual: &pet.ritual,
                step: &pet.step,
                petition: Some(&pet.id),
                emit_event: false,
            };
            let _pact_counterparty_key = if matches!(principal, principal::PrincipalId::Pact(_))
                && principal::current_counterparty_key().is_none()
            {
                let pact_id: Option<String> = self
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT pact FROM pact_calls WHERE run=?1",
                        params![pet.summon],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| Fail::Failed(e.to_string()))?;
                if let Some(pid) = pact_id {
                    let terms = {
                        let db = self.db.lock().unwrap();
                        pacts::terms_of(&db, &pid).map_err(|e| Fail::Stale {
                            current: None,
                            message: format!("pact terms unavailable: {}", e.message),
                        })?
                    };
                    let key = self.other_key(&terms).map_err(|e| Fail::Stale {
                        current: None,
                        message: format!("pact counterparty key invalid: {}", e.message),
                    })?;
                    Some(principal::CounterpartyKeyGuard::enter(key))
                } else {
                    None
                }
            } else {
                None
            };
            let grants = self
                .authorize_op_grants(
                    &principal,
                    on_behalf.as_ref(),
                    &step_ritual,
                    &pet.operation,
                    reagent_name,
                    op_action,
                    &pet.effect,
                    &grants,
                    &audit,
                )
                .map_err(|(_, message)| Fail::Stale {
                    current: None,
                    message,
                })?;
            let selected = Mutex::new(pet.selection.clone());
            let auth = reagent::Authority {
                deadline: Some(deadline), on_item: None, grants: &grants, selected: &selected,
                expected_digest: dispatch_digest.as_deref(), config: Some(&self.cfg), summon_id: None, floor: None };
            let root = self.cfg.mail_root.as_deref();
            reagent::authorize(root, &pet.operation, &dispatch_args, &auth)?;
            if dispatch_digest.is_some() && !reagent::can_bind(Some(&self.cfg), &pet.operation, &dispatch_args) {
                return Err(Fail::Stale {
                    current: None, message: "the operation no longer has its recorded binding".into(),
                });
            }
            // The owner selects the required claims. Neither the petition arguments nor
            // a model's previous verification result can waive this live check.
            // A write held inside a child ritual is the calling ritual's write
            // too: the claims of every ritual up the chain of calls apply,
            // not only those of the one the step is written in.
            let mut guarded = vec![step_ritual.clone()];
            // Only when the owner has configured claims at all. A chain that
            // cannot be followed to its root (a missing row, or one longer
            // than any call chain can be) is not taken as unguarded.
            if !self.cfg.petitions.leyline_claims.is_empty() {
                let unverifiable = || Fail::Stale {
                    current: None,
                    message: "the chain of calls behind this write could not be followed, so its Leyline claims are unverifiable".into(),
                };
                let db = self.db.lock().unwrap();
                let mut at = pet.summon.clone();
                let mut reached_root = false;
                for _ in 0..=1024 {
                    let parent: Option<String> = db
                        .query_row("SELECT parent FROM summons WHERE id=?1", params![at], |row| row.get(0))
                        .map_err(|_| unverifiable())?;
                    let Some(parent) = parent else {
                        reached_root = true;
                        break;
                    };
                    let ritual: String = db
                        .query_row("SELECT ritual FROM summons WHERE id=?1", params![parent], |row| row.get(0))
                        .map_err(|_| unverifiable())?;
                    if !guarded.contains(&ritual) {
                        guarded.push(ritual);
                    }
                    at = parent;
                }
                if !reached_root {
                    return Err(unverifiable());
                }
            }
            // Build the union of auto-inferred claims (when enabled) and explicit
            // owner-configured claims. Explicit owner config is NEVER weakened.
            let mut claim_sets: Vec<std::collections::BTreeMap<String, String>> = Vec::new();
            let auto_inferred = if self.cfg.petitions.auto_infer_leyline_claims {
                match infer_leyline_claims_from_payload(&pet.operation, &dispatch_args) {
                    Ok(map) => Some(map),
                    Err(reason) => {
                        return Err(Fail::Stale {
                            current: None,
                            message: format!("auto-inferred Leyline claim failed closed: {reason}"),
                        });
                    }
                }
            } else {
                None
            };
            for explicit in guarded.iter().filter_map(|ritual| self.cfg.petitions.leyline_claims.get(ritual)) {
                if explicit.is_empty() {
                    return Err(Fail::Stale {
                        current: None,
                        message: "Leyline claims are stale, suspended or unverifiable".into(),
                    });
                }
                let mut merged = auto_inferred.clone().unwrap_or_default();
                for (k, v) in explicit {
                    merged.insert(k.clone(), v.clone());
                }
                claim_sets.push(merged);
            }
            if claim_sets.is_empty() {
                if let Some(inferred) = auto_inferred {
                    claim_sets.push(inferred);
                }
            }
            for required in &claim_sets {
                let stale = || Fail::Stale {
                    current: None,
                    message: "Leyline claims are stale, suspended or unverifiable".into(),
                };
                const CHECK: &str = "leyline_claim_check";
                if required.is_empty()
                    || self.cfg.mcp_reagents.get("leyline")
                        .and_then(|m| m.tools.get(CHECK)).is_none_or(|t| t.effect != "read")
                {
                    return Err(stale());
                }
                // authorize_op_grants already narrowed the intersected grants to
                // operations allowed for both the principal and any delegator.
                let claims: Vec<_> = required.iter().map(|(id, symbol)| {
                    json!({"claim_id":id,"symbol_id":symbol})
                }).collect();
                let request = json!({"action":"verify","claims":claims,"task_id":pet.summon});
                let check_auth = reagent::Authority { expected_digest: None, ..auth };
                let trace = reagent::call(root, "leyline", CHECK, &request, &check_auth)
                    .map_err(|_| stale())?;
                let nodes = trace["nodes"].as_array().ok_or_else(stale)?;
                if trace["format"] != "scry-trace/1" || trace["status"] != "ok"
                    || nodes.len() != required.len()
                    || !nodes.iter().zip(required).all(|(node, (id, symbol))| {
                        node["id"] == *id && node["label"] == *symbol
                            && matches!(node["status"].as_str(), Some("TRUE" | "FALSE"))
                    })
                {
                    return Err(stale());
                }
            }
            // Check recorded premises just before dispatch.
            for (ev_path, pin) in &dispatch_evidence {
                // Legacy stores (pin_version < 2) use bare hex or object without inode metadata.
                // Version 2+ pins MUST carry `(dev, ino, ctime_sec, ctime_nsec)` — never silently
                // downgrade to SHA-only. A stale or unpinned observation is never made valid by
                // a later read or by --unbound.
                let pin_version = pin.get("pin_version").and_then(Value::as_u64).unwrap_or(0);
                let expected_sha = pin
                    .as_str()
                    .or_else(|| pin["expected"].as_str())
                    .or_else(|| pin["sha256"].as_str());
                let expected_id = (|| -> Option<crate::file_reagent::FileIdentity> {
                    Some(crate::file_reagent::FileIdentity {
                        dev: pin.get("dev")?.as_u64()?,
                        ino: pin.get("ino")?.as_u64()?,
                        ctime_sec: pin.get("ctime_sec")?.as_i64()?,
                        ctime_nsec: pin.get("ctime_nsec")?.as_i64()?,
                    })
                })();
                if pin["stale"] == true || expected_sha.is_none() {
                    return Err(Fail::Stale {
                        current: None,
                        message: format!("stale evidence for {ev_path}"),
                    });
                }
                if pin_version >= 2 && expected_id.is_none() {
                    return Err(Fail::Stale {
                        current: None,
                        message: format!(
                            "stale evidence for {ev_path} (missing inode identity on v{pin_version} pin)"
                        ),
                    });
                }
                if let Some(ref exp_id) = expected_id {
                    if let Some(false) = self.pin_table.verify_opath(&pet.id, ev_path, exp_id) {
                        return Err(Fail::Stale {
                            current: None,
                            message: format!(
                                "stale evidence for {ev_path} (pinned inode unlinked or changed)"
                            ),
                        });
                    }
                }
                let snap = crate::file_reagent::premise_snapshot(ev_path, auth.deadline);
                let current_sha = snap.as_ref().map(|s| s.sha256.clone());
                let sha_ok = current_sha.as_deref() == expected_sha;
                let id_ok = match (&expected_id, &snap) {
                    (Some(exp_id), Some(s)) => s.identity() == *exp_id,
                    (Some(_), None) => false,
                    (None, _) => true,
                };
                if !sha_ok || !id_ok {
                    return Err(Fail::Stale {
                        current: current_sha,
                        message: format!("stale evidence for {ev_path}"),
                    });
                }
            }
            // The adapter checks the recorded digest exactly once, immediately
            // before its write. Failures carry the observed digest back here.
            dispatched = Some(dispatch_args.clone());
            reagent::perform(root, &pet.operation, &dispatch_args, dispatch_verify.as_ref(), &auth, &crate::io::Live)
        })();
        // The residual of a write that was dispatched, shown on the petition.
        // A write refused as stale before it ran changed nothing to check.
        let efference = match (&dispatched, &applied) {
            (Some(args), Ok(_) | Err(Fail::Unverified(_) | Fail::Failed(_))) => {
                let root = self.root_summon(&pet.summon);
                let site = super::efference::EfferenceSite {
                    summon: &pet.summon,
                    root: &root,
                    ritual: &pet.ritual,
                    step: &pet.step,
                    operation: &pet.operation,
                    petition: Some(pet.id.as_str()),
                };
                self.efference_after(&site, std::mem::replace(&mut efference_state, super::efference::ForecastState::None), args)
            }
            _ => None,
        };
        let with_efference = |mut v: Value| {
            if let Some(e) = &efference {
                v["efference"] = e.clone();
            }
            v
        };
        let (state, result) = match applied {
            Ok((mut output, evidence)) => {
                let evidence = if sealed_dispatch {
                    if let Some(obj) = output.as_object_mut() {
                        for key in ["sha256", "record_sha256", "text", "value"] {
                            if obj.get(key).is_some_and(|v| !v.is_null()) {
                                obj.insert(
                                    key.into(),
                                    Value::String(crate::exec::REDACTED_SENTINEL.into()),
                                );
                            }
                        }
                    }
                    crate::exec::redact_evidence(evidence)
                } else {
                    evidence
                };
                (
                    PetitionState::Applied,
                    json!({"output": output, "evidence": evidence}),
                )
            }
            Err(Fail::Stale { current, message }) => {
                let safe_now = if sealed_dispatch {
                    current.map(|_| crate::exec::REDACTED_SENTINEL.to_string())
                } else {
                    current
                };
                (
                    PetitionState::Stale,
                    json!({"recorded": pet.digest, "now": safe_now, "error": message}),
                )
            }
            Err(f @ Fail::Unverified(_)) => {
                let msg = if sealed_dispatch {
                    format!("verification failed ({})", crate::exec::REDACTED_SENTINEL)
                } else {
                    f.message()
                };
                (PetitionState::Unverified, json!({"error": msg}))
            }
            Err(f) => (PetitionState::Failed, json!({"error": f.message()})),
        };
        (state, with_efference(result))
    }

    fn held_grants(&self, petition: &Petition) -> Result<Vec<Grant>, RpcErr> {
        let row: Option<(String, String)> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT ritual, hash FROM summons WHERE id=?1",
                params![petition.summon],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let (ritual, hash) =
            row.ok_or_else(|| RpcErr::conflict("the petition has no originating ritual content hash"))?;
        self.grants_for(&ritual, &hash)
    }

    fn propose_missing_grants(&self, ritual: &str, hash: &str, missing: &[Grant]) -> Result<Vec<String>, RpcErr> {
        let mut pids = Vec::new();
        for g in missing {
            let args = json!({
                "reagent": g.reagent,
                "action": g.action,
                "on": g.on,
                "into": g.into,
                "ritual_hash": hash,
            });
            let existing: Option<String> = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT id FROM petitions WHERE ritual=?1 AND operation='authority.grant' AND status='pending' AND arguments=?2 LIMIT 1",
                    params![ritual, args.to_string()],
                    |row| row.get(0),
                )
                .optional()
                .ok()
                .flatten();
            let pid = match existing {
                Some(p) => p,
                None => self.propose(
                    "",
                    ritual,
                    "authority",
                    "authority.grant",
                    "grant",
                    &args,
                    None,
                    &[],
                    &json!({"reason": format!("missing authority for {}.{}", g.reagent, g.action)}),
                    &[],
                    None,
                    false,
                    None,
                    None,
                    &[],
                )?,
            };
            pids.push(pid);
        }
        Ok(pids)
    }

    pub(crate) fn propose_missing_authority(&self, r: &Resolved) -> Result<Vec<String>, RpcErr> {
        self.propose_missing_grants(&r.def.ritual, &r.hash, &r.missing)
    }

    pub(super) fn petition_request(&self, p: Value) -> Result<Value, RpcErr> {
        let req: requests::PetitionRequest = decode(p)?;
        let (_, hash, def) = self
            .load_ritual(&req.ritual, None)?
            .ok_or_else(|| RpcErr::not_found(format!("no ritual `{}` in the grimoire", req.ritual)))?;
        let inputs = ritual::resolve_authority_inputs(&def, &req.args).map_err(RpcErr::invalid)?;
        let rendered = Self::render_requires(&def.requires, &inputs, self.cfg.data_bytes())?;
        let grants = self.grants_for(&def.ritual, &hash)?;
        let missing: Vec<Grant> = rendered
            .iter()
            .flat_map(Requirement::atoms)
            .filter(|need| !grants.iter().any(|g| g.covers(need)))
            .collect();
        if missing.is_empty() {
            return Ok(json!({"ritual": def.ritual, "petitions": [], "missing": []}));
        }
        let pids = self.propose_missing_grants(&def.ritual, &hash, &missing)?;
        let desc: Vec<String> = missing.iter().map(Grant::describe).collect();
        Ok(json!({
            "ritual": def.ritual,
            "petitions": pids,
            "missing": desc,
        }))
    }
}
