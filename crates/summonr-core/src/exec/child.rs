//! Child summons and the record of one batch item.

use super::*;

impl Run {
    /// A ritual step: a pinned child ritual run as its own linked summon in a
    /// fresh context, with explicit inputs, no more authority than this
    /// summon holds, and mana drawn from this summon's.
    pub(super) fn child(
        &mut self,
        s: &plan::Ritual,
        step_idx: usize,
        scope: &mut Scope,
    ) -> Result<(Value, bool, bool, bool), Fail> {
        let name = s.ritual.as_str();
        let sid = s.id.as_deref().unwrap_or(name);
        if scope.is_control_tainted() || s.arguments.values().any(|raw| scope.value_is_model_tainted(raw)) {
            // Before the inputs are rendered and checked: a model value can
            // be refused as an input.
            self.mark_model_work();
        }
        if scope.is_abstain_control() || s.arguments.values().any(|raw| scope.value_is_abstain_marked(raw)) {
            self.mark_abstain_work();
        }
        let fence_prefix = format!("{}>", self.scoped_site(s.id.as_deref(), format_args!("#{step_idx}:{name}")));
        let (version, hash, def) = self
            .core
            .load_ritual(name, s.version)
            .map_err(|e| Fail::Failed(e.message))?
            .ok_or_else(|| {
                Fail::Failed(format!(
                    "step {sid}: ritual `{name}` is not in the grimoire"
                ))
            })?;
        if s.hash.as_deref().is_some_and(|h| h != hash) {
            return Err(Fail::Failed(format!(
                "step {sid}: `{name}` version {version} no longer matches its pinned hash"
            )));
        }
        let raw = Value::Object(s.arguments.clone().into_iter().collect());
        let args = ritual::render_value(&raw, scope)
            .map_err(|e| Fail::Failed(format!("step {sid}: {e}")))?;
        let inputs = ritual::resolve_inputs(&def, args.as_object().unwrap())
            .map_err(|e| Fail::Failed(format!("step {sid}: {e}")))?;
        for meter in &self.meters {
            meter.check_usage()?;
        }
        let child_id = new_id("s");
        let model = self.model_override.clone().or_else(|| def.model.clone());
        // The child's start records need no sync of their own: anything it
        // does that others can see (a model call, a fenced write) is
        // preceded by a durable record, which syncs these with it, in order.
        // Its end, which carries its epitaph, is always durable.
        let impure_before = self.impure_count();
        let principal_str = self.principal.to_string();
        let on_behalf_str = self.on_behalf.as_ref().map(ToString::to_string);
        let mut child_input_secret = HashSet::new();
        for (k, raw_v) in &s.arguments {
            if scope.is_secret_control() || scope.value_taint(raw_v).is_secret() {
                child_input_secret.insert(k.clone());
            }
        }
        let stored_inputs = if child_input_secret.is_empty() && !scope.is_secret_control() {
            inputs.clone()
        } else if let Some(obj) = inputs.as_object() {
            let mut m = Map::new();
            for (k, v) in obj {
                if scope.is_secret_control() || child_input_secret.contains(k) {
                    m.insert(k.clone(), Value::String(REDACTED_SENTINEL.into()));
                } else {
                    m.insert(k.clone(), v.clone());
                }
            }
            Value::Object(m)
        } else {
            Value::String(REDACTED_SENTINEL.into())
        };
        self.core.insert_summon_with(
            &child_id,
            Some(&self.id),
            name,
            version,
            &hash,
            model.as_deref(),
            &stored_inputs,
            &def.mana,
            None,
            Some(&principal_str),
            on_behalf_str.as_deref(),
            false,
        );
        self.emit_light(
            "child",
            format!("{sid}: called {name} v{version} as {child_id}"),
            json!({"step": sid, "summon": child_id, "ritual": name, "version": version}),
        );
        let mut meters = vec![Arc::new(Meter::new(&def.mana))];
        meters.extend(self.meters.iter().cloned());
        // The child's own requirements, rendered with its inputs, so a root
        // it takes as an input narrows to the directory it was given.
        let child_requires = crate::core::Core::render_requires(&def.requires, &inputs, self.core.cfg.data_bytes()).map_err(|e| Fail::Invalid(e.message))?;
        let child_grants = ritual::narrow_grants(&self.grants, &child_requires);
        let mut child_input_tainted = HashSet::new();
        for (k, raw_v) in &s.arguments {
            if scope.is_control_tainted() || scope.value_is_model_tainted(raw_v) {
                child_input_tainted.insert(k.clone());
            }
        }
        let mut run = Run {
            id: child_id.clone(),
            fence_prefix,
            def,
            inputs,
            meters,
            grants: Arc::new(child_grants),
            depth: self.depth + 1,
            input_tainted: child_input_tainted,
            input_secret: child_input_secret,
            secret_control: scope.is_secret_control(),
            output_secret_tainted: false,
            // The parent's root frame carries the parent's own mark, so this
            // passes down through any depth of calls.
            control_tainted: scope.is_control_tainted(),
            caller_abstained: scope.is_under_abstention(),
            input_abstain: s
                .arguments
                .iter()
                .filter(|(_, raw)| scope.is_abstain_control() || scope.value_is_abstain_marked(raw))
                .map(|(k, _)| k.clone())
                .collect(),
            // A marked argument marks the whole child run: what it does with
            // the value (an assertion, a branch) decides which writes run.
            abstain_control: scope.is_abstain_control() || s.arguments.values().any(|raw| scope.value_is_abstain_marked(raw)),
            input_partial_failure: s
                .arguments
                .iter()
                .filter(|(_, raw)| scope.is_partial_failure_control() || scope.value_is_partial_failure(raw))
                .map(|(k, _)| k.clone())
                .collect(),
            partial_failure_control: scope.is_partial_failure_control()
                || s.arguments.values().any(|raw| scope.value_is_partial_failure(raw)),
            output_model_tainted: false,
            body_abstained: false,
            body_abstain_marked: false,
            body_partial_failure: false,
            body_partial_failure_sticky: false,
            ..self.fork_worker()
        };
        self.core.emit_with(
            &child_id,
            "summon.start",
            &format!("called by {} at depth {}", self.id, run.depth),
            json!({"parent": self.id}),
            false,
        );
        let fin = run.execute();
        let cleanup = match run.finally_report.take() {
            Some(report) => json!({"models": "held by the calling summon", "finally": report}),
            None => json!("held by the calling summon"),
        };
        let stored_fin = if run.output_secret_tainted {
            let mut red = fin.result.clone();
            if let Some(obj) = red.as_object_mut() {
                for v in obj.values_mut() {
                    *v = Value::String(REDACTED_SENTINEL.into());
                }
            } else {
                red = Value::String(REDACTED_SENTINEL.into());
            }
            Finished {
                outcome: fin.outcome,
                result: red,
                error: fin.error.clone(),
            }
        } else {
            Finished {
                outcome: fin.outcome,
                result: fin.result.clone(),
                error: fin.error.clone(),
            }
        };
        self.core.finish_summon(&child_id, &stored_fin, cleanup);
        // Usage only changes with model calls, which are impure.
        self.persist_usage(self.impure_count() != impure_before);
        let child_tainted = run.output_model_tainted;
        let child_secret = run.output_secret_tainted;
        // Recorded where it happens: a child that abstains and then fails
        // still abstained.
        // A child that got through on something that depended on an
        // abstention: that the caller goes on depends on it too.
        scope.frames.last_mut().unwrap().abstain_sticky |= run.body_abstain_marked;
        scope.frames.last_mut().unwrap().partial_failure_sticky |= run.body_partial_failure_sticky;
        if run.body_partial_failure && !sid.is_empty() {
            scope
                .frames
                .last_mut()
                .unwrap()
                .partial_failure_steps
                .insert(sid.to_string());
        }
        if run.body_abstained {
            let parent = scope.frames.last_mut().unwrap();
            parent.note_abstained();
            parent.abstain_unrecorded |= fin.outcome != Outcome::Abstained;
        }
        match fin.outcome {
            Outcome::Returned => Ok((fin.result, false, child_tainted, child_secret)),
            Outcome::Abstained => Ok((Value::Null, true, child_tainted, child_secret)),
            Outcome::Exhausted => Err(Fail::Exhausted(format!(
                "in {name} ({child_id}): {}",
                fin.error.unwrap_or_default()
            ))),
            Outcome::Cancelled => Err(Fail::Cancelled),
            Outcome::Invalid => Err(Fail::Invalid(format!(
                "{name} ({child_id}): {}",
                fin.error.unwrap_or_default()
            ))),
            other => Err(Fail::Failed(format!(
                "{name} ({child_id}) {other}: {}",
                fin.error.unwrap_or_default()
            ))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_batch_item(
        &mut self,
        impure_before: u64,
        id: &str,
        keep: Option<&[String]>,
        top_level: bool,
        keep_going: bool,
        items: &mut Vec<BatchItem>,
        label: String,
        frame: Frame,
        ran: Result<(), Fail>,
    ) -> Option<Fail> {
        let outputs: Map<String, Value> = frame
            .steps
            .iter()
            .filter(|(_, v)| v.kind.produces_result())
            .filter(|(k, _)| keep.is_none_or(|ks| ks.iter().any(|x| x == *k)))
            .map(|(k, v)| (k.clone(), v.output.clone()))
            .collect();
        let steps_run: BTreeMap<String, StepStatus> = frame
            .steps
            .iter()
            .map(|(k, v)| (k.clone(), v.status))
            .collect();
        // Only pure work, which a revive can redo exactly: its bookkeeping
        // need not be durable on its own (the next durable write syncs it).
        // The impure count also sees inside child rituals.
        let durable = ran.is_err() || !frame.effects.is_empty() || self.impure_count() != impure_before;
        // An abstained item keeps its status and nothing it produced.
        let outputs = if frame.abstained { Map::new() } else { outputs };
        let (status, error) = match &ran {
            Ok(()) if frame.abstained => (Outcome::Abstained, None),
            Ok(()) => (Outcome::Returned, None),
            Err(f) => (f.outcome(), Some(f.message())),
        };
        let is_fatal = is_fatal_batch_err(&ran, keep_going);
        let fatal = match ran {
            Err(f) if is_fatal => Some(f),
            _ => None,
        };
        let interrupted = matches!(fatal, Some(Fail::Exhausted(_) | Fail::Cancelled));
        items.push(BatchItem {
            item: label.clone(),
            status,
            error: error.clone(),
            outputs: outputs.clone(),
            steps: steps_run,
            effects: frame.effects,
            interrupted,
        });
        if !interrupted && top_level {
            self.done += 1;
            self.core.progress_with(&self.id, self.done, self.total, durable);
            // One row per item, so a long loop's checkpoints grow linearly.
            let n = items.len() - 1;
            self.core.save_checkpoint_with(
                &self.id,
                &format!("each:{id}#{n:08}"),
                &json!(items[n]),
                durable,
            );
        }
        let detail = outputs.values().next().map(brief).unwrap_or_default();
        self.core.emit_with(
            &self.id,
            "item",
            &format!(
                "{label}: {status}{}{}",
                if detail.is_empty() { "" } else { " " },
                error.clone().unwrap_or(detail)
            ),
            self.annotate(json!({"step":id,"item": label,"status":status,"outputs_from":outputs.keys().collect::<Vec<_>>()})),
            durable,
        );
        fatal
    }
}
