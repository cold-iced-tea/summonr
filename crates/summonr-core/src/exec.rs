//! The executor: runs one summon's steps in order, with fresh model contexts,
//! mana accounting shared with every ancestor, and authority checked by
//! the core for every tool call.

mod premises;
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
pub use summonr_proto::util::MAX_CLEANUP_MS;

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
    /// What spent each counted axis (`tool_calls`, `items`, `requests`),
    /// by step site with loop indices removed, so an exhausted run can say
    /// what used its budget.
    pub spent_by: Mutex<BTreeMap<(&'static str, String), u64>>,
    /// The deadline is the owner's `limits.run_time`, not the ritual's own
    /// `mana.time`.
    pub deadline_is_default: bool,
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
            spent_by: Mutex::default(),
            deadline_is_default: false,
        }
    }

    /// Note that `site` spent `n` of `axis` under this meter.
    pub(crate) fn note_spent(&self, axis: &'static str, site: &str, n: u64) {
        if n == 0 {
            return;
        }
        let mut by = self.spent_by.lock().unwrap();
        let slot = by.entry((axis, site.to_string())).or_insert(0);
        *slot = slot.saturating_add(n);
    }

    /// `; most spent by A (n), B (m)`: the top three sites for `axis`, or
    /// nothing when none is recorded.
    pub(crate) fn top_spenders(&self, axis: &str) -> String {
        let by = self.spent_by.lock().unwrap();
        let mut top: Vec<(&str, u64)> = by
            .iter()
            .filter(|((a, _), _)| *a == axis)
            .map(|((_, site), n)| (site.as_str(), *n))
            .collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        if top.is_empty() {
            return String::new();
        }
        let named: Vec<String> = top.iter().take(3).map(|(site, n)| format!("{site} ({n})")).collect();
        format!("; most spent by {}", named.join(", "))
    }

    fn merge_spent(&self, other: &Meter) {
        let theirs = other.spent_by.lock().unwrap().clone();
        for ((axis, site), n) in theirs {
            self.note_spent(axis, &site, n);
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
            return Err(Fail::Exhausted(if self.deadline_is_default {
                "time limit reached (limits.run_time; the ritual sets no mana.time)".into()
            } else {
                "time limit reached".into()
            }));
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
    /// Authorize a runtime act (or held-write apply) for `principal` and, when
    /// `Some`, `on_behalf` (continuing earlier work via `revive`/`recast`).
    /// Both checks go through `Core::authorize` against current store rows so
    /// revocations take effect at the next operation.
    pub(crate) fn authorize_run_act<'a>(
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

/// Constant, length-independent redaction sentinel for Secret-tainted fields in public previews.
pub const REDACTED_SENTINEL: &str = "<REDACTED>";

/// Two-level information-flow taint label (`Public < Secret`, join = `Secret`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Taint {
    #[default]
    Public,
    Secret,
}

impl Taint {
    pub fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Secret, _) | (_, Self::Secret) => Self::Secret,
            (Self::Public, Self::Public) => Self::Public,
        }
    }

    pub fn is_secret(self) -> bool {
        matches!(self, Self::Secret)
    }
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
    /// Runtime provenance: step IDs in this frame whose output depended on a
    /// model step (directly or transitively).
    pub model_tainted_steps: HashSet<String>,
    /// Runtime provenance: loop variables in this frame bound from a
    /// model-tainted collection.
    pub model_tainted_vars: HashSet<String>,
    /// Runtime provenance: true while executing inside a branch or loop whose
    /// condition or collection depended on a model step.
    pub control_tainted: bool,
    /// The abstain mark, carried as the model mark is: step ids in this
    /// frame that depend on an abstention.
    pub abstain_steps: HashSet<String>,
    /// Loop variables bound from a collection that depends on an abstention.
    pub abstain_vars: HashSet<String>,
    /// True while executing inside a branch or loop chosen by something
    /// that depends on an abstention.
    pub abstain_control: bool,
    /// Set once a step in this frame has read something that depends on an
    /// abstention, and never cleared: whether a later step runs at all then
    /// depends on it too (the reading step could have failed or stopped).
    pub abstain_sticky: bool,
    /// The same for a partial failure: control in this frame has depended
    /// on one, so everything after it in the frame does.
    pub partial_failure_sticky: bool,
    /// A step abstained here and left no `abstained` step record (a child
    /// or fallback that abstained and then failed): no condition can name it.
    pub abstain_unrecorded: bool,
    /// True inside the `unknown:` branch of an `if` that read every step
    /// which abstained in this frame: a write there is held, not denied.
    pub unknown_branch: bool,
    /// Step IDs in this frame that depend on an `each` with `on_failure: continue`
    /// that recorded one or more failed items at runtime.
    pub partial_failure_steps: HashSet<String>,
    /// Loop variables bound from a collection that depends on a partial-failure loop.
    pub partial_failure_vars: HashSet<String>,
    /// True while executing inside a branch or loop whose condition/collection
    /// depended on a partial-failure loop.
    pub partial_failure_control: bool,
    /// Two-level IFC: step IDs in this frame whose output is `Taint::Secret`.
    pub secret_tainted_steps: HashSet<String>,
    /// Two-level IFC: loop variables in this frame bound from a `Secret` collection.
    pub secret_tainted_vars: HashSet<String>,
    /// Two-level IFC: true while executing inside a branch or loop controlled by `Secret` data.
    pub secret_control: bool,
}

impl Frame {
    /// A step abstained in this frame. Writes after it are denied, also in
    /// an `unknown:` branch that was entered before it.
    fn note_abstained(&mut self) {
        self.abstained = true;
        self.unknown_branch = false;
    }

    /// A step with this id abstained. One without an id has a record no
    /// condition can name, and the next such step replaces it.
    fn note_step_abstained(&mut self, id: &str) {
        self.note_abstained();
        self.abstain_unrecorded |= id.is_empty();
    }
}

#[derive(Clone)]
pub struct Scope {
    pub inputs: Value,
    pub frames: Vec<Frame>,
    /// Input names passed from a parent ritual with model-tainted values.
    pub input_tainted: HashSet<String>,
    /// This run was called from a scope in which a step had abstained.
    pub caller_abstained: bool,
    /// Input names passed from a parent ritual with abstain-dependent values.
    pub input_abstain: HashSet<String>,
    /// Input names passed from a parent ritual with partial-failure-dependent values.
    pub input_partial_failure: HashSet<String>,
    /// Input names passed from a parent ritual with `Secret`-tainted values.
    pub input_secret: HashSet<String>,
    /// Set when a reference resolved to output an abstention withheld.
    pub withheld_read: WithheldRead,
    /// The owner's `limits.data_bytes`: what one rendering may hold beyond
    /// the largest single value it refers to.
    pub data_bytes: usize,
}

/// The message of a withheld read seen by `Scope::lookup`, for the step
/// runner to pick up: a reference is resolved far from where a step can be
/// stopped. A cloned scope starts with none.
#[derive(Default)]
pub struct WithheldRead(Mutex<Option<String>>);

impl Clone for WithheldRead {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Scope {
    pub(crate) fn is_control_tainted(&self) -> bool {
        self.frames.iter().any(|f| f.control_tainted)
    }

    /// Whether a step abstained in an enclosing frame, here or at any call
    /// site above this run. An abstained result cannot authorize a write.
    pub(crate) fn is_under_abstention(&self) -> bool {
        self.caller_abstained || self.frames.iter().any(|f| f.abstained && !f.unknown_branch)
    }

