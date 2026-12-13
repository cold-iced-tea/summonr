//! Transmutation Phase 2: proactive analysis of saved rituals for mana
//! tightening, model-to-code crystallization, and hold-escalation candidates,
//! plus automated safe mana-tightening revision drafting.

use super::*;
use crate::ritual::{Mana, Ritual};

const DEFAULT_MIN_RUNS: usize = 3;
const MAX_MIN_RUNS: usize = 100;
const MAX_SAMPLE_RUNS: i64 = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidatesReq {
    #[serde(default)]
    ritual: Option<String>,
    #[serde(default)]
    min_runs: Option<usize>,
}

impl requests::Validate for CandidatesReq {
    fn validate(&self) -> Result<(), String> {
        if let Some(name) = &self.ritual {
            if name.trim().is_empty() || name.len() > 128 {
                return Err("ritual name must be nonempty and at most 128 bytes".into());
            }
        }
        if let Some(n) = self.min_runs {
            if n == 0 || n > MAX_MIN_RUNS {
                return Err(format!("min_runs must be between 1 and {MAX_MIN_RUNS}"));
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TightenReq {
    ritual: String,
    #[serde(default)]
    min_runs: Option<usize>,
}

impl requests::Validate for TightenReq {
    fn validate(&self) -> Result<(), String> {
        if self.ritual.trim().is_empty() || self.ritual.len() > 128 {
            return Err("ritual name must be nonempty and at most 128 bytes".into());
        }
        if let Some(n) = self.min_runs {
            if n == 0 || n > MAX_MIN_RUNS {
                return Err(format!("min_runs must be between 1 and {MAX_MIN_RUNS}"));
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StepDownReq {
    ritual: String,
    target_model: String,
    #[serde(default)]
    min_runs: Option<usize>,
}

impl requests::Validate for StepDownReq {
    fn validate(&self) -> Result<(), String> {
        if self.ritual.trim().is_empty() || self.ritual.len() > 128 {
            return Err("ritual name must be nonempty and at most 128 bytes".into());
        }
        if self.target_model.trim().is_empty() || self.target_model.len() > 128 {
            return Err("target_model must be nonempty and at most 128 bytes".into());
        }
        if let Some(n) = self.min_runs {
            if n == 0 || n > MAX_MIN_RUNS {
                return Err(format!("min_runs must be between 1 and {MAX_MIN_RUNS}"));
            }
        }
        Ok(())
    }
}

struct ObservedStats {
    runs_sampled: usize,
    outcomes: BTreeMap<String, usize>,
    eligible: usize,
    max_requests: u64,
    max_tokens: u64,
    max_cost_microusd: Option<u64>,
    max_tool_calls: Option<u64>,
    max_duration_ms: u64,
    distinct_outputs: usize,
    deterministic_on_repeat_inputs: bool,
}

/// Compute a safe tightened integer ceiling from `observed_max` (`>= observed_max`)
/// that is strictly tighter than `current` (if `current` has at least 2x headroom
/// or is unset while `observed_max > 0`).
fn suggest_u64_cap(current: Option<u64>, observed_max: u64, min_pad: u64) -> Option<u64> {
    if observed_max == 0 {
        return None;
    }
    let padded = observed_max.saturating_add((observed_max / 4).max(min_pad));
    match current {
        None => Some(padded),
        Some(cur) if padded < cur && observed_max.saturating_mul(2) <= cur => Some(padded),
        _ => None,
    }
}

fn suggest_tightened_mana(current: &Mana, stats: &ObservedStats) -> Option<Mana> {
    let mut next = current.clone();
    let mut changed = false;

    if let Some(r) = suggest_u64_cap(current.requests, stats.max_requests, 1) {
        next.requests = Some(r);
        changed = true;
    }
    if let Some(t) = suggest_u64_cap(current.tokens, stats.max_tokens, 64) {
        next.tokens = Some(t);
        changed = true;
    }
    if let Some(obs_cost) = stats.max_cost_microusd {
        let cur_cost = current.cost_microusd().ok().flatten();
        if let Some(c) = suggest_u64_cap(cur_cost, obs_cost, 10_000) {
            next.cost = Some(crate::util::fmt_cost_microusd(c));
            changed = true;
        }
    }
    if let Some(obs_tc) = stats.max_tool_calls {
        if let Some(tc) = suggest_u64_cap(current.tool_calls, obs_tc, 1) {
            next.tool_calls = Some(tc);
            changed = true;
        }
    }
    if stats.max_duration_ms > 0 {
        let cur_ms = current.time_ms().ok().flatten();
        if let Some(ms) = suggest_u64_cap(cur_ms, stats.max_duration_ms, 1_000) {
            let secs = ms.div_ceil(1_000).max(1);
            let cur_ok = cur_ms.is_none_or(|c| secs * 1_000 < c);
            if cur_ok {
                next.time = Some(format!("{secs}s"));
                changed = true;
            }
        }
    }

    changed.then_some(next)
}

/// Include zero counts so missing telemetry and an unobserved outcome
/// remain distinguishable. Preserve any additional stored outcome names.
pub(super) fn outcome_counts() -> BTreeMap<String, usize> {
    [
        "returned",
        "held",
        "abstained",
        "failed",
        "exhausted",
        "invalid",
    ]
    .into_iter()
    .map(|name| (name.to_owned(), 0))
    .collect()
}

pub(super) fn untouched_model_sites(def: &Ritual) -> Vec<Value> {
    let mut sites = Vec::new();
    let mut blocks = vec![def.finally.as_slice(), def.steps.as_slice()];
    while let Some(steps) = blocks.pop() {
        for step in steps {
            if let Some(m) = &step.model {
                if m.name.is_some() || m.one_of.is_some() {
                    sites.push(json!({"step":step.id,"name":m.name,"one_of":m.one_of}));
                }
            }
            blocks.extend(step.child_blocks());
        }
    }
    sites
}

fn count_held_steps(def: &Ritual) -> usize {
    fn walk_count(steps: &[ritual::Step]) -> usize {
        let mut n = 0;
        for s in steps {
            if matches!(s.hold, Some(Value::Bool(true))) {
                n += 1;
            }
            for child in s.child_blocks() {
                n += walk_count(child);
            }
        }
        n
    }
    walk_count(&def.steps) + walk_count(&def.finally)
}

impl Core {
    fn observed_stats(
        &self,
        who: &principal::PrincipalId,
        name: &str,
        version: u32,
    ) -> Result<ObservedStats, RpcErr> {
        let sql_vis = self.sql_visibility(who, false);
        let (vis_clause, vis_params) = sql_vis.summon_sql_clause("", 4);
        let sql = format!(
            "SELECT inputs, result, requests, tokens, cost_microusd, tool_calls, started, ended, outcome
             FROM summons
             WHERE ritual=?1 AND version=?2 AND status='ended' AND parent IS NULL AND ({vis_clause})
             ORDER BY ended DESC, id DESC
             LIMIT ?3"
        );
        let mut bind: Vec<rusqlite::types::Value> = Vec::with_capacity(3 + vis_params.len());
        bind.push(rusqlite::types::Value::Text(name.to_string()));
        bind.push(rusqlite::types::Value::Integer(version as i64));
        bind.push(rusqlite::types::Value::Integer(MAX_SAMPLE_RUNS));
        bind.extend(vis_params.into_iter().map(rusqlite::types::Value::Text));
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&sql).map_err(storage_error)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(bind.iter()), |r| {
                let started: i64 = r.get(6)?;
                let ended: Option<i64> = r.get(7)?;
                let duration_ms = ended
                    .unwrap_or(started)
                    .saturating_sub(started)
                    .max(0) as u64;
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, u64>(2)?,
                    r.get::<_, u64>(3)?,
                    r.get::<_, Option<u64>>(4)?,
                    r.get::<_, Option<u64>>(5)?,
                    duration_ms,
                    r.get::<_, Option<String>>(8)?
                        .unwrap_or_else(|| "unknown".into()),
                ))
            })
            .map_err(storage_error)?;

        let mut outcomes = outcome_counts();
        let mut runs_sampled = 0usize;
        let mut eligible = 0;
        let mut max_requests = 0u64;
        let mut max_tokens = 0u64;
        let mut max_cost_microusd: Option<u64> = None;
        let mut max_tool_calls: Option<u64> = None;
        let mut max_duration_ms = 0u64;
        let mut outputs: BTreeSet<String> = BTreeSet::new();
        let mut by_input: BTreeMap<String, String> = BTreeMap::new();
        let mut deterministic = true;

        for row in rows {
            let (inp, res, reqs, toks, cost, tc, dur, outcome) = row.map_err(storage_error)?;
            runs_sampled += 1;
            max_requests = max_requests.max(reqs);
            max_tokens = max_tokens.max(toks);
            if let Some(c) = cost {
                max_cost_microusd = Some(max_cost_microusd.unwrap_or(0).max(c));
            }
            if let Some(t) = tc {
                max_tool_calls = Some(max_tool_calls.unwrap_or(0).max(t));
            }
            max_duration_ms = max_duration_ms.max(dur);
            *outcomes.entry(outcome.clone()).or_default() += 1;
            if !matches!(outcome.as_str(), "returned" | "held") {
                continue;
            }
            eligible += 1;
            if let Some(res_str) = res {
                outputs.insert(res_str.clone());
                if let Some(inp_str) = inp {
                    if let Some(prev) = by_input.get(&inp_str) {
                        if prev != &res_str {
                            deterministic = false;
                        }
                    } else {
                        by_input.insert(inp_str, res_str);
                    }
                }
            }
        }

        Ok(ObservedStats {
            runs_sampled,
            outcomes,
            eligible,
            max_requests,
            max_tokens,
            max_cost_microusd,
            max_tool_calls,
            max_duration_ms,
            distinct_outputs: outputs.len(),
            deterministic_on_repeat_inputs: deterministic,
        })
    }

    fn petition_streak(
        &self,
        who: &principal::PrincipalId,
        name: &str,
    ) -> Result<(usize, usize), RpcErr> {
        let sql_vis = self.sql_visibility(who, false);
        let (vis_clause, vis_params) = match &sql_vis {
            principal::SqlVisibility::All => ("1=1".to_string(), Vec::new()),
            principal::SqlVisibility::None => ("0=1".to_string(), Vec::new()),
            principal::SqlVisibility::Principals {
                familiar_name: Some(_),
                ..
            } => {
                let (s_clause, s_params) = sql_vis.summon_sql_clause("s.", 2);
                (
                    format!("(p.principal_id = ?2 OR p.on_behalf = ?2 OR {s_clause})"),
                    s_params,
                )
            }
            principal::SqlVisibility::Principals {
                ids,
                familiar_name: None,
            } => {
                if ids.is_empty() {
                    ("0=1".to_string(), Vec::new())
                } else {
                    let placeholders: Vec<String> =
                        (0..ids.len()).map(|i| format!("?{}", 2 + i)).collect();
                    let list = placeholders.join(", ");
                    (
                        format!(
                            "(p.principal_id IN ({list}) OR (p.principal_id IS NULL AND (s.principal_id IN ({list}) OR (s.principal_id IS NULL AND s.familiar IN ({list})))))"
                        ),
                        ids.clone(),
                    )
                }
            }
        };
        let sql = format!(
            "SELECT p.status, p.correction
             FROM petitions p
             LEFT JOIN summons s ON s.id = p.summon
             WHERE p.ritual=?1 AND p.status IN ('permitted', 'denied') AND ({vis_clause})
             ORDER BY p.decided DESC, p.created DESC
             LIMIT 64"
        );
        let mut bind: Vec<rusqlite::types::Value> = Vec::with_capacity(1 + vis_params.len());
        bind.push(rusqlite::types::Value::Text(name.to_string()));
        bind.extend(vis_params.into_iter().map(rusqlite::types::Value::Text));
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&sql).map_err(storage_error)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(bind.iter()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_err(storage_error)?;
        let mut permitted_streak = 0usize;
        let mut streak_open = true;
        let mut denied_count = 0usize;
        for row in rows {
            let (status, correction) = row.map_err(storage_error)?;
            if status == "permitted" && correction.is_none() {
                if streak_open {
                    permitted_streak += 1;
                }
            } else {
                streak_open = false;
                if status == "denied" {
                    denied_count += 1;
                }
            }
        }
        Ok((permitted_streak, denied_count))
    }

    pub(super) fn transmutation_candidates_as(
        &self,
        params: Value,
        familiar: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let CandidatesReq { ritual, min_runs } = decode(params)?;
        let min_runs = min_runs.unwrap_or(DEFAULT_MIN_RUNS);
        let who = principal::require_principal()?;

        let names: Vec<String> = if let Some(target) = ritual {
            if let Err(e) = self.authorize(&who, &principal::Act::Run { ritual: &target }) {
                if let Some(fam) = familiar {
                    return Err(super::familiars::not_for_familiar(fam, "ritual", &target));
                }
                return Err(e);
            }
            if self.load_ritual(&target, None)?.is_none() {
                if let Some(fam) = familiar {
                    return Err(super::familiars::not_for_familiar(fam, "ritual", &target));
                }
                return Err(RpcErr::not_found(format!(
                    "no ritual `{target}` in the grimoire"
                )));
            }
            vec![target]
        } else {
            let db = self.db.lock().unwrap();
            let mut st = db
                .prepare("SELECT DISTINCT name FROM rituals ORDER BY name")
                .map_err(storage_error)?;
            let all: Vec<String> = st
                .query_map([], |r| r.get(0))
                .map_err(storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_error)?;
            drop(st);
            drop(db);
            all.into_iter()
                .filter(|n| self.authorize(&who, &principal::Act::Run { ritual: n }).is_ok())
                .collect()
        };

        let mut candidates = Vec::new();
        for name in names {
            let Some((version, hash, def)) = self.load_ritual(&name, None)? else {
                continue;
            };
            let Ok(report) = ritual::validate_ritual(
                &def,
                &self.resolver(),
                Some(&self.cfg),
                self.cfg.max_depth(),
            ) else {
                continue;
            };
            let exec_class = ritual::execution_class(&report.effects);
            let stats = self.observed_stats(&who, &name, version)?;
            let has_baseline = self.baseline(&name, version)?.is_some();

            let mut signals: Vec<&'static str> = Vec::new();
            let suggested_mana = if stats.eligible >= min_runs {
                suggest_tightened_mana(&def.mana, &stats)
            } else {
                None
            };
            if suggested_mana.is_some() {
                signals.push("mana_tightening");
            }

            let model_sites: Vec<String> = ritual::model_sites(&def, &self.resolver(), None)
                .into_iter()
                .collect();
            let ready_for_crystallization = exec_class == "model_dependent"
                && stats.eligible >= min_runs
                && stats.deterministic_on_repeat_inputs;
            if ready_for_crystallization {
                signals.push("crystallization");
            }

            // Hydraulic Tributary stage: model-dependent rituals with sufficient cassette volume
            // can step down from a frontier model to a cheaper/local model via Alchemy assay
            // while keeping `abstain_if` / `hold` spillways intact.
            let ready_for_step_down = exec_class == "model_dependent"
                && stats.eligible >= min_runs
                && !model_sites.is_empty();
            if ready_for_step_down {
                signals.push("model_step_down");
            }
            let recommended_regime = if ready_for_crystallization && stats.distinct_outputs <= 2 {
                "crystallize_to_code"
            } else if ready_for_step_down {
                "step_down_to_local_model"
            } else {
                "frontier_exploration"
            };

            let held_steps = count_held_steps(&def);
            let (permitted_streak, denied_count) = if held_steps > 0 {
                self.petition_streak(&who, &name)?
            } else {
                (0, 0)
            };
            let hold_escalation_ready =
                held_steps > 0 && permitted_streak >= min_runs && denied_count == 0;
            if hold_escalation_ready {
                signals.push("hold_escalation");
            }

            if !signals.is_empty() {
                candidates.push(json!({
                    "ritual": name,
                    "version": version,
                    "hash": hash,
                    "execution_class": exec_class,
                    "signals": signals,
                    "runs_sampled": stats.runs_sampled,
                    "outcomes": stats.outcomes,
                    "returned_or_held": stats.eligible,
                    "untouched_model_sites": untouched_model_sites(&def),
                    "paired_assay_verified": false,
                    "has_baseline": has_baseline,
                    "observed_max": {
                        "requests": stats.max_requests,
                        "tokens": stats.max_tokens,
                        "cost_microusd": stats.max_cost_microusd,
                        "tool_calls": stats.max_tool_calls,
                        "duration_ms": stats.max_duration_ms,
                    },
                    "current_mana": def.mana,
                    "suggested_mana": suggested_mana,
                    "crystallization": {
                        "ready": ready_for_crystallization,
                        "model_sites": model_sites,
                        "distinct_outputs": stats.distinct_outputs,
                        "deterministic_on_repeat_inputs": stats.deterministic_on_repeat_inputs,
                    },
                    "model_step_down": {
                        "ready": ready_for_step_down,
                        "current_model": def.model,
                        "model_sites": model_sites,
                        "has_baseline": has_baseline,
                        "recommended_regime": recommended_regime,
                    },
                    "hold_escalation": {
                        "ready": hold_escalation_ready,
                        "held_steps": held_steps,
                        "permitted_streak": permitted_streak,
                        "denied_count": denied_count,
                    },
                }));
            }
        }

        Ok(json!({
            "min_runs": min_runs,
            "candidates": candidates,
        }))
    }

    /// Auto-draft and queue a `mana_tightening` revision proposal for `ritual`
    /// backed by observed historical run telemetry. Routes through
    /// `propose_ritual_as` so it receives the full diff, proof, and owner gate.
    pub(super) fn transmutation_propose_tightening(
        self: &Arc<Self>,
        params: Value,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let TightenReq { ritual, min_runs } = decode(params)?;
        let min_runs = min_runs.unwrap_or(DEFAULT_MIN_RUNS);
        let who = principal::require_principal()?;
        self.authorize(&who, &principal::Act::Run { ritual: &ritual })?;

        let Some((version, hash, mut def)) = self.load_ritual(&ritual, None)? else {
            return Err(RpcErr::not_found(format!(
                "no ritual `{ritual}` in the grimoire"
            )));
        };
        let stats = self.observed_stats(&who, &ritual, version)?;
        if stats.eligible < min_runs {
            return Err(RpcErr::conflict(format!(
                "ritual `{ritual}` v{version} has only {} returned or held run(s); need at least {min_runs} to propose mana tightening",
                stats.eligible
            )));
        }
        let Some(suggested) = suggest_tightened_mana(&def.mana, &stats) else {
            return Err(RpcErr::conflict(format!(
                "ritual `{ritual}` v{version} has no mana axis with sufficient headroom to tighten safely"
            )));
        };
        def.mana = suggested;
        let definition = serde_yaml::to_string(&def)
            .map_err(|e| RpcErr::storage(format!("cannot serialize tightened definition: {e}")))?;
        self.propose_ritual_as(
            json!({
                "definition": definition,
                "revises_version": version,
                "revises_hash": hash,
            }),
            None,
        )
    }

    /// Auto-draft and queue a `model_step_down` revision proposal that swaps `ritual`'s
    /// default model to a cheaper/local `target_model` while preserving every `abstain_if`
    /// and `hold` spillway. Routes through `propose_ritual_as` so it receives the full diff,
    /// historical proof/assay check, and owner approval gate.
    pub(super) fn transmutation_propose_step_down(
        self: &Arc<Self>,
        params: Value,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let StepDownReq {
            ritual,
            target_model,
            min_runs,
        } = decode(params)?;
        let min_runs = min_runs.unwrap_or(DEFAULT_MIN_RUNS);
        let who = principal::require_principal()?;
        self.authorize(&who, &principal::Act::Run { ritual: &ritual })?;

        let Some((version, hash, mut def)) = self.load_ritual(&ritual, None)? else {
            return Err(RpcErr::not_found(format!(
                "no ritual `{ritual}` in the grimoire"
            )));
        };
        let stats = self.observed_stats(&who, &ritual, version)?;
        if stats.eligible < min_runs {
            return Err(RpcErr::conflict(format!(
                "ritual `{ritual}` v{version} has only {} returned or held run(s); need at least {min_runs} to propose model step-down",
                stats.eligible
            )));
        }
        if def.model.as_deref() == Some(target_model.as_str()) {
            return Err(RpcErr::conflict(format!(
                "ritual `{ritual}` v{version} already targets model `{target_model}`"
            )));
        }
        def.model = Some(target_model);
        let definition = serde_yaml::to_string(&def)
            .map_err(|e| RpcErr::storage(format!("cannot serialize stepped-down definition: {e}")))?;
        self.propose_ritual_as(
            json!({
                "definition": definition,
                "revises_version": version,
                "revises_hash": hash,
            }),
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_home::Home;
    use super::*;

    #[test]
    fn detects_mana_tightening_and_crystallization_and_auto_drafts_proposal() {
        let home = Home::new("");
        home.inscribe_yaml(
            r#"
ritual: loose-classifier
model: mock/keyword
inputs: {text: string}
mana: {requests: 20, tokens: 10000}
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
"#,
        );
        for text in ["invoice #1", "invoice #1", "receipt #2"] {
            let r = home.run_to_end("loose-classifier", json!({"text": text}));
            assert_eq!(r["outcome"], "returned");
        }

        let scan = home.call("transmutation_candidates", json!({})).unwrap();
        let list = scan["candidates"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let c = &list[0];
        assert_eq!(c["ritual"], "loose-classifier");
        assert_eq!(c["outcomes"]["returned"], 3);
        assert_eq!(c["outcomes"]["failed"], 0);
        assert_eq!(c["paired_assay_verified"], false);
        let signals = c["signals"].as_array().unwrap();
        assert!(signals.contains(&json!("mana_tightening")));
        assert!(signals.contains(&json!("crystallization")));
        assert!(c["suggested_mana"]["requests"].as_u64().unwrap() < 20);
        assert!(c["suggested_mana"]["tokens"].as_u64().unwrap() < 10000);

        // Auto-draft a mana_tightening proposal and verify it passes telemetry proof!
        let drafted = home
            .call(
                "transmutation_propose_tightening",
                json!({"ritual": "loose-classifier"}),
            )
            .unwrap();
        assert_eq!(drafted["kind"], "mana_tightening");
        assert_eq!(
            drafted["proof_summary"]["would_exhaust_historical_runs"],
            false
        );

        // Owner accepts it as v2.
        let accepted = home
            .call("proposal_accept", json!({"id": drafted["id"]}))
            .unwrap();
        assert_eq!(accepted["version"], 2);
        assert_eq!(accepted["kind"], "mana_tightening");
    }

    #[test]
    fn familiar_only_sees_allowed_rituals_in_transmutation_candidates() {
        let home = Home::new("");
        home.inscribe_yaml(
            r#"
ritual: secret-loose
model: mock/keyword
inputs: {text: string}
mana: {requests: 20, tokens: 10000}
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
"#,
        );
        for _ in 0..3 {
            home.run_to_end("secret-loose", json!({"text": "invoice #1"}));
        }

        let fam_key = home.familiar_with_key("scout", &[]);

        let scan = home
            .signed_call(&fam_key, "transmutation_candidates", json!({}))
            .unwrap();
        assert_eq!(scan["candidates"], json!([]));

        let err = home
            .signed_call(
                &fam_key,
                "transmutation_candidates",
                json!({"ritual": "secret-loose"}),
            )
            .unwrap_err();
        assert_eq!(err.code, "not_found");
        assert!(err.message.contains("familiar `scout`"));
    }

    #[test]
    fn detects_model_step_down_and_auto_drafts_revision_proposal() {
        let home = Home::new("");
        home.inscribe_yaml(
            r#"
ritual: triage-tributary
model: mock/keyword
inputs: {text: string}
mana: {requests: 5, tokens: 2000}
steps:
  - id: ask
    model:
      name: mock/keyword
      prompt: "${inputs.text}"
      schema:
        type: object
        properties: {category: {type: string}}
        required: [category]
return:
  category: "${steps.ask.output.category}"
"#,
        );
        for text in ["invoice #1", "receipt #2", "newsletter #3"] {
            let r = home.run_to_end("triage-tributary", json!({"text": text}));
            assert_eq!(r["outcome"], "returned");
        }

        for outcome in ["failed", "invalid", "held", "abstained", "exhausted"] {
            let run = home.run_to_end("triage-tributary", json!({"text":outcome}));
            home.core
                .db
                .lock()
                .unwrap()
                .execute(
                    "UPDATE summons SET outcome=?1 WHERE id=?2",
                    params![outcome, run["id"].as_str().unwrap()],
                )
                .unwrap();
        }
        let scan = home
            .call("transmutation_candidates", json!({"ritual": "triage-tributary"}))
            .unwrap();
        let c = &scan["candidates"][0];
        let signals = c["signals"].as_array().unwrap();
        assert!(signals.contains(&json!("model_step_down")), "{c}");
        assert_eq!(c["model_step_down"]["ready"], true);
        assert_eq!(c["runs_sampled"], 8);
        assert_eq!(c["returned_or_held"], 4);
        assert_eq!(
            c["outcomes"],
            json!({
                "returned":3, "held":1, "failed":1, "invalid":1, "abstained":1, "exhausted":1
            })
        );
        assert_eq!(c["untouched_model_sites"][0]["step"], "ask");
        assert_eq!(c["model_step_down"]["current_model"], "mock/keyword");

        let drafted = home
            .call(
                "transmutation_propose_step_down",
                json!({"ritual": "triage-tributary", "target_model": "mock/echo"}),
            )
            .unwrap();
        assert!(drafted["id"].is_string(), "{drafted}");
        assert_eq!(drafted["proof_summary"]["outcomes"], c["outcomes"]);
        assert_eq!(drafted["proof_summary"]["paired_assay_verified"], false);

        let accepted = home
            .call("proposal_accept", json!({"id": drafted["id"]}))
            .unwrap();
        assert_eq!(accepted["version"], 2);

        // Verify v2 now targets `mock/echo`.
        let (_, _, v2_def) = home.core.load_ritual("triage-tributary", Some(2)).unwrap().unwrap();
        assert_eq!(v2_def.model.as_deref(), Some("mock/echo"));
    }
}

#[test]
fn nested_model_choices_survive_default_revision() {
    let mut def = ritual::parse_file(
        r#"
ritual: chooser
model: mock/keyword
steps:
  - if: "true"
    then:
      - id: named
        model: {name: mock/keyword, prompt: hi}
    else:
      - id: dynamic
        model: {one_of: [mock/keyword, mock/echo], choose: "${inputs.pick}", prompt: hi}
finally:
  - id: cleanup
    model: {name: mock/echo, prompt: done}
"#,
    )
    .unwrap();
    let sites = untouched_model_sites(&def);
    assert_eq!(sites.len(), 3);
    def.model = Some("mock/echo".into());
    assert_eq!(untouched_model_sites(&def), sites);
}
