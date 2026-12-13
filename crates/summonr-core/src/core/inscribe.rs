//! Inscribing rituals into the grimoire and listing/reading versions.

use super::principal::{Act, PrincipalId};
use super::*;

pub(super) struct RitualRemovalPlan {
    pub(super) saved: Vec<(u32, String)>,
    pub(super) targets: Vec<(u32, String)>,
    pub(super) kept: Vec<(u32, String)>,
    pub(super) removed_grants: Vec<(Grant, Option<String>)>,
    pub(super) remaining_grants: Vec<Grant>,
    pub(super) removed_only: Vec<Grant>,
}

/// Every ritual-creation path routes through `Core::save_ritual_as` so
/// `Act::Save { ritual }` is authorized in one place (N10, hunt #2).
pub(crate) enum SaveSource<'a> {
    Inscribe {
        def: &'a Ritual,
        replace: bool,
        effects: &'a [Effect],
        source_path: Option<&'a Path>,
    },
    Session {
        def: &'a Ritual,
        replace: bool,
        effects: &'a [Effect],
        session_id: &'a str,
    },
    Proposal {
        id: &'a str,
        confirm: bool,
    },
    ReliquaryInscribe {
        pack: &'a crate::reliquary::SignedPack,
        trusted: &'a crate::keys::PublicKey,
        replace: bool,
    },
    ReliquaryImport {
        pack: &'a crate::reliquary::SignedPack,
        trusted: &'a crate::keys::PublicKey,
        replace: bool,
    },
}

impl Core {
    pub(super) fn inscribe(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::Inscribe = decode(p)?;
        let path = PathBuf::from(&p.cwd).join(&p.path);
        self.authorize(&who, &Act::ReadPath { path: &path })?;
        let canon = std::fs::canonicalize(&path)
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        self.authorize(&who, &Act::ReadPath { path: &canon })?;
        if canon.is_dir() {
            return self.inscribe_dir(&who, &canon, &p);
        }
        self.inscribe_one(&who, &canon, &p)
    }

    pub(super) fn inscribe_one(
        &self,
        who: &PrincipalId,
        path: &Path,
        p: &requests::Inscribe,
    ) -> Result<Value, RpcErr> {
        let path = path.to_path_buf();
        let mut def = self.load_file(&path)?;
        if let Some(name) = &p.name {
            def.ritual = name.clone();
        }
        let ritual::ValidationReport {
            effects,
            mut warnings,
            ..
        } = ritual::validate_ritual(&def, &self.resolver(), Some(&self.cfg), self.cfg.max_depth())
            .map_err(|errs| {
                RpcErr::invalid(format!(
                    "{} is not valid:\n  {}",
                    path.display(),
                    errs.join("\n  ")
                ))
            })?;
        let mut saved = self.save_ritual_as(
            who,
            SaveSource::Inscribe {
                def: &def,
                replace: p.replace,
                effects: &effects,
                source_path: Some(&path),
            },
        )?;
        warnings.extend(ritual::lint(&def));
        if let Some(saved_warnings) = saved["warnings"].as_array_mut() {
            saved_warnings.extend(warnings.into_iter().map(Value::String));
        }
        Ok(saved)
    }

