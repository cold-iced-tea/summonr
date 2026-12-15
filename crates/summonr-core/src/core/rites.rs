//! Rite service: durable multi-stage workflows with human (`petition`) and
//! automated (`touchstone`/`assay`) gates, completion-vs-acceptance separation,
//! and assumption dependencies that reopen downstream stages when falsified.
use super::*;
use crate::rite::{self, GateKind, RiteDef};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RiteStartArgs {
    file: String,
    #[serde(default)]
    args: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RiteIdArgs {
    rite: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssumptionChangeArgs {
    rite: String,
    assumption: String,
    #[serde(default)]
    reason: Option<String>,
}

struct RiteEnv {
    data_bytes: usize,
    inputs: Value,
    stages: Map<String, Value>,
}

impl ritual::Env for RiteEnv {
    fn render_allowance(&self) -> usize {
        self.data_bytes
    }

    fn lookup(&self, path: &[String]) -> Result<Value, String> {
        match path.first().map(String::as_str) {
            Some("inputs") => ritual::descend(&self.inputs, &path[1..], path),
            Some("stages") => {
                let Some(id) = path.get(1) else {
                    return Ok(Value::Object(self.stages.clone()));
                };
                let stage = self
                    .stages
                    .get(id)
                    .ok_or_else(|| format!("`{}` has no field `{id}`", path.join(".")))?;
                ritual::descend(stage, &path[2..], path)
            }
            _ => Err(format!("unknown rite reference `{}`", path.join("."))),
        }
    }
}

impl Core {
    fn resolve_rite_inputs(
        def: &RiteDef,
        raw_args: &BTreeMap<String, String>,
    ) -> Result<Value, RpcErr> {
        // Reuse ritual::resolve_inputs via a thin synthetic Ritual shell carrying only `inputs`.
        let mut supplied = Map::new();
        for (k, v) in raw_args {
            let parsed = serde_json::from_str::<Value>(v).unwrap_or_else(|_| Value::String(v.clone()));
            supplied.insert(k.clone(), parsed);
        }
        let shell: Ritual = requests::decode_raw(json!({
            "ritual": def.rite,
            "inputs": def.inputs,
            "steps": [],
        }))?;
        ritual::resolve_inputs(&shell, &supplied).map_err(RpcErr::invalid)
    }

    fn no_rite_err_for(&self, id_or_name: &str, who: Option<&principal::PrincipalId>) -> RpcErr {
        let names: Vec<String> = match who {
            Some(w) => {
                let vis = self.sql_visibility(w, false);
                let (vis_clause, vis_params) = vis.principal_column_clause("starter", 1);
                let sql_q = format!(
                    "SELECT DISTINCT name FROM rites WHERE {vis_clause} \
                     UNION SELECT id FROM rites WHERE {vis_clause} ORDER BY 1"
                );
                let bind: Vec<rusqlite::types::Value> = vis_params
                    .into_iter()
                    .map(rusqlite::types::Value::Text)
                    .collect();
                let db = self.db.lock().unwrap();
                db.prepare(&sql_q)
                    .and_then(|mut st| {
                        let rows = st.query_map(rusqlite::params_from_iter(bind), |r| {
                            r.get::<_, String>(0)
                        })?;
                        rows.collect::<Result<Vec<_>, _>>()
                    })
                    .unwrap_or_default()
            }
            None => Vec::new(),
        };
        if let Some(near) = crate::util::did_you_mean(id_or_name, names.iter().map(String::as_str)) {
            return RpcErr::not_found(format!(
                "no rite (workflow) `{id_or_name}`; did you mean `{near}`?"
            ));
        }
        RpcErr::not_found(format!(
            "no rite (workflow) `{id_or_name}`; run `summonr rite list` to list them"
        ))
    }

    fn load_rite_row(&self, id: &str) -> Result<(RiteDef, Value, String, Option<String>), RpcErr> {
        let row: Option<(String, String, String, Option<String>)> = {
            let db = self.db.lock().unwrap();
            db.query_row(
                "SELECT def_json, inputs_json, status, starter FROM rites WHERE id=?1 OR name=?1 ORDER BY created DESC LIMIT 1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
        };
        let Some((def_s, inp_s, status, starter)) = row else {
            return Err(self.no_rite_err_for(id, principal::current_principal().as_ref()));
        };
        let def: RiteDef = serde_json::from_str(&def_s)
            .map_err(|e| RpcErr::storage(format!("damaged rite: {e}")))?;
        let inputs: Value = serde_json::from_str(&inp_s)
            .map_err(|e| RpcErr::storage(format!("damaged rite inputs: {e}")))?;
        Ok((def, inputs, status, starter))
    }
    fn record_rite_event(&self, rite: &str, kind: &str, detail: Value) {
        self.persisted(self.db.lock().unwrap().execute(
            "INSERT INTO rite_events (rite, ts, kind, detail_json) VALUES (?1, ?2, ?3, ?4)",
            params![rite, now_ms(), kind, detail.to_string()],
        ));
    }

    fn authorize_rite_def(
        &self,
        who: &principal::PrincipalId,
        def: &RiteDef,
    ) -> Result<(), RpcErr> {
        for st in &def.stages {
            self.authorize(who, &principal::Act::Run { ritual: &st.ritual })?;
            if let Some((_, _, stage_def)) = self.load_ritual(&st.ritual, st.version)? {
                self.authorize_run_tree(who, &stage_def)?;
            }
            if let Some(gate) = &st.gate {
                if gate.kind == GateKind::Touchstone {
                    if let Some(tr) = gate.ritual.as_deref() {
                        self.authorize(who, &principal::Act::Run { ritual: tr })?;
                        if let Some((_, _, ts_def)) = self.load_ritual(tr, gate.version)? {
                            self.authorize_run_tree(who, &ts_def)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn rite_rehearse(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: RiteStartArgs = requests::decode_raw(p)?;
        let text = self.read_host_file(&who, Path::new(&p.file))?;
        let mut def = rite::parse_rite_file(&text).map_err(RpcErr::invalid)?;
        self.authorize_rite_def(&who, &def)?;
        let plan = rite::prepare_and_validate_rite(&mut def, &self.resolver(), &self.cfg)
            .map_err(|es| RpcErr::invalid(es.join("; ")))?;
        let inputs = Self::resolve_rite_inputs(&def, &p.args)?;
        let hash = rite::rite_hash(&def);
        let stages: Vec<Value> = plan
            .order
            .iter()
            .map(|sid| {
                let st = def.stages.iter().find(|s| &s.id == sid).unwrap();
                let eff = plan.stage_effects.get(sid).cloned().unwrap_or_default();
                json!({
                    "id": st.id,
                    "ritual": st.ritual,
                    "version": st.version,
                    "hash": st.hash,
                    "after": st.after,
                    "assumes": st.assumes,
                    "gate": st.gate,
                    "effects": eff.iter().map(|e| json!({"step": e.step, "what": e.what, "effect": e.effect})).collect::<Vec<_>>(),
                })
            })
            .collect();
        Ok(json!({
            "rite": def.rite,
            "hash": hash,
            "inputs": inputs,
            "assumptions": def.assumptions,
            "stages": stages,
        }))
    }

    pub(super) fn rite_start(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let starter = principal::require_principal()?;
        let p: RiteStartArgs = requests::decode_raw(p)?;
        let text = self.read_host_file(&starter, Path::new(&p.file))?;
        let mut def = rite::parse_rite_file(&text).map_err(RpcErr::invalid)?;
        self.authorize_rite_def(&starter, &def)?;
        let _plan = rite::prepare_and_validate_rite(&mut def, &self.resolver(), &self.cfg)
            .map_err(|es| RpcErr::invalid(es.join("; ")))?;
        let inputs = Self::resolve_rite_inputs(&def, &p.args)?;
        let hash = rite::rite_hash(&def);
        let id = new_id("rite");
        let now = now_ms();
        let starter_str = starter.to_string();

        self.db.tx(|tx| {
            tx.execute(
                "INSERT INTO rites (id, name, hash, def_json, inputs_json, status, created, updated, starter)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?6, ?7)",
                params![
                    id,
                    def.rite,
                    hash,
                    serde_json::to_string(&def).unwrap_or_default(),
                    inputs.to_string(),
                    now,
                    starter_str
                ],
            )?;
            for a in &def.assumptions {
                tx.execute(
                    "INSERT INTO rite_assumptions (rite, id, statement, status, falsified_reason, updated)
                     VALUES (?1, ?2, ?3, 'held', NULL, ?4)",
                    params![id, a.id, a.statement, now],
                )?;
            }
            for s in &def.stages {
                tx.execute(
                    "INSERT INTO rite_stages (rite, stage, ritual, version, hash, status, summon_id, output_json, gate_status, petition_id, accepted, reopened_reason)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'pending', NULL, NULL, 'waiting', NULL, 0, NULL)",
                    params![id, s.id, s.ritual, s.version.unwrap_or(1), s.hash.as_deref().unwrap_or("")],
                )?;
            }
            tx.execute(
                "INSERT INTO rite_events (rite, ts, kind, detail_json) VALUES (?1, ?2, 'started', ?3)",
                params![id, now, json!({"name": def.rite, "hash": hash}).to_string()],
            )?;
            Ok(())
        })?;

        // Advance immediately up to the first gate or completion.
        self.rite_advance(json!({"rite": id}))
    }

    pub(super) fn rite_advance(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let advancer = principal::require_principal()?;
        let p: RiteIdArgs = requests::decode_raw(p)?;
        let id = self.resolve_rite_id_visible(&p.rite, &advancer)?;
        let (def, inputs, _, starter_raw) = self.load_rite_row(&id)?;
        let starter: Option<principal::PrincipalId> = match starter_raw.as_deref() {
            Some(raw) => Some(principal::PrincipalId::parse(raw).ok_or_else(|| {
                RpcErr::new(
                    "not_authorized",
                    4,
                    format!("rite `{id}` has unparseable starter `{raw}`"),
                )
            })?),
            None => None,
        };
        let order = rite::topo_order(&def.stages).map_err(RpcErr::invalid)?;

        let mut progressed = true;
        while progressed {
            progressed = false;
            // Snapshot current stage states and assumption states.
            let (stage_map, held_assumptions) = self.rite_snapshot(&id)?;
            for sid in &order {
                let st_decl = def.stages.iter().find(|s| &s.id == sid).unwrap();
                let st = &stage_map[sid];
                if st.status != "pending" && st.status != "reopened" {
                    continue;
                }
                // All upstream stages must be both completed AND accepted.
                let deps_ready = st_decl.after.iter().all(|dep| {
                    stage_map
                        .get(dep)
                        .is_some_and(|d| d.status == "completed" && d.accepted)
                });
                if !deps_ready {
                    continue;
                }
                // All assumed assumptions must be held.
                let assumes_ready = st_decl
                    .assumes
                    .iter()
                    .all(|a| held_assumptions.contains(a));
                if !assumes_ready {
                    continue;
                }

                // Render stage inputs from rite inputs + upstream accepted outputs.
                let mut stages_env = Map::new();
                for dep in rite::ancestors_of(&def.stages, sid) {
                    if let Some(d) = stage_map.get(&dep).filter(|d| d.status == "completed" && d.accepted) {
                        stages_env.insert(
                            dep,
                            json!({"output": d.output.clone().unwrap_or(Value::Null)}),
                        );
                    }
                }
                let env = RiteEnv {
                    data_bytes: self.cfg.data_bytes(),
                    inputs: inputs.clone(),
                    stages: stages_env,
                };
                // The fields are kept together, so they are rendered against
                // one budget.
                let mut budget = ritual::RenderBudget::new();
                let mut rendered_args = Map::new();
                let mut refused = None;
                for (k, v) in &st_decl.inputs {
                    match ritual::render_value_sharing(v, &env, &mut budget) {
                        Ok(rv) => {
                            rendered_args.insert(k.clone(), rv);
                        }
                        Err(why) => {
                            refused = Some(RpcErr::invalid(why));
                            break;
                        }
                    }
                }
                // The same inputs would be refused on every advance: the
                // stage fails, and the rite is not left active on it.
                if let Some(error) = refused {
                    self.persisted(self.db.lock().unwrap().execute(
                        "UPDATE rite_stages SET status='failed', gate_status='rejected', accepted=0 WHERE rite=?1 AND stage=?2",
                        params![id, sid],
                    ));
                    self.record_rite_event(
                        &id,
                        "stage_failed",
                        json!({"stage": sid, "error": error.message}),
                    );
                    self.refresh_rite_status(&id)?;
                    return Err(error);
                }

                self.persisted(self.db.lock().unwrap().execute(
                    "UPDATE rite_stages SET status='running', reopened_reason=NULL WHERE rite=?1 AND stage=?2",
                    params![id, sid],
                ));
                self.record_rite_event(&id, "stage_started", json!({"stage": sid, "ritual": st_decl.ritual}));

                // Run the pinned stage ritual through the normal summon executor,
                // recording `on_behalf` = `rites.starter` and authorizing both principals.
                let stage_spec = Spec {
                    target: st_decl.ritual.clone(),
                    version: st_decl.version,
                    expected_hash: st_decl.hash.clone(),
                    args: rendered_args,
                    cwd: "/".to_string(),
                    ..Default::default()
                };
                let started = match self.invoke_spec(stage_spec, None, starter.clone()) {
                    Ok(started) => started,
                    Err(error) => {
                        self.persisted(self.db.lock().unwrap().execute(
                            "UPDATE rite_stages SET status='failed', gate_status='rejected', accepted=0 WHERE rite=?1 AND stage=?2",
                            params![id, sid],
                        ));
                        self.record_rite_event(
                            &id,
                            "stage_failed",
                            json!({"stage": sid, "error": error.message}),
                        );
                        self.refresh_rite_status(&id)?;
                        return Err(error);
                    }
                };
                let summon_id = started["summon"].as_str().unwrap_or("").to_string();
                let ended = self.wait(json!({"summon": summon_id, "timeout_ms": 300_000}))?;
                let outcome = ended["outcome"].as_str().unwrap_or("failed");
                if outcome != "returned" {
                    // A stage that ends `held` fails like any other that did
                    // not return, and so does one that held a write and then
                    // failed. Its petitions end with it, in the one
                    // transaction that records the failure: none may apply a
                    // write for a stage recorded as failed, or sit beside
                    // the petition of a later run of the stage.
                    let reason = json!({"reason": format!("rite `{id}` stage `{sid}` failed: its run ended {outcome}")}).to_string();
                    let cancelled = self.db.tx(|tx| {
                        tx.execute(
                            "UPDATE rite_stages SET status='failed', summon_id=?3, gate_status='rejected', accepted=0 WHERE rite=?1 AND stage=?2",
                            params![id, sid, summon_id],
                        )?;
                        let pending: Vec<String> = tx
                            .prepare(
                                "WITH RECURSIVE tree(id) AS (SELECT id FROM summons WHERE id=?1 UNION ALL SELECT s.id FROM summons s JOIN tree t ON s.parent=t.id) \
                                 SELECT p.id FROM tree t CROSS JOIN petitions p ON p.summon=t.id \
                                 WHERE p.status='pending' AND p.effect NOT IN ('read','pure') ORDER BY p.created",
                            )?
                            .query_map(params![summon_id], |r| r.get::<_, String>(0))?
                            .collect::<Result<_, _>>()?;
                        let mut stale = Vec::new();
                        for pid in pending {
                            let changed = tx.execute(
                                "UPDATE petitions SET status='stale', decided=?2, result=?3 WHERE id=?1 AND status='pending'",
                                params![pid, now_ms(), reason],
                            )?;
                            if changed == 1 {
                                stale.push(pid);
                            }
                        }
                        Ok(stale)
                    })?;
                    for pid in &cancelled {
                        self.pin_table.remove(pid);
                    }
                    self.record_rite_event(
                        &id,
                        "stage_failed",
                        json!({"stage": sid, "summon": summon_id, "outcome": outcome, "stale_petitions": cancelled}),
                    );
                    continue;
                }

                let output = ended["result"].clone();
                // Record completion separately from acceptance!
                self.persisted(self.db.lock().unwrap().execute(
                    "UPDATE rite_stages SET status='completed', summon_id=?3, output_json=?4, accepted=0 WHERE rite=?1 AND stage=?2",
                    params![id, sid, summon_id, output.to_string()],
                ));
                self.record_rite_event(
                    &id,
                    "stage_completed",
                    json!({"stage": sid, "summon": summon_id}),
                );

                // Evaluate the stage's gate.
                match st_decl.gate.as_ref().map(|g| g.kind) {
                    None => {
                        self.persisted(self.db.lock().unwrap().execute(
                            "UPDATE rite_stages SET gate_status='accepted', accepted=1 WHERE rite=?1 AND stage=?2",
                            params![id, sid],
                        ));
                        self.record_rite_event(&id, "gate_accepted", json!({"stage": sid, "gate": "none"}));
                        progressed = true;
                    }
                    Some(GateKind::Owner) => {
                        let because = json!({
                            "rite": id,
                            "stage": sid,
                            "output": output,
                            "assumptions": st_decl.assumes,
                        });
                        let pid = self.propose(
                            &summon_id,
                            &st_decl.ritual,
                            sid,
                            "rite.gate",
                            "gate",
                            &json!({"rite": id, "stage": sid}),
                            None,
                            &[],
                            &because,
                            &[],
                            None,
                            false,
                            None,
                            None,
                            &[],
                        )?;
                        self.persisted(self.db.lock().unwrap().execute(
                            "UPDATE rite_stages SET gate_status='pending_owner', petition_id=?3, accepted=0 WHERE rite=?1 AND stage=?2",
                            params![id, sid, pid],
                        ));
                        self.record_rite_event(
                            &id,
                            "gate_held",
                            json!({"stage": sid, "petition": pid}),
                        );
                    }
                    Some(GateKind::Touchstone) => {
                        let gate = st_decl.gate.as_ref().unwrap();
                        let tr = gate.ritual.as_deref().unwrap_or("");
                        let mut ts_args = Map::new();
                        ts_args.insert("output".to_string(), output);
                        let ts_spec = Spec {
                            target: tr.to_string(),
                            version: gate.version,
                            expected_hash: gate.hash.clone(),
                            args: ts_args,
                            cwd: "/".to_string(),
                            ..Default::default()
                        };
                        let ts_start = self.invoke_spec(ts_spec, None, starter.clone())?;
                        let ts_id = ts_start["summon"].as_str().unwrap_or("").to_string();
                        let ts_end = self.wait(json!({"summon": ts_id, "timeout_ms": 60_000}))?;
                        let res = &ts_end["result"];
                        let explicit_pass = res.get("pass") == Some(&Value::Bool(true))
                            || res.get("ok") == Some(&Value::Bool(true));
                        let explicit_fail = res.get("pass") == Some(&Value::Bool(false))
                            || res.get("ok") == Some(&Value::Bool(false));
                        let ts_ok = ts_end["outcome"] == "returned"
                            && explicit_pass
                            && !explicit_fail;
                        if ts_ok {
                            self.persisted(self.db.lock().unwrap().execute(
                                "UPDATE rite_stages SET gate_status='accepted', accepted=1 WHERE rite=?1 AND stage=?2",
                                params![id, sid],
                            ));
                            self.record_rite_event(
                                &id,
                                "gate_accepted",
                                json!({"stage": sid, "gate": "touchstone", "summon": ts_id}),
                            );
                            progressed = true;
                        } else {
                            self.persisted(self.db.lock().unwrap().execute(
                                "UPDATE rite_stages SET gate_status='rejected', accepted=0 WHERE rite=?1 AND stage=?2",
                                params![id, sid],
                            ));
                            self.record_rite_event(
                                &id,
                                "gate_rejected",
                                json!({"stage": sid, "gate": "touchstone", "summon": ts_id, "result": ts_end["result"]}),
                            );
                        }
                    }
                    Some(GateKind::Assay) => {
                        let gate = st_decl.gate.as_ref().unwrap();
                        if let Some(ref starter_p) = starter {
                            if let Some((_, _, stage_def)) =
                                self.load_ritual(&st_decl.ritual, st_decl.version)?
                            {
                                self.authorize_run_tree(starter_p, &stage_def)?;
                            }
                        }
                        let assay_res = self.assay(json!({
                            "ritual": st_decl.ritual,
                            "version": st_decl.version,
                            "against": gate.against,
                            "cwd": "/",
                        }));
                        let accepted = assay_res.as_ref().is_ok_and(|v| {
                            v["drift"]["verdict"].as_str() == Some("within tolerance")
                                || v["baseline"].as_str() == Some("recorded")
                        });
                        if accepted {
                            self.persisted(self.db.lock().unwrap().execute(
                                "UPDATE rite_stages SET gate_status='accepted', accepted=1 WHERE rite=?1 AND stage=?2",
                                params![id, sid],
                            ));
                            self.record_rite_event(&id, "gate_accepted", json!({"stage": sid, "gate": "assay"}));
                            progressed = true;
                        } else {
                            self.persisted(self.db.lock().unwrap().execute(
                                "UPDATE rite_stages SET gate_status='rejected', accepted=0 WHERE rite=?1 AND stage=?2",
                                params![id, sid],
                            ));
                            self.record_rite_event(&id, "gate_rejected", json!({"stage": sid, "gate": "assay"}));
                        }
                    }
                }
            }
        }

        // Update overall rite status.
        self.refresh_rite_status(&id)?;
        self.rite_show_by_id(&id)
    }

    /// Called by `petition_decide_as` when the owner permits or denies a `rite.gate` petition.
    pub(super) fn decide_rite_gate(&self, pet: &Petition, permit: bool) -> Result<Value, RpcErr> {
        let rite_id = pet.arguments["rite"].as_str().unwrap_or("");
        let stage_id = pet.arguments["stage"].as_str().unwrap_or("");
        let now = now_ms();
        let (gate_status, accepted, pet_status) = if permit {
            ("accepted", 1i64, "applied")
        } else {
            ("rejected", 0i64, "denied")
        };
        let res_json = json!({"rite": rite_id, "stage": stage_id, "gate_status": gate_status});
        self.db.tx(|tx| {
            let n = tx.execute(
                "UPDATE petitions SET status=?2, decided=?3, result=?4 WHERE id=?1 AND status='pending'",
                params![pet.id, pet_status, now, res_json.to_string()],
            )?;
            if n != 1 {
                return Err(RpcErr::conflict(
                    "petition already claimed; nothing was decided",
                ));
            }
            let updated = tx.execute(
                "UPDATE rite_stages SET gate_status=?3, accepted=?4 WHERE rite=?1 AND stage=?2 AND gate_status='pending_owner' AND petition_id=?5",
                params![rite_id, stage_id, gate_status, accepted, pet.id],
            )?;
            if updated != 1 {
                return Err(RpcErr::conflict(
                    "rite stage gate does not match pending petition; nothing was decided",
                ));
            }
            Ok(())
        })?;
        self.pin_table.remove(&pet.id);
        self.record_rite_event(
            rite_id,
            if permit { "gate_accepted" } else { "gate_rejected" },
            json!({"stage": stage_id, "gate": "owner", "petition": pet.id}),
        );
        self.refresh_rite_status(rite_id)?;
        Ok(json!({
            "id": pet.id,
            "status": pet_status,
            "operation": pet.operation,
            "arguments": pet.arguments,
            "result": res_json,
        }))
    }

    pub(super) fn rite_falsify(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: AssumptionChangeArgs = requests::decode_raw(p)?;
        let id = self.resolve_rite_id_visible(&p.rite, &who)?;
        let (def, _, _, _) = self.load_rite_row(&id)?;
        if !def.assumptions.iter().any(|a| a.id == p.assumption) {
            return Err(RpcErr::not_found(format!(
                "rite `{id}` has no assumption `{}`",
                p.assumption
            )));
        }
        let reason = p
            .reason
            .unwrap_or_else(|| format!("assumption `{}` falsified", p.assumption));
        let affected = rite::affected_stages(&def, &p.assumption);
        let now = now_ms();
        let reopened = self.db.tx(|tx| {
            let mut reopened = Vec::new();
            tx.execute(
                "UPDATE rite_assumptions SET status='falsified', falsified_reason=?3, updated=?4 WHERE rite=?1 AND id=?2",
                params![id, p.assumption, reason, now],
            )?;
            for sid in &affected {
                let prev: Option<(String, Option<String>)> = tx
                    .query_row(
                        "SELECT status, petition_id FROM rite_stages WHERE rite=?1 AND stage=?2",
                        params![id, sid],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((prev_status, pet_id)) = prev {
                    if prev_status != "pending" {
                        tx.execute(
                            "UPDATE rite_stages SET status='reopened', gate_status='invalidated', accepted=0, reopened_reason=?3 WHERE rite=?1 AND stage=?2",
                            params![id, sid, reason],
                        )?;
                        reopened.push(sid.clone());
                    }
                    if let Some(pid) = pet_id {
                        tx.execute(
                            "UPDATE petitions SET status='cancelled', decided=?2, result=?3 WHERE id=?1 AND status='pending'",
                            params![pid, now, json!({"reason": reason}).to_string()],
                        )?;
                        self.pin_table.remove(&pid);
                    }
                }
            }
            tx.execute(
                "UPDATE rites SET status='reopened', updated=?2 WHERE id=?1",
                params![id, now],
            )?;
            Ok(reopened)
        })?;
        self.record_rite_event(
            &id,
            "assumption_falsified",
            json!({"assumption": p.assumption, "reason": reason, "reopened": reopened}),
        );
        Ok(json!({
            "rite": id,
            "assumption": p.assumption,
            "status": "falsified",
            "reason": reason,
            "reopened": reopened,
        }))
    }

    pub(super) fn rite_assert(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: AssumptionChangeArgs = requests::decode_raw(p)?;
        let id = self.resolve_rite_id_visible(&p.rite, &who)?;
        let now = now_ms();
        let n = self.db.lock().unwrap().execute(
            "UPDATE rite_assumptions SET status='held', falsified_reason=NULL, updated=?3 WHERE rite=?1 AND id=?2",
            params![id, p.assumption, now],
        )?;
        if n == 0 {
            return Err(RpcErr::not_found(format!(
                "rite `{id}` has no assumption `{}`",
                p.assumption
            )));
        }
        self.record_rite_event(
            &id,
            "assumption_asserted",
            json!({"assumption": p.assumption, "reason": p.reason}),
        );
        self.refresh_rite_status(&id)?;
        Ok(json!({
            "rite": id,
            "assumption": p.assumption,
            "status": "held",
        }))
    }

    fn resolve_rite_id_visible(
        &self,
        id_or_name: &str,
        who: &principal::PrincipalId,
    ) -> Result<String, RpcErr> {
        let vis = self.sql_visibility(who, false);
        let (vis_clause, vis_params) = vis.principal_column_clause("starter", 2);
        let sql_q = format!(
            "SELECT id FROM rites WHERE (id=?1 OR name=?1) AND ({vis_clause}) ORDER BY created DESC LIMIT 1"
        );
        let mut bind: Vec<rusqlite::types::Value> = Vec::with_capacity(1 + vis_params.len());
        bind.push(rusqlite::types::Value::Text(id_or_name.to_string()));
        bind.extend(vis_params.into_iter().map(rusqlite::types::Value::Text));
        let found: Option<String> = {
            let db = self.db.lock().unwrap();
            db.query_row(&sql_q, rusqlite::params_from_iter(bind), |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        };
        found.ok_or_else(|| self.no_rite_err_for(id_or_name, Some(who)))
    }

    pub(super) fn rite_list(&self) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let vis = self.sql_visibility(&who, false);
        let (vis_clause, vis_params) = vis.principal_column_clause("starter", 1);
        let sql_q = format!(
            "SELECT id, name, hash, status, created, updated FROM rites WHERE {vis_clause} ORDER BY created DESC"
        );
        let bind: Vec<rusqlite::types::Value> =
            vis_params.into_iter().map(rusqlite::types::Value::Text).collect();
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&sql_q)?;
        let items: Vec<Value> = st
            .query_map(rusqlite::params_from_iter(bind), |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "hash": r.get::<_, String>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "created": r.get::<_, i64>(4)?,
                    "updated": r.get::<_, i64>(5)?,
                }))
            })?
            .collect::<Result<_, _>>()?;
        Ok(Value::Array(items))
    }

    pub(super) fn rite_show(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: RiteIdArgs = requests::decode_raw(p)?;
        let id = self.resolve_rite_id_visible(&p.rite, &who)?;
        self.rite_show_by_id(&id)
    }

    fn rite_show_by_id(&self, id: &str) -> Result<Value, RpcErr> {
        let (def, inputs, status, _) = self.load_rite_row(id)?;
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(
            "SELECT stage, ritual, version, hash, status, summon_id, output_json, gate_status, petition_id, accepted, reopened_reason
             FROM rite_stages WHERE rite=?1",
        )?;
        let mut stages_by_id: BTreeMap<String, Value> = BTreeMap::new();
        let rows = st.query_map(params![id], |r| {
            let stage: String = r.get(0)?;
            let out_s: Option<String> = r.get(6)?;
            let output = out_s
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .unwrap_or(Value::Null);
            Ok((
                stage.clone(),
                json!({
                    "stage": stage,
                    "ritual": r.get::<_, String>(1)?,
                    "version": r.get::<_, u32>(2)?,
                    "hash": r.get::<_, String>(3)?,
                    "status": r.get::<_, String>(4)?,
                    "summon": r.get::<_, Option<String>>(5)?,
                    "output": output,
                    "gate_status": r.get::<_, String>(7)?,
                    "petition": r.get::<_, Option<String>>(8)?,
                    "accepted": r.get::<_, i64>(9)? != 0,
                    "reopened_reason": r.get::<_, Option<String>>(10)?,
                }),
            ))
        })?;
        for item in rows {
            let (k, v) = item?;
            stages_by_id.insert(k, v);
        }
        let ordered_stages: Vec<Value> = def
            .stages
            .iter()
            .filter_map(|s| stages_by_id.get(&s.id).cloned())
            .collect();

        let mut ast = db.prepare(
            "SELECT id, statement, status, falsified_reason, updated FROM rite_assumptions WHERE rite=?1 ORDER BY id",
        )?;
        let assumptions: Vec<Value> = ast
            .query_map(params![id], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "statement": r.get::<_, String>(1)?,
                    "status": r.get::<_, String>(2)?,
                    "reason": r.get::<_, Option<String>>(3)?,
                    "updated": r.get::<_, i64>(4)?,
                }))
            })?
            .collect::<Result<_, _>>()?;

        let mut view = json!({
            "id": id,
            "name": def.rite,
            "description": def.description,
            "status": status,
            "inputs": inputs,
            "assumptions": assumptions,
            "stages": ordered_stages,
        });
        if let Some(window) = def.window {
            view["window"] = json!(window);
        }
        Ok(view)
    }

    pub(super) fn rite_events(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: RiteIdArgs = requests::decode_raw(p)?;
        let id = self.resolve_rite_id_visible(&p.rite, &who)?;
        let db = self.db.lock().unwrap();
        let mut st =
            db.prepare("SELECT id, ts, kind, detail_json FROM rite_events WHERE rite=?1 ORDER BY id")?;
        let events: Vec<Value> = st
            .query_map(params![id], |r| {
                let d: String = r.get(3)?;
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "ts": r.get::<_, i64>(1)?,
                    "kind": r.get::<_, String>(2)?,
                    "detail": serde_json::from_str::<Value>(&d).unwrap_or(Value::Null),
                }))
            })?
            .collect::<Result<_, _>>()?;
        Ok(json!({"rite": id, "events": events}))
    }

    fn rite_snapshot(&self, id: &str) -> Result<(BTreeMap<String, StageRow>, BTreeSet<String>), RpcErr> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare("SELECT stage, status, output_json, accepted FROM rite_stages WHERE rite=?1")?;
        let mut map = BTreeMap::new();
        for row in st.query_map(params![id], |r| {
            let out_s: Option<String> = r.get(2)?;
            Ok(StageRow {
                stage: r.get(0)?,
                status: r.get(1)?,
                output: out_s.and_then(|s| serde_json::from_str(&s).ok()),
                accepted: r.get::<_, i64>(3)? != 0,
            })
        })? {
            let r = row?;
            map.insert(r.stage.clone(), r);
        }
        let mut ast = db.prepare("SELECT id FROM rite_assumptions WHERE rite=?1 AND status='held'")?;
        let held: BTreeSet<String> = ast
            .query_map(params![id], |r| r.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
        Ok((map, held))
    }

    fn refresh_rite_status(&self, id: &str) -> Result<(), RpcErr> {
        let (map, _) = self.rite_snapshot(id)?;
        let new_status = if map.values().all(|s| s.status == "completed" && s.accepted) {
            "accepted"
        } else if map.values().any(|s| s.status == "reopened") {
            "reopened"
        } else if map.values().any(|s| s.status == "failed") {
            "failed"
        } else {
            "active"
        };
        self.persisted(self.db.lock().unwrap().execute(
            "UPDATE rites SET status=?2, updated=?3 WHERE id=?1",
            params![id, new_status, now_ms()],
        ));
        Ok(())
    }
}

