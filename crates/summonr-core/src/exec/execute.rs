//! Run entry point: executes the main steps, recovery and `finally`, and finishes the record.

use super::*;

impl Run {
    pub fn execute(&mut self) -> Finished {
        self.flow.returns = Arc::new(ritual::return_dependencies(&self.def));
        // Blocking work inside steps (commands, servers, model requests)
        // watches this run's cancel signal.
        let _cancel = crate::cancel::enter(self.cancel.clone());
        let mut scope = Scope {
            data_bytes: self.core.cfg.data_bytes(),
            inputs: self.inputs.clone(),
            frames: vec![Frame {
                control_tainted: self.control_tainted,
                abstain_control: self.abstain_control,
                partial_failure_control: self.partial_failure_control,
                secret_control: self.secret_control,
                ..Default::default()
            }],
            input_tainted: self.input_tainted.clone(),
            caller_abstained: self.caller_abstained,
            input_abstain: self.input_abstain.clone(),
            input_partial_failure: self.input_partial_failure.clone(),
            input_secret: self.input_secret.clone(),
            withheld_read: Default::default(),
        };
        for meter in &self.meters {
            if let Err(error) = meter.check_limits() {
                return self.finish_main(Err(error), &scope);
            }
        }
        if self.depth == 0 {
            match self.core.load_checkpoints(&self.id) {
                Ok(map) => {
                    let (steps, abstained, secret_steps) =
                        checkpointed_top_with_taint(&map, self.core.cfg.has_secret_roots());
                    // Fail closed on revive: restored model and child-ritual
                    // steps are conservatively marked model-tainted.
                    for (sid, rec) in &steps {
                        if matches!(rec.kind, StepKind::Model | StepKind::Ritual) {
                            scope.frames[0].model_tainted_steps.insert(sid.clone());
                        }
                    }
                    scope.frames[0].secret_tainted_steps.extend(secret_steps);
                    // An older checkpoint can say the frame abstained without
                    // a step record that does.
                    scope.frames[0].abstain_unrecorded = abstained
                        && !steps.iter().any(|(sid, r)| !sid.is_empty() && r.status == StepStatus::Abstained);
                    scope.frames[0].steps = steps;
                    scope.frames[0].abstained = abstained;
                }
                Err(e) => {
                    return Finished {
                        outcome: Outcome::Failed,
                        result: json!({}),
                        error: Some(e.message),
                    };
                }
            }
        }
        let (main_steps, ran) = match plan::compile(&self.def.steps) {
            Ok(steps) => {
                // Fail closed on revive: checkpoints carry no provenance, so
                // when this ritual could consult a model at all, every
                // restored step is treated as model-dependent.
                // Cleanup steps are checkpointed and restored like any
                // other, so what they could do counts as well.
                let cleanup = plan::compile(&self.def.finally).unwrap_or_default();
                // Nor do checkpoints keep what a restored step read from a
                // file: a held write of this run cannot say its evidence
                // still stands.
                // A step recorded as skipped was on a branch not taken: it
                // ran nothing, so it read nothing.
                let restored: BTreeSet<&str> = scope.frames[0]
                    .steps
                    .iter()
                    .filter(|(_, record)| record.status != StepStatus::Skipped)
                    .map(|(id, _)| id.as_str())
                    .collect();
                let cfg = &self.core.cfg;
                if restored_observed_files(cfg, &steps, &restored)
                    || restored_observed_files(cfg, &cleanup, &restored)
                {
                    self.read_evidence.lock().unwrap().lose();
                }
                if !scope.frames[0].steps.is_empty()
                    && (may_consult_model(&steps) || may_consult_model(&cleanup))
                {
                    let restored: Vec<String> = scope.frames[0].steps.keys().cloned().collect();
                    scope.frames[0].model_tainted_steps.extend(restored);
                    // So a resumed loop and later regions see that model
                    // work happened before this process took over.
                    self.mark_model_work();
                }
                // Likewise for the abstain mark: a checkpoint does not say
                // what depended on an abstention, so when this ritual could
                // abstain at all, every restored step does.
                if !scope.frames[0].steps.is_empty() && (may_abstain(&steps) || may_abstain(&cleanup)) {
                    let restored: Vec<String> = scope.frames[0].steps.keys().cloned().collect();
                    scope.frames[0].abstain_steps.extend(restored);
                    scope.frames[0].abstain_sticky = true;
                    self.mark_abstain_work();
                }
                // And for a partial failure: a checkpoint keeps a loop's own
                // counts but not what a nested loop or a child ritual
                // recorded, so when this ritual could have one at any depth,
                // every restored step is behind it.
                if !scope.frames[0].steps.is_empty()
                    && (may_have_continue_loop(&steps) || may_have_continue_loop(&cleanup))
                {
                    let restored: Vec<String> = scope.frames[0].steps.keys().cloned().collect();
                    scope.frames[0].partial_failure_steps.extend(restored);
                    scope.frames[0].partial_failure_sticky = true;
                    self.mark_partial_failure_work();
                }
                let ran = self.run_steps(&steps, &mut scope).and_then(|_| self.check_live());
                (Some(steps), ran)
            }
            Err(e) => (None, Err(Fail::Failed(e))),
        };
        self.body_abstained = scope.frames[0].abstained;
        self.body_abstain_marked = scope.frames[0].abstain_sticky;
        self.body_partial_failure_sticky = scope.frames[0].partial_failure_sticky;
        self.body_partial_failure = !scope.frames[0].partial_failure_steps.is_empty()
            || scope.frames[0].partial_failure_sticky
            || self.partial_failure_control
            || !self.input_partial_failure.is_empty();
        let body_ran = ran.is_ok();
        let fin = self.finish_main(ran, &scope);
        let ret_raw = Value::Object(
            self.def
                .ret
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
        // A return that reads a partial failure and can be refused (by the
        // output schema, or as text that must render) is a gate like an
        // assertion: a caller that goes on does so because it passed.
        // Only a loop's own counts, returned whole, cannot be refused.
        if scope.value_is_partial_failure(&ret_raw)
            && (self.def.output_schema.is_some() || return_can_be_refused(&ret_raw, &scope))
        {
            self.body_partial_failure_sticky = true;
            // And when it was refused, the body failed on it: cleanup is
            // behind it.
            if body_ran && fin.outcome == Outcome::Failed {
                self.mark_partial_failure_work();
                scope.frames[0].partial_failure_sticky = true;
            }
        }
        self.output_model_tainted = scope.is_control_tainted()
            || scope.value_is_model_tainted(&ret_raw)
            || (self.def.ret.is_empty()
                && scope
                    .frames
                    .iter()
                    .any(|f| !f.model_tainted_steps.is_empty()));
        self.output_secret_tainted = scope.is_secret_control()
            || scope.value_taint(&ret_raw).is_secret()
            || (self.def.ret.is_empty()
                && scope
                    .frames
                    .iter()
                    .any(|f| !f.secret_tainted_steps.is_empty()));
        let mut fin = fin;
        if self.def.forbid_hearsay && !fin.result.is_null() {
            let res = std::mem::take(&mut fin.result);
            fin.result = self.apply_forbid_hearsay("return", res);
        }
        if self.def.finally.is_empty() {
            return fin;
        }
        let fin = self.run_finally(fin, main_steps.as_deref(), &mut scope);
        // Cleanup can end the run too: what it depended on is what the
        // caller goes on because of.
        if scope.frames[0].partial_failure_sticky || scope.frames[0].partial_failure_control {
            self.body_partial_failure_sticky = true;
            self.body_partial_failure = true;
        }
        fin
    }

    /// Per-item accounting from any iteration, so a partial batch can never
    /// present itself as a complete one. Completed child rituals and model
    /// calls are kept too: they are the costly work, and a cheap later step
    /// running out must not throw them away.
    pub(super) fn partial(scope: &Scope) -> Map<String, Value> {
        let secret_ctrl = scope.is_secret_control();
        scope.frames[0]
            .steps
            .iter()
            .filter_map(|(k, v)| {
                let is_secret = secret_ctrl || scope.frames[0].secret_tainted_steps.contains(k);
                match v.kind {
                    StepKind::Each => Some((
                        k.clone(),
                        json!({
                            "items": if is_secret { Value::String(REDACTED_SENTINEL.into()) } else { v.output.clone() },
                            "counts": v.counts
                        }),
                    )),
                    StepKind::Ritual | StepKind::Model => Some((
                        k.clone(),
                        json!({
                            "status": v.status,
                            "output": if is_secret { Value::String(REDACTED_SENTINEL.into()) } else { v.output.clone() }
                        }),
                    )),
                    _ => None,
                }
            })
            .collect()
    }

    /// Enforce `forbid_hearsay: true` mechanically at 0 mana on a step,
    /// child ritual, fallback, or return output, emitting an explicit
    /// `hearsay.excluded` event with `E_HEARSAY_EXCLUDED` whenever unpinned
    /// prose claims or forged tallies are excluded/downgraded.
    pub(super) fn apply_forbid_hearsay(&self, site: &str, out: Value) -> Value {
        let mut wanted_ids = std::collections::HashSet::new();
        crate::chancery::collect_tally_ids_from_value(&out, 0, &mut wanted_ids);
        let receipts = self.core.collect_ledger_receipts_for_ids(&wanted_ids);
        let report = crate::chancery::enforce_forbid_hearsay(&out, &receipts);
        if report.excluded_count > 0 || !report.forged_tallies.is_empty() {
            self.emit(
                "hearsay.excluded",
                format!(
                    "{site}: excluded {} unpinned hearsay claim(s) ({})",
                    report.excluded_count,
                    crate::chancery::E_HEARSAY_EXCLUDED
                ),
                json!({
                    "step": site,
                    "marker": crate::chancery::E_HEARSAY_EXCLUDED,
                    "excluded_count": report.excluded_count,
                    "forged_tallies": report.forged_tallies,
                    "mana_spent": 0,
                }),
            );
        }
        report.value
    }

    pub(super) fn finish_main(&self, ran: Result<(), Fail>, scope: &Scope) -> Finished {
        let partial = Self::partial(scope);
        // An abstained run returns no data: `return` is not rendered and
        // `output_schema` is not applied. Callers key on the outcome.
        if scope.frames[0].abstained && matches!(ran, Ok(()) | Err(Fail::Withheld(_))) {
            return Finished {
                outcome: Outcome::Abstained,
                result: json!({"withheld": true}),
                error: None,
            };
        }
        match ran {
            Ok(()) => {
                let ret = Value::Object(
                    self.def
                        .ret
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                );
                let rendered = ritual::render_value(&ret, scope).and_then(|result| {
                    if let Some(schema) = &self.def.output_schema {
                        ritual::check_schema(schema, &result, "return")?;
                    }
                    Ok(result)
                });
                match rendered {
                    Ok(mut result) => {
                        // Top-level `return` is a public surface: redact any Secret-tainted
                        // field so plaintext secrets never leak into run records or MCP/CLI replies.
                        if self.depth == 0 {
                            if scope.is_secret_control() {
                                if let Some(obj) = result.as_object_mut() {
                                    for v in obj.values_mut() {
                                        *v = Value::String(REDACTED_SENTINEL.into());
                                    }
                                } else {
                                    result = Value::String(REDACTED_SENTINEL.into());
                                }
                            } else {
                                let (redacted, _) = scope.redact_value(&ret, &result);
                                result = redacted;
                            }
                        }
                        Finished {
                            outcome: Outcome::Returned,
                            result,
                            error: None,
                        }
                    }
                    Err(e) => {
                        if scope.take_withheld().is_some() {
                            // A withheld read: `finally` runs marked.
                            self.mark_abstain_work();
                        }
                        Finished {
                            outcome: Outcome::Failed,
                            result: json!({"partial": partial}),
                            error: Some(format!("return value: {e}")),
                        }
                    }
                }
            }
            Err(f) => Finished {
                outcome: f.outcome(),
                result: json!({"partial": partial}),
                error: Some(f.message()),
            },
        }
    }

    /// Run the ritual's `finally` steps once the main steps have ended,
    /// however they ended. Cleanup runs under its own limits: a cancel flag
    /// of its own (a stopped run still cleans up), `mana.cleanup_time`
    /// counted from now instead of what was left of `time`, a fresh
    /// allowance of tool calls and items, and only the model budget the main
    /// steps left. What it uses is added to the run's totals afterwards.
    /// A cleanup failure fails a run that returned; any other outcome is
    /// kept, and the cleanup's own outcome is in `finally_report`.
    pub(super) fn run_finally(&mut self, fin: Finished, main_steps: Option<&[Step]>, scope: &mut Scope) -> Finished {
        let started = Instant::now();
        let window = match self.def.mana.cleanup_time.as_deref().map(parse_duration).transpose() {
            Ok(ms) => ms.unwrap_or(DEFAULT_CLEANUP_MS).min(MAX_CLEANUP_MS),
            Err(e) => {
                self.finally_report = Some(json!({"status":"failed","error":format!("mana.cleanup_time: {e}")}));
                return Finished {
                    outcome: Outcome::Failed,
                    error: Some(format!("invalid cleanup time: {e}")),
                    result: fin.result,
                };
            }
        };
        let root = self.meters[0].clone();
        let remaining = |limit: fn(&Meter) -> Option<u64>, used: fn(&Meter) -> u64| {
            self.meters
                .iter()
                .filter_map(|m| limit(m).map(|l| l.saturating_sub(used(m))))
                .min()
        };
        let load = |a: &AtomicU64| a.load(Ordering::SeqCst);
        let start = (load(&root.requests), load(&root.tokens), load(&root.cost_microusd), load(&root.impure));
        let cleanup = Arc::new(Meter {
            limit_error: None,
            max_requests: remaining(|m| m.max_requests, |m| m.requests.load(Ordering::SeqCst)).map(|r| start.0 + r),
            max_tokens: remaining(|m| m.max_tokens, |m| m.tokens.load(Ordering::SeqCst)).map(|r| start.1 + r),
            max_cost_microusd: remaining(|m| m.max_cost_microusd, |m| m.cost_microusd.load(Ordering::SeqCst)).map(|r| start.2 + r),
            max_tool_calls: if self.pact_call {
                remaining(|m| m.max_tool_calls, |m| m.tool_calls.load(Ordering::SeqCst))
            } else {
                self.def.mana.tool_calls
            },
            max_items: self.def.mana.items,
            tool_calls: AtomicU64::new(0),
            items: AtomicU64::new(0),
            deadline: Some(started + Duration::from_millis(window)),
            requests: AtomicU64::new(start.0),
            tokens: AtomicU64::new(start.1),
            cost_microusd: AtomicU64::new(start.2),
            cost_known: AtomicBool::new(root.cost_known.load(Ordering::SeqCst)),
            impure: AtomicU64::new(start.3),
            spent_by: Mutex::default(),
            deadline_is_default: false,
        });
        let meters = std::mem::replace(&mut self.meters, vec![cleanup.clone()]);
        let cancel = std::mem::replace(&mut self.cancel, Arc::new(AtomicBool::new(false)));
        let finally_steps = plan::compile(&self.def.finally);
        let ran = {
            let _signal = crate::cancel::enter(self.cancel.clone());
            self.emit(
                "finally",
                format!("cleanup: {} step(s), {}s at most", self.def.finally.len(), window / 1000),
                json!({"main_outcome": fin.outcome, "cleanup_time_ms": window}),
            );
            // Anything that never ran reads as skipped, so a cleanup step can
            // test `steps.X.status` for a step the failure never reached.
            scope.frames.truncate(1);
            // After a main body that did not return, which steps ran and
            // which read as skipped may depend on a model. Cleanup is
            // model-dependent when the step that ended the body did
            // model-dependent work, or the body abstained (only a model
            // abstains). A deterministic failure after earlier model work
            // leaves cleanup unheld.
            let ended_on_model_work = self.model_work_count() != self.step_work_mark;
            if fin.outcome == Outcome::Abstained
                || (fin.outcome != Outcome::Returned && ended_on_model_work)
            {
                scope.frames[0].control_tainted = true;
            }
            if fin.outcome == Outcome::Abstained
                || (fin.outcome != Outcome::Returned && self.abstain_work_count() != self.abstain_step_mark)
            {
                scope.frames[0].abstain_control = true;
            }
            // And when the step that ended the body depended on a partial
            // failure.
            if fin.outcome != Outcome::Returned
                && self.partial_failure_work_count() != self.partial_failure_step_mark
            {
                scope.frames[0].partial_failure_control = true;
            }
            if let Some(main) = main_steps {
                let mut ids = Vec::new();
                main.iter().for_each(|s| frame_ids(s, &mut ids));
                for id in ids {
                    scope.frames[0].steps.entry(id).or_insert_with(|| {
                        StepRecord::new(StepStatus::Skipped, StepKind::Skipped, Value::Null)
                    });
                }
            }
            match &finally_steps {
                Ok(steps) => self.run_steps(steps, scope),
                Err(e) => Err(Fail::Failed(e.clone())),
            }
        };
        self.meters = meters;
        self.cancel = cancel;
        // Cleanup's usage belongs to the run and to every ancestor.
        let delta = |a: &AtomicU64, from: u64| a.load(Ordering::SeqCst).saturating_sub(from);
        let (dr, dt, dc) = (delta(&cleanup.requests, start.0), delta(&cleanup.tokens, start.1), delta(&cleanup.cost_microusd, start.2));
        for m in &self.meters {
            m.requests.fetch_add(dr, Ordering::SeqCst);
            m.tokens.fetch_add(dt, Ordering::SeqCst);
            m.cost_microusd.fetch_add(dc, Ordering::SeqCst);
            m.tool_calls.fetch_add(load(&cleanup.tool_calls), Ordering::SeqCst);
            m.items.fetch_add(load(&cleanup.items), Ordering::SeqCst);
            m.merge_spent(&cleanup);
            if !cleanup.cost_known.load(Ordering::SeqCst) {
                m.cost_known.store(false, Ordering::SeqCst);
            }
        }
        self.meters[0].impure.fetch_add(delta(&cleanup.impure, start.3), Ordering::SeqCst);
        if dr > 0 {
            self.persist_usage(true);
        }
        let mut finally_ids = Vec::new();
        if let Ok(steps) = &finally_steps {
            steps.iter().for_each(|s| frame_ids(s, &mut finally_ids));
        }
        let ran_ids: Vec<&String> = finally_ids
            .iter()
            .filter(|id| scope.frames[0].steps.get(*id).is_some_and(|r| r.status != StepStatus::Skipped))
            .collect();
        let (outcome, error) = match &ran {
            Ok(()) => (Outcome::Returned, None),
            Err(f) => (f.outcome(), Some(f.message())),
        };
        let report = json!({
            "outcome": outcome, "error": error, "ran": ran_ids,
            "ms": started.elapsed().as_millis() as u64,
        });
        self.emit(
            "finally.end",
            match &error {
                None => format!("cleanup returned: {} step(s) ran", ran_ids.len()),
                Some(e) => format!("cleanup {}: {e}", outcome.as_str()),
            },
            report.clone(),
        );
        self.finally_report = Some(report);
        match ran {
            Err(f) if fin.outcome == Outcome::Returned => Finished {
                outcome: f.outcome(),
                result: json!({"partial": Self::partial(scope), "return": fin.result}),
                error: Some(format!("finally: {}", f.message())),
            },
            _ => fin,
        }
    }

    /// Runs a step with its retries and fallback. A fallback that runs
    /// because model-dependent work failed is itself model-dependent: its
    /// frame is control-tainted, and so is the output it supplies.
    pub(super) fn run_with_recovery<F>(
        &mut self,
        sid: &str,
        retry: u32,
        fallback: &[Step],
        scope: &mut Scope,
        mut attempt: F,
    ) -> Result<Recovered, Fail>
    where
        F: FnMut(&mut Self, &mut Scope) -> Result<(Value, bool), Fail>,
    {
        let work_before = self.model_work_count();
        let abstain_before = self.abstain_work_count();
        let partial_before = self.partial_failure_work_count();
        for try_idx in 0..=retry {
            self.check_live()?;
            match attempt(self, scope).map_err(|f| scope.withheld_fail(f)) {
                Ok((output, abstained)) => {
                    return Ok(Recovered { output, abstained, model_tainted: false, abstain_marked: false, partial_failure: false, secret_tainted: false })
                }
                Err(f @ (Fail::Exhausted(_) | Fail::Cancelled | Fail::Denied(_) | Fail::Stale { .. } | Fail::Withheld(_))) => {
                    self.emit_light("step.error", format!("{sid}: {}", f.message()), json!({"step":sid}));
                    return Err(f);
                }
                Err(f @ (Fail::Failed(_) | Fail::Unverified(_) | Fail::Invalid(_))) => {
                    if try_idx < retry {
                        self.emit(
                            "step.retry",
                            format!("{sid}: attempt {} failed ({}); retrying", try_idx + 1, f.message()),
                            json!({"step": sid, "attempt": try_idx + 1}),
                        );
                        continue;
                    }
                    if !fallback.is_empty() {
                        self.emit(
                            "step.fallback",
                            format!("{sid}: running fallback after {}", f.message()),
                            json!({"step": sid}),
                        );
                        let failure_tainted = self.model_work_count() != work_before;
                        let failure_abstain = self.abstain_work_count() != abstain_before;
                        let failure_partial = self.partial_failure_work_count() != partial_before;
                        scope.frames.push(Frame {
                            control_tainted: failure_tainted,
                            abstain_control: failure_abstain,
                            partial_failure_control: failure_partial,
                            ..Default::default()
                        });
                        let ran = self.run_steps(fallback, scope);
                        let frame = scope.frames.pop().unwrap();
                        // Recorded where it happens: a fallback that
                        // abstains and then fails still abstained.
                        if frame.abstained {
                            let parent = scope.frames.last_mut().unwrap();
                            parent.note_abstained();
                            parent.abstain_unrecorded |= ran.is_err();
                        }
                        // What the fallback read decided whether it, and so
                        // the step, got through.
                        scope.frames.last_mut().unwrap().abstain_sticky |= frame.abstain_sticky;
                        scope.frames.last_mut().unwrap().partial_failure_sticky |= frame.partial_failure_sticky;
                        ran?;
                        let last_out = fallback
                            .last()
                            .and_then(|last| last.id())
                            .and_then(|id| frame.steps.get(id))
                            .map(|rec| rec.output.clone())
                            .unwrap_or(Value::Null);
                        return Ok(Recovered {
                            output: last_out,
                            abstained: frame.abstained,
                            model_tainted: failure_tainted || !frame.model_tainted_steps.is_empty(),
                            abstain_marked: failure_abstain || frame.abstained || frame.abstain_sticky || !frame.abstain_steps.is_empty(),
                            partial_failure: failure_partial || frame.partial_failure_sticky || !frame.partial_failure_steps.is_empty(),
                            secret_tainted: !frame.secret_tainted_steps.is_empty(),
                        });
                    }
                    self.emit_light("step.error", format!("{sid}: {}", f.message()), json!({"step":sid}));
                    return Err(f);
                }
            }
        }
        unreachable!()
    }

    pub(super) fn run_steps(&mut self, steps: &[Step], scope: &mut Scope) -> Result<(), Fail> {
        self.steps_nesting += 1;
        let outer = self.flow.clone();
        let ran = self.run_steps_nested(steps, scope);
        // What the block's conditions read stays a premise of whatever
        // follows the block: a failed assertion inside it would have
        // stopped the run.
        let gathered = std::mem::take(&mut self.flow.deps);
        self.flow = outer;
        if ran.is_ok() {
            self.flow.deps.extend(gathered);
        }
        self.steps_nesting -= 1;
        // A withheld read stops the frame, whatever error it surfaced as.
        ran.map_err(|f| {
            let f = scope.withheld_fail(f);
            if matches!(f, Fail::Withheld(_)) {
                self.mark_abstain_work();
            }
            f
        })
    }
}
