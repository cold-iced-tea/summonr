//! drills service: ritual cases run against scripted model answers.
use super::*;
use crate::drill;
use crate::touchstone::Expected;
use crate::io::{Gated, Io, Live, Replay, Scripted};
use crate::requests::MAX_DRAFT_DRILL_CASES;
use super::sandbox::Sandbox;

impl Core {
    pub(super) fn drill(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::Drill = decode(p)?;
        self.authorize(&who, &principal::Act::Run { ritual: &p.ritual })?;
        let (version, _, def) = self
            .load_ritual(&p.ritual, p.version)?
            .ok_or_else(|| self.no_ritual_err(&p.ritual, "; drills run against saved rituals"))?;
        self.authorize_run_tree(&who, &def)?;
        let path = PathBuf::from(&p.cwd).join(&p.against);
        let text = self.read_host_file(&who, &path)?;
        let mut file =
            drill::parse(&text).map_err(|e| RpcErr::invalid(format!("{}: {e}", path.display())))?;
        if !p.inputs.is_empty() {
            for case in &mut file.cases {
                for (k, v) in &p.inputs {
                    case.inputs.insert(k.clone(), v.clone());
                }
            }
        }
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let spec_caller = match &who {
            principal::PrincipalId::Owner => None,
            other => Some(other.to_string()),
        };
        self.run_drill_file(
            &p.ritual,
            version,
            &file,
            &path.display().to_string(),
            Some(&dir),
            None,
            spec_caller.as_deref(),
        )
    }

    pub(super) fn drill_inline(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        self.drill_inline_as(p, None)
    }

