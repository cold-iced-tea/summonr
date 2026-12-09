//! The executor: runs one summon's steps in order, with fresh model contexts,
//! mana accounting shared with every ancestor, and authority checked by
//! the core for every tool call.

use crate::backend::{self, ChatReq};
use crate::core::Core;
use crate::io::Io;
use crate::outcome::Outcome;
use crate::plan::{self, Step};
use crate::reagent::{self, Authority, Fail};
use crate::records::{
    BatchCounts, BatchItem, EffectRecord, Evidence, StepKind, StepRecord, StepStatus,
};
use crate::ritual::{self, Env, Grant, Ritual};
use crate::util::{new_id, parse_duration};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Resource ceilings for one summon. A child summon charges its own meter and
/// every ancestor's, so a descendant can never exceed a parent's ceiling.
/// Cleanup time when a ritual does not set `mana.cleanup_time`.
pub const DEFAULT_CLEANUP_MS: u64 = 30_000;
/// The most `mana.cleanup_time` may ask for.
pub const MAX_CLEANUP_MS: u64 = 600_000;

pub struct Meter {
    limit_error: Option<String>,
    pub max_requests: Option<u64>,
    pub max_tool_calls: Option<u64>,
    pub max_items: Option<u64>,
    pub tool_calls: AtomicU64,
    pub items: AtomicU64,
    pub max_tokens: Option<u64>,
    pub max_cost_microusd: Option<u64>,
    pub deadline: Option<Instant>,
    pub requests: AtomicU64,
    pub tokens: AtomicU64,
    pub cost_microusd: AtomicU64,
    pub cost_known: AtomicBool,
    /// Steps that were not pure (reads, writes, model calls) started under
    /// this meter. Only the root meter, which every child and worker
    /// shares, is counted; see `Run::impure_count`.
    pub impure: AtomicU64,
}

#[cfg(test)]
#[test]
fn malformed_meter_limits_refuse_work() {
    for (mana, field) in [
        (ritual::Mana { time: Some("tomorrow".into()), ..Default::default() }, "time"),
        (ritual::Mana { cost: Some("cheap".into()), ..Default::default() }, "cost"),
    ] {
        let meter = Meter::new(&mana);
        for error in [meter.check().unwrap_err(), meter.check_usage().unwrap_err()] {
            assert!(error.message().contains(field), "{error:?}");
        }
    }
}

impl Meter {
    pub fn new(e: &ritual::Mana) -> Meter {
        let time = e.time_ms();
        let cost = e.cost_microusd();
        let limit_error = time.as_ref().err().or_else(|| cost.as_ref().err()).cloned();
        Meter {
            limit_error,
            max_requests: e.requests,
            max_tool_calls: e.tool_calls,
            max_items: e.items,
            tool_calls: AtomicU64::new(0),
            items: AtomicU64::new(0),
            max_tokens: e.tokens,
            max_cost_microusd: cost.ok().flatten(),
            deadline: time.ok().flatten().map(|ms| {
                Instant::now()
                    .checked_add(Duration::from_millis(ms))
                    .unwrap_or_else(Instant::now)
            }),
            requests: AtomicU64::new(0),
            tokens: AtomicU64::new(0),
            cost_microusd: AtomicU64::new(0),
            cost_known: AtomicBool::new(true),
            impure: AtomicU64::new(0),
        }
    }

    pub(crate) fn check_limits(&self) -> Result<(), Fail> {
        match &self.limit_error {
            Some(error) => Err(Fail::Invalid(error.clone())),
            None => Ok(()),
        }
    }

    pub(crate) fn check(&self) -> Result<(), Fail> {
        self.check_limits()?;
        if let Some(limit) = self
            .max_requests
            .filter(|&m| self.requests.load(Ordering::SeqCst) >= m)
        {
            return Err(Fail::Exhausted(format!(
                "request limit of {limit} reached"
            )));
        }
        if let Some(limit) = self
            .max_tokens
            .filter(|&m| self.tokens.load(Ordering::SeqCst) >= m)
        {
            return Err(Fail::Exhausted(format!(
                "token limit of {limit} reached"
            )));
        }
        if let Some(limit) = self
            .max_cost_microusd
            .filter(|&m| self.cost_microusd.load(Ordering::SeqCst) >= m)
        {
            return Err(Fail::Exhausted(format!(
                "cost limit of {} reached",
                crate::util::fmt_cost_microusd(limit)
            )));
        }
        self.check_time()
    }

    fn check_time(&self) -> Result<(), Fail> {
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Fail::Exhausted("time limit reached".into()));
        }
        Ok(())
    }

    /// Unlike request admission, equality is valid for a completed response.
    /// Reject an overrun even on the final request, before its output is used.
    pub(crate) fn check_usage(&self) -> Result<(), Fail> {
        self.check_limits()?;
        if let Some(limit) = self
            .max_tokens
            .filter(|&m| self.tokens.load(Ordering::SeqCst) > m)
        {
            return Err(Fail::Exhausted(format!(
                "reported token usage exceeded limit of {limit}"
            )));
        }
        if let Some(limit) = self
            .max_cost_microusd
            .filter(|&m| self.cost_microusd.load(Ordering::SeqCst) > m)
        {
            return Err(Fail::Exhausted(format!(
                "reported cost exceeded limit of {}",
                crate::util::fmt_cost_microusd(limit)
            )));
        }
        self.check_time()
    }

    /// Whether a declared price fits under this meter's cost ceiling.
    pub(crate) fn admits_cost(&self, price: u64) -> bool {
        self.max_cost_microusd
            .is_none_or(|max| self.cost_microusd.load(Ordering::SeqCst).saturating_add(price) <= max)
    }

    pub(crate) fn record_inference(&self, tokens: u64, cost: Option<u64>) {
        self.tokens.fetch_add(tokens, Ordering::SeqCst);
        if let Some(cost) = cost {
            self.cost_microusd.fetch_add(cost, Ordering::SeqCst);
        } else {
            self.cost_known.store(false, Ordering::SeqCst);
        }
    }
}

pub(crate) fn model_turn_cost(
    pricing: Option<&crate::util::PricingConfig>,
    resp: &backend::ChatResp,
) -> Result<(Option<u64>, &'static str), String> {
    match pricing {
        Some(rate) => Ok((
            Some(rate.cost_microusd_with_cache(
                resp.prompt_tokens,
                resp.cached_prompt_tokens,
                resp.output_tokens,
            )?),
            "rate_card",
        )),
        None => match resp.provider_cost_microusd {
            Some(cost) => Ok((Some(cost), "provider")),
            None => Ok((None, "unpriced")),
        },
    }
}

impl Core {
    /// Authorize a runtime act for a run's recorded principal, and also for
    /// `run.on_behalf` when continuing earlier work (`revive`/`recast`). Both
    /// checks consult current store rows so revocations take effect at the
    /// next operation.
    pub(crate) fn authorize_run_act(
        &self,
        run: &Run,
        act: &crate::core::principal::Act<'_>,
    ) -> Result<(), Fail> {
        self.authorize_principals(&run.principal, run.on_behalf.as_ref(), act)
            .map_err(|(_, err)| Fail::Denied(err.message))
    }

    /// Authorize an act for `principal` and (when `Some`) `on_behalf`,
    /// returning the first denied principal along with the `RpcErr`.
    pub(crate) fn authorize_principals<'a>(
        &self,
        principal: &'a crate::core::principal::PrincipalId,
        on_behalf: Option<&'a crate::core::principal::PrincipalId>,
        act: &crate::core::principal::Act<'_>,
    ) -> Result<(), (&'a crate::core::principal::PrincipalId, crate::rpc::RpcErr)> {
        if let Err(err) = self.authorize(principal, act) {
            return Err((principal, err));
        }
        if let Some(behalf) = on_behalf {
            if let Err(err) = self.authorize(behalf, act) {
                return Err((behalf, err));
            }
        }
        Ok(())
    }
}

pub(crate) fn check_model_authority(
    core: &Core,
    actor: Option<&crate::core::rbac::ActorContext>,
    ritual: Option<&str>,
    model: &str,
    context: Value,
) -> Result<(), Fail> {
    backend::split_model(model).map_err(Fail::Failed)?;
    if let Err((op, reason)) = core.authorize_model(actor, ritual, model) {
        let actor = actor.map_or("anonymous", |a| a.actor_id.as_str());
        let action = match core.org_mode() {
            Ok(crate::core::org::OrgMode::Off | crate::core::org::OrgMode::Initialized) => "rbac.reagent_denied",
            _ => "org.denied",
        };
        core.record_audit_as(
            actor, action, &op, "denied",
            json!({"model": model, "context": context, "reason": reason}),
        );
        return Err(Fail::Denied(format!(
            "actor `{actor}` is not permitted to invoke `{op}`: {reason}"
        )));
    }
    Ok(())
}

pub(crate) fn estimated_prompt_overrun(
    system: &str, user: &str, remaining: Option<u64>,
) -> Option<(u64, u64)> {
    // Conservative lower bound so obviously oversized prompts fail before inference.
    let estimated = ((system.len() + user.len()) as u64) / 8;
    remaining.filter(|&remaining| estimated > remaining).map(|remaining| (estimated, remaining))
}

