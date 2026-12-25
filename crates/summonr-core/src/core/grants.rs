//! Authority grants, confirmation diffs, revocation, and contract inspection.

use super::*;

/// Effective prior `(strictest_floor, all_open_targets)` across same-scope
/// stored grant rows for a ritual.
pub(super) fn effective_prior_for(same_scope_rows: &[&Grant]) -> Option<(ritual::Floor, bool)> {
    summonr_authority::principal::effective_prior_for(same_scope_rows)
}

/// Single shared rule for whether granting `atom` lowers an approval floor or
/// opens write targets relative to `eff_prior` (shared by `grants.rs` and
/// `principal/authorize.rs`).
pub(super) fn atom_lowers_or_opens_prior(
    cfg: &Config,
    atom: &Grant,
    eff_prior: Option<(ritual::Floor, bool)>,
) -> bool {
    let is_write = reagent::is_write_effect(Some(cfg), &atom.reagent, &atom.action);
    summonr_authority::principal::floor_lowered_or_opened(is_write, atom, eff_prior)
}

/// How a declared requirement atom stands against a ritual's grants.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Standing {
    /// Covered whatever the inputs.
    Covered,
    /// Scoped by an input, and some grant covers it for some inputs only.
    DependsOnInputs,
    /// No grant covers it for any input.
    Missing,
}

/// What a child needs from its caller's grants, over every call site.
#[derive(Default)]
struct CallerStanding {
    missing: Vec<String>,
    depends: Vec<String>,
}