    /// An inline drill. A familiar's (`who` = its caller and allowed
    /// rituals) runs as that familiar: user-only inputs stay the owner's, the
    /// version is the current one, and a touchstone must be allowed too.
    pub(super) fn drill_inline_as(
        self: &Arc<Self>,
        p: Value,
        who: Option<&str>,
    ) -> Result<Value, RpcErr> {
        let principal = if who.is_none() {
            Some(principal::require_principal()?)
        } else {
            principal::require_principal().ok()
        };
        let p: requests::DrillInline = decode(p)?;
        let is_agent = who.is_some() || p.caller.as_deref().is_some_and(signed::is_agent);
        if is_agent && p.version.is_some() {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "the ritual version is chosen by the owner of this core, not by a calling agent",
            ));
        }
        if who.is_none() {
            if let Some(ref princ) = principal {
                self.authorize(princ, &principal::Act::Run { ritual: &p.ritual })?;
            }
        }
        let (version, _, def) = self.load_ritual(&p.ritual, p.version)?.ok_or_else(|| {
            if is_agent {
                RpcErr::not_found(format!(
                    "no ritual `{}` in the grimoire (saved rituals); drills run against saved rituals",
                    p.ritual
                ))
            } else {
                self.no_ritual_err(&p.ritual, "; drills run against saved rituals")
            }
        })?;
        if let Some(ref princ) = principal {
            self.authorize_run_tree(princ, &def)?;
        }
        let file = match p.cases {
            Value::String(s) => drill::parse(&s).map_err(RpcErr::invalid)?,
            other => drill::parse_value(other).map_err(RpcErr::invalid)?,
        };
        if let Some(c) = file.cases.iter().find(|c| c.cassette.is_some()) {
            return Err(RpcErr::invalid(format!(
                "case `{}` specifies a cassette path; inline drill_ritual cannot read host files",
                c.id
            )));
        }
        let fallback_caller = principal.as_ref().and_then(|princ| match princ {
            principal::PrincipalId::Owner => None,
            other => Some(other.to_string()),
        });
        let caller_override = p.caller.as_deref().or(fallback_caller.as_deref());
        self.run_drill_file(
            &p.ritual,
            version,
            &file,
            "inline drill",
            None,
            who,
            caller_override,
        )
    }

    pub(super) fn drill_draft(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        self.drill_draft_as(p, None)
    }

    /// A drill of an unsaved definition, from the owner or a familiar. It is
    /// sealed whoever asks: model steps are answered only by the cases'
    /// scripts, pure `data` operations are computed, and every other
    /// operation is refused before it reaches a reagent. A draft has no
    /// grants, even when it hashes the same as a granted saved ritual, and
    /// its mana is capped.
    pub(super) fn drill_draft_as(
        self: &Arc<Self>,
        p: Value,
        who: Option<&str>,
    ) -> Result<Value, RpcErr> {
        let p: requests::DrillDraft = decode(p)?;
        let all = self.resolver();
        let principal_who = principal::require_principal()?;
        // Non-owner drafts (agents, familiars, scoped operators) may call only
        // the saved sub-rituals `Core::authorize` allows.
        let resolver = |n: &str, v: Option<u32>| {
            if matches!(principal_who, principal::PrincipalId::Owner)
                || self
                    .authorize(&principal_who, &principal::Act::Run { ritual: n })
                    .is_ok()
            {
                all(n, v)
            } else {
                None
            }
        };
        let def = ritual::parse_file(&p.definition).map_err(RpcErr::invalid)?;
        let InlineContract { def, .. } = self.prepare_inline(def, &resolver)?;
        if !matches!(principal_who, principal::PrincipalId::Owner) {
            for child in self.call_tree(&def)? {
                self.authorize(&principal_who, &principal::Act::Run { ritual: &child })?;
            }
        }
        let file = match p.cases {
            Value::String(s) => drill::parse(&s).map_err(RpcErr::invalid)?,
            other => drill::parse_value(other).map_err(RpcErr::invalid)?,
        };
        if file.cases.len() > MAX_DRAFT_DRILL_CASES {
            return Err(RpcErr::invalid(format!(
                "a draft drill runs at most {MAX_DRAFT_DRILL_CASES} cases, not {}",
                file.cases.len()
            )));
        }
        if let Some(c) = file.cases.iter().find(|c| c.cassette.is_some()) {
            return Err(RpcErr::invalid(format!(
                "case `{}` specifies a cassette path; a draft drill cannot read host files",
                c.id
            )));
        }
        if file.sandbox.is_some() {
            return Err(RpcErr::invalid(
                "a draft drill cannot be sandboxed: it never touches files, copies included",
            ));
        }
        if file.touchstone.is_some() {
            return Err(RpcErr::invalid(
                "a draft drill cannot name a touchstone: a touchstone runs live; write expect.result instead",
            ));
        }
        let name = def.ritual.clone();
        self.run_drill_cases(&name, 0, &file, "draft drill", None, who, None, false, Some(&def))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_drill_file(
        self: &Arc<Self>,
        name: &str,
        version: u32,
        file: &drill::DrillFile,
        label: &str,
        dir: Option<&Path>,
        who: Option<&str>,
        caller_override: Option<&str>,
    ) -> Result<Value, RpcErr> {
        if file.sandbox.is_some() {
            if principal::require_principal()? != principal::PrincipalId::Owner {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    "a sandboxed drill copies the owner's repositories and files; only the owner can run one",
                ));
            }
            return self.run_sandboxed(name, version, file, label, dir);
        }
        self.run_drill_cases(
            name,
            version,
            file,
            label,
            dir,
            who,
            caller_override,
            false,
            None,
        )
    }

    /// Run a drill's cases in a throwaway core whose only repositories and
    /// roots are disposable copies, with local writes performed for real.
    fn run_sandboxed(
        self: &Arc<Self>,
        name: &str,
        version: u32,
        file: &drill::DrillFile,
        label: &str,
        dir: Option<&Path>,
    ) -> Result<Value, RpcErr> {
        let (_, _, def) = self
            .load_ritual(name, Some(version))?
            .ok_or_else(|| RpcErr::not_found(format!("no ritual `{name}`")))?;
        // The file roots the ritual requires, for every case's inputs.
        let mut roots = Vec::new();
        for case in &file.cases {
            let inputs = ritual::resolve_inputs(&def, &case.inputs).map_err(|e| {
                RpcErr::invalid(format!("case `{}`: {e}", case.id))
            })?;
            for r in Self::render_requires(&def.requires, &inputs, self.cfg.data_bytes())? {
                if let Some(root) = r.on.get("root") {
                    if !roots.contains(root) {
                        roots.push(root.clone());
                    }
                }
            }
        }
        let repos: Vec<String> = match file.sandbox.as_ref().and_then(|s| s.repos()) {
            Some(only) => only.to_vec(),
            None => self.cfg.repos.keys().cloned().collect(),
        };
        let drill_deadline = def
            .mana
            .time
            .as_deref()
            .and_then(|s| crate::util::parse_duration(s).ok())
            .map(|ms| std::time::Instant::now() + std::time::Duration::from_millis(ms));
        let sb = Sandbox::build_in_state_with_deadline(
            &self.cfg,
            &repos,
            &roots,
            &self.paths.state,
            drill_deadline,
        )?;
        let paths = crate::util::Paths {
            runtime: sb.dir.join("core/run"),
            state: sb.dir.join("core/state"),
            config: sb.dir.join("core/config"),
        };
        let mut temp = Core::open(paths).map_err(|e| RpcErr::invalid(format!("sandbox core: {e}")))?;
        Arc::get_mut(&mut temp)
            .ok_or_else(|| RpcErr::invalid("sandbox core is shared"))?
            .cfg = sb.config(&self.cfg);
        // The ritual, the children it calls and its touchstone, with paths
        // rewritten to the copies; children first, and parents re-pinned to
        // the rewritten children's hashes.
        let mut pinned: HashMap<(String, u32), String> = HashMap::new();
        let mut wanted = vec![(name.to_string(), Some(version))];
        if let Some(t) = &file.touchstone {
            wanted.push((t.clone(), None));
        }
        for (n, v) in wanted {
            self.copy_into_sandbox(&temp, &sb, &n, v, &mut pinned)?;
        }
        let (_, source_hash, _) = self.load_ritual(name, Some(version))?
            .ok_or_else(|| RpcErr::not_found(format!("no ritual `{name}` at version {version}")))?;
        let sandbox_hash = &pinned[&(name.to_string(), version)];
        for g in self.grants_for(name, &source_hash)? {
            let g: Grant = serde_json::from_value(sb.rewrite(&serde_json::to_value(&g).unwrap_or_default()))
                .map_err(|e| RpcErr::invalid(format!("sandbox grant: {e}")))?;
            temp.db
                .lock()
                .unwrap()
                .execute(
                    "INSERT OR IGNORE INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, ?3, ?4)",
                    params![name, serde_json::to_string(&g).unwrap_or_default(), now_ms(), sandbox_hash],
                )
                .map_err(storage_error)?;
        }
        let mut local = file.clone();
        local.sandbox = None;
        for case in &mut local.cases {
            if let Value::Object(m) = sb.rewrite(&Value::Object(case.inputs.clone())) {
                case.inputs = m;
            }
        }
        let mut out = temp.run_drill_cases(name, version, &local, label, dir, None, None, true, None)?;
        out["sandbox"] = sb.describe();
        out["note"] = json!("case records lived in the sandbox's core and were deleted with it");
        drop(temp);
        drop(sb);
        Ok(out)
    }

    /// Copy one saved ritual version (and, first, every child it calls)
    /// into the sandbox core, rewritten to the sandbox's paths.
    fn copy_into_sandbox(
        &self,
        temp: &Arc<Core>,
        sb: &Sandbox,
        name: &str,
        version: Option<u32>,
        pinned: &mut HashMap<(String, u32), String>,
    ) -> Result<(u32, String), RpcErr> {
        let (v, _, def) = self
            .load_ritual(name, version)?
            .ok_or_else(|| RpcErr::not_found(format!("no ritual `{name}` in the grimoire")))?;
        if let Some(h) = pinned.get(&(name.to_string(), v)) {
            return Ok((v, h.clone()));
        }
        let mut def: Ritual = serde_json::from_value(sb.rewrite(&serde_json::to_value(&def).unwrap_or_default()))
            .map_err(|e| RpcErr::invalid(format!("sandbox: rewriting `{name}`: {e}")))?;
        fn children(steps: &mut [ritual::Step], each: &mut dyn FnMut(&mut ritual::Step) -> Result<(), RpcErr>) -> Result<(), RpcErr> {
            for s in steps.iter_mut() {
                if s.ritual.is_some() {
                    each(s)?;
                }
                for inner in s.child_blocks_mut() {
                    children(inner, each)?;
                }
            }
            Ok(())
        }
        let mut repin = |s: &mut ritual::Step| {
            let child = s.ritual.clone().unwrap_or_default();
            let (cv, ch) = self.copy_into_sandbox(temp, sb, &child, s.version, pinned)?;
            if s.version.is_some() {
                s.version = Some(cv);
            }
            if s.hash.is_some() {
                s.hash = Some(ch);
            }
            Ok(())
        };
        children(&mut def.steps, &mut repin)?;
        children(&mut def.finally, &mut repin)?;
        let hash = ritual::content_hash(&def);
        temp.db
            .lock()
            .unwrap()
            .execute(
                "INSERT OR IGNORE INTO rituals (name, version, hash, def, created) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![name, v, hash, ritual::canonical_json(&def), now_ms()],
            )
            .map_err(storage_error)?;
        pinned.insert((name.to_string(), v), hash.clone());
        Ok((v, hash))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_drill_cases(
        self: &Arc<Self>,
        name: &str,
        version: u32,
        file: &drill::DrillFile,
        label: &str,
        dir: Option<&Path>,
        who: Option<&str>,
        caller_override: Option<&str>,
        sandboxed: bool,
        draft: Option<&Ritual>,
    ) -> Result<Value, RpcErr> {
        if file.ritual != name {
            return Err(RpcErr::invalid(format!(
                "{label} drills ritual `{}`, not `{name}`",
                file.ritual
            )));
        }
        let touchstone = match &file.touchstone {
            Some(t) if who.is_some() => {
                let principal = principal::require_principal()?;
                let allowed = self
                    .authorize(&principal, &principal::Act::Run { ritual: t })
                    .is_ok()
                    && match self.load_ritual(t, None) {
                        Ok(Some((_, _, ts_def))) => {
                            self.authorize_run_tree(&principal, &ts_def).is_ok()
                        }
                        _ => false,
                    };
                if !allowed {
                    // Not allowed and not saved answer alike.
                    let caller = who.unwrap_or_default();
                    return Err(super::familiars::not_for_familiar(caller, "touchstone", t));
                }
                if let Some(c) = file.cases.iter().find(|c| c.expect.result.is_some()) {
                    return Err(RpcErr::invalid(format!(
                        "{label}: case `{}` has a hand-written expect.result, but the file names touchstone `{t}`; use one or the other",
                        c.id
                    )));
                }
                Some(self.pin_touchstone(t, name, version)?)
            }
            Some(t) => {
                let principal = principal::require_principal()?;
                self.authorize(&principal, &principal::Act::Run { ritual: t })?;
                if let Some((_, _, ts_def)) = self.load_ritual(t, None)? {
                    self.authorize_run_tree(&principal, &ts_def)?;
                }
                if let Some(c) = file.cases.iter().find(|c| c.expect.result.is_some()) {
                    return Err(RpcErr::invalid(format!(
                        "{label}: case `{}` has a hand-written expect.result, but the file names touchstone `{t}`; use one or the other",
                        c.id
                    )));
                }
                Some(self.pin_touchstone(t, name, version)?)
            }
            None => None,
        };

        // Everything that can fail is decided before any case runs: inputs,
        // the ritual's real grants, and cassettes.
        let mut prepared = Vec::new();
        for case in &file.cases {
            let spec = Spec {
                target: name.to_string(),
                version: Some(version),
                args: case.inputs.clone(),
                scripted: true,
                caller: who
                    .map(str::to_string)
                    .or_else(|| caller_override.map(str::to_string))
                    .unwrap_or_default(),
                ..Default::default()
            };
            let in_case = |mut e: RpcErr| {
                e.message = format!("case `{}`: {}", case.id, e.message);
                e
            };
            let mut r = match draft {
                Some(def) => {
                    let spec = Spec { version: None, limits: draft_mana(), ..spec };
                    let hash = ritual::content_hash(def);
                    self.resolve_definition(&spec, def.clone(), 0, hash, false).map_err(in_case)?
                }
                None => self.resolve(&spec).map_err(in_case)?,
            };
            // Scripted resolution checks no drift, so nothing refuses or warns.
            r.refuse = None;
            r.warnings.clear();
            if draft.is_some() {
                // A draft holds no authority, and needs none: its seal refuses
                // every operation a grant could cover.
                r.grants.clear();
                r.missing.clear();
                r.paused_grants.clear();
            }
            Self::check_authority(&r)?;
            let tools: Arc<dyn Io> = match (&case.cassette, dir) {
                _ if draft.is_some() => Arc::new(Gated::sealed(Arc::new(Live))),
                (Some(c), Some(d)) => {
                    let caller_principal = principal::require_principal()?;
                    let cpath = d.join(c);
                    let text = self.read_host_file(&caller_principal, &cpath).map_err(in_case)?;
                    Arc::new(
                        Replay::parse(&cpath, &text).map_err(|e| in_case(cassette_error(e)))?,
                    )
                }
                _ => Arc::new(Live),
            };
            prepared.push((case, r, tools));
        }

        let schema_orders = prepared
            .first()
            .map(|(_, r, _)| ritual::collect_schema_orders(&r.def))
            .unwrap_or_default();
        let series = new_id("series");
        let mut cases = Vec::new();
        for (case, r, tools) in prepared {
            let script = Arc::new(
                Scripted::new(case.model.clone(), tools).with_defaults(case.model_default.clone()),
            );
            // In a sandbox, local writes act on the copies; elsewhere every
            // write is simulated.
            let io: Arc<dyn Io> = if draft.is_some() {
                Arc::new(Gated::sealed(script.clone()))
            } else if sandboxed {
                Arc::new(Gated::sandboxed(script.clone()))
            } else {
                Arc::new(Gated::simulate(script.clone()))
            };
            // The same admission as `invoke`: a case is a run like any other.
            let (id, run, _) = {
                let _admission = self.admission.lock().unwrap();
                self.admit()?;
                self.make_run(r, None, Some(&series), Some(io))
            };
            let fin = self.complete(run, false);
            let record = self.summon(&id)?;
            // A touchstone describes the returned result; it is not asked about
            // cases expected to abstain or fail.
            let returns = case.expect.outcome.unwrap_or(Outcome::Returned) == Outcome::Returned;
            let expected = touchstone
                .as_ref()
                .filter(|_| returns)
                .map(|t| self.run_touchstone(t, &case.inputs, &series));
            cases.push(drill::judge(case, &fin, &record, &script, expected.as_ref()));
        }
        let passed = cases.iter().filter(|c| c["passed"] == true).count();
        // A case whose only problem is an unanswered touchstone was not checked;
        // a case with real mismatches failed, whatever the touchstone did.
        let touchstone_errors = cases
            .iter()
            .filter(|c| !c["touchstone_error"].is_null() && c["reasons"].as_array().is_some_and(Vec::is_empty))
            .count();
        let mut out = json!({
            "drill": file.drill, "ritual": name, "version": version, "series": series,
            "touchstone": touchstone.as_ref().map(Pinned::describe),
            "passed": passed, "failed": cases.len() - passed - touchstone_errors,
            "touchstone_errors": touchstone_errors, "cases": cases,
        });
        if !schema_orders.is_empty() {
            out["schema_orders"] = json!(schema_orders);
        }
        Ok(out)
    }
}