pub(crate) fn check_model_response(
    sid: &str, model: &str, settings: &BTreeMap<String, Value>,
    cap: Option<backend::GenerationCap>, resp: &backend::ChatResp, capped: bool,
) -> Result<(), Fail> {
    if resp.done_reason.as_deref() == Some("length") {
        return Err(Fail::Invalid(truncation_message(sid, model, settings, cap, resp)));
    }
    if capped && resp.token_confidence == "unknown" {
        return Err(Fail::Failed("backend did not report token usage; cannot check token/cost mana or continue dependent work".into()));
    }
    Ok(())
}

#[derive(Default, Clone)]
pub struct Frame {
    /// step id -> {"status", "kind", "output"}
    pub steps: BTreeMap<String, StepRecord>,
    pub vars: BTreeMap<String, Value>,
    pub abstained: bool,
    /// What happened to each write in this frame: applied (with the evidence
    /// class), held as a petition, or unverified.
    pub effects: Vec<EffectRecord>,
}

#[derive(Clone)]
pub struct Scope {
    pub inputs: Value,
    pub frames: Vec<Frame>,
}

impl Env for Scope {
    fn lookup(&self, path: &[String]) -> Result<Value, String> {
        let shown = || path.join(".");
        match path[0].as_str() {
            "inputs" => ritual::descend(self.inputs.clone(), &path[1..], path),
            "steps" => {
                let id = path
                    .get(1)
                    .ok_or_else(|| format!("`{}` must name a step", shown()))?;
                let found = self.frames.iter().rev().find_map(|f| f.steps.get(id));
                match found {
                    Some(v) => {
                        if v.status == StepStatus::Skipped
                            && path.get(2).map(String::as_str) == Some("output")
                        {
                            return Ok(Value::Null);
                        }
                        ritual::descend(
                            serde_json::to_value(v).expect("step record serializes"),
                            &path[2..],
                            path,
                        )
                    }
                    None => Err(format!(
                        "`{}`: step `{id}` has not produced a value",
                        shown()
                    )),
                }
            }
            var => match self.frames.iter().rev().find_map(|f| f.vars.get(var)) {
                Some(v) => ritual::descend(v.clone(), &path[1..], path),
                None => Err(format!("`{}` is not a known reference", shown())),
            },
        }
    }
}

pub struct Finished {
    pub outcome: Outcome,
    pub result: Value,
    pub error: Option<String>,
}

pub struct Run {
    pub pact_call: bool,
    pub job_claim: Option<crate::jobs::Claim>,
    pub core: Arc<Core>,
    pub id: String,
    /// Root summon id of the execution tree; fences are keyed under this so
    /// child writes survive revive and recast.
    pub root_id: String,
    /// Stable hierarchical prefix for fence keys (e.g. `call>`, `batch[2]/`).
    pub fence_prefix: String,
    pub def: Ritual,
    pub inputs: Value,
    pub model_override: Option<String>,
    pub settings_override: BTreeMap<String, Value>,
    pub meters: Vec<Arc<Meter>>,
    pub selected: Arc<Mutex<HashSet<String>>>,
    pub cancel: Arc<AtomicBool>,
    pub grants: Arc<Vec<Grant>>,
    pub depth: u32,
    pub io: Arc<dyn Io>,
    pub models_used: Arc<Mutex<BTreeSet<String>>>,
    /// The directly invoked ritual, whose standing grants this summon uses.
    pub root_ritual: String,
    /// Canonical principal that started this run.
    pub(crate) principal: crate::core::principal::PrincipalId,
    /// Original run's recorded principal when this run continues earlier work
    /// (`revive`/`recast`), or `None` for fresh runs or runs whose original
    /// predated principal recording.
    pub(crate) on_behalf: Option<crate::core::principal::PrincipalId>,
    pub done: u64,
    pub total: u64,
    /// What the ritual's `finally` steps did, once they have run.
    pub finally_report: Option<Value>,
}

/// At most `max` characters of `s`, marked when cut.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max - 1).collect::<String>())
    } else {
        s.to_string()
    }
}

fn brief(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 96 {
        format!("{}…", s.chars().take(95).collect::<String>())
    } else {
        s
    }
}

impl Run {
    fn emit(&self, kind: &str, text: impl Into<String>, data: Value) {
        self.core.emit(&self.id, kind, &text.into(), data);
    }

