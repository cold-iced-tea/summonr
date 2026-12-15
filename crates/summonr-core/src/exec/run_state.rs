//! Run bookkeeping: events, work counters, authority, admission and pure-loop charges.

use super::*;

impl Run {
    pub(super) fn annotate(&self, mut data: Value) -> Value {
        if data["step"]
            .as_str()
            .is_some_and(|id| self.flow.returns.contains(id))
        {
            data["return_source"] = json!(true);
        }
        if data.get("step").is_some() && !self.flow.deps.is_empty() {
            data["dependencies"] = json!(self.flow.deps);
        }
        data
    }

    pub(super) fn emit(&self, kind: &str, text: impl Into<String>, data: Value) {
        self.core
            .emit(&self.id, kind, &text.into(), self.annotate(data));
    }

    /// Count a step that is not pure. Work done since a count was taken is
    /// recomputable (and its bookkeeping need not be synced on its own)
    /// only while the count is unchanged.
    pub(super) fn mark_impure(&self) {
        if let Some(root) = self.meters.last() {
            root.impure.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub(super) fn mark_model_work(&self) {
        self.model_work.fetch_add(1, Ordering::SeqCst);
    }

    pub(super) fn mark_abstain_work(&self) {
        self.abstain_work.fetch_add(1, Ordering::SeqCst);
    }

    pub(super) fn mark_partial_failure_work(&self) {
        self.partial_failure_work.fetch_add(1, Ordering::SeqCst);
    }

    pub(super) fn partial_failure_work_count(&self) -> u64 {
        self.partial_failure_work.load(Ordering::SeqCst)
    }

    pub(super) fn abstain_work_count(&self) -> u64 {
        self.abstain_work.load(Ordering::SeqCst)
    }

    pub(super) fn model_work_count(&self) -> u64 {
        self.model_work.load(Ordering::SeqCst)
    }

    pub(super) fn impure_count(&self) -> u64 {
        self.meters.last().map_or(0, |m| m.impure.load(Ordering::SeqCst))
    }

    /// A record of recomputable work; see `Core::emit_with`.
    pub(super) fn emit_light(&self, kind: &str, text: impl Into<String>, data: Value) {
        self.core
            .emit_with(&self.id, kind, &text.into(), self.annotate(data), false);
    }

    /// Pre-execution principal guard: verifies via `Core::authorize_op_grants`
    /// that the run's recorded principal (and `on_behalf`, when present)
    /// currently permit the requested reagent operation on this step's own
    /// ritual before any side effects, probes, petitions, or fences occur.
    /// Denials are recorded to the tamper-evident `audit_log` and emitted as
    /// `rbac.denied` events.
    pub(super) fn guard_reagent_rbac(&self, sid: &str, op: &str, effect: &str) -> Result<Vec<Grant>, Fail> {
        let (reagent, op_action) = op
            .split_once('.')
            .ok_or_else(|| Fail::Denied(format!("bad reagent operation `{op}`")))?;
        let audit = crate::core::principal::OpAuditCtx {
            summon: &self.id,
            ritual: &self.root_ritual,
            step: sid,
            petition: None,
            emit_event: true,
        };
        self.core
            .authorize_op_grants(
                &self.principal,
                self.on_behalf.as_ref(),
                &self.def.ritual,
                op,
                reagent,
                op_action,
                effect,
                &self.grants,
                &audit,
            )
            .map_err(|(denied, reason)| {
                Fail::Denied(format!(
                    "actor `{denied}` is not permitted to invoke `{op}`: {reason}"
                ))
            })
    }

    pub(super) fn check_run_model_authority(&self, sid: &str, model: &str) -> Result<(), Fail> {
        use crate::core::principal::Act;
        backend::split_model(model).map_err(Fail::Failed)?;
        let act = Act::Model {
            ritual: &self.def.ritual,
            model,
        };
        if let Err((denied, err)) =
            self.core
                .authorize_run_act(&self.principal, self.on_behalf.as_ref(), &act)
        {
            let actor = denied.to_string();
            let op = format!("model.{model}");
            let action = match self.core.org_mode() {
                Ok(crate::core::org::OrgMode::Off | crate::core::org::OrgMode::Initialized) => {
                    "rbac.reagent_denied"
                }
                _ => "org.denied",
            };
            self.core.record_audit_as(
                &actor,
                action,
                &op,
                "denied",
                json!({
                    "model": model,
                    "context": {"summon": self.id, "ritual": self.root_ritual, "step": sid},
                    "reason": err.message,
                }),
            );
            return Err(Fail::Denied(format!(
                "actor `{actor}` is not permitted to invoke `{op}`: {}",
                err.message
            )));
        }
        Ok(())
    }

    pub(super) fn check_live(&self) -> Result<(), Fail> {
        self.core
            .storage_health()
            .map_err(|e| Fail::Failed(e.message))?;
        if let Some(claim) = &self.job_claim {
            crate::jobs::check(&self.core.db.lock().unwrap(), claim, crate::util::now_ms())
                .map_err(|e| Fail::Failed(e.message))?;
        }
        if self.cancel.load(Ordering::SeqCst) {
            return Err(Fail::Cancelled);
        }
        for meter in &self.meters {
            meter.check_usage()?;
        }
        Ok(())
    }

    pub(super) fn min_deadline(&self) -> Option<Instant> {
        self.meters.iter().filter_map(|m| m.deadline).min()
    }

    pub(super) fn authority<'a>(&'a self, grants: &'a [Grant]) -> Authority<'a> {
        Authority {
            grants,
            deadline: self.min_deadline(),
            on_item: None,
            selected: &self.selected,
            expected_digest: None,
            config: Some(&self.core.cfg),
            summon_id: Some(&self.id),
            floor: None,
        }
    }

    pub(super) fn persist_usage(&self, durable: bool) {
        let m = &self.meters[0];
        let cost = m
            .cost_known
            .load(Ordering::SeqCst)
            .then(|| m.cost_microusd.load(Ordering::SeqCst));
        self.core.usage_with(
            &self.id,
            m.requests.load(Ordering::SeqCst),
            m.tokens.load(Ordering::SeqCst),
            cost,
            durable,
        );
    }

    pub(super) fn scoped_site(&self, id: Option<&str>, fallback: impl std::fmt::Display) -> String {
        match (self.fence_prefix.is_empty(), id) {
            (true, Some(name)) => name.to_string(),
            (true, None) => fallback.to_string(),
            (false, Some(name)) => format!("{}{name}", self.fence_prefix),
            (false, None) => format!("{}{fallback}", self.fence_prefix),
        }
    }

    pub(super) fn eval_bool_flag(
        expr: Option<&Value>,
        scope: &Scope,
        op: &str,
        sid: &str,
        label: &str,
    ) -> Result<bool, Fail> {
        let Some(expr) = expr else {
            return Ok(false);
        };
        match ritual::render_value(expr, scope).map_err(|e| Fail::Failed(format!("{op}: {e}")))? {
            Value::Bool(b) => Ok(b),
            other => Err(Fail::Failed(format!(
                "step {sid}: {label} must be true or false, found {other}"
            ))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn admit_counter(
        &self,
        lock: &'static Mutex<()>,
        check_live: bool,
        n: u64,
        site: &str,
        axis: &'static str,
        limit: fn(&Meter) -> Option<u64>,
        counter: fn(&Meter) -> &AtomicU64,
        exhausted_msg: &str,
    ) -> Result<(), Fail> {
        let _guard = lock.lock().unwrap();
        if check_live {
            self.check_live()?;
        }
        for m in &self.meters {
            if let Some(max) = limit(m)
                .filter(|&max| counter(m).load(Ordering::SeqCst).checked_add(n).is_none_or(|next| next > max))
            {
                return Err(Fail::Exhausted(format!(
                    "{exhausted_msg} ({max}){}",
                    m.top_spenders(axis)
                )));
            }
        }
        let site = spender_site(site);
        for m in &self.meters {
            counter(m).fetch_add(n, Ordering::SeqCst);
            m.note_spent(axis, &site, n);
        }
        Ok(())
    }

    /// Admit `n` tool calls (an operation and its verification) for `site`.
    pub(crate) fn admit_tools(&self, n: u64, site: &str) -> Result<(), Fail> {
        static ADMIT_TOOLS_LOCK: Mutex<()> = Mutex::new(());
        self.admit_counter(
            &ADMIT_TOOLS_LOCK,
            true,
            n,
            site,
            "tool_calls",
            |m| m.max_tool_calls,
            |m| &m.tool_calls,
            "tool call limit reached",
        )
    }

    /// Admit one item for `site`: a loop iteration whose body is not pure,
    /// or one item a non-pure operation handles.
    pub(crate) fn admit_item(&self, site: &str) -> Result<(), Fail> {
        static ADMIT_ITEMS_LOCK: Mutex<()> = Mutex::new(());
        self.admit_counter(
            &ADMIT_ITEMS_LOCK,
            false,
            1,
            site,
            "items",
            |m| m.max_items,
            |m| &m.items,
            "item limit reached",
        )
    }

    pub(super) fn admit_request(&self, site: &str) -> Result<(), Fail> {
        static ADMIT_REQUESTS_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ADMIT_REQUESTS_LOCK.lock().unwrap();
        for meter in &self.meters {
            if let Some(limit) = meter
                .max_requests
                .filter(|&m| meter.requests.load(Ordering::SeqCst) >= m)
            {
                return Err(Fail::Exhausted(format!(
                    "request limit of {limit} reached{}",
                    meter.top_spenders("requests")
                )));
            }
            meter.check()?;
        }
        self.check_live()?;
        // Admission consumes a request even when the backend fails or times
        // out; a failed attempt must not become a free implicit retry.
        let site = spender_site(site);
        for meter in &self.meters {
            meter.requests.fetch_add(1, Ordering::SeqCst);
            meter.note_spent("requests", &site, 1);
        }
        Ok(())
    }

    pub(super) fn fork_worker(&self) -> Self {
        Self {
            pact_call: self.pact_call,
            job_claim: self.job_claim.clone(),
            core: self.core.clone(),
            id: self.id.clone(),
            root_id: self.root_id.clone(),
            fence_prefix: self.fence_prefix.clone(),
            def: self.def.clone(),
            inputs: self.inputs.clone(),
            model_override: self.model_override.clone(),
            settings_override: self.settings_override.clone(),
            meters: self.meters.clone(),
            selected: self.selected.clone(),
            cancel: self.cancel.clone(),
            grants: self.grants.clone(),
            writable_roots: self.writable_roots.clone(),
            depth: self.depth,
            io: self.io.clone(),
            models_used: self.models_used.clone(),
            root_ritual: self.root_ritual.clone(),
            principal: self.principal.clone(),
            on_behalf: self.on_behalf.clone(),
            done: 0,
            total: 0,
            finally_report: None,
            input_tainted: self.input_tainted.clone(),
            control_tainted: self.control_tainted,
            caller_abstained: self.caller_abstained,
            input_abstain: self.input_abstain.clone(),
            abstain_control: self.abstain_control,
            input_partial_failure: self.input_partial_failure.clone(),
            input_secret: self.input_secret.clone(),
            secret_control: self.secret_control,
            output_secret_tainted: false,
            partial_failure_control: self.partial_failure_control,
            body_partial_failure: false,
            body_partial_failure_sticky: false,
            abstain_work: self.abstain_work.clone(),
            partial_failure_work: self.partial_failure_work.clone(),
            partial_failure_step_mark: self.partial_failure_step_mark,
            abstain_step_mark: self.abstain_step_mark,
            model_work: self.model_work.clone(),
            step_work_mark: self.step_work_mark,
            steps_nesting: self.steps_nesting,
            output_model_tainted: false,
            pure_loops: self.pure_loops.clone(),
            body_abstained: false,
            body_abstain_marked: false,
            read_evidence: self.read_evidence.clone(),
            flow: self.flow.clone(),
        }
    }

    /// Whether these steps are pure throughout: no model, no operation that
    /// is not pure, no verification, and every child ritual (pinned as it
    /// will run) pure throughout too, its `finally` included. Unknown
    /// children count as not pure.
    pub(super) fn steps_pure(&self, steps: &[Step], depth: u32) -> bool {
        steps.iter().all(|st| match st {
            Step::Operation(o) => {
                op_is_pure(&self.core.cfg, &o.operation)
                    && o.verify.is_none()
                    && self.steps_pure(&o.fallback, depth)
            }
            Step::Model(_) => false,
            Step::If(b) => {
                self.steps_pure(&b.then, depth)
                    && self.steps_pure(&b.otherwise, depth)
                    && b.unknown.as_deref().is_none_or(|u| self.steps_pure(u, depth))
            }
            Step::Match(m) => {
                m.cases.values().all(|b| self.steps_pure(b, depth))
                    && self.steps_pure(&m.otherwise, depth)
            }
            Step::Each(e) => self.steps_pure(&e.steps, depth),
            Step::Ritual(r) => {
                if self.depth + depth >= self.core.cfg.max_depth() {
                    return false;
                }
                let Ok(Some((_, hash, def))) = self.core.load_ritual(&r.ritual, r.version) else {
                    return false;
                };
                if r.hash.as_deref().is_some_and(|h| h != hash) {
                    return false;
                }
                match (plan::compile(&def.steps), plan::compile(&def.finally)) {
                    (Ok(main), Ok(fin)) => {
                        self.steps_pure(&main, depth + 1) && self.steps_pure(&fin, depth + 1)
                    }
                    _ => false,
                }
            }
        })
    }

    /// Count `bytes` of recorded loop results against every enclosing loop
    /// with a pure body. Pure work spends no mana, so a pure loop is bounded
    /// by time and by the data limit on what it records.
    pub(super) fn charge_pure_loops(&self, bytes: u64) -> Result<(), Fail> {
        let limit = self.core.cfg.data_bytes() as u64;
        for l in &self.pure_loops {
            let total = l.bytes.fetch_add(bytes, Ordering::SeqCst).saturating_add(bytes);
            if total > limit {
                return Err(pure_loop_over(&l.site, limit));
            }
        }
        Ok(())
    }

    /// The most any enclosing pure loop has recorded so far.
    pub(super) fn pure_loops_held(&self) -> u64 {
        self.pure_loops.iter().map(|l| l.bytes.load(Ordering::SeqCst)).max().unwrap_or(0)
    }

    pub(super) fn pure_loops_over(&self) -> Result<(), Fail> {
        let limit = self.core.cfg.data_bytes() as u64;
        match self.pure_loops.iter().find(|l| l.bytes.load(Ordering::SeqCst) > limit) {
            Some(l) => Err(pure_loop_over(&l.site, limit)),
            None => Ok(()),
        }
    }

    pub(super) fn request_limits(&self) -> (Option<Duration>, Option<u64>) {
        let now = Instant::now();
        let timeout = self.min_deadline().map(|d| d.saturating_duration_since(now));
        let tokens = self
            .meters
            .iter()
            .filter_map(|m| {
                m.max_tokens
                    .map(|limit| limit.saturating_sub(m.tokens.load(Ordering::SeqCst)))
            })
            .min();
        (timeout, tokens)
    }

    /// Record what a top-level step added to the frame: one row per step
    /// id (`top#ID`), so a long ritual's checkpoints grow linearly.
    /// `durable: false` after a step that did only pure work, which a
    /// revive recomputes if this checkpoint is lost. Only the last row needs
    /// the sync: it syncs the earlier ones with it.
    pub(super) fn checkpoint_top(&self, frame: &Frame, step: &Step, durable: bool) {
        let mut ids = Vec::new();
        frame_ids(step, &mut ids);
        let rows: Vec<(&String, &StepRecord)> =
            ids.iter().filter_map(|id| frame.steps.get_key_value(id)).collect();
        for (n, (id, record)) in rows.iter().enumerate() {
            let mut val = json!(record);
            val["secret_tainted"] =
                json!(frame.secret_tainted_steps.contains(id.as_str()) || frame.secret_control);
            self.core.save_checkpoint_with(
                &self.id,
                &format!("top#{id}"),
                &val,
                durable && n + 1 == rows.len(),
            );
        }
    }
}
