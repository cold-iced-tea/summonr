//! job service service.
use super::*;

impl Core {
    pub(super) fn job_create(&self, p: Value) -> Result<Value, RpcErr> {
        let creator = principal::require_principal()?;
        if p.to_string().len() > 8 * 1024 * 1024 {
            return Err(RpcErr::invalid("job manifest exceeds 8 MiB"));
        }
        let manifest: jobs::Manifest = decode(p)?;
        self.authorize(&creator, &principal::Act::Run { ritual: &manifest.ritual })?;
        let (version, hash, def) = self
            .load_ritual(&manifest.ritual, manifest.version)?
            .ok_or_else(|| RpcErr::not_found("job ritual must be saved first"))?;
        self.authorize_run_tree(&creator, &def)?;
        let effects =
            ritual::validate_ritual(&def, &self.resolver(), Some(&self.cfg), self.cfg.max_depth())
                .map_err(|e| RpcErr::invalid(e.join("; ")))?
                .effects;
        job_effects(&effects)?;
        if def.mana.requests.is_none()
            || def.mana.time.is_none()
            || (def.mana.requests != Some(0) && def.mana.tokens.is_none())
        {
            return Err(RpcErr::invalid(
                "job ritual needs explicit requests and time limits, plus tokens when requests > 0",
            ));
        }
        for item in &manifest.items {
            ritual::resolve_inputs(&def, &item.args).map_err(RpcErr::invalid)?;
        }
        let spec = json!({"target":manifest.ritual,"version":version,"expected_hash":hash});
        let creator_str = creator.to_string();
        jobs::create(
            &mut self.db.lock().unwrap(),
            &manifest,
            &spec,
            now_ms(),
            &creator_str,
        )
    }

    pub(super) fn job_work(
        self: &Arc<Self>,
        who: &principal::PrincipalId,
        p: Value,
    ) -> Result<Value, RpcErr> {
        let p: requests::JobWork = decode(p)?;
        let job = p.job.as_str();
        self.check_job_visible(who, job, "no such job")?;
        let count = p.count;
        let lease = p.lease_ms;
        let owner = new_id("worker");
        let (spec, creator_raw) = {
            let conn = self.db.lock().unwrap();
            (jobs::spec(&conn, job)?, jobs::creator(&conn, job)?)
        };
        if let Some(ritual) = spec["target"].as_str() {
            self.authorize(who, &principal::Act::Run { ritual })?;
            let ver = spec["version"].as_u64().map(|v| v as u32);
            if let Some((_, _, def)) = self.load_ritual(ritual, ver)? {
                self.authorize_run_tree(who, &def)?;
            }
        }
        let job_creator: Option<principal::PrincipalId> = match creator_raw.as_deref() {
            Some(raw) => Some(principal::PrincipalId::parse(raw).ok_or_else(|| {
                RpcErr::new(
                    "not_authorized",
                    4,
                    format!("job `{job}` has unparseable creator `{raw}`"),
                )
            })?),
            None => None,
        };
        let claims = {
            let _admission = self.admission.lock().unwrap();
            if self.active.lock().unwrap().len() >= self.cfg.max_active_runs.unwrap_or(16) {
                return Err(RpcErr::conflict("active run limit reached"));
            }
            let mut conn = self.db.lock().unwrap();
            jobs::claim(
                &mut conn,
                job,
                &owner,
                count as usize,
                lease as i64,
                now_ms(),
            )?
        };
        let mut records = Vec::new();
        for claim in claims {
            let execution = (|| -> Result<Value, RpcErr> {
                let run = {
                    let _admission = self.admission.lock().unwrap();
                    self.storage_health()?;
                    jobs::check(&self.db.lock().unwrap(), &claim, now_ms())?;
                    if self.active.lock().unwrap().len() >= self.cfg.max_active_runs.unwrap_or(16) {
                        return Err(RpcErr::conflict("active run limit reached"));
                    }
                    let mut spec: Spec = serde_json::from_value(spec.clone())
                        .map_err(|e| RpcErr::invalid(e.to_string()))?;
                    spec.args = claim.args.clone();
                    spec.limits.time = Some(format!(
                        "{}ms",
                        claim.expires.saturating_sub(now_ms()).max(0)
                    ));
                    let mut resolved = self.resolve(&spec)?;
                    self.authorize_run_tree(who, &resolved.def)?;
                    if let Some(ref creator) = job_creator {
                        self.authorize_run_tree(creator, &resolved.def)?;
                        resolved.on_behalf = Some(creator.clone());
                    }
                    job_effects(&resolved.effects)?;
                    Self::check_authority(&resolved)?;
                    jobs::check(&self.db.lock().unwrap(), &claim, now_ms())?;
                    let (id, mut run, _) = self.make_run(resolved, None, None, None);
                    run.job_claim = Some(claim.clone());
                    self.emit(&id,"job.claim","claimed shared job item",json!({"job":claim.job,"item":claim.item,"version":claim.version,"owner":claim.owner,"generation":claim.generation,"expires":claim.expires}));
                    let attached = jobs::attach(&mut self.db.lock().unwrap(), &claim, &id, now_ms())
                        .and_then(|_| self.storage_health());
                    if let Err(e) = attached {
                        self.fail_unstarted(&id, &e);
                        return Err(e);
                    }
                    run
                };
                let id = run.id.clone();
                let fin = self.complete(run, false);
                self.storage_health()?;
                Ok(json!({"summon":id,"outcome":fin.outcome,"result":fin.result,"error":fin.error}))
            })();
            let record = match execution {
                Ok(v) => v,
                Err(e) => json!({"outcome":"failed","error":e.message,"code":e.code}),
            };
            let committed = jobs::finish(
                &mut self.db.lock().unwrap(),
                &claim,
                record["outcome"].as_str().unwrap_or("failed"),
                &record,
                now_ms(),
            )?;
            records.push(json!({"item":claim.item,"generation":claim.generation,"committed":committed,"record":record}));
        }
        Ok(json!({"job":job,"worker":owner,"attempted":records.len(),"items":records}))
    }

