//! Executable step variants. Source definitions remain unchanged for diagnostics and hashes.
use crate::ritual::{self, Expr, Kind, ModelStep, Step as RawStep, Verify};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Maximum nesting/recursion depth allowed while compiling steps or walking
/// reachable model sites across child rituals and control-flow blocks.
pub const MAX_PLAN_DEPTH: usize = 64;

fn is_valid_loop_var(name: &str) -> bool {
    if name.is_empty() || name.len() > 64 {
        return false;
    }
    if matches!(
        name,
        "inputs" | "steps" | "output" | "true" | "false" | "null" | "and" | "or" | "not" | "in"
    ) {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_valid_each_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 128
        && seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[derive(Clone, Debug)]
pub enum Step {
    Operation(Operation),
    Model(Model),
    Ritual(Ritual),
    Each(Each),
    If(Branch),
    Match(MatchBranch),
}
#[derive(Clone, Debug)]
pub struct Operation {
    pub id: Option<String>,
    pub operation: String,
    pub arguments: BTreeMap<String, Value>,
    pub verify: Option<Verify>,
    pub hold: Option<Value>,
    pub unbound: bool,
    pub open_target: bool,
    /// The step's own petition expiry in milliseconds, if set.
    pub petition_ttl: Option<u64>,
    /// The write's `efference-forecast/1` (unrendered), if any.
    pub forecast: Option<Value>,
    pub retry: u32,
    pub fallback: Vec<Step>,
    pub forbid_hearsay: bool,
}
#[derive(Clone, Debug)]
pub struct Model {
    pub id: Option<String>,
    pub model: ModelStep,
    pub retry: u32,
    pub fallback: Vec<Step>,
    pub forbid_hearsay: bool,
}
#[derive(Clone, Debug)]
pub struct Ritual {
    pub id: Option<String>,
    pub ritual: String,
    pub version: Option<u32>,
    pub hash: Option<String>,
    pub arguments: BTreeMap<String, Value>,
    pub forbid_hearsay: bool,
}
#[derive(Clone, Debug)]
pub struct Each {
    pub id: Option<String>,
    pub variable: String,
    pub source: Vec<String>,
    pub literal: Option<Vec<Value>>,
    pub steps: Vec<Step>,
    pub keep_going: bool,
    pub parallel: u32,
    /// When set, items keep only these steps' outputs.
    pub keep: Option<Vec<String>>,
}
#[derive(Clone, Debug)]
pub struct Branch {
    pub id: Option<String>,
    pub condition: Expr,
    pub condition_source: String,
    pub then: Vec<Step>,
    pub otherwise: Vec<Step>,
    /// Run when the condition is neither true nor false. `None` when the
    /// ritual gave no such branch: the frame then stops.
    pub unknown: Option<Vec<Step>>,
}
#[derive(Clone, Debug)]
pub struct MatchBranch {
    pub id: Option<String>,
    pub value: Expr,
    pub value_source: String,
    pub cases: BTreeMap<String, Vec<Step>>,
    pub otherwise: Vec<Step>,
}
impl Step {
    pub fn id(&self) -> Option<&String> {
        match self {
            Self::Operation(s) => s.id.as_ref(),
            Self::Model(s) => s.id.as_ref(),
            Self::Ritual(s) => s.id.as_ref(),
            Self::Each(s) => s.id.as_ref(),
            Self::If(s) => s.id.as_ref(),
            Self::Match(s) => s.id.as_ref(),
        }
    }
}
/// Resolve an unrouted step's model using the same precedence at admission and execution.
pub fn fixed_model<'a>(
    step: &'a ModelStep,
    def: &'a ritual::Ritual,
    model_override: Option<&'a str>,
) -> Option<&'a str> {
    step.name
        .as_deref()
        .or(model_override)
        .or(def.model.as_deref())
}

pub fn effective_settings(
    step: &ModelStep,
    def: &ritual::Ritual,
    settings_override: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let mut settings = def.settings.clone();
    settings.extend(settings_override.clone());
    settings.extend(step.settings.clone());
    settings
}

/// Check settings and schema compatibility at every reachable model site.
pub fn validate_model_settings(
    def: &ritual::Ritual,
    resolve: ritual::Resolver<'_>,
    model_override: Option<&str>,
    settings_override: &BTreeMap<String, Value>,
) -> Result<(), String> {
    visit_model_sites(def, resolve, model_override, |at, def, step, model, _| {
        let settings = effective_settings(step, def, settings_override);
        crate::backend::validate_model_settings(model, &settings, step.schema.as_ref())
            .map_err(|e| format!("step {at}, model `{model}`: {e}"))
    })
}

