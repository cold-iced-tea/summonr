//! Step dispatch: runs each step kind in order, prices operations, and evaluates data switches.

use super::*;

impl Run {
    pub(super) fn run_steps_nested(&mut self, steps: &[Step], scope: &mut Scope) -> Result<(), Fail> {
        let mut parent = self.flow.clone();
        for (step_idx, s) in steps.iter().enumerate() {
            self.flow = parent.enter(s);
            if self.steps_nesting == 1 {
                self.step_work_mark = self.model_work_count();
                self.abstain_step_mark = self.abstain_work_count();
                self.partial_failure_step_mark = self.partial_failure_work_count();
            }
            self.check_live()?;
            let id = s.id().cloned().unwrap_or_default();
            let top_level = self.depth == 0 && scope.frames.len() == 1;
            let impure_before = self.impure_count();
            if top_level && !id.is_empty() && scope.frames[0].steps.contains_key(&id) {
                // A restored read happened in an earlier run, so this run's
                // issue key for its handle is re-issued; only a step that
                // is statically a sight read and whose output came from that live
                // read (never a fallback, which may be a model's) earns one.
                if let Step::Operation(op) = s {
                    if op.operation == "sight.read_image" && scope.frames[0].steps[&id].direct {
                        let auth = Authority {
                            deadline: None,
                            ..self.authority(&self.grants)
                        };
                        reagent::adopt(&op.operation, &scope.frames[0].steps[&id].output, &auth);
                    }
                }
                continue;
            }
            match s {
                Step::Operation(s) if s.operation == "data.switch" => {
                    let mut direct = false;
                    let mut switch_tainted = scope.is_control_tainted();
                    let mut switch_abstain = scope.is_abstain_control();
                    let mut switch_partial_failure = scope.is_partial_failure_control();
                    let mut switch_secret = if scope.is_secret_control() { Taint::Secret } else { Taint::Public };
                    let Recovered {
                        output: out,
                        abstained,
                        model_tainted: fallback_tainted,
                        abstain_marked: fallback_abstain,
                        partial_failure: fallback_pf,
                        secret_tainted: fallback_secret,
                    } = self.run_with_recovery(
                        s.id.as_deref().unwrap_or(&s.operation),
                        s.retry,
                        &s.fallback,
                        scope,
                        |this, sc| {
                            if switch_tainted {
                                this.mark_model_work();
                            }
                            if switch_abstain {
                                this.mark_abstain_work();
                            }
                            let ran = this.run_data_switch(
                                s,
                                sc,
                                &mut switch_tainted,
                                &mut switch_abstain,
                                &mut switch_partial_failure,
                                &mut switch_secret,
                            );
                            // Known only once the cases have been read.
                            if switch_partial_failure {
                                this.mark_partial_failure_work();
                            }
                            let v = ran?;
                            direct = true;
                            Ok((v, false))
                        },
                    )?;
                    if abstained {
                        self.mark_abstain_work();
                    }
                    let frame = scope.frames.last_mut().unwrap();
                    if abstained {
                        frame.note_step_abstained(&id);
                    }
                    if (switch_tainted || fallback_tainted) && !id.is_empty() {
                        frame.model_tainted_steps.insert(id.clone());
                    }
                    if (switch_abstain || fallback_abstain || abstained) && !id.is_empty() {
                        frame.abstain_steps.insert(id.clone());
                    }
                    if (switch_partial_failure || fallback_pf) && !id.is_empty() {
                        frame.partial_failure_steps.insert(id.clone());
                    }
                    if (switch_secret.is_secret() || fallback_secret) && !id.is_empty() {
                        frame.secret_tainted_steps.insert(id.clone());
                    }
                    frame.abstain_sticky |= switch_abstain || fallback_abstain;
                    frame.partial_failure_sticky |= switch_partial_failure || fallback_pf;
                    let mut rec = if abstained {
                        StepRecord::new(StepStatus::Abstained, StepKind::Pure, Value::Null)
                    } else {
                        StepRecord::new(StepStatus::Returned, StepKind::Pure, out)
                    };
                    rec.direct = direct && !abstained;
                    frame.steps.insert(id, rec);
                }
                Step::Operation(s) => {
                    let mut direct = false;
                    let raw_args = Value::Object(s.arguments.clone().into_iter().collect());
                    let verify_tainted = s.verify.as_ref().is_some_and(|v| {
                        v.arguments
                            .values()
                            .chain(v.expect.values())
                            .any(|raw| scope.value_is_model_tainted(raw))
                    });
                    let step_tainted = scope.is_control_tainted()
                        || scope.value_is_model_tainted(&raw_args)
                        || verify_tainted;
                    let step_abstain = scope.is_abstain_control()
                        || scope.value_is_abstain_marked(&raw_args)
                        || s.hold.as_ref().is_some_and(|raw| scope.value_is_abstain_marked(raw))
                        || s.verify.as_ref().is_some_and(|v| {
                            v.arguments
                                .values()
                                .chain(v.expect.values())
                                .any(|raw| scope.value_is_abstain_marked(raw))
                        });
                    let step_partial_failure = scope.is_partial_failure_control()
                        || scope.value_is_partial_failure(&raw_args)
                        || s.hold.as_ref().is_some_and(|raw| scope.value_is_partial_failure(raw))
                        || s.verify.as_ref().is_some_and(|v| {
                            v.arguments
                                .values()
                                .chain(v.expect.values())
                                .any(|raw| scope.value_is_partial_failure(raw))
                        });
                    let step_secret = {
                        let base = if scope.is_secret_control() {
                            Taint::Secret
                        } else {
                            scope.value_taint(&raw_args)
                        };
                        let hold_taint = s
                            .hold
                            .as_ref()
                            .map(|raw| scope.value_taint(raw))
                            .unwrap_or(Taint::Public);
                        let verify_taint = s
                            .verify
                            .as_ref()
                            .map(|v| {
                                v.arguments
                                    .values()
                                    .chain(v.expect.values())
                                    .fold(Taint::Public, |acc, raw| acc.join(scope.value_taint(raw)))
                            })
                            .unwrap_or(Taint::Public);
                        base.join(hold_taint).join(verify_taint)
                    };
                    let mut produced_secret = step_secret;
                    let partial_before = self.partial_failure_work_count();
                    let Recovered { output: out, abstained, model_tainted: fallback_tainted, abstain_marked: fallback_abstain, partial_failure: fallback_pf, secret_tainted: fallback_secret } = self.run_with_recovery(
                        s.id.as_deref().unwrap_or(&s.operation),
                        s.retry,
                        &s.fallback,
                        scope,
                        |this, sc| {
                            if step_tainted {
                                this.mark_model_work();
                            }
                            if step_abstain {
                                this.mark_abstain_work();
                            }
                            if step_partial_failure {
                                this.mark_partial_failure_work();
                            }
                            let (v, op_secret) = this.operation(s, step_idx, sc, step_tainted, step_abstain, step_partial_failure, step_secret)?;
                            produced_secret = produced_secret.join(op_secret);
                            direct = true;
                            Ok((v, false))
                        },
                    )?;
                    let kind = if s.operation.starts_with("data.") {
                        StepKind::Pure
                    } else {
                        StepKind::Operation
                    };
                    if abstained {
                        self.mark_abstain_work();
                    }
                    let frame = scope.frames.last_mut().unwrap();
                    if abstained {
                        frame.note_step_abstained(&id);
                    }
                    if (step_tainted || fallback_tainted) && !id.is_empty() {
                        frame.model_tainted_steps.insert(id.clone());
                    }
                    if (step_abstain || fallback_abstain || abstained) && !id.is_empty() {
                        frame.abstain_steps.insert(id.clone());
                    }
                    // The step may have learnt of a partial failure while it
                    // ran (a pact's caller-hold condition is read there).
                    let learnt_pf = self.partial_failure_work_count() != partial_before;
                    let frame = scope.frames.last_mut().unwrap();
                    if (step_partial_failure || fallback_pf || learnt_pf) && !id.is_empty() {
                        frame.partial_failure_steps.insert(id.clone());
                    }
                    if (produced_secret.is_secret() || fallback_secret) && !id.is_empty() {
                        frame.secret_tainted_steps.insert(id.clone());
                    }
                    frame.abstain_sticky |= step_abstain || fallback_abstain;
                    frame.partial_failure_sticky |= step_partial_failure || fallback_pf || learnt_pf;
                    let out = if !abstained && (self.def.forbid_hearsay || s.forbid_hearsay) {
                        self.apply_forbid_hearsay(&id, out)
                    } else {
                        out
                    };
                    let mut rec = if abstained {
                        // Its output came from a fallback that abstained.
                        StepRecord::new(StepStatus::Abstained, kind, Value::Null)
                    } else {
                        StepRecord::new(StepStatus::Returned, kind, out)
                    };
                    rec.direct = direct && !abstained;
                    frame.steps.insert(id, rec);
                }
                Step::Model(s) => {
                    // What the model is shown: a prompt built from something
                    // that depends on an abstention carries the mark.
                    let model_val = serde_json::to_value(&s.model).unwrap_or(Value::Null);
                    let step_abstain = scope.is_abstain_control()
                        || scope.value_is_abstain_marked(&model_val)
                        || s.model.abstain_if.as_deref().and_then(|c| ritual::parse_expr(c).ok()).is_some_and(|c| scope.expr_is_abstain_marked(&c));
                    let step_partial_failure = scope.is_partial_failure_control()
                        || scope.value_is_partial_failure(&model_val)
                        || s.model.abstain_if.as_deref().and_then(|c| ritual::parse_expr(c).ok()).is_some_and(|c| scope.expr_is_partial_failure(&c));
                    let step_secret = scope.is_secret_control()
                        || scope.value_taint(&model_val).is_secret()
                        || s.model
                            .abstain_if
                            .as_deref()
                            .and_then(|c| ritual::parse_expr(c).ok())
                            .is_some_and(|c| scope.expr_taint(&c).is_secret());
                    let Recovered { output: out, abstained, abstain_marked: fallback_abstain, partial_failure: fallback_pf, secret_tainted: fallback_secret, .. } = self.run_with_recovery(
                        s.id.as_deref().unwrap_or("model"),
                        s.retry,
                        &s.fallback,
                        scope,
                        |this, sc| {
                            if step_abstain {
                                this.mark_abstain_work();
                            }
                            if step_partial_failure {
                                this.mark_partial_failure_work();
                            }
                            this.model(s, sc, step_secret)
                        },
                    )?;
                    if abstained {
                        self.mark_abstain_work();
                    }
                    let frame = scope.frames.last_mut().unwrap();
                    if abstained {
                        frame.note_step_abstained(&id);
                    }
                    if !id.is_empty() {
                        frame.model_tainted_steps.insert(id.clone());
                        if step_abstain || fallback_abstain || abstained {
                            frame.abstain_steps.insert(id.clone());
                        }
                        if step_partial_failure || fallback_pf {
                            frame.partial_failure_steps.insert(id.clone());
                        }
                        if step_secret || fallback_secret {
                            frame.secret_tainted_steps.insert(id.clone());
                        }
                    }
                    frame.abstain_sticky |= step_abstain || fallback_abstain;
                    frame.partial_failure_sticky |= step_partial_failure || fallback_pf;
                    let out = if !abstained && (self.def.forbid_hearsay || s.forbid_hearsay) {
                        self.apply_forbid_hearsay(&id, out)
                    } else {
                        out
                    };
                    frame.steps.insert(id, abstainable_record(abstained, StepKind::Model, out));
                }
                Step::Ritual(s) => {
                    let work_before = self.model_work_count();
                    let abstain_before = self.abstain_work_count();
                    let marked_call = s.arguments.values().any(|raw| scope.value_is_abstain_marked(raw));
                    let called = self.child(s, step_idx, scope);
                    // A child that did abstain-dependent work, whatever it
                    // ended as, or that was called from marked control or
                    // with a marked argument (which `child` counts).
                    if self.abstain_work_count() != abstain_before && !id.is_empty() {
                        scope.frames.last_mut().unwrap().abstain_steps.insert(id.clone());
                    }
                    scope.frames.last_mut().unwrap().abstain_sticky |= marked_call;
                    scope.frames.last_mut().unwrap().partial_failure_sticky |=
                        s.arguments.values().any(|raw| scope.value_is_partial_failure(raw));
                    let (out, abstained, child_tainted, child_secret) = called?;
                    // A child that consulted a model depends on it in its
                    // status too (it may have abstained), whatever it returned.
                    let child_tainted = child_tainted || self.model_work_count() != work_before;
                    let ctrl_tainted = scope.is_control_tainted();
                    let ctrl_secret = scope.is_secret_control();
                    let frame = scope.frames.last_mut().unwrap();
                    if abstained {
                        frame.note_step_abstained(&id);
                    }
                    if (child_tainted || ctrl_tainted) && !id.is_empty() {
                        frame.model_tainted_steps.insert(id.clone());
                    }
                    if (child_secret || ctrl_secret) && !id.is_empty() {
                        frame.secret_tainted_steps.insert(id.clone());
                    }
                    let out = if !abstained && (self.def.forbid_hearsay || s.forbid_hearsay) {
                        self.apply_forbid_hearsay(&id, out)
                    } else {
                        out
                    };
                    frame.steps.insert(id, abstainable_record(abstained, StepKind::Ritual, out));
                }
                Step::Each(s) => self.each(s, step_idx, scope)?,
                Step::If(s) => {
                    let cond_tainted = scope.expr_is_model_tainted(&s.condition);
                    if cond_tainted {
                        // Before evaluating: the condition can also fail on
                        // a model value.
                        self.mark_model_work();
                    }
                    let mut cond_abstain = scope.expr_is_abstain_marked(&s.condition);
                    if cond_abstain {
                        self.mark_abstain_work();
                    }
                    // Before it is read: a condition that cannot be read
                    // fails the frame on what it depended on.
                    if scope.expr_is_partial_failure(&s.condition) {
                        self.mark_partial_failure_work();
                    }
                    let truth = ritual::eval_truth(&s.condition, scope, self.core.cfg.data_bytes())
                        .map_err(Fail::Failed)?;
                    if truth == ritual::Truth::Unknown {
                        // It read withheld output, whatever the marks say.
                        cond_abstain = true;
                        self.mark_abstain_work();
                    }
                    let (selected, run): (&str, &[Step]) = match (truth, &s.unknown) {
                        (ritual::Truth::True, _) => ("then", &s.then),
                        (ritual::Truth::False, _) => ("else", &s.otherwise),
                        (ritual::Truth::Unknown, Some(branch)) => ("unknown", branch),
                        // Neither branch may run on a condition that was
                        // not decided: the frame stops here.
                        // An assertion that cannot be decided does not pass.
                        (ritual::Truth::Unknown, None) if is_desugared_assert(s) => {
                            return Err(Fail::Invalid(format!(
                                "assertion `{}` could not be decided: it reads output that an abstention withheld",
                                s.condition_source
                            )));
                        }
                        (ritual::Truth::Unknown, None) => {
                            return Err(Fail::Withheld(format!(
                                "`{}` is unknown: it reads output that an abstention withheld, and this `if` has no `unknown:` branch",
                                s.condition_source
                            )));
                        }
                    };
                    self.emit_light(
                        &format!("branch.{selected}"),
                        format!("{} = {}; {selected} selected", s.condition_source, truth.as_str()),
                        json!({"step": s.id.as_ref().unwrap_or(&s.condition_source), "taken": truth.as_str()}),
                    );
                    for (name, skip) in [("then", Some(&s.then)), ("else", Some(&s.otherwise)), ("unknown", s.unknown.as_ref())] {
                        if let (true, Some(skip)) = (name != selected, skip) {
                            mark_skipped(skip, &mut scope.frames.last_mut().unwrap().steps);
                        }
                    }
                    if cond_tainted {
                        // Which branch ran, and so every step record in
                        // either branch (a skipped step's status as much as
                        // a taken step's output), depends on the model.
                        let mut ids = Vec::new();
                        s.then.iter().chain(&s.otherwise).chain(s.unknown.iter().flatten()).for_each(|st| frame_ids(st, &mut ids));
                        scope.frames.last_mut().unwrap().model_tainted_steps.extend(ids);
                    }
                    if cond_abstain {
                        let mut ids = Vec::new();
                        s.then.iter().chain(&s.otherwise).chain(s.unknown.iter().flatten()).for_each(|st| frame_ids(st, &mut ids));
                        scope.frames.last_mut().unwrap().abstain_steps.extend(ids);
                    }
                    // In the `unknown:` branch of a condition that read
                    // every step which abstained in this frame, a write is
                    // held for the owner instead of denied.
                    let reads_every_abstention = selected == "unknown" && !scope.frames.last().unwrap().abstain_unrecorded && {
                        let mut refs = Vec::new();
                        ritual::expr_refs(&s.condition, &mut refs);
                        scope.frames.last().unwrap().steps.iter().filter(|(_, r)| r.status == StepStatus::Abstained).all(|(sid, _)| {
                            refs.iter().any(|p| p.first().map(String::as_str) == Some("steps") && p.get(1) == Some(sid))
                        })
                    };
                    let cond_partial_failure = scope.expr_is_partial_failure(&s.condition);
                    let cond_secret = scope.expr_taint(&s.condition).is_secret();
                    if cond_secret {
                        let mut ids = Vec::new();
                        s.then.iter().chain(&s.otherwise).chain(s.unknown.iter().flatten()).for_each(|st| frame_ids(st, &mut ids));
                        scope.frames.last_mut().unwrap().secret_tainted_steps.extend(ids);
                    }
                    if cond_partial_failure {
                        self.mark_partial_failure_work();
                        let mut ids = Vec::new();
                        s.then.iter().chain(&s.otherwise).chain(s.unknown.iter().flatten()).for_each(|st| frame_ids(st, &mut ids));
                        scope.frames.last_mut().unwrap().partial_failure_steps.extend(ids);
                    }
                    let frame = scope.frames.last_mut().unwrap();
                    let (prev_taint, prev_abstain, prev_unknown, prev_pf, prev_secret) = (
                        frame.control_tainted,
                        frame.abstain_control,
                        frame.unknown_branch,
                        frame.partial_failure_control,
                        frame.secret_control,
                    );
                    frame.control_tainted |= cond_tainted;
                    frame.abstain_control |= cond_abstain;
                    frame.unknown_branch |= reads_every_abstention;
                    frame.partial_failure_control |= cond_partial_failure;
                    frame.secret_control |= cond_secret;
                    let branch_res = self.run_steps(run, scope);
                    let frame = scope.frames.last_mut().unwrap();
                    frame.control_tainted = prev_taint;
                    frame.abstain_control = prev_abstain;
                    frame.partial_failure_control = prev_pf;
                    frame.secret_control = prev_secret;
                    // Whether anything after this `if` runs depends on the
                    // condition too: a branch can fail or stop the frame.
                    frame.abstain_sticky |= cond_abstain;
                    frame.partial_failure_sticky |= cond_partial_failure;
                    // A step that abstained inside the branch ended it early.
                    frame.unknown_branch &= prev_unknown;
                    branch_res?;
                }
                Step::Match(m) => {
                    let val_tainted = scope.expr_is_model_tainted(&m.value);
                    let val_abstain = scope.expr_is_abstain_marked(&m.value);
                    if val_tainted {
                        self.mark_model_work();
                        let mut ids = Vec::new();
                        for b in m.cases.values() {
                            b.iter().for_each(|st| frame_ids(st, &mut ids));
                        }
                        m.otherwise.iter().for_each(|st| frame_ids(st, &mut ids));
                        scope.frames.last_mut().unwrap().model_tainted_steps.extend(ids);
                    }
                    if val_abstain {
                        self.mark_abstain_work();
                        let mut ids = Vec::new();
                        for b in m.cases.values() {
                            b.iter().for_each(|st| frame_ids(st, &mut ids));
                        }
                        m.otherwise.iter().for_each(|st| frame_ids(st, &mut ids));
                        scope.frames.last_mut().unwrap().abstain_steps.extend(ids);
                    }
                    if scope.expr_is_partial_failure(&m.value) {
                        self.mark_partial_failure_work();
                    }
                    let val = match ritual::eval_with_limit(
                        &m.value,
                        scope,
                        self.core.cfg.data_bytes(),
                    ) {
                        Ok(v) => v,
                        Err(e) => {
                            if let Some(msg) = scope.take_withheld() {
                                return Err(Fail::Withheld(msg));
                            }
                            return Err(Fail::Failed(format!("match `{}`: {e}", m.value_source)));
                        }
                    };
                    let key_owned: Option<String> = match &val {
                        Value::String(s) => Some(s.clone()),
                        Value::Bool(b) => Some(if *b { "true".into() } else { "false".into() }),
                        Value::Number(n) => Some(n.to_string()),
                        Value::Null => Some("null".into()),
                        other => {
                            return Err(Fail::Failed(format!(
                                "match `{}` produced unsupported value type: {other}",
                                m.value_source
                            )))
                        }
                    };
                    let matched_key = key_owned
                        .as_deref()
                        .filter(|k| m.cases.contains_key(*k));
                    for (k, branch) in &m.cases {
                        if matched_key != Some(k.as_str()) {
                            mark_skipped(branch, &mut scope.frames.last_mut().unwrap().steps);
                        }
                    }
                    let run_branch: &[Step] = if let Some(k) = matched_key {
                        mark_skipped(&m.otherwise, &mut scope.frames.last_mut().unwrap().steps);
                        &m.cases[k]
                    } else {
                        &m.otherwise
                    };
                    let val_secret = scope.expr_taint(&m.value).is_secret();
                    let logged_case = if val_secret {
                        Some(REDACTED_SENTINEL)
                    } else {
                        matched_key
                    };
                    self.emit_light(
                        "branch.match",
                        "matched arm",
                        json!({"step":m.id.as_ref().unwrap_or(&m.value_source),"case":logged_case}),
                    );
                    let val_partial_failure = scope.expr_is_partial_failure(&m.value);
                    if val_secret {
                        let mut ids = Vec::new();
                        for b in m.cases.values() {
                            b.iter().for_each(|st| frame_ids(st, &mut ids));
                        }
                        m.otherwise.iter().for_each(|st| frame_ids(st, &mut ids));
                        scope.frames.last_mut().unwrap().secret_tainted_steps.extend(ids);
                    }
                    if val_partial_failure {
                        self.mark_partial_failure_work();
                        let mut ids = Vec::new();
                        for b in m.cases.values() {
                            b.iter().for_each(|st| frame_ids(st, &mut ids));
                        }
                        m.otherwise.iter().for_each(|st| frame_ids(st, &mut ids));
                        scope.frames.last_mut().unwrap().partial_failure_steps.extend(ids);
                    }
                    let frame = scope.frames.last_mut().unwrap();
                    let (prev_taint, prev_abstain, prev_pf, prev_secret) = (
                        frame.control_tainted,
                        frame.abstain_control,
                        frame.partial_failure_control,
                        frame.secret_control,
                    );
                    frame.control_tainted |= val_tainted;
                    frame.abstain_control |= val_abstain;
                    frame.partial_failure_control |= val_partial_failure;
                    frame.secret_control |= val_secret;
                    let branch_res = self.run_steps(run_branch, scope);
                    let frame = scope.frames.last_mut().unwrap();
                    frame.control_tainted = prev_taint;
                    frame.abstain_control = prev_abstain;
                    frame.partial_failure_control = prev_pf;
                    frame.secret_control = prev_secret;
                    frame.abstain_sticky |= val_abstain;
                    frame.partial_failure_sticky |= val_partial_failure;
                    branch_res?;
                }
            }
            if let Some(m) = scope.take_withheld() {
                return Err(Fail::Withheld(m));
            }
            self.read_evidence.lock().unwrap().finish(&self.flow);
            // The steps after a condition (an assertion is one) run because
            // of how it came out: what it read is their premise too.
            // Only in the root ritual's own frame. Not yet carried: a condition
            // inside a loop item, a child ritual or a fallback. The ledger
            // names what was read by bare step id, which cannot tell a
            // child's or an iteration's step from another of the same name,
            // so a premise carried inside one item would reach the same
            // step in every other; see not-built-yet.
            if matches!(s, Step::If(_) | Step::Match(_)) && top_level {
                parent.deps.extend(self.flow.deps.iter().cloned());
            }
            if top_level {
                self.checkpoint_top(&scope.frames[0], s, self.impure_count() != impure_before);
            }
        }
        self.flow = parent;
        Ok(())
    }