/// The most a draft drill's run may spend, whatever its definition says.
/// Scripted answers cost no tokens; these bound the work a draft can ask for.
pub(super) const DRAFT_MAX_REQUESTS: u64 = 64;
pub(super) const DRAFT_MAX_TOOL_CALLS: u64 = 1_000;
pub(super) const DRAFT_MAX_ITEMS: u64 = 10_000;
pub(super) const DRAFT_MAX_TIME: &str = "30s";

pub(super) fn draft_mana() -> ritual::Mana {
    ritual::Mana {
        requests: Some(DRAFT_MAX_REQUESTS),
        tool_calls: Some(DRAFT_MAX_TOOL_CALLS),
        items: Some(DRAFT_MAX_ITEMS),
        time: Some(DRAFT_MAX_TIME.into()),
        ..Default::default()
    }
}

/// A touchstone resolved once, before any case runs.
pub(super) struct Pinned {
    pub name: String,
    pub version: u32,
    pub hash: String,
}

impl Pinned {
    fn describe(&self) -> Value {
        json!({"name": self.name, "version": self.version, "hash": self.hash})
    }
}

impl Core {
    /// Load the newest version of a touchstone, check it may judge `candidate`,
    /// and pin that exact version for the whole series.
    pub(super) fn pin_touchstone(
        &self,
        touchstone: &str,
        candidate: &str,
        candidate_version: u32,
    ) -> Result<Pinned, RpcErr> {
        let (version, hash, def) = self.load_ritual(touchstone, None)?.ok_or_else(|| {
            RpcErr::not_found(format!("no touchstone `{touchstone}` in the grimoire"))
        })?;
        let (_, _, judged) = self
            .load_ritual(candidate, Some(candidate_version))?
            .ok_or_else(|| RpcErr::not_found(format!("no ritual `{candidate}`")))?;
        let effects = ritual::validate_ritual(&def, &self.resolver(), Some(&self.cfg), self.cfg.max_depth())
            .map_err(|errs| RpcErr::invalid(format!("touchstone `{touchstone}` is not valid:\n  {}", errs.join("\n  "))))?
            .effects;
        crate::touchstone::eligible(&def, &effects, &judged).map_err(RpcErr::invalid)?;
        Ok(Pinned { name: touchstone.to_string(), version, hash })
    }