pub fn preview_generation_caps(
    def: &ritual::Ritual,
    resolve: ritual::Resolver<'_>,
    cfg: &crate::util::Config,
    model_override: Option<&str>,
    settings_override: &BTreeMap<String, Value>,
) -> Result<Vec<Value>, String> {
    let mut caps = Vec::new();
    visit_model_sites(def, resolve, model_override, |at, def, step, model, tokens| {
        let settings = effective_settings(step, def, settings_override);
        let cap = crate::backend::model_generation_cap(cfg, model, &settings, tokens)
            .map_err(|e| format!("step {at}, model `{model}`: {e}"))?;
        caps.push(serde_json::json!({
            "step": at,
            "model": model,
            "generation_cap": cap.map(|cap| cap.tokens),
            "generation_cap_source": cap.map(|cap| cap.source),
        }));
        Ok(())
    })?;
    Ok(caps)
}

pub fn preview_context_windows(
    def: &ritual::Ritual,
    resolve: ritual::Resolver<'_>,
    cfg: &crate::util::Config,
    model_override: Option<&str>,
    settings_override: &BTreeMap<String, Value>,
) -> Result<Vec<Value>, String> {
    let mut windows = Vec::new();
    visit_model_sites(def, resolve, model_override, |at, def, step, model, _| {
        let settings = effective_settings(step, def, settings_override);
        let window = crate::backend::resolve_context_window(
            cfg,
            model,
            &settings,
            true,
            Some(std::time::Duration::from_secs(2)),
        );
        windows.push(serde_json::json!({
            "step": at,
            "model": model,
            "context_window": window.map(|w| w.tokens),
            "context_window_source": window.map(|w| w.source),
        }));
        Ok(())
    })?;
    Ok(windows)
}

pub fn preview_attunement(
    def: &ritual::Ritual,
    resolve: ritual::Resolver<'_>,
    cfg: &crate::util::Config,
    model_override: Option<&str>,
    settings_override: &BTreeMap<String, Value>,
) -> Result<Vec<Value>, String> {
    let mut sites = Vec::new();
    visit_model_sites(def, resolve, model_override, |at, def, step, model, _| {
        let (provider, label) = crate::backend::split_model(model)
            .map_err(|e| format!("step {at}: {e}"))?;
        let attunement = cfg.providers.get(provider).and_then(|p| p.resolved_attunement(label));
        let settings = effective_settings(step, def, settings_override);
        let problems: Vec<_> = crate::backend::attunement_seed_warning(provider, attunement, &settings)
            .into_iter().collect();
        sites.push(serde_json::json!({
            "step": at,
            "model": model,
            "attunement": crate::backend::attunement_evidence(attunement),
            "problems": problems,
        }));
        Ok(())
    })?;
    Ok(sites)
}