    /// Inscribe every ritual file in a directory (`*.yaml`, `*.yml`; not
    /// drills or rites), children before the parents that call them. Rituals
    /// named but not in the directory must already be inscribed. A cycle is
    /// refused before anything is inscribed.
    pub(super) fn inscribe_dir(
        &self,
        who: &PrincipalId,
        dir: &Path,
        p: &requests::Inscribe,
    ) -> Result<Value, RpcErr> {
        if p.name.is_some() {
            return Err(RpcErr::invalid("`as NAME` names one ritual; it cannot be used when inscribing a directory"));
        }
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", dir.display())))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|f| {
                let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("");
                f.is_file()
                    && (name.ends_with(".yaml") || name.ends_with(".yml"))
                    && ![".drill.yaml", ".drill.yml", ".rite.yaml", ".rite.yml"].iter().any(|x| name.ends_with(x))
            })
            .collect();
        files.sort();
        // name -> (file, children named in its steps)
        let mut found: BTreeMap<String, (PathBuf, BTreeSet<String>)> = BTreeMap::new();
        for f in &files {
            let text = std::fs::read_to_string(f)
                .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", f.display())))?;
            let def = ritual::parse_definition(f, &text)
                .map_err(|e| RpcErr::invalid(format!("{}: {e}", f.display())))?;
            let children: BTreeSet<String> = def
                .direct_child_refs()
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            if let Some((other, _)) = found.get(&def.ritual) {
                return Err(RpcErr::invalid(format!(
                    "{} and {} both define ritual `{}`",
                    other.display(),
                    f.display(),
                    def.ritual
                )));
            }
            found.insert(def.ritual.clone(), (f.clone(), children));
        }
        // Depth-first order: a ritual after every ritual in the directory it calls.
        fn visit(
            name: &str,
            found: &BTreeMap<String, (PathBuf, BTreeSet<String>)>,
            path: &mut Vec<String>,
            done: &mut Vec<String>,
        ) -> Result<(), String> {
            if done.iter().any(|d| d == name) {
                return Ok(());
            }
            if let Some(i) = path.iter().position(|p| p == name) {
                let mut cycle = path[i..].to_vec();
                cycle.push(name.to_string());
                return Err(cycle.join(" -> "));
            }
            path.push(name.to_string());
            for child in &found[name].1 {
                if found.contains_key(child) {
                    visit(child, found, path, done)?;
                }
            }
            path.pop();
            done.push(name.to_string());
            Ok(())
        }
        let mut order = Vec::new();
        for name in found.keys() {
            visit(name, &found, &mut Vec::new(), &mut order).map_err(|cycle| {
                RpcErr::invalid(format!(
                    "rituals in {} call each other in a cycle: {cycle}; nothing was inscribed",
                    dir.display()
                ))
            })?;
        }
        let mut inscribed = Vec::new();
        for name in &order {
            match self.inscribe_one(who, &found[name].0, p) {
                Ok(v) => inscribed.push(v),
                Err(mut e) => {
                    let done: Vec<&str> = inscribed.iter().filter_map(|v| v["ritual"].as_str()).collect();
                    if !done.is_empty() {
                        e.message = format!("{} (already inscribed from this directory: {})", e.message, done.join(", "));
                    }
                    e.data = json!({"inscribed": inscribed});
                    return Err(e);
                }
            }
        }
        Ok(json!({"directory": dir.display().to_string(), "inscribed": inscribed}))
    }

    /// Single save path for all five ritual-creation sources. Authorizes
    /// `Act::Save { ritual }` for every ritual name being saved before writing.
    pub(crate) fn save_ritual_as(
        &self,
        who: &PrincipalId,
        source: SaveSource<'_>,
    ) -> Result<Value, RpcErr> {
        match source {
            SaveSource::Inscribe {
                def,
                replace,
                effects,
                source_path,
            } => {
                self.authorize(who, &Act::Save { ritual: &def.ritual })?;
                self.save_ritual_version(def, replace, effects, source_path)
            }
            SaveSource::Session {
                def,
                replace,
                effects,
                session_id,
            } => {
                self.authorize(who, &Act::Save { ritual: &def.ritual })?;
                let mut saved = self.save_ritual_version(def, replace, effects, None)?;
                saved["session"] = json!(session_id);
                Ok(saved)
            }
            SaveSource::Proposal { id, confirm } => {
                let name: String = {
                    let db = self.db.lock().unwrap();
                    db.query_row(
                        "SELECT name FROM ritual_proposals WHERE id=?1",
                        [id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(storage_error)?
                    .ok_or_else(|| RpcErr::not_found(format!("no ritual proposal `{id}`")))?
                };
                self.authorize(who, &Act::Save { ritual: &name })?;
                self.proposal_decide_inner(id, true, confirm)
            }
            SaveSource::ReliquaryInscribe {
                pack,
                trusted,
                replace,
            }
            | SaveSource::ReliquaryImport {
                pack,
                trusted,
                replace,
            } => {
                for pr in pack
                    .manifest
                    .children
                    .iter()
                    .chain(std::iter::once(&pack.manifest.root))
                {
                    self.authorize(who, &Act::Save { ritual: &pr.name })?;
                }
                self.inscribe_verified_pack(pack, trusted, replace)
            }
        }
    }

    fn save_ritual_version(
        &self,
        def: &Ritual,
        replace: bool,
        effects: &[Effect],
        source_path: Option<&Path>,
    ) -> Result<Value, RpcErr> {
        let hash = ritual::content_hash(def);
        let (out, changed) = self.db.tx(|tx| {
            let latest = Store::ritual_in(tx, &def.ritual, None)?;
            let next = Store::next_ritual_version(tx, &def.ritual)?;
            let version = match &latest {
                Some((v, h, _)) if *h == hash => {
                    return Ok((
                        json!({
                            "ritual": def.ritual, "version": v, "hash": hash,
                            "unchanged": true, "effects": effects, "warnings": [],
                        }),
                        false,
                    ));
                }
                Some(_) if replace => next,
                Some((v, _, _)) => {
                    return Err(RpcErr::conflict(format!(
                        "ritual `{}` already exists at version {v} with different contents; add `replacement` (`--replace`) to save version {next}",
                        def.ritual,
                    )))
                }
                None => next,
            };
            let pinned_work = Store::older_pinned_work(tx, &def.ritual, version)?;
            let suspended = Self::pending_bindings(tx, &def.ritual, &hash)?.len();
            // Grants are bound to content: content that was saved before
            // comes back with the grants made for it.
            let reactivated = Store::grant_bindings(tx, &def.ritual)?
                .iter()
                .filter(|(_, bound)| bound.as_deref() == Some(hash.as_str()))
                .count();
            let mut warnings: Vec<_> = pinned_work_warnings(&pinned_work).collect();
            if reactivated > 0 {
                let (noun, verb) = if reactivated == 1 { ("grant", "applies") } else { ("grants", "apply") };
                warnings.insert(0, format!(
                    "{reactivated} {noun} made for this same content earlier {verb} again. Review with `summonr allow list {}`.",
                    def.ritual,
                ));
            }
            if suspended > 0 {
                let noun = if suspended == 1 { "grant" } else { "grants" };
                warnings.insert(0, format!(
                    "{suspended} {noun} suspended for this version. Review with `summonr allow {} --confirm`.",
                    def.ritual,
                ));
            }
            tx.execute(
                "INSERT INTO rituals (name, version, hash, def, created, source_path)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![def.ritual, version, hash, ritual::canonical_json(def), now_ms(),
                    source_path.map(Path::to_string_lossy)],
            )?;
            self.audit_mutation(
                tx,
                "ritual.inscribe",
                &def.ritual,
                json!({"version": version, "hash": hash}),
            )?;
            Ok((
                json!({
                    "ritual": def.ritual, "version": version, "hash": hash,
                    "unchanged": false, "effects": effects, "warnings": warnings,
                    "suspended_grants": suspended, "reactivated_grants": reactivated,
                    "pinned_work": pinned_work,
                }),
                true,
            ))
        })?;
        if changed {
            self.refresh_saved_ritual_warning_in(&self.db.lock().unwrap());
        }
        Ok(out)
    }

    pub(super) fn rituals(&self) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let eff = self.effective_principal(&who)?;
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare("SELECT name, MAX(version), COUNT(*), MAX(created) FROM rituals GROUP BY name ORDER BY name")
            .map_err(storage_error)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_err(storage_error)?;
        let list: Vec<(String, u32, i64, i64)> =
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)?;
        drop(st);
        drop(db);
        Ok(Value::Array(
            list.into_iter()
                .filter(|(name, _, _, _)| eff.scope.allows_ritual(name))
                .map(|(name, version, versions, created)| {
                    let def = self.load_ritual(&name, Some(version))?.map(|r| r.2);
                    Ok(json!({
                        "ritual": name, "version": version, "versions": versions, "saved": created,
                        "description": def.as_ref().map(|d| d.description.clone()),
                        "model": def.as_ref().and_then(|d| d.model.clone()),
                        "inputs": def.as_ref().map(|d| d.inputs.keys().cloned().collect::<Vec<_>>()),
                        "input_decls": def.as_ref().map(|d| d.inputs.clone()),
                        "output_schema": def.as_ref().and_then(|d| d.output_schema.clone()),
                        "baseline": self.baseline(&name, version)?.is_some(),
                    }))
                })
                .collect::<Result<Vec<_>,RpcErr>>()?,
        ))
    }

    pub(super) fn ritual_read(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let eff = self.effective_principal(&who)?;
        let p: requests::RitualRead = decode(p)?;
        let name = p.name.as_str();
        if !eff.scope.allows_ritual(name) {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!("ritual `{name}` is outside your scope"),
            ));
        }
        let version = p.version;
        let (v, hash, def) = self
            .load_ritual(name, version)?
            .ok_or_else(|| self.missing_ritual_or_version(name, version, true))?;
        let mut base = self.baseline(name, v)?;
        if let Some(b) = base.as_mut() {
            b.as_object_mut().unwrap().remove("set_json");
        }
        let pinned_work = self.latest_pinned_work(name, v)?;
        let warnings: Vec<_> = pinned_work_warnings(&pinned_work).collect();
        Ok(json!({
            "ritual": name, "version": v, "hash": hash, "definition": def,
            "grants": self.grants_for(name, &hash)?, "baseline": base,
            "pinned_work": pinned_work, "warnings": warnings,
        }))
    }

    /// Efface one saved version of a ritual, or every version. Its grants
    /// and (with the last version) familiar allowances go too. Run records,
    /// epitaphs and the audit log are never touched: past runs keep their
    /// own copy of what ran, so they still read and verify. A tombstone per
    /// version keeps version numbers from ever being reused.
    /// Plan which saved versions and bound grants of `name` would be removed
    /// by `ritual_remove` (shared between pre-authorization and the write
    /// transaction so both run the exact same logic).
    pub(super) fn plan_ritual_removal(
        db: &Connection,
        name: &str,
        version: Option<u32>,
    ) -> Result<RitualRemovalPlan, RpcErr> {
        let saved: Vec<(u32, String)> = {
            let mut q = db
                .prepare("SELECT version, hash FROM rituals WHERE name=?1 ORDER BY version")
                .map_err(storage_error)?;
            let rows = q
                .query_map([name], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(storage_error)?;
            rows.collect::<Result<_, _>>().map_err(storage_error)?
        };
        if saved.is_empty() {
            return Err(Self::no_ritual_err_in(db, name, ""));
        }
        let (targets, kept): (Vec<_>, Vec<_>) = saved
            .iter()
            .cloned()
            .partition(|(v, _)| version.is_none_or(|want| *v == want));
        if targets.is_empty() {
            let have: Vec<String> = saved.iter().map(|(v, _)| v.to_string()).collect();
            return Err(RpcErr::not_found(format!(
                "ritual `{name}` has no version {}; saved versions: {}",
                version.unwrap_or_default(),
                have.join(", ")
            )));
        }
        let hashes: BTreeSet<&str> = targets.iter().map(|(_, h)| h.as_str()).collect();
        let kept_hashes: BTreeSet<&str> = kept.iter().map(|(_, h)| h.as_str()).collect();
        let all_bindings = Store::grant_bindings(db, name)?;
        let mut removed_grants: Vec<(Grant, Option<String>)> = Vec::new();
        let mut remaining_grants: Vec<Grant> = Vec::new();
        for (grant, hash) in all_bindings {
            let is_removed = match hash.as_deref() {
                Some(h) => hashes.contains(h) && !kept_hashes.contains(h),
                None => kept.is_empty(),
            };
            if is_removed {
                removed_grants.push((grant, hash));
            } else {
                remaining_grants.push(grant);
            }
        }
        let removed_only: Vec<Grant> = removed_grants.iter().map(|(g, _)| g.clone()).collect();
        Ok(RitualRemovalPlan {
            saved,
            targets,
            kept,
            removed_grants,
            remaining_grants,
            removed_only,
        })
    }

    pub(super) fn ritual_remove_checked(&self, p: Value, presence_skipped: bool) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::RitualRemove = decode(p)?;
        let name = p.name.as_str();
        // Pre-read saved versions and the grants that would be removed so
        // authorization runs without holding the DB mutex.
        let pre_plan = {
            let db = self.db.lock().unwrap();
            Self::plan_ritual_removal(&db, name, p.version)?
        };
        self.authorize(
            &who,
            &Act::GrantStored {
                ritual: name,
                atoms: &pre_plan.removed_only,
            },
        )?;
        let out = self.db.tx(|tx| {
            let RitualRemovalPlan {
                saved,
                targets,
                kept,
                removed_grants,
                remaining_grants,
                removed_only,
            } = Self::plan_ritual_removal(tx, name, p.version)?;
            let versions: BTreeSet<u32> = targets.iter().map(|(v, _)| *v).collect();
            let label = match p.version {
                Some(v) => format!("`{name}` v{v}"),
                None => format!("`{name}`"),
            };

            // A run in flight holds its version.
            let in_flight: Vec<String> = {
                let mut q = tx.prepare(
                    "SELECT id, version FROM summons WHERE ritual=?1 AND status != 'ended' ORDER BY started, id",
                )?;
                let rows = q.query_map([name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?;
                rows.collect::<Result<Vec<_>, _>>()?
                    .into_iter()
                    .filter(|(_, v)| versions.contains(v))
                    .map(|(id, _)| id)
                    .collect()
            };
            if !in_flight.is_empty() {
                return Err(RpcErr::conflict(format!(
                    "{label} has runs in flight: {}; wait for them or stop them (`summonr stop ID`), then try again",
                    in_flight.join(", ")
                ))
                .with(json!({"runs": in_flight})));
            }

            // A saved ritual that calls a removed version as a child would break.
            let mut callers = Vec::new();
            {
                let mut q = tx.prepare("SELECT name, version, def FROM rituals ORDER BY name, version")?;
                let mut rows = q.query([])?;
                while let Some(row) = rows.next()? {
                    let (caller, version): (String, u32) = (row.get(0)?, row.get(1)?);
                    if caller == name && versions.contains(&version) {
                        continue;
                    }
                    let raw: String = row.get(2)?;
                    let def = ritual::decode_stored(&raw).map_err(|e| {
                        RpcErr::storage(format!("invalid stored ritual `{caller}` v{version}: {e}"))
                    })?;
                    let refs = def.direct_child_refs();
                    // A saved definition pins its children; an unpinned (legacy)
                    // reference resolves to the latest version.
                    let latest = saved.last().map(|(v, _)| *v);
                    if refs.iter().any(|(child, pinned)| {
                        child == name && pinned.or(latest).is_some_and(|v| versions.contains(&v))
                    }) {
                        callers.push((caller, version));
                    }
                }
            }
            if !callers.is_empty() {
                let named: Vec<String> = callers.iter().map(|(r, v)| format!("{r} v{v}")).collect();
                let mut first: Vec<&str> = callers.iter().map(|(r, _)| r.as_str()).collect();
                first.dedup();
                return Err(RpcErr::conflict(format!(
                    "{label} is called by saved rituals: {}; efface those first (`summonr efface {}`), then try again",
                    named.join(", "),
                    first.join("`, `summonr efface ")
                ))
                .with(json!({"callers": callers.iter().map(|(r, v)| json!({"ritual": r, "version": v})).collect::<Vec<_>>()})));
            }

            // A pact in force on this core as callee pins the ritual by hash.
            let hashes: BTreeSet<&str> = targets.iter().map(|(_, h)| h.as_str()).collect();
            let pacts: Vec<String> = {
                let mut q = tx.prepare(
                    "SELECT name, json_extract(terms, '$.ritual.hash') FROM pacts
                     WHERE side='callee' AND state IN ('offered', 'agreed')
                       AND json_extract(terms, '$.ritual.name')=?1 ORDER BY name",
                )?;
                let rows =
                    q.query_map([name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
                rows.collect::<Result<Vec<_>, _>>()?
                    .into_iter()
                    .filter(|(_, h)| h.as_deref().is_some_and(|h| hashes.contains(h)))
                    .map(|(pact, _)| pact)
                    .collect()
            };
            if !pacts.is_empty() {
                return Err(RpcErr::conflict(format!(
                    "{label} is pinned by pacts in force: {}; end them first (`summonr pact end NAME`), then try again",
                    pacts.join(", ")
                ))
                .with(json!({"pacts": pacts})));
            }

            // Grants bound to content no remaining version has (computed by plan_ritual_removal).
            if grants::removal_lowers_floor(&self.cfg, &removed_only, &remaining_grants) {
                if who != principal::PrincipalId::Owner {
                    return Err(RpcErr::new(
                        "not_authorized",
                        4,
                        "removing a version whose approval floor still protects another grant requires the owner on the local unsigned socket",
                    ));
                }
                if presence_skipped {
                    return Err(RpcErr::new("not_authorized", 4, crate::presence::PRESENCE_HINT)
                        .with(json!({"presence_required": true, "method": "ritual_remove"})));
                }
            }
            if removed_only != pre_plan.removed_only {
                return Err(RpcErr::conflict(
                    "the ritual's grants changed while removing; retry",
                ));
            }
            for (grant, hash) in &removed_grants {
                tx.execute(
                    "DELETE FROM grants WHERE ritual=?1 AND grant_json=?2 AND ritual_hash IS ?3",
                    params![name, serde_json::to_string(grant).unwrap_or_default(), hash],
                )?;
            }
            let grants_removed: Vec<Value> = removed_grants
                .iter()
                .map(|(grant, hash)| json!({"grant": grant, "hash": hash}))
                .collect();

            // With the last version, non-chartered familiars may no longer call it by name.
            let mut familiars = Vec::new();
            if kept.is_empty() {
                let rows: Vec<(String, String)> = {
                    let mut q = tx.prepare(
                        "SELECT id, scope_json FROM principals
                         WHERE kind='familiar' AND charter_name IS NULL
                           AND EXISTS (
                             SELECT 1 FROM json_each(json_extract(scope_json, '$.rituals')) WHERE value=?1
                           )
                         ORDER BY id",
                    )?;
                    let rows = q.query_map([name], |r| Ok((r.get(0)?, r.get(1)?)))?;
                    rows.collect::<Result<_, _>>()?
                };
                for (pid, scope_raw) in rows {
                    let mut scope: crate::scope::Scope =
                        serde_json::from_str(&scope_raw).unwrap_or_default();
                    scope.rituals.retain(|entry| entry != name);
                    tx.execute(
                        "UPDATE principals SET scope_json=?2 WHERE id=?1",
                        params![pid, serde_json::to_string(&scope).unwrap_or_default()],
                    )?;
                    if let Some(fam_name) = pid.strip_prefix("familiar:") {
                        familiars.push(fam_name.to_string());
                    }
                }
            }

            let now = now_ms();
            for (version, hash) in &targets {
                tx.execute(
                    "INSERT INTO ritual_removals (name, version, hash, removed) VALUES (?1, ?2, ?3, ?4)",
                    params![name, version, hash, now],
                )?;
                tx.execute(
                    "DELETE FROM rituals WHERE name=?1 AND version=?2",
                    params![name, version],
                )?;
            }
            let mut warnings: Vec<String> = pinned_work_after_removal(tx, name, &versions)?;
            // Removing the latest version makes an older one current, and
            // the grants made for that one's content apply again.
            // Not when the removed version had the same content: its
            // grants were in force all along.
            let newest_removed = targets.iter().max_by_key(|(v, _)| *v);
            let reactivated = match kept.last() {
                Some((latest, hash))
                    if newest_removed.is_some_and(|(removed, was)| removed > latest && was != hash) =>
                {
                    Store::grant_bindings(tx, name)?
                        .iter()
                        .filter(|(_, bound)| bound.as_deref() == Some(hash.as_str()))
                        .count()
                }
                _ => 0,
            };
            if reactivated > 0 {
                let (noun, verb) = if reactivated == 1 { ("grant", "applies") } else { ("grants", "apply") };
                warnings.insert(0, format!(
                    "version {} is current again: {reactivated} {noun} made for it {verb} again. Review with `summonr allow list {name}`.",
                    kept.last().map(|(v, _)| *v).unwrap_or_default(),
                ));
            }
            let removed: Vec<Value> = targets.iter().map(|(v, h)| json!({"version": v, "hash": h})).collect();
            let remaining: Vec<u32> = kept.iter().map(|(v, _)| *v).collect();
            self.audit_mutation(
                tx,
                "ritual.remove",
                name,
                json!({"removed": removed, "remaining": remaining, "grants_removed": grants_removed, "familiars": familiars}),
            )?;
            Ok(json!({
                "ritual": name, "removed": removed, "remaining": remaining,
                "latest": remaining.last(), "grants_removed": grants_removed,
                "reactivated_grants": reactivated,
                "familiars": familiars, "warnings": warnings,
            }))
        })?;
        self.refresh_saved_ritual_warning_in(&self.db.lock().unwrap());
        Ok(out)
    }
}

/// Queued jobs and rite stages that still name an effaced version: they
/// stay as records, but their remaining work will fail to resolve.
fn pinned_work_after_removal(
    db: &Connection,
    name: &str,
    versions: &BTreeSet<u32>,
) -> Result<Vec<String>, RpcErr> {
    let mut warnings = Vec::new();
    let mut q = db
        .prepare("SELECT name, json_extract(spec, '$.version') FROM jobs WHERE json_extract(spec, '$.target')=?1 ORDER BY name")
        .map_err(storage_error)?;
    let jobs = q
        .query_map([name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<u32>>(1)?)))
        .map_err(storage_error)?;
    for job in jobs {
        let (job, version) = job.map_err(storage_error)?;
        if version.is_none_or(|v| versions.contains(&v)) {
            warnings.push(format!("job `{job}` names `{name}`; its remaining items will not run"));
        }
    }
    let mut q = db
        .prepare(
            "SELECT rites.name, s.stage, s.version FROM rite_stages s JOIN rites ON rites.id=s.rite
             WHERE s.ritual=?1 AND s.status IN ('pending', 'reopened') ORDER BY rites.name, s.stage",
        )
        .map_err(storage_error)?;
    let stages = q
        .query_map([name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, u32>(2)?)))
        .map_err(storage_error)?;
    for stage in stages {
        let (rite, stage, version) = stage.map_err(storage_error)?;
        if versions.contains(&version) {
            warnings.push(format!("rite `{rite}` stage `{stage}` pins `{name}` v{version}; it will not run"));
        }
    }
    Ok(warnings)
}