    pub(crate) fn is_abstain_control(&self) -> bool {
        self.frames.iter().any(|f| f.abstain_control || f.abstain_sticky)
    }

    /// Whether a reference depends on an abstention: the abstain mark.
    pub(crate) fn path_is_abstain_marked(&self, path: &[String]) -> bool {
        match path.first().map(String::as_str) {
            Some("inputs") => path.get(1).is_some_and(|k| self.input_abstain.contains(k)),
            Some("steps") => path
                .get(1)
                .is_some_and(|id| self.frames.iter().rev().any(|f| f.abstain_steps.contains(id))),
            Some(var) => self.frames.iter().rev().any(|f| f.abstain_vars.contains(var)),
            None => false,
        }
    }

    /// Walk a JSON value up to `MAX_TAINT_JSON_DEPTH` checking template references
    /// against `pred`. Fails CLOSED (`true`) on template parse errors or excessive
    /// JSON nesting depth so malformed templates or deep payloads cannot bypass IFC.
    fn value_matches_template_ref(
        &self,
        raw: &Value,
        depth: usize,
        pred: &impl Fn(&[String]) -> bool,
    ) -> bool {
        const MAX_TAINT_JSON_DEPTH: usize = 64;
        if depth > MAX_TAINT_JSON_DEPTH {
            return true;
        }
        match raw {
            Value::String(s) => match ritual::template_refs(s) {
                Ok(refs) => refs.iter().any(|p| pred(p)),
                Err(_) => true,
            },
            Value::Array(a) => a
                .iter()
                .any(|v| self.value_matches_template_ref(v, depth + 1, pred)),
            Value::Object(m) => m
                .values()
                .any(|v| self.value_matches_template_ref(v, depth + 1, pred)),
            _ => false,
        }
    }

    pub(crate) fn value_is_abstain_marked(&self, raw: &Value) -> bool {
        self.value_matches_template_ref(raw, 0, &|p| self.path_is_abstain_marked(p))
    }

    pub(crate) fn expr_is_abstain_marked(&self, expr: &ritual::Expr) -> bool {
        let mut refs = Vec::new();
        ritual::expr_refs(expr, &mut refs);
        refs.iter().any(|p| self.path_is_abstain_marked(p))
    }

    fn note_withheld(&self, message: String) -> String {
        *self.withheld_read.0.lock().unwrap() = Some(message.clone());
        message
    }

    /// The withheld read seen since the last call, if any.
    pub(crate) fn take_withheld(&self) -> Option<String> {
        self.withheld_read.0.lock().unwrap().take()
    }

    /// A failure as the step runner must treat it: a withheld read behind
    /// it makes it one that stops the frame, whatever it surfaced as.
    pub(crate) fn withheld_fail(&self, f: Fail) -> Fail {
        match (self.take_withheld(), f) {
            (_, f @ (Fail::Exhausted(_) | Fail::Cancelled | Fail::Withheld(_))) | (None, f) => f,
            (Some(m), _) => Fail::Withheld(m),
        }
    }

    pub(crate) fn path_is_model_tainted(&self, path: &[String]) -> bool {
        match path.first().map(String::as_str) {
            Some("inputs") => path
                .get(1)
                .is_some_and(|k| self.input_tainted.contains(k)),
            Some("steps") => path.get(1).is_some_and(|id| {
                self.frames
                    .iter()
                    .rev()
                    .any(|f| f.model_tainted_steps.contains(id))
            }),
            Some(var) => self
                .frames
                .iter()
                .rev()
                .any(|f| f.model_tainted_vars.contains(var)),
            None => false,
        }
    }

    pub(crate) fn value_is_model_tainted(&self, raw: &Value) -> bool {
        self.value_matches_template_ref(raw, 0, &|p| self.path_is_model_tainted(p))
    }

    pub(crate) fn expr_is_model_tainted(&self, expr: &ritual::Expr) -> bool {
        let mut refs = Vec::new();
        ritual::expr_refs(expr, &mut refs);
        refs.iter().any(|p| self.path_is_model_tainted(p))
    }

    pub(crate) fn is_partial_failure_control(&self) -> bool {
        self.frames.iter().any(|f| f.partial_failure_control || f.partial_failure_sticky)
    }

    pub(crate) fn path_is_partial_failure(&self, path: &[String]) -> bool {
        match path.first().map(String::as_str) {
            Some("inputs") => path
                .get(1)
                .is_some_and(|k| self.input_partial_failure.contains(k)),
            Some("steps") => path
                .get(1)
                .is_some_and(|id| self.frames.iter().rev().any(|f| f.partial_failure_steps.contains(id))),
            Some(var) => self
                .frames
                .iter()
                .rev()
                .any(|f| f.partial_failure_vars.contains(var)),
            None => false,
        }
    }

    /// `steps.<loop>.counts`, or one field of it, for a loop that ran.
    pub(crate) fn is_loop_counts(&self, path: &[String]) -> bool {
        let [root, id, counts, field @ ..] = path else {
            return false;
        };
        if root != "steps" || counts != "counts" || field.len() > 1 {
            return false;
        }
        let Some(rec) = self.frames.iter().rev().find_map(|f| f.steps.get(id)) else {
            return false;
        };
        rec.kind == StepKind::Each
            && rec.counts.as_ref().is_some_and(|c| {
                field.first().is_none_or(|f| {
                    serde_json::to_value(c).is_ok_and(|v| v.get(f.as_str()).is_some())
                })
            })
    }

    pub(crate) fn value_is_partial_failure(&self, raw: &Value) -> bool {
        self.value_matches_template_ref(raw, 0, &|p| self.path_is_partial_failure(p))
    }

    pub(crate) fn expr_is_partial_failure(&self, expr: &ritual::Expr) -> bool {
        let mut refs = Vec::new();
        ritual::expr_refs(expr, &mut refs);
        refs.iter().any(|p| self.path_is_partial_failure(p))
    }

    pub(crate) fn is_secret_control(&self) -> bool {
        self.frames.iter().any(|f| f.secret_control)
    }

    pub(crate) fn path_taint(&self, path: &[String]) -> Taint {
        let secret = match path.first().map(String::as_str) {
            Some("inputs") => path.get(1).is_some_and(|k| self.input_secret.contains(k)),
            Some("steps") => path
                .get(1)
                .is_some_and(|id| self.frames.iter().rev().any(|f| f.secret_tainted_steps.contains(id))),
            Some(var) => self.frames.iter().rev().any(|f| f.secret_tainted_vars.contains(var)),
            None => false,
        };
        if secret { Taint::Secret } else { Taint::Public }
    }

    pub(crate) fn value_taint(&self, raw: &Value) -> Taint {
        match raw {
            Value::String(s) => ritual::template_refs(s)
                .unwrap_or_default()
                .iter()
                .fold(Taint::Public, |acc, p| acc.join(self.path_taint(p))),
            Value::Array(a) => a
                .iter()
                .fold(Taint::Public, |acc, v| acc.join(self.value_taint(v))),
            Value::Object(m) => m
                .values()
                .fold(Taint::Public, |acc, v| acc.join(self.value_taint(v))),
            _ => Taint::Public,
        }
    }

    pub(crate) fn expr_taint(&self, expr: &ritual::Expr) -> Taint {
        let mut refs = Vec::new();
        ritual::expr_refs(expr, &mut refs);
        refs.iter()
            .fold(Taint::Public, |acc, p| acc.join(self.path_taint(p)))
    }