fn visit_model_sites(
    def: &ritual::Ritual,
    resolve: ritual::Resolver<'_>,
    model_override: Option<&str>,
    mut visit: impl FnMut(&str, &ritual::Ritual, &ModelStep, &str, Option<u64>) -> Result<(), String>,
) -> Result<(), String> {
    struct ModelSites<'a, F> {
        resolve: ritual::Resolver<'a>,
        model_override: Option<&'a str>,
        visit: F,
        visiting: BTreeSet<String>,
    }

    impl<F> ModelSites<'_, F>
    where
        F: FnMut(&str, &ritual::Ritual, &ModelStep, &str, Option<u64>) -> Result<(), String>,
    {
        fn ritual(
            &mut self,
            def: &ritual::Ritual,
            ancestor_tokens: Option<u64>,
            prefix: &str,
            depth: usize,
        ) -> Result<(), String> {
            if depth > MAX_PLAN_DEPTH {
                return Err(format!(
                    "ritual nesting exceeds maximum depth of {MAX_PLAN_DEPTH}"
                ));
            }
            if !self.visiting.insert(def.ritual.clone()) {
                return Err(format!(
                    "ritual cycle detected involving `{}`",
                    def.ritual
                ));
            }
            let tokens = ancestor_tokens.into_iter().chain(def.mana.tokens).min();
            let res = self
                .steps(&def.steps, def, tokens, prefix, depth + 1)
                .and_then(|()| {
                    self.steps(
                        &def.finally,
                        def,
                        tokens,
                        &format!("{prefix}finally/"),
                        depth + 1,
                    )
                });
            self.visiting.remove(&def.ritual);
            res
        }

        fn steps(
            &mut self,
            steps: &[RawStep],
            def: &ritual::Ritual,
            tokens: Option<u64>,
            prefix: &str,
            depth: usize,
        ) -> Result<(), String> {
            if depth > MAX_PLAN_DEPTH {
                return Err(format!(
                    "step nesting exceeds maximum depth of {MAX_PLAN_DEPTH}"
                ));
            }
            for (index, step) in steps.iter().enumerate() {
                let at = match step.id.as_deref() {
                    Some(id) => format!("{prefix}{id}"),
                    None => format!("{prefix}#{}", index + 1),
                };
                if let Some(model_step) = &step.model {
                    if let Some(models) = &model_step.one_of {
                        for model in models {
                            (self.visit)(&at, def, model_step, model, tokens)?;
                        }
                    } else if let Some(model) = fixed_model(model_step, def, self.model_override) {
                        (self.visit)(&at, def, model_step, model, tokens)?;
                    }
                }
                if let Some(name) = &step.ritual {
                    let (version, resolved_hash, child) = (self.resolve)(name, step.version)
                        .ok_or_else(|| format!("step {at}: ritual `{name}` is not in the grimoire"))?;
                    if let Some(expected_hash) = step.hash.as_deref() {
                        if expected_hash != resolved_hash {
                            return Err(format!(
                                "step {at}: ritual `{name}` v{version} hash mismatch: expected `{expected_hash}`, got `{resolved_hash}`"
                            ));
                        }
                    }
                    self.ritual(
                        &child,
                        tokens,
                        &format!("{at} > {name} v{version} / "),
                        depth + 1,
                    )?;
                }
                for body in step.child_blocks() {
                    self.steps(body, def, tokens, &format!("{at}/"), depth + 1)?;
                }
            }
            Ok(())
        }
    }

    ModelSites {
        resolve,
        model_override,
        visit: &mut visit,
        visiting: BTreeSet::new(),
    }
    .ritual(def, None, "", 0)
}

pub fn compile(steps: &[RawStep]) -> Result<Vec<Step>, String> {
    compile_depth(steps, 0)
}

fn compile_depth(steps: &[RawStep], depth: usize) -> Result<Vec<Step>, String> {
    if depth > MAX_PLAN_DEPTH {
        return Err(format!(
            "step nesting exceeds maximum depth of {MAX_PLAN_DEPTH}"
        ));
    }
    steps
        .iter()
        .map(|s| step_try_from_depth(s, depth))
        .collect()
}

impl TryFrom<&RawStep> for Step {
    type Error = String;
    fn try_from(s: &RawStep) -> Result<Self, String> {
        step_try_from_depth(s, 0)
    }
}

