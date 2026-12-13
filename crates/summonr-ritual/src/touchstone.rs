//! Touchstones: saved rituals that compute a case's expected result with no
//! model and no effects, so expectations are derived rather than labelled.
use crate::ritual::{Effect, InputDecl, Ritual, Step};
use serde_json::Value;

/// What a touchstone said a case should produce.
#[derive(Debug, Clone, PartialEq)]
pub enum Expected {
    Value(Value),
    /// The touchstone itself did not return. Never evidence against the
    /// ritual under test.
    TouchstoneError(String),
}

fn check_steps_pure(name: &str, steps: &[Step]) -> Result<(), String> {
    for step in steps {
        let label = step.id.as_deref().unwrap_or("<unnamed>");
        if step.model.is_some() {
            return Err(format!(
                "touchstone `{name}` has a model step ({label}); a touchstone computes, it does not judge"
            ));
        }
        if step.unbound {
            return Err(format!(
                "touchstone `{name}` step `{label}` is marked `unbound`; touchstones must be pure and bound"
            ));
        }
        if step.open_target {
            return Err(format!(
                "touchstone `{name}` step `{label}` is marked `open_target`; touchstones must not have open targets"
            ));
        }
        if step.hold.is_some() {
            return Err(format!(
                "touchstone `{name}` step `{label}` declares `hold`; touchstones cannot hold actions"
            ));
        }
        if step.verify.is_some() {
            return Err(format!(
                "touchstone `{name}` step `{label}` declares `verify`; touchstones cannot observe external state"
            ));
        }
        if let Some(op) = &step.operation {
            if !op.starts_with("data.") {
                return Err(format!(
                    "touchstone `{name}` uses `{op}` in step `{label}`; only pure `data.*` operations are allowed"
                ));
            }
        }
        if let Some(body) = &step.steps {
            check_steps_pure(name, body)?;
        }
        if let Some(then) = &step.then {
            check_steps_pure(name, then)?;
        }
        if let Some(otherwise) = &step.otherwise {
            check_steps_pure(name, otherwise)?;
        }
        if let Some(unknown) = &step.unknown {
            check_steps_pure(name, unknown)?;
        }
        if let Some(fallback) = &step.fallback {
            check_steps_pure(name, fallback)?;
        }
        if let Some(cases) = &step.cases {
            for branch in cases.values() {
                check_steps_pure(name, branch)?;
            }
        }
    }
    Ok(())
}

fn check_input_compat(
    touchstone_name: &str,
    candidate_name: &str,
    input: &str,
    t: &InputDecl,
    decl: &InputDecl,
) -> Result<(), String> {
    if t.ty != decl.ty {
        return Err(format!(
            "touchstone `{touchstone_name}` input `{input}` is {}, but `{candidate_name}` declares it {}",
            t.ty, decl.ty
        ));
    }
    if t.schema != decl.schema {
        return Err(format!(
            "touchstone `{touchstone_name}` input `{input}` schema does not match `{candidate_name}`"
        ));
    }
    if t.default != decl.default {
        if decl.default.is_some() && t.default.is_none() {
            return Err(format!(
                "touchstone `{touchstone_name}` requires input `{input}`, but `{candidate_name}` provides a default"
            ));
        }
        return Err(format!(
            "touchstone `{touchstone_name}` input `{input}` default does not match `{candidate_name}`"
        ));
    }
    if t.user_only != decl.user_only {
        return Err(format!(
            "touchstone `{touchstone_name}` input `{input}` user_only={} does not match `{candidate_name}` (user_only={})",
            t.user_only, decl.user_only
        ));
    }
    if let Some(t_min) = t.min {
        if decl.min.is_none_or(|d_min| t_min > d_min) {
            return Err(format!(
                "touchstone `{touchstone_name}` input `{input}` has a stricter `min` ({t_min}) than `{candidate_name}`"
            ));
        }
    }
    if let Some(t_max) = t.max {
        if decl.max.is_none_or(|d_max| t_max < d_max) {
            return Err(format!(
                "touchstone `{touchstone_name}` input `{input}` has a stricter `max` ({t_max}) than `{candidate_name}`"
            ));
        }
    }
    if let Some(t_opts) = &t.options {
        let compatible = decl
            .options
            .as_ref()
            .is_some_and(|d_opts| d_opts.iter().all(|v| t_opts.contains(v)));
        if !compatible {
            return Err(format!(
                "touchstone `{touchstone_name}` input `{input}` has a stricter `enum` constraint than `{candidate_name}`"
            ));
        }
    }
    Ok(())
}

