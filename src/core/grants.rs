//! Authority grants, confirmation diffs, revocation, and contract inspection.

use super::*;

type ChildKey = (String, Option<u32>);
type MemoKey = (String, Option<u32>, u32);

struct OpenTargetWalk<'a> {
    db: &'a Connection,
    max_depth: u32,
    visiting: HashSet<ChildKey>,
    memo: HashMap<MemoKey, (u32, Vec<String>)>,
}

impl OpenTargetWalk<'_> {
    fn collect(
        &mut self,
        steps: &[ritual::Step],
        prefix: &str,
        depth: u32,
        out: &mut Vec<String>,
    ) -> Result<(), RpcErr> {
        for (idx, s) in steps.iter().enumerate() {
            let step_name = s.id.clone().unwrap_or_else(|| format!("#{}", idx + 1));
            let at = if prefix.is_empty() {
                step_name
            } else {
                format!("{prefix}{step_name}")
            };
            if s.open_target {
                let label = match &s.operation {
                    Some(op) => format!("{at} ({op})"),
                    None => at.clone(),
                };
                out.push(label);
            }
            if let Some(child_name) = &s.ritual {
                let key = (child_name.clone(), s.version);
                let memo_key = (child_name.clone(), s.version, depth);
                if depth < self.max_depth && !self.visiting.contains(&key) {
                    let cached = if let Some(entry) = self.memo.get(&memo_key) {
                        Some(entry.clone())
                    } else if let Some((ver, _, child_def)) =
                        Store::ritual_in(self.db, child_name, s.version)?
                    {
                        self.visiting.insert(key.clone());
                        let mut rel = Vec::new();
                        self.collect(&child_def.steps, "", depth + 1, &mut rel)?;
                        self.collect(&child_def.finally, "finally/", depth + 1, &mut rel)?;
                        self.visiting.remove(&key);
                        self.memo.insert(memo_key, (ver, rel.clone()));
                        Some((ver, rel))
                    } else {
                        None
                    };
                    if let Some((ver, rel)) = cached {
                        let child_prefix = format!("{at} > {child_name} v{ver} / ");
                        for item in rel {
                            out.push(format!("{child_prefix}{item}"));
                        }
                    }
                }
            }
            for sub in [&s.steps, &s.then, &s.otherwise, &s.fallback].into_iter().flatten() {
                self.collect(sub, prefix, depth, out)?;
            }
        }
        Ok(())
    }
}

pub(super) fn open_target_steps(db: &Connection, def: &ritual::Ritual, max_depth: u32) -> Result<Vec<String>, RpcErr> {
    let mut walk = OpenTargetWalk {
        db,
        max_depth,
        visiting: HashSet::new(),
        memo: HashMap::new(),
    };
    let mut out = Vec::new();
    walk.collect(&def.steps, "", 0, &mut out)?;
    walk.collect(&def.finally, "finally/", 0, &mut out)?;
    Ok(out)
}

impl Core {
    pub(super) fn grant_atoms(&self, p: &requests::Grant) -> Result<Vec<Grant>, RpcErr> {
        let scopes = &p.scopes;
        let mut out = Vec::new();
        for s in scopes {
            let reagent = s.reagent.clone();
            reagent::validate_grant_scope(&reagent, &p.on, &p.into).map_err(RpcErr::invalid)?;
            let known = reagent::tools_of_cfg(Some(&self.cfg), &reagent);
            if known.is_empty() {
                return Err(RpcErr::not_found(format!(
                    "no reagent `{reagent}` in the satchel"
                )));
            }
            let chosen: Vec<String> = if s.all {
                known.clone()
            } else {
                s.select.clone()
            };
            if chosen.is_empty() {
                return Err(RpcErr::invalid(format!(
                    "select tools from `{reagent}` or say `all`; omission never means all"
                )));
            }
            for t in chosen {
                if !known.iter().any(|k| k == &t) {
                    return Err(RpcErr::not_found(format!(
                        "reagent `{reagent}` has no tool `{t}`"
                    )));
                }
                out.push(Grant {
                    reagent: reagent.clone(),
                    action: t,
                    on: p.on.clone(),
                    into: p.into.clone(),
                });
            }
        }
        Ok(out)
    }

    pub(super) fn grant(&self, p: Value) -> Result<Value, RpcErr> {
        self.grant_for_hash(p, None)
    }