    /// Charges an operation's declared price (`costs:` in config.yaml) to this run
    /// and every ancestor, refusing it if any cost ceiling would be passed.
    /// Called once the operation is authorized, before it runs or is held.
    pub(super) fn charge_price(&self, sid: &str, op: &str, args: &Value) -> Result<(), Fail> {
        let Some((key, price)) = self.core.cfg.operation_cost(op, args) else {
            return Ok(());
        };
        // Pure code is free: no declared price applies to it.
        if op_is_pure(&self.core.cfg, op) {
            return Ok(());
        }
        if self.io.simulates(op, Some(&self.core.cfg)) {
            return Ok(());
        }
        if let Some(meter) = self.meters.iter().find(|m| !m.admits_cost(price)) {
            let limit = crate::util::fmt_cost_microusd(meter.max_cost_microusd.unwrap_or(0));
            let msg = format!(
                "step {sid}: `{key}` costs {} and would pass the cost limit of {limit}",
                crate::util::fmt_cost_microusd(price)
            );
            self.emit("op.refused", msg.clone(), json!({"step": sid, "operation": op, "price": key, "cost_microusd": price}));
            return Err(Fail::Exhausted(msg));
        }
        for meter in &self.meters {
            meter.cost_microusd.fetch_add(price, Ordering::SeqCst);
        }
        // Persist now, as a model call does: a run may spend without any model call.
        self.persist_usage(true);
        self.emit(
            "op.priced",
            format!("{sid}: {op} charged {}", crate::util::fmt_cost_microusd(price)),
            json!({"step": sid, "operation": op, "price": key, "cost_microusd": price}),
        );
        Ok(())
    }