    pub(super) fn check_job_visible(
        &self,
        who: &principal::PrincipalId,
        job: &str,
        not_found_msg: &str,
    ) -> Result<(), RpcErr> {
        let creator = {
            let db = self.db.lock().unwrap();
            jobs::creator(&db, job).map_err(|e| {
                if e.code == "not_found" {
                    RpcErr::not_found(not_found_msg)
                } else {
                    e
                }
            })?
        };
        if !self.principal_visible_to(who, creator.as_deref(), false) {
            return Err(RpcErr::not_found(not_found_msg));
        }
        Ok(())
    }

    pub(super) fn job_status(&self, who: &principal::PrincipalId, p: Value) -> Result<Value, RpcErr> {
        let p: requests::JobStatus = decode(p)?;
        self.check_job_visible(who, &p.job, "no such job")?;
        jobs::status(&self.db.lock().unwrap(), &p.job, p.offset as usize)
    }

    pub(super) fn job_item(&self, who: &principal::PrincipalId, p: Value) -> Result<Value, RpcErr> {
        let p: requests::JobItem = decode(p)?;
        self.check_job_visible(who, &p.job, "no such job item")?;
        jobs::attempts(&self.db.lock().unwrap(), &p.job, &p.item)
    }

    pub(super) fn job_retry(&self, who: &principal::PrincipalId, p: Value) -> Result<Value, RpcErr> {
        let p: requests::JobItem = decode(p)?;
        self.check_job_visible(who, &p.job, "no such job item")?;
        let spec = {
            let conn = self.db.lock().unwrap();
            jobs::spec(&conn, &p.job)?
        };
        if let Some(ritual) = spec["target"].as_str() {
            self.authorize(who, &principal::Act::Run { ritual })?;
            let ver = spec["version"].as_u64().map(|v| v as u32);
            if let Some((_, _, def)) = self.load_ritual(ritual, ver)? {
                self.authorize_run_tree(who, &def)?;
            }
        }
        jobs::retry(&self.db.lock().unwrap(), &p.job, &p.item)
    }
}

fn job_effects(effects: &[Effect]) -> Result<(), RpcErr> {
    if effects
        .iter()
        .any(|e| !matches!(e.effect.as_str(), "pure" | "read" | "model" | "ritual"))
    {
        Err(RpcErr::invalid("shared job workers may compute results and read. External writes and exec effects require a separate authorized workflow."))
    } else {
        Ok(())
    }
}
