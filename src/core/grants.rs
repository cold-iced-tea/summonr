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

pub(super) type StepScopeMap = HashMap<String, (BTreeMap<String, String>, BTreeMap<String, String>)>;

fn resolve_scope_str(val: Option<&Value>, inputs: Option<&Map<String, Value>>) -> Option<String> {
    let raw = val?.as_str()?;
    if !raw.contains("${") {
        return Some(raw.to_string());
    }
    let inputs = inputs?;
    let key = raw.strip_prefix("${inputs.")?.strip_suffix('}')?;
    inputs.get(key)?.as_str().map(String::from)
}

fn step_scope_for_args(
    op: &str,
    args: Option<&BTreeMap<String, Value>>,
    inputs: Option<&Map<String, Value>>,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut on = BTreeMap::new();
    let mut into = BTreeMap::new();
    let Some((reagent, action)) = op.split_once('.') else {
        return (on, into);
    };
    let Some(args) = args else {
        return (on, into);
    };
    match reagent {
        "file" | "sight" => {
            if let Some(root) = resolve_scope_str(args.get("root"), inputs) {
                on.insert("root".into(), root);
            }
        }
        "git" | "gh" | "trial" => {
            if let Some(repo) = resolve_scope_str(args.get("repo"), inputs) {
                on.insert("repo".into(), repo);
            }
        }
        "cmd" => {
            if let Some(cmd) = resolve_scope_str(args.get("command"), inputs) {
                on.insert("command".into(), cmd);
            }
        }
        "http" => {
            if let Some(raw_url) = resolve_scope_str(args.get("url"), inputs) {
                if let Ok(u) = url::Url::parse(&raw_url) {
                    on.insert("origin".into(), u.origin().ascii_serialization());
                }
            }
        }
        "mail" => {
            if let Some(folder) = resolve_scope_str(args.get("folder"), inputs) {
                if action == "move" {
                    into.insert("folder".into(), folder);
                } else {
                    on.insert("folder".into(), folder);
                }
            }
        }
        _ => {}
    }
    (on, into)
}

fn collect_step_scopes(
    steps: &[ritual::Step],
    prefix: &str,
    resolver: ritual::Resolver<'_>,
    inputs: Option<&Map<String, Value>>,
    depth: u32,
    max_depth: u32,
    out: &mut StepScopeMap,
) {
    for (idx, s) in steps.iter().enumerate() {
        let step_name = s.id.clone().unwrap_or_else(|| format!("#{}", idx + 1));
        let at = if prefix.is_empty() {
            step_name
        } else {
            format!("{prefix}{step_name}")
        };
        if let Some(op) = &s.operation {
            out.insert(at.clone(), step_scope_for_args(op, s.arguments.as_ref(), inputs));
        }
        if let Some(child_name) = &s.ritual {
            if depth < max_depth {
                if let Some((ver, _, child_def)) = resolver(child_name, s.version) {
                    let child_prefix = format!("{at} > {child_name} v{ver} / ");
                    collect_step_scopes(&child_def.steps, &child_prefix, resolver, None, depth + 1, max_depth, out);
                    let fin_prefix = format!("{child_prefix}finally/");
                    collect_step_scopes(&child_def.finally, &fin_prefix, resolver, None, depth + 1, max_depth, out);
                }
            }
        }
        for sub in [&s.steps, &s.then, &s.otherwise, &s.fallback].into_iter().flatten() {
            collect_step_scopes(sub, prefix, resolver, inputs, depth, max_depth, out);
        }
    }
}

pub(super) fn step_scopes_for(
    def: &ritual::Ritual,
    resolver: ritual::Resolver<'_>,
    inputs: Option<&Map<String, Value>>,
    max_depth: u32,
) -> StepScopeMap {
    let mut out = HashMap::new();
    collect_step_scopes(&def.steps, "", resolver, inputs, 0, max_depth, &mut out);
    collect_step_scopes(&def.finally, "finally/", resolver, inputs, 0, max_depth, &mut out);
    out
}

fn grant_matches_step_scope(
    g: &Grant,
    step_on: &BTreeMap<String, String>,
    step_into: &BTreeMap<String, String>,
) -> bool {
    let dir_roots = ritual::has_directory_roots(&g.reagent);
    let on_ok = g.on.iter().all(|(k, v)| {
        if k == "under" && dir_roots {
            match step_on.get("root") {
                Some(r) => ritual::root_is_under(r, v),
                None => true,
            }
        } else if k == "root" && dir_roots {
            match step_on.get(k) {
                Some(sv) => ritual::normalize_grant_path(sv) == ritual::normalize_grant_path(v),
                None => true,
            }
        } else {
            match step_on.get(k) {
                Some(sv) => sv == v,
                None => true,
            }
        }
    });
    let into_ok = g.into.iter().all(|(k, v)| match step_into.get(k) {
        Some(sv) => {
            if dir_roots && (k == "root" || k == "under") {
                ritual::normalize_grant_path(sv) == ritual::normalize_grant_path(v)
            } else {
                sv == v
            }
        }
        None => true,
    });
    on_ok && into_ok
}

