//! Inscribing rituals into the grimoire and listing/reading versions.

use super::*;

impl Core {
    pub(super) fn inscribe(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::Inscribe = decode(p)?;
        let path = PathBuf::from(&p.cwd).join(&p.path);
        if path.is_dir() {
            return self.inscribe_dir(&path, &p);
        }
        self.inscribe_one(&path, &p)
    }

    pub(super) fn inscribe_one(&self, path: &Path, p: &requests::Inscribe) -> Result<Value, RpcErr> {
        let path = path.to_path_buf();
        let mut def = self.load_file(&path)?;
        if let Some(name) = &p.name {
            def.ritual = name.clone();
        }
        let (effects, mut warnings) =
            ritual::validate_with_warnings_cfg(&def, &self.resolver(), &self.cfg, self.cfg.max_depth())
                .map_err(|errs| {
                    RpcErr::invalid(format!(
                        "{} is not valid:\n  {}",
                        path.display(),
                        errs.join("\n  ")
                    ))
                })?;
        let mut saved = self.save_ritual_version(&def, p.replace, &effects, Some(&path))?;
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
    pub(super) fn inscribe_dir(&self, dir: &Path, p: &requests::Inscribe) -> Result<Value, RpcErr> {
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
            let mut children = BTreeSet::new();
            fn named(steps: &[ritual::Step], out: &mut BTreeSet<String>) {
                for s in steps {
                    if let Some(r) = &s.ritual {
                        out.insert(r.clone());
                    }
                    for inner in [&s.steps, &s.then, &s.otherwise, &s.fallback].into_iter().flatten() {
                        named(inner, out);
                    }
                }
            }
            named(&def.steps, &mut children);
            named(&def.finally, &mut children);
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
            match self.inscribe_one(&found[name].0, p) {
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

    pub(crate) fn save_ritual_version(
        &self,
        def: &Ritual,
        replace: bool,
        effects: &[Effect],
        source_path: Option<&Path>,
    ) -> Result<Value, RpcErr> {
        let hash = ritual::content_hash(def);
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(storage_error)?;
        Self::org_authorize_grants(&tx, &audit::current_actor(), "inscribe", &def.ritual, [])?;
        let latest = Store::ritual_in(&tx, &def.ritual, None)?;
        let version = match &latest {
            Some((v, h, _)) if *h == hash => {
                return Ok(json!({
                    "ritual": def.ritual, "version": v, "hash": hash,
                    "unchanged": true, "effects": effects, "warnings": [],
                }));
            }
            Some((v, _, _)) if replace => v + 1,
            Some((v, _, _)) => {
                return Err(RpcErr::conflict(format!(
                    "ritual `{}` already exists at version {v} with different contents; add `replacement` (`--replace`) to save version {}",
                    def.ritual,
                    v + 1
                )))
            }
            None => 1,
        };
        let pinned_work = Store::older_pinned_work(&tx, &def.ritual, version)?;
        let suspended = Self::pending_bindings(&tx, &def.ritual, &hash)?.len();
        let mut warnings: Vec<_> = pinned_work_warnings(&pinned_work).collect();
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
        ).map_err(storage_error)?;
        self.audit_mutation(
            &tx, "ritual.inscribe", &def.ritual,
            json!({"version": version, "hash": hash}),
        )?;
        tx.commit().map_err(storage_error)?;
        Ok(json!({
            "ritual": def.ritual, "version": version, "hash": hash,
            "unchanged": false, "effects": effects, "warnings": warnings,
            "suspended_grants": suspended, "pinned_work": pinned_work,
        }))
    }

    pub(super) fn rituals(&self) -> Result<Value, RpcErr> {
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
        let p: requests::RitualRead = decode(p)?;
        let name = p.name.as_str();
        let version = p.version;
        let (v, hash, def) = self
            .load_ritual(name, version)?
            .ok_or_else(|| RpcErr::not_found(format!("no ritual `{name}` at that version")))?;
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

}
