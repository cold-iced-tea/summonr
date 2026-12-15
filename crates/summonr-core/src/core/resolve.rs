//! Ritual resolution, compilation, authority checks, and run assembly.

use super::*;

impl Core {
    // ---------------------------------------------------------- resolution

    pub(super) fn resolver(&self) -> impl Fn(&str, Option<u32>) -> Option<ritual::Resolved> + '_ {
        move |n, v| match self.load_ritual(n, v) {
            Ok(value) => value,
            Err(e) => {
                *self.storage_error.lock().unwrap() = Some(e.message);
                None
            }
        }
    }

    fn unpinned_open_target_child(&self, def: &Ritual) -> Result<Option<String>, RpcErr> {
        fn walk(
            db: &Connection,
            def: &Ritual,
            depth: u32,
            max_depth: u32,
            visiting: &mut HashSet<(String, Option<u32>)>,
        ) -> Result<Option<String>, RpcErr> {
            for (child_name, version) in def.direct_child_refs() {
                let key = (child_name.clone(), version);
                if depth < max_depth && !visiting.contains(&key) {
                    if let Some((_, _, child_def)) = Store::ritual_in(db, &child_name, version)? {
                        if version.is_none()
                            && !grants::open_target_steps(
                                db,
                                &child_def,
                                max_depth.saturating_sub(depth + 1),
                            )?
                            .is_empty()
                        {
                            return Ok(Some(child_name));
                        }
                        visiting.insert(key.clone());
                        let hit = walk(db, &child_def, depth + 1, max_depth, visiting)?;
                        visiting.remove(&key);
                        if hit.is_some() {
                            return Ok(hit);
                        }
                    }
                }
            }
            Ok(None)
        }
        let db = self.db.lock().unwrap();
        let max_depth = self.cfg.max_depth();
        let mut visiting = HashSet::new();
        walk(&db, def, 0, max_depth, &mut visiting)
    }

    pub(super) fn load_file(&self, path: &Path) -> Result<Ritual, RpcErr> {
        let who = principal::require_principal()?;
        let text = self.read_host_file(&who, path)?;
        let mut def = ritual::parse_definition(path, &text)
            .map_err(|e| RpcErr::invalid(format!("{}: {e}", path.display())))?;
        ritual::prepare(
            &mut def,
            path.parent().unwrap_or(Path::new(".")),
            &self.resolver(),
        )
        .map_err(RpcErr::invalid)?;
        Ok(def)
    }

    pub(super) fn compile(&self, p: Value) -> Result<Value, RpcErr> {
        self.compile_as(p, None)
    }

    /// Compile an inline definition. `ritual:` child steps resolve only against
    /// rituals the active principal is authorized to run (`Act::Run`), hiding
    /// out-of-scope children as missing (and in the familiar's words when
    /// `familiar` is `Some`).
    pub(crate) fn compile_as(&self, p: Value, familiar: Option<&str>) -> Result<Value, RpcErr> {
        let p: requests::Compile = decode(p)?;
        let all = self.resolver();
        let principal_who = principal::require_principal()?;
        let missing = std::cell::RefCell::new(None::<String>);
        let resolver = |n: &str, v: Option<u32>| {
            let found = if self
                .authorize(&principal_who, &principal::Act::Run { ritual: n })
                .is_err()
            {
                None
            } else {
                all(n, v)
            };
            if found.is_none() {
                missing.borrow_mut().get_or_insert_with(|| n.to_string());
            }
            found
        };
        let def: Ritual = match p.definition {
            Value::String(s) => ritual::parse_file(&s).map_err(RpcErr::invalid)?,
            other => {
                let text = serde_json::to_string(&other)
                    .map_err(|e| RpcErr::invalid(ritual::definition_error(&e)))?;
                ritual::parse_file(&text).map_err(RpcErr::invalid)?
            }
        };
        let InlineContract { def, effects, return_types, mut warnings } =
            self.prepare_inline(def, &resolver).map_err(|e| match (familiar, missing.borrow().as_deref()) {
                (Some(caller), Some(name)) => super::familiars::not_for_familiar(caller, "ritual", name),
                _ => e,
            })?;
        warnings.extend(ritual::lint(&def));
        let schema_orders = ritual::collect_schema_orders(&def);
        let mut out = json!({
            "valid": true,
            "language_version": def.language_version,
            "hash": ritual::content_hash(&def),
            "effects": effects,
            "warnings": warnings,
            "return_types": return_types,
            "output_schema": def.output_schema,
            "definition": def,
        });
        if !schema_orders.is_empty() {
            out["schema_orders"] = json!(schema_orders);
        }
        Ok(out)
    }

    pub(super) fn prepare_inline(
        &self,
        mut def: Ritual,
        resolver: ritual::Resolver<'_>,
    ) -> Result<InlineContract, RpcErr> {
        if !def.bindings.is_empty() {
            return Err(RpcErr::invalid(
                "inline compile_ritual cannot read host binding files; use `summonr compile FILE` locally",
            ));
        }
        ritual::prepare(&mut def, Path::new("."), resolver).map_err(RpcErr::invalid)?;
        let ritual::ValidationReport {
            effects,
            return_types,
            warnings,
        } = ritual::validate_ritual(&def, resolver, Some(&self.cfg), self.cfg.max_depth())
            .map_err(|errors| {
                RpcErr::invalid(ritual::contract_message(&errors)).with(json!({
                    "diagnostics": errors.into_iter().map(|message| json!({
                        "code": "invalid_definition",
                        "message": message,
                    })).collect::<Vec<_>>()
                }))
            })?;
        Ok(InlineContract { def, effects, return_types, warnings })
    }

    /// Where a caller's named cassettes live. The owner's are in
    /// `cassettes/`; every agent, familiar and pact has its own directory,
    /// so none can replay or overwrite another's recordings.
    pub(super) fn cassette_dir(&self, caller: &str) -> PathBuf {
        let dir = self.paths.state.join("cassettes");
        if caller.is_empty() {
            return dir;
        }
        let safe: String = caller
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        dir.join("callers").join(format!("{safe}-{}", &crate::util::sha256_hex(caller.as_bytes())[..8]))
    }

    /// Everything that can be decided before any work starts: the definition,
    /// typed inputs, effective model, authority, effects, and drift state.
    pub fn resolve(&self, spec: &Spec) -> Result<Resolved, RpcErr> {
        let principal = principal::require_principal()?;
        Self::check_path_target(&spec.target, &spec.caller)?;
        if is_path(&spec.target) {
            self.authorize(&principal, &principal::Act::Run { ritual: &spec.target })?;
        }
        let (def, version, hash) = if is_path(&spec.target) {
            let def = self.load_file(&PathBuf::from(&spec.cwd).join(&spec.target))?;
            let hash = ritual::content_hash(&def);
            (def, 0, hash)
        } else {
            let (v, h, d) = self
                .load_ritual(&spec.target, spec.version)?
                .ok_or_else(|| {
                    self.missing_ritual_or_version(&spec.target, spec.version, spec.caller.is_empty())
                })?;
            (d, v, h)
        };
        self.authorize_run_tree(&principal, &def)?;
        self.resolve_definition(spec, def, version, hash, true)
    }

    pub(super) fn resolve_definition(
        &self,
        spec: &Spec,
        def: Ritual,
        version: u32,
        hash: String,
        standing_grants: bool,
    ) -> Result<Resolved, RpcErr> {
        let principal = principal::require_principal()?;
        if !standing_grants {
            for child in self.call_tree(&def)? {
                self.authorize(&principal, &principal::Act::Run { ritual: &child })?;
            }
        }
        if spec.expected_hash.as_ref().is_some_and(|h| h != &hash) {
            return Err(RpcErr::conflict(
                "ritual contract changed; describe it again before running",
            ));
        }
        if let Some(c) = &spec.limits.cost {
            crate::util::parse_cost_microusd(c).map_err(RpcErr::invalid)?;
        }
        if let Some(t) = &spec.limits.time {
            crate::util::parse_duration(t).map_err(RpcErr::invalid)?;
        }
        if let Some(ct) = &spec.limits.cleanup_time {
            crate::util::parse_duration(ct).map_err(RpcErr::invalid)?;
        }
        let effects =
            ritual::validate_ritual(&def, &self.resolver(), Some(&self.cfg), self.cfg.max_depth())
                .map_err(|errs| {
                    let migration_note = if errs
                        .iter()
                        .any(|e| e.contains("the write target depends on model output"))
                    {
                        "\nnote: this saved ritual fails the write-target check; edit the definition as shown above and inscribe a new version (`summonr inscribe FILE --replace`), then confirm or issue fresh grants."
                    } else {
                        ""
                    };
                    RpcErr::invalid(format!(
                        "ritual `{}` is not valid:\n  {}{migration_note}",
                        def.ritual,
                        errs.join("\n  ")
                    ))
                })?
                .effects;
        // Refuse legacy unpinned child references (`version: None`) that reach an
        // `open_target` step, since a later child version could add an unwarded
        // write without changing the parent's content hash or re-confirming grants.
        if let Some(unpinned) = self.unpinned_open_target_child(&def)? {
            return Err(RpcErr::conflict(format!(
                "ritual `{}` reaches an unwarded write target (`open_target: true`) through unpinned child `{unpinned}`. Re-inscribe `{}` (`summonr inscribe FILE --replace`) to pin the child version and confirm with `summonr allow {} --confirm`.",
                def.ritual, def.ritual, def.ritual
            )));
        }
        let mut def = def;
        fn lower(a: Option<u64>, b: Option<u64>) -> Option<u64> {
            match (a, b) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        }
        def.mana.requests = lower(def.mana.requests, spec.limits.requests);
        def.mana.tokens = lower(def.mana.tokens, spec.limits.tokens);
        def.mana.tool_calls = lower(def.mana.tool_calls, spec.limits.tool_calls);
        def.mana.items = lower(def.mana.items, spec.limits.items);
        if let Some(c) = &spec.limits.cost {
            let incoming = crate::util::parse_cost_microusd(c).map_err(RpcErr::invalid)?;
            let existing = def
                .mana
                .cost
                .as_deref()
                .map(crate::util::parse_cost_microusd)
                .transpose()
                .map_err(RpcErr::invalid)?;
            def.mana.cost = Some(crate::util::fmt_cost_microusd(
                lower(existing, Some(incoming)).unwrap(),
            ));
        }
        if let Some(t) = &spec.limits.time {
            let incoming = crate::util::parse_duration(t).map_err(RpcErr::invalid)?;
            let existing = def
                .mana
                .time
                .as_deref()
                .map(crate::util::parse_duration)
                .transpose()
                .map_err(RpcErr::invalid)?;
            def.mana.time = Some(format!("{}ms", lower(existing, Some(incoming)).unwrap()));
        }
        if let Some(ct) = &spec.limits.cleanup_time {
            let incoming = crate::util::parse_duration(ct).map_err(RpcErr::invalid)?;
            let existing = def
                .mana
                .cleanup_time
                .as_deref()
                .map(crate::util::parse_duration)
                .transpose()
                .map_err(RpcErr::invalid)?;
            def.mana.cleanup_time = Some(format!("{}ms", lower(existing, Some(incoming)).unwrap()));
        }
        let inputs = ritual::resolve_inputs(&def, &spec.args).map_err(RpcErr::invalid)?;
        if signed::is_agent(&spec.caller) {
            let changed = ritual::user_only_changes(&def, &spec.args);
            if !changed.is_empty() {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    format!(
                        "only the user can change {} on `{}`; a calling agent runs with the default. Leave it out, and tell the user if they want it changed.",
                        changed.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(", "),
                        def.ritual
                    ),
                ));
            }
        }
        if let Some(m) = &spec.model {
            backend::split_model(m).map_err(RpcErr::invalid)?;
            if version > 0
                && signed::is_agent(&spec.caller)
                && def.model.as_deref().is_some_and(|pinned| pinned != m)
            {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    format!(
                        "only the owner may override the pinned model on saved ritual `{}` (requested `{m}`); run with the pinned model or ask the owner to update the ritual.",
                        def.ritual
                    ),
                ));
            }
        }
        let model = spec.model.clone().or_else(|| def.model.clone());
        let settings = spec
            .settings
            .iter()
            .map(|(k, v)| (k.clone(), setting_value(v)))
            .collect();
        backend::validate_settings(&settings).map_err(RpcErr::invalid)?;
        if !spec.scripted {
            crate::plan::validate_model_settings(
                &def,
                &self.resolver(),
                spec.model.as_deref(),
                &settings,
            )
            .map_err(RpcErr::invalid)?;
        }
        let grants = if standing_grants {
            self.grants_for(&def.ritual, &hash)?
        } else {
            Vec::new()
        };
        let rendered_requires = Self::render_requires(&def.requires, &inputs, self.cfg.data_bytes())?;
        let missing: Vec<Grant> = rendered_requires
            .iter()
            .flat_map(Requirement::atoms)
            .filter(|need| !grants.iter().any(|g| g.covers(need)))
            .collect();

        let mut warnings = ritual::lint(&def);
        let mut refuse = None;
        let replaying = spec.replay.is_some();
        if replaying {
            warnings.push("drift not checked during replay".to_string());
        } else if spec.scripted {
            // A drill's answers are scripted: no backend is consulted.
        } else if let Some(base) = self.baseline(&def.ritual, version)? {
            let sites = ritual::model_sites(&def, &self.resolver(), spec.model.as_deref());
            let now = self.full_fingerprint(&sites);
            if base["fingerprint"].get("sites").is_none() {
                let msg = format!(
                    "the baseline for `{}` version {version} predates fingerprints that cover every model site; re-record it with `summonr assay {} baseline`",
                    def.ritual, def.ritual
                );
                match def.drift.on_mismatch.as_deref().unwrap_or("warn") {
                    "refuse" => refuse = Some(msg),
                    "note" => {}
                    _ => warnings.push(msg),
                }
            } else if now != base["fingerprint"] {
                let msg = format!(
                    "the backend no longer matches the baseline recorded for `{}` version {version}; run `summonr assay {}` to check for drift",
                    def.ritual, def.ritual
                );
                match def.drift.on_mismatch.as_deref().unwrap_or("warn") {
                    "refuse" => refuse = Some(msg),
                    "note" => {}
                    _ => warnings.push(msg),
                }
            }
        }
        if version > 0 {
            if let (Some(m), Some(pinned)) = (&spec.model, def.model.as_deref()) {
                if pinned != m {
                    warnings.push(format!(
                        "model overridden via --model to `{m}` (ritual `{}` version {version} pins `{pinned}`)",
                        def.ritual
                    ));
                }
            }
        }
        let writable_roots = self.collect_run_writable_roots(&def, &grants)?;
        let grants = ritual::narrow_grants(&grants, &rendered_requires);
        let paused_grants = if !missing.is_empty() && version > 0 {
            let db = self.db.lock().unwrap();
            Self::pending_bindings(&db, &def.ritual, &hash)?
                .into_iter()
                .map(|(g, _)| g)
                .collect()
        } else {
            Vec::new()
        };
        Ok(Resolved {
            caller: spec.caller.clone(),
            principal,
            on_behalf: None,
            def,
            version,
            hash,
            inputs,
            model,
            settings,
            grants,
            writable_roots,
            missing,
            paused_grants,
            effects,
            warnings,
            refuse,
        })
    }

    /// R8H1: Compute one writable set per root run from the unnarrowed grants
    /// of the root ritual and every ritual it can transitively call: file
    /// `root`/`under`, configured `cmd` cwds, and static absolute bound-token
    /// directories. Passed unchanged to every child `Run`.
    pub(crate) fn collect_run_writable_roots(
        &self,
        def: &Ritual,
        root_grants: &[Grant],
    ) -> Result<Vec<PathBuf>, RpcErr> {
        let mut all_grants: Vec<Grant> = root_grants.to_vec();
        for child_name in self.call_tree(def)? {
            let child_hash = {
                let db = self.db.lock().unwrap();
                Store::ritual_in(&db, &child_name, None)?.map(|(_, h, _)| h)
            };
            if let Some(h) = child_hash {
                if let Ok(cg) = self.grants_for(&child_name, &h) {
                    all_grants.extend(cg);
                }
            }
        }
        let mut out: Vec<PathBuf> = Vec::new();
        let mut push_path = |p: &Path| {
            let pb = p.to_path_buf();
            if !out.contains(&pb) {
                out.push(pb);
            }
        };
        let mut include_all_cmds = false;
        let mut cmd_names: BTreeSet<String> = BTreeSet::new();
        for g in &all_grants {
            if g.reagent == "file" {
                for key in ["root", "under"] {
                    if let Some(p) = g.on.get(key) {
                        push_path(Path::new(p));
                    }
                }
            } else if g.reagent == "cmd" {
                if let Some(name) = g.on.get("command") {
                    cmd_names.insert(name.clone());
                } else {
                    include_all_cmds = true;
                }
            }
        }
        for (name, c) in &self.cfg.commands {
            if include_all_cmds || cmd_names.contains(name) {
                push_path(Path::new(&c.cwd));
                if c.effect == "write" {
                    for arg in &c.args {
                        if !arg.contains("${") && arg.starts_with('/') {
                            let ap = Path::new(arg);
                            push_path(ap);
                            if let Some(parent) = ap.parent() {
                                if parent != Path::new("/") {
                                    push_path(parent);
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    pub(super) fn check_path_target(target: &str, caller: &str) -> Result<(), RpcErr> {
        if is_path(target)
            && (!caller.is_empty()
                || principal::current_principal() != Some(principal::PrincipalId::Owner))
        {
            return Err(RpcErr::new(
                "missing_permissions", 4,
                "ritual file targets require the owner's local unsigned socket. Use a saved ritual name.",
            ));
        }
        Ok(())
    }

    /// The backend fingerprint of every model site, keyed by model id.
    pub(super) fn full_fingerprint(&self, sites: &BTreeSet<String>) -> Value {
        json!({ "sites": backend::fingerprints_for_cfg(&self.cfg, sites) })
    }

    pub(crate) fn render_requires(
        requires: &[Requirement],
        inputs: &Value,
        data_bytes: usize,
    ) -> Result<Vec<Requirement>, RpcErr> {
        let input_scope = crate::exec::Scope {
            data_bytes,
            inputs: inputs.clone(),
            frames: vec![],
            input_tainted: HashSet::new(),
            caller_abstained: false,
            input_abstain: HashSet::new(),
            input_partial_failure: HashSet::new(),
            input_secret: HashSet::new(),
                    withheld_read: Default::default(),
        };
        let mut out = Vec::with_capacity(requires.len());
        // Every rendered requirement is kept, so they share one budget.
        let mut budget = ritual::RenderBudget::new();
        for req in requires {
            let mut r = req.clone();
            let mut on_out = BTreeMap::new();
            for (k, v) in &req.on {
                let rv = ritual::render_value_sharing(&Value::String(v.clone()), &input_scope, &mut budget)
                    .map_err(RpcErr::invalid)?;
                let s = match rv {
                    Value::String(s) => s,
                    other => other.to_string(),
                };
                on_out.insert(k.clone(), s);
            }
            r.on = on_out;
            let mut into_out = BTreeMap::new();
            for (k, v) in &req.into {
                into_out.insert(
                    k.clone(),
                    ritual::render_value_sharing(v, &input_scope, &mut budget).map_err(RpcErr::invalid)?,
                );
            }
            r.into = into_out;
            out.push(r);
        }
        Ok(out)
    }

    pub(super) fn check_authority(r: &Resolved) -> Result<(), RpcErr> {
        if let Some(msg) = &r.refuse {
            return Err(RpcErr::conflict(msg.clone()));
        }
        if r.missing.is_empty() {
            return Ok(());
        }
        let lines: Vec<String> = r.missing.iter().map(Grant::describe).collect();
        let any_paused = r
            .missing
            .iter()
            .any(|need| r.paused_grants.iter().any(|g| g.covers(need)));
        if any_paused {
            let mut commands = vec![format!("summonr allow {} --confirm", r.def.ritual)];
            let unpaused: Vec<Grant> = r
                .missing
                .iter()
                .filter(|g| !r.paused_grants.iter().any(|p| p.covers(g)))
                .cloned()
                .collect();
            commands.extend(super::grants::group_allow_commands(&r.def.ritual, &unpaused));
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!(
                    "ritual `{}` was updated and its grants are paused until confirmed:\n  {}",
                    r.def.ritual,
                    lines.join("\n  ")
                ),
            )
            .with(json!({"missing": r.missing, "paused": true, "grant_commands": commands})));
        }
        let commands = super::grants::group_allow_commands(&r.def.ritual, &r.missing);
        Err(RpcErr::new(
            "not_authorized",
            4,
            format!(
                "ritual `{}` requires authority it has not been granted:\n  {}",
                r.def.ritual,
                lines.join("\n  ")
            ),
        )
        .with(json!({"missing": r.missing, "grant_commands": commands})))
    }

    pub(super) fn make_run(
        self: &Arc<Self>,
        r: Resolved,
        model_override: Option<String>,
        series: Option<&str>,
        io: Option<Arc<dyn crate::io::Io>>,
    ) -> (String, Run, Arc<AtomicBool>) {
        let id = new_id("s");
        let cancel = Arc::new(AtomicBool::new(false));
        self.insert_summon(
            &id,
            None,
            &r.def.ritual,
            r.version,
            &r.hash,
            r.model.as_deref(),
            &r.inputs,
            &r.def.mana,
            series,
        );
        let cur_actor = audit::current_actor();
        let recorded_caller = if !r.caller.is_empty() {
            Some(r.caller.clone())
        } else if cur_actor.starts_with("operator:") {
            Some(Self::normalize_actor_id(&cur_actor))
        } else {
            None
        };
        let principal_str = r.principal.to_string();
        let on_behalf_str = r.on_behalf.as_ref().map(ToString::to_string);
        // Children are found through their root, which records who asked.
        self.persisted(self.db.lock().unwrap().execute(
            "UPDATE summons SET principal_id=?2, on_behalf=?3, familiar=?4 WHERE id=?1",
            params![id, principal_str, on_behalf_str, recorded_caller],
        ));
        self.active
            .lock()
            .unwrap()
            .insert(id.clone(), cancel.clone());
        // Spending pools only ever lower the run's ceilings.
        // Experiment sweeps draw from `exploration` pools; ordinary runs draw from `production` pools.
        let own_caps = pools::PoolCaps {
            cost_microusd: r.def.mana.cost_microusd().ok().flatten(),
            tokens: r.def.mana.tokens,
            requests: r.def.mana.requests,
            time_ms: r.def.mana.time_ms().ok().flatten(),
        };
        let pool_kind = if series.is_some_and(|s| s.starts_with("exp-")) {
            crate::util::PoolKind::Exploration
        } else {
            crate::util::PoolKind::Production
        };
        let draw_caller = recorded_caller.as_deref().unwrap_or(&r.caller);
        let (caps, pools) =
            self.draw_pools_caps(&id, &r.def.ritual, &r.hash, draw_caller, own_caps, pool_kind);
        let mut meter = Meter::new(&r.def.mana);
        if let Some(c) = caps.cost_microusd {
            meter.max_cost_microusd = Some(c);
        }
        if let Some(t) = caps.tokens {
            meter.max_tokens = Some(t);
        }
        if let Some(reqs) = caps.requests {
            meter.max_requests = Some(reqs);
        }
        if let Some(ms) = caps.time_ms {
            meter.deadline = Some(
                Instant::now()
                    .checked_add(Duration::from_millis(ms))
                    .unwrap_or_else(Instant::now),
            );
        }
        // Every run ends: with no `mana.time` (or pool time), the owner's
        // `limits.run_time` is its deadline. Pure work spends no other mana.
        if meter.deadline.is_none() {
            let ms = self.cfg.run_time_ms().unwrap_or(crate::util::DEFAULT_RUN_TIME_MS);
            meter.deadline = Some(
                Instant::now()
                    .checked_add(Duration::from_millis(ms))
                    .unwrap_or_else(Instant::now),
            );
            meter.deadline_is_default = true;
        }
        let mut start = json!({
            "hash": r.hash,
            "inputs": r.inputs,
            "model": r.model,
            "model_override": model_override,
            "settings_override": r.settings,
            "warnings": r.warnings,
        });
        if !pools.is_empty() {
            start["pools"] = Value::Array(pools);
        }
        self.emit(
            &id,
            "summon.start",
            &format!("{} version {} invoked", r.def.ritual, r.version),
            start,
        );
        for w in &r.warnings {
            self.emit(&id, "drift", w, json!({}));
        }
        let root_ritual = r.def.ritual.clone();
        let run = Run {
            pact_call: r.caller.starts_with("pact:"),
            job_claim: None,
            core: self.clone(),
            id: id.clone(),
            root_id: id.clone(),
            fence_prefix: String::new(),
            meters: vec![Arc::new(meter)],
            def: r.def,
            inputs: r.inputs,
            model_override,
            settings_override: r.settings,
            selected: Arc::new(Mutex::new(HashSet::new())),
            cancel: cancel.clone(),
            grants: Arc::new(r.grants),
            writable_roots: Arc::new(r.writable_roots),
            depth: 0,
            io: io.unwrap_or_else(|| Arc::new(crate::io::Live)),
            models_used: Arc::new(Mutex::new(BTreeSet::new())),
            root_ritual,
            principal: r.principal,
            on_behalf: r.on_behalf,
            done: 0,
            total: 0,
            finally_report: None,
            input_tainted: HashSet::new(),
            control_tainted: false,
            caller_abstained: false,
            model_work: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            step_work_mark: 0,
            steps_nesting: 0,
            output_model_tainted: false,
            output_secret_tainted: false,
            secret_control: false,
            pure_loops: Vec::new(),
            body_abstained: false,
            body_abstain_marked: false,
            input_abstain: HashSet::new(),
            input_partial_failure: HashSet::new(),
            input_secret: HashSet::new(),
            partial_failure_control: false,
            body_partial_failure: false,
            body_partial_failure_sticky: false,
            abstain_control: false,
            abstain_work: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            partial_failure_work: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            partial_failure_step_mark: 0,
            abstain_step_mark: 0,
            read_evidence: Default::default(),
            flow: Default::default(),
        };
        (id, run, cancel)
    }

    /// Clean up a run created by `make_run` if a setup step fails before its
    /// thread starts, so neither the `running` row nor the `active` slot leaks.
    pub(crate) fn fail_unstarted(&self, id: &str, err: &RpcErr) {
        let fin = Finished {
            outcome: Outcome::Failed,
            result: Value::Null,
            error: Some(err.message.clone()),
        };
        self.finish_summon(id, &fin, json!([]));
        self.active.lock().unwrap().remove(id);
    }

    /// Recover the original `model_override` and `settings_override` from a
    /// root summon's `summon.start` event so revive and recast do not clobber
    /// child models or drop caller settings.
    pub(super) fn load_start_overrides(&self, old_id: &str) -> (Option<String>, BTreeMap<String, String>) {
        let raw: Option<String> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT data FROM events WHERE summon=?1 AND kind='summon.start' ORDER BY seq ASC LIMIT 1",
                params![old_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let Some(raw) = raw else {
            return (None, BTreeMap::new());
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            return (None, BTreeMap::new());
        };
        let model_override = v
            .get("model_override")
            .and_then(Value::as_str)
            .map(String::from);
        let settings_override = v
            .get("settings_override")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .map(|(k, val)| {
                        let s = match val {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        (k.clone(), s)
                    })
                    .collect()
            })
            .unwrap_or_default();
        (model_override, settings_override)
    }

    /// Ids of the writes held and still pending anywhere in a run's tree.
    fn pending_held_writes(&self, id: &str) -> Vec<String> {
        let db = self.db.lock().unwrap();
        let Ok(mut query) = db.prepare(
            "WITH RECURSIVE tree(id) AS (SELECT id FROM summons WHERE id=?1 UNION ALL SELECT s.id FROM summons s JOIN tree t ON s.parent=t.id) \
             SELECT p.id FROM tree t CROSS JOIN petitions p ON p.summon=t.id \
             WHERE p.status='pending' AND p.effect NOT IN ('read','pure') ORDER BY p.created",
        ) else {
            return Vec::new();
        };
        query
            .query_map(params![id], |r| r.get::<_, String>(0))
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// Run to completion and record the end, releasing models unless another
    /// summon still needs them.
    pub(super) fn complete(self: &Arc<Self>, run: Run, hold_models: bool) -> Finished {
        self.complete_with_replay(run, hold_models, None, false)
    }

    pub(super) fn complete_with_replay(
        self: &Arc<Self>,
        mut run: Run,
        hold_models: bool,
        replay: Option<Arc<crate::io::Replay>>,
        replay_strict: bool,
    ) -> Finished {
        let mut fin = run.execute();
        if let Some(replay) = &replay {
            let unused = replay.unused_entries(Some(&self.cfg));
            if !unused.is_empty() {
                let msg = crate::io::format_unused_warning(&unused);
                self.emit(&run.id, "replay.unused", &msg, json!({"unused": unused}));
                if replay_strict && matches!(fin.outcome, Outcome::Returned | Outcome::Abstained) {
                    fin.outcome = Outcome::Drifted;
                    fin.error = Some(msg);
                }
            }
        }
        // A root run that ends with a write waiting for the owner says so:
        // `held`, after any failure or drift and before `abstained` and
        // `returned`. A pact callee keeps its outcome; its delivery already
        // lists what is held. Fixed here, before the epitaph is signed.
        if run.depth == 0 && !run.pact_call && matches!(fin.outcome, Outcome::Returned | Outcome::Abstained) {
            let pending = self.pending_held_writes(&run.id);
            if !pending.is_empty() {
                self.emit(
                    &run.id,
                    "outcome.held",
                    &format!("{} held write(s) wait for the owner; ended {} otherwise", pending.len(), fin.outcome),
                    json!({"under": fin.outcome, "petitions": pending}),
                );
                fin.outcome = Outcome::Held;
            }
        }
        let others = {
            let active = self.active.lock().unwrap();
            active.keys().filter(|k| k.as_str() != run.id.as_str()).count()
        };
        let models: Vec<String> = run.models_used.lock().unwrap().iter().cloned().collect();
        let mut cleanup: Vec<Value> = models
            .iter()
            .map(|m| {
                let result = if run.io.offline() {
                    "not applicable (replay)".to_string()
                } else if run.io.scripted() {
                    "not applicable (scripted)".to_string()
                } else if self.cfg.is_resident(m) {
                    "resident: left loaded".to_string()
                } else if hold_models {
                    "held for the rest of the series".to_string()
                } else if others > 0 {
                    format!("left loaded: {others} other summon(s) active")
                } else {
                    backend::unload(&self.cfg.backend_url_for(m), m)
                };
                json!({"model": m, "result": result})
            })
            .collect();
        for c in &cleanup {
            self.emit(
                &run.id,
                "release",
                &format!(
                    "{}: {}",
                    c["model"].as_str().unwrap_or(""),
                    c["result"].as_str().unwrap_or("")
                ),
                c.clone(),
            );
        }
        if let Some(report) = run.finally_report.take() {
            cleanup.push(json!({"finally": report}));
        }
        self.finish_summon_with_tools(
            &run.id,
            &fin,
            Value::Array(cleanup),
            Some(run.meters[0].tool_calls.load(Ordering::SeqCst)),
        );
        if run.depth == 0 {
            self.on_run_end(&run.id);
        }
        // Leave `active` only after the terminal record is durable so a clean
        // shutdown cannot exit mid-finalization and seal this run interrupted.
        self.active.lock().unwrap().remove(&run.id);
        fin
    }

}
