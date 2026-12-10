//! Executable step variants. Source definitions remain unchanged for diagnostics and hashes.
use crate::ritual::{self, Expr, Kind, ModelStep, Step as RawStep, Verify};
use serde_json::Value;
use std::collections::BTreeMap;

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
    pub retry: u32,
    pub fallback: Vec<Step>,
}
#[derive(Clone, Debug)]
pub struct Model {
    pub id: Option<String>,
    pub model: ModelStep,
    pub retry: u32,
    pub fallback: Vec<Step>,
}
#[derive(Clone, Debug)]
pub struct Ritual {
    pub id: Option<String>,
    pub ritual: String,
    pub version: Option<u32>,
    pub hash: Option<String>,
    pub arguments: BTreeMap<String, Value>,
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
        ) -> Result<(), String> {
            let tokens = ancestor_tokens.into_iter().chain(def.mana.tokens).min();
            self.steps(&def.steps, def, tokens, prefix)?;
            self.steps(&def.finally, def, tokens, &format!("{prefix}finally/"))
        }

        fn steps(
            &mut self,
            steps: &[RawStep],
            def: &ritual::Ritual,
            tokens: Option<u64>,
            prefix: &str,
        ) -> Result<(), String> {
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
                    let (version, _, child) = (self.resolve)(name, step.version)
                        .ok_or_else(|| format!("step {at}: ritual `{name}` is not in the grimoire"))?;
                    self.ritual(&child, tokens, &format!("{at} > {name} v{version} / "))?;
                }
                for body in step.child_blocks() {
                    self.steps(body, def, tokens, &format!("{at}/"))?;
                }
            }
            Ok(())
        }
    }

    ModelSites { resolve, model_override, visit: &mut visit }.ritual(def, None, "")
}

pub fn compile(steps: &[RawStep]) -> Result<Vec<Step>, String> {
    steps.iter().map(Step::try_from).collect()
}
impl TryFrom<&RawStep> for Step {
    type Error = String;
    fn try_from(s: &RawStep) -> Result<Self, String> {
        let id = s.id.clone();
        Ok(match s.kind()? {
            Kind::Operation => Self::Operation(Operation {
                id,
                operation: s.operation.clone().expect("kind checked"),
                arguments: s.arguments.clone().unwrap_or_default(),
                verify: s.verify.clone(),
                hold: s.hold.clone(),
                unbound: s.unbound,
                open_target: s.open_target,
                petition_ttl: s.petition_ttl.as_deref()
                    .map(crate::util::parse_step_petition_ttl)
                    .transpose()
                    .map_err(|e| format!("petition_ttl: {e}"))?,
                retry: s.retry.unwrap_or(0),
                fallback: match &s.fallback {
                    Some(fb) => compile(fb)?,
                    None => Vec::new(),
                },
            }),
            Kind::Model => Self::Model(Model {
                id,
                model: s.model.clone().expect("kind checked"),
                retry: s.retry.unwrap_or(0),
                fallback: match &s.fallback {
                    Some(fb) => compile(fb)?,
                    None => Vec::new(),
                },
            }),
            Kind::Ritual => Self::Ritual(Ritual {
                id,
                ritual: s.ritual.clone().expect("kind checked"),
                version: s.version,
                hash: s.hash.clone(),
                arguments: s.arguments.clone().unwrap_or_default(),
            }),
            Kind::Each => {
                let raw = s.each.as_deref().expect("kind checked");
                let Some((lhs, rhs)) = raw.split_once(" in ") else {
                    return Err(format!("bad each `{raw}`"));
                };
                let variable = lhs.trim();
                let source = rhs.trim();
                if variable.is_empty() || variable.contains(char::is_whitespace) {
                    return Err(format!("bad each `{raw}`"));
                }
                let literal = if source.starts_with('[') {
                    let vals: Vec<Value> = serde_json::from_str(source)
                        .map_err(|e| format!("bad each `{raw}`: {e}"))?;
                    Some(vals)
                } else {
                    if source.contains(char::is_whitespace) {
                        return Err(format!("bad each `{raw}`"));
                    }
                    None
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
                Self::Each(Each {
                    id,
                    variable: variable.into(),
                    source: if literal.is_some() {
                        Vec::new()
                    } else {
                        source.split('.').map(str::to_string).collect()
                    },
                    literal,
                    steps: compile(s.steps.as_deref().unwrap_or_default())?,
                    keep_going: s.on_failure.as_deref() == Some("continue"),
                    keep: s.keep.clone(),
                    parallel,
                })
            }
            Kind::If => Self::If(Branch {
                id,
                condition_source: s.cond.clone().expect("kind checked"),
                condition: ritual::parse_expr(s.cond.as_deref().expect("kind checked"))?,
                then: compile(s.then.as_deref().unwrap_or_default())?,
                otherwise: compile(s.otherwise.as_deref().unwrap_or_default())?,
                unknown: s.unknown.as_deref().map(compile).transpose()?,
            }),
            Kind::Match => {
                let mut cases = BTreeMap::new();
                if let Some(raw_cases) = &s.cases {
                    for (k, branch) in raw_cases {
                        cases.insert(k.clone(), compile(branch)?);
                    }
                }
                Self::Match(MatchBranch {
                    id,
                    value_source: s.match_expr.clone().expect("kind checked"),
                    value: ritual::parse_expr(s.match_expr.as_deref().expect("kind checked"))?,
                    cases,
                    otherwise: compile(s.otherwise.as_deref().unwrap_or_default())?,
                })
            }
        })
    }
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
}