pub(super) fn effect_floor(
    grants: &[Grant],
    step: &str,
    what: &str,
    effect: &str,
    step_scopes: &StepScopeMap,
) -> Option<ritual::Floor> {
    if matches!(effect, "read" | "pure") {
        return None;
    }
    let (reagent, action) = what.split_once('.')?;
    let empty = (BTreeMap::new(), BTreeMap::new());
    let (step_on, step_into) = step_scopes.get(step).unwrap_or(&empty);
    grants
        .iter()
        .filter(|g| g.reagent == reagent && g.action == action && grant_matches_step_scope(g, step_on, step_into))
        .map(|g| g.hold)
        .max()
}

/// Whether removing `removed` while `remaining` stay in place would lower the
/// effective approval floor or widen `open_targets` for any write operation
/// still covered by `remaining`.
pub(super) fn removal_lowers_floor(
    cfg: &Config,
    removed: &[Grant],
    remaining: &[Grant],
) -> bool {
    removed.iter().any(|r| {
        reagent::is_write_effect(Some(cfg), &r.reagent, &r.action)
            && remaining.iter().any(|k| {
                let lowers_hold = r.hold == ritual::Floor::Always && k.hold < ritual::Floor::Always;
                let opens_targets = !r.open_targets && k.open_targets;
                (lowers_hold || opens_targets)
                    && !ritual::intersect_grants(
                        std::slice::from_ref(k),
                        std::slice::from_ref(r),
                    )
                    .is_empty()
            })
    })
}