    /// Replace every `Secret`-tainted field in `rendered` (guided by raw templates in `raw`)
    /// with the constant, length-independent sentinel `"<REDACTED>"`.
    pub(crate) fn redact_value(&self, raw: &Value, rendered: &Value) -> (Value, bool) {
        match (raw, rendered) {
            (Value::Object(raw_map), Value::Object(ren_map)) => {
                let mut out = Map::new();
                let mut changed = false;
                for (k, rv) in ren_map {
                    if let Some(raw_v) = raw_map.get(k) {
                        let (red, c) = self.redact_value(raw_v, rv);
                        changed |= c;
                        out.insert(k.clone(), red);
                    } else {
                        out.insert(k.clone(), rv.clone());
                    }
                }
                (Value::Object(out), changed)
            }
            (Value::Array(raw_arr), Value::Array(ren_arr)) if raw_arr.len() == ren_arr.len() => {
                let mut out = Vec::with_capacity(ren_arr.len());
                let mut changed = false;
                for (raw_v, rv) in raw_arr.iter().zip(ren_arr.iter()) {
                    let (red, c) = self.redact_value(raw_v, rv);
                    changed |= c;
                    out.push(red);
                }
                (Value::Array(out), changed)
            }
            _ => {
                if self.value_taint(raw).is_secret() {
                    (Value::String(REDACTED_SENTINEL.into()), true)
                } else {
                    (rendered.clone(), false)
                }
            }
        }
    }
}

impl Env for Scope {
    fn lookup(&self, path: &[String]) -> Result<Value, String> {
        let shown = || path.join(".");
        match path[0].as_str() {
            "inputs" => ritual::descend(&self.inputs, &path[1..], path),
            "steps" => {
                let id = path
                    .get(1)
                    .ok_or_else(|| format!("`{}` must name a step", shown()))?;
                let found = self.frames.iter().rev().find_map(|f| f.steps.get(id));
                match found {
                    Some(v) => {
                        if v.status == StepStatus::Skipped
                            && matches!(path.get(2).map(String::as_str), Some("output" | "values"))
                        {
                            return Ok(Value::Null);
                        }
                        if let Some(why) = withheld_reason(id, v, path) {
                            return Err(self.note_withheld(why));
                        }
                        if v.kind == StepKind::Each
                            && path.get(2).map(String::as_str) == Some("values")
                        {
                            let returned: Vec<&Value> = v
                                .output
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter(|item| {
                                    item.get("status").and_then(Value::as_str) == Some("returned")
                                })
                                .map(|item| item.get("outputs").unwrap_or(&Value::Null))
                                .collect();
                            // One item's part is taken from that item; only
                            // the list asked for whole is copied whole.
                            let Some(seg) = path.get(3) else {
                                return Ok(Value::Array(returned.into_iter().cloned().collect()));
                            };
                            let i: usize = seg
                                .parse()
                                .map_err(|_| format!("`{}`: `{seg}` is not a list index", shown()))?;
                            let item = returned
                                .get(i)
                                .ok_or_else(|| format!("`{}`: index {i} is out of range", shown()))?;
                            return ritual::descend(item, &path[4..], path);
                        }
                        // The output is read where it is; the record's other
                        // fields are small, and are read without it.
                        match path.get(2).map(String::as_str) {
                            Some("output") => ritual::descend(&v.output, &path[3..], path),
                            None => Ok(serde_json::to_value(v).expect("step record serializes")),
                            Some(_) => {
                                let rest = StepRecord {
                                    status: v.status,
                                    kind: v.kind,
                                    output: Value::Null,
                                    counts: v.counts.clone(),
                                    direct: v.direct,
                                };
                                ritual::descend(
                                    &serde_json::to_value(&rest).expect("step record serializes"),
                                    &path[2..],
                                    path,
                                )
                            }
                        }
                    }
                    None => Err(format!(
                        "`{}`: step `{id}` has not produced a value",
                        shown()
                    )),
                }
            }
            var => match self.frames.iter().rev().find_map(|f| f.vars.get(var)) {
                Some(v) => ritual::descend(v, &path[1..], path),
                None => Err(format!("`{}` is not a known reference", shown())),
            },
        }
    }

    fn render_allowance(&self) -> usize {
        self.data_bytes
    }

