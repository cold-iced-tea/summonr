//! The executor: runs one summon's steps in order, with fresh model contexts,
//! mana accounting shared with every ancestor, and authority checked by
//! the core for every tool call.

mod premises;
mod meter;
mod scope;
mod run_state;
mod execute;
mod steps;
mod operation;
mod record;
mod model;
mod child;
mod each;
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
    /// R8H1: one writable set per root run, computed from the unnarrowed grants
    /// of the root ritual and every ritual it can transitively call, passed
    /// unchanged into every child `Run`.
    pub writable_roots: Arc<Vec<std::path::PathBuf>>,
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
#[cfg(test)]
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
mod tests;
