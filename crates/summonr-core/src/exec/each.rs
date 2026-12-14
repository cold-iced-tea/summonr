//! Loops: `each` over items, with admission and per-item records.

use super::*;

impl Run {
    /// Admit one loop iteration: an item when the body is not pure, and
    /// otherwise only a check that enclosing pure loops are within bounds.
    pub(super) fn admit_loop_item(&self, pure_body: bool, loop_site: &str) -> Result<(), Fail> {
        if pure_body {
            self.pure_loops_over()
        } else {
            self.admit_item(loop_site)
        }
    }

    /// After an iteration: count its record against enclosing pure loops.
    /// Each operation still pays for itself, so a pure-judged body that
    /// reached the world anyway would spend its tool calls there.
    pub(super) fn charge_loop_record(&self, items: &[BatchItem]) -> Result<(), Fail> {
        if self.pure_loops.is_empty() {
            return Ok(());
        }
        let bytes = items
            .last()
            .map_or(0, |i| serde_json::to_string(i).map_or(0, |t| t.len() as u64 + 1));
        self.charge_pure_loops(bytes)
    }

    pub(super) fn run_each_item(
        &mut self,
        each_site: &str,
        var: &str,
        body: &[Step],
        i: usize,
        item: Value,
        scope: &mut Scope,
    ) -> (String, Frame, Result<(), Fail>) {
        let label = item
            .get("id")
            .map(ritual::plain_string)
            .unwrap_or_else(|| i.to_string());
        let var_tainted = scope.is_control_tainted();
        let mut model_tainted_vars = HashSet::new();
        if var_tainted {
            model_tainted_vars.insert(var.to_string());
        }
        let var_abstain = scope.is_abstain_control();
        let var_pf = scope.is_partial_failure_control();
        let var_secret = scope.is_secret_control();
        scope.frames.push(Frame {
            vars: BTreeMap::from([(var.to_string(), item)]),
            model_tainted_vars,
            control_tainted: var_tainted,
            abstain_vars: var_abstain.then(|| var.to_string()).into_iter().collect(),
            abstain_control: var_abstain,
            partial_failure_vars: var_pf.then(|| var.to_string()).into_iter().collect(),
            partial_failure_control: var_pf,
            secret_tainted_vars: var_secret.then(|| var.to_string()).into_iter().collect(),
            secret_control: var_secret,
            ..Default::default()
        });
        let next_prefix = format!("{}{each_site}[{i}]/", self.fence_prefix);
        let prev_prefix = std::mem::replace(&mut self.fence_prefix, next_prefix);
        // What one item's conditions read is no premise of the next item:
        // each starts from what the loop itself had.
        let before = self.flow.deps.clone();
        let ran = self.run_steps(body, scope);
        self.flow.deps = before;
        self.fence_prefix = prev_prefix;
        let frame = scope.frames.pop().unwrap();
        // A withheld read ends an item that abstained as abstained. Its
        // label is then its index: an item's `id` is the sender's choice.
        let ran = match ran {
            Err(Fail::Withheld(_)) if frame.abstained => Ok(()),
            other => other,
        };
        let label = if frame.abstained { i.to_string() } else { label };
        (label, frame, ran)
    }

