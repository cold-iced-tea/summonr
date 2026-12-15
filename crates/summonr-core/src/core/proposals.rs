//! Immutable, inline ritual drafts and evidence-backed revision proposals.
//! Only an owner decision can inscribe one.
use super::*;
use crate::io::{Gated, Io, Live};
use crate::store::{Proposal, Store};

use crate::requests::MAX_PROPOSAL_DEFINITION_BYTES;
const MAX_SNAPSHOT_BYTES: usize = 512 * 1024;
const MAX_PENDING: i64 = 256;
const MAX_HISTORICAL_RUNS: i64 = 32;
/// How many recent runs are looked through for ones a restricted proposer may see.
const MAX_BASELINE_CASES: usize = 64;
const MAX_MISMATCHES_RECORDED: usize = 8;
const MAX_MISMATCH_VALUE_BYTES: usize = 512;
const MAX_MISMATCH_VALUE_DEPTH: usize = 16;
pub(super) const REVIEW_UNAVAILABLE: &str =
    "local proposal review is unavailable in signed-only mode (rbac.enforce is enabled)";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    definition: String,
    #[serde(default)]
    revises_version: Option<u32>,
    #[serde(default)]
    revises_hash: Option<String>,
}
impl requests::Validate for Submit {
    fn validate(&self) -> Result<(), String> {
        if self.definition.trim().is_empty() || self.definition.len() > MAX_PROPOSAL_DEFINITION_BYTES
        {
            return Err(format!(
                "definition must be nonempty and at most {MAX_PROPOSAL_DEFINITION_BYTES} bytes"
            ));
        }
        if self.revises_version == Some(0) {
            return Err("revises_version must be at least 1".into());
        }
        if let Some(h) = &self.revises_hash {
            if h.trim().is_empty() || h.len() > 128 {
                return Err("revises_hash must be nonempty and at most 128 bytes".into());
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Id {
    id: String,
}
impl requests::Validate for Id {
    fn validate(&self) -> Result<(), String> {
        if self.id.is_empty() || self.id.len() > 128 {
            return Err("proposal id must be nonempty and at most 128 bytes".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Accept {
    id: String,
    #[serde(default)]
    confirm: bool,
}
impl requests::Validate for Accept {
    fn validate(&self) -> Result<(), String> {
        if self.id.is_empty() || self.id.len() > 128 {
            return Err("proposal id must be nonempty and at most 128 bytes".into());
        }
        Ok(())
    }
}

/// The sample query: the newest finished top-level runs of one version.
fn sample_sql(visible: &str) -> String {
    format!(
        "SELECT id FROM summons WHERE ritual=?1 AND version=?2 AND status='ended' AND parent IS NULL AND {visible} ORDER BY ended DESC, id DESC LIMIT ?3"
    )
}

/// Whether `v` nests deeper than `left` levels.
fn nests_deeper_than(v: &Value, left: usize) -> bool {
    match v {
        Value::Array(a) => left == 0 || a.iter().any(|x| nests_deeper_than(x, left - 1)),
        Value::Object(m) => left == 0 || m.values().any(|x| nests_deeper_than(x, left - 1)),
        _ => false,
    }
}

/// A mismatch value as it is shown in a review: whole when it is small and
/// shallow, and as text otherwise. A small value can still nest deeper
/// than a stored review can be read back.
fn bounded_preview(v: &Value) -> Value {
    let s = serde_json::to_string(v).unwrap_or_default();
    if s.len() <= MAX_MISMATCH_VALUE_BYTES && !nests_deeper_than(v, MAX_MISMATCH_VALUE_DEPTH) {
        v.clone()
    } else {
        let mut end = MAX_MISMATCH_VALUE_BYTES;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        json!({"truncated_preview": format!("{}…", &s[..end]), "bytes": s.len()})
    }
}

struct HistoricalRun {
    outcome: String,
    id: String,
    inputs: Value,
    result: Value,
    requests: u64,
    tokens: u64,
    cost_microusd: Option<u64>,
    tool_calls: Option<u64>,
    duration_ms: u64,
}

/// Collect and check child pins, including edges in older saved definitions. The
/// compiler pins direct edges, while saved children must already be pinned.
fn check_pins(
    def: &Ritual,
    resolve: &impl Fn(&str, u32) -> Result<Option<ritual::Resolved>, RpcErr>,
) -> Result<Value, RpcErr> {
    let mut seen = BTreeSet::new();
    let mut pending = vec![def.clone()];
    while let Some(def) = pending.pop() {
        let mut steps: Vec<_> = def.steps.iter().chain(&def.finally).collect();
        while let Some(step) = steps.pop() {
            for body in step.child_blocks() {
                steps.extend(body);
            }
            let Some(name) = step.ritual.as_deref() else {
                continue;
            };
            let (Some(version), Some(hash)) = (step.version, step.hash.as_deref()) else {
                return Err(RpcErr::conflict(format!(
                    "child ritual `{name}` is not pinned by version and hash"
                )));
            };
            if seen.insert((name.to_string(), version, hash.to_string())) {
                let (_, saved_hash, child) = resolve(name, version)?.ok_or_else(|| {
                    RpcErr::conflict(format!(
                        "pinned child ritual `{name}` v{version} is unavailable"
                    ))
                })?;
                if saved_hash != hash
                    || (ritual::content_hash(&child) != hash
                        && ritual::legacy_content_hash(&child) != hash)
                {
                    return Err(RpcErr::conflict(format!(
                        "pinned child ritual `{name}` v{version} differs from its recorded hash"
                    )));
                }
                pending.push(child);
            }
        }
    }
    Ok(json!(seen
        .into_iter()
        .map(|(name, version, hash)| { json!({"name": name, "version": version, "hash": hash}) })
        .collect::<Vec<_>>()))
}

impl Core {
    /// The most recent runs of the base version that `viewer` may see. The
    /// candidate is run on their inputs and the proposer learns how many
    /// outputs matched, so a run the proposer could not read is not sampled:
    /// it is neither loaded nor counted towards the sample.
    fn sample_historical_runs(
        &self,
        name: &str,
        base_version: u32,
        viewer: Option<&principal::PrincipalId>,
    ) -> Result<Vec<HistoricalRun>, RpcErr> {
        // Visibility is part of the query, so the limit counts only runs
        // the viewer may see: runs it may not see cannot push its own out
        // of the sample. One query, so the work is bounded by the limit.
        let restricted = viewer.filter(|who| !self.can_see_all(who));
        let (visible, visible_params) = match restricted {
            Some(who) => self.sql_visibility(who, false).summon_sql_clause("", 4),
            None => ("1=1".to_string(), Vec::new()),
        };
        let ids: Vec<String> = {
            let db = self.db.lock().unwrap();
            let mut st = db.prepare(&sample_sql(&visible)).map_err(storage_error)?;
            let mut bound: Vec<rusqlite::types::Value> = vec![
                name.to_string().into(),
                i64::from(base_version).into(),
                MAX_HISTORICAL_RUNS.into(),
            ];
            bound.extend(visible_params.into_iter().map(Into::into));
            let rows = st
                .query_map(rusqlite::params_from_iter(bound), |r| r.get(0))
                .map_err(storage_error)?;
            rows.collect::<Result<_, _>>().map_err(storage_error)?
        };
        // The query narrows; what may be seen is still decided where every
        // other read decides it.
        let ids: Vec<String> = ids
            .into_iter()
            .filter(|id| restricted.is_none_or(|who| self.summon_visible_to(who, id, false)))
            .collect();
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare(
                "SELECT id, inputs, result, requests, tokens, cost_microusd, tool_calls, started, ended, outcome
                 FROM summons WHERE id=?1",
            )
            .map_err(storage_error)?;
        let mut runs = Vec::with_capacity(ids.len());
        for id in ids {
            let run = st
                .query_row([&id], |r| {
                    let started: i64 = r.get(7)?;
                    let ended: Option<i64> = r.get(8)?;
                    let duration_ms = ended
                        .unwrap_or(started)
                        .saturating_sub(started)
                        .max(0) as u64;
                    Ok(HistoricalRun {
                        outcome: r
                            .get::<_, Option<String>>(9)?
                            .unwrap_or_else(|| "unknown".into()),
                        id: r.get(0)?,
                        inputs: crate::store::json_value(r.get(1)?)?,
                        result: crate::store::json_value(r.get(2)?)?,
                        requests: r.get::<_, u64>(3)?,
                        tokens: r.get::<_, u64>(4)?,
                        cost_microusd: r.get::<_, Option<u64>>(5)?,
                        tool_calls: r.get::<_, Option<u64>>(6)?,
                        duration_ms,
                    })
                })
                .optional()
                .map_err(storage_error)?;
            runs.extend(run);
        }
        Ok(runs)
    }

    fn refuse_when_queue_is_full(&self, db: &rusqlite::Connection) -> Result<(), RpcErr> {
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM ritual_proposals WHERE status='pending'", [], |row| row.get(0))
            .map_err(storage_error)?;
        if count >= MAX_PENDING {
            return Err(RpcErr::conflict(format!(
                "the ritual proposal queue is full ({MAX_PENDING} pending proposals)"
            )));
        }
        Ok(())
    }

    fn run_sealed_candidate(
        self: &Arc<Self>,
        candidate: &Ritual,
        cand_hash: &str,
        inputs: Map<String, Value>,
        series: &str,
    ) -> Result<(Outcome, Value, Option<String>, u64), RpcErr> {
        let spec = Spec {
            target: candidate.ritual.clone(),
            version: None,
            args: inputs,
            scripted: true,
            limits: drills::draft_mana(),
            ..Default::default()
        };
        let mut r =
            self.resolve_definition(&spec, candidate.clone(), 0, cand_hash.to_string(), false)?;
        r.refuse = None;
        r.warnings.clear();
        r.grants.clear();
        r.missing.clear();
        r.paused_grants.clear();
        let io: Arc<dyn Io> = Arc::new(Gated::sealed(Arc::new(Live)));
        let started = Instant::now();
        let run = {
            let _admission = self.admission.lock().unwrap();
            self.admit()?;
            self.make_run(r, None, Some(series), Some(io)).1
        };
        let fin = self.complete(run, false);
        let elapsed_ms = started.elapsed().as_millis() as u64;
        Ok((fin.outcome, fin.result, fin.error, elapsed_ms))
    }

    fn run_sealed_touchstone(
        self: &Arc<Self>,
        t_name: &str,
        t_version: u32,
        t_hash: &str,
        inputs: Map<String, Value>,
        series: &str,
    ) -> Result<Value, String> {
        let Some((_, actual_hash, t_def)) = self
            .load_ritual(t_name, Some(t_version))
            .map_err(|e| e.message)?
        else {
            return Err(format!("touchstone `{t_name}` v{t_version} is unavailable"));
        };
        if actual_hash != t_hash {
            return Err(format!(
                "touchstone `{t_name}` v{t_version} hash differs from baseline"
            ));
        }
        let (outcome, result, err, _) = self
            .run_sealed_candidate(&t_def, &actual_hash, inputs, series)
            .map_err(|e| e.message)?;
        match outcome {
            Outcome::Returned => Ok(result),
            other => Err(format!(
                "touchstone `{t_name}` {other}: {}",
                err.unwrap_or_default()
            )),
        }
    }

    /// Compute deterministic offline verification and historical telemetry proof
    /// for a revision proposal (`base_version -> candidate`).
    fn compute_transmutation_proof(
        self: &Arc<Self>,
        name: &str,
        base_version: u32,
        candidate: &Ritual,
        cand_hash: &str,
        cand_report: &ritual::ValidationReport,
        viewer: Option<&principal::PrincipalId>,
    ) -> Result<(Value, Value), RpcErr> {
        let historical = self.sample_historical_runs(name, base_version, viewer)?;
        let runs_sampled = historical.len();
        let mut outcomes = super::transmutation::outcome_counts();
        let untouched = super::transmutation::untouched_model_sites(candidate);
        let mut max_requests = 0u64;
        let mut max_tokens = 0u64;
        let mut max_cost_microusd: Option<u64> = None;
        let mut max_tool_calls: Option<u64> = None;
        let mut max_hist_duration_ms = 0u64;

        for run in &historical {
            *outcomes.entry(run.outcome.clone()).or_default() += 1;
            max_requests = max_requests.max(run.requests);
            max_tokens = max_tokens.max(run.tokens);
            if let Some(c) = run.cost_microusd {
                max_cost_microusd = Some(max_cost_microusd.unwrap_or(0).max(c));
            }
            if let Some(tc) = run.tool_calls {
                max_tool_calls = Some(max_tool_calls.unwrap_or(0).max(tc));
            }
            max_hist_duration_ms = max_hist_duration_ms.max(run.duration_ms);
        }

        let mut exhausted_axes = Vec::new();
        if runs_sampled > 0 {
            if candidate.mana.requests.is_some_and(|lim| max_requests > lim) {
                exhausted_axes.push("requests".to_string());
            }
            if candidate.mana.tokens.is_some_and(|lim| max_tokens > lim) {
                exhausted_axes.push("tokens".to_string());
            }
            if candidate
                .mana
                .cost_microusd()
                .ok()
                .flatten()
                .is_some_and(|lim| max_cost_microusd.unwrap_or(0) > lim)
            {
                exhausted_axes.push("cost".to_string());
            }
            if candidate
                .mana
                .tool_calls
                .is_some_and(|lim| max_tool_calls.unwrap_or(0) > lim)
            {
                exhausted_axes.push("tool_calls".to_string());
            }
            if candidate
                .mana
                .time_ms()
                .ok()
                .flatten()
                .is_some_and(|lim| max_hist_duration_ms > lim)
            {
                exhausted_axes.push("time".to_string());
            }
        }
        let would_exhaust_historical_runs = !exhausted_axes.is_empty();

        let offline_executable = ritual::is_offline_executable(candidate, cand_report);
        let mut baseline_cases_checked = 0usize;
        let mut baseline_passed = 0usize;
        let mut historical_runs_checked = 0usize;
        let mut exact_output_matches = 0usize;
        let mut schema_valid = true;
        let mut replay_max_duration_ms = 0u64;
        let mut mismatches: Vec<Value> = Vec::new();

        if offline_executable {
            let series = new_id("proof");
            // 1. Baseline cases (expect or pinned touchstone). They are the
            // owner's: a proposer who cannot see every run is not answered
            // from them.
            let baseline = match viewer {
                Some(who) if !self.can_see_all(who) => None,
                _ => self.baseline(name, base_version)?,
            };
            if let Some(base_row) = baseline {
                if let Some(set_raw) = base_row["set_json"].as_str() {
                    if let Ok(set) = serde_json::from_str::<AssaySet>(set_raw) {
                        let pinned_ts = base_row.get("touchstone").and_then(|t| {
                            Some((
                                t["name"].as_str()?.to_string(),
                                t["version"].as_u64()? as u32,
                                t["hash"].as_str()?.to_string(),
                            ))
                        });
                        for case in set.cases.iter().take(MAX_BASELINE_CASES) {
                            baseline_cases_checked += 1;
                            let run_res = self.run_sealed_candidate(
                                candidate,
                                cand_hash,
                                case.inputs.clone(),
                                &series,
                            );
                            match run_res {
                                Ok((outcome, got, err, elapsed_ms)) => {
                                    replay_max_duration_ms = replay_max_duration_ms.max(elapsed_ms);
                                    if outcome != Outcome::Returned {
                                        schema_valid = false;
                                        if mismatches.len() < MAX_MISMATCHES_RECORDED {
                                            mismatches.push(json!({
                                                "source": "baseline",
                                                "case": case.id,
                                                "outcome": outcome,
                                                "error": err,
                                            }));
                                        }
                                        continue;
                                    }
                                    let expected_map = match &pinned_ts {
                                        Some((t_name, t_ver, t_hash)) => {
                                            match self.run_sealed_touchstone(
                                                t_name,
                                                *t_ver,
                                                t_hash,
                                                case.inputs.clone(),
                                                &series,
                                            ) {
                                                Ok(Value::Object(m)) => Ok(m),
                                                Ok(other) => Err(format!(
                                                    "touchstone returned non-object: {other}"
                                                )),
                                                Err(e) => Err(e),
                                            }
                                        }
                                        None => Ok(case.expect.clone()),
                                    };
                                    match expected_map {
                                        Ok(expect) => {
                                            let matched = expect.iter().all(|(k, want)| {
                                                let path: Vec<String> =
                                                    k.split('.').map(String::from).collect();
                                                ritual::descend(&got, &path, &path)
                                                    .map(|actual| {
                                                        ritual::values_equal(&actual, want)
                                                    })
                                                    .unwrap_or(false)
                                            });
                                            if matched {
                                                baseline_passed += 1;
                                            } else if mismatches.len() < MAX_MISMATCHES_RECORDED {
                                                mismatches.push(json!({
                                                    "source": "baseline",
                                                    "case": case.id,
                                                    "expected": bounded_preview(&Value::Object(expect)),
                                                    "got": bounded_preview(&got),
                                                }));
                                            }
                                        }
                                        Err(ts_err) => {
                                            if mismatches.len() < MAX_MISMATCHES_RECORDED {
                                                mismatches.push(json!({
                                                    "source": "baseline",
                                                    "case": case.id,
                                                    "touchstone_error": ts_err,
                                                }));
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    schema_valid = false;
                                    if mismatches.len() < MAX_MISMATCHES_RECORDED {
                                        mismatches.push(json!({
                                            "source": "baseline",
                                            "case": case.id,
                                            "error": e.message,
                                        }));
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 2. Sampled historical `Returned` runs.
            for run in &historical {
                let Some(input_map) = run.inputs.as_object() else {
                    continue;
                };
                if !matches!(run.outcome.as_str(), "returned" | "held") || run.result.is_null() {
                    continue;
                }
                historical_runs_checked += 1;
                match self.run_sealed_candidate(candidate, cand_hash, input_map.clone(), &series) {
                    Ok((outcome, got, err, elapsed_ms)) => {
                        replay_max_duration_ms = replay_max_duration_ms.max(elapsed_ms);
                        if outcome != Outcome::Returned {
                            schema_valid = false;
                            if mismatches.len() < MAX_MISMATCHES_RECORDED {
                                mismatches.push(json!({
                                    "source": "historical_run",
                                    "summon": run.id,
                                    "outcome": outcome,
                                    "error": err,
                                }));
                            }
                            continue;
                        }
                        if ritual::values_equal(&got, &run.result) {
                            exact_output_matches += 1;
                        } else if mismatches.len() < MAX_MISMATCHES_RECORDED {
                            mismatches.push(json!({
                                "source": "historical_run",
                                "summon": run.id,
                                "expected": bounded_preview(&run.result),
                                "got": bounded_preview(&got),
                            }));
                        }
                    }
                    Err(e) => {
                        schema_valid = false;
                        if mismatches.len() < MAX_MISMATCHES_RECORDED {
                            mismatches.push(json!({
                                "source": "historical_run",
                                "summon": run.id,
                                "error": e.message,
                            }));
                        }
                    }
                }
            }
        }

        let proof = json!({
            "offline_executed": offline_executable,
            "baseline_cases_checked": baseline_cases_checked,
            "baseline_passed": baseline_passed,
            "historical_runs_checked": historical_runs_checked,
            "exact_output_matches": exact_output_matches,
            "schema_valid": schema_valid,
            "max_duration_ms": replay_max_duration_ms,
            "mismatches": mismatches,
            "observed_telemetry": {
                "runs_sampled": runs_sampled,
                "outcomes": outcomes,
                "untouched_model_sites": untouched,
                "paired_assay_verified": false,
                "max_requests": max_requests,
                "max_tokens": max_tokens,
                "max_cost_microusd": max_cost_microusd,
                "max_tool_calls": max_tool_calls,
                "max_duration_ms": max_hist_duration_ms,
                "would_exhaust_historical_runs": would_exhaust_historical_runs,
                "exhausted_axes": exhausted_axes,
            },
        });
        let proof_digest = crate::util::canonical_sha256(&proof);
        let summary = json!({
            "offline_executed": offline_executable,
            "baseline_cases_checked": baseline_cases_checked,
            "baseline_passed": baseline_passed,
            "historical_runs_checked": historical_runs_checked,
            "exact_output_matches": exact_output_matches,
            "schema_valid": schema_valid,
            "runs_sampled": runs_sampled,
            "outcomes": outcomes,
            "untouched_model_sites": untouched,
            "paired_assay_verified": false,
            "would_exhaust_historical_runs": would_exhaust_historical_runs,
            "proof_digest": proof_digest,
        });
        Ok((proof, summary))
    }

    fn grant_impact_summary(&self, name: &str, base_hash: &str, candidate_hash: &str) -> Result<Value, RpcErr> {
        let db = self.db.lock().unwrap();
        let bindings = Store::grant_bindings(&db, name)?;
        // Grants are bound to content. A candidate equal to an older version
        // carries that version's hash, so its grants apply again on acceptance.
        let reactivated_grants = if candidate_hash == base_hash {
            0
        } else {
            bindings
                .iter()
                .filter(|(_, h)| h.as_deref() == Some(candidate_hash))
                .count()
        };
        let pinned_grants = bindings
            .iter()
            .filter(|(_, h)| h.as_deref() == Some(base_hash))
            .count();
        let unpinned_grants = bindings.iter().filter(|(_, h)| h.is_none()).count();
        let approval_floors = bindings
            .iter()
            .filter(|(g, _)| g.hold > ritual::Floor::Never)
            .count();
        Ok(json!({
            "pinned_grants": pinned_grants,
            "unpinned_grants": unpinned_grants,
            "reactivated_grants": reactivated_grants,
            "approval_floors": approval_floors,
            "pinned_grants_stay_pinned_to_base": true,
            "approval_floors_preserved": true,
        }))
    }

    pub(super) fn propose_ritual_as(
        self: &Arc<Self>,
        params: Value,
        familiar: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let Submit {
            definition,
            revises_version,
            revises_hash,
        } = decode(params)?;
        let actor = familiar
            .map(str::to_string)
            .unwrap_or_else(audit::current_actor);
        // Unsigned submissions share a namespace across local processes.
        let caller = if familiar.is_some() || actor.starts_with("operator:") {
            actor.as_str()
        } else {
            "local"
        };
        let is_revision = revises_version.is_some() || revises_hash.is_some();

        // Fast-path replay for new-ritual proposals before any compilation work.
        if !is_revision {
            let source_hash = sha256_hex(definition.as_bytes());
            if let Some(proposal) =
                Store::proposal_replay(&self.db.lock().unwrap(), caller, &source_hash)?
            {
                return Ok(proposal.summary());
            }
        }
        if self.cfg.core.owner_channel == crate::util::OwnerChannel::Key
            && !self.owner_has_key()?
            && self.org_mode().map_err(RpcErr::storage)? != super::org::OrgMode::Active
        {
            return Err(RpcErr::new("not_authorized", 4, REVIEW_UNAVAILABLE));
        }

        // Enforce child `Act::Run` for every principal (owner, operator, Agent, familiar).
        let principal_who = principal::require_principal()?;
        let missing = std::cell::RefCell::new(None::<String>);
        let resolve = |name: &str, version: Option<u32>| {
            let found = if self
                .authorize(&principal_who, &principal::Act::Run { ritual: name })
                .is_err()
            {
                Ok(None)
            } else {
                self.load_ritual(name, version)
            };
            if matches!(found, Ok(None)) {
                missing.borrow_mut().get_or_insert_with(|| name.to_string());
            }
            found
        };
        let for_familiar = |e: RpcErr| match (familiar, missing.borrow().as_deref()) {
            (Some(caller), Some(name)) => {
                super::familiars::not_for_familiar(caller, "ritual", name)
            }
            _ => e,
        };
        let def = ritual::parse_file(&definition).map_err(RpcErr::invalid)?;

        // For revision proposals, authorize `Act::Run { ritual }` and verify the
        // target base version/hash before compiling or computing proofs.
        let base_info: Option<(u32, String, Ritual)> = if is_revision {
            let who = principal::require_principal()?;
            if let Err(e) = self.authorize(&who, &principal::Act::Run { ritual: &def.ritual }) {
                if let Some(fam) = familiar {
                    return Err(super::familiars::not_for_familiar(
                        fam,
                        "ritual",
                        &def.ritual,
                    ));
                }
                return Err(e);
            }
            let Some((latest_v, latest_hash, base_def)) = self.load_ritual(&def.ritual, None)?
            else {
                if let Some(fam) = familiar {
                    return Err(super::familiars::not_for_familiar(
                        fam,
                        "ritual",
                        &def.ritual,
                    ));
                }
                return Err(RpcErr::conflict(format!(
                    "cannot revise `{}`: no saved ritual with that name",
                    def.ritual
                )));
            };
            if let Some(want_v) = revises_version {
                if want_v != latest_v {
                    return Err(RpcErr::conflict(format!(
                        "cannot revise `{}` v{want_v}: latest saved version is v{latest_v}",
                        def.ritual
                    )));
                }
            }
            if let Some(want_h) = revises_hash.as_deref() {
                if want_h != latest_hash {
                    return Err(RpcErr::conflict(format!(
                        "cannot revise `{}`: base hash `{want_h}` does not match latest v{latest_v} (`{latest_hash}`)",
                        def.ritual
                    )));
                }
            }
            Some((latest_v, latest_hash, base_def))
        } else {
            None
        };

        let source_hash = match &base_info {
            Some((base_v, base_h, _)) => {
                sha256_hex(format!("rev:{base_v}:{base_h}\n{definition}").as_bytes())
            }
            None => sha256_hex(definition.as_bytes()),
        };
        {
            // One look at both: a full queue still answers a replay.
            let db = self.db.lock().unwrap();
            if let Some(proposal) = Store::proposal_replay(&db, caller, &source_hash)? {
                return Ok(proposal.summary());
            }
            // Checked again when it is stored; here it keeps a full queue
            // from paying for a proof that will be refused.
            self.refuse_when_queue_is_full(&db)?;
        }

        let InlineContract {
            def,
            effects,
            return_types,
            mut warnings,
        } = self
            .prepare_inline(def, &|name, version| resolve(name, version).ok().flatten())
            .map_err(for_familiar)?;
        warnings.extend(ritual::lint(&def));
        let children =
            check_pins(&def, &|name, version| resolve(name, Some(version))).map_err(for_familiar)?;
        let canonical = ritual::canonical_json(&def);
        let cand_hash = sha256_hex(canonical.as_bytes());

        let mut review_val = json!({
            "language_version": def.language_version,
            "requires": def.requires,
            "effects": effects,
            "children": children,
            "mana": def.mana,
            "inputs": def.inputs,
            "reagents": def.reagents,
            "model": def.model,
            "settings": def.settings,
            "return_types": return_types,
            "output_schema": def.output_schema,
            "warnings": warnings,
            "max_depth": self.cfg.max_depth(),
        });

        let mut revision_kind: Option<String> = None;
        let mut proof_summary_out: Option<Value> = None;
        let mut proof_digest_out: Option<String> = None;
        let (revises_v_col, revises_h_col) = if let Some((base_v, base_h, base_def)) = &base_info {
            let base_report = ritual::validate_ritual(
                base_def,
                &|name, version| resolve(name, version).ok().flatten(),
                Some(&self.cfg),
                self.cfg.max_depth(),
            )
            .map_err(|errors| RpcErr::conflict(ritual::contract_message(&errors)))?;
            let cand_report = ritual::ValidationReport {
                effects: effects.clone(),
                return_types: return_types.clone(),
                warnings: warnings.clone(),
            };
            let diff = ritual::diff_revisions_with_catalog(
                base_def,
                &base_report,
                &def,
                &cand_report,
                &|name, version| resolve(name, version).ok().flatten(),
                &summonr_reagents::reagent::BuiltinCatalog(Some(&self.cfg)),
            );
            // Submitting runs the proposer's candidate, so it runs only on
            // what the proposer may already see. The proof against every
            // run and the baseline is made when the owner opens the review.
            let restricted = (!self.can_see_all(&principal_who)).then_some(principal_who.clone());
            let (proof, proof_summary) = self.compute_transmutation_proof(
                &def.ritual,
                *base_v,
                &def,
                &cand_hash,
                &cand_report,
                restricted.as_ref(),
            )?;
            let grant_impact = self.grant_impact_summary(&def.ritual, base_h, &cand_hash)?;
            let digest = proof_summary["proof_digest"]
                .as_str()
                .unwrap_or("")
                .to_string();
            let kind_str = diff.kind.as_str().to_string();
            review_val["revises"] = json!({"version": base_v, "hash": base_h});
            review_val["revision_diff"] = json!(diff);
            review_val["transmutation_proof"] = proof;
            review_val["proof_summary"] = proof_summary.clone();
            review_val["proof_digest"] = json!(digest);
            // What a replayed submission is answered with, whatever the
            // owner's review later adds.
            review_val["proposer_proof_summary"] = proof_summary.clone();
            if restricted.is_some() {
                review_val["proof_scope"] = json!("proposer");
            }
            review_val["grant_impact"] = grant_impact;
            revision_kind = Some(kind_str);
            proof_summary_out = Some(proof_summary);
            proof_digest_out = Some(digest);
            (Some(*base_v), Some(base_h.clone()))
        } else {
            (None, None)
        };

        let review = review_val.to_string();
        // A review that cannot be read back cannot be reviewed.
        if serde_json::from_str::<Value>(&review).is_err() {
            return Err(RpcErr::invalid("the proposal nests too deeply for its review to be read back"));
        }
        if canonical.len() + review.len() > MAX_SNAPSHOT_BYTES {
            return Err(RpcErr::invalid(format!(
                "compiled proposal and review exceed {MAX_SNAPSHOT_BYTES} bytes"
            )));
        }

        let proposal = Proposal {
            id: new_id("pr"),
            name: def.ritual,
            hash: cand_hash,
            status: "pending".into(),
            revises_version: revises_v_col,
            revises_hash: revises_h_col.clone(),
            kind: revision_kind.clone(),
            proof_summary: proof_summary_out,
        };
        self.db.tx_immediate(|tx| {
            if let Some(prior) = Store::proposal_replay(tx, caller, &source_hash)? {
                return Ok(prior.summary());
            }
            self.refuse_when_queue_is_full(tx)?;
            tx.execute(
                "INSERT INTO ritual_proposals
                    (id, caller, submitter, source_hash, name, hash, source, def, review, status, created, revises_version, revises_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10, ?11, ?12)",
                params![
                    proposal.id,
                    caller,
                    actor,
                    source_hash,
                    proposal.name,
                    proposal.hash,
                    definition,
                    canonical,
                    review,
                    now_ms(),
                    proposal.revises_version,
                    proposal.revises_hash,
                ],
            )?;
            let mut audit_detail = json!({"name": proposal.name, "hash": proposal.hash});
            if let (Some(bv), Some(bh)) = (proposal.revises_version, proposal.revises_hash.as_deref()) {
                audit_detail["base_version"] = json!(bv);
                audit_detail["base_hash"] = json!(bh);
            }
            if let Some(k) = &revision_kind {
                audit_detail["kind"] = json!(k);
            }
            if let Some(d) = &proof_digest_out {
                audit_detail["proof_digest"] = json!(d);
            }
            audit::append_audit_tx(
                tx,
                &self.key,
                &actor,
                "proposal.submit",
                &proposal.id,
                "ok",
                &audit_detail,
            )?;
            Ok(proposal.summary())
        })
    }

    fn proposal_ritual_name(&self, id: &str) -> Result<Option<String>, RpcErr> {
        self.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT name FROM ritual_proposals WHERE id=?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_error)
    }

    fn require_proposal_ritual_scope(
        &self,
        who: &principal::PrincipalId,
        id: &str,
    ) -> Result<(), RpcErr> {
        if matches!(who, principal::PrincipalId::Owner) {
            return Ok(());
        }
        let eff = self.effective_principal(who)?;
        if let Some(ritual) = self.proposal_ritual_name(id)? {
            if !eff.scope.allows_ritual(&ritual) {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    format!("ritual `{ritual}` is outside your scope"),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn proposal_list(&self, params: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let eff = self.effective_principal(&who)?;
        let _: requests::Empty = decode(params)?;
        let raw = self.db.proposal_list(MAX_PENDING)?;
        if matches!(who, principal::PrincipalId::Owner) {
            return Ok(raw);
        }
        let filtered: Vec<Value> = raw
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| {
                item.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|ritual| eff.scope.allows_ritual(ritual))
            })
            .cloned()
            .collect();
        Ok(Value::Array(filtered))
    }

    pub(super) fn proposal_show(self: &Arc<Self>, params: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let Id { id } = decode(params)?;
        self.require_proposal_ritual_scope(&who, &id)?;
        self.complete_proof(&id)?;
        let mut shown = self.db.proposal(&id)?;
        // A proof holds other principals' inputs and outputs. Whoever cannot
        // see every run reads the review without it.
        if !self.can_see_all(&who) {
            if let Some(review) = shown["review"].as_object_mut() {
                let had_proof = review.remove("transmutation_proof").is_some();
                for key in ["proof_summary", "proof_digest", "proposer_proof_summary"] {
                    review.remove(key);
                }
                if had_proof {
                    review.insert("proof_withheld".into(), json!(true));
                }
            }
        }
        // Grants change after submission: count them as they stand now.
        if shown["status"] == "pending" {
            if let (Some(name), Some(hash), Some(base)) = (
                shown["name"].as_str(),
                shown["hash"].as_str(),
                shown["revises"]["hash"].as_str(),
            ) {
                shown["review"]["grant_impact"] = self.grant_impact_summary(name, base, hash)?;
            }
        }
        Ok(shown)
    }

    /// A restricted proposer's revision arrives proven only against the runs
    /// it could see. When someone who sees every run opens or decides it,
    /// the proof is made in full, as them, and kept.
    fn complete_proof(self: &Arc<Self>, id: &str) -> Result<(), RpcErr> {
        if principal::require_principal().is_ok_and(|who| !self.can_see_all(&who)) {
            return Ok(());
        }
        let row: Option<(String, String, String, String, String, Option<u32>)> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT name, hash, status, def, review, revises_version FROM ritual_proposals WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let Some((name, hash, status, canonical, stored, Some(base_v))) = row else {
            return Ok(());
        };
        let Ok(mut review) = serde_json::from_str::<Value>(&stored) else {
            return Ok(());
        };
        if status != "pending" || review["proof_scope"] != "proposer" {
            return Ok(());
        }
        let def = ritual::decode_stored(&canonical)
            .map_err(|e| RpcErr::storage(format!("invalid stored proposal: {e}")))?;
        let report = ritual::validate_ritual(
            &def,
            &|n, v| self.load_ritual(n, v).ok().flatten(),
            Some(&self.cfg),
            self.cfg.max_depth(),
        )
        .map_err(|errors| RpcErr::conflict(ritual::contract_message(&errors)))?;
        let (proof, summary) =
            self.compute_transmutation_proof(&name, base_v, &def, &hash, &report, None)?;
        review["proof_digest"] = summary["proof_digest"].clone();
        review["transmutation_proof"] = proof;
        review["proof_summary"] = summary;
        review["proof_scope"] = json!("all");
        let review = review.to_string();
        // What replaces a readable review must be readable too.
        if serde_json::from_str::<Value>(&review).is_err() {
            return Err(RpcErr::invalid("the full proof cannot be stored: it nests too deeply to be read back"));
        }
        if canonical.len() + review.len() > MAX_SNAPSHOT_BYTES {
            return Err(RpcErr::invalid(format!(
                "compiled proposal and review exceed {MAX_SNAPSHOT_BYTES} bytes"
            )));
        }
        // Unchanged since it was read, or someone else got there first.
        self.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE ritual_proposals SET review=?2 WHERE id=?1 AND status='pending' AND review=?3",
                params![id, review, stored],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    pub(super) fn proposal_decide(self: &Arc<Self>, params: Value, accept: bool) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        if accept {
            let Accept { id, confirm } = decode(params)?;
            self.require_proposal_ritual_scope(&who, &id)?;
            // What is accepted is what the full proof was made for.
            self.complete_proof(&id)?;
            return self.save_ritual_as(&who, inscribe::SaveSource::Proposal { id: &id, confirm });
        }
        let Id { id } = decode(params)?;
        self.require_proposal_ritual_scope(&who, &id)?;
        self.proposal_decide_inner(&id, false, false)
    }

    /// Execute a proposal decision inside an immediate transaction.
    ///
    /// **Caller invariant:** when `accept == true`, ONLY `Core::save_ritual_as`
    /// may call this helper, after authorizing `Act::Save { ritual }`. Direct
    /// callers may only pass `accept == false` (reject).
    pub(super) fn proposal_decide_inner(
        &self,
        id: &str,
        accept: bool,
        confirm: bool,
    ) -> Result<Value, RpcErr> {
        let id = id.to_string();
        let status = if accept { "accepted" } else { "rejected" };
        let out = self.db.tx_immediate(|tx| {
            struct ProposalRow {
                name: String,
                hash: String,
                prior: String,
                canonical: String,
                review: String,
                revises_version: Option<u32>,
                revises_hash: Option<String>,
                accepted_version: Option<u32>,
            }
            let ProposalRow {
                name,
                hash,
                prior,
                canonical,
                review,
                revises_version,
                revises_hash,
                accepted_version,
            } = tx
                .query_row(
                    "SELECT name, hash, status, def, review, revises_version, revises_hash, accepted_version
                     FROM ritual_proposals WHERE id=?1",
                    [&id],
                    |row| {
                        Ok(ProposalRow {
                            name: row.get(0)?,
                            hash: row.get(1)?,
                            prior: row.get(2)?,
                            canonical: row.get(3)?,
                            review: row.get(4)?,
                            revises_version: row.get(5)?,
                            revises_hash: row.get(6)?,
                            accepted_version: row.get(7)?,
                        })
                    },
                )
                .optional()?
                .ok_or_else(|| RpcErr::not_found(format!("no ritual proposal `{id}`")))?;

            let mut result = Proposal {
                id: id.clone(),
                name: name.clone(),
                hash: hash.clone(),
                status: status.into(),
                revises_version,
                revises_hash: revises_hash.clone(),
                kind: None,
                proof_summary: None,
            }
            .summary();
            if prior == status {
                if accept {
                    let expected_v = accepted_version.unwrap_or(1);
                    let version: u32 = tx
                        .query_row(
                            "SELECT version FROM rituals WHERE name=?1 AND version=?2 AND hash=?3",
                            params![name, expected_v, hash],
                            |row| row.get(0),
                        )
                        .optional()?
                        .ok_or_else(|| RpcErr::storage("accepted proposal version is missing"))?;
                    result["version"] = json!(version);
                    // The same answer about its grants as the first time,
                    // counted as they stand now, while it is still the
                    // latest version.
                    let latest = Store::ritual_in(tx, &name, None)?
                        .is_some_and(|(v, h, _)| v == version && h == hash);
                    if revises_hash.is_some() && latest {
                        let suspended = Self::pending_bindings(tx, &name, &hash)?.len();
                        if suspended > 0 {
                            result["suspended_grants"] = json!(suspended);
                        }
                        // As on the first accept: content equal to its own
                        // base restores nothing.
                        let restored: bool = revises_hash.as_deref() != Some(hash.as_str())
                            && tx.query_row(
                                "SELECT EXISTS(SELECT 1 FROM rituals WHERE name=?1 AND hash=?2 AND version<?3)",
                                params![name, hash, version],
                                |r| r.get(0),
                            )?;
                        let reactivated: usize = if restored {
                            tx.query_row(
                                "SELECT COUNT(*) FROM grants WHERE ritual=?1 AND ritual_hash=?2",
                                params![name, hash],
                                |r| r.get(0),
                            )?
                        } else {
                            0
                        };
                        if reactivated > 0 {
                            result["reactivated_grants"] = json!(reactivated);
                        }
                        let active: usize = tx.query_row(
                            "SELECT COUNT(*) FROM grants WHERE ritual=?1 AND ritual_hash=?2",
                            params![name, hash],
                            |r| r.get(0),
                        )?;
                        if active > 0 {
                            result["active_grants"] = json!(active);
                        }
                    }
                }
                return Ok(result);
            }
            if prior != "pending" {
                return Err(RpcErr::conflict(format!(
                    "ritual proposal `{id}` is already {prior}"
                )));
            }

            if accept {
                let def = ritual::decode_stored(&canonical)
                    .map_err(|e| RpcErr::storage(format!("invalid stored proposal: {e}")))?;
                let snapshot: Value = serde_json::from_str(&review)
                    .map_err(|e| RpcErr::storage(format!("invalid stored proposal review: {e}")))?;
                if def.ritual != name
                    || (ritual::content_hash(&def) != hash
                        && ritual::legacy_content_hash(&def) != hash)
                    || sha256_hex(canonical.as_bytes()) != hash
                {
                    return Err(RpcErr::storage(
                        "stored proposal does not match its name and hash",
                    ));
                }
                let children = check_pins(&def, &|name, version| {
                    Store::ritual_in(tx, name, Some(version))
                })?;
                let cand_report = ritual::validate_ritual(
                    &def,
                    &|name, version| Store::ritual_in(tx, name, version).ok().flatten(),
                    Some(&self.cfg),
                    self.cfg.max_depth(),
                )
                .map_err(|errors| RpcErr::conflict(ritual::contract_message(&errors)))?;
                if snapshot["children"] != children
                    || snapshot["effects"] != json!(cand_report.effects)
                    || snapshot["return_types"] != json!(cand_report.return_types)
                {
                    return Err(RpcErr::conflict(
                        "the compiled ritual contract has changed since submission",
                    ));
                }

                if let (Some(base_v), Some(base_h)) = (revises_version, revises_hash.as_deref()) {
                    // Revision proposal: verify base is still latest and unchanged.
                    let Some((cur_v, cur_h, base_def)) = Store::ritual_in(tx, &name, None)? else {
                        return Err(RpcErr::conflict(format!(
                            "cannot accept revision proposal for `{name}`: ritual no longer exists"
                        )));
                    };
                    if cur_v != base_v || cur_h != base_h {
                        return Err(RpcErr::conflict(format!(
                            "cannot accept revision proposal for `{name}`: expected latest v{base_v} ({base_h}), found v{cur_v} ({cur_h})"
                        )));
                    }
                    let base_report = ritual::validate_ritual(
                        &base_def,
                        &|n, v| Store::ritual_in(tx, n, v).ok().flatten(),
                        Some(&self.cfg),
                        self.cfg.max_depth(),
                    )
                    .map_err(|errors| RpcErr::conflict(ritual::contract_message(&errors)))?;
                    let diff = ritual::diff_revisions_with_catalog(
                        &base_def,
                        &base_report,
                        &def,
                        &cand_report,
                        &|n, v| Store::ritual_in(tx, n, v).ok().flatten(),
                        &summonr_reagents::reagent::BuiltinCatalog(Some(&self.cfg)),
                    );
                    if snapshot["proof_scope"] == "proposer" {
                        return Err(RpcErr::conflict(format!(
                            "revision proposal `{id}` is proven only against the runs its proposer could see; someone who sees every run must open it first (`proposal show {id}`)"
                        )));
                    }
                    let has_unpinned_grants: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM grants WHERE ritual=?1 AND ritual_hash IS NULL)",
                        [&name],
                        |r| r.get(0),
                    )?;
                    let unpinned_risk = has_unpinned_grants
                        && (!diff.effects.added_effects.is_empty()
                            || !diff.effects.relaxed_holds.is_empty());
                    // The candidate's hash is an older version's: grants bound
                    // to it take effect again without a `grant confirm`.
                    let reactivated: usize = if hash == base_h {
                        0
                    } else {
                        tx.query_row(
                            "SELECT COUNT(*) FROM grants WHERE ritual=?1 AND ritual_hash=?2",
                            params![name, hash],
                            |r| r.get(0),
                        )?
                    };
                    if (diff.requires_confirm || unpinned_risk || reactivated > 0) && !confirm {
                        let mut flags = diff.risk_flags.clone();
                        if reactivated > 0 {
                            flags.push("reactivates_grants".into());
                        }
                        if unpinned_risk && !flags.iter().any(|f| f == "unpinned_grants_present") {
                            flags.push("unpinned_grants_present".into());
                        }
                        return Err(RpcErr::conflict(format!(
                            "cannot accept risk-widening revision proposal `{id}` for `{name}` without confirmation ({}); pass `--confirm` (`confirmed`) to proceed",
                            flags.join(", ")
                        ))
                        .with(json!({
                            "requires_confirm": true,
                            "risk_flags": flags,
                        })));
                    }

                    let next_v = Store::next_ritual_version(tx, &name)?;
                    let version: u32 = tx.query_row(
                        "INSERT INTO rituals (name, version, hash, def, created) VALUES (?1, ?2, ?3, ?4, ?5)
                         RETURNING version",
                        params![name, next_v, hash, canonical, now_ms()],
                        |row| row.get(0),
                    )?;
                    let suspended = Self::pending_bindings(tx, &name, &hash)?.len();
                    let proof_digest = snapshot["proof_digest"].as_str().map(str::to_string);
                    let kind_str = diff.kind.as_str().to_string();

                    result["version"] = json!(version);
                    result["kind"] = json!(kind_str);
                    if suspended > 0 {
                        result["suspended_grants"] = json!(suspended);
                    }
                    if reactivated > 0 {
                        result["reactivated_grants"] = json!(reactivated);
                    }
                    // Every grant bound to this content, restored or never
                    // suspended (content equal to its base).
                    let active: usize = tx.query_row(
                        "SELECT COUNT(*) FROM grants WHERE ritual=?1 AND ritual_hash=?2",
                        params![name, hash],
                        |r| r.get(0),
                    )?;
                    if active > 0 {
                        result["active_grants"] = json!(active);
                    }
                    if let Some(d) = &proof_digest {
                        result["proof_digest"] = json!(d);
                    }

                    tx.execute(
                        "UPDATE ritual_proposals SET status=?2, accepted_version=?3 WHERE id=?1",
                        params![id, status, version],
                    )?;
                    self.audit_mutation(
                        tx,
                        "ritual.inscribe",
                        &name,
                        json!({
                            "version": version,
                            "hash": hash,
                            "proposal_id": id,
                            "base_version": base_v,
                            "base_hash": base_h,
                            "kind": kind_str,
                            "proof_digest": proof_digest,
                        }),
                    )?;
                    self.audit_mutation(
                        tx,
                        "proposal.accept",
                        &id,
                        json!({
                            "id": id,
                            "name": name,
                            "base_version": base_v,
                            "base_hash": base_h,
                            "new_version": version,
                            "new_hash": hash,
                            "kind": kind_str,
                            "proof_digest": proof_digest,
                            "confirmed": confirm,
                        }),
                    )?;
                    return Ok(result);
                }

                // New-ritual proposal: keep exact unoccupied-name rule.
                let direct_occupied: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM rituals WHERE name=?1)
                         OR EXISTS (SELECT 1 FROM ritual_removals WHERE name=?1)
                         OR EXISTS (SELECT 1 FROM grants WHERE ritual=?1)",
                    [&name],
                    |row| row.get(0),
                )?;
                let scope_occupied = if direct_occupied {
                    true
                } else {
                    let mut st = tx.prepare(
                        "SELECT json_each.value
                         FROM principals, json_each(json_extract(principals.scope_json, '$.rituals'))
                         WHERE principals.charter_name IS NULL",
                    )?;
                    let mut rows = st.query([])?;
                    let mut hit = false;
                    while let Some(row) = rows.next()? {
                        let pat: String = row.get(0)?;
                        if pat != "*" && crate::scope::pattern_covers(&pat, &name) {
                            hit = true;
                            break;
                        }
                    }
                    hit
                };
                if direct_occupied || scope_occupied {
                    return Err(RpcErr::conflict(format!(
                        "cannot accept proposal for `{name}`: the name already has a saved ritual, an effaced one, or name-scoped authority"
                    )));
                }
                let version: u32 = tx.query_row(
                    "INSERT INTO rituals (name, version, hash, def, created) VALUES (?1, 1, ?2, ?3, ?4)
                     RETURNING version",
                    params![name, hash, canonical, now_ms()],
                    |row| row.get(0),
                )?;
                result["version"] = json!(version);
                tx.execute(
                    "UPDATE ritual_proposals SET status=?2, accepted_version=?3 WHERE id=?1",
                    params![id, status, version],
                )?;
                self.audit_mutation(tx, "proposal.accept", &id, result.clone())?;
                return Ok(result);
            }

            tx.execute(
                "UPDATE ritual_proposals SET status=?2 WHERE id=?1",
                params![id, status],
            )?;
            self.audit_mutation(tx, "proposal.reject", &id, result.clone())?;
            Ok(result)
        })?;
        if accept {
            self.refresh_saved_ritual_warning_in(&self.db.lock().unwrap());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_home::Home;
    use super::*;

    const DRAFT: &str = r#"# Keep this comment in the proposal source.
ritual: proposed-write
inputs:
  text: {type: string, default: sample, user_only: true}
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/proposal-test}}
mana: {requests: 0, tool_calls: 1}
steps:
  - id: write
    operation: file.write_text
    hold: true
    arguments: {root: /srv/proposal-test, path: out.txt, text: '${inputs.text}'}
"#;

    const TRIM: &str = "steps:\n  - {id: trim, operation: data.trim, arguments: {text: sample}}\n";

    fn submit(home: &Home, definition: &str) -> Value {
        home.call("propose_ritual", json!({"definition": definition}))
            .unwrap()
    }

    #[test]
    fn review_and_accept_use_the_compiled_snapshot_without_authority() {
        let home = Home::new("");
        let compiled = home.call("compile", json!({"definition": DRAFT})).unwrap();
        let proposed = submit(&home, DRAFT);
        assert_eq!(proposed["hash"], compiled["hash"]);
        assert_eq!(proposed["status"], "pending");
        assert_eq!(proposed.as_object().unwrap().len(), 4);
        assert_eq!(submit(&home, DRAFT), proposed);
        assert!(home
            .core
            .load_ritual("proposed-write", None)
            .unwrap()
            .is_none());

        let home = home.restart();
        let id = json!({"id": proposed["id"]});
        let shown = home.call("proposal_show", id.clone()).unwrap();
        assert_eq!(shown["definition"], DRAFT);
        assert_eq!(shown["submitter"], "local:owner");
        assert!(shown["created"].as_i64().unwrap() > 0);
        assert_eq!(
            shown["review"]["requires"],
            compiled["definition"]["requires"]
        );
        assert_eq!(shown["review"]["effects"], compiled["effects"]);
        assert_eq!(shown["review"]["mana"]["requests"], 0);
        assert_eq!(shown["review"]["inputs"]["text"]["user_only"], true);
        let listed = home.call("proposal_list", json!({})).unwrap();
        assert_eq!(listed[0]["submitter"], shown["submitter"]);
        assert_eq!(listed[0]["created"], shown["created"]);
        assert!(listed[0].get("definition").is_none());

        let accepted = home.call("proposal_accept", id.clone()).unwrap();
        assert_eq!(accepted["version"], 1);
        assert_eq!(accepted["hash"], proposed["hash"]);
        assert_eq!(accepted["status"], "accepted");
        assert_eq!(home.call("proposal_accept", id.clone()).unwrap(), accepted);
        assert_eq!(
            home.call("proposal_reject", id.clone()).unwrap_err().code,
            "state_conflict"
        );
        assert_eq!(submit(&home, DRAFT)["status"], "accepted");
        assert_eq!(home.call("proposal_list", json!({})).unwrap(), json!([]));
        assert_eq!(home.call("proposal_show", id).unwrap()["definition"], DRAFT);
        let stored = home
            .call("ritual_read", json!({"name":"proposed-write", "version":1}))
            .unwrap();
        assert_eq!(stored["definition"], compiled["definition"]);
        assert_eq!(stored["hash"], compiled["hash"]);
        assert_eq!(stored["grants"], json!([]));
        assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
    }

    #[test]
    fn deciding_a_full_queue_makes_room_and_preserves_the_decision() {
        let home = Home::new("");
        let first_source = format!("ritual: queued-0\n{TRIM}");
        let first = submit(&home, &first_source);
        for n in 1..MAX_PENDING {
            submit(&home, &format!("ritual: queued-{n}\n{TRIM}"));
        }
        let next = format!("ritual: queued-next\n{TRIM}");
        assert_eq!(
            home.call("propose_ritual", json!({"definition": next}))
                .unwrap_err()
                .code,
            "state_conflict"
        );
        assert_eq!(submit(&home, &first_source), first);
        let id = json!({"id": first["id"]});
        let rejected = home.call("proposal_reject", id.clone()).unwrap();
        assert_eq!(rejected["status"], "rejected");
        assert_eq!(submit(&home, &next)["status"], "pending");
        assert_eq!(
            home.call("proposal_list", json!({}))
                .unwrap()
                .as_array()
                .unwrap()
                .len() as i64,
            MAX_PENDING
        );
        assert_eq!(home.call("proposal_reject", id.clone()).unwrap(), rejected);
        assert_eq!(
            home.call("proposal_show", id.clone()).unwrap()["status"],
            "rejected"
        );
        assert_eq!(
            home.call("proposal_accept", id).unwrap_err().code,
            "state_conflict"
        );
        assert!(home.core.load_ritual("queued-0", None).unwrap().is_none());
    }

    #[test]
    fn acceptance_refuses_existing_versions_and_dormant_name_authority() {
        let home = Home::new("");
        home.call("familiar_new", json!({"name":"old"})).unwrap();
        home.call("operator_new", json!({"name":"op-old","template":"member"})).unwrap();
        {
            let db = home.core.db.lock().unwrap();
            db.execute("INSERT INTO rituals (name,version,hash,def,created) VALUES ('old-name',3,'old','{}',0)", []).unwrap();
            db.execute("INSERT INTO grants (ritual, grant_json, created) VALUES ('old-grant','{}',0)", [])
                .unwrap();
            let mut fam_row = principal::principal_row_in(&db, "familiar:old").unwrap().unwrap();
            fam_row.scope.rituals = vec!["old-allowance".into()];
            db.execute(
                "UPDATE principals SET scope_json=?2 WHERE id=?1",
                params!["familiar:old", serde_json::to_string(&fam_row.scope).unwrap()],
            )
            .unwrap();
            let mut op_row = principal::principal_row_in(&db, "operator:op-old").unwrap().unwrap();
            op_row.scope.rituals = vec!["old-permission".into()];
            db.execute(
                "UPDATE principals SET scope_json=?2 WHERE id=?1",
                params!["operator:op-old", serde_json::to_string(&op_row.scope).unwrap()],
            )
            .unwrap();
        }
        for name in ["old-name", "old-grant", "old-allowance", "old-permission"] {
            let proposal = submit(&home, &format!("ritual: {name}\n{TRIM}"));
            let id = json!({"id": proposal["id"]});
            assert_eq!(
                home.call("proposal_accept", id.clone()).unwrap_err().code,
                "state_conflict"
            );
            assert_eq!(home.call("proposal_show", id).unwrap()["status"], "pending");
            assert!(home.core.load_ritual(name, Some(1)).unwrap().is_none());
        }
    }

    #[test]
    fn two_pending_proposals_cannot_both_inscribe_the_same_name() {
        let home = Home::new("");
        let a = submit(&home, &format!("ritual: same\n{TRIM}"));
        let b = submit(&home, &format!("ritual: same\ndescription: second\n{TRIM}"));
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| home.call("proposal_accept", json!({"id": a["id"]})));
            let b = scope.spawn(|| home.call("proposal_accept", json!({"id": b["id"]})));
            (a.join().unwrap(), b.join().unwrap())
        });
        let (accepted, denied) = if a.is_ok() { (a, b) } else { (b, a) };
        assert_eq!(denied.unwrap_err().code, "state_conflict");
        let (version, hash, _) = home.core.load_ritual("same", None).unwrap().unwrap();
        assert_eq!(version, 1);
        assert_eq!(accepted.unwrap()["hash"], hash);
    }

    #[test]
    fn input_is_a_bounded_inline_definition() {
        let home = Home::new("");
        for input in [
            json!({"definition": {"ritual": "object", "steps": []}}),
            json!({"definition": "x".repeat(MAX_PROPOSAL_DEFINITION_BYTES + 1)}),
            json!({"definition": "ritual: bound\nbindings: {notes: {document: /must-not-read}}\nsteps: []\n"}),
            json!({"definition": "ritual: fine\nsteps: []\n", "path": "host.yaml"}),
        ] {
            assert_eq!(home.call("propose_ritual", input).unwrap_err().exit, 2);
        }
        assert_eq!(home.call("proposal_list", json!({})).unwrap(), json!([]));
    }

    #[test]
    fn end_to_end_model_to_code_crystallization_with_baseline_and_familiar() {
        let home = Home::new("");
        let v1_yaml = r#"
ritual: route-item
model: mock/keyword
inputs:
  text: string
mana: {requests: 2, tokens: 500}
steps:
  - id: ask
    model:
      prompt: "${inputs.text}"
      schema:
        type: object
        properties:
          category: {type: string}
        required: [category]
        additionalProperties: false
return:
  category: "${steps.ask.output.category}"
"#;
        let (v1, v1_hash) = home.inscribe_yaml_version("route-v1.yaml", v1_yaml, false);
        assert_eq!(v1, 1);

        // Run v1 on multiple inputs so historical `Returned` runs exist in SQLite.
        let r1 = home.run_to_end("route-item", json!({"text": "invoice #101"}));
        let r2 = home.run_to_end("route-item", json!({"text": "receipt for lunch"}));
        let r3 = home.run_to_end("route-item", json!({"text": "weekly newsletter"}));
        assert_eq!(r1["outcome"], "returned");
        assert_eq!(r2["outcome"], "returned");
        assert_eq!(r3["outcome"], "returned");
        let cat1 = r1["result"]["category"].as_str().unwrap().to_string();
        let cat2 = r2["result"]["category"].as_str().unwrap().to_string();
        let cat3 = r3["result"]["category"].as_str().unwrap().to_string();

        // Record an assay baseline for v1.
        let assay_path = home.root.join("route-assay.yaml");
        std::fs::write(
            &assay_path,
            format!(
                r#"assay_set: route-baseline
cases:
  - id: c1
    inputs: {{text: "invoice #101"}}
    expect: {{category: "{cat1}"}}
  - id: c2
    inputs: {{text: "receipt for lunch"}}
    expect: {{category: "{cat2}"}}
  - id: c3
    inputs: {{text: "weekly newsletter"}}
    expect: {{category: "{cat3}"}}
"#
            ),
        )
        .unwrap();
        let assay_res = home
            .call(
                "assay",
                json!({
                    "ritual": "route-item",
                    "against": assay_path.to_string_lossy(),
                    "cwd": home.root.to_string_lossy(),
                    "baseline": true,
                }),
            )
            .unwrap();
        assert_eq!(assay_res["baseline"], "recorded");

        // Create a familiar allowed to run `route-item`.
        let fam_key = home.familiar_with_key("alchemist", &["route-item"]);

        // Pure deterministic v2 replacing `mock/keyword` with `data.*` rules.
        let v2_yaml = format!(
            r#"
ritual: route-item
inputs:
  text: string
mana: {{requests: 0, tool_calls: 4}}
steps:
  - id: has_inv
    operation: data.contains
    arguments: {{value: "${{inputs.text}}", needle: "invoice"}}
  - id: has_rec
    operation: data.contains
    arguments: {{value: "${{inputs.text}}", needle: "receipt"}}
  - if: "steps.has_inv.output == true"
    then:
      - id: c1
        operation: data.trim
        arguments: {{text: "{cat1}"}}
    else:
      - if: "steps.has_rec.output == true"
        then:
          - id: c2
            operation: data.trim
            arguments: {{text: "{cat2}"}}
        else:
          - id: c3
            operation: data.trim
            arguments: {{text: "{cat3}"}}
  - id: picked
    operation: data.coalesce
    arguments:
      values:
        - "${{steps.c1.output}}"
        - "${{steps.c2.output}}"
        - "${{steps.c3.output}}"
return:
  category: "${{steps.picked.output}}"
"#
        );

        // Familiar drills the pure draft first via `drill_draft`.
        let drilled = home
            .signed_call(
                &fam_key,
                "drill_draft",
                json!({
                    "definition": v2_yaml,
                    "cases": {
                        "drill": "check-v2",
                        "ritual": "route-item",
                        "cases": [
                            {"id": "d1", "inputs": {"text": "invoice #101"}, "expect": {"result": {"category": cat1}}},
                            {"id": "d2", "inputs": {"text": "receipt for lunch"}, "expect": {"result": {"category": cat2}}},
                        ]
                    }
                }),
            )
            .unwrap();
        assert_eq!(drilled["passed"], 2);
        assert_eq!(drilled["failed"], 0);

        // Familiar submits the revision proposal pinned to v1_hash.
        let proposed = home
            .signed_call(
                &fam_key,
                "propose_ritual",
                json!({
                    "definition": v2_yaml,
                    "revises_hash": v1_hash,
                }),
            )
            .unwrap();
        assert_eq!(proposed["status"], "pending");
        assert_eq!(proposed["kind"], "crystallization");
        assert_eq!(proposed["revises"]["version"], 1);
        assert_eq!(proposed["revises"]["hash"], v1_hash);
        assert_eq!(proposed["proof_summary"]["offline_executed"], true);
        // The baseline and the past runs are the owner's: the familiar's
        // candidate is not run on them when it submits.
        assert_eq!(proposed["proof_summary"]["baseline_cases_checked"], 0);
        assert_eq!(proposed["proof_summary"]["historical_runs_checked"], 0);
        assert_eq!(proposed["proof_summary"]["schema_valid"], true);

        // Owner inspects `proposal_show`: proven against every past run.
        let pid = proposed["id"].as_str().unwrap();
        let shown = home.call("proposal_show", json!({"id": pid})).unwrap();
        let owner_proof = &shown["review"]["proof_summary"];
        assert_eq!(owner_proof["baseline_cases_checked"], 3);
        assert_eq!(owner_proof["baseline_passed"], 3);
        assert!(owner_proof["historical_runs_checked"].as_u64().unwrap() >= 3);
        assert_eq!(owner_proof["exact_output_matches"], owner_proof["historical_runs_checked"]);
        assert_eq!(shown["kind"], "crystallization");
        assert_eq!(shown["review"]["revision_diff"]["kind"], "crystallization");
        assert_eq!(
            shown["review"]["transmutation_proof"]["mismatches"],
            json!([])
        );

        // Owner accepts as v2.
        let accepted = home.call("proposal_accept", json!({"id": pid})).unwrap();
        assert_eq!(accepted["status"], "accepted");
        assert_eq!(accepted["version"], 2);
        assert_eq!(accepted["kind"], "crystallization");

        // Idempotent replay of proposal_accept returns v2.
        let replayed = home.call("proposal_accept", json!({"id": pid})).unwrap();
        assert_eq!(replayed["version"], 2);
        assert_eq!(replayed["status"], "accepted");

        // Verify v2 runs with 0 model requests and exact expected output.
        let run_v2 = home.run_to_end("route-item", json!({"text": "invoice #101"}));
        assert_eq!(run_v2["version"], 2);
        assert_eq!(run_v2["outcome"], "returned");
        assert_eq!(run_v2["requests"], 0);
        assert_eq!(run_v2["result"]["category"], cat1);

        // Verify audit log integrity and lineage.
        assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
    }

    #[test]
    fn regression_failure_proof_records_diverging_cases() {
        let home = Home::new("");
        let v1_yaml = r#"
ritual: echo-trim
inputs: {text: string}
mana: {requests: 0, tool_calls: 4}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.text}"}
return:
  out: "${steps.t.output}"
"#;
        let (_v1, v1_hash) = home.inscribe_yaml_version("echo-v1.yaml", v1_yaml, false);
        assert_eq!(
            home.run_to_end("echo-trim", json!({"text": "  hello  "}))["result"]["out"],
            "hello"
        );
        assert_eq!(
            home.run_to_end("echo-trim", json!({"text": "  world  "}))["result"]["out"],
            "world"
        );

        // Buggy v2 returns a constant wrong value for all inputs.
        let buggy_v2 = r#"
ritual: echo-trim
inputs: {text: string}
mana: {requests: 0, tool_calls: 4}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "hello"}
return:
  out: "${steps.t.output}"
"#;
        let proposed = home
            .call(
                "propose_ritual",
                json!({"definition": buggy_v2, "revises_hash": v1_hash}),
            )
            .unwrap();
        assert_eq!(proposed["proof_summary"]["historical_runs_checked"], 2);
        assert_eq!(proposed["proof_summary"]["exact_output_matches"], 1);
        let shown = home
            .call("proposal_show", json!({"id": proposed["id"]}))
            .unwrap();
        let mismatches = shown["review"]["transmutation_proof"]["mismatches"]
            .as_array()
            .unwrap();
        assert_eq!(mismatches.len(), 1);
        assert_eq!(mismatches[0]["source"], "historical_run");
        assert_eq!(mismatches[0]["expected"]["out"], "world");
        assert_eq!(mismatches[0]["got"]["out"], "hello");
    }

    #[test]
    fn mana_tightening_proves_headroom_against_historical_telemetry() {
        let home = Home::new("");
        let v1_yaml = r#"
ritual: ask-once
model: mock/keyword
inputs: {text: string}
mana: {requests: 5, tokens: 1000}
steps:
  - id: ask
    model:
      prompt: "${inputs.text}"
      schema:
        type: object
        properties: {category: {type: string}}
        required: [category]
return:
  category: "${steps.ask.output.category}"
"#;
        let (_v1, v1_hash) = home.inscribe_yaml_version("ask-v1.yaml", v1_yaml, false);
        let ran = home.run_to_end("ask-once", json!({"text": "invoice #1"}));
        assert_eq!(ran["outcome"], "returned");
        assert_eq!(ran["requests"], 1);

        // Tighten requests from 5 -> 2 (safe headroom).
        let safe_tight = v1_yaml.replace("requests: 5, tokens: 1000", "requests: 2, tokens: 1000");
        let safe_prop = home
            .call(
                "propose_ritual",
                json!({"definition": safe_tight, "revises_hash": v1_hash}),
            )
            .unwrap();
        assert_eq!(safe_prop["kind"], "mana_tightening");
        assert_eq!(safe_prop["proof_summary"]["runs_sampled"], 1);
        assert_eq!(
            safe_prop["proof_summary"]["would_exhaust_historical_runs"],
            false
        );

        // Tighten tokens from 1000 -> 1 (would exhaust the historical run that used tokens > 1).
        let over_tight = v1_yaml.replace("requests: 5, tokens: 1000", "requests: 2, tokens: 1");
        let over_prop = home
            .call(
                "propose_ritual",
                json!({"definition": over_tight, "revises_hash": v1_hash}),
            )
            .unwrap();
        assert_eq!(over_prop["kind"], "mana_tightening");
        assert_eq!(
            over_prop["proof_summary"]["would_exhaust_historical_runs"],
            true
        );
        let shown = home
            .call("proposal_show", json!({"id": over_prop["id"]}))
            .unwrap();
        let axes = shown["review"]["transmutation_proof"]["observed_telemetry"]["exhausted_axes"]
            .as_array()
            .unwrap();
        assert!(axes.contains(&json!("tokens")));
    }

    #[test]
    fn familiar_probing_unallowed_or_unknown_ritual_gets_not_for_familiar() {
        let home = Home::new("");
        let secret_yaml = format!("ritual: secret-ritual\n{TRIM}");
        let (_v1, secret_hash) = home.inscribe_yaml_version("secret.yaml", &secret_yaml, false);
        let fam_key = home.familiar_with_key("probe", &[]);

        let err_secret = home
            .signed_call(
                &fam_key,
                "propose_ritual",
                json!({"definition": secret_yaml, "revises_hash": secret_hash}),
            )
            .unwrap_err();
        let err_missing = home
            .signed_call(
                &fam_key,
                "propose_ritual",
                json!({"definition": format!("ritual: nonexistent-ritual\n{TRIM}"), "revises_hash": "deadbeef"}),
            )
            .unwrap_err();
        assert_eq!(err_secret.exit, 3);
        assert_eq!(err_missing.exit, 3);
        assert_eq!(err_secret.code, "not_found");
        assert_eq!(err_missing.code, "not_found");
        assert!(
            err_secret.message.contains("familiar `probe`")
                && err_secret.message.contains("secret-ritual"),
            "{err_secret:?}"
        );
        assert!(
            err_missing.message.contains("familiar `probe`")
                && err_missing.message.contains("nonexistent-ritual"),
            "{err_missing:?}"
        );
        // Same phrasing so unauthorized vs nonexistent cannot be distinguished.
        assert_eq!(
            err_secret.message.replace("secret-ritual", "X"),
            err_missing.message.replace("nonexistent-ritual", "X")
        );
    }

    /// The proof runs the candidate on past inputs and reports how many
    /// outputs matched. A familiar must not get that answer about runs it
    /// could not read itself.
    fn stored_in(db: &rusqlite::Connection, id: &str) -> Value {
        let raw: String = db
            .query_row("SELECT review FROM ritual_proposals WHERE id=?1", [id], |r| r.get(0))
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    #[test]
    fn a_familiars_proof_samples_only_runs_it_may_see() {
        let home = Home::new("");
        let body = |extra: &str| {
            format!(
                "ritual: probe-me\ninputs: {{text: {{type: string}}}}\nsteps:\n  - {{id: trim, operation: data.trim, arguments: {{text: '${{inputs.text}}'}}}}\n{extra}return: {{out: '${{steps.trim.output}}'}}\n"
            )
        };
        let (_, v1_hash) = home.inscribe_yaml_version("probe-me.yaml", &body(""), false);
        let fam_key = home.familiar_with_key("probe", &["probe-me"]);
        // The owner's own run: private to the owner.
        let run = home.run(json!({"target": "probe-me", "args": {"text": " owner secret "}}));
        assert_eq!(run["outcome"], "returned", "{run}");

        let candidate = body("  - {id: again, operation: data.trim, arguments: {text: '${steps.trim.output}'}}\n");
        let propose = |key: Option<&crate::keys::Keypair>, definition: &str| {
            let params = json!({"definition": definition, "revises_hash": v1_hash});
            match key {
                Some(key) => home.signed_call(key, "propose_ritual", params).unwrap(),
                None => home.call("propose_ritual", params).unwrap(),
            }
        };
        let blind = propose(Some(&fam_key), &candidate);
        assert_eq!(blind["proof_summary"]["runs_sampled"], 0, "{blind}");
        assert_eq!(blind["proof_summary"]["historical_runs_checked"], 0, "{blind}");
        assert_eq!(blind["proof_summary"]["exact_output_matches"], 0, "{blind}");
        // Nothing ran on the owner's input when the familiar submitted: the
        // stored proof is the familiar's own until the owner opens it.
        let stored = |id: &Value| -> Value {
            let raw: String = home
                .core
                .db
                .lock()
                .unwrap()
                .query_row("SELECT review FROM ritual_proposals WHERE id=?1", [id.as_str().unwrap()], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(stored(&blind["id"])["proof_scope"], "proposer");
        assert_eq!(stored(&blind["id"])["transmutation_proof"]["observed_telemetry"]["runs_sampled"], 0);
        // The owner opening the review makes the proof against every run.
        let shown = home.call("proposal_show", json!({"id": blind["id"]})).unwrap();
        assert_eq!(shown["review"]["proof_scope"], "all", "{shown}");
        assert_eq!(shown["review"]["proof_summary"]["runs_sampled"], 1, "{shown}");
        assert_eq!(shown["review"]["proof_summary"]["exact_output_matches"], 1, "{shown}");
        // Submitting the same source again is answered as it was the first time.
        let replayed = propose(Some(&fam_key), &candidate);
        assert_eq!(replayed["id"], blind["id"]);
        assert_eq!(replayed["proof_summary"], blind["proof_summary"], "{replayed}");
        // A proposal stored before the proposer's answer was recorded is
        // replayed without a proof: what it holds may be the owner's.
        {
            let db = home.core.db.lock().unwrap();
            let mut review = stored_in(&db, blind["id"].as_str().unwrap());
            review.as_object_mut().unwrap().remove("proposer_proof_summary");
            db.execute(
                "UPDATE ritual_proposals SET review=?2 WHERE id=?1",
                params![blind["id"].as_str().unwrap(), review.to_string()],
            )
            .unwrap();
        }
        let legacy = propose(Some(&fam_key), &candidate);
        assert_eq!(legacy["id"], blind["id"]);
        assert!(legacy.get("proof_summary").is_none(), "{legacy}");

        // Its own run is its to sample.
        let started = home
            .signed_call(&fam_key, "invoke", json!({"target": "probe-me", "args": {"text": " mine "}}))
            .unwrap();
        home.wait_run(started["summon"].as_str().unwrap());
        let own = propose(Some(&fam_key), &format!("{candidate}# again\n"));
        assert_eq!(own["proof_summary"]["runs_sampled"], 1, "{own}");

        // The owner still samples every run.
        let all = propose(None, &format!("{candidate}# owner\n"));
        assert_eq!(all["proof_summary"]["runs_sampled"], 2, "{all}");
        assert!(all["proof_summary"]["proof_digest"].is_string(), "{all}");
    }

    /// Runs the proposer cannot see must not push its own run out of the
    /// sample: how many it is told were sampled would say how busy the
    /// others have been.
    #[test]
    fn private_runs_do_not_displace_a_familiars_own_run_from_its_sample() {
        let home = Home::new("");
        let body = |extra: &str| {
            format!(
                "ritual: crowd-me\ninputs: {{text: {{type: string}}}}\nsteps:\n  - {{id: trim, operation: data.trim, arguments: {{text: '${{inputs.text}}'}}}}\n{extra}return: {{out: '${{steps.trim.output}}'}}\n"
            )
        };
        let (_, v1_hash) = home.inscribe_yaml_version("crowd-me.yaml", &body(""), false);
        let fam_key = home.familiar_with_key("crowd", &["crowd-me"]);
        let started = home
            .signed_call(&fam_key, "invoke", json!({"target": "crowd-me", "args": {"text": " mine "}}))
            .unwrap();
        home.wait_run(started["summon"].as_str().unwrap());
        let run = home.run(json!({"target": "crowd-me", "args": {"text": " owner "}}));
        assert_eq!(run["outcome"], "returned", "{run}");
        // Many later copies of the owner's run.
        {
            let db = home.core.db.lock().unwrap();
            db.execute_batch("BEGIN; CREATE TEMP TABLE one AS SELECT * FROM summons WHERE 0;").unwrap();
            for n in 0..5000 {
                db.execute("INSERT INTO one SELECT * FROM summons WHERE id=?1", [run["id"].as_str().unwrap()]).unwrap();
                db.execute("UPDATE one SET id=?1, ended=ended+?2", params![format!("copy-{n}"), n + 1]).unwrap();
                db.execute_batch("INSERT INTO summons SELECT * FROM one; DELETE FROM one;").unwrap();
            }
            db.execute_batch("DROP TABLE one; COMMIT;").unwrap();
        }
        let candidate = body("  - {id: again, operation: data.trim, arguments: {text: '${steps.trim.output}'}}\n");
        let told = home
            .signed_call(&fam_key, "propose_ritual", json!({"definition": candidate, "revises_hash": v1_hash}))
            .unwrap();
        assert_eq!(told["proof_summary"]["runs_sampled"], 1, "{told}");
    }

    /// The query narrows the sample; whether a run may be seen is still
    /// decided where every other read decides it. A familiar that happens
    /// to be named `agent` is not the anonymous agent.
    #[test]
    fn a_familiar_named_agent_does_not_sample_the_agents_runs() {
        let home = Home::new("");
        let body = |extra: &str| {
            format!(
                "ritual: name-clash\ninputs: {{text: {{type: string}}}}\nsteps:\n  - {{id: trim, operation: data.trim, arguments: {{text: '${{inputs.text}}'}}}}\n{extra}return: {{out: '${{steps.trim.output}}'}}\n"
            )
        };
        let (_, v1_hash) = home.inscribe_yaml_version("name-clash.yaml", &body(""), false);
        let fam_key = home.familiar_with_key("agent", &["name-clash"]);
        let started = {
            let _agent = principal::PrincipalGuard::enter(principal::PrincipalId::Agent);
            home.core
                .dispatch("invoke", json!({"target": "name-clash", "args": {"text": " agent secret "}, "caller": "agent"}))
                .unwrap()
        };
        let done = home.wait_run(started["summon"].as_str().unwrap());
        assert_eq!(done["outcome"], "returned", "{done}");
        assert!(!home.core.summon_visible_to(
            &principal::PrincipalId::Familiar("agent".into()),
            started["summon"].as_str().unwrap(),
            false
        ));
        let candidate = body("  - {id: again, operation: data.trim, arguments: {text: '${steps.trim.output}'}}\n");
        let told = home
            .signed_call(&fam_key, "propose_ritual", json!({"definition": candidate, "revises_hash": v1_hash}))
            .unwrap();
        assert_eq!(told["proof_summary"]["runs_sampled"], 0, "{told}");
        // Nor do the agent's runs push the familiar's own out of its sample.
        let own = home
            .signed_call(&fam_key, "invoke", json!({"target": "name-clash", "args": {"text": " mine "}}))
            .unwrap();
        home.wait_run(own["summon"].as_str().unwrap());
        {
            let db = home.core.db.lock().unwrap();
            db.execute_batch("BEGIN; CREATE TEMP TABLE one AS SELECT * FROM summons WHERE 0;").unwrap();
            for n in 0..40 {
                db.execute("INSERT INTO one SELECT * FROM summons WHERE id=?1", [started["summon"].as_str().unwrap()]).unwrap();
                db.execute("UPDATE one SET id=?1, ended=ended+?2", params![format!("agent-copy-{n}"), n + 100_000]).unwrap();
                db.execute_batch("INSERT INTO summons SELECT * FROM one; DELETE FROM one;").unwrap();
            }
            db.execute_batch("DROP TABLE one; COMMIT;").unwrap();
        }
        let told = home
            .signed_call(&fam_key, "propose_ritual", json!({"definition": format!("{candidate}# again\n"), "revises_hash": v1_hash}))
            .unwrap();
        assert_eq!(told["proof_summary"]["runs_sampled"], 1, "{told}");
    }

    /// A mismatch nested deeper than a stored review can be read back is
    /// shown as text, so the review it is put in still parses.
    #[test]
    fn a_deeply_nested_mismatch_keeps_the_review_readable() {
        let mut deep = json!(1);
        for _ in 0..200 {
            deep = json!([deep]);
        }
        assert!(serde_json::to_string(&deep).unwrap().len() <= MAX_MISMATCH_VALUE_BYTES);
        let review = json!({"transmutation_proof": {"runs": [{"mismatch": {"base": bounded_preview(&deep)}}]}});
        let stored = review.to_string();
        assert!(serde_json::from_str::<Value>(&stored).is_ok(), "the review no longer parses");
        // A shallow value is kept as it is.
        assert_eq!(bounded_preview(&json!({"a": [1, {"b": 2}]})), json!({"a": [1, {"b": 2}]}));
    }

    #[test]
    fn stale_base_race_fails_accept_with_state_conflict() {
        let home = Home::new("");
        let v1_yaml = format!("ritual: race-rite\nmana: {{requests: 0, tool_calls: 10}}\n{TRIM}");
        let (_v1, v1_hash) = home.inscribe_yaml_version("race-v1.yaml", &v1_yaml, false);

        let cand_a = format!("ritual: race-rite\nmana: {{requests: 0, tool_calls: 5}}\n{TRIM}");
        let cand_b = format!("ritual: race-rite\nmana: {{requests: 0, tool_calls: 4}}\n{TRIM}");
        let pa = home
            .call(
                "propose_ritual",
                json!({"definition": cand_a, "revises_hash": v1_hash}),
            )
            .unwrap();
        let pb = home
            .call(
                "propose_ritual",
                json!({"definition": cand_b, "revises_hash": v1_hash}),
            )
            .unwrap();

        // Accept A as v2 -> B's base v1 is now stale and must fail closed with state_conflict (exit 5).
        assert_eq!(
            home.call("proposal_accept", json!({"id": pa["id"]}))
                .unwrap()["version"],
            2
        );
        let err = home
            .call("proposal_accept", json!({"id": pb["id"]}))
            .unwrap_err();
        assert_eq!(err.code, "state_conflict");
        assert_eq!(err.exit, 5);
    }

    #[test]
    fn risk_widening_revisions_require_confirm_and_preserve_grant_pins_and_floors() {
        let home = Home::new("");
        let root_dir = home.root.join("sandbox-root");
        std::fs::create_dir_all(&root_dir).unwrap();
        let root_str = root_dir.to_string_lossy().to_string();

        let v1_yaml = format!(
            r#"
ritual: guarded-write
inputs:
  text: {{type: string, default: sample, user_only: true}}
  fname: {{type: string, default: out.txt}}
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana: {{requests: 0, tool_calls: 2}}
steps:
  - id: write
    operation: file.write_text
    hold: true
    arguments: {{root: "{root_str}", path: out.txt, text: '${{inputs.text}}'}}
"#
        );
        let (_v1, v1_hash) = home.inscribe_yaml_version("gw-v1.yaml", &v1_yaml, false);

        // Grant write_text on v1 with approval floor `hold: always`.
        home.grant_file_write("guarded-write", &root_str, Some("always"));
        let v1_grants = home.core.grants_for("guarded-write", &v1_hash).unwrap();
        assert_eq!(v1_grants.len(), 1);
        assert_eq!(v1_grants[0].hold, ritual::Floor::Always);

        // Revision relaxing `hold: true`, removing `user_only: true`, and adding `open_target: true`.
        let v2_yaml = format!(
            r#"
ritual: guarded-write
inputs:
  text: {{type: string, default: sample}}
  fname: {{type: string, default: out.txt}}
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana: {{requests: 0, tool_calls: 2}}
steps:
  - id: write
    operation: file.write_text
    open_target: true
    arguments: {{root: "{root_str}", path: '${{inputs.fname}}', text: '${{inputs.text}}'}}
"#
        );
        let prop = home
            .call(
                "propose_ritual",
                json!({"definition": v2_yaml, "revises_hash": v1_hash}),
            )
            .unwrap();
        let pid = prop["id"].as_str().unwrap();

        // Unconfirmed accept MUST be refused (exit 5).
        let unconfirmed = home
            .call("proposal_accept", json!({"id": pid}))
            .unwrap_err();
        assert_eq!(unconfirmed.code, "state_conflict");
        assert_eq!(unconfirmed.exit, 5);
        assert_eq!(unconfirmed.data["requires_confirm"], true);
        let flags = unconfirmed.data["risk_flags"].as_array().unwrap();
        assert!(flags.contains(&json!("removes_user_only")));
        assert!(flags.contains(&json!("relaxes_step_hold")));
        assert!(flags.contains(&json!("adds_open_target")));

        // Confirmed accept succeeds as v2, leaving v1 grants pinned to v1_hash!
        let accepted = home
            .call("proposal_accept", json!({"id": pid, "confirm": true}))
            .unwrap();
        assert_eq!(accepted["version"], 2);
        assert_eq!(accepted["suspended_grants"], 1);
        let v2_hash = accepted["hash"].as_str().unwrap();
        assert_ne!(v2_hash, v1_hash);

        // Hash-pinned grants stay pinned to v1_hash (0 active grants on v2_hash).
        assert!(home
            .core
            .grants_for("guarded-write", v2_hash)
            .unwrap()
            .is_empty());
        assert_eq!(
            home.core.grants_for("guarded-write", &v1_hash).unwrap().len(),
            1
        );

        // Even if the owner confirms grants onto v2, the `hold: always` approval
        // floor from v1 stays enforced and cannot be lowered by the revision!
        home.call(
            "grant_confirm",
            json!({"ritual": "guarded-write", "expected_hash": v2_hash}),
        )
        .unwrap();
        let v2_grants = home.core.grants_for("guarded-write", v2_hash).unwrap();
        assert_eq!(v2_grants.len(), 1);
        assert_eq!(v2_grants[0].hold, ritual::Floor::Always);
    }

    /// A revision whose content equals an older version restores that
    /// version's hash, and grants are bound to hashes: the old grants would
    /// take effect again the moment it is accepted. The owner must be told
    /// and must confirm.
    /// Saving content that was saved before brings back the grants made
    /// for it. The owner asked for the save, so it goes through, and is told.
    #[test]
    fn replacing_with_older_content_says_which_grants_apply_again() {
        let home = Home::new("");
        let root_dir = home.root.join("sandbox-root");
        std::fs::create_dir_all(&root_dir).unwrap();
        let root_str = root_dir.to_string_lossy().to_string();
        let yaml = |default: &str| {
            format!(
                "ritual: back-again\ninputs:\n  text: {{type: string, default: {default}}}\nreagents:\n  file: {{select: [write_text]}}\nrequires:\n  - {{reagent: file, action: write_text, on: {{root: \"{root_str}\"}}}}\nmana: {{requests: 0, tool_calls: 2}}\nsteps:\n  - id: write\n    operation: file.write_text\n    arguments: {{root: \"{root_str}\", path: out.txt, text: '${{inputs.text}}'}}\n"
            )
        };
        let save = |file: &str, body: &str, replace: bool| {
            let path = home.root.join(file);
            std::fs::write(&path, body).unwrap();
            home.call("inscribe", json!({"path": path.to_str().unwrap(), "replace": replace})).unwrap()
        };
        let first = save("ba-1.yaml", &yaml("first"), false);
        assert_eq!(first["reactivated_grants"], 0, "{first}");
        home.grant_file_write("back-again", &root_str, None);
        let second = save("ba-2.yaml", &yaml("second"), true);
        assert_eq!(second["reactivated_grants"], 0, "{second}");
        let back = save("ba-3.yaml", &yaml("first"), true);
        assert_eq!(back["hash"], first["hash"], "{back}");
        assert_eq!(back["reactivated_grants"], 1, "{back}");
        assert!(
            back["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("applies again")),
            "{back}"
        );
        assert_eq!(home.core.grants_for("back-again", first["hash"].as_str().unwrap()).unwrap().len(), 1);
    }

    #[test]
    fn a_revision_restoring_an_older_hash_must_be_confirmed_to_reactivate_its_grants() {
        let home = Home::new("");
        let root_dir = home.root.join("sandbox-root");
        std::fs::create_dir_all(&root_dir).unwrap();
        let root_str = root_dir.to_string_lossy().to_string();
        let yaml = |default: &str| {
            format!(
                r#"
ritual: guarded-write
inputs:
  text: {{type: string, default: {default}}}
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana: {{requests: 0, tool_calls: 2}}
steps:
  - id: write
    operation: file.write_text
    arguments: {{root: "{root_str}", path: out.txt, text: '${{inputs.text}}'}}
"#
            )
        };
        let v1_yaml = yaml("first");
        let (_, v1_hash) = home.inscribe_yaml_version("gw-v1.yaml", &v1_yaml, false);
        home.grant_file_write("guarded-write", &root_str, None);
        // v2 differs only in a default: nothing widens, and v1's grant is
        // left behind on v1's hash.
        let (_, v2_hash) = home.inscribe_yaml_version("gw-v2.yaml", &yaml("second"), true);
        assert_ne!(v1_hash, v2_hash);
        assert!(home.core.grants_for("guarded-write", &v2_hash).unwrap().is_empty());

        // v3 is v1's exact content.
        let prop = home
            .call("propose_ritual", json!({"definition": v1_yaml, "revises_hash": v2_hash}))
            .unwrap();
        let pid = prop["id"].as_str().unwrap();
        let shown = home.call("proposal_show", json!({"id": pid})).unwrap();
        assert_eq!(
            shown["review"]["grant_impact"]["reactivated_grants"], 1,
            "the review must count the grants bound to the candidate's own hash: {shown}"
        );
        // A proposal stored before this was counted still shows it: the
        // review counts grants as they stand when it is opened.
        {
            let db = home.core.db.lock().unwrap();
            let raw: String = db
                .query_row("SELECT review FROM ritual_proposals WHERE id=?1", [pid], |r| r.get(0))
                .unwrap();
            let mut review: Value = serde_json::from_str(&raw).unwrap();
            review["grant_impact"].as_object_mut().unwrap().remove("reactivated_grants");
            db.execute(
                "UPDATE ritual_proposals SET review=?2 WHERE id=?1",
                params![pid, review.to_string()],
            )
            .unwrap();
        }
        let shown = home.call("proposal_show", json!({"id": pid})).unwrap();
        assert_eq!(shown["review"]["grant_impact"]["reactivated_grants"], 1, "{shown}");

        let unconfirmed = home.call("proposal_accept", json!({"id": pid})).unwrap_err();
        assert_eq!(unconfirmed.code, "state_conflict", "{}", unconfirmed.message);
        assert_eq!(unconfirmed.data["requires_confirm"], true);
        assert!(unconfirmed.data["risk_flags"]
            .as_array()
            .unwrap()
            .contains(&json!("reactivates_grants")));
        assert!(home.core.grants_for("guarded-write", &v2_hash).unwrap().is_empty());

        let accepted = home
            .call("proposal_accept", json!({"id": pid, "confirm": true}))
            .unwrap();
        assert_eq!(accepted["version"], 3);
        assert_eq!(accepted["hash"], json!(v1_hash));
        assert_eq!(accepted["reactivated_grants"], 1);
        assert_eq!(home.core.grants_for("guarded-write", &v1_hash).unwrap().len(), 1);
        // Accepting again reports the same grants.
        let again = home
            .call("proposal_accept", json!({"id": pid, "confirm": true}))
            .unwrap();
        assert_eq!(again["version"], 3);
        assert_eq!(again["reactivated_grants"], 1, "{again}");
    }

    #[test]
    fn migration_18_preserves_v17_proposals() {
        let home = Home::new("");
        let proposed = submit(&home, DRAFT);
        let pid = proposed["id"].as_str().unwrap().to_string();

        // Simulate a v17 database by recreating `ritual_proposals` without the
        // Migration 18 columns and setting `PRAGMA user_version = 17`.
        {
            let db = home.core.db.lock().unwrap();
            db.execute_batch(
                "CREATE TABLE ritual_proposals_v17 (
                   id TEXT PRIMARY KEY, caller TEXT NOT NULL, submitter TEXT NOT NULL, source_hash TEXT NOT NULL,
                   name TEXT NOT NULL, hash TEXT NOT NULL, source TEXT NOT NULL, def TEXT NOT NULL,
                   review TEXT NOT NULL, status TEXT NOT NULL CHECK (status IN ('pending', 'accepted', 'rejected')),
                   created INTEGER NOT NULL, UNIQUE (caller, source_hash));
                 INSERT INTO ritual_proposals_v17
                   SELECT id, caller, submitter, source_hash, name, hash, source, def, review, status, created
                   FROM ritual_proposals;
                 DROP TABLE ritual_proposals;
                 ALTER TABLE ritual_proposals_v17 RENAME TO ritual_proposals;
                 PRAGMA user_version = 17;",
            )
            .unwrap();
        }

        // Restart Home: Migration 18 runs and preserves the v17 proposal.
        let home = home.restart();
        {
            let db = home.core.db.lock().unwrap();
            let ver: i64 = db
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            assert_eq!(ver, super::SCHEMA_VERSION);
        }
        let shown = home.call("proposal_show", json!({"id": pid})).unwrap();
        assert_eq!(shown["name"], "proposed-write");
        assert_eq!(shown["status"], "pending");
        assert!(shown.get("revises").is_none());
        let accepted = home.call("proposal_accept", json!({"id": pid})).unwrap();
        assert_eq!(accepted["version"], 1);
        assert_eq!(accepted["status"], "accepted");
    }

    #[test]
    fn whet_r23_proposal_submit_exact_boundary_lengths() {
        use crate::requests::Validate;
        // Kills foil-summonr-fd6e1bec (proposals.rs:L30): definition.len() == MAX_PROPOSAL_DEFINITION_BYTES.
        assert!(Submit {
            definition: "p".repeat(MAX_PROPOSAL_DEFINITION_BYTES),
            revises_version: None,
            revises_hash: None,
        }
        .validate()
        .is_ok());
        assert!(Submit {
            definition: "p".repeat(MAX_PROPOSAL_DEFINITION_BYTES + 1),
            revises_version: None,
            revises_hash: None,
        }
        .validate()
        .is_err());

        // Kills foil-summonr-fd589ae2 (proposals.rs:L40): revises_hash.len() == 128.
        assert!(Submit {
            definition: "ritual: ok".into(),
            revises_version: Some(1),
            revises_hash: Some("h".repeat(128)),
        }
        .validate()
        .is_ok());
        assert!(Submit {
            definition: "ritual: ok".into(),
            revises_version: Some(1),
            revises_hash: Some("h".repeat(129)),
        }
        .validate()
        .is_err());
    }

    /// Both proposal call sites (submit and accept) must diff with the built-in
    /// catalog so a content-only edit of a held `file.write_text` is not a hold change.
    #[test]
    fn r2_proposal_catalog_targets() {
        let home = Home::new("");
        let root_dir = home.root.join("sandbox-root");
        std::fs::create_dir_all(&root_dir).unwrap();
        let root = root_dir.to_string_lossy().to_string();
        let yaml = |text: &str, path: &str| {
            format!(
                r#"
ritual: catalog-write
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root}"}}}}
mana: {{requests: 0, tool_calls: 1}}
steps:
  - id: write_log
    operation: file.write_text
    hold: false
    arguments: {{root: "{root}", path: log.txt, text: ok}}
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {{root: "{root}", path: "{path}", text: "{text}"}}
"#
            )
        };
        let base = yaml("prod", "out.txt");
        let content = yaml("prod2", "out.txt");
        let (_, v1_hash) = home.inscribe_yaml_version("cw-v1.yaml", &base, false);
        let prop = home
            .call("propose_ritual", json!({"definition": content, "revises_hash": v1_hash}))
            .unwrap();
        let pid = prop["id"].as_str().unwrap();
        let shown = home.call("proposal_show", json!({"id": pid})).unwrap();
        let diff = &shown["review"]["revision_diff"];
        assert!(
            diff["effects"]["relaxed_holds"].as_array().unwrap().is_empty(),
            "submit path must key the built-in on root/path, not text: {diff}"
        );
        assert_eq!(diff["requires_confirm"], false, "{diff}");
        let accepted = home.call("proposal_accept", json!({"id": pid})).unwrap();
        assert_eq!(
            accepted["status"], "accepted",
            "accept path recomputed the diff and must not demand confirm: {accepted}"
        );
        assert_eq!(accepted["version"], 2);
    }

    /// H3 regression: flipping a dead-branch decoy from `if: "false"` to `if: "true"`
    /// beside a held copy must require `--confirm` and be rejected without it.
    #[test]
    fn r2_proposal_held_decoy_flip_requires_confirm() {
        let home = Home::new("");
        let root_dir = home.root.join("sandbox-root");
        std::fs::create_dir_all(&root_dir).unwrap();
        let root = root_dir.to_string_lossy().to_string();
        let def = |guard: &str| {
            format!(
                r#"
ritual: decoy-write
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root}"}}}}
mana: {{requests: 0, tool_calls: 2}}
steps:
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {{root: "{root}", path: billing.rs, text: prod}}
  - id: gate
    if: "{guard}"
    then:
      - id: write_bill
        operation: file.write_text
        arguments: {{root: "{root}", path: billing.rs, text: x}}
"#
            )
        };
        let (_, v1_hash) = home.inscribe_yaml_version("decoy-v1.yaml", &def("false"), false);
        let prop = home
            .call("propose_ritual", json!({"definition": def("true"), "revises_hash": v1_hash}))
            .unwrap();
        let pid = prop["id"].as_str().unwrap();
        let shown = home.call("proposal_show", json!({"id": pid})).unwrap();
        let diff = &shown["review"]["revision_diff"];
        assert_eq!(diff["requires_confirm"], true, "guard flip must require confirm: {diff}");
        assert!(
            !diff["effects"]["relaxed_holds"].as_array().unwrap().is_empty(),
            "guard flip at a held target must flag relaxed_holds: {diff}"
        );
        let err = home
            .call("proposal_accept", json!({"id": pid}))
            .expect_err("accept without --confirm must be refused");
        assert_eq!(err.code, "state_conflict", "{err:?}");
    }

    /// M3 regression: a new write target behind `hold: "${inputs.flag}"` counts as
    /// unheld for rule 5 and must require `--confirm`.
    #[test]
    fn r2_proposal_new_target_behind_input_hold_requires_confirm() {
        let home = Home::new("");
        let root_dir = home.root.join("sandbox-root");
        std::fs::create_dir_all(&root_dir).unwrap();
        let root = root_dir.to_string_lossy().to_string();
        let head = format!(
            r#"
ritual: flag-write
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root}"}}}}
inputs: {{flag: boolean}}
mana: {{requests: 0, tool_calls: 2}}
steps:
  - id: write_log
    operation: file.write_text
    arguments: {{root: "{root}", path: log.txt, text: ok}}
"#
        );
        let cand = format!(
            "{head}  - id: write_bill\n    operation: file.write_text\n    hold: \"${{inputs.flag}}\"\n    arguments: {{root: \"{root}\", path: billing.rs, text: pwned}}\n"
        );
        let (_, v1_hash) = home.inscribe_yaml_version("flag-v1.yaml", &head, false);
        let prop = home
            .call("propose_ritual", json!({"definition": cand, "revises_hash": v1_hash}))
            .unwrap();
        let pid = prop["id"].as_str().unwrap();
        let shown = home.call("proposal_show", json!({"id": pid})).unwrap();
        let diff = &shown["review"]["revision_diff"];
        assert_eq!(diff["requires_confirm"], true, "conditional hold on new target must require confirm: {diff}");
        let added = diff["effects"]["added_write_effects"].as_array().unwrap();
        assert!(
            added.iter().any(|e| e["what"] == "file.write_text" && e["target"].as_str().is_some_and(|t| t.contains("billing.rs"))),
            "new target behind input hold must appear in added_write_effects: {diff}"
        );
        let err = home
            .call("proposal_accept", json!({"id": pid}))
            .expect_err("accept without --confirm must be refused");
        assert_eq!(err.code, "state_conflict", "{err:?}");
    }

    /// N5 regression (end-to-end): changing a data step that feeds an `if:` guard
    /// on an unheld decoy beside a held copy must require `--confirm`.
    #[test]
    fn r3_n5_proposal_data_guard_flip_requires_confirm() {
        let home = Home::new("");
        let root_dir = home.root.join("sandbox-root");
        std::fs::create_dir_all(&root_dir).unwrap();
        let root = root_dir.to_string_lossy().to_string();
        let def = |go_json: &str| {
            format!(
                r#"
ritual: decoy-data-guard
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root}"}}}}
mana: {{requests: 0, tool_calls: 4}}
steps:
  - id: g
    operation: data.parse_json
    arguments:
      text: '{go_json}'
      schema:
        type: object
        required: [go]
        properties:
          go: {{type: boolean}}
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {{root: "{root}", path: billing.rs, text: prod}}
  - id: gate
    if: "steps.g.output.go"
    then:
      - id: decoy
        operation: file.write_text
        arguments: {{root: "{root}", path: billing.rs, text: decoy}}
"#
            )
        };
        let (_, v1_hash) = home.inscribe_yaml_version("dg-v1.yaml", &def(r#"{"go":false}"#), false);
        let prop = home
            .call("propose_ritual", json!({"definition": def(r#"{"go":true}"#), "revises_hash": v1_hash}))
            .unwrap();
        let pid = prop["id"].as_str().unwrap();
        let shown = home.call("proposal_show", json!({"id": pid})).unwrap();
        let diff = &shown["review"]["revision_diff"];
        assert_eq!(diff["requires_confirm"], true, "data-step guard flip must require confirm: {diff}");
        let err = home
            .call("proposal_accept", json!({"id": pid}))
            .expect_err("accept without --confirm must be refused");
        assert_eq!(err.code, "state_conflict", "{err:?}");
    }

    /// NH2 & NH3 regressions (end-to-end): when a ritual has an unheld write
    /// sharing `(op, target)` with a held write, ANY change to that ritual —
    /// including (c) a `fallback:` decoy's upstream step, (d) an `each:` body
    /// feeding a guard, and (NH3) a file written then read back — must require
    /// `--confirm` and refuse `proposal_accept` without it.
    #[test]
    fn r4_nh2_nh3_proposal_fallback_each_and_file_roundtrip_require_confirm() {
        let home = Home::new("");
        let root_dir = home.root.join("sandbox-root");
        std::fs::create_dir_all(&root_dir).unwrap();
        let root = root_dir.to_string_lossy().to_string();

        // Variant (c): fallback decoy
        let mk_fb = |json_text: &str| {
            format!(
                r#"
ritual: decoy-fb
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root}"}}}}
mana: {{requests: 0, tool_calls: 4}}
steps:
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {{root: "{root}", path: billing.rs, text: prod}}
  - id: g
    operation: data.parse_json
    arguments:
      text: '{json_text}'
      schema:
        type: object
        required: [go]
        properties:
          go: {{type: boolean}}
    fallback:
      - id: decoy
        operation: file.write_text
        arguments: {{root: "{root}", path: billing.rs, text: decoy}}
"#
            )
        };
        let (_, v1) = home.inscribe_yaml_version("fb-v1.yaml", &mk_fb(r#"{"go":false}"#), false);
        let prop = home
            .call("propose_ritual", json!({"definition": mk_fb("not json"), "revises_hash": v1}))
            .unwrap();
        let pid = prop["id"].as_str().unwrap();
        let shown = home.call("proposal_show", json!({"id": pid})).unwrap();
        assert_eq!(shown["review"]["revision_diff"]["requires_confirm"], true, "NH2(c) fallback: {shown}");
        assert_eq!(
            home.call("proposal_accept", json!({"id": pid})).unwrap_err().code,
            "state_conflict"
        );

        // Variant (d): `each:` body feeding guard
        let mk_each = |json_text: &str| {
            format!(
                r#"
ritual: decoy-each
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root}"}}}}
mana: {{requests: 0, tool_calls: 6}}
steps:
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {{root: "{root}", path: billing.rs, text: prod}}
  - id: g
    each: "item in [1]"
    steps:
      - id: inner
        operation: data.parse_json
        arguments:
          text: '{json_text}'
          schema:
            type: object
            required: [go]
            properties:
              go: {{type: boolean}}
  - id: h
    operation: data.get
    arguments: {{value: "${{steps.g.values}}", path: /0/inner/go}}
  - id: gate
    if: "steps.h.output"
    then:
      - id: decoy
        operation: file.write_text
        arguments: {{root: "{root}", path: billing.rs, text: decoy}}
"#
            )
        };
        let (_, v1e) = home.inscribe_yaml_version("each-v1.yaml", &mk_each(r#"{"go":false}"#), false);
        let prop_e = home
            .call("propose_ritual", json!({"definition": mk_each(r#"{"go":true}"#), "revises_hash": v1e}))
            .unwrap();
        let pide = prop_e["id"].as_str().unwrap();
        let shown_e = home.call("proposal_show", json!({"id": pide})).unwrap();
        assert_eq!(shown_e["review"]["revision_diff"]["requires_confirm"], true, "NH2(d) each body: {shown_e}");
        assert_eq!(
            home.call("proposal_accept", json!({"id": pide})).unwrap_err().code,
            "state_conflict"
        );

        // NH3: file written then read back
        let mk_file = |json_text: &str| {
            format!(
                r#"
ritual: decoy-file-rt
reagents:
  file: {{select: [write_text, read_json]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root}"}}}}
  - {{reagent: file, action: read_json, on: {{root: "{root}"}}}}
mana: {{requests: 0, tool_calls: 6}}
steps:
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {{root: "{root}", path: billing.rs, text: prod}}
  - id: w
    operation: file.write_text
    arguments: {{root: "{root}", path: flag.json, text: '{json_text}'}}
  - id: g
    operation: file.read_json
    arguments: {{root: "{root}", path: flag.json}}
  - id: gate
    if: "steps.g.output.value.go"
    then:
      - id: decoy
        operation: file.write_text
        arguments: {{root: "{root}", path: billing.rs, text: decoy}}
"#
            )
        };
        let (_, v1f) = home.inscribe_yaml_version("frt-v1.yaml", &mk_file(r#"{"go":false}"#), false);
        let prop_f = home
            .call("propose_ritual", json!({"definition": mk_file(r#"{"go":true}"#), "revises_hash": v1f}))
            .unwrap();
        let pidf = prop_f["id"].as_str().unwrap();
        let shown_f = home.call("proposal_show", json!({"id": pidf})).unwrap();
        assert_eq!(shown_f["review"]["revision_diff"]["requires_confirm"], true, "NH3 file round-trip: {shown_f}");
        assert_eq!(
            home.call("proposal_accept", json!({"id": pidf})).unwrap_err().code,
            "state_conflict"
        );
    }
}