fn step_try_from_depth(s: &RawStep, depth: usize) -> Result<Step, String> {
    if depth > MAX_PLAN_DEPTH {
        return Err(format!(
            "step nesting exceeds maximum depth of {MAX_PLAN_DEPTH}"
        ));
    }
    let id = s.id.clone();
    Ok(match s.kind()? {
        Kind::Operation => Step::Operation(Operation {
            id,
            operation: s.operation.clone().expect("kind checked"),
            arguments: s.arguments.clone().unwrap_or_default(),
            verify: s.verify.clone(),
            hold: s.hold.clone(),
            unbound: s.unbound,
            open_target: s.open_target,
            petition_ttl: s
                .petition_ttl
                .as_deref()
                .map(crate::util::parse_step_petition_ttl)
                .transpose()
                .map_err(|e| format!("petition_ttl: {e}"))?,
            forecast: s.forecast.clone(),
            retry: s.retry.unwrap_or(0),
            fallback: match &s.fallback {
                Some(fb) => compile_depth(fb, depth + 1)?,
                None => Vec::new(),
            },
            forbid_hearsay: s.forbid_hearsay,
        }),
        Kind::Model => Step::Model(Model {
            id,
            model: s.model.clone().expect("kind checked"),
            retry: s.retry.unwrap_or(0),
            fallback: match &s.fallback {
                Some(fb) => compile_depth(fb, depth + 1)?,
                None => Vec::new(),
            },
            forbid_hearsay: s.forbid_hearsay,
        }),
        Kind::Ritual => Step::Ritual(Ritual {
            id,
            ritual: s.ritual.clone().expect("kind checked"),
            version: s.version,
            hash: s.hash.clone(),
            arguments: s.arguments.clone().unwrap_or_default(),
            forbid_hearsay: s.forbid_hearsay,
        }),
        Kind::Each => {
            let raw = s.each.as_deref().expect("kind checked");
            let Some((lhs, rhs)) = raw.split_once(" in ") else {
                return Err(format!("bad each `{raw}`"));
            };
            let variable = lhs.trim();
            let source = rhs.trim();
            if !is_valid_loop_var(variable) {
                return Err(format!("bad each variable `{variable}` in `{raw}`"));
            }
            let literal = if source.starts_with('[') {
                let vals: Vec<Value> = serde_json::from_str(source)
                    .map_err(|e| format!("bad each `{raw}`: {e}"))?;
                Some(vals)
            } else {
                if source.is_empty() || source.contains(char::is_whitespace) {
                    return Err(format!("bad each `{raw}`"));
                }
                None
            };
            let source_parts = if literal.is_some() {
                Vec::new()
            } else {
                let parts: Vec<String> = source.split('.').map(str::to_string).collect();
                if parts.is_empty() || parts.iter().any(|seg| !is_valid_each_segment(seg)) {
                    return Err(format!("bad each source path `{source}` in `{raw}`"));
                }
                parts
            };
            let parallel = s.parallel.unwrap_or(1);
            if parallel == 0 {
                return Err("parallel must be at least 1".into());
            }
            if s.on_failure
                .as_deref()
                .is_some_and(|p| !matches!(p, "stop" | "continue"))
            {
                return Err("on_failure must be stop or continue".into());
            }
            Step::Each(Each {
                id,
                variable: variable.into(),
                source: source_parts,
                literal,
                steps: compile_depth(s.steps.as_deref().unwrap_or_default(), depth + 1)?,
                keep_going: s.on_failure.as_deref() == Some("continue"),
                keep: s.keep.clone(),
                parallel,
            })
        }
        Kind::If => Step::If(Branch {
            id,
            condition_source: s.cond.clone().expect("kind checked"),
            condition: ritual::parse_expr(s.cond.as_deref().expect("kind checked"))?,
            then: compile_depth(s.then.as_deref().unwrap_or_default(), depth + 1)?,
            otherwise: compile_depth(s.otherwise.as_deref().unwrap_or_default(), depth + 1)?,
            unknown: s
                .unknown
                .as_deref()
                .map(|u| compile_depth(u, depth + 1))
                .transpose()?,
        }),
        Kind::Match => {
            let mut cases = BTreeMap::new();
            if let Some(raw_cases) = &s.cases {
                for (k, branch) in raw_cases {
                    cases.insert(k.clone(), compile_depth(branch, depth + 1)?);
                }
            }
            Step::Match(MatchBranch {
                id,
                value_source: s.match_expr.clone().expect("kind checked"),
                value: ritual::parse_expr(s.match_expr.as_deref().expect("kind checked"))?,
                cases,
                otherwise: compile_depth(s.otherwise.as_deref().unwrap_or_default(), depth + 1)?,
            })
        }
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compilation_preserves_source_and_rejects_mixed_kinds() {
        let source =
            ritual::parse_file(include_str!("../../../tests/fixtures/rituals/total-receipt.yaml")).unwrap();
        let before = ritual::canonical_json(&source);
        let hash = ritual::content_hash(&source);
        assert!(matches!(
            &compile(&source.steps).unwrap()[0],
            Step::Operation(_)
        ));
        assert_eq!(before, ritual::canonical_json(&source));
        assert_eq!(hash, ritual::content_hash(&source));
        let bad: RawStep = serde_json::from_value(
            serde_json::json!({"operation":"data.count","model":{"prompt":"x"}}),
        )
        .unwrap();
        assert!(Step::try_from(&bad).unwrap_err().contains("only one"));
    }

    #[test]
    fn bb_r19_0004_visit_model_sites_rejects_cycles_and_hash_mismatch() {
        let a: ritual::Ritual = serde_json::from_value(serde_json::json!({
            "ritual": "ritual-a",
            "steps": [{"id": "call_b", "ritual": "ritual-b"}]
        }))
        .unwrap();
        let b: ritual::Ritual = serde_json::from_value(serde_json::json!({
            "ritual": "ritual-b",
            "steps": [{"id": "call_a", "ritual": "ritual-a"}]
        }))
        .unwrap();
        let resolve = |name: &str, _ver: Option<u32>| -> Option<(u32, String, ritual::Ritual)> {
            match name {
                "ritual-a" => Some((1, "hash-a".into(), a.clone())),
                "ritual-b" => Some((1, "hash-b".into(), b.clone())),
                _ => None,
            }
        };
        let err = visit_model_sites(&a, &resolve, None, |_, _, _, _, _| Ok(())).unwrap_err();
        assert!(
            err.contains("cycle"),
            "expected ritual cycle error, got: {err}"
        );

        let pinned: ritual::Ritual = serde_json::from_value(serde_json::json!({
            "ritual": "caller",
            "steps": [{"id": "call_leaf", "ritual": "leaf", "hash": "expected-hash"}]
        }))
        .unwrap();
        let leaf: ritual::Ritual = serde_json::from_value(serde_json::json!({
            "ritual": "leaf",
            "steps": []
        }))
        .unwrap();
        let resolve_leaf = |name: &str, _ver: Option<u32>| -> Option<(u32, String, ritual::Ritual)> {
            if name == "leaf" {
                Some((1, "different-hash".into(), leaf.clone()))
            } else {
                None
            }
        };
        let err =
            visit_model_sites(&pinned, &resolve_leaf, None, |_, _, _, _, _| Ok(())).unwrap_err();
        assert!(
            err.contains("hash mismatch"),
            "expected hash mismatch error, got: {err}"
        );
    }

    #[test]
    fn bb_r19_0004_compile_enforces_depth_cap_and_validates_each() {
        let mut step: RawStep =
            serde_json::from_value(serde_json::json!({"if": "true", "then": []})).unwrap();
        for _ in 0..(MAX_PLAN_DEPTH + 5) {
            step = RawStep {
                cond: Some("true".into()),
                then: Some(vec![step]),
                ..serde_json::from_value(serde_json::json!({})).unwrap()
            };
        }
        let err = Step::try_from(&step).unwrap_err();
        assert!(
            err.contains("maximum depth"),
            "expected maximum depth error, got: {err}"
        );

        for bad_each in [
            "steps in inputs.items",
            "inputs in inputs.items",
            "123 in inputs.items",
            "x in a..b",
            "x in .a",
            "x in a.",
        ] {
            let raw: RawStep = serde_json::from_value(serde_json::json!({
                "each": bad_each,
                "steps": []
            }))
            .unwrap();
            assert!(
                Step::try_from(&raw).is_err(),
                "expected invalid each `{bad_each}` to be rejected"
            );
        }
    }

    #[test]
    fn whet_r31_each_parallel_and_on_failure_continue_boundaries() {
        // Kills foil-summonr-a4bee512 (L334/L446: if parallel == 0 -> if parallel != 0)
        // Kills foil-summonr-d7c8caaf (L353/L461: keep_going: s.on_failure.as_deref() == Some("continue") -> !=)
        let ok_continue: RawStep = serde_json::from_value(serde_json::json!({
            "each": "item in inputs.items",
            "parallel": 1,
            "on_failure": "continue",
            "steps": []
        }))
        .unwrap();
        match Step::try_from(&ok_continue).expect("parallel=1 with on_failure=continue must compile")
        {
            Step::Each(e) => {
                assert_eq!(e.parallel, 1);
                assert!(e.keep_going);
            }
            other => panic!("expected Step::Each, got {other:?}"),
        }

        let ok_stop: RawStep = serde_json::from_value(serde_json::json!({
            "each": "item in inputs.items",
            "on_failure": "stop",
            "steps": []
        }))
        .unwrap();
        match Step::try_from(&ok_stop).expect("default parallel with on_failure=stop must compile") {
            Step::Each(e) => assert!(!e.keep_going),
            other => panic!("expected Step::Each, got {other:?}"),
        }

        let zero_parallel: RawStep = serde_json::from_value(serde_json::json!({
            "each": "item in inputs.items",
            "parallel": 0,
            "steps": []
        }))
        .unwrap();
        let err = Step::try_from(&zero_parallel).unwrap_err();
        assert!(err.contains("parallel must be at least 1"), "{err}");
    }

    #[test]
    fn whet_r33_loop_var_each_segment_and_model_sites_depth_boundaries() {
        // Kills foil-summonr-6f4eadca (L11: name.len() > 64 -> >= 64)
        let exact_64 = "a".repeat(64);
        assert!(is_valid_loop_var(&exact_64));
        assert!(!is_valid_loop_var(&"a".repeat(65)));

        // Kills foil-summonr-308f99b7 (L25: c == '_' -> c != '_')
        assert!(!is_valid_loop_var("a-b"));
        assert!(is_valid_loop_var("a_b1"));

        // Kills foil-summonr-2b5f035a (L30: seg.len() <= 128 -> < 128)
        let exact_128 = "a".repeat(128);
        assert!(is_valid_each_segment(&exact_128));
        assert!(!is_valid_each_segment(&"a".repeat(129)));

        // Kills foil-summonr-8069231b (L33: c == '_' -> c != '_')
        assert!(!is_valid_each_segment("a!b"));
        assert!(is_valid_each_segment("a_b-1"));

        // Kills foil-summonr-d84c7e2d (L258: depth > MAX_PLAN_DEPTH -> >= MAX_PLAN_DEPTH)
        // Build a 32-ritual cycle r0 -> r1 -> ... -> r31 -> r0 so r0 is re-entered at depth == 64.
        // At depth == MAX_PLAN_DEPTH, ritual() must still run cycle detection rather than
        // failing early with "ritual nesting exceeds maximum depth".
        let n = MAX_PLAN_DEPTH / 2;
        let rituals: Vec<ritual::Ritual> = (0..n)
            .map(|i| {
                let next = format!("r{}", (i + 1) % n);
                serde_json::from_value(serde_json::json!({
                    "ritual": format!("r{i}"),
                    "steps": [{"id": "call", "ritual": next}]
                }))
                .unwrap()
            })
            .collect();
        let resolve = |name: &str, _ver: Option<u32>| -> Option<(u32, String, ritual::Ritual)> {
            rituals
                .iter()
                .find(|r| r.ritual == name)
                .map(|r| (1, "h".into(), r.clone()))
        };
        let err =
            visit_model_sites(&rituals[0], &resolve, None, |_, _, _, _, _| Ok(())).unwrap_err();
        assert!(
            err.contains("ritual cycle detected"),
            "expected cycle error at exact MAX_PLAN_DEPTH, got: {err}"
        );
    }

    #[test]
    fn whet_r36_visit_model_sites_steps_and_finally_depth_boundaries() {
        let nested_ifs = |levels: usize| -> Value {
            let mut body = serde_json::json!([]);
            for _ in 0..levels {
                body = serde_json::json!([{"if": "true", "then": body}]);
            }
            body
        };
        let empty_resolve = |_: &str, _: Option<u32>| None;

        // Kills foil-summonr-093fc954 (L293: steps depth > MAX_PLAN_DEPTH -> >=)
        // MAX_PLAN_DEPTH - 1 nested `if` blocks reach steps() at depth == MAX_PLAN_DEPTH.
        let exact_ok: ritual::Ritual = serde_json::from_value(serde_json::json!({
            "ritual": "exact_ok",
            "steps": nested_ifs(MAX_PLAN_DEPTH - 1)
        }))
        .unwrap();
        assert!(
            visit_model_sites(&exact_ok, &empty_resolve, None, |_, _, _, _, _| Ok(())).is_ok(),
            "steps at exact MAX_PLAN_DEPTH must succeed"
        );

        // Kills foil-summonr-0cf56eaa (L271: ritual->steps depth + 1 -> depth + 0)
        // MAX_PLAN_DEPTH nested `if` blocks reach steps() at depth == MAX_PLAN_DEPTH + 1.
        let steps_over: ritual::Ritual = serde_json::from_value(serde_json::json!({
            "ritual": "steps_over",
            "steps": nested_ifs(MAX_PLAN_DEPTH)
        }))
        .unwrap();
        assert!(
            visit_model_sites(&steps_over, &empty_resolve, None, |_, _, _, _, _| Ok(())).is_err(),
            "steps exceeding MAX_PLAN_DEPTH must fail"
        );

        // Kills foil-summonr-980b1333 (L278: ritual->finally depth + 1 -> depth + 0)
        let finally_over: ritual::Ritual = serde_json::from_value(serde_json::json!({
            "ritual": "finally_over",
            "steps": [],
            "finally": nested_ifs(MAX_PLAN_DEPTH)
        }))
        .unwrap();
        assert!(
            visit_model_sites(&finally_over, &empty_resolve, None, |_, _, _, _, _| Ok(())).is_err(),
            "finally steps exceeding MAX_PLAN_DEPTH must fail"
        );
    }
}