/// A touchstone must be fully deterministic and accept exactly the inputs of
/// the ritual it judges. `effects` are the touchstone's validated effects,
/// children included.
pub fn eligible(touchstone: &Ritual, effects: &[Effect], candidate: &Ritual) -> Result<(), String> {
    let name = &touchstone.ritual;
    if touchstone.mana.requests != Some(0) {
        return Err(format!(
            "touchstone `{name}` must declare `mana: {{requests: 0}}` so it can never call a model"
        ));
    }
    if let Some(req) = touchstone.requires.iter().find(|r| r.reagent != "data") {
        return Err(format!(
            "touchstone `{name}` requires `{}.{}`; only pure `data` operations are allowed",
            req.reagent, req.action
        ));
    }
    if let Some(reagent) = touchstone.reagents.keys().find(|r| r.as_str() != "data") {
        return Err(format!(
            "touchstone `{name}` declares reagent `{reagent}`; only pure `data` operations are allowed"
        ));
    }
    check_steps_pure(name, &touchstone.steps)?;
    check_steps_pure(name, &touchstone.finally)?;
    if let Some(e) = effects.iter().find(|e| e.kind == "model") {
        return Err(format!(
            "touchstone `{name}` has a model step ({}); a touchstone computes, it does not judge",
            e.step
        ));
    }
    if let Some(e) = effects.iter().find(|e| e.effect != "pure") {
        return Err(format!(
            "touchstone `{name}` uses `{}` ({}); only pure `data` operations are allowed",
            e.what, e.effect
        ));
    }
    if let Some(e) = effects.iter().find(|e| e.determinism != "deterministic") {
        return Err(format!(
            "touchstone `{name}` uses `{}` (determinism `{}`); only deterministic operations are allowed",
            e.what, e.determinism
        ));
    }
    if let Some(e) = effects.iter().find(|e| e.unbound) {
        return Err(format!(
            "touchstone `{name}` step `{}` is marked `unbound`; touchstones must be pure and bound",
            e.step
        ));
    }
    if let Some(e) = effects.iter().find(|e| e.open_target) {
        return Err(format!(
            "touchstone `{name}` step `{}` is marked `open_target`; touchstones must not have open targets",
            e.step
        ));
    }
    for (input, decl) in &candidate.inputs {
        match touchstone.inputs.get(input) {
            None => return Err(format!("touchstone `{name}` does not take input `{input}` of `{}`", candidate.ritual)),
            Some(t) => check_input_compat(name, &candidate.ritual, input, t, decl)?,
        }
    }
    if let Some(extra) = touchstone.inputs.keys().find(|k| !candidate.inputs.contains_key(*k)) {
        return Err(format!(
            "touchstone `{name}` takes input `{extra}`, which `{}` does not",
            candidate.ritual
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn def(v: Value) -> Ritual {
        serde_json::from_value(v).unwrap()
    }
    fn pure_effect() -> Effect {
        Effect { step: "s".into(), kind: "operation".into(), what: "data.parse_json".into(), effect: "pure".into(), determinism: "deterministic".into(), unbound: false, open_target: false, notes: vec![] }
    }
    fn candidate() -> Ritual {
        def(json!({"ritual":"c","model":"mock/a","inputs":{"form":{"type":"string"}},"steps":[{"id":"m","model":{"prompt":"p"}}]}))
    }

    #[test]
    fn touchstone_must_be_pure() {
        let t = def(json!({"ritual":"t","model":"mock/a","inputs":{"form":{"type":"string"}},"mana":{"requests":0},"steps":[{"id":"m","model":{"prompt":"p"}}]}));
        let model = Effect { kind: "model".into(), effect: "read".into(), determinism: "probabilistic".into(), ..pure_effect() };
        let err = eligible(&t, &[model], &candidate()).unwrap_err();
        assert!(err.contains("model"), "{err}");
    }

    #[test]
    fn touchstone_must_declare_zero_requests() {
        let t = def(json!({"ritual":"t","inputs":{"form":{"type":"string"}},"steps":[]}));
        let err = eligible(&t, &[pure_effect()], &candidate()).unwrap_err();
        assert!(err.contains("requests: 0"), "{err}");
    }

    #[test]
    fn touchstone_must_not_write() {
        let t = def(json!({"ritual":"t","inputs":{"form":{"type":"string"}},"mana":{"requests":0},"steps":[]}));
        let write = Effect { what: "mail.move".into(), effect: "write".into(), ..pure_effect() };
        let err = eligible(&t, &[write], &candidate()).unwrap_err();
        assert!(err.contains("mail.move"), "{err}");
    }

    #[test]
    fn touchstone_inputs_must_match() {
        let t = def(json!({"ritual":"t","inputs":{"form":{"type":"integer"}},"mana":{"requests":0},"steps":[]}));
        let err = eligible(&t, &[pure_effect()], &candidate()).unwrap_err();
        assert!(err.contains("`form`"), "{err}");
        let t = def(json!({"ritual":"t","inputs":{},"mana":{"requests":0},"steps":[]}));
        assert!(eligible(&t, &[], &candidate()).unwrap_err().contains("`form`"));
    }

    #[test]
    fn eligible_touchstone_passes() {
        let t = def(json!({"ritual":"t","inputs":{"form":{"type":"string"}},"mana":{"requests":0},"steps":[]}));
        assert_eq!(eligible(&t, &[pure_effect()], &candidate()), Ok(()));
    }

    #[test]
    fn r25_0006_rejects_nondeterministic_or_unbound_or_open_target_pure_effects() {
        let t = def(json!({"ritual":"t","inputs":{"form":{"type":"string"}},"mana":{"requests":0},"steps":[]}));
        let nondet = Effect { determinism: "probabilistic".into(), ..pure_effect() };
        let err = eligible(&t, &[nondet], &candidate()).unwrap_err();
        assert!(err.contains("deterministic"), "{err}");

        let unbound = Effect { unbound: true, ..pure_effect() };
        let err = eligible(&t, &[unbound], &candidate()).unwrap_err();
        assert!(err.contains("unbound"), "{err}");

        let open = Effect { open_target: true, ..pure_effect() };
        let err = eligible(&t, &[open], &candidate()).unwrap_err();
        assert!(err.contains("open_target"), "{err}");
    }

    #[test]
    fn r25_0006_rejects_impure_steps_and_requires_even_when_effects_empty() {
        let with_model = def(json!({
            "ritual":"t",
            "inputs":{"form":{"type":"string"}},
            "mana":{"requests":0},
            "steps":[{"id":"m","model":{"prompt":"p"}}]
        }));
        assert!(eligible(&with_model, &[], &candidate()).unwrap_err().contains("model"));

        let with_write_op = def(json!({
            "ritual":"t",
            "inputs":{"form":{"type":"string"}},
            "mana":{"requests":0},
            "steps":[{"id":"w","operation":"file.write","arguments":{}}]
        }));
        assert!(eligible(&with_write_op, &[], &candidate()).unwrap_err().contains("file.write"));

        let with_finally_op = def(json!({
            "ritual":"t",
            "inputs":{"form":{"type":"string"}},
            "mana":{"requests":0},
            "steps":[],
            "finally":[{"id":"f","operation":"cmd.run","arguments":{}}]
        }));
        assert!(eligible(&with_finally_op, &[], &candidate()).unwrap_err().contains("cmd.run"));

        let with_requires = def(json!({
            "ritual":"t",
            "inputs":{"form":{"type":"string"}},
            "mana":{"requests":0},
            "requires":[{"reagent":"mail","action":"move"}],
            "steps":[]
        }));
        assert!(eligible(&with_requires, &[], &candidate()).unwrap_err().contains("mail.move"));

        let with_open_step = def(json!({
            "ritual":"t",
            "inputs":{"form":{"type":"string"}},
            "mana":{"requests":0},
            "steps":[{"id":"s","operation":"data.trim","open_target":true,"arguments":{}}]
        }));
        assert!(eligible(&with_open_step, &[], &candidate()).unwrap_err().contains("open_target"));
    }

    #[test]
    fn r25_0006_rejects_incompatible_input_schema_default_user_only_and_bounds() {
        let cand_obj = def(json!({
            "ritual":"c",
            "model":"mock/a",
            "inputs":{"payload":{"type":"object","schema":{"type":"object","properties":{"a":{"type":"string"}}}}},
            "steps":[{"id":"m","model":{"prompt":"p"}}]
        }));
        let stricter_schema = def(json!({
            "ritual":"t",
            "inputs":{"payload":{"type":"object","schema":{"type":"object","required":["a"],"properties":{"a":{"type":"string"}}}}},
            "mana":{"requests":0},
            "steps":[]
        }));
        assert!(eligible(&stricter_schema, &[pure_effect()], &cand_obj).unwrap_err().contains("schema"));

        let cand_default = def(json!({
            "ritual":"c",
            "model":"mock/a",
            "inputs":{"form":{"type":"string","default":"hello"}},
            "steps":[{"id":"m","model":{"prompt":"p"}}]
        }));
        let missing_default = def(json!({
            "ritual":"t",
            "inputs":{"form":{"type":"string"}},
            "mana":{"requests":0},
            "steps":[]
        }));
        assert!(eligible(&missing_default, &[pure_effect()], &cand_default).unwrap_err().contains("requires input"));

        let user_only_mismatch = def(json!({
            "ritual":"t",
            "inputs":{"form":{"type":"string","user_only":true}},
            "mana":{"requests":0},
            "steps":[]
        }));
        assert!(eligible(&user_only_mismatch, &[pure_effect()], &candidate()).unwrap_err().contains("user_only"));

        let cand_num = def(json!({
            "ritual":"c",
            "model":"mock/a",
            "inputs":{"n":{"type":"integer","min":0,"max":10}},
            "steps":[{"id":"m","model":{"prompt":"p"}}]
        }));
        let stricter_min = def(json!({
            "ritual":"t",
            "inputs":{"n":{"type":"integer","min":5,"max":10}},
            "mana":{"requests":0},
            "steps":[]
        }));
        assert!(eligible(&stricter_min, &[pure_effect()], &cand_num).unwrap_err().contains("min"));
    }
}