    /// Compute one case's expected result. Anything but a returned answer is a
    /// touchstone error, never a verdict on the ritual under test.
    pub(super) fn run_touchstone(
        self: &Arc<Self>,
        t: &Pinned,
        inputs: &Map<String, Value>,
        series: &str,
    ) -> Expected {
        let spec_caller = match principal::require_principal() {
            Ok(principal::PrincipalId::Owner) | Err(_) => String::new(),
            Ok(other) => other.to_string(),
        };
        let spec = Spec {
            target: t.name.clone(),
            version: Some(t.version),
            args: inputs.clone(),
            caller: spec_caller,
            scripted: true,
            ..Default::default()
        };
        let mut r = match self.resolve(&spec) {
            Ok(r) => r,
            Err(e) => return Expected::TouchstoneError(e.message),
        };
        if r.hash != t.hash {
            return Expected::TouchstoneError(format!(
                "touchstone `{}` version {} changed during the series",
                t.name, t.version
            ));
        }
        r.refuse = None;
        r.warnings.clear();
        let io: Arc<dyn Io> = Arc::new(Gated::simulate(Arc::new(Live)));
        let run = {
            let _admission = self.admission.lock().unwrap();
            if let Err(e) = self.admit() {
                return Expected::TouchstoneError(e.message);
            }
            self.make_run(r, None, Some(series), Some(io)).1
        };
        let fin = self.complete(run, false);
        match fin.outcome {
            Outcome::Returned => Expected::Value(fin.result),
            other => Expected::TouchstoneError(format!(
                "touchstone `{}` {other}: {}",
                t.name,
                fin.error.unwrap_or_default()
            )),
        }
    }
}

