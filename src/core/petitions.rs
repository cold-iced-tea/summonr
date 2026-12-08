//! petitions service.
use super::*;

/// How long an approved write (and its digest re-check) may take.
const APPROVED_WRITE_TIME: std::time::Duration = std::time::Duration::from_secs(600);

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
    ) -> Result<String, RpcErr> {
        let id = new_id("p");
        let (tag, needs_callee, needs_caller) = match pact {
            Some((t, callee, caller)) => (Some(t), callee, caller),
            None => (None, true, false),
        };
        let now = now_ms();
        let default_expires = self.cfg.petition_expires_for(now, step_ttl).map_err(RpcErr::invalid)?;
        let expires = tag.map(|t| t.expires).or(default_expires);
        self.persisted(self.db.lock().unwrap().execute(
            "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, verify, selection, because, status, created, authority, digest,
               pact, pact_call, needs_callee, needs_caller, expires, unbound)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            params![id, summon, ritual, step, operation, effect, args.to_string(), check.map(|c| serde_json::to_string(c).unwrap_or_default()),
                serde_json::to_string(selection).unwrap_or_default(), because.to_string(), now, serde_json::to_string(authority).unwrap(), digest,
                tag.map(|t| t.pact.clone()), tag.map(|t| t.call), needs_callee, needs_caller, expires, unbound],
        ));
        self.storage_health()?;
        Ok(id)
    }

    pub(super) fn petitions(&self, p: &requests::Petitions) -> Result<Vec<Petition>, RpcErr> {
        let now = now_ms();
        self.expire_due(now);
        self.persisted(self.db.lock().unwrap().execute(
            "UPDATE petitions SET status='expired', decided=?1, result=?2 WHERE pact IS NULL AND status='pending' AND expires IS NOT NULL AND expires <= ?1",
            params![now, json!({"error": "petition TTL expired before owner decided; nothing was done"}).to_string()],
        ));
        let status = p.status.as_str();
        let summon = p.summon.as_deref().unwrap_or("");
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare(
                "SELECT p.id, p.summon, p.ritual, p.step, p.operation, p.effect, p.arguments, p.verify, p.because, p.status, p.created, p.decided, p.result, p.selection, p.authority, p.digest, p.unbound, s.familiar
                 FROM petitions p LEFT JOIN summons s ON s.id = p.summon
                 WHERE (?1 = 'all' OR p.status = ?1) AND (?2 = '' OR p.summon = ?2)
                 ORDER BY p.created, p.rowid",
            )
            .map_err(storage_error)?;
        let rows = st
            .query_map(params![status, summon], |r| {
                let operation: String = r.get(4)?;
                let digest: Option<String> = r.get(15)?;
                let explicit: bool = r.get(16)?;
                let familiar: Option<String> = r.get(17)?;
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
            if permit && !by_caller && self.cfg.rbac.require_independent_reviewer {
                let actor = super::audit::current_actor();
                if let Some(op_name) = actor
                    .strip_prefix("operator:")
                    .and_then(|s| s.split('(').next())
                {
                    let expected_owner = format!("operator:{op_name}");
                    if self.owner_of(&pet.summon) == Some(Some(expected_owner)) {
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
                                "separation of duties: operator `{op_name}` started summon `{}` and cannot permit its petition `{}`",
                                pet.summon, pet.id
                            ),
                        ));
                    }
                }
            }
        }
        let mut waiting = Vec::new();
        let mut ready = Vec::new();
        let mut relayed = Vec::new();
        // Atomically record part decisions, re-read the other party's decision
        // inside the same transaction (eliminating the concurrent double-permit
        // race), and claim ready local petitions as `executing`.
        {
            let mut db = self.db.lock().unwrap();
            let tx = db
                .transaction()
                .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
            for (pet, part) in chosen.into_iter().zip(parts) {
                let is_relayed = pet.operation == "pact.decide"
                    || pet.operation == "pact.accept"
                    || pet.operation == "rite.gate";
                if let Some(_part) = part {
                    let column = if by_caller { "caller_decision" } else { "callee_decision" };
                    let n = tx
                        .execute(
                            &format!("UPDATE petitions SET {column}=?2 WHERE id=?1 AND status='pending'"),
                            params![pet.id.as_str(), if permit { "permit" } else { "deny" }],
                        )
                        .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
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
                        )
                        .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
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
                } else {
                    let n = tx
                        .execute(
                            "UPDATE petitions SET status='executing' WHERE id=?1 AND status='pending'",
                            params![pet.id.as_str()],
                        )
                        .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
                    if n != 1 {
                        return Err(RpcErr::conflict(
                            "petition already claimed; nothing was decided",
                        ));
                    }
                    ready.push(pet);
                }
            }
            tx.commit()
                .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
        }
        let chosen = ready;
        let mut decided = Vec::new();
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
            let (status, result) = if !permit {
                (PetitionState::Denied, json!(null))
            } else if pet.operation == "authority.grant" {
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
            } else {
                self.apply_held_write(&pet, deadline)
            };
            let decided_ms = now_ms();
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
            let write_res: rusqlite::Result<usize> = (|| {
                let mut db = self.db.lock().unwrap();
                let tx = db.transaction()?;
                let n = tx.execute(
                    "UPDATE petitions SET status=?2, decided=?3, result=?4, decided_by=?5 WHERE id=?1 AND status='executing'",
                    params![id, status.as_str(), decided_ms, result.to_string(), decided_by.as_str()],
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
                )?;
                super::audit::append_audit_tx(
                    &tx,
                    &self.key,
                    &decided_by,
                    "petition.decide",
                    &id,
                    status.as_str(),
                    &json!({
                        "summon": pet.summon,
                        "ritual": pet.ritual,
                        "operation": pet.operation,
                        "permit": permit,
                        "decided_by": decided_by,
                    }),
                )?;
                tx.commit()?;
                Ok(n)
            })();
            self.persisted(write_res);
            decided.push(json!({"id": id, "status": status, "decided_by": decided_by, "operation": pet.operation, "arguments": pet.arguments, "result": result, "warning": warning}));
        }
        self.storage_health()?;
        for d in &decided {
            if let Some(id) = d["id"].as_str() {
                self.settle_if_pact(id)?;
            }
        }
        Ok(json!({"decided": decided, "waiting": waiting}))
    }

    fn apply_held_write(&self, pet: &Petition, deadline: Instant) -> (PetitionState, Value) {
        use reagent::Fail;
        let applied = (|| {
            let current = self.held_grants(pet).map_err(|e| Fail::Failed(e.message))?;
            let snapshot = pet.authority.as_ref().ok_or_else(|| {
                Fail::Denied("petition has no authority snapshot. Reconcile or deny it.".into())
            })?;
            let grants = ritual::intersect_grants(&current, snapshot);
            let grants = match self.org_mode() {
                Ok(super::org::OrgMode::Off | super::org::OrgMode::Initialized) => grants,
                Err(e) => return Err(Fail::Denied(format!("org state unavailable: {e}"))),
                Ok(super::org::OrgMode::Active) => {
                    let actor = self.owner_of(&pet.summon).flatten()
                        .ok_or_else(|| Fail::Denied("this petition has no chartered originating principal".into()))?;
                    let ritual: String = self.db.lock().unwrap().query_row(
                        "SELECT ritual FROM summons WHERE id=?1", params![pet.summon], |row| row.get(0),
                    ).map_err(|e| Fail::Failed(e.to_string()))?;
                    self.org_limit_grants(&actor, &ritual, &grants).map_err(Fail::Denied)?
                }
            };
            let selected = Mutex::new(pet.selection.clone());
            let auth = reagent::Authority {
                deadline: Some(deadline), on_item: None, grants: &grants, selected: &selected,
                expected_digest: pet.digest.as_deref(), config: Some(&self.cfg), summon_id: None };
            let root = self.cfg.mail_root.as_deref();
            reagent::authorize(root, &pet.operation, &pet.arguments, &auth)?;
            if pet.digest.is_some() && !reagent::can_bind(Some(&self.cfg), &pet.operation, &pet.arguments) {
                return Err(Fail::Stale {
                    current: None, message: "the operation no longer has its recorded binding".into(),
                });
            }
            // The adapter checks the recorded digest exactly once, immediately
            // before its write. Failures carry the observed digest back here.
            reagent::perform(root, &pet.operation, &pet.arguments, pet.verify.as_ref(), &auth, &crate::io::Live)
        })();
        match applied {
            Ok((output, evidence)) => (PetitionState::Applied, json!({"output":output,"evidence":evidence})),
            Err(Fail::Stale { current, message }) => (PetitionState::Stale,
                json!({"recorded":pet.digest,"now":current,"error":message})),
            Err(f @ Fail::Unverified(_)) => (PetitionState::Unverified, json!({"error":f.message()})),
            Err(f) => (PetitionState::Failed, json!({"error":f.message()})),
        }
    }

    fn held_grants(&self, petition: &Petition) -> Result<Vec<Grant>, RpcErr> {
        let root = self.root_of(&petition.summon)?;
        let hash: Option<String> = self.db.lock().unwrap().query_row(
            "SELECT hash FROM summons WHERE id=?1 AND ritual=?2",
            params![root, petition.ritual],
            |row| row.get(0),
        ).optional().map_err(storage_error)?;
        let hash = hash.ok_or_else(|| RpcErr::conflict("the petition has no originating ritual content hash"))?;
        self.grants_for(&petition.ritual, &hash)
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
        let rendered = Self::render_requires(&def.requires, &inputs)?;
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