    /// Count a step that is not pure. Work done since a count was taken is
    /// recomputable (and its bookkeeping need not be synced on its own)
    /// only while the count is unchanged.
    fn mark_impure(&self) {
        if let Some(root) = self.meters.last() {
            root.impure.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn impure_count(&self) -> u64 {
        self.meters.last().map_or(0, |m| m.impure.load(Ordering::SeqCst))
    }

    /// A record of recomputable work; see `Core::emit_with`.
    fn emit_light(&self, kind: &str, text: impl Into<String>, data: Value) {
        self.core.emit_with(&self.id, kind, &text.into(), data, false);
    }

    /// Pre-execution principal guard: verifies via `Core::authorize_run_act`
    /// that the run's recorded principal (and `on_behalf`, when present)
    /// currently permit the requested reagent operation on this step's own
    /// ritual before any side effects, probes, petitions, or fences occur.
    /// Denials are recorded to the tamper-evident `audit_log` and emitted as
    /// `rbac.denied` events.
    fn guard_reagent_rbac(&self, sid: &str, op: &str, effect: &str) -> Result<Vec<Grant>, Fail> {
        use crate::core::principal::Act;
        let (reagent, op_action) = op
            .split_once('.')
            .ok_or_else(|| Fail::Denied(format!("bad reagent operation `{op}`")))?;
        let record_denial = |denied: &crate::core::principal::PrincipalId, reason: String| -> Fail {
            let actor = denied.to_string();
            let audit_action = match self.core.org_mode() {
                Ok(crate::core::org::OrgMode::Active) | Err(_) => "org.denied",
                Ok(crate::core::org::OrgMode::Off | crate::core::org::OrgMode::Initialized) => {
                    "rbac.reagent_denied"
                }
            };
            let event_text = format!("{sid}: {op} denied by RBAC ({reason})");
            self.core.record_audit_and_event(
                &self.id,
                &actor,
                audit_action,
                op,
                "denied",
                json!({
                    "summon": self.id,
                    "ritual": self.root_ritual,
                    "step": sid,
                    "effect": effect,
                    "reason": reason,
                }),
                "rbac.denied",
                &event_text,
                json!({"step": sid, "operation": op, "actor": actor, "reason": reason}),
            );
            Fail::Denied(format!(
                "actor `{actor}` is not permitted to invoke `{op}`: {reason}"
            ))
        };
        let step_ritual = self.def.ritual.as_str();
        if effect == "pure" {
            let need = reagent::need(reagent, op_action, &[], &[]);
            let act = Act::Op {
                ritual: step_ritual,
                need: &need,
                effect,
            };
            if let Err((denied, err)) =
                self.core
                    .authorize_principals(&self.principal, self.on_behalf.as_ref(), &act)
            {
                return Err(record_denial(denied, err.message));
            }
            return Ok(self.grants.as_ref().clone());
        }
        let matching: Vec<&Grant> = self
            .grants
            .iter()
            .filter(|g| g.reagent == reagent && g.action == op_action)
            .collect();
        if !matching.is_empty() {
            let mut any_ok = false;
            let mut last_denied = None;
            for g in matching {
                let act = Act::Op {
                    ritual: step_ritual,
                    need: g,
                    effect,
                };
                match self
                    .core
                    .authorize_principals(&self.principal, self.on_behalf.as_ref(), &act)
                {
                    Ok(()) => any_ok = true,
                    Err((denied, err)) => last_denied = Some((denied, err.message)),
                }
            }
            if !any_ok {
                let (denied, reason) = last_denied.unwrap();
                return Err(record_denial(denied, reason));
            }
        } else {
            let need = reagent::need(reagent, op_action, &[], &[]);
            let act = Act::Op {
                ritual: step_ritual,
                need: &need,
                effect,
            };
            if let Err((denied, err)) =
                self.core
                    .authorize_principals(&self.principal, self.on_behalf.as_ref(), &act)
            {
                return Err(record_denial(denied, err.message));
            }
        }
        let allowed: Vec<Grant> = self
            .grants
            .iter()
            .filter(|g| {
                let g_effect = reagent::tool_meta(Some(&self.core.cfg), &g.reagent, &g.action)
                    .map(|t| t.effect)
                    .unwrap_or("write");
                let act = Act::Op {
                    ritual: step_ritual,
                    need: g,
                    effect: g_effect,
                };
                self.core.authorize_run_act(self, &act).is_ok()
            })
            .cloned()
            .collect();
        Ok(allowed)
    }

    fn check_run_model_authority(&self, sid: &str, model: &str) -> Result<(), Fail> {
        use crate::core::principal::Act;
        backend::split_model(model).map_err(Fail::Failed)?;
        let act = Act::Model {
            ritual: &self.def.ritual,
            model,
        };
        if let Err((denied, err)) =
            self.core
                .authorize_principals(&self.principal, self.on_behalf.as_ref(), &act)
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

    fn check_live(&self) -> Result<(), Fail> {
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

    fn admit_tools(&self, n: u64) -> Result<(), Fail> {
        static ADMIT_TOOLS_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ADMIT_TOOLS_LOCK.lock().unwrap();
        self.check_live()?;
        for m in &self.meters {
            if m.max_tool_calls
                .is_some_and(|limit| m.tool_calls.load(Ordering::SeqCst).saturating_add(n) > limit)
            {
                return Err(Fail::Exhausted(
                    "tool call limit reached (including verification)".into(),
                ));
            }
        }
        for m in &self.meters {
            m.tool_calls.fetch_add(n, Ordering::SeqCst);
        }
        Ok(())
    }

    fn admit_item(&self) -> Result<(), Fail> {
        static ADMIT_ITEMS_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ADMIT_ITEMS_LOCK.lock().unwrap();
        for m in &self.meters {
            if m.max_items
                .is_some_and(|limit| m.items.load(Ordering::SeqCst) >= limit)
            {
                return Err(Fail::Exhausted("item limit reached".into()));
            }
        }
        for m in &self.meters {
            m.items.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    fn admit_request(&self) -> Result<(), Fail> {
        static ADMIT_REQUESTS_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ADMIT_REQUESTS_LOCK.lock().unwrap();
        for meter in &self.meters {
            meter.check()?;
        }
        self.check_live()?;
        // Admission consumes a request even when the backend fails or times
        // out; a failed attempt must not become a free implicit retry.
        for meter in &self.meters {
            meter.requests.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    fn fork_worker(&self) -> Self {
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
            depth: self.depth,
            io: self.io.clone(),
            models_used: self.models_used.clone(),
            root_ritual: self.root_ritual.clone(),
            principal: self.principal.clone(),
            on_behalf: self.on_behalf.clone(),
            done: 0,
            total: 0,
            finally_report: None,
        }
    }

    fn request_limits(&self) -> (Option<Duration>, Option<u64>) {
        let now = Instant::now();
        let timeout = self
            .meters
            .iter()
            .filter_map(|m| m.deadline)
            .map(|d| d.saturating_duration_since(now))
            .min();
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
    fn checkpoint_top(&self, frame: &Frame, step: &Step, durable: bool) {
        let mut ids = Vec::new();
        frame_ids(step, &mut ids);
        let rows: Vec<(&String, &StepRecord)> =
            ids.iter().filter_map(|id| frame.steps.get_key_value(id)).collect();
        for (n, (id, record)) in rows.iter().enumerate() {
            self.core.save_checkpoint_with(
                &self.id,
                &format!("top#{id}"),
                &json!(record),
                durable && n + 1 == rows.len(),
            );
        }
    }

    pub fn execute(&mut self) -> Finished {
        // Blocking work inside steps (commands, servers, model requests)
        // watches this run's cancel signal.
        let _cancel = crate::cancel::enter(self.cancel.clone());
        let mut scope = Scope {
            inputs: self.inputs.clone(),
            frames: vec![Frame::default()],
        };
        for meter in &self.meters {
            if let Err(error) = meter.check_limits() {
                return self.finish_main(Err(error), &scope);
            }
        }
        if self.depth == 0 {
            match self.core.load_checkpoints(&self.id) {
                Ok(map) => {
                    let (steps, abstained) = checkpointed_top(&map);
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
        let ran = plan::compile(&self.def.steps)
            .map_err(Fail::Failed)
            .and_then(|steps| self.run_steps(&steps, &mut scope));
        let ran = ran.and_then(|_| self.check_live());
        let fin = self.finish_main(ran, &scope);
        if self.def.finally.is_empty() {
            return fin;
        }
        self.run_finally(fin, &mut scope)
    }

    /// Per-item accounting from any iteration, so a partial batch can never
    /// present itself as a complete one. Completed child rituals and model
    /// calls are kept too: they are the costly work, and a cheap later step
    /// running out must not throw them away.
    fn partial(scope: &Scope) -> Map<String, Value> {
        scope.frames[0]
            .steps
            .iter()
            .filter_map(|(k, v)| match v.kind {
                StepKind::Each => Some((k.clone(), json!({"items": v.output, "counts": v.counts}))),
                StepKind::Ritual | StepKind::Model => {
                    Some((k.clone(), json!({"status": v.status, "output": v.output})))
                }
                _ => None,
            })
            .collect()
    }

    fn finish_main(&self, ran: Result<(), Fail>, scope: &Scope) -> Finished {
        let partial = Self::partial(scope);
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
                    Ok(result) => Finished {
                        outcome: if scope.frames[0].abstained {
                            Outcome::Abstained
                        } else {
                            Outcome::Returned
                        },
                        result,
                        error: None,
                    },
                    Err(e) => Finished {
                        outcome: Outcome::Failed,
                        result: json!({"partial": partial}),
                        error: Some(format!("return value: {e}")),
                    },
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
    fn run_finally(&mut self, fin: Finished, scope: &mut Scope) -> Finished {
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
        });
        let meters = std::mem::replace(&mut self.meters, vec![cleanup.clone()]);
        let cancel = std::mem::replace(&mut self.cancel, Arc::new(AtomicBool::new(false)));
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
            if let Ok(main) = plan::compile(&self.def.steps) {
                let mut ids = Vec::new();
                main.iter().for_each(|s| frame_ids(s, &mut ids));
                for id in ids {
                    scope.frames[0].steps.entry(id).or_insert_with(|| {
                        StepRecord::new(StepStatus::Skipped, StepKind::Skipped, Value::Null)
                    });
                }
            }
            plan::compile(&self.def.finally)
                .map_err(Fail::Failed)
                .and_then(|steps| self.run_steps(&steps, scope))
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
            if !cleanup.cost_known.load(Ordering::SeqCst) {
                m.cost_known.store(false, Ordering::SeqCst);
            }
        }
        self.meters[0].impure.fetch_add(delta(&cleanup.impure, start.3), Ordering::SeqCst);
        if dr > 0 {
            let cost = self.meters[0].cost_known.load(Ordering::SeqCst).then(|| load(&self.meters[0].cost_microusd));
            self.core.usage(&self.id, load(&self.meters[0].requests), load(&self.meters[0].tokens), cost);
        }
        let mut finally_ids = Vec::new();
        if let Ok(steps) = plan::compile(&self.def.finally) {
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

    fn run_with_recovery<F>(
        &mut self,
        sid: &str,
        retry: u32,
        fallback: &[Step],
        scope: &mut Scope,
        mut attempt: F,
    ) -> Result<(Value, bool), Fail>
    where
        F: FnMut(&mut Self, &mut Scope) -> Result<(Value, bool), Fail>,
    {
        for try_idx in 0..=retry {
            self.check_live()?;
            match attempt(self, scope) {
                Ok(res) => return Ok(res),
                Err(f @ (Fail::Exhausted(_) | Fail::Cancelled | Fail::Denied(_) | Fail::Stale { .. })) => {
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
                        scope.frames.push(Frame::default());
                        let ran = self.run_steps(fallback, scope);
                        let frame = scope.frames.pop().unwrap();
                        ran?;
                        let last_out = fallback
                            .last()
                            .and_then(|last| last.id())
                            .and_then(|id| frame.steps.get(id))
                            .map(|rec| rec.output.clone())
                            .unwrap_or(Value::Null);
                        return Ok((last_out, frame.abstained));
                    }
                    self.emit_light("step.error", format!("{sid}: {}", f.message()), json!({"step":sid}));
                    return Err(f);
                }
            }
        }
        unreachable!()
    }

    fn run_steps(&mut self, steps: &[Step], scope: &mut Scope) -> Result<(), Fail> {
        for (step_idx, s) in steps.iter().enumerate() {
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
                            grants: &self.grants,
                            deadline: None,
                            on_item: None,
                            selected: &self.selected,
                            expected_digest: None,
                            config: Some(&self.core.cfg),
                            summon_id: Some(&self.id),
                            floor: None,
                        };
                        reagent::adopt(&op.operation, &scope.frames[0].steps[&id].output, &auth);
                    }
                }
                continue;
            }
            match s {
                Step::Operation(s) => {
                    let mut direct = false;
                    let (out, abstained) = self.run_with_recovery(
                        s.id.as_deref().unwrap_or(&s.operation),
                        s.retry,
                        &s.fallback,
                        scope,
                        |this, sc| {
                            let v = this.operation(s, step_idx, sc)?;
                            direct = true;
                            Ok((v, false))
                        },
                    )?;
                    let kind = if s.operation.starts_with("data.") {
                        StepKind::Pure
                    } else {
                        StepKind::Operation
                    };
                    let frame = scope.frames.last_mut().unwrap();
                    frame.abstained |= abstained;
                    let mut rec = StepRecord::new(StepStatus::Returned, kind, out);
                    rec.direct = direct;
                    frame.steps.insert(id, rec);
                }
                Step::Model(s) => {
                    let (out, abstained) = self.run_with_recovery(
                        s.id.as_deref().unwrap_or("model"),
                        s.retry,
                        &s.fallback,
                        scope,
                        |this, sc| this.model(s, sc),
                    )?;
                    let frame = scope.frames.last_mut().unwrap();
                    frame.abstained |= abstained;
                    frame.steps.insert(
                        id,
                        StepRecord::new(
                            if abstained {
                                StepStatus::Abstained
                            } else {
                                StepStatus::Returned
                            },
                            StepKind::Model,
                            out,
                        ),
                    );
                }
                Step::Ritual(s) => {
                    let (out, abstained) = self.child(s, step_idx, scope)?;
                    let frame = scope.frames.last_mut().unwrap();
                    frame.abstained |= abstained;
                    frame.steps.insert(
                        id,
                        StepRecord::new(
                            if abstained {
                                StepStatus::Abstained
                            } else {
                                StepStatus::Returned
                            },
                            StepKind::Ritual,
                            out,
                        ),
                    );
                }
                Step::Each(s) => self.each(s, step_idx, scope)?,
                Step::If(s) => {
                    let taken = ritual::eval(&s.condition, scope)
                        .map_err(Fail::Failed)?
                        .as_bool()
                        .ok_or_else(|| Fail::Failed("a condition must be boolean".into()))?;
                    self.emit_light(
                        if taken { "branch.then" } else { "branch.else" },
                        format!("{} = {taken}; {} selected", s.condition_source, if taken { "then" } else { "else" }),
                        json!({"step": s.id.as_ref().unwrap_or(&s.condition_source), "taken": taken}),
                    );
                    let (run, skip) = if taken {
                        (&s.then, &s.otherwise)
                    } else {
                        (&s.otherwise, &s.then)
                    };
                    mark_skipped(skip, &mut scope.frames.last_mut().unwrap().steps);
                    self.run_steps(run, scope)?;
                }
            }
            if top_level {
                self.checkpoint_top(&scope.frames[0], s, self.impure_count() != impure_before);
            }
        }
        Ok(())
    }

    /// Charges an operation's declared price (`costs:` in config.yaml) to this run
    /// and every ancestor, refusing it if any cost ceiling would be passed.
    /// Called once the operation is authorized, before it runs or is held.
    fn charge_price(&self, sid: &str, op: &str, args: &Value) -> Result<(), Fail> {
        let Some((key, price)) = self.core.cfg.operation_cost(op, args) else {
            return Ok(());
        };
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
        let m = &self.meters[0];
        let load = |a: &AtomicU64| a.load(Ordering::SeqCst);
        let cost = m.cost_known.load(Ordering::SeqCst).then(|| load(&m.cost_microusd));
        self.core.usage(&self.id, load(&m.requests), load(&m.tokens), cost);
        self.emit(
            "op.priced",
            format!("{sid}: {op} charged {}", crate::util::fmt_cost_microusd(price)),
            json!({"step": sid, "operation": op, "price": key, "cost_microusd": price}),
        );
        Ok(())
    }

    fn operation(&mut self, s: &plan::Operation, step_idx: usize, scope: &mut Scope) -> Result<Value, Fail> {
        let op = s.operation.as_str();
        let sid = s.id.as_deref().unwrap_or(op);
        let site = match s.id.as_deref() {
            Some(name) => name.to_string(),
            None => format!("#{step_idx}:{op}"),
        };
        let fence_step = if self.fence_prefix.is_empty() {
            site
        } else {
            format!("{}{}", self.fence_prefix, site)
        };
        let (reagent, tool) = op
            .split_once('.')
            .ok_or_else(|| Fail::Failed(format!("bad operation `{op}`")))?;
        let object = |m: &BTreeMap<String, Value>| Value::Object(m.clone().into_iter().collect());
        let render = |v: Value, scope: &Scope| {
            ritual::render_value(&v, scope).map_err(|e| Fail::Failed(format!("{op}: {e}")))
        };
        let mut raw_args = object(&s.arguments);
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
        let grants = self.guard_reagent_rbac(sid, op, effect)?;
        if !matches!(effect, "read" | "pure") && scope.frames.iter().any(|f| f.abstained) {
            return Err(Fail::Denied(
                "an abstained result cannot authorize a write in this scope".into(),
            ));
        }
        let check = match &s.verify {
            Some(v) => Some(reagent::Check {
                observe: v.observe.clone(),
                arguments: render(object(&v.arguments), scope)?,
                expect: render(object(&v.expect), scope)?,
            }),
            None => None,
        };
        let step_hold = match &s.hold {
            None => false,
            Some(h) => match render(h.clone(), scope)? {
                Value::Bool(b) => b,
                other => {
                    return Err(Fail::Failed(format!(
                        "step {sid}: `hold` must be true or false, found {other}"
                    )))
                }
            },
        };

        // Under a pact, the caller may also have to approve this step, when
        // its condition (computed by this ritual) is true. It adds to the
        // step's own hold, never replaces it.
        let pact = self.core.pact_hold_for(&self.id, self.depth, sid);
        let caller_hold = match pact.as_ref().and_then(|(_, when)| when.clone()) {
            None => false,
            Some(w) => match render(w, scope)? {
                Value::Bool(b) => b,
                other => {
                    return Err(Fail::Failed(format!(
                        "step {sid}: the pact's caller hold must be true or false, found {other}"
                    )))
                }
            },
        };
        let is_write = !matches!(effect, "read" | "pure");
        let simulated_io = self.io.simulates(op, Some(&self.core.cfg));
        let (floor_seen, floor_denied_in_sim) = if is_write {
            let probe_auth = Authority {
                grants: &grants,
                deadline: self.meters.iter().filter_map(|m| m.deadline).min(),
                on_item: None,
                selected: &self.selected,
                expected_digest: None,
                config: Some(&self.core.cfg),
                summon_id: Some(&self.id),
                floor: None,
            };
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
        // (`!any`) is held rather than treated as `never`.
        let floor_hold = is_write
            && !floor_denied_in_sim
            && (floor_seen.hold == crate::ritual::Floor::Always || !floor_seen.any);
        let mut held_by: Vec<&'static str> = Vec::new();
        if floor_hold {
            held_by.push("floor");
        }
        if step_hold {
            held_by.push("step");
        }
        if caller_hold {
            held_by.push("pact_caller");
        }
        let callee_hold = step_hold || floor_hold;
        let tag = pact
            .filter(|_| callee_hold || caller_hold)
            .map(|(tag, _)| (tag, callee_hold, caller_hold));
        let hold = callee_hold || caller_hold;
        // A simulated run never files a petition: the held write is
        // authorized and recorded as simulated, with `would_hold`.
        let would_hold = hold && simulated_io;
        if hold && !would_hold {
            return self.hold_operation(
                s, sid, op, effect, &args, check.as_ref(), &grants,
                tag.as_ref().map(|(t, callee, caller)| (t, *callee, *caller)),
                &held_by,
                scope,
            );
        }

        self.admit_tools(1 + u64::from(check.is_some()))?;
        let on_item = || {
            self.check_live()?;
            self.admit_item()?;
            if matches!(op, "data.map" | "data.fold") {
                self.admit_tools(1)?;
            }
            Ok(())
        };
        let live_floor = std::sync::Mutex::new(reagent::FloorSeen {
            refuse_always: is_write && !hold && !simulated_io,
            ..reagent::FloorSeen::default()
        });
        let auth = Authority {
            grants: &grants,
            deadline: self.meters.iter().filter_map(|m| m.deadline).min(),
            on_item: Some(&on_item),
            selected: &self.selected,
            expected_digest: None,
            config: Some(&self.core.cfg),
            summon_id: Some(&self.id),
            floor: if is_write && !hold && !simulated_io {
                Some(&live_floor)
            } else {
                None
            },
        };
        self.check_live()?;
        let fence_key = if is_write && !self.io.simulates(op, Some(&self.core.cfg)) {
            reagent::authorize(self.core.cfg.mail_root.as_deref(), op, &args, &auth)?;
            self.check_live()?;
            self.charge_price(sid, op, &args)?;
            match self
                .core
                .fence_acquire(&self.root_id, &fence_step, op, effect, &args)
                .map_err(|e| Fail::Failed(e.message))?
            {
                crate::core::FenceAcquire::Cached { output, evidence } => {
                    self.emit(
                        "op.fenced",
                        format!("{op} {sid} → cached (already applied)"),
                        json!({"step": sid, "operation": op, "state": "cached", "evidence": evidence}),
                    );
                    scope
                        .frames
                        .last_mut()
                        .unwrap()
                        .effects
                        .push(EffectRecord::Applied {
                            step: sid.into(),
                            operation: op.into(),
                            evidence,
                        });
                    return Ok(output);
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
            if self.core.cfg.operation_cost(op, &args).is_some() {
                reagent::authorize(self.core.cfg.mail_root.as_deref(), op, &args, &auth)?;
                self.charge_price(sid, op, &args)?;
            }
            None
        };
        let pure = effect == "pure";
        // A pure step has nothing to fence or reconcile, so it needs no
        // intent record ahead of its result.
        if !pure {
            self.emit(
                "op.intent",
                format!("{sid}: dispatch {op}"),
                json!({"step":sid,"operation":op,"arguments":args,"effect":effect,"fence_key":fence_key}),
            );
        }
        match reagent::perform(
            self.core.cfg.mail_root.as_deref(),
            op,
            &args,
            check.as_ref(),
            &auth,
            self.io.as_ref(),
        ) {
            Ok((out, evidence)) => self.record_operation_ok(
                sid, op, tool, effect, &args, check.as_ref(), would_hold,
                fence_key.as_deref(), out, evidence, scope,
            ),
            Err(f) => self.record_operation_err(
                sid, op, effect, &args, fence_key.as_deref(), f, scope,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn hold_operation(
        &mut self,
        s: &plan::Operation,
        sid: &str,
        op: &str,
        effect: &str,
        args: &Value,
        check: Option<&reagent::Check>,
        grants: &[Grant],
        tag: Option<(&crate::core::pacts::PactTag, bool, bool)>,
        held_by: &[&str],
        scope: &mut Scope,
    ) -> Result<Value, Fail> {
        let deadline = self.meters.iter().filter_map(|m| m.deadline).min();
        reagent::authorize(
            self.core.cfg.mail_root.as_deref(),
            op,
            args,
            &Authority {
                grants,
                deadline,
                on_item: None,
                selected: &self.selected,
                expected_digest: None,
                config: Some(&self.core.cfg),
                summon_id: Some(&self.id),
                floor: None,
            },
        )?;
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
        let floor_held = held_by.contains(&"floor");
        if unbound && !s.unbound && !floor_held {
            return Err(Fail::Invalid(format!(
                "step {sid} hold: `{op}` has no target binding. Explicitly set `unbound: true` to allow an unbound petition."
            )));
        }
        self.check_live()?;
        let frame = scope.frames.last().unwrap();
        let because: Map<String, Value> = frame
            .steps
            .iter()
            .filter(|(_, v)| v.kind.produces_result())
            .map(|(k, v)| (k.clone(), v.output.clone()))
            .collect();
        let selection: Vec<String> = self.selected.lock().unwrap().iter().cloned().collect();
        let pid = self
            .core
            .propose(
                &self.id,
                &self.root_ritual,
                sid,
                op,
                effect,
                args,
                check,
                &selection,
                &Value::Object(because),
                grants,
                digest.as_deref(),
                s.unbound,
                tag,
                s.petition_ttl,
                held_by,
            )
            .map_err(|e| Fail::Failed(e.message))?;
        self.emit(
            "held",
            format!("{op} {} held as petition {pid}", brief(args)),
            json!({"step": sid, "petition": pid, "operation": op, "arguments": args, "state": "held", "unbound": unbound, "held_by": held_by}),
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

    #[allow(clippy::too_many_arguments)]
    fn record_operation_ok(
        &mut self,
        sid: &str,
        op: &str,
        tool: &str,
        effect: &str,
        args: &Value,
        check: Option<&reagent::Check>,
        would_hold: bool,
        fence_key: Option<&str>,
        out: Value,
        evidence: Evidence,
        scope: &mut Scope,
    ) -> Result<Value, Fail> {
        if let Some(fk) = fence_key {
            if !matches!(evidence, Evidence::Simulated { .. }) {
                self.core.fence_complete(fk, &out, &evidence);
            }
        }
        let is_cmd = op.starts_with("cmd.") && tool != "list";
        let shown = match (&out, tool) {
            (Value::Array(a), _) => format!("{} items", a.len()),
            _ if is_cmd => format!(
                "exit {}, {} chars",
                out["code"],
                out["stdout"].as_str().map(|t| t.chars().count()).unwrap_or(0)
            ),
            (_, "read") => format!(
                "{} chars",
                out["text"].as_str().map(|t| t.chars().count()).unwrap_or(0)
            ),
            _ => brief(&out),
        };
        let simulated = matches!(evidence, Evidence::Simulated { .. });
        let state = if simulated { "simulated" } else { "applied" };
        let text = format!("{op} {} → {shown}", brief(args));
        if effect == "pure" {
            let mut ev = serde_json::to_value(&evidence).expect("evidence serializes");
            if let Some(o) = ev.get_mut("observed") {
                *o = digest_large(o);
            }
            self.emit_light(
                "op",
                text,
                json!({"step": sid, "operation": op, "arguments": digest_large(args), "effect": effect, "state": state, "evidence": ev}),
            );
            return Ok(out);
        }
        let mut data = json!({"step": sid, "operation": op, "arguments": args, "effect": effect, "state": state, "evidence": evidence});
        if would_hold {
            data["would_hold"] = json!(true);
        }
        if is_cmd && !simulated {
            data["code"] = out["code"].clone();
            data["stderr_tail"] = json!(crate::trial_reagent::tail_within(
                out["stderr"].as_str().unwrap_or(""),
                15,
                crate::trial_reagent::TAIL_BYTES,
            ));
        }
        self.emit("op", text, data);
        if !matches!(effect, "read" | "pure") {
            if simulated {
                if check.is_some() {
                    self.emit(
                        "check",
                        format!("{sid} check skipped: simulated"),
                        json!({"step": sid, "state": "simulated"}),
                    );
                }
            } else if check.is_some() {
                self.emit(
                    "check",
                    format!(
                        "{sid} verified: {} observed {}",
                        evidence.observation().map(|(by, _)| by).unwrap_or(""),
                        evidence
                            .observation()
                            .map(|(_, v)| brief(v))
                            .unwrap_or_default()
                    ),
                    serde_json::to_value(&evidence).expect("evidence serializes"),
                );
            }
            let record = if simulated {
                EffectRecord::Simulated {
                    step: sid.into(),
                    operation: op.into(),
                    evidence,
                    would_hold,
                }
            } else {
                EffectRecord::Applied {
                    step: sid.into(),
                    operation: op.into(),
                    evidence,
                }
            };
            scope.frames.last_mut().unwrap().effects.push(record);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_operation_err(
        &mut self,
        sid: &str,
        op: &str,
        effect: &str,
        args: &Value,
        fence_key: Option<&str>,
        f: Fail,
        scope: &mut Scope,
    ) -> Result<Value, Fail> {
        if let Some(fk) = fence_key {
            if matches!(f, Fail::Invalid(_) | Fail::Denied(_)) {
                self.core.fence_clear(fk);
            } else {
                self.core.fence_fail(fk, &f.message());
            }
        }
        let kind = if matches!(f, Fail::Unverified(_)) {
            "check.failed"
        } else {
            "op.refused"
        };
        let f = match f {
            Fail::Invalid(msg) if op.starts_with("data.") && !msg.starts_with(&format!("step {sid}:")) => {
                Fail::Invalid(format!("step {sid}: {msg}"))
            }
            other => other,
        };
        self.emit(
            kind,
            format!("{op} {}: {}", brief(args), f.message()),
            json!({"step": sid, "operation": op, "arguments": args, "effect": effect}),
        );
        if matches!(f, Fail::Unverified(_)) {
            scope
                .frames
                .last_mut()
                .unwrap()
                .effects
                .push(EffectRecord::Unverified {
                    step: sid.into(),
                    operation: op.into(),
                    error: f.message(),
                });
        }
        Err(f)
    }

    /// Resolve a model step's `images` to verified bytes, adding an image
    /// part to `manifest` for each. A handle counts only if `sight` issued it
    /// in this run, the run's grants still cover its file, and the file still
    /// holds the bytes it was issued for.
    fn step_images(
        &self,
        sid: &str,
        images: Option<&ritual::Images>,
        scope: &Scope,
        manifest: &mut Vec<Value>,
    ) -> Result<Vec<backend::ImagePart>, Fail> {
        use crate::reagents::sight_reagent::{issue_key, load_verified, sniff};
        let Some(images) = images else {
            return Ok(Vec::new());
        };
        let render = |r: &String| {
            ritual::render_value(&Value::String(r.clone()), scope)
                .map_err(|e| Fail::Failed(format!("step {sid} images: {e}")))
        };
        let handles: Vec<Value> = match images {
            ritual::Images::One(r) => match render(r)? {
                Value::Array(list) => list,
                one => vec![one],
            },
            ritual::Images::Many(rs) => rs.iter().map(render).collect::<Result<_, _>>()?,
        };
        if handles.iter().any(|h| h.get("kind").and_then(Value::as_str) != Some("image")) {
            return Err(Fail::Invalid(format!(
                "step {sid}: images entry is not an image handle"
            )));
        }
        let (max_bytes, max_per_step) = self.core.cfg.sight_limits();
        if handles.len() > max_per_step {
            return Err(Fail::Invalid(format!(
                "step {sid}: {} images; at most {max_per_step} are allowed per step",
                handles.len()
            )));
        }
        {
            let selected = self.selected.lock().unwrap();
            if !handles
                .iter()
                .all(|h| issue_key(h).is_some_and(|k| selected.contains(&k)))
            {
                return Err(Fail::Denied(format!(
                    "step {sid}: image was not read by sight in this run"
                )));
            }
        }
        let mut parts = Vec::with_capacity(handles.len());
        for h in &handles {
            // `issue_key` succeeded, so these are strings.
            let root = h["root"].as_str().unwrap_or_default();
            let path = h["path"].as_str().unwrap_or_default();
            // A handle recorded over the limit is refused without reading it:
            // the limit is a property of the step, not of a changed file.
            let recorded = h.get("bytes").and_then(Value::as_u64).ok_or_else(|| {
                Fail::Invalid(format!("step {sid}: images entry is not an image handle"))
            })?;
            if recorded > max_bytes {
                return Err(Fail::Invalid(format!(
                    "step {sid}: image `{path}` is {recorded} bytes, over the {max_bytes}-byte limit for model steps"
                )));
            }
            let grants = self.guard_reagent_rbac(sid, "sight.read_image", "read")?;
            let auth = Authority {
                grants: &grants,
                deadline: self.meters.iter().filter_map(|m| m.deadline).min(),
                on_item: None,
                selected: &self.selected,
                expected_digest: None,
                config: Some(&self.core.cfg),
                summon_id: Some(&self.id),
                floor: None,
            };
            reagent::authorize(
                self.core.cfg.mail_root.as_deref(),
                "sight.read_image",
                &json!({"root": root, "path": path}),
                &auth,
            )
            .map_err(|e| {
                let why = match e {
                    Fail::Denied(m) | Fail::Invalid(m) | Fail::Failed(m) => m,
                    other => other.message(),
                };
                Fail::Denied(format!(
                    "step {sid}: image `{path}` is not readable under this run's grants: {why}"
                ))
            })?;
            let in_step = |m: String| format!("step {sid}: {m}");
            // Never `Exhausted`: a changed or grown file is a stale image.
            let bytes = load_verified(h, max_bytes).map_err(|e| match e {
                Fail::Invalid(m) => Fail::Invalid(in_step(m)),
                Fail::Denied(m) => Fail::Denied(in_step(m)),
                other => Fail::Failed(in_step(other.message())),
            })?;
            let (mime, width, height) = sniff(&bytes).map_err(|e| Fail::Invalid(in_step(e.message())))?;
            let sha256 = h["sha256"].as_str().unwrap_or_default().to_string();
            manifest.push(json!({
                "part": "image", "sha256": sha256, "path": path, "mime": mime,
                "width": width, "height": height, "bytes": bytes.len(),
            }));
            parts.push(backend::ImagePart { sha256, mime: mime.into(), bytes });
        }
        Ok(parts)
    }

    fn model(&mut self, s: &plan::Model, scope: &Scope) -> Result<(Value, bool), Fail> {
        self.mark_impure();
        let m = &s.model;
        let sid = s.id.as_deref().unwrap_or("model");
        let model = match (&m.one_of, &m.choose) {
            // A routed step: the choice must be a member of the fixed set,
            // which an invocation override does not change.
            (Some(set), Some(choose)) => {
                let chosen = ritual::render_value(&Value::String(choose.clone()), scope)
                    .map_err(|e| Fail::Failed(format!("step {sid} choose: {e}")))?;
                match chosen {
                    Value::String(c) if set.contains(&c) => c,
                    other => {
                        return Err(Fail::Invalid(format!(
                            "step {sid}: `choose` gave `{}`, which is not one of {}",
                            other.as_str().map(String::from).unwrap_or_else(|| other.to_string()),
                            set.join(", ")
                        )))
                    }
                }
            }
            _ => plan::fixed_model(m, &self.def, self.model_override.as_deref())
                .map(str::to_owned)
                .ok_or_else(|| Fail::Failed(format!("step {sid}: no model")))?,
        };

        self.check_run_model_authority(sid, &model).inspect_err(|err| {
            if matches!(err, Fail::Denied(_)) {
                self.emit("rbac.denied", err.message(), json!({"step": sid, "model": model}));
            }
        })?;

        // Stable content first, so a backend can reuse its evaluation of the
        // shared prefix across fresh contexts.
        let mut system = m
            .instructions
            .clone()
            .unwrap_or_default()
            .trim()
            .to_string();
        let mut manifest = Vec::new();
        if !system.is_empty() {
            manifest.push(json!({"part": "instructions", "chars": system.chars().count()}));
        }
        for b in &m.bind {
            let binding = self
                .def
                .bindings
                .get(b)
                .ok_or_else(|| Fail::Failed(format!("step {sid}: unknown binding `{b}`")))?;
            let content = binding.content.as_deref().unwrap_or("");
            system.push_str(&format!("\n\n## {b}\n\n{}", content.trim()));
            manifest.push(json!({"part": "binding", "name": b, "hash": binding.hash, "chars": content.chars().count()}));
        }
        let user = ritual::plain_string(
            &ritual::render_template(&m.prompt, scope)
                .map_err(|e| Fail::Failed(format!("step {sid} prompt: {e}")))?,
        );
        manifest.push(json!({"part": "task", "chars": user.chars().count()}));
        // Every image is resolved, authorized and re-verified here, before a
        // request is admitted: a refused image spends nothing.
        let images = self.step_images(sid, m.images.as_ref(), scope, &mut manifest)?;
        let base_url = self.core.cfg.backend_url_for(&model);
        if !images.is_empty() && !self.io.offline() && !self.io.scripted() {
            backend::supports_images(&base_url, &model, self.request_limits().0)
                .map_err(|e| Fail::Failed(format!("step {sid}: {e}")))?;
        }

        let settings = plan::effective_settings(m, &self.def, &self.settings_override);

        let (timeout, max_output_tokens) = self.request_limits();
        if let Some((estimated_prompt_tokens, remaining_tokens)) =
            estimated_prompt_overrun(&system, &user, max_output_tokens)
        {
            let msg = format!(
                "step {sid}: estimated prompt size (~{estimated_prompt_tokens} tokens) exceeds remaining token mana ({remaining_tokens})"
            );
            self.emit(
                "model.refused",
                msg.clone(),
                json!({
                    "step": sid,
                    "model": model,
                    "estimated_prompt_tokens": estimated_prompt_tokens,
                    "remaining_tokens": remaining_tokens,
                }),
            );
            return Err(Fail::Exhausted(msg));
        }
        let (provider, model_name) = backend::split_model(&model).map_err(Fail::Failed)?;
        let level = backend::attunement_for(provider, model_name);
        let attunement = backend::attunement_evidence(level);
        let seed_warning = backend::attunement_seed_warning(provider, level, &settings);
        let cost_capped = self.meters.iter().any(|m| m.max_cost_microusd.is_some());
        let pricing = self.core.cfg.price_for(&model);
        if cost_capped && pricing.is_none() {
            let msg = format!(
                "step {sid}: model `{model}` has no entry in config.yaml `pricing:` and this run has a cost limit"
            );
            self.emit(
                "model.refused",
                msg.clone(),
                json!({"step": sid, "model": model, "reason": "unpriced_model"}),
            );
            return Err(Fail::Failed(msg));
        }
        let cap = backend::model_generation_cap(&self.core.cfg, &model, &settings, max_output_tokens)
            .ok()
            .flatten();
        let context_window = backend::resolve_context_window(
            &self.core.cfg,
            &model,
            &settings,
            !self.io.offline() && !self.io.scripted(),
            timeout,
        );
        let mut num_ctx = None;
        if let Some(ctx) = context_window {
            let schema_mode = level.and_then(|l| l.schema);
            let estimated_prompt_tokens = backend::estimate_prompt_tokens(
                &system,
                &user,
                m.schema.as_ref(),
                schema_mode,
                images.len(),
            );
            let output_allowance = cap.map_or(0, |c| c.tokens);
            let required = estimated_prompt_tokens.saturating_add(output_allowance.max(1));
            if required > ctx.tokens {
                let msg = format!(
                    "step {sid}: context_window_exceeded: estimated prompt (~{estimated_prompt_tokens} tokens at {} chars/token) + output allowance ({output_allowance} tokens) = {required} tokens exceeds `{model}` context window ({} tokens, from {})",
                    backend::CHARS_PER_TOKEN_ESTIMATE,
                    ctx.tokens,
                    ctx.source,
                );
                self.emit(
                    "model.refused",
                    msg.clone(),
                    json!({
                        "step": sid,
                        "model": model,
                        "reason": "context_window_exceeded",
                        "estimated_prompt_tokens": estimated_prompt_tokens,
                        "output_allowance": output_allowance,
                        "required_tokens": required,
                        "context_window": ctx.tokens,
                        "context_window_source": ctx.source,
                        "chars_per_token": backend::CHARS_PER_TOKEN_ESTIMATE,
                    }),
                );
                return Err(Fail::Failed(msg));
            }
            let output_room = cap.map_or(backend::UNCAPPED_OUTPUT_ROOM, |c| c.tokens);
            num_ctx = Some(backend::ollama_num_ctx(
                estimated_prompt_tokens.saturating_add(output_room),
                ctx.tokens,
            ));
        }
        self.admit_request()?;
        self.models_used.lock().unwrap().insert(model.clone());
        let req = ChatReq {
            model: model_name,
            system: &system,
            user: &user,
            schema: m.schema.as_ref(),
            schema_order: m.schema_order.as_ref(),
            settings: &settings,
            timeout,
            max_output_tokens,
            provider_output_tokens: self.core.cfg.provider_output_cap(&model),
            context_window: num_ctx,
            images: &images,
            resident: self.core.cfg.is_resident(&model),
        };
        let current_cost = if self.meters[0].cost_known.load(Ordering::SeqCst) {
            Some(self.meters[0].cost_microusd.load(Ordering::SeqCst))
        } else {
            None
        };
        self.core.usage(
            &self.id,
            self.meters[0].requests.load(Ordering::SeqCst),
            self.meters[0].tokens.load(Ordering::SeqCst),
            current_cost,
        );
        let payload = backend::payload(&model, &req).map_err(Fail::Failed)?;
        let enforcement = json!({
            "generation_cap": cap.map(|cap| cap.tokens),
            "generation_cap_source": cap.map(|cap| cap.source),
            "context_window": context_window.map(|w| w.tokens),
            "context_window_source": context_window.map(|w| w.source),
            "request_timeout_ms": timeout.map(|t| t.as_millis() as u64),
            "total_tokens": "reported after inference; an overrun rejects the result before dependent work",
        });
        let mut attempt = match cap {
            Some(cap) => format!("{sid}: inference admitted · generation cap {} ({})", cap.tokens, cap.source),
            None => format!("{sid}: inference admitted"),
        };
        if let Some(warning) = &seed_warning {
            attempt.push_str(" · ");
            attempt.push_str(warning);
        }
        let problems: Vec<_> = seed_warning.into_iter().collect();
        let site = if self.fence_prefix.is_empty() {
            sid.to_string()
        } else {
            format!("{}{sid}", self.fence_prefix)
        };
        let mut attempt_data = json!({"step":sid,"site":site,"model":model,"payload":payload,"schema":m.schema,"usage":"unknown until response",
            "mana_enforcement": enforcement, "attunement": attunement, "problems": problems});
        if let Some(order) = &m.schema_order {
            attempt_data["schema_order"] = json!(order);
        }
        self.emit("model.attempt", attempt, attempt_data);
        self.check_live()?;
        let resp = self
            .io
            .chat(&base_url, &model, &site, req)
            .map_err(|e| {
                self.emit(
                    "model.error",
                    format!("{sid}: {e}"),
                    json!({"step": sid, "site": site, "model": model}),
                );
                self.check_live().err().unwrap_or_else(|| chat_failure(sid, &e))
            })?;
        let tokens = resp.prompt_tokens + resp.output_tokens;
        let (turn_cost, cost_source) = model_turn_cost(pricing.as_ref(), &resp).map_err(Fail::Failed)?;
        for meter in &self.meters {
            meter.record_inference(tokens, turn_cost);
        }
        let persisted_cost = if self.meters[0].cost_known.load(Ordering::SeqCst) {
            Some(self.meters[0].cost_microusd.load(Ordering::SeqCst))
        } else {
            None
        };
        self.core.usage(
            &self.id,
            self.meters[0].requests.load(Ordering::SeqCst),
            self.meters[0].tokens.load(Ordering::SeqCst),
            persisted_cost,
        );
        let structure = if m.schema.is_none() {
            "none declared"
        } else if resp.schema_carried == "prompt" {
            "carried in the prompt by attunement, then checked"
        } else if resp.constrained {
            "enforced by decoder, then checked"
        } else {
            "checked afterward only"
        };
        let mut model_data = json!({
            "step": sid, "site": site, "model": model, "context": "fresh", "manifest": manifest,
            "payload": resp.payload, "schema": m.schema, "response": resp.content,
            "model_fingerprint": resp.fingerprint,
            "done_reason": resp.done_reason,
            "usage": {
                "prompt_tokens": resp.prompt_tokens,
                "output_tokens": resp.output_tokens,
                "confidence": resp.token_confidence,
                "cost_microusd": turn_cost,
                "cost_source": cost_source,
                "provider_cost_microusd": resp.provider_cost_microusd,
            },
            "timing_ms": {"load": resp.load_ms, "prompt": resp.prompt_ms, "eval": resp.eval_ms, "total": resp.total_ms},
            "structure": structure, "schema_carried": resp.schema_carried, "attunement": attunement,
            "problems": problems,
            "mana_enforcement": enforcement,
        });
        if let Some(order) = &m.schema_order {
            model_data["schema_order"] = json!(order);
        }
        self.emit(
            "model",
            format!("{sid} through {model}: {} tokens in, {} out, {:.1}s", resp.prompt_tokens, resp.output_tokens, resp.total_ms as f64 / 1000.0),
            model_data,
        );
        check_model_response(sid, &model, &settings, cap, &resp, max_output_tokens.is_some() || cost_capped)?;
        self.check_live()?;

        let output = match &m.schema {
            Some(schema) => {
                let parsed: Value = serde_json::from_str(resp.content.trim()).map_err(|e| {
                    let f = Fail::Invalid(format!("step {sid}: output is not JSON: {e}"));
                    self.emit("invalid", f.message(), json!({"response": resp.content}));
                    f
                })?;
                ritual::check_schema(schema, &parsed, "").map_err(|e| {
                    let f = Fail::Invalid(format!("step {sid}: {e}"));
                    self.emit("invalid", f.message(), json!({"response": resp.content}));
                    f
                })?;
                parsed
            }
            None => Value::String(resp.content),
        };
        let mut abstained = false;
        if let Some(cond) = &m.abstain_if {
            // `abstain_if` reads the step's own output as `output.<field>`.
            let env = AbstainEnv {
                inner: scope,
                output: &output,
            };
            abstained = ritual::eval_condition(cond, &env)
                .map_err(|e| Fail::Failed(format!("step {sid} abstain_if: {e}")))?;
            if abstained {
                self.emit(
                    "abstain",
                    format!("{sid} abstained: {}", brief(&output)),
                    json!({"output": output}),
                );
            }
        }
        Ok((output, abstained))
    }

    /// A ritual step: a pinned child ritual run as its own linked summon in a
    /// fresh context, with explicit inputs, no more authority than this
    /// summon holds, and mana drawn from this summon's.
    fn child(&mut self, s: &plan::Ritual, step_idx: usize, scope: &Scope) -> Result<(Value, bool), Fail> {
        let name = s.ritual.as_str();
        let sid = s.id.as_deref().unwrap_or(name);
        let child_site = match s.id.as_deref() {
            Some(id) => id.to_string(),
            None => format!("#{step_idx}:{name}"),
        };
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
        self.core.insert_summon_with(
            &child_id,
            Some(&self.id),
            name,
            version,
            &hash,
            model.as_deref(),
            &inputs,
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
        let child_requires = crate::core::Core::render_requires(&def.requires, &inputs).map_err(|e| Fail::Invalid(e.message))?;
        let child_grants = ritual::narrow_grants(&self.grants, &child_requires);
        let mut run = Run {
            pact_call: self.pact_call,
            job_claim: self.job_claim.clone(),
            core: self.core.clone(),
            id: child_id.clone(),
            root_id: self.root_id.clone(),
            fence_prefix: format!("{}{child_site}>", self.fence_prefix),
            def,
            inputs,
            model_override: self.model_override.clone(),
            settings_override: self.settings_override.clone(),
            meters,
            selected: self.selected.clone(),
            cancel: self.cancel.clone(),
            grants: Arc::new(child_grants),
            depth: self.depth + 1,
            io: self.io.clone(),
            models_used: self.models_used.clone(),
            root_ritual: self.root_ritual.clone(),
            principal: self.principal.clone(),
            on_behalf: self.on_behalf.clone(),
            done: 0,
            total: 0,
            finally_report: None,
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
        self.core.finish_summon(&child_id, &fin, cleanup);
        let persisted_cost = if self.meters[0].cost_known.load(Ordering::SeqCst) {
            Some(self.meters[0].cost_microusd.load(Ordering::SeqCst))
        } else {
            None
        };
        // Usage only changes with model calls, which are impure.
        self.core.usage_with(
            &self.id,
            self.meters[0].requests.load(Ordering::SeqCst),
            self.meters[0].tokens.load(Ordering::SeqCst),
            persisted_cost,
            self.impure_count() != impure_before,
        );
        match fin.outcome {
            Outcome::Returned => Ok((fin.result, false)),
            Outcome::Abstained => Ok((fin.result, true)),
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
    fn record_batch_item(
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
        let (status, error) = match &ran {
            Ok(()) if frame.abstained => (Outcome::Abstained, None),
            Ok(()) => (Outcome::Returned, None),
            Err(f) => (f.outcome(), Some(f.message())),
        };
        let fatal = match ran {
            Err(f @ (Fail::Exhausted(_) | Fail::Cancelled)) => Some(f),
            Err(f) if !keep_going => Some(f),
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
            json!({"item": label, "status": status}),
            durable,
        );
        fatal
    }

    fn each(&mut self, s: &plan::Each, step_idx: usize, scope: &mut Scope) -> Result<(), Fail> {
        let id = s.id.clone().unwrap_or_default();
        let each_site = if id.is_empty() {
            format!("#{step_idx}:each")
        } else {
            id.clone()
        };
        let var = &s.variable;
        let path = &s.source;
        let source = path.join(".");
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
        let mut stop: Option<Fail> = None;
        if s.parallel <= 1 {
            for (i, item) in list.into_iter().enumerate() {
                if i < resume_from {
                    continue;
                }
                if let Err(f) = self.check_live() {
                    stop = Some(f);
                    break;
                }
                if let Err(f) = self.admit_item() {
                    stop = Some(f);
                    break;
                }
                let label = item
                    .get("id")
                    .map(ritual::plain_string)
                    .unwrap_or_else(|| i.to_string());
                scope.frames.push(Frame {
                    vars: BTreeMap::from([(var.clone(), item)]),
                    ..Default::default()
                });
                let next_prefix = format!("{}{each_site}[{i}]/", self.fence_prefix);
                let prev_prefix = std::mem::replace(&mut self.fence_prefix, next_prefix);
                let impure_before = self.impure_count();
                let ran = self.run_steps(body, scope);
                self.fence_prefix = prev_prefix;
                let frame = scope.frames.pop().unwrap();
                if let Some(f) =
                    self.record_batch_item(impure_before, &id, s.keep.as_deref(), top_level, keep_going, &mut items, label, frame, ran)
                {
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
            if rem_len > 0 {
                let workers = (s.parallel as usize).min(rem_len).clamp(1, 32);
                let next_idx = std::sync::atomic::AtomicUsize::new(0);
                let aborted = AtomicBool::new(false);
                type ParallelSlot = Option<(String, Frame, Result<(), Fail>)>;
                let slots: Mutex<Vec<ParallelSlot>> =
                    Mutex::new((0..rem_len).map(|_| None).collect());
                let pre_stop: Mutex<Option<(usize, Fail)>> = Mutex::new(None);
                std::thread::scope(|sc| {
                    for _ in 0..workers {
                        sc.spawn(|| {
                            let mut worker = self.fork_worker();
                            let _cancel = crate::cancel::enter(worker.cancel.clone());
                            loop {
                                if aborted.load(Ordering::SeqCst) {
                                    break;
                                }
                                let pos = next_idx.fetch_add(1, Ordering::SeqCst);
                                if pos >= rem_len {
                                    break;
                                }
                                let (i, item) = &remaining[pos];
                                if let Err(f) = worker.check_live().and_then(|_| worker.admit_item())
                                {
                                    let mut ps = pre_stop.lock().unwrap();
                                    if ps.as_ref().is_none_or(|(pi, _)| pos < *pi) {
                                        *ps = Some((pos, f));
                                    }
                                    aborted.store(true, Ordering::SeqCst);
                                    break;
                                }
                                let label = item
                                    .get("id")
                                    .map(ritual::plain_string)
                                    .unwrap_or_else(|| i.to_string());
                                let mut wscope = scope.clone();
                                wscope.frames.push(Frame {
                                    vars: BTreeMap::from([(var.clone(), item.clone())]),
                                    ..Default::default()
                                });
                                let next_prefix = format!("{}{each_site}[{i}]/", worker.fence_prefix);
                                let prev_prefix = std::mem::replace(&mut worker.fence_prefix, next_prefix);
                                let ran = worker.run_steps(body, &mut wscope);
                                worker.fence_prefix = prev_prefix;
                                let frame = wscope.frames.pop().unwrap();
                                let fatal_here = matches!(
                                    ran,
                                    Err(Fail::Exhausted(_) | Fail::Cancelled)
                                ) || (!keep_going && ran.is_err());
                                if fatal_here {
                                    aborted.store(true, Ordering::SeqCst);
                                }
                                slots.lock().unwrap()[pos] = Some((label, frame, ran));
                            }
                        });
                    }
                });
                let mut pre = pre_stop.into_inner().unwrap();
                let mut results = slots.into_inner().unwrap();
                for (pos, slot) in results.iter_mut().enumerate() {
                    if pre.as_ref().is_some_and(|(pi, _)| pos == *pi) {
                        stop = pre.take().map(|(_, f)| f);
                        break;
                    }
                    let Some((label, frame, ran)) = slot.take() else {
                        continue;
                    };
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
                }
                if stop.is_none() {
                    if let Some((_, f)) = pre {
                        stop = Some(f);
                    }
                }
            }
        }
        let counts = BatchCounts::from_items(n, &items);
        let failed = counts.failed + counts.invalid;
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
        marked.counts = Some(counts);
        scope.frames.last_mut().unwrap().steps.insert(id, marked);
        match stop {
            Some(f) => Err(f),
            None => Ok(()),
        }
    }
}

/// Lets `abstain_if` read the step's own output as `output.<field>` while
/// every other reference resolves normally.
struct AbstainEnv<'a> {
    inner: &'a Scope,
    output: &'a Value,
}

impl Env for AbstainEnv<'_> {
    fn lookup(&self, path: &[String]) -> Result<Value, String> {
        if path[0] == "output" {
            ritual::descend(self.output.clone(), &path[1..], path)
        } else {
            self.inner.lookup(path)
        }
    }
}

/// A model call that failed. A model that degenerated into repeating
/// itself (Ollama aborts with "token repeat limit") gave a bad answer, like
/// malformed JSON: `invalid`, so `on_failure`, `abstain` and retries treat it
/// as output, not as a backend that is down.
fn chat_failure(sid: &str, e: &str) -> Fail {
    if e.contains("token repeat limit") {
        Fail::Invalid(format!("step {sid}: the model repeated itself until it was stopped ({e})"))
    } else {
        Fail::Failed(format!("step {sid}: {e}"))
    }
}

/// The ids a step can add to its frame: its own, and those of steps in its
/// `if` branches and fallbacks, which share the frame.
fn frame_ids(step: &Step, out: &mut Vec<String>) {
    if let Some(id) = step.id() {
        out.push(id.clone());
    }
    match step {
        Step::If(b) => b.then.iter().chain(&b.otherwise).for_each(|s| frame_ids(s, out)),
        Step::Operation(o) => o.fallback.iter().for_each(|s| frame_ids(s, out)),
        Step::Model(m) => m.fallback.iter().for_each(|s| frame_ids(s, out)),
        Step::Ritual(_) | Step::Each(_) => {}
    }
}

/// The completed top-level steps of a run: the whole frame under `top` as
/// older cores wrote it, then one row per step (`top#ID`). The frame is
/// abstained when any of them is.
pub(crate) fn checkpointed_top(map: &BTreeMap<String, Value>) -> (BTreeMap<String, StepRecord>, bool) {
    let mut abstained = false;
    let mut steps: BTreeMap<String, StepRecord> = match map.get("top") {
        Some(top) => {
            abstained = top["abstained"].as_bool().unwrap_or(false);
            serde_json::from_value(top["steps"].clone()).unwrap_or_default()
        }
        None => BTreeMap::new(),
    };
    for (path, v) in map.range("top#".to_string()..) {
        let Some(id) = path.strip_prefix("top#") else { break };
        if let Ok(record) = serde_json::from_value::<StepRecord>(v.clone()) {
            steps.insert(id.to_string(), record);
        }
    }
    abstained |= steps.values().any(|r| r.status == StepStatus::Abstained);
    (steps, abstained)
}

/// The items of a top-level `each` already recorded: one checkpoint row per
/// item (`each:ID#00000003`), after the whole list under `each:ID` that older
/// cores wrote (a run they started and this core revived has both). Rows stop
/// at the first gap or unreadable item.
fn checkpointed_items(map: &BTreeMap<String, Value>, id: &str) -> Vec<BatchItem> {
    let mut items: Vec<BatchItem> = map
        .get(&format!("each:{id}"))
        .and_then(|list| serde_json::from_value(list.clone()).ok())
        .unwrap_or_default();
    let prefix = format!("each:{id}#");
    for (path, v) in map.range(prefix.clone()..) {
        let Some(n) = path.strip_prefix(&prefix) else { break };
        if n.parse::<usize>().ok() != Some(items.len()) {
            break;
        }
        match serde_json::from_value::<BatchItem>(v.clone()) {
            Ok(item) => items.push(item),
            Err(_) => break,
        }
    }
    items
}

/// Pure values up to this many bytes of JSON are recorded whole.
const PURE_INLINE_BYTES: usize = 1024;

/// A pure step's argument or output as recorded: whole when small, else its
/// SHA-256 and size (rerunning the step from the same inputs reproduces it).
/// Objects are digested field by field so small fields stay readable.
fn digest_large(v: &Value) -> Value {
    let raw = v.to_string();
    if raw.len() <= PURE_INLINE_BYTES {
        return v.clone();
    }
    match v {
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), digest_large(x))).collect()),
        _ => json!({"sha256": crate::util::sha256_hex(raw.as_bytes()), "bytes": raw.len()}),
    }
}

/// Record every step of an untaken branch as skipped with a null output,
/// including the steps of `if`s nested in it, whose ids share the frame (the
/// checker lets later steps reference them). `each` and fallback steps live in
/// their own scope, so only the step's own id is recorded for those.
fn mark_skipped(steps: &[Step], into: &mut BTreeMap<String, StepRecord>) {
    for step in steps {
        if let Some(sid) = step.id() {
            into.insert(
                sid.clone(),
                StepRecord::new(StepStatus::Skipped, StepKind::Skipped, Value::Null),
            );
        }
        if let Step::If(b) = step {
            mark_skipped(&b.then, into);
            mark_skipped(&b.otherwise, into);
        }
    }
}

/// Why a backend stopped early, in terms a ritual author can act on: the
/// generation cap that applied and where it came from, what the backend
/// reported using, and the context and thinking settings that usually
/// explain it.
fn truncation_message(
    sid: &str,
    model: &str,
    settings: &BTreeMap<String, Value>,
    cap: Option<backend::GenerationCap>,
    resp: &backend::ChatResp,
) -> String {
    let cap = match cap {
        Some(cap) => format!("generation cap of {} from {}", cap.tokens, match cap.source {
            "provider" => "provider `max_output_tokens`",
            "mana" => "remaining token mana",
            "ritual" if settings.contains_key("max_tokens") => "`max_tokens`",
            "ritual" => "`num_predict`",
            _ => "the backend default",
        }),
        None => "no generation cap set, so the backend's own limit".into(),
    };
    let mut parts = vec![format!("prompt {} tokens", resp.prompt_tokens), cap];
    if let Some(n) = settings.get("num_ctx") {
        parts.push(format!("num_ctx {n}"));
    }
    if model.starts_with("ollama/") {
        let on = settings.get("think").and_then(Value::as_bool).unwrap_or(false);
        parts.push(if on { "thinking on".into() } else { "thinking off".into() });
    }
    format!(
        "step {sid}: backend truncated generation after {} output tokens ({}); dependent work refused. Review the active cap, context size, and thinking settings",
        resp.output_tokens,
        parts.join("; ")
    )
}

#[cfg(test)]
#[path = "exec_tests.rs"]
mod tests;