#[cfg(test)]
mod whet_r23_tests {
    use super::*;

    #[test]
    fn whet_r23_drill_draft_exact_max_cases_allowed_and_plus_one_refused() {
        // Kills foil-summonr-6da0055d (drills.rs:L157): file.cases.len() == MAX_DRAFT_DRILL_CASES.
        let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let root = std::env::temp_dir().join(new_id("summonr-whet-r23-drills"));
        let paths = Paths {
            runtime: root.join("run"),
            state: root.join("state"),
            config: root.join("config"),
        };
        let core = Core::open(paths).unwrap();
        let def = "ritual: exact-cases\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {a: 1}, right: {b: 2}}\nreturn: {ok: true}\n";
        let make_cases = |n: usize| -> Value {
            let cases: Vec<Value> = (0..n)
                .map(|i| json!({"id": format!("c{i}"), "inputs": {}, "expect": {"outcome": "returned"}}))
                .collect();
            json!({"drill": "exact-cases", "ritual": "exact-cases", "cases": cases})
        };
        let exact = core
            .dispatch(
                "drill_draft",
                json!({"definition": def, "cases": make_cases(MAX_DRAFT_DRILL_CASES)}),
            )
            .unwrap();
        assert_eq!(
            exact["cases"].as_array().map(Vec::len),
            Some(MAX_DRAFT_DRILL_CASES),
            "{exact}"
        );
        let over = core
            .dispatch(
                "drill_draft",
                json!({"definition": def, "cases": make_cases(MAX_DRAFT_DRILL_CASES + 1)}),
            )
            .unwrap_err();
        assert_eq!(over.code, "invalid_input", "{over:?}");
        drop(core);
        let _ = std::fs::remove_dir_all(&root);
    }
}