    pub(super) fn each(&mut self, s: &plan::Each, step_idx: usize, scope: &mut Scope) -> Result<(), Fail> {
        let id = s.id.clone().unwrap_or_default();
        let each_site = if id.is_empty() {
            format!("#{step_idx}:each")
        } else {
            id.clone()
        };
        let var = &s.variable;
        let path = &s.source;
        let source = path.join(".");
        let source_tainted =
            scope.is_control_tainted() || (s.literal.is_none() && scope.path_is_model_tainted(path));
        if source_tainted && !id.is_empty() {
            scope
                .frames
                .last_mut()
                .unwrap()
                .model_tainted_steps
                .insert(id.clone());
        }
        let source_abstain =
            scope.is_abstain_control() || (s.literal.is_none() && scope.path_is_abstain_marked(path));
        let prev_each_abstain = scope.frames.last().unwrap().abstain_control;
        if source_abstain {
            scope.frames.last_mut().unwrap().abstain_control = true;
            self.mark_abstain_work();
            if !id.is_empty() {
                scope.frames.last_mut().unwrap().abstain_steps.insert(id.clone());
            }
        }
        let prev_each_taint = scope.frames.last().unwrap().control_tainted;
        if source_tainted {
            scope.frames.last_mut().unwrap().control_tainted = true;
            self.mark_model_work();
        }
        let source_pf = scope.is_partial_failure_control()
            || (s.literal.is_none() && scope.path_is_partial_failure(path));
        let prev_each_pf = scope.frames.last().unwrap().partial_failure_control;
        if source_pf {
            self.mark_partial_failure_work();
            scope.frames.last_mut().unwrap().partial_failure_control = true;
            if !id.is_empty() {
                scope
                    .frames
                    .last_mut()
                    .unwrap()
                    .partial_failure_steps
                    .insert(id.clone());
            }
        }
        let source_secret = scope.is_secret_control()
            || (s.literal.is_none() && scope.path_taint(path).is_secret());
        let prev_each_secret = scope.frames.last().unwrap().secret_control;
        if source_secret {
            scope.frames.last_mut().unwrap().secret_control = true;
            if !id.is_empty() {
                scope
                    .frames
                    .last_mut()
                    .unwrap()
                    .secret_tainted_steps
                    .insert(id.clone());
            }
        }
        let list = if let Some(items) = &s.literal {
            items.clone()
        } else {
            match scope.lookup(path).map_err(Fail::Failed)? {
                Value::Array(a) => a,
                other => {
                    return Err(Fail::Failed(format!(
                        "each: `{source}` is not a list (found {})",
                        brief(&other)
                    )))
                }
            }
        };
        let body = &s.steps;
        let keep_going = s.keep_going;
        let n = list.len();
        let top_level = self.depth == 0 && scope.frames.len() == 1;
        let mut items: Vec<BatchItem> = if top_level {
            self.core
                .load_checkpoints(&self.id)
                .map(|m| checkpointed_items(&m, &id))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let resume_from = items.len();
        if top_level {
            self.total += n as u64;
            self.done += resume_from as u64;
            self.core.progress(&self.id, self.done, self.total);
        }
        // Items restored from checkpoints carry no provenance: fail closed
        // when their body could have consulted a model, or the revived run
        // could have at all (which `execute` records as model work).
        let mut any_item_tainted = source_tainted
            || (resume_from > 0 && (may_consult_model(body) || self.model_work_count() > 0));
        let mut any_item_pf = source_pf || (resume_from > 0 && may_have_continue_loop(body));
        let mut any_item_secret = source_secret
            || (resume_from > 0
                && self.core.cfg.has_secret_roots()
                && may_observe_files(&self.core.cfg, body));
        // The same for the abstain mark: the set of items that decided
        // depends on any item that abstained.
        let abstain_before_items = self.abstain_work_count();
        let partial_before_items = self.partial_failure_work_count();
        let resumed_abstain = resume_from > 0 && may_abstain(body);
        // Items restored from checkpoints say nothing of a partial failure
        // inside them: when the body could have had one, they did.
        let resumed_pf = resume_from > 0 && may_have_continue_loop(body);
        if resume_from > 0 && may_observe_files(&self.core.cfg, body) {
            self.read_evidence.lock().unwrap().lose();
        }
        if resumed_pf {
            self.mark_partial_failure_work();
        }
        if resumed_abstain {
            // So a `finally` after a failure sees it, as it would have in
            // the run that was interrupted.
            self.mark_abstain_work();
        }
        let mut stop: Option<Fail> = None;
        // An iteration spends an item only when the body can do something
        // that is not pure; a pure body is bounded by time and data instead.
        let loop_site = self.scoped_site(s.id.as_deref(), format_args!("#{step_idx}:each"));
        let pure_body = self.steps_pure(body, 0);
        // A pure loop spends no items, so what it records is bounded as
        // data, whatever time the run has: time bounds how long it works,
        // not how much it keeps.
        let bounded_as_data = pure_body;
        if bounded_as_data {
            // Items restored on revive are held as much as new ones are.
            let restored: u64 = items
                .iter()
                .map(|i| serde_json::to_string(i).map_or(0, |t| t.len() as u64 + 1))
                .sum();
            self.pure_loops.push(Arc::new(PureLoop {
                site: spender_site(&loop_site),
                bytes: AtomicU64::new(0),
            }));
            // Against this loop and the loops it is inside, at once.
            if let Err(f) = self.charge_pure_loops(restored) {
                self.pure_loops.pop();
                return Err(f);
            }
        }
        // In a loop that stops on failure an item runs only because the ones
        // before it got through. Once one of them got through on a partial
        // failure (or was restored, and could have), the rest are behind it.
        let items_behind_pf = AtomicBool::new(!keep_going && resumed_pf);
        if items_behind_pf.load(Ordering::SeqCst) {
            scope.frames.last_mut().unwrap().partial_failure_control = true;
        }
        if s.parallel <= 1 {
            for (i, item) in list.into_iter().enumerate() {
                if i < resume_from {
                    continue;
                }
                if let Err(f) = self.check_live() {
                    stop = Some(f);
                    break;
                }
                if let Err(f) = self.admit_loop_item(pure_body, &loop_site) {
                    stop = Some(f);
                    break;
                }
                let impure_before = self.impure_count();
                let work_before = self.model_work_count();
                let (label, frame, ran) =
                    self.run_each_item(&each_site, var, body, i, item, scope);
                // A failed or abstained item leaves no tainted step record,
                // so the count of model-dependent work is consulted too.
                if !frame.model_tainted_steps.is_empty() || self.model_work_count() != work_before {
                    any_item_tainted = true;
                }
                if !frame.partial_failure_steps.is_empty() || frame.partial_failure_sticky {
                    any_item_pf = true;
                    self.mark_partial_failure_work();
                }
                if !frame.secret_tainted_steps.is_empty() || frame.secret_control {
                    any_item_secret = true;
                }
                if !keep_going && frame.partial_failure_sticky {
                    scope.frames.last_mut().unwrap().partial_failure_control = true;
                }
                if let Some(f) = self.record_batch_item(
                    impure_before, &id, s.keep.as_deref(), top_level, keep_going, &mut items, label, frame, ran,
                ) {
                    stop = Some(f);
                    break;
                }
                if let Err(f) = self.charge_loop_record(&items) {
                    stop = Some(f);
                    break;
                }
            }
        } else {
            let remaining: Vec<(usize, Value)> = list
                .into_iter()
                .enumerate()
                .skip(resume_from)
                .collect();
            let rem_len = remaining.len();
            // Workers share the count, so one count for the whole batch.
            let impure_before = self.impure_count();
            let work_before = self.model_work_count();
            if rem_len > 0 {
                let workers = (s.parallel as usize).min(rem_len).clamp(1, 32);
                let next_idx = std::sync::atomic::AtomicUsize::new(0);
                let aborted = AtomicBool::new(false);
                type ParallelSlot = Option<(String, Frame, Result<(), Fail>)>;
                let slots: Mutex<Vec<ParallelSlot>> =
                    Mutex::new((0..rem_len).map(|_| None).collect());
                let pre_stop: Mutex<Option<(usize, Fail)>> = Mutex::new(None);
                // A pure loop's items are produced in rounds. Roughly what
                // the finished items of a round hold before they are
                // recorded and charged; once it (with what the enclosing
                // pure loops already hold) passes the data limit the
                // workers take no more items, the round is recorded and
                // charged in order, and only that exact charge can stop
                // the loop. Otherwise every item would be produced, and
                // held, before the first was charged.
                let waiting = AtomicU64::new(0);
                let full = AtomicBool::new(false);
                let data_limit = self.core.cfg.data_bytes() as u64;
                let keep = s.keep.as_deref();
                let mut drained = 0usize;
                loop {
                std::thread::scope(|sc| {
                    for _ in 0..workers {
                        sc.spawn(|| {
                            let mut worker = self.fork_worker();
                            let _cancel = crate::cancel::enter(worker.cancel.clone());
                            loop {
                                if aborted.load(Ordering::SeqCst) || full.load(Ordering::SeqCst) {
                                    break;
                                }
                                let pos = next_idx.fetch_add(1, Ordering::SeqCst);
                                if pos >= rem_len {
                                    break;
                                }
                                let (i, item) = &remaining[pos];
                                if let Err(f) = worker
                                    .check_live()
                                    .and_then(|_| worker.pure_loops_over())
                                    .and_then(|_| worker.admit_loop_item(pure_body, &loop_site))
                                {
                                    let mut ps = pre_stop.lock().unwrap();
                                    if ps.as_ref().is_none_or(|(pi, _)| pos < *pi) {
                                        *ps = Some((pos, f));
                                    }
                                    aborted.store(true, Ordering::SeqCst);
                                    break;
                                }
                                let mut wscope = scope.clone();
                                if items_behind_pf.load(Ordering::SeqCst) {
                                    wscope.frames.last_mut().unwrap().partial_failure_control = true;
                                }
                                let (label, mut frame, ran) = worker.run_each_item(
                                    &each_site,
                                    var,
                                    body,
                                    *i,
                                    item.clone(),
                                    &mut wscope,
                                );
                                if is_fatal_batch_err(&ran, keep_going) {
                                    aborted.store(true, Ordering::SeqCst);
                                }
                                if !keep_going && frame.partial_failure_sticky {
                                    items_behind_pf.store(true, Ordering::SeqCst);
                                }
                                if bounded_as_data {
                                    // Only what the record keeps waits to
                                    // be recorded: the rest is let go now.
                                    drop_unkept_outputs(&mut frame, keep);
                                    let bytes = waiting_item_bytes(&label, &frame, &ran, keep);
                                    let held = waiting.fetch_add(bytes, Ordering::SeqCst).saturating_add(bytes);
                                    if held.saturating_add(worker.pure_loops_held()) > data_limit {
                                        full.store(true, Ordering::SeqCst);
                                    }
                                }
                                slots.lock().unwrap()[pos] = Some((label, frame, ran));
                            }
                        });
                    }
                });
                let claimed = next_idx.load(Ordering::SeqCst).min(rem_len);
                let mut pre = pre_stop.lock().unwrap();
                for pos in drained..claimed {
                    if pre.as_ref().is_some_and(|(pi, _)| pos == *pi) {
                        stop = pre.take().map(|(_, f)| f);
                        break;
                    }
                    let Some((label, frame, ran)) = slots.lock().unwrap()[pos].take() else {
                        continue;
                    };
                    if !frame.model_tainted_steps.is_empty() || self.model_work_count() != work_before {
                        any_item_tainted = true;
                    }
                    if !frame.partial_failure_steps.is_empty() || frame.partial_failure_sticky {
                        any_item_pf = true;
                        self.mark_partial_failure_work();
                    }
                    if !frame.secret_tainted_steps.is_empty() || frame.secret_control {
                        any_item_secret = true;
                    }
                    if let Some(f) = self.record_batch_item(
                        impure_before,
                        &id,
                        s.keep.as_deref(),
                        top_level,
                        keep_going,
                        &mut items,
                        label,
                        frame,
                        ran,
                    ) {
                        stop = Some(f);
                        break;
                    }
                    if let Err(f) = self.charge_loop_record(&items) {
                        stop = Some(f);
                        break;
                    }
                }
                drained = claimed;
                if stop.is_some() || pre.is_some() || aborted.load(Ordering::SeqCst) || drained >= rem_len {
                    if stop.is_none() {
                        if let Some((_, f)) = pre.take() {
                            stop = Some(f);
                        }
                    }
                    break;
                }
                drop(pre);
                waiting.store(0, Ordering::SeqCst);
                full.store(false, Ordering::SeqCst);
                }
            }
        }
        if bounded_as_data {
            self.pure_loops.pop();
        }
        let counts = BatchCounts::from_items(n, &items);
        let failed = counts.failed + counts.invalid;
        // Every item that did not return is left out of `.values`, whatever
        // the reason (failed, invalid, unverified, held): what is done with
        // the loop's result afterwards is done with a part of it. An
        // abstained item is left out too, and has its own mark (`unknown`).
        let omitted = items
            .iter()
            .filter(|i| !matches!(i.status, Outcome::Returned | Outcome::Abstained))
            .count();
        if keep_going && failed > 0 {
            // `on_failure: continue` kept going; make sure someone sees it.
            let first = items.iter().find_map(|i| i.error.as_ref().map(|e| (i.item.clone(), e.clone())));
            let (first_item, first_error) = first.unwrap_or_default();
            self.emit(
                "each.failed",
                format!("{id}: {failed} of {} items failed; first ({first_item}): {}", items.len(), clip(&first_error, 300)),
                json!({"step": id, "failed": failed, "of": items.len(), "first_item": first_item, "first_error": first_error}),
            );
        }
        let mut marked = StepRecord::new(
            if stop.is_some() {
                StepStatus::Partial
            } else {
                StepStatus::Returned
            },
            StepKind::Each,
            serde_json::to_value(items).expect("batch records serialize"),
        );
        scope.frames.last_mut().unwrap().control_tainted = prev_each_taint;
        scope.frames.last_mut().unwrap().abstain_control = prev_each_abstain;
        scope.frames.last_mut().unwrap().partial_failure_control = prev_each_pf;
        scope.frames.last_mut().unwrap().secret_control = prev_each_secret;
        // A loop that stops on a failed item ended here only because of how
        // its items ended, and an abstention is one of the ways: whatever
        // follows depends on it. One that keeps going past failures does not.
        let loop_abstain_work = self.abstain_work_count() != abstain_before_items;
        scope.frames.last_mut().unwrap().abstain_sticky |= source_abstain || (!keep_going && (loop_abstain_work || resumed_abstain));
        // The same for a partial failure inside the items of a loop that
        // stops on failure, or in what the loop ran over.
        let loop_partial_work = self.partial_failure_work_count() != partial_before_items;
        scope.frames.last_mut().unwrap().partial_failure_sticky |= source_pf || (!keep_going && (loop_partial_work || resumed_pf));
        if (source_abstain || resumed_abstain || self.abstain_work_count() != abstain_before_items) && !id.is_empty() {
            scope.frames.last_mut().unwrap().abstain_steps.insert(id.clone());
        }
        if any_item_tainted && !id.is_empty() {
            scope
                .frames
                .last_mut()
                .unwrap()
                .model_tainted_steps
                .insert(id.clone());
        }
        if (omitted > 0 || any_item_pf) && !id.is_empty() {
            scope
                .frames
                .last_mut()
                .unwrap()
                .partial_failure_steps
                .insert(id.clone());
        }
        if any_item_secret && !id.is_empty() {
            scope
                .frames
                .last_mut()
                .unwrap()
                .secret_tainted_steps
                .insert(id.clone());
        }
        marked.counts = Some(counts);
        scope.frames.last_mut().unwrap().steps.insert(id, marked);
        match stop {
            Some(f) => Err(f),
            None => Ok(()),
        }
    }
}