pub(super) fn partition_revoked(
    existing: &[(Grant, Option<String>)],
    atoms: &[Grant],
) -> (Vec<Grant>, Vec<Grant>) {
    let matches_revoke = |g: &Grant| {
        atoms.iter().any(|a| {
            a.reagent == g.reagent
                && a.action == g.action
                && (a.on.is_empty() || a.on == g.on)
                && (a.into.is_empty() || a.into == g.into)
        })
    };
    let mut removed = Vec::new();
    let mut remaining = Vec::new();
    for (g, _) in existing {
        if matches_revoke(g) {
            removed.push(g.clone());
        } else {
            remaining.push(g.clone());
        }
    }
    (removed, remaining)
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
                let is_write = reagent::is_write_effect(Some(&self.cfg), &reagent, &t);
                if !is_write && p.hold == Some(ritual::Floor::Always) && !s.all {
                    return Err(RpcErr::invalid(format!(
                        "read or pure operation `{reagent}.{t}` cannot take an approval floor"
                    )));
                }
                if !is_write && p.open_targets == Some(true) && !s.all {
                    return Err(RpcErr::invalid(format!(
                        "read or pure operation `{reagent}.{t}` cannot take open targets"
                    )));
                }
                let hold = if is_write {
                    p.hold.unwrap_or(ritual::Floor::Always)
                } else {
                    ritual::Floor::Never
                };
                let open_targets = if is_write {
                    p.open_targets.unwrap_or(false)
                } else {
                    false
                };
                out.push(Grant {
                    reagent: reagent.clone(),
                    action: t,
                    on: p.on.clone(),
                    into: p.into.clone(),
                    hold,
                    open_targets,
                });
            }
        }
        Ok(out)
    }

    #[cfg(test)]
    pub(super) fn grant(&self, p: Value) -> Result<Value, RpcErr> {
        self.grant_for_hash_checked(p, None, false)
    }

    pub(super) fn grant_for_hash(&self, p: Value, expected_hash: Option<&str>) -> Result<Value, RpcErr> {
        self.grant_for_hash_checked(p, expected_hash, false)
    }

    /// Compute the effective grant atoms for `p` after the handler's `hold`
    /// and `open_targets` defaulting against existing stored grants on
    /// `p.ritual`. Used before calling `Core::authorize(Act::Grant { atoms })`
    /// so `authorize` always sees effective atoms (never raw defaults).
    pub(super) fn compute_effective_grant_atoms(
        &self,
        p: &requests::Grant,
    ) -> Result<Vec<Grant>, RpcErr> {
        let ritual = p.ritual.as_str();
        let mut atoms = self.grant_atoms(p)?;
        let db = self.db.lock().unwrap();
        let latest_hash = Store::ritual_in(&db, ritual, None)?.map(|(_, h, _)| h);
        let all_rows: Vec<(Grant, Option<String>)> = {
            let mut st = db
                .prepare("SELECT grant_json, ritual_hash FROM grants WHERE ritual=?1")
                .map_err(storage_error)?;
            let rows = st
                .query_map(params![ritual], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .map_err(storage_error)?;
            let mut out = Vec::new();
            for row in rows {
                let (raw, rhash) = row.map_err(storage_error)?;
                if let Ok(parsed) = serde_json::from_str::<Grant>(&raw) {
                    out.push((parsed, rhash));
                }
            }
            out
        };
        let current_existing: Vec<&Grant> = match latest_hash.as_deref() {
            Some(h) => all_rows
                .iter()
                .filter(|(_, rhash)| rhash.as_deref() == Some(h))
                .map(|(parsed, _)| parsed)
                .collect(),
            None => Vec::new(),
        };
        for g in &mut atoms {
            let has_current = current_existing.iter().any(|e| e.same_scope(g));
            let same_scope_rows: Vec<&Grant> = all_rows
                .iter()
                .map(|(parsed, _)| parsed)
                .filter(|parsed| parsed.same_scope(g))
                .collect();
            if !same_scope_rows.is_empty() {
                let max_hold = same_scope_rows
                    .iter()
                    .map(|r| r.hold)
                    .max()
                    .unwrap_or(ritual::Floor::Never);
                let all_open = same_scope_rows.iter().all(|r| r.open_targets);
                if p.hold.is_none() && has_current {
                    g.hold = max_hold;
                }
                if p.open_targets.is_none() {
                    g.open_targets = all_open;
                }
            }
        }
        Ok(atoms)
    }

    pub(super) fn grant_for_hash_checked(
        &self,
        p: Value,
        expected_hash: Option<&str>,
        presence_skipped: bool,
    ) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::Grant = decode(p)?;
        let ritual = p.ritual.as_str();
        let effective_atoms = self.compute_effective_grant_atoms(&p)?;
        self.authorize(
            &who,
            &principal::Act::Grant {
                ritual,
                atoms: &effective_atoms,
            },
        )?;
        let mut atoms = self.grant_atoms(&p)?;
        let (hash, open_steps) = {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(storage_error)?;
            let actor = audit::current_actor();
            let (_, hash, def) = Store::ritual_in(&tx, ritual, None)?
                .ok_or_else(|| RpcErr::not_found(format!("no ritual `{ritual}` in the grimoire")))?;
            Self::check_grant_hash(expected_hash.or(p.expected_hash.as_deref()), &hash)?;
            if !Self::pending_bindings(&tx, ritual, &hash)?.is_empty() {
                return Err(RpcErr::conflict(format!(
                    "grants suspended after a change. Review with `allow {ritual} --confirm`."
                )).with(json!({"current_hash": hash})));
            }
            // Load every row for this ritual across all hashes so floor and
            // open_targets comparisons use the cross-hash effective values
            // (matching Store::grants) and stay consistent across hashes.
            let all_rows: Vec<(String, Grant, Option<String>, i64)> = {
                let mut st = tx
                    .prepare("SELECT grant_json, ritual_hash, created FROM grants WHERE ritual=?1")
                    .map_err(storage_error)?;
                let rows = st
                    .query_map(params![ritual], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    })
                    .map_err(storage_error)?;
                let mut out = Vec::new();
                for row in rows {
                    let (raw, rhash, created) = row.map_err(storage_error)?;
                    if let Ok(parsed) = serde_json::from_str::<Grant>(&raw) {
                        out.push((raw, parsed, rhash, created));
                    }
                }
                out
            };
            let current_existing: Vec<&Grant> = all_rows
                .iter()
                .filter(|(_, _, rhash, _)| rhash.as_deref() == Some(hash.as_str()))
                .map(|(_, parsed, _, _)| parsed)
                .collect();

            let mut effective_priors: Vec<Option<(ritual::Floor, bool)>> = Vec::with_capacity(atoms.len());
            let mut all_have_current_row = !atoms.is_empty();
            let mut any_lowers_or_opens = false;
            for g in &mut atoms {
                let has_current = current_existing.iter().any(|e| e.same_scope(g));
                if !has_current {
                    all_have_current_row = false;
                }
                let same_scope_rows: Vec<&Grant> = all_rows
                    .iter()
                    .map(|(_, parsed, _, _)| parsed)
                    .filter(|parsed| parsed.same_scope(g))
                    .collect();
                let eff_prior = if same_scope_rows.is_empty() {
                    None
                } else {
                    let max_hold = same_scope_rows
                        .iter()
                        .map(|r| r.hold)
                        .max()
                        .unwrap_or(ritual::Floor::Never);
                    let all_open = same_scope_rows.iter().all(|r| r.open_targets);
                    Some((max_hold, all_open))
                };
                if let Some((eff_hold, eff_open)) = eff_prior {
                    if p.hold.is_none() && has_current {
                        g.hold = eff_hold;
                    }
                    if p.open_targets.is_none() {
                        g.open_targets = eff_open;
                    }
                }
                let is_write = reagent::is_write_effect(Some(&self.cfg), &g.reagent, &g.action);
                let lowers_floor = match eff_prior {
                    Some((eff_hold, _)) => eff_hold > g.hold,
                    None => is_write && g.hold == ritual::Floor::Never,
                };
                let opens_targets = g.open_targets && !eff_prior.is_some_and(|(_, eff_open)| eff_open);
                if lowers_floor || opens_targets {
                    any_lowers_or_opens = true;
                    if !actor.starts_with("local:") {
                        return Err(RpcErr::new(
                            "not_authorized",
                            4,
                            "lowering an approval floor or opening write targets requires the owner on the local unsigned socket",
                        ));
                    }
                }
                effective_priors.push(eff_prior);
            }
            let is_pure_raise = all_have_current_row
                && !p.confirm
                && p.open_targets != Some(true)
                && p.hold == Some(ritual::Floor::Always)
                && !any_lowers_or_opens;
            if presence_skipped && !is_pure_raise {
                return Err(RpcErr::new("not_authorized", 4, crate::presence::PRESENCE_HINT)
                    .with(json!({"presence_required": true, "method": "grant"})));
            }
            let open_steps = open_target_steps(&tx, &def, self.cfg.max_depth())?;
            if !open_steps.is_empty() && !is_pure_raise {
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
            for (g, eff_prior) in atoms.iter().zip(effective_priors) {
                let new_json = serde_json::to_string(g).unwrap_or_default();
                // Rewrite every mismatched same-scope row across all hashes,
                // whether or not a row already exists at the current hash.
                for (raw, parsed, rhash, created) in &all_rows {
                    if parsed.same_scope(g)
                        && (parsed.hold != g.hold || parsed.open_targets != g.open_targets)
                    {
                        tx.execute(
                            "DELETE FROM grants WHERE ritual=?1 AND ritual_hash IS ?2 AND grant_json=?3",
                            params![ritual, rhash, raw],
                        )
                        .map_err(storage_error)?;
                        tx.execute(
                            "INSERT OR IGNORE INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, ?3, ?4)",
                            params![ritual, new_json, created, rhash],
                        )
                        .map_err(storage_error)?;
                    }
                }
                if !current_existing.iter().any(|e| e.same_scope(g)) {
                    tx.execute(
                        "INSERT OR IGNORE INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, ?3, ?4)",
                        params![ritual, new_json, now_ms(), hash],
                    )
                    .map_err(storage_error)?;
                }
                if let Some((eff_hold, _)) = eff_prior {
                    if eff_hold != g.hold {
                        self.audit_mutation(
                            &tx,
                            "grant.floor",
                            ritual,
                            json!({
                                "grant": g,
                                "from": eff_hold,
                                "to": g.hold,
                                "hash": hash,
                            }),
                        )?;
                    }
                }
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
        let scope_key = |g: &Grant| (g.reagent.clone(), g.action.clone(), g.on.clone(), g.into.clone());
        let mut seen: HashSet<_> = bindings.iter()
            .filter(|(_, bound)| bound.as_deref() == Some(hash))
            .map(|(grant, _)| scope_key(grant))
            .collect();
        // Each atom is reviewed against its most recently granted content.
        Ok(bindings.into_iter().rev().filter_map(|(grant, old)| {
            let old = old?;
            seen.insert(scope_key(&grant)).then_some((grant, old))
        }).collect())
    }

    pub(super) fn grant_confirm(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let actor = audit::current_actor();
        let p: requests::GrantConfirm = decode(p)?;
        let name = &p.ritual;
        self.authorize(&who, &principal::Act::Grant { ritual: name, atoms: &[] })?;
        let ((version, hash, current), pending, open_steps) = {
            let db = self.db.lock().unwrap();
            if !actor.starts_with("local:")
                && matches!(Self::org_mode_in(&db), Ok(org::OrgMode::Off | org::OrgMode::Initialized))
            {
                return Err(RpcErr::new("not_authorized", 4, "confirm ritual grants on the owner's local unsigned socket"));
            }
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
        let pending_atoms: Vec<Grant> = pending.iter().map(|(g, _)| g.clone()).collect();
        self.authorize(
            &who,
            &principal::Act::Grant {
                ritual: name,
                atoms: &pending_atoms,
            },
        )?;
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
        let who = principal::require_principal()?;
        let p: requests::GrantList = decode(p)?;
        if let Some(ritual) = p.ritual.as_deref() {
            self.authorize(&who, &principal::Act::Grant { ritual, atoms: &[] })?;
        }
        let mut grants = {
            let db = self.db.lock().unwrap();
            if let Some(ritual) = p.ritual.as_deref() {
                let exists: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM rituals WHERE name=?1)", [ritual], |row| row.get(0),
                ).map_err(storage_error)?;
                if !exists {
                    return Err(RpcErr::not_found(format!("no ritual `{ritual}` in the grimoire")));
                }
            }
            Store::standing_grants(&db, p.ritual.as_deref())?
        };
        grants.retain(|row| {
            self.authorize(
                &who,
                &principal::Act::Grant {
                    ritual: &row.ritual,
                    atoms: std::slice::from_ref(&row.grant),
                },
            )
            .is_ok()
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

    #[cfg(test)]
    pub(super) fn revoke(&self, p: Value) -> Result<Value, RpcErr> {
        self.revoke_checked(p, false)
    }

    pub(super) fn revoke_checked(&self, p: Value, presence_skipped: bool) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::Grant = decode(p)?;
        if p.expected_hash.is_some() {
            return Err(RpcErr::invalid("a revoke applies across ritual hashes"));
        }
        let ritual = p.ritual.as_str();
        let atoms = self.grant_atoms(&p)?;
        // Pre-compute the matching stored grants so `Core::authorize(Act::Grant)`
        // runs without holding the DB mutex.
        let pre_hit: Vec<Grant> = {
            let db = self.db.lock().unwrap();
            let existing = Store::grant_bindings(&db, ritual)?;
            let (removed_all, _) = partition_revoked(&existing, &atoms);
            let mut seen = HashSet::new();
            removed_all
                .into_iter()
                .filter(|g| seen.insert(g.clone()))
                .collect()
        };
        self.authorize(
            &who,
            &principal::Act::Grant {
                ritual,
                atoms: &pre_hit,
            },
        )?;
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(storage_error)?;
        let actor = audit::current_actor();
        let existing = Store::grant_bindings(&tx, ritual)?;
        let (removed_all, remaining) = partition_revoked(&existing, &atoms);
        if removal_lowers_floor(&self.cfg, &removed_all, &remaining) {
            if !actor.starts_with("local:") {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    "revoking an approval floor while another grant still covers the operation requires the owner on the local unsigned socket",
                ));
            }
            if presence_skipped {
                return Err(RpcErr::new("not_authorized", 4, crate::presence::PRESENCE_HINT)
                    .with(json!({"presence_required": true, "method": "revoke"})));
            }
        }
        // An omitted scope withdraws the capability broadly.
        let mut seen = HashSet::new();
        let hit: Vec<&Grant> = removed_all
            .iter()
            .filter(|g| seen.insert(*g))
            .collect();
        let hit_owned: Vec<Grant> = hit.iter().copied().cloned().collect();
        if hit_owned != pre_hit {
            return Err(RpcErr::conflict("the ritual's grants changed while revoking; retry"));
        }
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
        let step_scopes = step_scopes_for(&def, &self.resolver(), None, self.cfg.max_depth());
        Ok(json!({
            "ritual": name, "version": version, "hash": hash, "description": def.description,
            "language_version": def.language_version, "inputs": def.inputs, "returns": def.ret.keys().collect::<Vec<_>>(), "return_types": return_types, "output_schema": def.output_schema, "mana": def.mana,
            "effects": effects.iter().map(|e| {
                let mut obj = json!({"step": e.step, "what": e.what, "effect": e.effect, "determinism": e.determinism, "unbound": e.unbound, "open_target": e.open_target, "notes": e.notes});
                if let Some(floor) = effect_floor(&grants, &e.step, &e.what, &e.effect, &step_scopes) {
                    obj["floor"] = json!(floor);
                }
                obj
            }).collect::<Vec<_>>(),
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
