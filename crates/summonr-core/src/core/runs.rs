//! Run requests: invoke, revive, recast, rehearse, brief, wait, events and cancel.

use super::*;

impl Core {
    /// Shared setup for `revive` and `recast`: load and validate the prior root
    /// summon, resolve its original principal, re-resolve the ritual against its
    /// pinned hash, and authorize the run tree under the original principal.
    pub(super) fn prepare_replay_run(
        &self,
        old_id: &str,
        verb: &str,
        require_recoverable_outcome: bool,
        model_override: Option<String>,
    ) -> Result<(Resolved, Option<String>), RpcErr> {
        self.storage_health()?;
        #[allow(clippy::type_complexity)]
        let row: Option<(
            Option<String>,
            String,
            i64,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT parent, ritual, version, hash, inputs, status, outcome, essence, familiar, principal_id, on_behalf FROM summons WHERE id=?1",
                params![old_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                    ))
                },
            )
            .optional()?;
        let (parent, ritual, version, hash, inputs_raw, status, outcome, mana_raw, familiar, old_principal_id, old_on_behalf) =
            row.ok_or_else(|| RpcErr::not_found(format!("no summon `{old_id}`")))?;
        if parent.is_some() {
            return Err(RpcErr::invalid(format!("only a root summon can be {verb}")));
        }
        if status != "ended" {
            return Err(RpcErr::conflict(format!(
                "summon `{old_id}` is still running"
            )));
        }
        if require_recoverable_outcome
            && !matches!(
                outcome.as_deref(),
                Some("exhausted" | "cancelled" | "interrupted")
            )
        {
            return Err(RpcErr::conflict(format!(
                "summon `{old_id}` ended as {}; only exhausted, cancelled, or interrupted runs can be revived",
                outcome.as_deref().unwrap_or("ended")
            )));
        }
        let args: Map<String, Value> = serde_json::from_str(&inputs_raw)
            .map_err(|e| RpcErr::storage(format!("corrupt inputs for `{old_id}`: {e}")))?;
        let stored_limits: Mana = mana_raw
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let (orig_model_override, orig_settings) = self.load_start_overrides(old_id);
        let chosen_model = model_override.or(orig_model_override);
        let original = Self::resolve_original_principal(
            old_id,
            old_on_behalf.as_deref(),
            old_principal_id.as_deref(),
            familiar.as_deref(),
        )?;
        let spec = Spec {
            target: ritual,
            version: Some(version as u32),
            model: chosen_model.clone(),
            settings: orig_settings,
            limits: stored_limits,
            args,
            expected_hash: Some(hash),
            caller: familiar.unwrap_or_default(),
            ..Default::default()
        };
        let mut r = self.resolve(&spec)?;
        self.authorize_run_tree(&original, &r.def)?;
        r.on_behalf = Some(original);
        Ok((r, chosen_model))
    }

    pub(super) fn revive(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let req: requests::Summon = decode(p)?;
        let old_id = self.resolve_summon_id_visible(&req.summon, &who)?;
        let _admission = self.admission.lock().unwrap();
        let (r, orig_model_override) = self.prepare_replay_run(&old_id, "revived", true, None)?;
        Self::check_authority(&r)?;
        self.admit()?;
        let (id, run, _cancel) = self.make_run(r, orig_model_override, None, None);
        if let Err(e) = self
            .copy_checkpoints(&old_id, &id)
            .and_then(|_| self.copy_fences(&old_id, &id, None))
            .and_then(|_| self.storage_health())
        {
            self.fail_unstarted(&id, &e);
            return Err(e);
        }
        self.emit(
            &id,
            "revive",
            &format!("revived from {old_id}"),
            json!({"revived_from": old_id}),
        );
        self.spawn_run(run, None, false);
        Ok(json!({"summon": id, "revived_from": old_id}))
    }

    pub(super) fn recast(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let req: requests::Recast = decode(p)?;
        let old_id = self.resolve_summon_id_visible(&req.summon, &who)?;
        let _admission = self.admission.lock().unwrap();
        let (r, chosen_model) = self.prepare_replay_run(&old_id, "recast", false, req.model)?;
        let step_idx = r
            .def
            .steps
            .iter()
            .position(|s| s.id.as_deref() == Some(req.from_step.as_str()))
            .ok_or_else(|| {
                RpcErr::invalid(format!(
                    "ritual `{}` has no top-level step `{}`",
                    r.def.ritual, req.from_step
                ))
            })?;
        let keep: std::collections::HashSet<String> = r.def.steps[..step_idx]
            .iter()
            .filter_map(|s| s.id.clone())
            .collect();
        let old_checkpoints = self.load_checkpoints(&old_id)?;
        Self::check_authority(&r)?;
        self.admit()?;
        let (id, run, _cancel) = self.make_run(r, chosen_model, None, None);
        if let Some(top) = old_checkpoints.get("top") {
            let mut kept_steps = Map::new();
            if let Some(steps) = top["steps"].as_object() {
                for (k, v) in steps {
                    if keep.contains(k) {
                        kept_steps.insert(k.clone(), v.clone());
                    }
                }
            }
            let kept_abstained = kept_steps
                .values()
                .any(|s| s["status"].as_str() == Some("abstained"));
            self.save_checkpoint(
                &id,
                "top",
                &json!({"steps": kept_steps, "abstained": kept_abstained}),
            );
        }
        for (path, data) in &old_checkpoints {
            if let Some(step_id) = path.strip_prefix("top#") {
                if keep.contains(step_id) {
                    self.save_checkpoint(&id, path, data);
                }
            } else if let Some(rest) = path.strip_prefix("each:") {
                // `each:ID` (older cores) or `each:ID#N`, one row per item.
                let step_id = rest.split_once('#').map_or(rest, |(id, _)| id);
                if keep.contains(step_id) {
                    self.save_checkpoint(&id, path, data);
                }
            }
        }
        if let Err(e) = self
            .copy_fences(&old_id, &id, Some(&keep))
            .and_then(|_| self.storage_health())
        {
            self.fail_unstarted(&id, &e);
            return Err(e);
        }
        self.emit(
            &id,
            "recast",
            &format!("recast from {old_id} at step {}", req.from_step),
            json!({"recast_from": old_id, "from_step": req.from_step, "kept_steps": keep.len()}),
        );
        self.spawn_run(run, None, false);
        Ok(json!({"summon": id, "recast_from": old_id, "from_step": req.from_step}))
    }

    pub(super) fn invoke(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let spec: Spec = decode(p)?;
        Self::check_path_target(&spec.target, &spec.caller)?;
        self.invoke_spec(spec, None, None)
    }

    /// Authorize `Act::WritePath` (both lexically and after canonicalizing the
    /// parent directory) and reject symlinks or non-regular target files before
    /// recording a cassette to a host path.
    /// Authorize a host cassette path and pin its directory. The directory
    /// is resolved once, opened by handle, and the canonical target inside
    /// it authorized; the recording then writes only through that handle, so
    /// a parent swapped for a symlink mid-run cannot redirect it.
    pub(super) fn authorize_cassette_write_path(
        &self,
        who: &principal::PrincipalId,
        path: &Path,
    ) -> Result<(crate::pinned_dir::PinnedDir, std::ffi::OsString), RpcErr> {
        self.authorize(
            who,
            &principal::Act::WritePath {
                method: "invoke",
                path,
            },
        )?;
        let (dir, file_name) = crate::pinned_dir::PinnedDir::parent_of(path)
            .map_err(|e| RpcErr::invalid(format!("cannot record to {}: {e}", path.display())))?;
        let canon_target = dir.display_path(&file_name);
        self.authorize(
            who,
            &principal::Act::WritePath {
                method: "invoke",
                path: &canon_target,
            },
        )?;
        if let Ok(Some(kind)) = dir.entry_kind(&file_name) {
            if kind != crate::pinned_dir::EntryKind::File {
                return Err(RpcErr::invalid(format!(
                    "refusing to record over symlink or non-regular file: {}",
                    path.display()
                )));
            }
        }
        Ok((dir, file_name))
    }

    /// An embedded definition is passed only by the core's pact acceptance
    /// path. RPC callers resolve a target and can never supply this value.
    pub(super) fn invoke_spec(
        self: &Arc<Self>,
        spec: Spec,
        embedded: Option<Ritual>,
        on_behalf: Option<principal::PrincipalId>,
    ) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        if signed::is_agent(&spec.caller) && (spec.record.is_some() || spec.replay.is_some())
        {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "arbitrary host cassette paths belong to the user; use named cassettes or simulate",
            ));
        }
        if let Some(path) = spec.record.as_deref() {
            self.authorize(
                &who,
                &principal::Act::WritePath {
                    method: "invoke",
                    path: Path::new(path),
                },
            )?;
        }
        if let Some(path) = spec.replay.as_deref() {
            self.authorize(
                &who,
                &principal::Act::ReadPath {
                    path: Path::new(path),
                },
            )?;
        }
        let _admission = self.admission.lock().unwrap();
        self.storage_health()?;
        let mut hashed = json!({"target":spec.target,"version":spec.version,"model":spec.model,
            "settings":spec.settings,"args":spec.args,"caller":spec.caller,"hash":spec.expected_hash,"limits":spec.limits});
        // The run mode is part of the request; plain live requests keep the
        // hash they always had.
        if spec.record.is_some()
            || spec.replay.is_some()
            || spec.simulate
            || spec.strict
            || spec.cassette_record.is_some()
            || spec.cassette_replay.is_some()
        {
            hashed["record"] = json!(spec.record);
            hashed["replay"] = json!(spec.replay);
            hashed["simulate"] = json!(spec.simulate);
            if spec.strict {
                hashed["strict"] = json!(true);
            }
            hashed["cassette_record"] = json!(spec.cassette_record);
            hashed["cassette_replay"] = json!(spec.cassette_replay);
        }
        let request_hash = sha256_hex(hashed.to_string().as_bytes());
        if let Some(key) = &spec.idempotency_key {
            if key.is_empty() || key.len() > 200 {
                return Err(RpcErr::invalid("idempotency_key must have 1..200 bytes"));
            }
            let prior: Option<(String, String)> = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT request_hash,summon FROM invocations WHERE caller=?1 AND key=?2",
                    params![spec.caller, key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((hash, id)) = prior {
                if hash != request_hash {
                    return Err(RpcErr::conflict(
                        "idempotency key already used with different arguments",
                    ));
                }
                let prior = self.summon(&id)?;
                let warnings = self.admission_warnings(&id);
                return Ok(
                    json!({"summon":id,"ritual":prior["ritual"],"version":prior["version"],"hash":prior["hash"],"warnings":warnings,"reused":true}),
                );
            }
        }
        self.admit()?;
        let mut r = if let Some(def) = embedded {
            let hash = ritual::content_hash(&def);
            self.resolve_definition(&spec, def, 0, hash, false)?
        } else {
            self.resolve(&spec)?
        };
        if let Some(behalf) = on_behalf {
            self.authorize_run_tree(&behalf, &r.def)?;
            r.on_behalf = Some(behalf);
        }
        if let Err(mut e) = Self::check_authority(&r) {
            if spec.petition_missing && !r.missing.is_empty() {
                let pids = self.propose_missing_authority(&r)?;
                e.data["petitions"] = json!(pids);
            }
            return Err(e);
        }
        self.check_pools_admissible(&r.def.ritual, &r.caller, crate::util::PoolKind::Production)?;
        self.storage_health()?;
        let rec_path = if let Some(path) = &spec.record {
            Some(self.authorize_cassette_write_path(&who, Path::new(path))?)
        } else if let Some(name) = &spec.cassette_record {
            let dir = self.cassette_dir(&spec.caller);
            std::fs::create_dir_all(&dir)
                .map_err(|e| RpcErr::storage(e.to_string()))?;
            let pinned = crate::pinned_dir::PinnedDir::open_canonicalized(&dir)
                .map_err(|e| RpcErr::storage(format!("{}: {e}", dir.display())))?;
            Some((pinned, std::ffi::OsString::from(format!("{name}.json"))))
        } else {
            None
        };
        enum ReplaySource {
            Host(PathBuf),
            Named(PathBuf),
        }
        let rep_source = if let Some(path) = spec.replay.as_deref() {
            Some(ReplaySource::Host(PathBuf::from(path)))
        } else {
            spec.cassette_replay.as_deref().map(|name| {
                ReplaySource::Named(self.cassette_dir(&spec.caller).join(format!("{name}.json")))
            })
        };
        if spec.strict && rep_source.is_none() {
            return Err(RpcErr::invalid("strict is valid only with replay"));
        }
        let mut replay_handle: Option<Arc<crate::io::Replay>> = None;
        let base: Option<Arc<dyn crate::io::Io>> = match (rec_path, rep_source.as_ref()) {
            (Some(_), Some(_)) => {
                return Err(RpcErr::invalid(
                    "replaying cannot be combined with recording",
                ))
            }
            (Some((dir, name)), None) => Some(Arc::new(
                crate::io::Recording::new_in(Arc::new(crate::io::Live), dir, name)
                    .map_err(RpcErr::invalid)?,
            )),
            (None, Some(ReplaySource::Host(path))) => {
                let text = self.read_host_file(&who, path)?;
                let rep = Arc::new(
                    crate::io::Replay::parse(path, &text).map_err(cassette_error)?,
                );
                replay_handle = Some(rep.clone());
                Some(rep)
            }
            (None, Some(ReplaySource::Named(path))) => {
                let rep = Arc::new(crate::io::Replay::load(path).map_err(cassette_error)?);
                replay_handle = Some(rep.clone());
                Some(rep)
            }
            (None, None) => None,
        };
        // A replay always simulates writes: a recorded write is never looked
        // up, performed, observed or held as a petition.
        let io: Option<Arc<dyn crate::io::Io>> = if spec.simulate || rep_source.is_some() {
            Some(Arc::new(crate::io::Gated::simulate(
                base.unwrap_or_else(|| Arc::new(crate::io::Live)),
            )))
        } else {
            base
        };
        let out = json!({"summon": "", "ritual": r.def.ritual, "version": r.version, "hash": r.hash, "warnings": r.warnings});
        let (id, run, _) = self.make_run(r, spec.model.clone(), None, io);
        if let Err(e) = self.storage_health() {
            self.fail_unstarted(&id, &e);
            return Err(e);
        }
        if let Some(key) = &spec.idempotency_key {
            let saved = self.db.lock().unwrap().execute(
                "INSERT INTO invocations(caller,key,request_hash,summon) VALUES (?1,?2,?3,?4)",
                params![spec.caller, key, request_hash, id],
            );
            self.persisted(saved);
            self.storage_health()?;
        }
        self.spawn_run(run, replay_handle, spec.strict);
        let mut out = out;
        out["summon"] = json!(id);
        Ok(out)
    }

    pub(super) fn rehearse(&self, p: Value) -> Result<Value, RpcErr> {
        let spec: Spec = decode(p)?;
        if spec.record.is_some() || spec.replay.is_some() || spec.simulate {
            return Err(RpcErr::invalid(
                "recording, replaying and simulating cannot be combined with rehearse",
            ));
        }
        let r = self.resolve(&spec)?;
        let generation_caps = crate::plan::preview_generation_caps(
            &r.def,
            &self.resolver(),
            &self.cfg,
            spec.model.as_deref(),
            &r.settings,
        )
        .map_err(RpcErr::invalid)?;
        let context_windows = crate::plan::preview_context_windows(
            &r.def,
            &self.resolver(),
            &self.cfg,
            spec.model.as_deref(),
            &r.settings,
        )
        .map_err(RpcErr::invalid)?;
        let attunement = crate::plan::preview_attunement(
            &r.def,
            &self.resolver(),
            &self.cfg,
            spec.model.as_deref(),
            &r.settings,
        )
        .map_err(RpcErr::invalid)?;
        let bindings: Vec<Value> = r
            .def
            .bindings
            .iter()
            .map(|(n, b)| json!({"name": n, "source": b.document, "hash": b.hash, "chars": b.content.as_deref().map(|c| c.chars().count())}))
            .collect();
        let mut warnings = r.warnings;
        for effect in &r.effects {
            if effect.open_target {
                warnings.push(format!(
                    "step {} ({}): unwarded write target (`open_target: true` / `unwarded_target: true`); write target may depend on model output",
                    effect.step, effect.what
                ));
            }
        }
        for site in &attunement {
            for problem in site["problems"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                warnings.push(format!(
                    "step {}, model `{}`: {problem}",
                    site["step"].as_str().unwrap_or_default(),
                    site["model"].as_str().unwrap_or_default(),
                ));
            }
        }
        let mut pricing_info = serde_json::Map::new();
        for m in r
            .effects
            .iter()
            .filter(|e| e.kind == "model")
            .map(|e| e.what.as_str())
        {
            if !pricing_info.contains_key(m) {
                match self.cfg.price_for(m) {
                    Some(rate) => {
                        pricing_info.insert(m.to_string(), json!(rate));
                    }
                    None => {
                        pricing_info.insert(m.to_string(), json!("unpriced"));
                        if r.def.mana.cost.is_some() {
                            warnings.push(format!(
                                "model `{m}` has no `pricing:` entry in config.yaml and this ritual sets `mana.cost`; execution will refuse before dispatch"
                            ));
                        }
                    }
                }
            }
        }
        let pinned_work = self.latest_pinned_work(&r.def.ritual, r.version)?;
        warnings.extend(pinned_work_warnings(&pinned_work));
        let step_scopes = grants::step_scopes_for(&r.def, &self.resolver(), r.inputs.as_object(), self.cfg.max_depth());
        let effects_json: Vec<Value> = r
            .effects
            .iter()
            .map(|e| {
                let mut obj = json!(e);
                if let Some(floor) = grants::effect_floor(&r.grants, &e.step, &e.what, &e.effect, &step_scopes) {
                    obj["floor"] = json!(floor);
                }
                obj
            })
            .collect();
        Ok(json!({
            "ritual": r.def.ritual, "version": r.version, "hash": r.hash,
            "inputs": r.inputs, "model": r.model, "settings": r.settings,
            "bindings": bindings, "mana": r.def.mana, "effects": effects_json,
            "generation_caps": generation_caps,
            "context_windows": context_windows,
            "attunement": attunement,
            "pricing": pricing_info,
            "authority": {"granted": r.grants, "missing": r.missing},
            "warnings": warnings, "refused": r.refuse, "pinned_work": pinned_work,
            "note": "No inference, tool call, or external action was performed. Model decisions and live tool results stay unresolved.",
        }))
    }

    /// A summon without its bulk (effects, fences, cleanup detail): what an
    /// agent needs to act, and small enough to always fit in one frame.
    /// Child runs are listed by id so their own records can be read.
    pub(super) fn brief(&self, s: Value) -> Result<Value, RpcErr> {
        const KEEP: &[&str] = &[
            "id", "parent", "ritual", "version", "hash", "model", "status", "outcome", "started",
            "ended", "done", "total", "requests", "tokens", "inputs", "mana", "items", "result", "held", "abstained",
            "error", "warnings", "petitions", "familiar", "cost_microusd", "shadow_cost_microusd",
        ];
        const MAX_BRIEF_INPUT_BYTES: usize = 200;
        fn compact_brief_inputs(v: &Value) -> Value {
            let Some(map) = v.as_object() else {
                return v.clone();
            };
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, val) in map {
                let raw = match val.as_str() {
                    Some(s) => s.as_bytes().to_vec(),
                    None => val.to_string().into_bytes(),
                };
                if raw.len() > MAX_BRIEF_INPUT_BYTES {
                    out.insert(
                        k.clone(),
                        json!({"bytes": raw.len(), "sha256": sha256_hex(&raw)}),
                    );
                } else {
                    out.insert(k.clone(), val.clone());
                }
            }
            Value::Object(out)
        }
        let mut out = serde_json::Map::new();
        for k in KEEP {
            if let Some(v) = s.get(*k) {
                let val = if *k == "inputs" {
                    compact_brief_inputs(v)
                } else {
                    v.clone()
                };
                out.insert((*k).to_string(), val);
            }
        }
        let id = s["id"].as_str().unwrap_or_default();
        let children = self.summons("parent = ?1 ORDER BY started", id, 10_000, false)?;
        out.insert(
            "children".into(),
            Value::Array(
                children
                    .iter()
                    .map(|c| json!({"id": c["id"], "ritual": c["ritual"], "outcome": c["outcome"], "requests": c["requests"], "error": c["error"]}))
                    .collect(),
            ),
        );
        Ok(Value::Object(out))
    }

    pub(super) fn wait(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::Wait = decode(p)?;
        let id = self.resolve_summon_id_visible(&p.summon, &who)?;
        let deadline = p
            .timeout_ms
            .map(|ms| Instant::now() + Duration::from_millis(ms));
        loop {
            let s = self.summon(&id)?;
            if s["status"] == "ended" {
                return if p.brief { self.brief(s) } else { Ok(s) };
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(RpcErr::new(
                    "timeout",
                    7,
                    format!("stopped waiting for `{id}`; the summon is still running"),
                )
                .with(json!({"summon": id})));
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    pub(super) fn events(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::Events = decode(p)?;
        let resolved = self.resolve_summon_filter_visible(&p.summon, &who, false)?;
        let id = resolved.as_str();
        let after = p.after as i64;
        let limit = p.limit;
        let slim = p.slim;
        let db = self.db.lock().unwrap();
        // Abstained output stays in the record for the owner. Any other
        // caller gets the abstaining step's events without what it said.
        let withhold = if who == principal::PrincipalId::Owner {
            None
        } else {
            let mut st = db
                .prepare("SELECT json_extract(data, '$.site') FROM events WHERE summon=?1 AND kind='abstain'")
                .map_err(storage_error)?;
            let sites = st
                .query_map(params![id], |r| r.get::<_, Option<String>>(0))
                .map_err(storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_error)?;
            Some(sites)
        };
        let mut st = db
            .prepare("SELECT seq, ts, kind, text, CASE WHEN ?4 THEN json_extract(data, '$.step') ELSE data END FROM events WHERE summon=?1 AND seq>?2 ORDER BY seq LIMIT ?3")
            .map_err(|e| RpcErr::new("error", 1, e.to_string()))?;
        let rows = st
            .query_map(params![id, after, limit, slim], |r| {
                let mut v = json!({"seq": r.get::<_, i64>(0)?, "ts": r.get::<_, i64>(1)?, "kind": r.get::<_, String>(2)?, "text": r.get::<_, String>(3)?});
                if slim {
                    if let Some(step) = r.get::<_, Option<String>>(4)? { v["step"] = json!(step); }
                } else {
                    v["data"] = parse_json(Some(r.get::<_, String>(4)?))?;
                }
                if let Some(sites) = &withhold {
                    withhold_abstained_event(&mut v, sites);
                }
                Ok(v)
            })
            .map_err(|e| RpcErr::new("error", 1, e.to_string()))?;
        Ok(Value::Array(
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)?,
        ))
    }

    pub(super) fn root_of(&self, id: &str) -> Result<String, RpcErr> {
        let mut cur = id.to_string();
        for _ in 0..16 {
            let parent: Option<String> = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT parent FROM summons WHERE id=?1",
                    params![cur],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(storage_error)?
                .flatten();
            match parent {
                Some(p) => cur = p,
                None => break,
            }
        }
        Ok(cur)
    }

    pub(super) fn check_cancel_status(db: &Connection, id: &str) -> Result<(), RpcErr> {
        let (status, outcome): (String, Option<String>) = db.query_row(
            "SELECT status, outcome FROM summons WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(storage_error)?.ok_or_else(|| RpcErr::not_found(format!(
            "no summon `{id}`. `summonr graveyard` lists ended summons."
        )))?;
        if status == "ended" {
            return Err(RpcErr::conflict(format!(
                "summon `{id}` has already ended ({})",
                outcome.as_deref().unwrap_or("?")
            )));
        }
        Ok(())
    }

    pub(super) fn cancel(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::Summon = decode(p)?;
        let resolved = self.resolve_summon_id_visible(&p.summon, &who)?;
        let id = resolved.as_str();
        let root = self.root_of(id)?;
        let flag = self.active.lock().unwrap().get(&root).cloned();
        let text = "termination requested; running commands and servers are stopped, a plain-HTTP model request's connection is closed, and an HTTPS one is abandoned (that backend may keep generating until it answers)";
        let data = json!({});
        let position = {
            // Completion uses the same database lock to seal the root.
            let db = self.db.lock().unwrap();
            Self::check_cancel_status(&db, id)?;
            if root != id {
                Self::check_cancel_status(&db, &root)?;
            }
            let flag = flag.ok_or_else(|| RpcErr::conflict(format!(
                "summon `{id}` is not active in this core"
            )))?;
            let position = self.record_event(&db, &root, "banish", text, &data, true);
            self.storage_health()?;
            let position = position.ok_or_else(|| RpcErr::conflict(format!(
                "summon `{root}` has already ended"
            )))?;
            flag.store(true, Ordering::SeqCst);
            position
        };
        self.publish_event(&root, "banish", text, &data, position);
        Ok(json!({"summon": root, "requested": true}))
    }
}

/// Removes what an abstaining step said from one event, for a caller who is
/// not the owner. `sites` are the model sites that abstained in the run; one
/// without a site (an event written before sites were recorded) withholds
/// every model reply in the run.
fn withhold_abstained_event(event: &mut Value, sites: &[Option<String>]) {
    let withheld = || json!({"withheld": true});
    let kind = event["kind"].as_str().unwrap_or("").to_string();
    match kind.as_str() {
        "abstain" => {
            event["text"] = json!("a step abstained");
            if event.get("data").is_some() {
                event["data"] = withheld();
            }
        }
        "item" if event["text"].as_str().is_some_and(|t| t.contains(": abstained")) => {
            event["text"] = json!("an item abstained");
        }
        "model" | "invalid" if !sites.is_empty() => {
            let Some(data) = event.get_mut("data").filter(|d| d.is_object()) else { return };
            let abstained = sites.iter().any(|site| match site {
                Some(site) => data["site"].as_str() == Some(site),
                None => true,
            });
            // An `invalid` event carries a rejected reply and no site.
            if abstained || kind == "invalid" {
                for field in ["response", "payload"] {
                    if data.get(field).is_some() {
                        data[field] = withheld();
                    }
                }
            }
        }
        _ => {}
    }
}