fn push_once(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn is_template(v: &str) -> bool {
    v.contains("${")
}

/// The ritual's requirements rendered as run admission renders them: with
/// `inputs`, or with none when no requirement is scoped by an input. `None`
/// when they depend on inputs that are not known.
fn rendered_requires(def: &Ritual, inputs: Option<&Value>, data_bytes: usize) -> Result<Option<Vec<Requirement>>, RpcErr> {
    match inputs {
        Some(inputs) => Core::render_requires(&def.requires, inputs, data_bytes).map(Some),
        None if def.requires.iter().any(Requirement::is_templated) => Ok(None),
        None => Core::render_requires(&def.requires, &json!({}), data_bytes).map(Some),
    }
}

/// Whether `grants` cover `need` for every input, for some, or for none.
/// `need` may still hold `${...}` templates. It is covered for every input
/// only by a grant that covers it without naming any templated scope key;
/// a grant that names one could match some rendered value, never all.
pub(super) fn atom_standing(grants: &[Grant], need: &Grant) -> Standing {
    let templated_on: BTreeSet<&str> =
        need.on.iter().filter(|(_, v)| is_template(v)).map(|(k, _)| k.as_str()).collect();
    let templated_into: BTreeSet<&str> =
        need.into.iter().filter(|(_, v)| is_template(v)).map(|(k, _)| k.as_str()).collect();
    if templated_on.is_empty() && templated_into.is_empty() {
        return if grants.iter().any(|g| g.covers(need)) { Standing::Covered } else { Standing::Missing };
    }
    let dir_roots = ritual::has_directory_roots(&need.reagent);
    // A directory grant's `under` is checked against the needed `root`.
    let names_templated = |g: &Grant| {
        g.on.keys().any(|k| templated_on.contains(k.as_str()) || (dir_roots && k == "under" && templated_on.contains("root")))
            || g.into.keys().any(|k| templated_into.contains(k.as_str()))
    };
    if grants.iter().any(|g| g.covers(need) && !names_templated(g)) {
        return Standing::Covered;
    }
    // Could some rendering match? Put the grant's own value in place of
    // each template, and ask the grant.
    let could = grants.iter().filter(|g| g.reagent == need.reagent && g.action == need.action).any(|g| {
        let mut probe = need.clone();
        for (k, v) in probe.on.iter_mut().filter(|(_, v)| is_template(v)) {
            let value = g.on.get(k).or_else(|| if dir_roots && k == "root" { g.on.get("under") } else { None });
            if let Some(value) = value {
                v.clone_from(value);
            }
        }
        for (k, v) in probe.into.iter_mut().filter(|(_, v)| is_template(v)) {
            if let Some(value) = g.into.get(k) {
                v.clone_from(value);
            }
        }
        g.covers(&probe)
    });
    if could { Standing::DependsOnInputs } else { Standing::Missing }
}

/// A grant whose templates are shown as placeholders to fill in
/// (`${inputs.root}` becomes `<inputs.root>`), for a suggested command.
fn placeholder_grant(g: &Grant) -> Grant {
    let fill = |m: &BTreeMap<String, String>| -> BTreeMap<String, String> {
        m.iter()
            .map(|(k, v)| {
                let v = if is_template(v) { v.replace("${", "<").replace('}', ">") } else { v.clone() };
                (k.clone(), v)
            })
            .collect()
    };
    Grant { on: fill(&g.on), into: fill(&g.into), ..g.clone() }
}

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
            for sub in s.child_blocks() {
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
    match reagent::scope_kind(reagent) {
        Some(reagent::ScopeKind::DirectoryRoot) => {
            if let Some(root) = resolve_scope_str(args.get("root"), inputs) {
                on.insert("root".into(), root);
            }
        }
        Some(reagent::ScopeKind::Named(key)) => {
            if let Some(val) = resolve_scope_str(args.get(key), inputs) {
                on.insert(key.into(), val);
            }
        }
        Some(reagent::ScopeKind::Origin) => {
            if let Some(raw_url) = resolve_scope_str(args.get("url"), inputs) {
                if let Ok(u) = summonr_reagents::reagents::http_reagent::parse_url(&raw_url) {
                    on.insert("origin".into(), u.origin().ascii_serialization());
                }
            }
        }
        Some(reagent::ScopeKind::MailFolder) => {
            if let Some(folder) = resolve_scope_str(args.get("folder"), inputs) {
                if action == "move" {
                    into.insert("folder".into(), folder);
                } else {
                    on.insert("folder".into(), folder);
                }
            }
        }
        Some(reagent::ScopeKind::None) | None => {}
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
        for sub in s.child_blocks() {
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
    ritual::meet_scope_maps(&g.reagent, true, &g.on, step_on).is_some()
        && ritual::meet_scope_maps(&g.reagent, false, &g.into, step_into).is_some()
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
                let lowers_hold = r.hold > k.hold;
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
                if !is_write && p.hold.is_some_and(|h| h > ritual::Floor::Never) && !s.all {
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

    /// Single source of truth for resolving effective grant atoms against stored
    /// grants in `db` (applying `hold` and `open_targets` defaulting across all
    /// hashes of `p.ritual`). Returns `(all_rows, effective_priors, all_have_current_row)`.
    #[allow(clippy::type_complexity)]
    fn resolve_effective_grant_atoms_in(
        db: &Connection,
        p: &requests::Grant,
        latest_hash: Option<&str>,
        atoms: &mut [Grant],
    ) -> Result<
        (
            Vec<(String, Grant, Option<String>, i64)>,
            Vec<Option<(ritual::Floor, bool)>>,
            bool,
        ),
        RpcErr,
    > {
        let ritual = p.ritual.as_str();
        let all_rows: Vec<(String, Grant, Option<String>, i64)> = {
            let mut st = db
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
        let current_existing: Vec<&Grant> = match latest_hash {
            Some(h) => all_rows
                .iter()
                .filter(|(_, _, rhash, _)| rhash.as_deref() == Some(h))
                .map(|(_, parsed, _, _)| parsed)
                .collect(),
            None => Vec::new(),
        };
        let mut effective_priors: Vec<Option<(ritual::Floor, bool)>> = Vec::with_capacity(atoms.len());
        let mut all_have_current_row = !atoms.is_empty();
        for g in atoms.iter_mut() {
            let has_current = current_existing.iter().any(|e| e.same_scope(g));
            if !has_current {
                all_have_current_row = false;
            }
            let same_scope_rows: Vec<&Grant> = all_rows
                .iter()
                .map(|(_, parsed, _, _)| parsed)
                .filter(|parsed| parsed.same_scope(g))
                .collect();
            let eff_prior = effective_prior_for(&same_scope_rows);
            if let Some((eff_hold, eff_open)) = eff_prior {
                if p.hold.is_none() && has_current {
                    g.hold = eff_hold;
                }
                if p.open_targets.is_none() {
                    g.open_targets = eff_open;
                }
            }
            effective_priors.push(eff_prior);
        }
        Ok((all_rows, effective_priors, all_have_current_row))
    }

    /// Compute the effective grant atoms for `p` after the handler's `hold`
    /// and `open_targets` defaulting against existing stored grants on
    /// `p.ritual`. Used before calling `Core::authorize(Act::Grant { atoms })`
    /// so `authorize` always sees effective atoms (never raw defaults).
    pub(super) fn compute_effective_grant_atoms(
        &self,
        p: &requests::Grant,
    ) -> Result<Vec<Grant>, RpcErr> {
        let mut atoms = self.grant_atoms(p)?;
        let db = self.db.lock().unwrap();
        let latest_hash = Store::ritual_in(&db, p.ritual.as_str(), None)?.map(|(_, h, _)| h);
        Self::resolve_effective_grant_atoms_in(&db, p, latest_hash.as_deref(), &mut atoms)?;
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
        // R8H4: refuse any grant whose path overlaps Summonr's own config,
        // state (including ro-index and sandboxes), or runtime dirs in either
        // direction.
        for g in &atoms {
            if g.reagent == "file" {
                for key in ["root", "under"] {
                    if let Some(raw) = g.on.get(key) {
                        if let Some(prot) = self.overlaps_summonr_protected_dir(Path::new(raw)) {
                            return Err(RpcErr::invalid(format!(
                                "grant on `{raw}` overlaps Summonr's protected directory `{}` and is refused",
                                prot.display()
                            )));
                        }
                    }
                }
            } else if g.reagent == "cmd" && (g.action == "write" || g.action == "*") {
                if let Some(cmd_name) = g.on.get("command") {
                    if let Some(cmd_cfg) = self.cfg.commands.get(cmd_name) {
                        if let Some(prot) = self.overlaps_summonr_protected_dir(Path::new(&cmd_cfg.cwd)) {
                            return Err(RpcErr::invalid(format!(
                                "cmd.write grant on `{cmd_name}` (cwd `{}`) overlaps Summonr's protected directory `{}` and is refused",
                                cmd_cfg.cwd,
                                prot.display()
                            )));
                        }
                    }
                }
            }
        }
        let (hash, open_steps) = self.db.tx(|tx| {
            let (_, hash, def) = Store::ritual_in(tx, ritual, None)?
                .ok_or_else(|| RpcErr::not_found(format!("no ritual `{ritual}` in the grimoire")))?;
            Self::check_grant_hash(expected_hash.or(p.expected_hash.as_deref()), &hash)?;
            if !Self::pending_bindings(tx, ritual, &hash)?.is_empty() {
                return Err(RpcErr::conflict(format!(
                    "grants suspended after a change. Review with `allow {ritual} --confirm`."
                )).with(json!({"current_hash": hash})));
            }
            // Resolve effective atoms inside the transaction using the exact
            // same helper and refuse if concurrent grant changes caused drift
            // from the atoms authorized above.
            let (all_rows, effective_priors, all_have_current_row) =
                Self::resolve_effective_grant_atoms_in(tx, &p, Some(&hash), &mut atoms)?;
            if atoms != effective_atoms {
                return Err(RpcErr::conflict(
                    "the ritual's grants changed while granting; retry",
                ));
            }
            let current_existing: Vec<&Grant> = all_rows
                .iter()
                .filter(|(_, _, rhash, _)| rhash.as_deref() == Some(hash.as_str()))
                .map(|(_, parsed, _, _)| parsed)
                .collect();

            let mut any_lowers_or_opens = false;
            for (g, eff_prior) in atoms.iter().zip(effective_priors.iter().copied()) {
                if atom_lowers_or_opens_prior(&self.cfg, g, eff_prior) {
                    any_lowers_or_opens = true;
                    if who != principal::PrincipalId::Owner {
                        return Err(RpcErr::new(
                            "not_authorized",
                            4,
                            "lowering an approval floor or opening write targets requires the owner on the local unsigned socket",
                        ));
                    }
                }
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
            let open_steps = open_target_steps(tx, &def, self.cfg.max_depth())?;
            if !open_steps.is_empty() && !is_pure_raise {
                if !p.confirm {
                    return Err(RpcErr::conflict(format!(
                        "ritual `{ritual}` has unwarded write targets (`open_target: true` / `unwarded_target: true`) on step(s): {}. Pass `--confirm` (or `confirm`) to grant it.",
                        open_steps.join(", ")
                    )).with(json!({"open_target_steps": open_steps, "current_hash": hash})));
                }
                if who != principal::PrincipalId::Owner {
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
                        )?;
                        tx.execute(
                            "INSERT OR IGNORE INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, ?3, ?4)",
                            params![ritual, new_json, created, rhash],
                        )?;
                    }
                }
                if !current_existing.iter().any(|e| e.same_scope(g)) {
                    tx.execute(
                        "INSERT OR IGNORE INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, ?3, ?4)",
                        params![ritual, new_json, now_ms(), hash],
                    )?;
                }
                if let Some((eff_hold, _)) = eff_prior {
                    if eff_hold != g.hold {
                        self.audit_mutation(
                            tx,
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
            self.audit_mutation(tx, "grant.add", ritual, json!({"granted": atoms, "hash": hash, "open_target_steps": open_steps}))?;
            Ok((hash, open_steps))
        })?;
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
        let p: requests::GrantConfirm = decode(p)?;
        let name = &p.ritual;
        self.authorize(&who, &principal::Act::GrantStored { ritual: name, atoms: &[] })?;
        let ((version, hash, current), pending, open_steps) = {
            let db = self.db.lock().unwrap();
            if who != principal::PrincipalId::Owner
                && matches!(Self::org_mode_in(&db), Ok(org::OrgMode::Off | org::OrgMode::Initialized))
            {
                return Err(RpcErr::new("not_authorized", 4, "confirm ritual grants on the owner's local unsigned socket"));
            }
            let current = Store::ritual_in(&db, name, None)?
                .ok_or_else(|| RpcErr::not_found(format!("no ritual `{name}` in the grimoire")))?;
            Self::check_grant_hash(p.expected_hash.as_deref(), &current.1)?;
            let open_steps = open_target_steps(&db, &current.2, self.cfg.max_depth())?;
            if !open_steps.is_empty() && who != principal::PrincipalId::Owner {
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
            &principal::Act::GrantStored {
                ritual: name,
                atoms: &pending_atoms,
            },
        )?;
        let resolver = self.resolver();
        let effects = |def: &Ritual| {
            ritual::validate_ritual(def, &resolver, Some(&self.cfg), self.cfg.max_depth())
                .map(|report| report.effects.iter().map(|effect| json!(effect)).collect::<Vec<_>>())
        };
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
        let open_steps = self.db.tx(|tx| {
            let (_, latest_hash, latest_def) = Store::ritual_in(tx, name, None)?
                .ok_or_else(|| RpcErr::not_found(format!("no ritual `{name}` in the grimoire")))?;
            Self::check_grant_hash(Some(&hash), &latest_hash)?;
            let open_steps = open_target_steps(tx, &latest_def, self.cfg.max_depth())?;
            if !open_steps.is_empty() && who != principal::PrincipalId::Owner {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    "confirming unwarded write targets requires the owner on the local unsigned socket",
                ));
            }
            if Self::pending_bindings(tx, name, &hash)? != pending {
                return Err(RpcErr::conflict(format!(
                    "the grants changed. Review with `allow {name} --confirm` and retry."
                )).with(json!({"current_hash": latest_hash})));
            }
            for grant in &grants {
                tx.execute(
                    "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, ?3, ?4)",
                    params![name, serde_json::to_string(grant).unwrap_or_default(), now_ms(), hash],
                )?;
            }
            let detail = json!({
                "ritual": name, "hash": hash, "confirmed": grants,
                "from_hashes": pending.iter().map(|(_, old)| old).collect::<BTreeSet<_>>(),
                "open_target_steps": open_steps,
            });
            self.audit_mutation(tx, "grant.confirm", name, detail)?;
            Ok(open_steps)
        })?;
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
            self.authorize(&who, &principal::Act::GrantStored { ritual, atoms: &[] })?;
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
                &principal::Act::GrantStored {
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
    /// ritual invoked directly needs grants; a child runs under its caller's,
    /// narrowed to its own requirements rendered with the inputs it is given,
    /// exactly as the runtime narrows them (`under_caller`).
    ///
    /// A requirement scoped by an input (`${inputs.x}`) is rendered with the
    /// inputs in `args`, the way run admission renders it. Without them it is
    /// never counted as granted: it is `missing` when no grant could cover it
    /// for any input, and `depends_on_inputs` when one could. `ready` is true
    /// only when every requirement is known to be covered.
    pub(super) fn grant_check(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let eff = self.effective_principal(&who)?;
        let p: requests::GrantCheck = decode(p)?;
        if let Some(root) = &p.ritual {
            if !eff.scope.allows_ritual(root) {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    format!("ritual `{root}` is outside your scope"),
                ));
            }
        }
        // The root's inputs, resolved as `run` resolves them. A ritual that
        // declares no inputs needs none to be rendered.
        let mut root_inputs = None;
        if let Some(root) = &p.ritual {
            if let Some((_, _, def)) = self.load_ritual(root, None)? {
                if !p.args.is_empty() || def.inputs.is_empty() {
                    root_inputs = Some(ritual::resolve_inputs(&def, &p.args).map_err(RpcErr::invalid)?);
                }
            }
        }
        let mut names: Vec<(String, Option<String>)> = Vec::new();
        match &p.ritual {
            Some(root) => {
                if self.load_ritual(root, None)?.is_none() {
                    return Err(RpcErr::not_found(format!("no ritual `{root}` in the grimoire")));
                }
                // Breadth first through `ritual:` steps; each name once.
                let mut queue = std::collections::VecDeque::from([(root.clone(), None)]);
                while let Some((name, called_by)) = queue.pop_front() {
                    if !eff.scope.allows_ritual(&name) {
                        return Err(RpcErr::new(
                            "not_authorized",
                            4,
                            format!("ritual `{name}` is outside your scope"),
                        ));
                    }
                    if names.iter().any(|(n, _)| *n == name) {
                        continue;
                    }
                    if let Some((_, _, def)) = self.load_ritual(&name, None)? {
                        for (k, _) in def.direct_child_refs() {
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
        // What each child needs from its caller's grants, per call site.
        let mut under_caller: BTreeMap<String, CallerStanding> = BTreeMap::new();
        if let Some(root) = &p.ritual {
            if let Some((_, hash, def)) = self.load_ritual(root, None)? {
                let grants = self.grants_for(root, &hash)?;
                let effective = rendered_requires(&def, root_inputs.as_ref(), self.cfg.data_bytes())?
                    .map(|rendered| ritual::narrow_grants(&grants, &rendered));
                self.check_calls(&def, root_inputs.as_ref(), effective.as_deref(), 0, &mut under_caller)?;
            }
        }
        let mut report = Vec::new();
        for (name, called_by) in names {
            let Some((version, hash, def)) = self.load_ritual(&name, None)? else { continue };
            let grants = self.grants_for(&name, &hash)?;
            let inputs = if called_by.is_none() { root_inputs.as_ref() } else { None };
            let mut missing: Vec<Grant> = Vec::new();
            let mut depends: Vec<Grant> = Vec::new();
            let mut scoped: Vec<String> = Vec::new();
            match rendered_requires(&def, inputs, self.cfg.data_bytes())? {
                // Rendered as run admission renders them: a definite answer.
                Some(rendered) => missing.extend(
                    rendered
                        .iter()
                        .flat_map(Requirement::atoms)
                        .filter(|need| !grants.iter().any(|g| g.covers(need))),
                ),
                None => {
                    for need in def.requires.iter().flat_map(Requirement::atoms) {
                        match atom_standing(&grants, &need) {
                            Standing::Covered => {}
                            Standing::DependsOnInputs => depends.push(need),
                            Standing::Missing => missing.push(need),
                        }
                    }
                    scoped = def
                        .requires
                        .iter()
                        .filter(|r| r.is_templated())
                        .map(|r| format!("{}.{}", r.reagent, r.action))
                        .collect();
                }
            }
            let mut row = json!({
                "ritual": name,
                "version": version,
                "called_by": called_by,
                "missing": missing.iter().map(Grant::describe).collect::<Vec<_>>(),
                "grant_commands": group_allow_commands(&name, &missing.iter().map(placeholder_grant).collect::<Vec<_>>()),
                "depends_on_inputs": depends.iter().map(Grant::describe).collect::<Vec<_>>(),
                "scoped_by_inputs": scoped,
            });
            if called_by.is_some() {
                let standing = under_caller.remove(&name).unwrap_or_default();
                row["under_caller"] = json!({
                    "missing": standing.missing,
                    "depends_on_inputs": standing.depends,
                });
            }
            report.push(row);
        }
        let empty = |v: &Value| v.as_array().is_none_or(Vec::is_empty);
        // A child needs its own grants only if invoked directly; what it
        // needs under its caller counts.
        let relevant = |r: &Value| -> [Value; 2] {
            if r["called_by"].is_null() {
                [r["missing"].clone(), r["depends_on_inputs"].clone()]
            } else {
                [r["under_caller"]["missing"].clone(), r["under_caller"]["depends_on_inputs"].clone()]
            }
        };
        let ready = report.iter().all(|r| relevant(r).iter().all(empty));
        let definitely_missing = report.iter().any(|r| !empty(&relevant(r)[0]));
        Ok(json!({
            "rituals": report,
            "ready": ready,
            "depends_on_inputs": !ready && !definitely_missing,
        }))
    }

    /// Walk the `ritual:` steps under `def` as the runtime would call them:
    /// each child's inputs rendered from its caller's (when they are known
    /// and depend on nothing computed during the run), its requirements
    /// rendered with them, and its grants narrowed from its caller's.
    /// `effective` is the caller's narrowed grants, when known.
    fn check_calls(
        &self,
        def: &Ritual,
        inputs: Option<&Value>,
        effective: Option<&[Grant]>,
        depth: u32,
        out: &mut BTreeMap<String, CallerStanding>,
    ) -> Result<(), RpcErr> {
        if depth >= self.cfg.max_depth() {
            return Ok(());
        }
        for step in def.child_ritual_steps() {
            let Some(name) = step.ritual.as_deref() else { continue };
            let Some((_, _, child)) = self.load_ritual(name, step.version)? else { continue };
            let child_inputs = inputs.and_then(|inputs| {
                let scope = crate::exec::Scope {
                    data_bytes: self.cfg.data_bytes(),
                    inputs: inputs.clone(),
                    frames: vec![],
                    input_tainted: HashSet::new(),
                    caller_abstained: false,
                    input_abstain: HashSet::new(),
                    input_partial_failure: HashSet::new(),
                    input_secret: HashSet::new(),
                    withheld_read: Default::default(),
                };
                let raw = Value::Object(step.arguments.clone().unwrap_or_default().into_iter().collect());
                let args = ritual::render_value(&raw, &scope).ok()?;
                ritual::resolve_inputs(&child, args.as_object()?).ok()
            });
            let rendered = rendered_requires(&child, child_inputs.as_ref(), self.cfg.data_bytes()).ok().flatten();
            let entry = out.entry(name.to_string()).or_default();
            let child_effective = match (effective, rendered) {
                (Some(effective), Some(rendered)) => {
                    let narrowed = ritual::narrow_grants(effective, &rendered);
                    for need in rendered.iter().flat_map(Requirement::atoms) {
                        if !narrowed.iter().any(|g| g.covers(&need)) {
                            push_once(&mut entry.missing, need.describe());
                        }
                    }
                    Some(narrowed)
                }
                _ => {
                    for need in child.requires.iter().flat_map(Requirement::atoms) {
                        push_once(&mut entry.depends, need.describe());
                    }
                    None
                }
            };
            self.check_calls(&child, child_inputs.as_ref(), child_effective.as_deref(), depth + 1, out)?;
        }
        Ok(())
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
            &principal::Act::GrantStored {
                ritual,
                atoms: &pre_hit,
            },
        )?;
        let hit = self.db.tx(|tx| {
            let existing = Store::grant_bindings(tx, ritual)?;
            let (removed_all, remaining) = partition_revoked(&existing, &atoms);
            if removal_lowers_floor(&self.cfg, &removed_all, &remaining) {
                if who != principal::PrincipalId::Owner {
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
            let hit: Vec<Grant> = removed_all
                .into_iter()
                .filter(|g| seen.insert(g.clone()))
                .collect();
            if hit != pre_hit {
                return Err(RpcErr::conflict("the ritual's grants changed while revoking; retry"));
            }
            for g in &hit {
                tx.execute(
                    "DELETE FROM grants WHERE ritual=?1 AND grant_json=?2",
                    params![ritual, serde_json::to_string(g).unwrap_or_default()],
                )?;
            }
            self.audit_mutation(tx, "grant.revoke", ritual, json!({"revoked": hit}))?;
            Ok(hit)
        })?;
        Ok(json!({"ritual": ritual, "revoked": hit}))
    }

    /// The concise contract a calling model needs: what to supply, what will
    /// happen, and whether authority is in place.
    pub(super) fn contract(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let eff = self.effective_principal(&who)?;
        let p: requests::Contract = decode(p)?;
        let name = p.name.as_str();
        if !matches!(who, principal::PrincipalId::Owner) && !eff.scope.allows_ritual(name) {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!("principal `{who}` is not permitted to inspect ritual `{name}`"),
            ));
        }
        let (version, hash, def) = self
            .load_ritual(name, None)?
            .ok_or_else(|| RpcErr::not_found(format!("no ritual `{name}` in the grimoire")))?;
        if !matches!(who, principal::PrincipalId::Owner) {
            for child in self.call_tree(&def)? {
                if !eff.scope.allows_ritual(&child) {
                    return Err(RpcErr::new(
                        "not_authorized",
                        4,
                        format!(
                            "principal `{who}` is not permitted to inspect child ritual `{child}` of `{name}`"
                        ),
                    ));
                }
            }
        }
        let ritual::ValidationReport {
            effects,
            return_types,
            ..
        } = ritual::validate_ritual(&def, &self.resolver(), Some(&self.cfg), self.cfg.max_depth())
            .map_err(|errors| RpcErr::invalid(errors.join("; ")))?;
        let grants = self.grants_for(name, &hash)?;
        // Without inputs, a requirement scoped by an input is never reported
        // as granted; `preview_ritual` renders it with the inputs.
        let mut missing: Vec<String> = Vec::new();
        let mut depends: Vec<String> = Vec::new();
        for need in def.requires.iter().flat_map(Requirement::atoms) {
            match atom_standing(&grants, &need) {
                Standing::Covered => {}
                Standing::DependsOnInputs => depends.push(need.describe()),
                Standing::Missing => missing.push(need.describe()),
            }
        }
        let authority = match (missing.is_empty(), depends.is_empty()) {
            (true, true) => json!("granted"),
            (_, true) => json!({"missing": missing, "note": "Only the user can grant authority; ask them."}),
            _ => json!({
                "missing": missing,
                "depends_on_inputs": depends,
                "note": "Whether the grants cover these depends on the inputs; preview with the inputs to check. Only the user can grant authority; ask them.",
            }),
        };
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
            "authority": authority,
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

/// The `summonr allow` command that grants one missing atom.
/// Group grants that share `(reagent, on, into)` into a single `summonr allow ... --select a,b,c`
/// command, preserving first-seen order and deduplicating actions.
pub(super) fn group_allow_commands(ritual: &str, grants: &[Grant]) -> Vec<String> {
    type Key<'a> = (&'a str, &'a BTreeMap<String, String>, &'a BTreeMap<String, String>);
    let mut order: Vec<Key<'_>> = Vec::new();
    let mut actions: Vec<Vec<&str>> = Vec::new();
    for g in grants {
        let key: Key<'_> = (g.reagent.as_str(), &g.on, &g.into);
        if let Some(idx) = order.iter().position(|k| k == &key) {
            if !actions[idx].contains(&g.action.as_str()) {
                actions[idx].push(g.action.as_str());
            }
        } else {
            order.push(key);
            actions.push(vec![g.action.as_str()]);
        }
    }
    order
        .into_iter()
        .zip(actions)
        .map(|((reagent, on, into), acts)| {
            let mut c = format!("summonr allow {ritual} --from {reagent} --select {}", acts.join(","));
            for (k, v) in on {
                c.push_str(&format!(" --on {k}={v}"));
            }
            for (k, v) in into {
                c.push_str(&format!(" --into {k}={v}"));
            }
            c
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn http_args(url: &str) -> BTreeMap<String, Value> {
        let mut args = BTreeMap::new();
        args.insert("url".into(), json!(url));
        args
    }

    #[test]
    fn step_scope_preview_requires_valid_http_or_https_url() {
        let (on, into) = step_scope_for_args(
            "http.get_text",
            Some(&http_args("https://api.example.com/v1/items")),
            None,
        );
        assert_eq!(on.get("origin").map(String::as_str), Some("https://api.example.com"));
        assert!(into.is_empty());

        let (on_upper, _) = step_scope_for_args(
            "http.get_text",
            Some(&http_args("HTTP://Example.COM:8080/path")),
            None,
        );
        assert_eq!(
            on_upper.get("origin").map(String::as_str),
            Some("http://example.com:8080")
        );

        let nested_blob = format!("{}https://api.example.com/item", "blob:".repeat(64));
        for rejected in [
            "blob:https://api.example.com/item",
            nested_blob.as_str(),
            "ftp://files.example.com/archive.tar",
            "file:///etc/hosts",
            "javascript:alert(1)",
            "https://user:pass@api.example.com/v1",
            "https://api.example.com/v1#frag",
        ] {
            let (on_bad, into_bad) =
                step_scope_for_args("http.get_text", Some(&http_args(rejected)), None);
            assert!(
                on_bad.is_empty() && into_bad.is_empty(),
                "non-HTTP(S) or invalid URL `{rejected}` must not produce a scope origin, got {on_bad:?}"
            );
        }
    }
}