    pub(super) fn grant_for_hash(&self, p: Value, expected_hash: Option<&str>) -> Result<Value, RpcErr> {
        let p: requests::Grant = decode(p)?;
        let ritual = p.ritual.as_str();
        let atoms = self.grant_atoms(&p)?;
        let (hash, open_steps) = {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(storage_error)?;
            let actor = audit::current_actor();
            Self::org_authorize_grants(&tx, &actor, "grant", ritual, &atoms)?;
            let (_, hash, def) = Store::ritual_in(&tx, ritual, None)?
                .ok_or_else(|| RpcErr::not_found(format!("no ritual `{ritual}` in the grimoire")))?;
            Self::check_grant_hash(expected_hash.or(p.expected_hash.as_deref()), &hash)?;
            if !Self::pending_bindings(&tx, ritual, &hash)?.is_empty() {
                return Err(RpcErr::conflict(format!(
                    "grants suspended after a change. Review with `allow {ritual} --confirm`."
                )).with(json!({"current_hash": hash})));
            }
            let open_steps = open_target_steps(&tx, &def, self.cfg.max_depth())?;
            if !open_steps.is_empty() {
                if !p.confirm {
                    return Err(RpcErr::conflict(format!(
                        "ritual `{ritual}` has unwarded write targets (`open_target: true` / `unwarded_target: true`) on step(s): {}. Pass `--confirm` (or `confirm`) to grant it.",
                        open_steps.join(", ")
                    )).with(json!({"open_target_steps": open_steps, "current_hash": hash})));
                }
                if !actor.starts_with("local:") {
                    return Err(RpcErr::new(
                        "not_authorized",
                        4,
                        "confirming unwarded write targets requires the owner on the local unsigned socket",
                    ));
                }
            }
            for g in &atoms {
                tx.execute(
                    "INSERT OR IGNORE INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        ritual,
                        serde_json::to_string(g).unwrap_or_default(),
                        now_ms(),
                        hash,
                    ],
                ).map_err(storage_error)?;
            }
            self.audit_mutation(&tx, "grant.add", ritual, json!({"granted": atoms, "hash": hash, "open_target_steps": open_steps}))?;
            tx.commit().map_err(storage_error)?;
            (hash, open_steps)
        };
        let mut resp = json!({"ritual": ritual, "granted": atoms, "hash": hash});
        if !open_steps.is_empty() {
            resp["open_target_steps"] = json!(open_steps);
        }
        Ok(resp)
    }

    pub(super) fn check_grant_hash(expected: Option<&str>, current: &str) -> Result<(), RpcErr> {
        if expected.is_some_and(|expected| expected != current) {
            return Err(RpcErr::conflict(format!(
                "the ritual content changed. The current hash is {current}. Review it before granting authority."
            )).with(json!({"current_hash": current})));
        }
        Ok(())
    }

    pub(super) fn pending_bindings(db: &Connection, ritual: &str, hash: &str) -> Result<Vec<(Grant, String)>, RpcErr> {
        let bindings = Store::grant_bindings(db, ritual)?;
        let mut seen: HashSet<_> = bindings.iter()
            .filter(|(_, bound)| bound.as_deref() == Some(hash))
            .map(|(grant, _)| grant.clone())
            .collect();
        // Each atom is reviewed against its most recently granted content.
        Ok(bindings.into_iter().rev().filter_map(|(grant, old)| {
            let old = old?;
            seen.insert(grant.clone()).then_some((grant, old))
        }).collect())
    }

    pub(super) fn grant_confirm(&self, p: Value) -> Result<Value, RpcErr> {
        let actor = audit::current_actor();
        let p: requests::GrantConfirm = decode(p)?;
        let name = &p.ritual;
        let ((version, hash, current), pending, open_steps) = {
            let db = self.db.lock().unwrap();
            if !actor.starts_with("local:")
                && matches!(Self::org_mode_in(&db), Ok(org::OrgMode::Off | org::OrgMode::Initialized))
            {
                return Err(RpcErr::new("not_authorized", 4, "confirm ritual grants on the owner's local unsigned socket"));
            }
            Self::org_authorize_grants(&db, &actor, "grant_confirm", name, [])?;
            let current = Store::ritual_in(&db, name, None)?
                .ok_or_else(|| RpcErr::not_found(format!("no ritual `{name}` in the grimoire")))?;
            Self::check_grant_hash(p.expected_hash.as_deref(), &current.1)?;
            let open_steps = open_target_steps(&db, &current.2, self.cfg.max_depth())?;
            if !open_steps.is_empty() && !actor.starts_with("local:") {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    "confirming unwarded write targets requires the owner on the local unsigned socket",
                ));
            }
            let pending = Self::pending_bindings(&db, name, &current.1)?;
            Self::org_authorize_grants(&db, &actor, "grant_confirm", name, pending.iter().map(|(grant, _)| grant))?;
            if pending.is_empty() {
                let active: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM grants WHERE ritual=?1 AND ritual_hash=?2)",
                    params![name, current.1], |row| row.get(0),
                ).map_err(storage_error)?;
                let mut resp = json!({
                    "ritual": name, "hash": current.1, "version": current.0,
                    "pending": [], "confirmed": [], "effect_diff": [],
                    "approved": false, "next": null, "active": active,
                });
                if !open_steps.is_empty() {
                    resp["open_target_steps"] = json!(open_steps);
                }
                return Ok(resp);
            }
            (current, pending, open_steps)
        };
        let resolver = self.resolver();
        let effects = |def: &Ritual| ritual::validate_with_cfg(def, &resolver, &self.cfg, self.cfg.max_depth())
            .map(|effects| effects.iter().map(|effect| json!(effect)).collect::<Vec<_>>());
        let after = effects(&current)
            .map_err(|errors| RpcErr::invalid(ritual::contract_message(&errors)))?;
        let mut diffs = Vec::new();
        for old in pending.iter().map(|(_, hash)| hash).collect::<BTreeSet<_>>() {
            let previous = self.db.ritual_by_hash(name, old)?;
            let (before, diagnostics) = match previous.as_ref() {
                Some(previous) => match effects(previous) {
                    Ok(effects) => (effects, Vec::new()),
                    Err(errors) => (Vec::new(), errors),
                },
                None => (Vec::new(), vec!["the earlier definition is unavailable".to_string()]),
            };
            diffs.push(json!({
                "from_hash": old,
                "removed": before.iter().filter(|effect| !after.contains(effect)).collect::<Vec<_>>(),
                "added": after.iter().filter(|effect| !before.contains(effect)).collect::<Vec<_>>(),
                "definition_diff": grant_definition_diff(previous.as_ref(), &current),
                "previous_diagnostics": diagnostics,
            }));
        }
        let grants: Vec<_> = pending.iter().map(|(grant, _)| grant).collect();
        if p.expected_hash.is_none() {
            let command = format!("summonr allow {name} --confirm --hash {hash}");
            let mut resp = json!({
                "ritual": name, "hash": hash, "version": version, "pending": grants,
                "confirmed": [], "effect_diff": diffs, "approved": false,
                "next": command, "confirm_command": command,
            });
            if !open_steps.is_empty() {
                resp["open_target_steps"] = json!(open_steps);
            }
            return Ok(resp);
        }
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(storage_error)?;
        let (_, latest_hash, latest_def) = Store::ritual_in(&tx, name, None)?
            .ok_or_else(|| RpcErr::not_found(format!("no ritual `{name}` in the grimoire")))?;
        Self::check_grant_hash(Some(&hash), &latest_hash)?;
        let open_steps = open_target_steps(&tx, &latest_def, self.cfg.max_depth())?;
        if !open_steps.is_empty() && !actor.starts_with("local:") {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "confirming unwarded write targets requires the owner on the local unsigned socket",
            ));
        }
        if Self::pending_bindings(&tx, name, &hash)? != pending {
            return Err(RpcErr::conflict(format!(
                "the grants changed. Review with `allow {name} --confirm` and retry."
            )).with(json!({"current_hash": latest_hash})));
        }
        Self::org_authorize_grants(&tx, &actor, "grant_confirm", name, grants.iter().copied())?;
        for grant in &grants {
            tx.execute(
                "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, ?3, ?4)",
                params![name, serde_json::to_string(grant).unwrap_or_default(), now_ms(), hash],
            ).map_err(storage_error)?;
        }
        let detail = json!({
            "ritual": name, "hash": hash, "confirmed": grants,
            "from_hashes": pending.iter().map(|(_, old)| old).collect::<BTreeSet<_>>(),
            "open_target_steps": open_steps,
        });
        audit::append_audit_tx(&tx, &self.key, &actor, "grant.confirm", name, "ok", &detail)
            .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        let mut resp = json!({
            "ritual": name, "hash": hash, "version": version, "pending": [],
            "confirmed": grants, "effect_diff": diffs, "approved": true, "next": null,
        });
        if !open_steps.is_empty() {
            resp["open_target_steps"] = json!(open_steps);
        }
        Ok(resp)
    }

    pub(super) fn grant_list(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::GrantList = decode(p)?;
        let db = self.db.lock().unwrap();
        let actor = audit::current_actor();
        if let Some(ritual) = p.ritual.as_deref() {
            Self::org_authorize_grants(&db, &actor, "grant_list", ritual, [])?;
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM rituals WHERE name=?1)", [ritual], |row| row.get(0),
            ).map_err(storage_error)?;
            if !exists {
                return Err(RpcErr::not_found(format!("no ritual `{ritual}` in the grimoire")));
            }
        }
        let mut grants = Store::standing_grants(&db, p.ritual.as_deref())?;
        grants.retain(|row| {
            Self::org_authorize_grants(&db, &actor, "grant_list", &row.ritual, [&row.grant]).is_ok()
        });
        Ok(json!({"grants": grants}))
    }

    /// Which declared requirements are not yet granted: for one ritual and
    /// every child in its tree, or for every ritual in the grimoire. Only a
    /// ritual invoked directly needs grants; a child runs under its caller's.
    /// A requirement scoped by an input (`${inputs.x}`) is listed apart: it
    /// can be checked only with that input.
    pub(super) fn grant_check(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::GrantCheck = decode(p)?;
        let mut names: Vec<(String, Option<String>)> = Vec::new();
        match &p.ritual {
            Some(root) => {
                if self.load_ritual(root, None)?.is_none() {
                    return Err(RpcErr::not_found(format!("no ritual `{root}` in the grimoire")));
                }
                // Breadth first through `ritual:` steps; each name once.
                let mut queue = std::collections::VecDeque::from([(root.clone(), None)]);
                while let Some((name, called_by)) = queue.pop_front() {
                    if names.iter().any(|(n, _)| *n == name) {
                        continue;
                    }
                    if let Some((_, _, def)) = self.load_ritual(&name, None)? {
                        fn children(steps: &[ritual::Step], out: &mut Vec<String>) {
                            for s in steps {
                                if let Some(r) = &s.ritual {
                                    out.push(r.clone());
                                }
                                for inner in [&s.steps, &s.then, &s.otherwise, &s.fallback].into_iter().flatten() {
                                    children(inner, out);
                                }
                            }
                        }
                        let mut kids = Vec::new();
                        children(&def.steps, &mut kids);
                        children(&def.finally, &mut kids);
                        for k in kids {
                            queue.push_back((k, Some(name.clone())));
                        }
                    }
                    names.push((name, called_by));
                }
            }
            None => {
                for r in self.rituals()?.as_array().into_iter().flatten() {
                    if let Some(n) = r["ritual"].as_str().or_else(|| r["name"].as_str()) {
                        names.push((n.to_string(), None));
                    }
                }
            }
        }
        let mut report = Vec::new();
        for (name, called_by) in names {
            let Some((version, hash, def)) = self.load_ritual(&name, None)? else { continue };
            let grants = self.grants_for(&name, &hash)?;
            let (templated, fixed): (Vec<_>, Vec<_>) = def
                .requires
                .iter()
                .partition(|r| r.on.values().any(|v| v.contains("${")) || r.into.values().any(|v| v.to_string().contains("${")));
            let missing: Vec<Grant> = fixed
                .iter()
                .flat_map(|r| r.atoms())
                .filter(|need| !grants.iter().any(|g| g.covers(need)))
                .collect();
            report.push(json!({
                "ritual": name,
                "version": version,
                "called_by": called_by,
                "missing": missing.iter().map(Grant::describe).collect::<Vec<_>>(),
                "grant_commands": missing.iter().map(|g| allow_command(&name, g)).collect::<Vec<_>>(),
                "scoped_by_inputs": templated.iter().map(|r| format!("{}.{}", r.reagent, r.action)).collect::<Vec<_>>(),
            }));
        }
        let ready = report.iter().all(|r| r["missing"].as_array().is_some_and(Vec::is_empty) || !r["called_by"].is_null());
        Ok(json!({"rituals": report, "ready": ready}))
    }

    pub(super) fn revoke(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::Grant = decode(p)?;
        if p.expected_hash.is_some() {
            return Err(RpcErr::invalid("a revoke applies across ritual hashes"));
        }
        let ritual = p.ritual.as_str();
        let atoms = self.grant_atoms(&p)?;
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(storage_error)?;
        let existing = Store::grant_bindings(&tx, ritual)?;
        // An omitted scope withdraws the capability broadly.
        let mut seen = HashSet::new();
        let hit: Vec<&Grant> = existing
            .iter()
            .map(|(grant, _)| grant)
            .filter(|g| {
                seen.insert(*g) && atoms.iter().any(|a| {
                    a.reagent == g.reagent
                        && a.action == g.action
                        && (a.on.is_empty() || a.on == g.on)
                        && (a.into.is_empty() || a.into == g.into)
                })
            })
            .collect();
        Self::org_authorize_grants(&tx, &audit::current_actor(), "revoke", ritual, hit.iter().copied())?;
        for g in &hit {
            tx.execute(
                "DELETE FROM grants WHERE ritual=?1 AND grant_json=?2",
                params![ritual, serde_json::to_string(g).unwrap_or_default()],
            ).map_err(storage_error)?;
        }
        self.audit_mutation(&tx, "grant.revoke", ritual, json!({"revoked": hit}))?;
        tx.commit().map_err(storage_error)?;
        Ok(json!({"ritual": ritual, "revoked": hit}))
    }

    /// The concise contract a calling model needs: what to supply, what will
    /// happen, and whether authority is in place.
    pub(super) fn contract(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::Contract = decode(p)?;
        let name = p.name.as_str();
        let (version, hash, def) = self
            .load_ritual(name, None)?
            .ok_or_else(|| RpcErr::not_found(format!("no ritual `{name}` in the grimoire")))?;
        let (effects, return_types, _warnings) = ritual::validate_with_return_types_cfg(
            &def,
            &self.resolver(),
            &self.cfg,
            self.cfg.max_depth(),
        )
        .map_err(|errors| RpcErr::invalid(errors.join("; ")))?;
        let grants = self.grants_for(name, &hash)?;
        let missing: Vec<String> = def
            .requires
            .iter()
            .flat_map(Requirement::atoms)
            .filter(|n| !grants.iter().any(|g| g.covers(n)))
            .map(|g| g.describe())
            .collect();
        let pinned_work = self.latest_pinned_work(name, version)?;
        let mut contract_warnings: Vec<String> = pinned_work_warnings(&pinned_work).collect();
        for e in &effects {
            if e.open_target {
                contract_warnings.push(format!(
                    "step {} ({}): unwarded write target (`open_target: true` / `unwarded_target: true`); write target may depend on model output",
                    e.step, e.what
                ));
            }
        }
        Ok(json!({
            "ritual": name, "version": version, "hash": hash, "description": def.description,
            "language_version": def.language_version, "inputs": def.inputs, "returns": def.ret.keys().collect::<Vec<_>>(), "return_types": return_types, "output_schema": def.output_schema, "mana": def.mana,
            "effects": effects.iter().map(|e| json!({"step": e.step, "what": e.what, "effect": e.effect, "determinism":e.determinism, "unbound":e.unbound, "open_target":e.open_target, "notes": e.notes})).collect::<Vec<_>>(),
            "model_sites": effects.iter().filter(|e| e.kind == "model").map(|e| {
                let mut site = json!({"step": e.step, "model": e.what});
                if let Some(w) = crate::backend::resolve_context_window(
                    &self.cfg,
                    &e.what,
                    &std::collections::BTreeMap::new(),
                    true,
                    Some(std::time::Duration::from_secs(2)),
                ) {
                    site["context_window"] = json!(w.tokens);
                    site["context_window_source"] = json!(w.source);
                }
                site
            }).collect::<Vec<_>>(),
            "execution_class": if effects.iter().any(|e| e.kind == "model") {"model_dependent"} else if effects.iter().all(|e| e.effect == "pure") {"pure_deterministic"} else {"deterministic_with_io"},
            "pinned_work": pinned_work,
            "warnings": contract_warnings,
            "authority": if missing.is_empty() { json!("granted") } else { json!({"missing": missing, "note": "Only the user can grant authority; ask them."}) },
            "baseline": self.baseline(name, version)?.map(|baseline| {
                let account = &baseline["account"];
                json!({
                    "accuracy": account["accuracy"],
                    "accuracy_interval_95": account["accuracy_interval_95"],
                    "abstention_rate": account["abstention_rate"],
                    "cases": account["cases"],
                    "mean_ms": account["mean_ms"],
                    "tokens": account["tokens"],
                    "mode": baseline["mode"],
                    "recorded": baseline["created"],
                })
            }),
        }))
    }

}
