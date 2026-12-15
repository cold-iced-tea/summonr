//! Operations: one reagent call under authority, and holding it for approval.

use super::*;

impl Run {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn operation(
        &mut self,
        s: &plan::Operation,
        step_idx: usize,
        scope: &mut Scope,
        step_tainted: bool,
        step_abstain: bool,
        step_partial_failure: bool,
        step_secret: Taint,
    ) -> Result<(Value, Taint), Fail> {
        let op = s.operation.as_str();
        let sid = s.id.as_deref().unwrap_or(op);
        let fence_step = self.scoped_site(s.id.as_deref(), format_args!("#{step_idx}:{op}"));
        let (reagent, tool) = op
            .split_once('.')
            .ok_or_else(|| Fail::Failed(format!("bad operation `{op}`")))?;
        let object = |m: &BTreeMap<String, Value>| Value::Object(m.clone().into_iter().collect());
        let render = |v: Value, scope: &Scope| {
            ritual::render_value(&v, scope).map_err(|e| Fail::Failed(format!("{op}: {e}")))
        };
        let raw_args_full = object(&s.arguments);
        let mut raw_args = raw_args_full.clone();
        // A collection's body (map/fold arguments, filter predicate) is
        // evaluated per item, never rendered as text from the outer scope.
        let body_key = match op {
            "data.map" | "data.fold" => Some("arguments"),
            "data.filter" => Some("predicate"),
            _ => None,
        };
        let body = body_key.and_then(|k| raw_args.as_object_mut().unwrap().remove(k));
        let mut args = render(raw_args, scope)?;
        if let (Some(k), Some(body)) = (body_key, body) {
            args[k] = body;
        }
        let effect = reagent::tool_meta(Some(&self.core.cfg), reagent, tool)
            .map(|t| t.effect)
            .unwrap_or("unknown");
        if effect != "pure" {
            self.mark_impure();
        }
        reagent::check_job_effect(self.job_claim.is_some(), effect)?;
        // A write's forecast is read strictly before anything is dispatched
        // or held; a forecast the schema refuses fails the step (exit 2).
        let forecast = match &s.forecast {
            None => None,
            Some(_) if matches!(effect, "read" | "pure") => {
                return Err(Fail::Invalid(format!("step {sid}: `forecast` applies to writes")));
            }
            Some(raw) => Some(
                summonr_proto::efference::Forecast::from_value(&render(raw.clone(), scope)?)
                    .map_err(|e| Fail::Invalid(format!("step {sid} forecast: {e}")))?,
            ),
        };
        let grants = self.guard_reagent_rbac(sid, op, effect)?;
        if !matches!(effect, "read" | "pure") && scope.is_under_abstention() {
            return Err(Fail::Denied(
                "an abstained result cannot authorize a write in this scope".into(),
            ));
        }
        let (check, mut preview_check, mut verify_redacted) = match &s.verify {
            Some(v) => {
                let raw_v_args = object(&v.arguments);
                let raw_v_exp = object(&v.expect);
                let ren_v_args = render(raw_v_args.clone(), scope)?;
                let ren_v_exp = render(raw_v_exp.clone(), scope)?;
                let (mut p_args, mut red_a) = scope.redact_value(&raw_v_args, &ren_v_args);
                let (mut p_exp, mut red_e) = scope.redact_value(&raw_v_exp, &ren_v_exp);
                if scope.is_secret_control() {
                    p_args = Value::String(REDACTED_SENTINEL.into());
                    p_exp = Value::String(REDACTED_SENTINEL.into());
                    red_a = true;
                    red_e = true;
                }
                let real = reagent::Check {
                    observe: v.observe.clone(),
                    arguments: ren_v_args,
                    expect: ren_v_exp,
                };
                let preview = reagent::Check {
                    observe: v.observe.clone(),
                    arguments: p_args,
                    expect: p_exp,
                };
                (Some(real), Some(preview), red_a || red_e)
            }
            None => (None, None, false),
        };
        let step_hold = Self::eval_bool_flag(s.hold.as_ref(), scope, op, sid, "`hold`")?;

        // Under a pact, the caller may also have to approve this step, when
        // its condition (computed by this ritual) is true. It adds to the
        // step's own hold, never replaces it.
        let pact = self.core.pact_hold_for(&self.id, self.depth, sid);
        if let Some(when) = pact.as_ref().and_then(|(_, when)| when.as_ref()) {
            self.flow.value(when);
        }
        // The caller's condition is read like the step's own `hold`: if it
        // reads a partial failure, so does this step, and so does a fallback
        // entered because the condition could not be read.
        let step_partial_failure = step_partial_failure
            || pact
                .as_ref()
                .and_then(|(_, when)| when.as_ref())
                .is_some_and(|when| scope.value_is_partial_failure(when));
        if step_partial_failure {
            self.mark_partial_failure_work();
        }
        let caller_hold = Self::eval_bool_flag(
            pact.as_ref().and_then(|(_, when)| when.as_ref()),
            scope,
            op,
            sid,
            "the pact's caller hold",
        )?;
        let is_write = !matches!(effect, "read" | "pure");
        // Two-level IFC (H1 + R1): classify against the resolved `(root, path)` target,
        // including ancestor-of-secret-root for directory-wide ops (`list`/`walk`),
        // and classify `verify.observe` reads identically so secret observe targets taint the step.
        let observe_secret = check.as_ref().is_some_and(|c| {
            c.observe.starts_with("file.")
                && c.arguments["root"].as_str().is_some_and(|r| {
                    let dir_op = matches!(c.observe.as_str(), "file.list" | "file.walk");
                    self.core
                        .cfg
                        .file_path_classification(r, c.arguments["path"].as_str(), dir_op)
                        == summonr_proto::config::Classification::Secret
                })
        });
        if observe_secret {
            verify_redacted = true;
            if let Some(ref mut pc) = preview_check {
                pc.arguments = Value::String(REDACTED_SENTINEL.into());
                pc.expect = Value::String(REDACTED_SENTINEL.into());
            }
        }
        let op_secret = {
            let read_secret = if effect == "read" && reagent == "file" {
                let dir_op = matches!(tool, "list" | "walk");
                let target_class = args["root"]
                    .as_str()
                    .map(|r| {
                        self.core
                            .cfg
                            .file_path_classification(r, args["path"].as_str(), dir_op)
                    })
                    .unwrap_or(summonr_proto::config::Classification::Public);
                if target_class == summonr_proto::config::Classification::Secret {
                    Taint::Secret
                } else {
                    Taint::Public
                }
            } else {
                Taint::Public
            };
            let obs_taint = if observe_secret { Taint::Secret } else { Taint::Public };
            step_secret.join(read_secret).join(obs_taint)
        };
        // Flow rule: a `Secret`-tainted value flowing into a `Public`-classified write target
        // fails closed (`Fail::Denied`, exit 4) unless explicit `declassify` is granted.
        if is_write && step_secret.is_secret() {
            let allowed = if reagent == "file" {
                args["root"].as_str().is_some_and(|root| {
                    let rel = args["path"].as_str();
                    self.core.cfg.file_path_classification(root, rel, false)
                        == summonr_proto::config::Classification::Secret
                        || self.core.cfg.file_path_allows_declassify(root, rel)
                })
            } else {
                false
            };
            if !allowed {
                return Err(Fail::Denied(format!(
                    "IFC violation: secret-tainted data cannot flow into public write target `{op}` without explicit declassification"
                )));
            }
        }
        let (mut preview_args, mut any_redacted) = scope.redact_value(&raw_args_full, &args);
        if scope.is_secret_control() {
            if let Some(obj) = preview_args.as_object_mut() {
                for (k, v) in obj.iter_mut() {
                    if !matches!(k.as_str(), "root" | "path") {
                        *v = Value::String(REDACTED_SENTINEL.into());
                        any_redacted = true;
                    }
                }
            }
        }
        let simulated_io = self.io.simulates(op, Some(&self.core.cfg));
        // Pitch #7 Simulation-Isolation Firewall: reject any live write carrying
        // `@foil`, `sim=true`, or `foil_id` fail-closed before hold or dispatch.
        if is_write
            && !simulated_io
            && crate::inoculation::detect_foil_marker_value(&args, 0)
                .or_else(|| crate::inoculation::detect_foil_marker_str(&self.id))
                .or_else(|| crate::inoculation::detect_foil_marker_str(&self.root_ritual))
                .or_else(|| crate::inoculation::detect_foil_marker_str(op))
                .is_some()
        {
            return Err(Fail::Denied(format!(
                "{}: simulation foil marker refused in live write `{op}`",
                crate::inoculation::E_FOIL_IN_LIVE_PATH
            )));
        }
        let (floor_seen, floor_denied_in_sim) = if is_write {
            let probe_auth = self.authority(&grants);
            match reagent::floor_for(self.core.cfg.mail_root.as_deref(), op, &args, &probe_auth) {
                Ok(seen) => (seen, false),
                // Under simulated/draft IO, let the IO layer produce its own
                // refusal (e.g. draft-drill refusal) when no grant covers the op.
                Err(Fail::Denied(_)) if simulated_io => (reagent::FloorSeen::default(), true),
                Err(e) => return Err(e),
            }
        } else {
            (reagent::FloorSeen::default(), false)
        };
        if is_write && !floor_denied_in_sim && s.open_target && !floor_seen.allows_open_target() {
            return Err(Fail::Denied(
                "this grant doesn't let a model choose the target; set targets open on the grant"
                    .into(),
            ));
        }
        // Fail closed: a write whose floor probe recorded no covering grant
        // (`!any`) is held rather than treated as `never`. A `model` floor
        // holds whenever runtime provenance indicates model dependency.
        let floor_hold = is_write
            && !floor_denied_in_sim
            && (floor_seen.hold == crate::ritual::Floor::Always
                || (floor_seen.hold == crate::ritual::Floor::Model && step_tainted)
                || !floor_seen.any);
        // A write that depends on an abstention is held for the owner. No
        // grant floor turns this off, `never` included.
        let unknown_hold = is_write && !floor_denied_in_sim && step_abstain;
        // A write that depends on an `on_failure: continue` loop that recorded
        // item failures is held for the owner so partial failures never
        // silently overwrite a clean status unheld.
        let partial_failure_hold = is_write && !floor_denied_in_sim && step_partial_failure;
        // Enforced CPG taint-flow & blast-radius abjuration wards (outside the
        // model, in Rust). No grant floor (including `never`) can turn these off.
        let (taint_ward_hold, blast_radius_ward_hold) = if is_write && !floor_denied_in_sim {
            evaluate_abjuration_wards(
                &self.core.cfg.petitions.abjuration_wards,
                op,
                &args,
                step_tainted,
            )
        } else {
            (false, false)
        };
        // Pitch #6: Any inward write targeting a protected `cloister` path outside
        // an open, non-expired `apert` window escalates deterministically to
        // `Outcome::Held` (`held_by: "cloister_apert"`) and queues a batched `offering`.
        let cloister_crossing = if is_write && !floor_denied_in_sim {
            self.core.check_cloister_apert_hold(op, &args)
        } else {
            None
        };
        let cloister_apert_hold = cloister_crossing.is_some();
        // `efference.mode: escalate`: a flagged or unknown residual earlier in
        // this run tree holds every later write for the owner.
        let efference_escalation = if is_write && !floor_denied_in_sim && !simulated_io {
            self.core.efference_escalation(&self.root_id)
        } else {
            None
        };
        let efference_hold = efference_escalation.is_some();
        let mut held_by: Vec<&'static str> = Vec::new();
        if floor_hold {
            held_by.push("floor");
        }
        if unknown_hold {
            held_by.push("unknown");
        }
        if partial_failure_hold {
            held_by.push("partial_failure");
        }
        if taint_ward_hold {
            held_by.push("taint_ward");
        }
        if blast_radius_ward_hold {
            held_by.push("blast_radius_ward");
        }
        if cloister_apert_hold {
            held_by.push("cloister_apert");
        }
        if efference_hold {
            held_by.push("efference");
        }
        if step_hold {
            held_by.push("step");
        }
        if caller_hold {
            held_by.push("pact_caller");
        }
        let callee_hold = step_hold
            || floor_hold
            || unknown_hold
            || partial_failure_hold
            || taint_ward_hold
            || blast_radius_ward_hold
            || cloister_apert_hold
            || efference_hold;
        let tag = pact
            .filter(|_| callee_hold || caller_hold)
            .map(|(tag, _)| (tag, callee_hold, caller_hold));
        let hold = callee_hold || caller_hold;
        // A simulated run never files a petition: the held write is
        // authorized and recorded as simulated, with `would_hold`.
        let would_hold = hold && simulated_io;
        if hold && !would_hold {
            let held_res = self.hold_operation(
                s,
                sid,
                op,
                effect,
                &args,
                &preview_args,
                any_redacted,
                check.as_ref(),
                preview_check.as_ref(),
                verify_redacted,
                &grants,
                tag.as_ref().map(|(t, callee, caller)| (t, *callee, *caller)),
                &held_by,
                forecast.as_ref(),
                efference_escalation.as_ref(),
                scope,
            )?;
            if let Some((cloisters, target_paths)) = cloister_crossing {
                if let Some(pid) = held_res["petition"].as_str() {
                    self.core
                        .queue_cloister_offering(pid, op, cloisters, target_paths);
                }
            }
            return Ok((held_res, op_secret));
        }

        // Mana prices inference and contact with the world: a pure
        // operation (and every item a `data.map`/`filter`/`fold` handles)
        // spends no tool calls and no items, only time. A verification is
        // an observation, so it still counts.
        let pure = effect == "pure";
        let calls = u64::from(!pure) + u64::from(check.is_some());
        if calls > 0 {
            self.admit_tools(calls, &fence_step)?;
        }
        let on_item = || {
            // Checked before every value, so a long collection stops within
            // one value's work of its deadline, and says where.
            self.check_live().map_err(|f| match f {
                Fail::Exhausted(m) => Fail::Exhausted(format!("{m} in step {sid}")),
                other => other,
            })?;
            if !pure {
                self.admit_item(&fence_step)?;
            }
            Ok(())
        };
        let live_floor = std::sync::Mutex::new(reagent::FloorSeen {
            refuse_always: is_write && !hold && !simulated_io,
            refuse_model: is_write && !hold && !simulated_io && step_tainted,
            ..reagent::FloorSeen::default()
        });
        let auth = Authority {
            on_item: Some(&on_item),
            floor: if is_write && !hold && !simulated_io {
                Some(&live_floor)
            } else {
                None
            },
            ..self.authority(&grants)
        };
        self.check_live()?;
        let fence_key = if is_write && !simulated_io {
            reagent::authorize(self.core.cfg.mail_root.as_deref(), op, &args, &auth)?;
            self.check_live()?;
            self.charge_price(sid, op, &args)?;
            match self
                .core
                .fence_acquire(&self.root_id, &fence_step, op, effect, &args)
                .map_err(|e| Fail::Failed(e.message))?
            {
                crate::core::FenceAcquire::Cached { output, evidence } => {
                    let safe_evidence = if op_secret.is_secret() {
                        redact_evidence(evidence)
                    } else {
                        evidence
                    };
                    self.emit(
                        "op.fenced",
                        format!("{op} {sid} → cached (already applied)"),
                        json!({"step": sid, "operation": op, "state": "cached", "evidence": safe_evidence}),
                    );
                    scope
                        .frames
                        .last_mut()
                        .unwrap()
                        .effects
                        .push(EffectRecord::Applied {
                            step: sid.into(),
                            operation: op.into(),
                            evidence: safe_evidence,
                        });
                    return Ok((output, op_secret));
                }
                crate::core::FenceAcquire::Blocked { reason } => {
                    self.emit(
                        "op.fenced",
                        format!("{op} {sid} blocked: {reason}"),
                        json!({"step": sid, "operation": op, "state": "blocked", "reason": reason}),
                    );
                    return Err(Fail::Denied(reason));
                }
                crate::core::FenceAcquire::Proceed { fence_key } => Some(fence_key),
            }
        } else {
            // A pure step draws on no price and no pool.
            if !pure && self.core.cfg.operation_cost(op, &args).is_some() {
                reagent::authorize(self.core.cfg.mail_root.as_deref(), op, &args, &auth)?;
                self.charge_price(sid, op, &args)?;
            }
            None
        };
        // A pure step has nothing to fence or reconcile, so it needs no
        // intent record ahead of its result.
        if !pure {
            self.emit(
                "op.intent",
                format!("{sid}: dispatch {op}"),
                json!({"step":sid,"operation":op,"arguments":preview_args,"effect":effect,"fence_key":fence_key}),
            );
        }
        // Seal the forecast before dispatch; the residual after the write is
        // computed against this sealed copy only.
        let efference_state = match forecast {
            Some(f) if is_write && !simulated_io => {
                self.core.seal_forecast(&self.id, &self.root_ritual, sid, op, &f);
                Some(crate::core::efference::ForecastState::Sealed(f))
            }
            None if is_write && !simulated_io => Some(crate::core::efference::ForecastState::None),
            _ => None,
        };
        let performed = reagent::perform(
            self.core.cfg.mail_root.as_deref(),
            op,
            &args,
            check.as_ref(),
            &auth,
            &self.io.as_ref(),
        );
        if let Some(state) = efference_state {
            let site = crate::core::efference::EfferenceSite {
                summon: &self.id,
                root: &self.root_id,
                ritual: &self.root_ritual,
                step: sid,
                operation: op,
                petition: None,
            };
            if let Some(report) = self.core.efference_after(&site, state, &args) {
                self.emit(
                    "efference",
                    format!("{op} {sid}: efference {}", report["efference"].as_str().unwrap_or("unknown")),
                    report,
                );
            }
        }
        match performed {
            Ok((out, evidence)) => self
                .record_operation_ok(
                    sid, op, tool, effect, &args, &preview_args, op_secret, check.as_ref(), would_hold,
                    fence_key.as_deref(), out, evidence, scope,
                )
                .map(|v| (v, op_secret)),
            Err(f) => {
                let safe_f = match f {
                    Fail::Unverified(_) if op_secret.is_secret() => {
                        Fail::Unverified(format!("step {sid} verification failed ({REDACTED_SENTINEL})"))
                    }
                    other => other,
                };
                self.record_operation_err(
                    sid, op, effect, &preview_args, fence_key.as_deref(), safe_f, scope,
                )
                .map(|v| (v, op_secret))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn hold_operation(
        &mut self,
        s: &plan::Operation,
        sid: &str,
        op: &str,
        effect: &str,
        args: &Value,
        preview_args: &Value,
        any_redacted: bool,
        check: Option<&reagent::Check>,
        preview_check: Option<&reagent::Check>,
        verify_redacted: bool,
        grants: &[Grant],
        tag: Option<(&crate::core::pacts::PactTag, bool, bool)>,
        held_by: &[&str],
        forecast: Option<&summonr_proto::efference::Forecast>,
        efference_escalation: Option<&Value>,
        scope: &mut Scope,
    ) -> Result<Value, Fail> {
        let auth = self.authority(grants);
        let deadline = auth.deadline;
        reagent::authorize(self.core.cfg.mail_root.as_deref(), op, args, &auth)?;
        self.check_live()?;
        self.charge_price(sid, op, args)?;
        let digest = reagent::target_digest_with_config(
            self.core.cfg.mail_root.as_deref(),
            Some(&self.core.cfg),
            op,
            args,
            deadline,
        )
        .map_err(|e| match e {
            Fail::Exhausted(_) | Fail::Cancelled => e,
            other => Fail::Failed(format!(
                "{op} was not held: cannot record the current state of its target ({})",
                other.message()
            )),
        })?;
        let unbound = digest.is_none();
        // Neither is the ritual's choice, so neither needs `unbound: true`.
        let floor_held = held_by.contains(&"floor")
            || held_by.contains(&"unknown")
            || held_by.contains(&"partial_failure")
            || held_by.contains(&"taint_ward")
            || held_by.contains(&"blast_radius_ward")
            || held_by.contains(&"cloister_apert")
            || held_by.contains(&"efference");
        if unbound && !s.unbound && !floor_held {
            return Err(Fail::Invalid(format!(
                "step {sid} hold: `{op}` has no target binding. Explicitly set `unbound: true` to allow an unbound petition."
            )));
        }
        self.check_live()?;
        let secret_ctrl = scope.is_secret_control();
        let mut because = Map::new();
        for frame in &scope.frames {
            for (k, v) in &frame.steps {
                if v.kind.produces_result() {
                    let val = if secret_ctrl || frame.secret_tainted_steps.contains(k) {
                        Value::String(REDACTED_SENTINEL.into())
                    } else {
                        v.output.clone()
                    };
                    because.insert(k.clone(), val);
                }
            }
        }
        let selection: Vec<String> = self.selected.lock().unwrap().iter().cloned().collect();
        let (evidence_pins, pin_fds) = self.read_evidence.lock().unwrap().snapshot_with_fds(
            &self.flow,
            held_by.iter().any(|cause| {
                matches!(*cause, "unknown" | "partial_failure" | "cloister_apert")
            }),
        );
        let encoded_sealed =
            serde_json::to_string(&evidence_pins).map_err(|e| Fail::Failed(e.to_string()))?;
        let mut any_secret_evidence = false;
        let mut public_evidence_pins = BTreeMap::new();
        for (ev_path, pin) in &evidence_pins {
            if self.core.cfg.path_is_secret(ev_path) {
                any_secret_evidence = true;
                public_evidence_pins.insert(
                    ev_path.clone(),
                    json!({
                        "redacted": true,
                        "sha256": REDACTED_SENTINEL,
                        "expected": REDACTED_SENTINEL,
                        "first": REDACTED_SENTINEL,
                        "stale": pin["stale"],
                        "unpinned": pin["unpinned"],
                    }),
                );
            } else {
                public_evidence_pins.insert(ev_path.clone(), pin.clone());
            }
        }
        let encoded_public = serde_json::to_string(&public_evidence_pins)
            .map_err(|e| Fail::Failed(e.to_string()))?;
        let target_is_secret = op.starts_with("file.")
            && args["root"].as_str().is_some_and(|r| {
                self.core
                    .cfg
                    .file_path_classification(r, args["path"].as_str(), false)
                    == summonr_proto::config::Classification::Secret
            });
        let (public_digest, sealed_digest) = match digest.as_deref() {
            Some(d) if target_is_secret && d != "missing" => (Some(REDACTED_SENTINEL), Some(d)),
            other => (other, None),
        };
        // A held write's forecast is sealed now, before the owner decides,
        // and stored with its arguments so the approval digest covers it.
        let (stored_preview, stored_sealed, forecast_digest) = match forecast {
            Some(f) => {
                let sealed = self.core.seal_forecast(&self.id, &self.root_ritual, sid, op, f);
                let digest = sealed["digest"].clone();
                let with = |v: &Value| {
                    let mut v = v.clone();
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert(crate::core::efference::SEALED_KEY.into(), sealed.clone());
                    }
                    v
                };
                (with(preview_args), any_redacted.then(|| with(args)), Some(digest))
            }
            None => (preview_args.clone(), any_redacted.then(|| args.clone()), None),
        };
        let pid = self
            .core
            .propose_with_evidence_and_sealed(
                &self.id,
                &self.root_ritual,
                sid,
                op,
                effect,
                &stored_preview,
                stored_sealed.as_ref(),
                if verify_redacted { preview_check } else { check },
                if verify_redacted { check } else { None },
                &selection,
                &Value::Object(because),
                grants,
                public_digest,
                sealed_digest,
                s.unbound,
                tag,
                s.petition_ttl,
                held_by,
                Some(&encoded_public),
                any_secret_evidence.then_some(encoded_sealed.as_str()),
            )
            .map_err(|e| Fail::Failed(e.message))?;
        self.core.pin_table.insert(&pid, pin_fds);

        let mut held_data = json!({"step": sid, "petition": pid, "operation": op, "arguments": preview_args, "state": "held", "unbound": unbound, "held_by": held_by});
        if !evidence_pins.is_empty() {
            held_data["evidence_pins"] = json!(evidence_pins.len());
        }
        if let Some(d) = forecast_digest {
            held_data["forecast_digest"] = d;
        }
        if let Some(e) = efference_escalation {
            // What the owner is shown: the surprise that held this write.
            held_data["efference"] = json!({
                "efference": e["efference"],
                "step": e["step"],
                "forecast_digest": e["forecast_digest"],
                "surprise": e["surprise"],
                "reason": e["reason"],
            });
        }
        self.emit(
            "held",
            format!("{op} {} held as petition {pid}", brief(preview_args)),
            held_data,
        );
        scope
            .frames
            .last_mut()
            .unwrap()
            .effects
            .push(EffectRecord::Held {
                step: sid.into(),
                operation: op.into(),
                petition: pid.clone(),
            });
        Ok(json!({"held": true, "petition": pid}))
    }
}