    pub(super) fn run_data_switch(
        &mut self,
        s: &plan::Operation,
        scope: &mut Scope,
        tainted: &mut bool,
        abstain: &mut bool,
        partial_failure: &mut bool,
        secret: &mut Taint,
    ) -> Result<Value, Fail> {
        let sid = s.id.as_deref().unwrap_or("data.switch");
        let _grants = self.guard_reagent_rbac(sid, "data.switch", "pure")?;
        self.check_live()?;
        let limit = self.core.cfg.data_bytes();
        let cases = s
            .arguments
            .get("cases")
            .and_then(Value::as_array)
            .ok_or_else(|| Fail::Failed(format!("step {sid}: data.switch requires `cases` array")))?;
        let mut saw_unknown = false;
        let mut chosen: Option<(&'static str, &Value)> = None;
        for (idx, case) in cases.iter().enumerate() {
            self.check_live()?;
            let when_src = case
                .get("when")
                .and_then(Value::as_str)
                .ok_or_else(|| Fail::Failed(format!("step {sid}: data.switch cases[{idx}].when must be a string")))?;
            let expr = ritual::parse_expr(when_src)
                .map_err(|e| Fail::Failed(format!("step {sid}: data.switch cases[{idx}].when `{when_src}`: {e}")))?;
            self.flow.expr(&expr);
            if scope.expr_is_model_tainted(&expr) {
                *tainted = true;
                self.mark_model_work();
            }
            if scope.expr_is_abstain_marked(&expr) {
                *abstain = true;
                self.mark_abstain_work();
            }
            if scope.expr_is_partial_failure(&expr) {
                *partial_failure = true;
            }
            *secret = secret.join(scope.expr_taint(&expr));
            let truth = ritual::eval_truth(&expr, scope, limit)
                .map_err(|e| Fail::Failed(format!("step {sid}: data.switch cases[{idx}].when `{when_src}`: {e}")))?;
            match truth {
                ritual::Truth::True => {
                    chosen = Some(("case", case.get("then").unwrap_or(&Value::Null)));
                    break;
                }
                ritual::Truth::False => {}
                ritual::Truth::Unknown => {
                    saw_unknown = true;
                    *abstain = true;
                    self.mark_abstain_work();
                    break;
                }
            }
        }
        let (arm_label, chosen_raw) = match chosen {
            Some(c) => c,
            None if saw_unknown => {
                let unk = s.arguments.get("unknown").ok_or_else(|| {
                    Fail::Withheld(format!(
                        "step {sid}: `data.switch` evaluated to unknown: a `when:` condition read output that an abstention withheld, and this `data.switch` has no `unknown:` arm"
                    ))
                })?;
                ("unknown", unk)
            }
            None => {
                let els = s
                    .arguments
                    .get("else")
                    .ok_or_else(|| Fail::Failed(format!("step {sid}: data.switch missing `else` arm")))?;
                ("else", els)
            }
        };
        self.flow.value(chosen_raw);
        if scope.value_is_model_tainted(chosen_raw) {
            *tainted = true;
            self.mark_model_work();
        }
        if scope.value_is_abstain_marked(chosen_raw) {
            *abstain = true;
            self.mark_abstain_work();
        }
        if scope.value_is_partial_failure(chosen_raw) {
            *partial_failure = true;
        }
        *secret = secret.join(scope.value_taint(chosen_raw));
        let out = ritual::render_value(chosen_raw, scope)
            .map_err(|e| Fail::Failed(format!("data.switch: {e}")))?;
        if let Some(msg) = scope.take_withheld() {
            return Err(Fail::Withheld(msg));
        }
        let bytes = serde_json::to_vec(&out).map(|v| v.len()).unwrap_or(0);
        if bytes > limit {
            return Err(Fail::Invalid(summonr_ritual::stdlib::data_limit_error(
                "data.switch output",
                bytes,
                limit,
            )));
        }
        let (logged_arm, shown) = if secret.is_secret() {
            (REDACTED_SENTINEL, REDACTED_SENTINEL.to_string())
        } else {
            (arm_label, brief(&out))
        };
        self.emit_light(
            "op",
            format!("data.switch ({logged_arm}) → {shown}"),
            json!({
                "step": sid,
                "operation": "data.switch",
                "arguments": {"selected": logged_arm},
                "effect": "pure",
                "state": "applied",
                "evidence": {"class": "pure"},
            }),
        );
        Ok(out)
    }
}