    fn withheld(&self, path: &[String]) -> bool {
        if path.first().map(String::as_str) != Some("steps") {
            return false;
        }
        let Some(id) = path.get(1) else { return false };
        self.frames
            .iter()
            .rev()
            .find_map(|f| f.steps.get(id))
            .is_some_and(|v| withheld_reason(id, v, path).is_some())
    }
}

/// Why a reference into step `id`'s record reads withheld output, if it does.
/// An abstained step keeps only its status; an abstained loop item keeps
/// everything but its outputs.
fn withheld_reason(id: &str, v: &StepRecord, path: &[String]) -> Option<String> {
    let shown = path.join(".");
    let field = path.get(2).map(String::as_str);
    if v.status == StepStatus::Abstained && !matches!(field, Some("status" | "kind")) {
        return Some(format!(
            "`{shown}` is withheld: step `{id}` abstained. Only `steps.{id}.status` can be read"
        ));
    }
    if v.kind == StepKind::Each && field == Some("output") && path.get(4).map(String::as_str) == Some("outputs") {
        let item = path.get(3).and_then(|n| n.parse::<usize>().ok()).and_then(|n| v.output.get(n));
        if item.is_some_and(|item| item["status"] == "abstained") {
            return Some(format!(
                "`{shown}` is withheld: that item abstained. Read `steps.{id}.values` for the outputs of the items that returned"
            ));
        }
    }
    None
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
    /// Input names passed from a parent ritual with model-tainted values.
    pub input_tainted: HashSet<String>,
    /// Runtime provenance: this run was called from a branch or loop that
    /// depended on a model step, so everything it does depends on the model,
    /// whatever its own arguments are.
    pub control_tainted: bool,
    /// This run was called from a scope in which a step had abstained, at
    /// any depth of calls, so it may not write.
    pub caller_abstained: bool,
    /// Runtime provenance: how many model-dependent pieces of work (a model
    /// step, or an operation with model-dependent arguments) have started
    /// anywhere in this run tree. A region during which it moved may have
    /// failed, abstained or been skipped because of a model, even when no
    /// step record survives to say so. Shared with children and workers, so
    /// it can only over-count.
    pub model_work: Arc<AtomicU64>,
    /// `model_work` as it stood when the current outermost step of this run
    /// began: if it has moved when the main body fails, the failure followed
    /// model-dependent work.
    pub(crate) step_work_mark: u64,
    /// How deep `run_steps` is nested in this run.
    pub(crate) steps_nesting: u32,
    /// Set during `finish_main` when this run's returned result depended on a
    /// model step (directly or via tainted inputs/control flow).
    pub output_model_tainted: bool,
    /// The loops with a pure body this work runs inside, innermost last.
    /// Their iterations spend no items, so
    /// what they record is bounded as data: see `Run::charge_pure_loops`.
    pub pure_loops: Vec<Arc<PureLoop>>,
    /// A step in this run's body abstained, whatever the run's outcome.
    pub(crate) body_abstained: bool,
    /// The body's own frame ended marked as depending on an abstention.
    pub(crate) body_abstain_marked: bool,
    /// Input names passed from a parent ritual with abstain-dependent values.
    pub(crate) input_abstain: HashSet<String>,
    /// This run was called from a branch or loop that depends on an
    /// abstention, so everything it does carries the abstain mark.
    pub(crate) abstain_control: bool,
    /// Input names passed from a parent ritual with partial-failure-dependent values.
    pub(crate) input_partial_failure: HashSet<String>,
    /// Input names passed from a parent ritual with `Secret`-tainted values.
    pub(crate) input_secret: HashSet<String>,
    /// Runtime provenance: this child run was called from a `Secret`-controlled branch/loop.
    pub(crate) secret_control: bool,
    /// Set during `execute` when this run's returned result is `Secret`-tainted.
    pub(crate) output_secret_tainted: bool,
    /// Runtime provenance: this child run was called from a partial-failure scope or argument.
    pub(crate) partial_failure_control: bool,
    /// Set during `execute` when this run recorded or depended on an `on_failure: continue` failure.
    pub(crate) body_partial_failure: bool,
    /// Whether the body got to its end on control that depended on a
    /// partial failure: whoever called it goes on because of that.
    pub(crate) body_partial_failure_sticky: bool,
    /// How many pieces of abstain-dependent work (an abstention, a withheld
    /// read, a marked step starting) the whole run tree has done. Shared
    /// like `model_work`, and separate from it: ordinary model work must
    /// not hold a write under a `never` floor.
    pub(crate) abstain_work: Arc<AtomicU64>,
    /// Counts attempts that depended on a continue-loop's partial failure,
    /// across the run tree: a fallback that follows one is itself behind
    /// that partial failure.
    pub(crate) partial_failure_work: Arc<AtomicU64>,
    /// `partial_failure_work` when the current outermost step started.
    pub(crate) partial_failure_step_mark: u64,
    /// `abstain_work` when the current outermost step started.
    pub(crate) abstain_step_mark: u64,
    /// SHA-256 digests of regular files read during this run tree, pinned onto any held write
    /// petition so `permit` fails closed (`Stale`, exit 5) if underlying read-evidence mutates.
    pub(crate) read_evidence: Arc<Mutex<premises::Ledger>>,
    pub(crate) flow: premises::Flow,
}

/// A running loop whose body is pure, and the bytes of item results
/// recorded under it so far (its own and every nested loop's).
pub struct PureLoop {
    site: String,
    bytes: AtomicU64,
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
    fn annotate(&self, mut data: Value) -> Value {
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

    fn emit(&self, kind: &str, text: impl Into<String>, data: Value) {
        self.core
            .emit(&self.id, kind, &text.into(), self.annotate(data));
    }

    /// Count a step that is not pure. Work done since a count was taken is
    /// recomputable (and its bookkeeping need not be synced on its own)
    /// only while the count is unchanged.
    fn mark_impure(&self) {
        if let Some(root) = self.meters.last() {
            root.impure.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn mark_model_work(&self) {
        self.model_work.fetch_add(1, Ordering::SeqCst);
    }

    fn mark_abstain_work(&self) {
        self.abstain_work.fetch_add(1, Ordering::SeqCst);
    }

    fn mark_partial_failure_work(&self) {
        self.partial_failure_work.fetch_add(1, Ordering::SeqCst);
    }

    fn partial_failure_work_count(&self) -> u64 {
        self.partial_failure_work.load(Ordering::SeqCst)
    }

    fn abstain_work_count(&self) -> u64 {
        self.abstain_work.load(Ordering::SeqCst)
    }

    fn model_work_count(&self) -> u64 {
        self.model_work.load(Ordering::SeqCst)
    }

    fn impure_count(&self) -> u64 {
        self.meters.last().map_or(0, |m| m.impure.load(Ordering::SeqCst))
    }

    /// A record of recomputable work; see `Core::emit_with`.
    fn emit_light(&self, kind: &str, text: impl Into<String>, data: Value) {
        self.core
            .emit_with(&self.id, kind, &text.into(), self.annotate(data), false);
    }

    /// Pre-execution principal guard: verifies via `Core::authorize_op_grants`
    /// that the run's recorded principal (and `on_behalf`, when present)
    /// currently permit the requested reagent operation on this step's own
    /// ritual before any side effects, probes, petitions, or fences occur.
    /// Denials are recorded to the tamper-evident `audit_log` and emitted as
    /// `rbac.denied` events.
    fn guard_reagent_rbac(&self, sid: &str, op: &str, effect: &str) -> Result<Vec<Grant>, Fail> {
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

    fn check_run_model_authority(&self, sid: &str, model: &str) -> Result<(), Fail> {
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

    fn min_deadline(&self) -> Option<Instant> {
        self.meters.iter().filter_map(|m| m.deadline).min()
    }

    fn authority<'a>(&'a self, grants: &'a [Grant]) -> Authority<'a> {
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

    fn persist_usage(&self, durable: bool) {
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

    fn scoped_site(&self, id: Option<&str>, fallback: impl std::fmt::Display) -> String {
        match (self.fence_prefix.is_empty(), id) {
            (true, Some(name)) => name.to_string(),
            (true, None) => fallback.to_string(),
            (false, Some(name)) => format!("{}{name}", self.fence_prefix),
            (false, None) => format!("{}{fallback}", self.fence_prefix),
        }
    }

    fn eval_bool_flag(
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
    fn admit_counter(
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

    fn admit_request(&self, site: &str) -> Result<(), Fail> {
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
    fn steps_pure(&self, steps: &[Step], depth: u32) -> bool {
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
    fn charge_pure_loops(&self, bytes: u64) -> Result<(), Fail> {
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
    fn pure_loops_held(&self) -> u64 {
        self.pure_loops.iter().map(|l| l.bytes.load(Ordering::SeqCst)).max().unwrap_or(0)
    }

    fn pure_loops_over(&self) -> Result<(), Fail> {
        let limit = self.core.cfg.data_bytes() as u64;
        match self.pure_loops.iter().find(|l| l.bytes.load(Ordering::SeqCst) > limit) {
            Some(l) => Err(pure_loop_over(&l.site, limit)),
            None => Ok(()),
        }
    }

    fn request_limits(&self) -> (Option<Duration>, Option<u64>) {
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
    fn checkpoint_top(&self, frame: &Frame, step: &Step, durable: bool) {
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
    fn partial(scope: &Scope) -> Map<String, Value> {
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
    fn apply_forbid_hearsay(&self, site: &str, out: Value) -> Value {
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

    fn finish_main(&self, ran: Result<(), Fail>, scope: &Scope) -> Finished {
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
    fn run_finally(&mut self, fin: Finished, main_steps: Option<&[Step]>, scope: &mut Scope) -> Finished {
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
    fn run_with_recovery<F>(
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

    fn run_steps(&mut self, steps: &[Step], scope: &mut Scope) -> Result<(), Fail> {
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

    fn run_steps_nested(&mut self, steps: &[Step], scope: &mut Scope) -> Result<(), Fail> {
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
    fn charge_price(&self, sid: &str, op: &str, args: &Value) -> Result<(), Fail> {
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

    fn run_data_switch(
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

    #[allow(clippy::too_many_arguments)]
    fn operation(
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
            || cloister_apert_hold;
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
        match reagent::perform(
            self.core.cfg.mail_root.as_deref(),
            op,
            &args,
            check.as_ref(),
            &auth,
            &self.io.as_ref(),
        ) {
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
    fn hold_operation(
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
            || held_by.contains(&"cloister_apert");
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
        let pid = self
            .core
            .propose_with_evidence_and_sealed(
                &self.id,
                &self.root_ritual,
                sid,
                op,
                effect,
                preview_args,
                any_redacted.then_some(args),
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

fn collect_abjuration_targets(
    val: &Value,
    depth: usize,
    paths: &mut Vec<String>,
    blast_targets: &mut std::collections::BTreeSet<String>,
) {
    if depth == 0 {
        return;
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let kl = k.to_ascii_lowercase();
                if matches!(
                    kl.as_str(),
                    "path" | "file" | "target_path" | "target" | "destination" | "dest"
                ) {
                    if let Some(s) = v.as_str() {
                        if !s.trim().is_empty() {
                            paths.push(s.trim().to_string());
                        }
                    }
                }
                if matches!(kl.as_str(), "service" | "target") {
                    if let Some(s) = v.as_str() {
                        if !s.trim().is_empty() {
                            blast_targets.insert(s.trim().to_string());
                        }
                    }
                }
                if matches!(kl.as_str(), "services" | "targets" | "direct_static") {
                    if let Some(arr) = v.as_array() {
                        for item in arr.iter().filter_map(Value::as_str) {
                            if !item.trim().is_empty() {
                                blast_targets.insert(item.trim().to_string());
                            }
                        }
                    }
                }
                if matches!(kl.as_str(), "patch" | "diff") {
                    if let Some(patch) = v.as_str() {
                        for line in patch.lines() {
                            let rest = line
                                .strip_prefix("+++ ")
                                .map(|r| (r, "b/"))
                                .or_else(|| line.strip_prefix("--- ").map(|r| (r, "a/")));
                            if let Some((r, prefix)) = rest {
                                let candidate = r.trim().split('\t').next().unwrap_or("").trim();
                                if candidate.is_empty() || candidate == "/dev/null" {
                                    continue;
                                }
                                let stripped = candidate.strip_prefix(prefix).unwrap_or(candidate);
                                if !stripped.is_empty() {
                                    paths.push(stripped.to_string());
                                    let scope = match stripped.split_once('/') {
                                        Some((top, _)) if !top.is_empty() => top,
                                        _ => ".",
                                    };
                                    blast_targets.insert(scope.to_string());
                                }
                            }
                        }
                    }
                }
                collect_abjuration_targets(v, depth - 1, paths, blast_targets);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_abjuration_targets(item, depth - 1, paths, blast_targets);
            }
        }
        _ => {}
    }
}

/// Deterministic CPG taint-flow and blast-radius abjuration ward check,
/// enforced in Rust outside the model. Returns `(taint_ward_hold, blast_radius_ward_hold)`.
pub(crate) fn evaluate_abjuration_wards(
    cfg: &crate::util::AbjurationWardConfig,
    op: &str,
    args: &Value,
    step_tainted: bool,
) -> (bool, bool) {
    const BUILTIN_TAINT_PATHS: &[&str] = &[
        "pii_to_plaintext_log",
        "secret_to_external_http",
        "untrusted_to_exec",
    ];
    let serialized_lower = args.to_string().to_ascii_lowercase();
    let op_lower = op.to_ascii_lowercase();

    let mut target_paths = Vec::new();
    let mut blast_targets: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    collect_abjuration_targets(args, 8, &mut target_paths, &mut blast_targets);

    let mut taint_hold = false;
    if cfg.enforce_cpg_taint {
        if BUILTIN_TAINT_PATHS
            .iter()
            .any(|p| serialized_lower.contains(p))
            || cfg.taint_sinks.iter().any(|s| {
                let sl = s.to_ascii_lowercase();
                !sl.is_empty() && (op_lower.contains(&sl) || serialized_lower.contains(&sl))
            })
        {
            taint_hold = true;
        }
        if !taint_hold
            && step_tainted
            && (op_lower.starts_with("http.")
                || op_lower.starts_with("cmd.")
                || op_lower.starts_with("shell.")
                || target_paths.iter().any(|p| {
                    let pl = p.to_ascii_lowercase();
                    pl.ends_with(".log") || pl.contains("plaintext") || pl.contains("pii")
                }))
        {
            taint_hold = true;
        }
    }

    let blast_hold = blast_targets.len() > cfg.max_blast_radius_services;
    (taint_hold, blast_hold)
}

impl Run {

    #[allow(clippy::too_many_arguments)]
    fn record_operation_ok(
        &mut self,
        sid: &str,
        op: &str,
        tool: &str,
        effect: &str,
        args: &Value,
        preview_args: &Value,
        op_secret: Taint,
        check: Option<&reagent::Check>,
        would_hold: bool,
        fence_key: Option<&str>,
        out: Value,
        evidence: Evidence,
        scope: &mut Scope,
    ) -> Result<Value, Fail> {
        let simulated = matches!(evidence, Evidence::Simulated { .. });
        let safe_evidence = if op_secret.is_secret() {
            redact_evidence(evidence)
        } else {
            evidence
        };
        if let Some(fk) = fence_key {
            if !simulated {
                self.core.fence_complete(fk, &out, &safe_evidence);
            }
        }
        let is_cmd = op.starts_with("cmd.") && tool != "list";
        let shown = if op_secret.is_secret() {
            REDACTED_SENTINEL.to_string()
        } else {
            match (&out, tool) {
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
            }
        };
        let mut observation = None;
        if !simulated && effect != "pure" && (args["path"].is_string() || op.starts_with("file.")) {
            let path = std::path::Path::new(args["root"].as_str().unwrap_or(""))
                .join(args["path"].as_str().unwrap_or("."));
            let path = path
                .components()
                .collect::<std::path::PathBuf>()
                .to_string_lossy()
                .into_owned();
            let mut ledger = self.read_evidence.lock().unwrap();
            if effect == "read" {
                let digest = crate::cassette::read_digest(op, &out);
                observation = Some((path.clone(), digest.clone()));
                let require_identity = op.starts_with("file.") && digest.is_some();
                let pin = if require_identity {
                    crate::file_reagent::open_path_pin(&path)
                } else {
                    None
                };
                ledger.observe_with_pin(path, sid, digest, pin, require_identity);
            } else if op.starts_with("file.") {
                ledger.mutate(&path, sid, op, &out);
            }
        }
        let state = if simulated { "simulated" } else { "applied" };
        let text = format!("{op} {} → {shown}", brief(preview_args));
        if effect == "pure" {
            let mut ev = serde_json::to_value(&safe_evidence).expect("evidence serializes");
            if let Some(o) = ev.get_mut("observed") {
                *o = if op_secret.is_secret() {
                    Value::String(REDACTED_SENTINEL.into())
                } else {
                    digest_large(o)
                };
            }
            let mut data = json!({"step": sid, "operation": op, "arguments": digest_large(preview_args), "effect": effect, "state": state, "evidence": ev});
            if op == "data.arg_grounded" && !op_secret.is_secret() {
                data["arguments"] = args.clone();
                data["output"] = out.clone();
            }
            self.emit_light("op", text, data);
            return Ok(out);
        }
        let logged_evidence = serde_json::to_value(&safe_evidence).expect("evidence serializes");
        let mut data = json!({"step": sid, "operation": op, "arguments": preview_args, "effect": effect, "state": state, "evidence": logged_evidence});
        if let Some((path, digest)) = observation {
            data["read_path"] = json!(path);
            data["read_digest"] = if op_secret.is_secret() {
                json!(REDACTED_SENTINEL)
            } else {
                json!(digest.as_deref().unwrap_or("unpinned"))
            };
        }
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
                let check_text = if op_secret.is_secret() {
                    format!("{sid} verified: {REDACTED_SENTINEL}")
                } else {
                    format!(
                        "{sid} verified: {} observed {}",
                        safe_evidence.observation().map(|(by, _)| by).unwrap_or(""),
                        safe_evidence
                            .observation()
                            .map(|(_, v)| brief(v))
                            .unwrap_or_default()
                    )
                };
                self.emit("check", check_text, logged_evidence);
            }
            let record = if simulated {
                EffectRecord::Simulated {
                    step: sid.into(),
                    operation: op.into(),
                    evidence: safe_evidence,
                    would_hold,
                }
            } else {
                EffectRecord::Applied {
                    step: sid.into(),
                    operation: op.into(),
                    evidence: safe_evidence,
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
            let auth = self.authority(&grants);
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

    fn model(&mut self, s: &plan::Model, scope: &Scope, step_secret: bool) -> Result<(Value, bool), Fail> {
        self.mark_impure();
        self.mark_model_work();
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
        let context_budget = backend::check_context_window(
            &self.core.cfg,
            &model,
            &settings,
            &system,
            &user,
            m.schema.as_ref(),
            level.and_then(|l| l.schema),
            images.len(),
            cap,
            !self.io.offline() && !self.io.scripted(),
            timeout,
        )
        .map_err(|over| {
            let msg = format!("step {sid}: {}", over.message);
            self.emit(
                "model.refused",
                msg.clone(),
                json!({
                    "step": sid,
                    "model": model,
                    "reason": "context_window_exceeded",
                    "estimated_prompt_tokens": over.estimated_prompt_tokens,
                    "output_allowance": over.output_allowance,
                    "required_tokens": over.required_tokens,
                    "context_window": over.window.tokens,
                    "context_window_source": over.window.source,
                    "chars_per_token": backend::CHARS_PER_TOKEN_ESTIMATE,
                }),
            );
            Fail::Failed(msg)
        })?;
        self.admit_request(&self.scoped_site(s.id.as_deref(), "model"))?;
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
            context_window: context_budget.map(|b| b.ollama_num_ctx),
            images: &images,
            resident: self.core.cfg.is_resident(&model),
        };
        self.persist_usage(true);
        let payload = backend::payload(&model, &req).map_err(Fail::Failed)?;
        let enforcement = json!({
            "generation_cap": cap.map(|cap| cap.tokens),
            "generation_cap_source": cap.map(|cap| cap.source),
            "context_window": context_budget.map(|b| b.window.tokens),
            "context_window_source": context_budget.map(|b| b.window.source),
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
        let site = self.scoped_site(Some(sid), "");
        let logged_attempt_payload = if step_secret {
            Value::String(REDACTED_SENTINEL.into())
        } else {
            payload
        };
        let mut attempt_data = json!({"step":sid,"site":site,"model":model,"payload":logged_attempt_payload,"schema":m.schema,"usage":"unknown until response",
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
        self.persist_usage(true);
        let structure = if m.schema.is_none() {
            "none declared"
        } else if resp.schema_carried == "prompt" {
            "carried in the prompt by attunement, then checked"
        } else if resp.constrained {
            "enforced by decoder, then checked"
        } else {
            "checked afterward only"
        };
        let logged_model_payload = if step_secret {
            Value::String(REDACTED_SENTINEL.into())
        } else {
            resp.payload.clone()
        };
        let logged_response = if step_secret {
            REDACTED_SENTINEL
        } else {
            resp.content.as_str()
        };
        let mut model_data = json!({
            "step": sid, "site": site, "model": model, "context": "fresh", "manifest": manifest,
            "payload": logged_model_payload, "schema": m.schema, "response": logged_response,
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
                    self.emit("invalid", f.message(), json!({"response": logged_response}));
                    f
                })?;
                ritual::check_schema(schema, &parsed, "").map_err(|e| {
                    let f = Fail::Invalid(format!("step {sid}: {e}"));
                    self.emit("invalid", f.message(), json!({"response": logged_response}));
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
            // A condition that cannot be decided abstains.
            abstained = ritual::eval_truth_src(cond, &env, self.core.cfg.data_bytes())
                .map_err(|e| Fail::Failed(format!("step {sid} abstain_if: {e}")))?
                != ritual::Truth::False;
            if abstained {
                let logged_abstain_output = if step_secret {
                    Value::String(REDACTED_SENTINEL.into())
                } else {
                    output.clone()
                };
                self.emit(
                    "abstain",
                    format!("{sid} abstained"),
                    json!({"step": sid, "site": site, "output": logged_abstain_output}),
                );
            }
        }
        Ok((output, abstained))
    }

    /// A ritual step: a pinned child ritual run as its own linked summon in a
    /// fresh context, with explicit inputs, no more authority than this
    /// summon holds, and mana drawn from this summon's.
    fn child(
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

    /// Admit one loop iteration: an item when the body is not pure, and
    /// otherwise only a check that enclosing pure loops are within bounds.
    fn admit_loop_item(&self, pure_body: bool, loop_site: &str) -> Result<(), Fail> {
        if pure_body {
            self.pure_loops_over()
        } else {
            self.admit_item(loop_site)
        }
    }

    /// After an iteration: count its record against enclosing pure loops.
    /// Each operation still pays for itself, so a pure-judged body that
    /// reached the world anyway would spend its tool calls there.
    fn charge_loop_record(&self, items: &[BatchItem]) -> Result<(), Fail> {
        if self.pure_loops.is_empty() {
            return Ok(());
        }
        let bytes = items
            .last()
            .map_or(0, |i| serde_json::to_string(i).map_or(0, |t| t.len() as u64 + 1));
        self.charge_pure_loops(bytes)
    }

    fn run_each_item(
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

/// Whether an item's record keeps the output of step `id`, as
/// `record_batch_item` decides it.
fn record_keeps(id: &str, v: &StepRecord, keep: Option<&[String]>) -> bool {
    v.kind.produces_result() && keep.is_none_or(|ks| ks.iter().any(|x| x == id))
}

/// Roughly what a finished item holds while it waits to be recorded, and
/// what its record will come to: its label, its error if it failed, the
/// names of its steps, the outputs the record keeps, and a little for the
/// record around them.
fn waiting_item_bytes(label: &str, frame: &Frame, ran: &Result<(), Fail>, keep: Option<&[String]>) -> u64 {
    let error = ran.as_ref().err().map_or(0, |f| f.message().len());
    let steps: usize = frame.steps.keys().map(|k| k.len() + 16).sum();
    let kept: u64 = frame
        .steps
        .iter()
        .filter(|(k, v)| record_keeps(k, v, keep))
        .map(|(_, v)| serde_json::to_string(&v.output).map_or(0, |t| t.len() as u64))
        .sum();
    kept.saturating_add((128 + label.len() + error + steps) as u64)
}

/// Let go of what an item's record will not keep.
fn drop_unkept_outputs(frame: &mut Frame, keep: Option<&[String]>) {
    // The item's own variable is not read again once it has run.
    frame.vars.clear();
    for (k, v) in frame.steps.iter_mut() {
        if !record_keeps(k, v, keep) {
            v.output = Value::Null;
        }
    }
}

fn pure_loop_over(site: &str, limit: u64) -> Fail {
    Fail::Invalid(format!(
        "each {site}: a loop with a pure body spends no items, so its results are bounded by the data limit, and they passed {limit} bytes (limits.data_bytes); raise limits.data_bytes in config.yaml, keep less of each item (`keep:`), or narrow the list first"
    ))
}

/// Whether `op` is pure: computed by Summonr itself (or a sandboxed
/// module the owner declared pure), with no contact with the world.
pub(crate) fn op_is_pure(cfg: &crate::util::Config, op: &str) -> bool {
    op.split_once('.').is_some_and(|(reagent, tool)| {
        reagent::tool_meta(Some(cfg), reagent, tool).is_some_and(|t| t.effect == "pure")
    })
}

/// A step site as a spender: loop indices (`[3]`) removed, so every
/// iteration of a loop's step counts under one name.
fn spender_site(site: &str) -> String {
    let mut out = String::with_capacity(site.len());
    let mut chars = site.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '[' {
            let rest: String = chars.clone().take_while(|c| *c != ']').collect();
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                for _ in 0..=rest.len() {
                    chars.next();
                }
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn is_fatal_batch_err(ran: &Result<(), Fail>, keep_going: bool) -> bool {
    matches!(ran, Err(Fail::Exhausted(_) | Fail::Cancelled)) || (!keep_going && ran.is_err())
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
            ritual::descend(self.output, &path[1..], path)
        } else {
            self.inner.lookup(path)
        }
    }

    fn withheld(&self, path: &[String]) -> bool {
        path[0] != "output" && self.inner.withheld(path)
    }

    fn render_allowance(&self) -> usize {
        self.inner.render_allowance()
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

/// A step's record. An abstained step keeps its status and nothing else:
/// its output is withheld from the frame, and so from every later step,
/// checkpoint, petition and result.
fn abstainable_record(abstained: bool, kind: StepKind, output: Value) -> StepRecord {
    if abstained {
        StepRecord::new(StepStatus::Abstained, kind, Value::Null)
    } else {
        StepRecord::new(StepStatus::Returned, kind, output)
    }
}

/// What a step produced after retries and fallback.
struct Recovered {
    output: Value,
    abstained: bool,
    /// The output came from a fallback that ran because model-dependent
    /// work failed, or that itself held model-dependent steps.
    model_tainted: bool,
    /// Likewise for the abstain mark.
    abstain_marked: bool,
    /// Likewise for partial-failure propagation.
    partial_failure: bool,
    /// Likewise for two-level IFC secret taint propagation.
    secret_tainted: bool,
}

/// Whether rendering `raw` can fail on a value that depends on a partial
/// failure. Everything can (a field or an index that is not there, a value
/// that will not go into text) except a lone reference to a loop's own
/// `counts`, or one of its fields: every loop has all of them.
fn return_can_be_refused(raw: &Value, scope: &Scope) -> bool {
    match raw {
        Value::String(s) => {
            let Ok(refs) = ritual::template_refs(s) else {
                return true;
            };
            let t = s.trim();
            // Lone means the reference is the whole string: its first
            // closing brace is its last character.
            let lone = refs.len() == 1 && t.starts_with("${") && t.find('}') == Some(t.len() - 1);
            refs.iter()
                .any(|p| scope.path_is_partial_failure(p) && !(lone && scope.is_loop_counts(p)))
        }
        Value::Array(a) => a.iter().any(|v| return_can_be_refused(v, scope)),
        Value::Object(m) => m.values().any(|v| return_can_be_refused(v, scope)),
        _ => false,
    }
}

fn may_have_continue_loop(steps: &[Step]) -> bool {
    steps.iter().any(|step| match step {
        Step::Each(e) => e.keep_going || may_have_continue_loop(&e.steps),
        Step::Ritual(_) => true,
        Step::Operation(o) => may_have_continue_loop(&o.fallback),
        Step::Model(m) => may_have_continue_loop(&m.fallback),
        Step::If(b) => {
            may_have_continue_loop(&b.then)
                || may_have_continue_loop(&b.otherwise)
                || b.unknown.as_deref().is_some_and(may_have_continue_loop)
        }
        Step::Match(m) => {
            m.cases.values().any(|b| may_have_continue_loop(b))
                || may_have_continue_loop(&m.otherwise)
        }
    })
}

/// Whether any step here, at any depth, is a model step or calls a child
/// ritual (which may hold one).
fn may_consult_model(steps: &[Step]) -> bool {
    steps.iter().any(|step| match step {
        Step::Model(_) | Step::Ritual(_) => true,
        Step::Operation(o) => may_consult_model(&o.fallback),
        Step::If(b) => {
            may_consult_model(&b.then)
                || may_consult_model(&b.otherwise)
                || b.unknown.as_deref().is_some_and(may_consult_model)
        }
        Step::Match(m) => {
            m.cases.values().any(|b| may_consult_model(b)) || may_consult_model(&m.otherwise)
        }
        Step::Each(e) => may_consult_model(&e.steps),
    })
}

/// Whether any step here, at any depth, can abstain: a model step with
/// `abstain_if`, or a child ritual (which may hold one).
/// Whether any step here, at any depth, could read a file whose digest a
/// held write would pin (or calls a child ritual, which may).
/// Whether running this operation records what it read from a file: the
/// same test `run_operation` applies, made on the definition.
fn op_observes_a_file(cfg: &crate::util::Config, o: &plan::Operation) -> bool {
    let effect = o
        .operation
        .split_once('.')
        .and_then(|(reagent, tool)| reagent::tool_meta(Some(cfg), reagent, tool))
        .map_or("unknown", |t| t.effect);
    matches!(effect, "read" | "unknown")
        && (o.operation.starts_with("file.") || o.arguments.contains_key("path"))
}

fn may_observe_files(cfg: &crate::util::Config, steps: &[Step]) -> bool {
    steps.iter().any(|step| match step {
        Step::Operation(o) => op_observes_a_file(cfg, o) || may_observe_files(cfg, &o.fallback),
        Step::Ritual(_) => true,
        Step::Model(m) => may_observe_files(cfg, &m.fallback),
        Step::If(b) => {
            may_observe_files(cfg, &b.then)
                || may_observe_files(cfg, &b.otherwise)
                || b.unknown.as_deref().is_some_and(|u| may_observe_files(cfg, u))
        }
        Step::Match(m) => {
            m.cases.values().any(|b| may_observe_files(cfg, b)) || may_observe_files(cfg, &m.otherwise)
        }
        Step::Each(e) => may_observe_files(cfg, &e.steps),
    })
}

/// Whether a step restored from a checkpoint could have read a file when it
/// first ran. Steps that have not run yet read theirs in this run, and a
/// write is not a reading.
fn restored_observed_files(
    cfg: &crate::util::Config,
    steps: &[Step],
    restored: &BTreeSet<&str>,
) -> bool {
    let was = |id: &Option<String>| id.as_deref().is_some_and(|id| restored.contains(id));
    steps.iter().any(|step| match step {
        Step::Operation(o) => {
            was(&o.id) && (op_observes_a_file(cfg, o) || may_observe_files(cfg, &o.fallback))
        }
        Step::Ritual(r) => was(&r.id),
        Step::Model(m) => was(&m.id) && may_observe_files(cfg, &m.fallback),
        Step::If(b) => {
            restored_observed_files(cfg, &b.then, restored)
                || restored_observed_files(cfg, &b.otherwise, restored)
                || b.unknown.as_deref().is_some_and(|u| restored_observed_files(cfg, u, restored))
        }
        Step::Match(m) => {
            m.cases.values().any(|b| restored_observed_files(cfg, b, restored))
                || restored_observed_files(cfg, &m.otherwise, restored)
        }
        Step::Each(e) => was(&e.id) && may_observe_files(cfg, &e.steps),
    })
}

fn may_abstain(steps: &[Step]) -> bool {
    steps.iter().any(|step| match step {
        Step::Model(m) => m.model.abstain_if.is_some() || may_abstain(&m.fallback),
        Step::Ritual(_) => true,
        Step::Operation(o) => may_abstain(&o.fallback),
        Step::If(b) => {
            may_abstain(&b.then) || may_abstain(&b.otherwise) || b.unknown.as_deref().is_some_and(may_abstain)
        }
        Step::Match(m) => {
            m.cases.values().any(|b| may_abstain(b)) || may_abstain(&m.otherwise)
        }
        Step::Each(e) => may_abstain(&e.steps),
    })
}

/// The ids a step can add to its frame: its own, and those of steps in its
/// `if` branches and fallbacks, which share the frame.
fn frame_ids(step: &Step, out: &mut Vec<String>) {
    if let Some(id) = step.id() {
        out.push(id.clone());
    }
    match step {
        Step::If(b) => b.then.iter().chain(&b.otherwise).chain(b.unknown.iter().flatten()).for_each(|s| frame_ids(s, out)),
        Step::Match(m) => {
            for b in m.cases.values() {
                b.iter().for_each(|s| frame_ids(s, out));
            }
            m.otherwise.iter().for_each(|s| frame_ids(s, out));
        }
        Step::Operation(o) => o.fallback.iter().for_each(|s| frame_ids(s, out)),
        Step::Model(m) => m.fallback.iter().for_each(|s| frame_ids(s, out)),
        Step::Ritual(_) | Step::Each(_) => {}
    }
}

/// Redact secret-bearing fields (`observed`, `expected`, `would`) from an `Evidence`
/// value before emitting it to public events, `frame.effects`, or petition results.
pub(crate) fn redact_evidence(evidence: Evidence) -> Evidence {
    let red = || Value::String(REDACTED_SENTINEL.into());
    match evidence {
        Evidence::Computed { observed } => Evidence::Computed {
            observed: if observed.is_null() { Value::Null } else { red() },
        },
        Evidence::Reported { observed } => Evidence::Reported {
            observed: if observed.is_null() { Value::Null } else { red() },
        },
        Evidence::Observed { by, .. } => Evidence::Observed {
            by,
            observed: red(),
            expected: red(),
        },
        Evidence::Simulated { .. } => Evidence::Simulated { would: red() },
    }
}

/// The completed top-level steps of a run: the whole frame under `top` as
/// older cores wrote it, then one row per step (`top#ID`). The frame is
/// abstained when any of them is.
#[allow(dead_code)]
pub(crate) fn checkpointed_top(map: &BTreeMap<String, Value>) -> (BTreeMap<String, StepRecord>, bool) {
    let (steps, abstained, _) = checkpointed_top_with_taint(map, false);
    (steps, abstained)
}

/// Like [`checkpointed_top`], also restoring per-step `Taint::Secret` marks.
/// Legacy checkpoints without a `secret_tainted` label fail closed whenever any
/// `secret`-classified root is configured.
pub(crate) fn checkpointed_top_with_taint(
    map: &BTreeMap<String, Value>,
    has_secret_roots: bool,
) -> (BTreeMap<String, StepRecord>, bool, HashSet<String>) {
    let mut abstained = false;
    let mut secret_steps = HashSet::new();
    let mut steps: BTreeMap<String, StepRecord> = match map.get("top") {
        Some(top) => {
            abstained = top["abstained"].as_bool().unwrap_or(false);
            let loaded: BTreeMap<String, StepRecord> =
                serde_json::from_value(top["steps"].clone()).unwrap_or_default();
            if has_secret_roots {
                secret_steps.extend(loaded.keys().cloned());
            }
            loaded
        }
        None => BTreeMap::new(),
    };
    for (path, v) in map.range("top#".to_string()..) {
        let Some(id) = path.strip_prefix("top#") else { break };
        let mut clean = v.clone();
        let flag = clean
            .as_object_mut()
            .and_then(|m| m.remove("secret_tainted"))
            .and_then(|b| b.as_bool());
        if let Ok(record) = serde_json::from_value::<StepRecord>(clean) {
            let is_secret = flag.unwrap_or(has_secret_roots);
            if is_secret {
                secret_steps.insert(id.to_string());
            }
            steps.insert(id.to_string(), record);
        }
    }
    abstained |= steps.values().any(|r| r.status == StepStatus::Abstained);
    // Older cores checkpointed an abstained step with its output.
    for record in steps.values_mut() {
        if record.status == StepStatus::Abstained {
            record.output = Value::Null;
            record.direct = false;
        } else {
            // A finished loop keeps its item envelopes in its output.
            strip_abstained_items(&mut record.output);
        }
    }
    (steps, abstained, secret_steps)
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
    // Older cores checkpointed an abstained item with its outputs.
    for (i, item) in items.iter_mut().enumerate() {
        if item.status == Outcome::Abstained {
            item.outputs.clear();
            item.item = i.to_string();
        } else {
            // A nested loop's envelopes sit in the outer item's outputs.
            item.outputs.values_mut().for_each(strip_abstained_items);
        }
    }
    items
}

/// `- assert:` as the parser writes it: an `if` around one `data.assert`.
fn is_desugared_assert(s: &plan::Branch) -> bool {
    s.otherwise.is_empty()
        && matches!(s.then.as_slice(), [Step::Operation(op)]
            if op.operation == "data.assert" && op.id.as_deref().is_some_and(|id| id.starts_with("_assert_")))
}

/// Strips what older cores kept on abstained loop items, at any depth of
/// `v`: an item envelope with the status `abstained` loses its outputs and
/// is named by its index.
fn strip_abstained_items(v: &mut Value) {
    match v {
        Value::Array(list) => {
            for (i, entry) in list.iter_mut().enumerate() {
                let envelope = entry.as_object().is_some_and(|o| {
                    o.contains_key("item") && o.contains_key("outputs") && o.get("status").and_then(Value::as_str) == Some("abstained")
                });
                if envelope {
                    entry["outputs"] = json!({});
                    entry["item"] = json!(i.to_string());
                } else {
                    strip_abstained_items(entry);
                }
            }
        }
        Value::Object(map) => {
            // One envelope on its own, copied out of a loop's output.
            let envelope = map.contains_key("item") && map.contains_key("outputs") && map.get("status").and_then(Value::as_str) == Some("abstained");
            if envelope {
                map.insert("outputs".into(), json!({}));
                map.insert("item".into(), json!(""));
            } else {
                map.values_mut().for_each(strip_abstained_items);
            }
        }
        _ => {}
    }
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
            if let Some(unknown) = &b.unknown {
                mark_skipped(unknown, into);
            }
        }
        if let Step::Match(m) = step {
            for b in m.cases.values() {
                mark_skipped(b, into);
            }
            mark_skipped(&m.otherwise, into);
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