struct StageRow {
    stage: String,
    status: String,
    output: Option<Value>,
    accepted: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_core(dir: &std::path::Path) -> Arc<Core> {
        let paths = Paths {
            config: dir.join("config"),
            state: dir.join("state"),
            runtime: dir.join("run"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::create_dir_all(&paths.runtime).unwrap();
        Core::open(paths).unwrap()
    }

    #[test]
    fn refused_stage_invocation_does_not_leave_rite_running() {
        let home = crate::core::test_home::Home::new("{}");
        home.inscribe_def(json!({
            "ritual":"requires-text", "inputs":{"text":"string"},
            "steps":[{"id":"clean","operation":"data.trim","arguments":{"text":"${inputs.text}"}}]
        }), false);
        let file = home.path("refused.yaml");
        std::fs::write(&file, "rite: refused
stages:
  - id: stage
    ritual: requires-text
").unwrap();
        assert!(home.call("rite_start", json!({"file":file})).is_err());
        let record = home.call("rite_show", json!({"rite":"refused"})).unwrap();
        assert_eq!(record["stages"][0]["status"], "failed");
        assert_eq!(record["status"], "failed");
    }

    #[test]
    fn a_held_stage_fails_once_and_is_not_run_again() {
        let home = crate::core::test_home::Home::new("{}");
        let dir = home.root.join("held-stage");
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.to_string_lossy().to_string();
        home.inscribe_def(json!({
            "ritual":"held-write", "reagents":{"file":{"select":["write_text"]}},
            "requires":[{"reagent":"file","action":"write_text","on":{"root":root}}],
            "steps":[{"id":"w","operation":"file.write_text","hold":true,
                      "arguments":{"root":root,"path":"out.txt","text":"x"}}]
        }), false);
        home.grant_file_write("held-write", &root, None);
        let file = home.path("held.yaml");
        std::fs::write(&file, "rite: held
stages:
  - id: stage
    ritual: held-write
").unwrap();
        let started = home.call("rite_start", json!({"file":file})).unwrap();
        assert_eq!(started["stages"][0]["status"], "failed", "{started}");
        let pending = |h: &crate::core::test_home::Home| {
            h.call("petitions", json!({"status":"pending"})).unwrap().as_array().unwrap().len()
        };
        // The stage's petition ended with it: nothing is left to permit.
        assert_eq!(pending(&home), 0);
        let all = home.call("petitions", json!({"status":"all"})).unwrap();
        assert_eq!(all.as_array().unwrap().len(), 1, "{all}");
        assert_eq!(all[0]["status"], "stale", "{all}");
        let pid = all[0]["id"].as_str().unwrap().to_string();
        assert!(home.call("petition_decide", json!({"permit": true, "ids": [pid]})).is_err());
        // Advancing again neither reruns the stage nor files a second petition.
        for _ in 0..2 {
            let again = home.call("rite_advance", json!({"rite":"held"})).unwrap();
            assert_eq!(again["stages"][0]["status"], "failed", "{again}");
        }
        assert_eq!(pending(&home), 0);
        let events = home.call("rite_events", json!({"rite":"held"})).unwrap().to_string();
        assert_eq!(events.matches("stage_started").count(), 1, "{events}");
        assert!(events.contains("\"outcome\":\"held\""), "{events}");
        assert!(!dir.join("out.txt").exists());
    }

    #[test]
    fn a_stage_that_holds_a_write_and_then_fails_leaves_nothing_to_permit() {
        let home = crate::core::test_home::Home::new("{}");
        let dir = home.root.join("held-then-failed");
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.to_string_lossy().to_string();
        // The write is held, and then a later step fails the run: the stage
        // ends `failed`, not `held`, with a petition still waiting.
        home.inscribe_def(json!({
            "ritual":"held-then-bad", "reagents":{"file":{"select":["write_text"]}},
            "requires":[{"reagent":"file","action":"write_text","on":{"root":root}}],
            "steps":[{"id":"w","operation":"file.write_text","hold":true,
                      "arguments":{"root":root,"path":"out.txt","text":"x"}},
                     {"id":"bad","operation":"data.parse_json","arguments":{"text":"not json"}}]
        }), false);
        home.grant_file_write("held-then-bad", &root, None);
        let file = home.path("held-then-failed.yaml");
        std::fs::write(&file, "rite: held-then-failed
stages:
  - id: stage
    ritual: held-then-bad
").unwrap();
        let started = home.call("rite_start", json!({"file":file})).unwrap();
        assert_eq!(started["stages"][0]["status"], "failed", "{started}");
        let events = home.call("rite_events", json!({"rite":"held-then-failed"})).unwrap().to_string();
        assert!(!events.contains("\"outcome\":\"held\"") && !events.contains("\"outcome\":\"returned\""), "{events}");
        assert!(events.contains("\"outcome\":\"invalid\""), "{events}");
        // The petition the failed run left behind cannot be permitted.
        let all = home.call("petitions", json!({"status":"all"})).unwrap();
        assert_eq!(all.as_array().unwrap().len(), 1, "{all}");
        assert_eq!(all[0]["status"], "stale", "{all}");
        let pid = all[0]["id"].as_str().unwrap().to_string();
        assert!(events.contains(&format!("\"stale_petitions\":[\"{pid}\"]")), "{events}");
        assert!(home.call("petition_decide", json!({"permit": true, "ids": [pid]})).is_err());
        assert!(!dir.join("out.txt").exists());
        // Advancing neither reruns the stage nor files another petition.
        let again = home.call("rite_advance", json!({"rite":"held-then-failed"})).unwrap();
        assert_eq!(again["stages"][0]["status"], "failed", "{again}");
        let events = home.call("rite_events", json!({"rite":"held-then-failed"})).unwrap().to_string();
        assert_eq!(events.matches("stage_started").count(), 1, "{events}");
        assert_eq!(home.call("petitions", json!({"status":"all"})).unwrap().as_array().unwrap().len(), 1);
        assert!(!dir.join("out.txt").exists());
    }

    #[test]
    fn rite_resolves_transitive_stage_output() {
        let home = crate::core::test_home::Home::new("{}");
        home.inscribe_def(json!({
            "ritual":"echo-stage", "inputs":{"text":"string"},
            "steps":[{"id":"clean","operation":"data.trim","arguments":{"text":"${inputs.text}"}}],
            "return":{"text":"${steps.clean.output}"}
        }), false);
        let file = home.path("transitive.yaml");
        std::fs::write(&file, r#"
rite: transitive
stages:
  - id: a
    ritual: echo-stage
    inputs: {text: hello}
  - id: b
    ritual: echo-stage
    after: [a]
    inputs: {text: intermediate}
  - id: c
    ritual: echo-stage
    after: [b]
    inputs: {text: "${stages.a.output.text}"}
"#).unwrap();
        let result = home.call("rite_start", json!({"file":file})).unwrap();
        assert_eq!(result["stages"][2]["output"]["text"], "hello");
    }

    #[test]
    fn local_test_lab_rites_produce_receipts() {
        use std::process::Command;

        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join("examples/11-test-lab");
        let temp = crate::store::test_support::TempDir::new("summonr-test-lab");
        let home = temp.join("home");
        let setup = Command::new("python3")
            .arg("-B")
            .arg(example.join("prepare.py"))
            .arg(&home)
            .arg("--configure-only")
            .status()
            .unwrap();
        assert!(setup.success());
        let core = test_core(&home);
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        for (name, effect) in [
            ("court-probe", "write"),
            ("court-hearing", "write"),
            ("report-draft", "read"),
            ("report-verify", "write"),
        ] {
            core.dispatch("inscribe", json!({"path":example.join("rituals").join(format!("{name}.yaml"))})).unwrap();
            core.dispatch("grant", json!({"ritual":name,"scopes":[{"reagent":"cmd","select":[effect]}],"hold":"never"})).unwrap();
        }
        // The test-lab rituals invoke `python3` via `cmd.write`, which is
        // unboundable under RM1 and crosses the built-in inward cloister.
        core.dispatch("apert_open", json!({"cloister": "inner-authority"})).unwrap();
        for (rite, expected, count) in [
            ("flake-court", "order_sensitivity_on_both_revisions", 8),
            ("report-to-test", "verified_fix", 2),
        ] {
            let run = core.dispatch("rite_start", json!({"file":example.join(format!("{rite}.rite.yaml"))})).unwrap();
            let stages = run["stages"].as_array().unwrap();
            assert_eq!(stages[1]["output"]["verdict"], expected, "{run}");
            let receipt = home.join("receipt.json");
            std::fs::write(&receipt, json!({"ok":true,"data":run}).to_string()).unwrap();
            let export = Command::new("python3")
                .arg(example.join("receipt.py"))
                .stdin(std::fs::File::open(receipt).unwrap())
                .output()
                .unwrap();
            assert!(export.status.success(), "{}", String::from_utf8_lossy(&export.stderr));
            let lines = String::from_utf8(export.stdout).unwrap();
            assert_eq!(lines.lines().count(), count);
            for line in lines.lines() {
                let row: Value = serde_json::from_str(line).unwrap();
                assert_eq!(row["rite_id"], run["id"]);
                assert_eq!(row["verdict"], expected);
            }
            if rite == "report-to-test" {
                let patch = home.join("draft.patch");
                std::fs::write(&patch, stages[1]["output"]["patch"].as_str().unwrap()).unwrap();
                assert!(Command::new("git").args(["apply", "--check"]).arg(patch)
                    .current_dir(home.join("fixture")).status().unwrap().success());
            }
        }
        drop(core);
    }

    #[test]
    fn rite_gates_and_assumption_reopening() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let tmp = crate::store::test_support::TempDir::new("summonr-rite-test");
        std::fs::create_dir_all(&tmp).unwrap();
        let core = test_core(&tmp.join("home"));

        // Inscribe a pure stage ritual and a pure touchstone gate ritual.
        let stage_r = tmp.join("echo-stage.yaml");
        std::fs::write(
            &stage_r,
            "ritual: echo-stage\ninputs:\n  text: {type: string}\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s1\n    operation: data.trim\n    arguments: {text: \"${inputs.text}\"}\nreturn:\n  out: \"${steps.s1.output}\"\n",
        )
        .unwrap();
        core.inscribe(json!({"path": stage_r.to_str().unwrap()})).unwrap();

        let ts_r = tmp.join("check-ok.yaml");
        std::fs::write(
            &ts_r,
            "ritual: check-ok\ninputs:\n  output: {type: object}\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s1\n    operation: data.trim\n    arguments: {text: \"ok\"}\nreturn:\n  pass: true\n",
        )
        .unwrap();
        core.inscribe(json!({"path": ts_r.to_str().unwrap()})).unwrap();

        let rite_file = tmp.join("release.yaml");
        std::fs::write(
            &rite_file,
            r#"
rite: release-prep
window: {title: Release desk, by: release-team}
inputs:
  msg: {type: string}
assumptions:
  - id: base_ok
    statement: "base assumptions hold"
stages:
  - id: s1
    ritual: echo-stage
    inputs: {text: "${inputs.msg}"}
    assumes: [base_ok]
    gate:
      type: touchstone
      ritual: check-ok
  - id: s2
    ritual: echo-stage
    after: [s1]
    inputs: {text: "${stages.s1.output.out}"}
    gate:
      type: owner
  - id: s3
    ritual: echo-stage
    after: [s2]
    inputs: {text: "${stages.s2.output.out}"}
"#,
        )
        .unwrap();

        let started = core
            .rite_start(json!({"file": rite_file.to_str().unwrap(), "args": {"msg": "  hi  "}}))
            .unwrap();
        assert_eq!(started["window"]["title"], "Release desk");
        let rite_id = started["id"].as_str().unwrap().to_string();
        // s1 completed & accepted by touchstone; s2 completed & waiting on owner petition; s3 still pending.
        let stages = started["stages"].as_array().unwrap();
        assert_eq!(stages[0]["status"], "completed");
        assert_eq!(stages[0]["accepted"], true);
        assert_eq!(stages[1]["status"], "completed");
        assert_eq!(stages[1]["accepted"], false);
        assert_eq!(stages[1]["gate_status"], "pending_owner");
        assert_eq!(stages[2]["status"], "pending");

        // Owner permits the s2 gate petition -> s2 becomes accepted, then advance completes s3.
        let pid = stages[1]["petition"].as_str().unwrap().to_string();
        core.petition_decide(json!({"ids": [pid], "permit": true}))
            .unwrap();
        let after = core.rite_advance(json!({"rite": rite_id})).unwrap();
        assert_eq!(after["status"], "accepted");
        assert_eq!(after["stages"][2]["accepted"], true);

        // Falsifying `base_ok` reopens s1 AND transitive dependents s2, s3 without auto-running.
        let fals = core
            .rite_falsify(json!({"rite": rite_id, "assumption": "base_ok", "reason": "broken"}))
            .unwrap();
        assert_eq!(fals["reopened"].as_array().unwrap().len(), 3);
        let shown = core.rite_show(json!({"rite": rite_id})).unwrap();
        assert_eq!(shown["status"], "reopened");
        for st in shown["stages"].as_array().unwrap() {
            assert_eq!(st["status"], "reopened");
            assert_eq!(st["accepted"], false);
        }

        // Re-assert assumption and advance again -> s1 runs & passes touchstone, s2 holds at owner gate.
        core.rite_assert(json!({"rite": rite_id, "assumption": "base_ok"}))
            .unwrap();
        let resumed = core.rite_advance(json!({"rite": rite_id})).unwrap();
        assert_eq!(resumed["stages"][0]["accepted"], true);
        assert_eq!(resumed["stages"][1]["gate_status"], "pending_owner");
        assert_eq!(resumed["stages"][2]["status"], "reopened");
    }

    #[test]
    fn rite_gate_rejects_double_decision_and_decision_after_falsify() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let tmp = crate::store::test_support::TempDir::new("summonr-rite-gate-race");
        std::fs::create_dir_all(&tmp).unwrap();
        let core = test_core(&tmp.join("home"));

        let stage_r = tmp.join("echo-stage.yaml");
        std::fs::write(
            &stage_r,
            "ritual: echo-stage\ninputs:\n  text: {type: string}\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s1\n    operation: data.trim\n    arguments: {text: \"${inputs.text}\"}\nreturn:\n  out: \"${steps.s1.output}\"\n",
        )
        .unwrap();
        core.inscribe(json!({"path": stage_r.to_str().unwrap()})).unwrap();

        let rite_file = tmp.join("gated.yaml");
        std::fs::write(
            &rite_file,
            r#"
rite: gated-rite
inputs:
  msg: {type: string}
assumptions:
  - id: ok
    statement: "still valid"
stages:
  - id: s1
    ritual: echo-stage
    inputs: {text: "${inputs.msg}"}
    assumes: [ok]
    gate:
      type: owner
"#,
        )
        .unwrap();

        // Part A: two competing decisions on one owner gate (reproducing the TOCTOU race where
        // both callers read the pending petition before entering `decide_rite_gate`).
        let started = core
            .rite_start(json!({"file": rite_file.to_str().unwrap(), "args": {"msg": "a"}}))
            .unwrap();
        let rite_id = started["id"].as_str().unwrap().to_string();
        let pid = started["stages"][0]["petition"].as_str().unwrap().to_string();
        let pending_pet = core
            .petitions(&requests::Petitions { status: requests::PetitionFilter::Pending, summon: None })
            .unwrap()
            .into_iter()
            .find(|p| p.id == pid)
            .unwrap();

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let (c1, p1, b1) = (core.clone(), pending_pet.clone(), barrier.clone());
        let (c2, p2, b2) = (core.clone(), pending_pet.clone(), barrier.clone());
        let t1 = std::thread::spawn(move || {
            b1.wait();
            c1.decide_rite_gate(&p1, true)
        });
        let t2 = std::thread::spawn(move || {
            b2.wait();
            c2.decide_rite_gate(&p2, false)
        });
        let (r1, r2) = (t1.join().unwrap(), t2.join().unwrap());
        let (winner_permit, loser_err) = match (r1, r2) {
            (Ok(_), Err(e)) => (true, e),
            (Err(e), Ok(_)) => (false, e),
            (a, b) => panic!("expected exactly one success and one conflict: r1={a:?} r2={b:?}"),
        };
        assert_eq!(loser_err.code, "state_conflict", "{loser_err:?}");

        let (pet_status, gate_status, accepted, event_count): (String, String, i64, i64) = {
            let db = core.db.lock().unwrap();
            let ps: String = db
                .query_row("SELECT status FROM petitions WHERE id=?1", params![pid], |r| r.get(0))
                .unwrap();
            let (gs, acc): (String, i64) = db
                .query_row(
                    "SELECT gate_status, accepted FROM rite_stages WHERE rite=?1 AND stage='s1'",
                    params![rite_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let ec: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM rite_events WHERE rite=?1 AND kind IN ('gate_accepted', 'gate_rejected')",
                    params![rite_id],
                    |r| r.get(0),
                )
                .unwrap();
            (ps, gs, acc, ec)
        };
        assert_eq!(event_count, 1, "only one gate decision event may be recorded");
        if winner_permit {
            assert_eq!((pet_status.as_str(), gate_status.as_str(), accepted), ("applied", "accepted", 1));
        } else {
            assert_eq!((pet_status.as_str(), gate_status.as_str(), accepted), ("denied", "rejected", 0));
        }

        // Part B: a decision arriving after `rite_falsify` must conflict and leave stage invalidated.
        let started2 = core
            .rite_start(json!({"file": rite_file.to_str().unwrap(), "args": {"msg": "b"}}))
            .unwrap();
        let rite_id2 = started2["id"].as_str().unwrap().to_string();
        let pid2 = started2["stages"][0]["petition"].as_str().unwrap().to_string();
        let pending_pet2 = core
            .petitions(&requests::Petitions { status: requests::PetitionFilter::Pending, summon: None })
            .unwrap()
            .into_iter()
            .find(|p| p.id == pid2)
            .unwrap();

        core.rite_falsify(json!({"rite": rite_id2, "assumption": "ok", "reason": "changed"}))
            .unwrap();
        let after_falsify = core.decide_rite_gate(&pending_pet2, true).unwrap_err();
        assert_eq!(after_falsify.code, "state_conflict", "{after_falsify:?}");

        let (ps2, gs2, acc2, ec2): (String, String, i64, i64) = {
            let db = core.db.lock().unwrap();
            let ps: String = db
                .query_row("SELECT status FROM petitions WHERE id=?1", params![pid2], |r| r.get(0))
                .unwrap();
            let (gs, acc): (String, i64) = db
                .query_row(
                    "SELECT gate_status, accepted FROM rite_stages WHERE rite=?1 AND stage='s1'",
                    params![rite_id2],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let ec: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM rite_events WHERE rite=?1 AND kind IN ('gate_accepted', 'gate_rejected')",
                    params![rite_id2],
                    |r| r.get(0),
                )
                .unwrap();
            (ps, gs, acc, ec)
        };
        assert_eq!((ps2.as_str(), gs2.as_str(), acc2, ec2), ("cancelled", "invalidated", 0, 0));
        drop(core);
    }

    #[test]
    fn whet_r23_rites_touchstone_gate_auth_and_rehearse_stage_lookup() {
        let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let root = std::env::temp_dir().join(new_id("summonr-whet-r23-rites"));
        let paths = Paths {
            runtime: root.join("run"),
            state: root.join("state"),
            config: root.join("config"),
        };
        let core = Core::open(paths).unwrap();
        let r_a = root.join("r-a.yaml");
        let r_b = root.join("r-b.yaml");
        let ts_r = root.join("secret-ts.yaml");
        std::fs::write(
            &r_a,
            "ritual: r-a\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {a: 1}, right: {b: 2}}\nreturn: {ok: true}\n",
        )
        .unwrap();
        std::fs::write(
            &r_b,
            "ritual: r-b\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {a: 1}, right: {b: 2}}\nreturn: {ok: true}\n",
        )
        .unwrap();
        std::fs::write(
            &ts_r,
            "ritual: secret-ts\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {a: 1}, right: {b: 2}}\nreturn: {pass: true}\n",
        )
        .unwrap();
        core.dispatch("inscribe", json!({"path": r_a.to_str().unwrap()}))
            .unwrap();
        core.dispatch("inscribe", json!({"path": r_b.to_str().unwrap()}))
            .unwrap();
        core.dispatch("inscribe", json!({"path": ts_r.to_str().unwrap()}))
            .unwrap();

        // Kills foil-summonr-05fc7a68 (rites.rs:L177): rehearse stage lookup matches `&s.id == sid`.
        let rite_path = root.join("two-stage.rite.yaml");
        std::fs::write(
            &rite_path,
            "rite: two-stage\nstages:\n  - id: s0\n    ritual: r-a\n  - id: s1\n    ritual: r-b\n    after: [s0]\n",
        )
        .unwrap();
        let reh = core
            .rite_rehearse(json!({"file": rite_path.to_str().unwrap()}))
            .unwrap();
        let stages = reh["stages"].as_array().unwrap();
        assert_eq!(stages.len(), 2);
        assert_eq!(stages[0]["id"], "s0");
        assert_eq!(stages[0]["ritual"], "r-a");
        assert_eq!(stages[1]["id"], "s1");
        assert_eq!(stages[1]["ritual"], "r-b");

        // Kills foil-summonr-bc3c5244 (rites.rs:L150): authorize_rite_def checks touchstone gate ritual.
        core.dispatch("familiar_new", json!({"name": "limited-fam"}))
            .unwrap();
        core.dispatch(
            "familiar_allow",
            json!({"name": "limited-fam", "rituals": ["r-a"]}),
        )
        .unwrap();
        let ts_rite_yaml = "rite: ts-rite\nstages:\n  - id: s0\n    ritual: r-a\n    gate:\n      type: touchstone\n      ritual: secret-ts\n";
        let ts_def = rite::parse_rite_file(ts_rite_yaml).unwrap();
        let err = core
            .authorize_rite_def(
                &principal::PrincipalId::Familiar("limited-fam".into()),
                &ts_def,
            )
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "{err:?}");

        drop(core);
        let _ = std::fs::remove_dir_all(&root);
    }
}
