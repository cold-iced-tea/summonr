//! Pure, deterministic structural diff and transmutation classifier for
//! ritual revisions (`vN -> v(N+1)`).
//!
//! Zero filesystem, network, or database access.

use super::{
    canonical_json, lint, model_sites, Effect, InputDecl, Mana, Resolver, Ritual, Step, Ty,
    ValidationReport,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Deterministic execution class derived from a ritual's validated effects.
pub fn execution_class(effects: &[Effect]) -> &'static str {
    if effects.iter().any(|e| e.kind == "model") {
        "model_dependent"
    } else if effects.iter().all(|e| e.effect == "pure") {
        "pure_deterministic"
    } else {
        "deterministic_with_io"
    }
}

/// True when a ritual is strictly offline-executable in sealed mode: zero
/// model steps and only `pure` operations (e.g. `data.*`), with `mana.requests`
/// either unset or `0`.
pub fn is_offline_executable(def: &Ritual, report: &ValidationReport) -> bool {
    execution_class(&report.effects) == "pure_deterministic"
        && def.mana.requests.is_none_or(|r| r == 0)
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RevisionKind {
    Crystallization,
    ManaTightening,
    GeneralRevision,
}

impl RevisionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RevisionKind::Crystallization => "crystallization",
            RevisionKind::ManaTightening => "mana_tightening",
            RevisionKind::GeneralRevision => "general_revision",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ManaChange {
    Tightened,
    Unchanged,
    Widened,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ManaAxisDelta {
    pub status: ManaChange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ManaDelta {
    pub requests: ManaAxisDelta,
    pub tokens: ManaAxisDelta,
    pub cost: ManaAxisDelta,
    pub time: ManaAxisDelta,
    pub tool_calls: ManaAxisDelta,
    pub items: ManaAxisDelta,
    pub any_tightened: bool,
    pub any_widened: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct InputTypeChange {
    pub name: String,
    pub base_type: String,
    pub candidate_type: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ReturnTypeChange {
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_type: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ContractDiff {
    pub added_inputs: Vec<String>,
    pub added_required_inputs: Vec<String>,
    pub removed_inputs: Vec<String>,
    pub changed_input_types: Vec<InputTypeChange>,
    pub user_only_removed: Vec<String>,
    pub user_only_added: Vec<String>,
    pub output_schema_changed: bool,
    pub return_types_changed: Vec<ReturnTypeChange>,
    pub compatible: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ModelDelta {
    pub base_execution_class: String,
    pub candidate_execution_class: String,
    pub base_model_sites: Vec<String>,
    pub candidate_model_sites: Vec<String>,
    pub removed_model_sites: Vec<String>,
    pub added_model_sites: Vec<String>,
    pub unchanged_model_sites: Vec<String>,
    pub base_model_step_count: usize,
    pub candidate_model_step_count: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct EffectSummary {
    pub kind: String,
    pub what: String,
    pub effect: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ChildChange {
    pub name: String,
    pub change: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_hash: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct EffectDelta {
    pub added_effects: Vec<EffectSummary>,
    pub removed_effects: Vec<EffectSummary>,
    pub added_write_effects: Vec<EffectSummary>,
    pub relaxed_holds: Vec<String>,
    pub added_open_targets: Vec<String>,
    pub changed_children: Vec<ChildChange>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RevisionDiff {
    pub kind: RevisionKind,
    pub contract: ContractDiff,
    pub model: ModelDelta,
    pub mana: ManaDelta,
    pub effects: EffectDelta,
    pub risk_flags: Vec<String>,
    pub requires_confirm: bool,
}

fn compare_u64_axis(
    base_num: Option<u64>,
    cand_num: Option<u64>,
    base_display: Option<Value>,
    cand_display: Option<Value>,
) -> ManaAxisDelta {
    let status = match (base_num, cand_num) {
        (a, b) if a == b => ManaChange::Unchanged,
        (None, Some(_)) => ManaChange::Tightened,
        (Some(a), Some(b)) if b < a => ManaChange::Tightened,
        (Some(_), None) => ManaChange::Widened,
        (Some(a), Some(b)) if b > a => ManaChange::Widened,
        _ => ManaChange::Unchanged,
    };
    ManaAxisDelta {
        status,
        base: base_display,
        candidate: cand_display,
    }
}

fn diff_mana(base: &Mana, cand: &Mana) -> ManaDelta {
    let requests = compare_u64_axis(
        base.requests,
        cand.requests,
        base.requests.map(|v| json!(v)),
        cand.requests.map(|v| json!(v)),
    );
    let tokens = compare_u64_axis(
        base.tokens,
        cand.tokens,
        base.tokens.map(|v| json!(v)),
        cand.tokens.map(|v| json!(v)),
    );
    let cost = compare_u64_axis(
        base.cost_microusd().ok().flatten(),
        cand.cost_microusd().ok().flatten(),
        base.cost.as_ref().map(|v| json!(v)),
        cand.cost.as_ref().map(|v| json!(v)),
    );
    let time = compare_u64_axis(
        base.time_ms().ok().flatten(),
        cand.time_ms().ok().flatten(),
        base.time.as_ref().map(|v| json!(v)),
        cand.time.as_ref().map(|v| json!(v)),
    );
    let tool_calls = compare_u64_axis(
        base.tool_calls,
        cand.tool_calls,
        base.tool_calls.map(|v| json!(v)),
        cand.tool_calls.map(|v| json!(v)),
    );
    let items = compare_u64_axis(
        base.items,
        cand.items,
        base.items.map(|v| json!(v)),
        cand.items.map(|v| json!(v)),
    );
    let axes = [&requests, &tokens, &cost, &time, &tool_calls, &items];
    let any_tightened = axes.iter().any(|a| a.status == ManaChange::Tightened);
    let any_widened = axes.iter().any(|a| a.status == ManaChange::Widened);
    ManaDelta {
        requests,
        tokens,
        cost,
        time,
        tool_calls,
        items,
        any_tightened,
        any_widened,
    }
}

fn input_type_label(decl: &InputDecl) -> String {
    let ty = Ty::from_decl(decl).label();
    if decl.schema.is_some() {
        format!("{ty} (schema)")
    } else {
        ty
    }
}

fn diff_contract(
    base: &Ritual,
    base_report: &ValidationReport,
    cand: &Ritual,
    cand_report: &ValidationReport,
) -> ContractDiff {
    let mut added_inputs = Vec::new();
    let mut added_required_inputs = Vec::new();
    let mut removed_inputs = Vec::new();
    let mut changed_input_types = Vec::new();
    let mut user_only_removed = Vec::new();
    let mut user_only_added = Vec::new();

    for (name, c_decl) in &cand.inputs {
        match base.inputs.get(name) {
            None => {
                added_inputs.push(name.clone());
                if c_decl.default.is_none() {
                    added_required_inputs.push(name.clone());
                }
                if c_decl.user_only {
                    user_only_added.push(name.clone());
                }
            }
            Some(b_decl) => {
                let b_ty = Ty::from_decl(b_decl);
                let c_ty = Ty::from_decl(c_decl);
                if b_ty != c_ty || b_decl.schema != c_decl.schema {
                    changed_input_types.push(InputTypeChange {
                        name: name.clone(),
                        base_type: input_type_label(b_decl),
                        candidate_type: input_type_label(c_decl),
                    });
                }
                if b_decl.user_only && !c_decl.user_only {
                    user_only_removed.push(name.clone());
                } else if !b_decl.user_only && c_decl.user_only {
                    user_only_added.push(name.clone());
                }
            }
        }
    }
    for (name, b_decl) in &base.inputs {
        if !cand.inputs.contains_key(name) {
            removed_inputs.push(name.clone());
            if b_decl.user_only {
                user_only_removed.push(name.clone());
            }
        }
    }

    let output_schema_changed = base.output_schema != cand.output_schema;
    let mut return_types_changed = Vec::new();
    let all_ret_keys: BTreeSet<&String> = base_report
        .return_types
        .keys()
        .chain(cand_report.return_types.keys())
        .collect();
    let mut return_types_compatible = true;
    for key in all_ret_keys {
        let b = base_report.return_types.get(key);
        let c = cand_report.return_types.get(key);
        if b != c {
            if b.is_some() {
                return_types_compatible = false;
            }
            return_types_changed.push(ReturnTypeChange {
                field: key.clone(),
                base_type: b.cloned(),
                candidate_type: c.cloned(),
            });
        }
    }

    let compatible = added_required_inputs.is_empty()
        && changed_input_types.is_empty()
        && user_only_removed.is_empty()
        && return_types_compatible;

    ContractDiff {
        added_inputs,
        added_required_inputs,
        removed_inputs,
        changed_input_types,
        user_only_removed,
        user_only_added,
        output_schema_changed,
        return_types_changed,
        compatible,
    }
}

fn count_model_steps(def: &Ritual) -> usize {
    lint::walk(&def.steps)
        .chain(lint::walk(&def.finally))
        .filter(|s| s.model.is_some())
        .count()
}

fn diff_model(
    base: &Ritual,
    base_report: &ValidationReport,
    cand: &Ritual,
    cand_report: &ValidationReport,
    resolver: Resolver<'_>,
) -> ModelDelta {
    let base_sites = model_sites(base, resolver, None);
    let cand_sites = model_sites(cand, resolver, None);
    let removed_model_sites: Vec<String> = base_sites.difference(&cand_sites).cloned().collect();
    let added_model_sites: Vec<String> = cand_sites.difference(&base_sites).cloned().collect();
    let unchanged_model_sites: Vec<String> =
        base_sites.intersection(&cand_sites).cloned().collect();
    ModelDelta {
        base_execution_class: execution_class(&base_report.effects).into(),
        candidate_execution_class: execution_class(&cand_report.effects).into(),
        base_model_sites: base_sites.into_iter().collect(),
        candidate_model_sites: cand_sites.into_iter().collect(),
        removed_model_sites,
        added_model_sites,
        unchanged_model_sites,
        base_model_step_count: count_model_steps(base),
        candidate_model_step_count: count_model_steps(cand),
    }
}

/// Strength of a step's `hold` modifier: `None`/`false` (0) < conditional (1) < `true` (2).
fn hold_strength(hold: Option<&Value>) -> u8 {
    match hold {
        None | Some(Value::Bool(false) | Value::Null) => 0,
        Some(Value::Bool(true)) => 2,
        Some(_) => 1,
    }
}

fn step_label(step: &Step, idx: usize) -> String {
    step.id
        .clone()
        .or_else(|| step.operation.clone())
        .unwrap_or_else(|| format!("step#{idx}"))
}

fn diff_effects(
    base: &Ritual,
    base_report: &ValidationReport,
    cand: &Ritual,
    cand_report: &ValidationReport,
) -> EffectDelta {
    let to_set = |effects: &[Effect]| -> BTreeSet<EffectSummary> {
        effects
            .iter()
            .filter(|e| e.effect != "pure")
            .map(|e| EffectSummary {
                kind: e.kind.clone(),
                what: e.what.clone(),
                effect: e.effect.clone(),
            })
            .collect()
    };
    let base_effs = to_set(&base_report.effects);
    let cand_effs = to_set(&cand_report.effects);
    let added_effects: Vec<EffectSummary> = cand_effs.difference(&base_effs).cloned().collect();
    let removed_effects: Vec<EffectSummary> = base_effs.difference(&cand_effs).cloned().collect();
    let added_write_effects: Vec<EffectSummary> = added_effects
        .iter()
        .filter(|e| !matches!(e.effect.as_str(), "pure" | "read"))
        .cloned()
        .collect();

    // Detect step hold relaxations both by step ID and by operation name (so
    // renaming a held step cannot bypass the relaxation check).
    let base_ops: Vec<(String, String, u8)> = lint::walk(&base.steps)
        .chain(lint::walk(&base.finally))
        .enumerate()
        .filter_map(|(i, s)| {
            let op = s.operation.as_ref()?;
            Some((step_label(s, i), op.clone(), hold_strength(s.hold.as_ref())))
        })
        .collect();
    let cand_ops: Vec<(String, String, u8)> = lint::walk(&cand.steps)
        .chain(lint::walk(&cand.finally))
        .enumerate()
        .filter_map(|(i, s)| {
            let op = s.operation.as_ref()?;
            Some((step_label(s, i), op.clone(), hold_strength(s.hold.as_ref())))
        })
        .collect();

    let mut relaxed = BTreeSet::new();
    // 1. Same step ID with strictly weaker hold.
    let cand_by_id: BTreeMap<&str, (&str, u8)> = cand_ops
        .iter()
        .map(|(id, op, h)| (id.as_str(), (op.as_str(), *h)))
        .collect();
    for (id, op, b_hold) in &base_ops {
        if *b_hold > 0 {
            if let Some((_, c_hold)) = cand_by_id.get(id.as_str()) {
                if *c_hold < *b_hold {
                    relaxed.insert(format!("{id} ({op})"));
                }
            }
        }
    }
    // 2. Any operation whose minimum hold strength across base steps was > 0,
    //    now invoked in candidate with a weaker hold (catches step-rename bypass).
    let mut base_min_hold: BTreeMap<&str, u8> = BTreeMap::new();
    for (_, op, h) in &base_ops {
        base_min_hold
            .entry(op.as_str())
            .and_modify(|cur| *cur = (*cur).min(*h))
            .or_insert(*h);
    }
    for (id, op, c_hold) in &cand_ops {
        if let Some(&min_b) = base_min_hold.get(op.as_str()) {
            if min_b > 0 && *c_hold < min_b {
                relaxed.insert(format!("{id} ({op})"));
            }
        }
    }

    // Detect added open_target steps (both direct steps and transitive effects).
    let open_set = |def: &Ritual, report: &ValidationReport| -> BTreeSet<String> {
        let mut s = BTreeSet::new();
        for (i, step) in lint::walk(&def.steps)
            .chain(lint::walk(&def.finally))
            .enumerate()
        {
            if step.open_target {
                let op = step.operation.as_deref().unwrap_or("unknown");
                s.insert(format!("{} ({op})", step_label(step, i)));
            }
        }
        for eff in &report.effects {
            if eff.open_target {
                s.insert(format!("{} ({})", eff.step, eff.what));
            }
        }
        s
    };
    let base_open = open_set(base, base_report);
    let cand_open = open_set(cand, cand_report);
    let added_open_targets: Vec<String> = cand_open.difference(&base_open).cloned().collect();

    // Detect pinned child ritual changes.
    let child_map = |def: &Ritual| -> BTreeMap<String, (Option<u32>, Option<String>)> {
        let mut m = BTreeMap::new();
        for s in lint::walk(&def.steps).chain(lint::walk(&def.finally)) {
            if let Some(name) = &s.ritual {
                m.insert(name.clone(), (s.version, s.hash.clone()));
            }
        }
        m
    };
    let base_children = child_map(base);
    let cand_children = child_map(cand);
    let mut changed_children = Vec::new();
    let all_children: BTreeSet<&String> =
        base_children.keys().chain(cand_children.keys()).collect();
    for name in all_children {
        match (base_children.get(name), cand_children.get(name)) {
            (None, Some((cv, ch))) => changed_children.push(ChildChange {
                name: name.clone(),
                change: "added".into(),
                base_version: None,
                base_hash: None,
                candidate_version: *cv,
                candidate_hash: ch.clone(),
            }),
            (Some((bv, bh)), None) => changed_children.push(ChildChange {
                name: name.clone(),
                change: "removed".into(),
                base_version: *bv,
                base_hash: bh.clone(),
                candidate_version: None,
                candidate_hash: None,
            }),
            (Some((bv, bh)), Some((cv, ch))) if bv != cv || bh != ch => {
                changed_children.push(ChildChange {
                    name: name.clone(),
                    change: "updated".into(),
                    base_version: *bv,
                    base_hash: bh.clone(),
                    candidate_version: *cv,
                    candidate_hash: ch.clone(),
                });
            }
            _ => {}
        }
    }

    EffectDelta {
        added_effects,
        removed_effects,
        added_write_effects,
        relaxed_holds: relaxed.into_iter().collect(),
        added_open_targets,
        changed_children,
    }
}

/// True when `base` and `cand` are identical apart from `mana` (and optional `description`).
fn only_mana_changed(base: &Ritual, cand: &Ritual) -> bool {
    let mut b = base.clone();
    let mut c = cand.clone();
    b.mana = Mana::default();
    c.mana = Mana::default();
    b.description.clear();
    c.description.clear();
    canonical_json(&b) == canonical_json(&c)
}

/// Compute a deterministic structural diff and transmutation classification
/// between `base` (`vN`) and `candidate` (`vN+1`).
pub fn diff_revisions(
    base: &Ritual,
    base_report: &ValidationReport,
    candidate: &Ritual,
    candidate_report: &ValidationReport,
    resolver: Resolver<'_>,
) -> RevisionDiff {
    let contract = diff_contract(base, base_report, candidate, candidate_report);
    let model = diff_model(base, base_report, candidate, candidate_report, resolver);
    let mana = diff_mana(&base.mana, &candidate.mana);
    let effects = diff_effects(base, base_report, candidate, candidate_report);

    let mut risk_flags = Vec::new();
    if !effects.added_write_effects.is_empty() {
        risk_flags.push("adds_write_effects".into());
    }
    if !effects.added_open_targets.is_empty() {
        risk_flags.push("adds_open_target".into());
    }
    if !contract.user_only_removed.is_empty() {
        risk_flags.push("removes_user_only".into());
    }
    if !effects.relaxed_holds.is_empty() {
        risk_flags.push("relaxes_step_hold".into());
    }
    if mana.any_widened {
        risk_flags.push("widens_mana".into());
    }
    if !effects.added_effects.is_empty() {
        risk_flags.push("adds_effects".into());
    }
    if !contract.added_required_inputs.is_empty() {
        risk_flags.push("adds_required_inputs".into());
    }
    if !contract.changed_input_types.is_empty() {
        risk_flags.push("changes_input_types".into());
    }

    let requires_confirm = !effects.added_write_effects.is_empty()
        || !effects.added_open_targets.is_empty()
        || !contract.user_only_removed.is_empty()
        || !effects.relaxed_holds.is_empty();

    let is_crystallization = (!model.removed_model_sites.is_empty()
        || model.candidate_model_step_count < model.base_model_step_count)
        && model.added_model_sites.is_empty()
        && model.candidate_model_step_count <= model.base_model_step_count
        && effects.added_write_effects.is_empty()
        && contract.user_only_removed.is_empty()
        && effects.relaxed_holds.is_empty()
        && effects.added_open_targets.is_empty();

    let is_mana_tightening = !is_crystallization
        && only_mana_changed(base, candidate)
        && effects.added_effects.is_empty()
        && effects.removed_effects.is_empty()
        && mana.any_tightened
        && !mana.any_widened;

    let kind = if is_crystallization {
        RevisionKind::Crystallization
    } else if is_mana_tightening {
        RevisionKind::ManaTightening
    } else {
        RevisionKind::GeneralRevision
    };

    RevisionDiff {
        kind,
        contract,
        model,
        mana,
        effects,
        risk_flags,
        requires_confirm,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ritual::{parse_file, validate_with_catalog, ToolCatalog};
    use summonr_proto::tool::{ToolMeta, ToolSpec};

    const DATA_TRIM: ToolSpec = ToolSpec::pure("data", "trim", "trim whitespace");
    const FILE_READ: ToolSpec = ToolSpec::read("file", "read_text", "read text");
    const FILE_WRITE: ToolSpec = ToolSpec {
        reagent: "file",
        name: "write_text",
        effect: "write",
        determinism: "nondeterministic",
        description: "write text",
        targets: &["root", "path"],
        segment_targets: &["path"],
        bindable: true,
    };

    struct TestCatalog;
    impl ToolCatalog for TestCatalog {
        fn tool_meta(&self, reagent: &str, tool: &str) -> Option<ToolMeta> {
            match (reagent, tool) {
                ("data", "trim") => Some(ToolMeta::from(&DATA_TRIM)),
                ("file", "read_text") => Some(ToolMeta::from(&FILE_READ)),
                ("file", "write_text") => Some(ToolMeta::from(&FILE_WRITE)),
                _ => None,
            }
        }

        fn output_type(
            &self,
            op: &str,
            _args: Option<&BTreeMap<String, Value>>,
            _arg_types: &BTreeMap<String, Ty>,
        ) -> Option<Ty> {
            match op {
                "data.trim" | "file.read_text" => Some(Ty::Str),
                "file.write_text" => Some(Ty::Obj {
                    fields: BTreeMap::new(),
                    closed: false,
                }),
                _ => None,
            }
        }

        fn can_bind(&self, op: &str, _args: &Value) -> bool {
            op == "file.write_text"
        }
    }

    fn parse_and_validate(yaml: &str) -> (Ritual, ValidationReport) {
        let def = parse_file(yaml).expect("parse ritual");
        let report =
            validate_with_catalog(&def, &|_, _| None, &TestCatalog, 8).expect("validate ritual");
        (def, report)
    }

    #[test]
    fn classifies_model_to_pure_data_as_crystallization() {
        let (base, base_rep) = parse_and_validate(
            r#"
ritual: normalize-tag
model: mock/keyword
inputs:
  raw: string
mana: {requests: 2, tokens: 500}
steps:
  - id: ask
    model:
      prompt: "normalize ${inputs.raw}"
      schema:
        type: object
        properties: {tag: {type: string}}
        required: [tag]
return:
  tag: "${steps.ask.output.tag}"
"#,
        );
        let (cand, cand_rep) = parse_and_validate(
            r#"
ritual: normalize-tag
inputs:
  raw: string
mana: {requests: 0, tool_calls: 2}
steps:
  - id: trim
    operation: data.trim
    arguments: {text: "${inputs.raw}"}
return:
  tag: "${steps.trim.output}"
"#,
        );
        assert!(is_offline_executable(&cand, &cand_rep));
        assert!(!is_offline_executable(&base, &base_rep));

        let diff = diff_revisions(&base, &base_rep, &cand, &cand_rep, &|_, _| None);
        assert_eq!(diff.kind, RevisionKind::Crystallization);
        assert!(!diff.requires_confirm);
        assert!(diff.contract.compatible);
        assert_eq!(diff.model.base_execution_class, "model_dependent");
        assert_eq!(diff.model.candidate_execution_class, "pure_deterministic");
        assert_eq!(diff.model.removed_model_sites, vec!["mock/keyword"]);
        assert!(diff.model.added_model_sites.is_empty());
        assert_eq!(diff.mana.requests.status, ManaChange::Tightened);
        assert_eq!(diff.mana.tool_calls.status, ManaChange::Tightened);
    }

    #[test]
    fn classifies_strict_mana_reduction_as_mana_tightening() {
        let (base, base_rep) = parse_and_validate(
            r#"
ritual: trim-it
inputs: {text: string}
mana: {requests: 0, tool_calls: 10, time: 30s}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.text}"}
return:
  out: "${steps.t.output}"
"#,
        );
        let (cand, cand_rep) = parse_and_validate(
            r#"
ritual: trim-it
inputs: {text: string}
mana: {requests: 0, tool_calls: 2, time: 5s}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.text}"}
return:
  out: "${steps.t.output}"
"#,
        );
        let diff = diff_revisions(&base, &base_rep, &cand, &cand_rep, &|_, _| None);
        assert_eq!(diff.kind, RevisionKind::ManaTightening);
        assert!(diff.mana.any_tightened);
        assert!(!diff.mana.any_widened);
        assert_eq!(diff.mana.tool_calls.status, ManaChange::Tightened);
        assert_eq!(diff.mana.time.status, ManaChange::Tightened);
        assert!(!diff.requires_confirm);
        assert!(diff.risk_flags.is_empty());
    }

    #[test]
    fn flags_removing_user_only_and_requires_confirm() {
        let (base, base_rep) = parse_and_validate(
            r#"
ritual: guarded
inputs:
  safe_mode: {type: boolean, default: true, user_only: true}
mana: {requests: 0}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "hi"}
"#,
        );
        let (cand, cand_rep) = parse_and_validate(
            r#"
ritual: guarded
inputs:
  safe_mode: {type: boolean, default: true}
mana: {requests: 0}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "hi"}
"#,
        );
        let diff = diff_revisions(&base, &base_rep, &cand, &cand_rep, &|_, _| None);
        assert_eq!(diff.kind, RevisionKind::GeneralRevision);
        assert!(diff.requires_confirm);
        assert!(!diff.contract.compatible);
        assert_eq!(diff.contract.user_only_removed, vec!["safe_mode"]);
        assert!(diff.risk_flags.contains(&"removes_user_only".to_string()));
    }

    #[test]
    fn detects_step_hold_relaxation_even_when_step_renamed() {
        let (base, base_rep) = parse_and_validate(
            r#"
ritual: held-op
reagents: {file: {select: [write_text]}}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/test}}
mana: {requests: 0}
steps:
  - id: step_a
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: out.txt, text: "hi"}
"#,
        );
        let (cand, cand_rep) = parse_and_validate(
            r#"
ritual: held-op
reagents: {file: {select: [write_text]}}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/test}}
mana: {requests: 0}
steps:
  - id: step_b
    operation: file.write_text
    arguments: {root: /srv/test, path: out.txt, text: "hi"}
"#,
        );
        let diff = diff_revisions(&base, &base_rep, &cand, &cand_rep, &|_, _| None);
        assert_eq!(diff.kind, RevisionKind::GeneralRevision);
        assert!(diff.requires_confirm);
        assert!(!diff.effects.relaxed_holds.is_empty());
        assert!(diff.risk_flags.contains(&"relaxes_step_hold".to_string()));
    }

    #[test]
    fn detects_added_write_effect_and_open_target() {
        let (base, base_rep) = parse_and_validate(
            r#"
ritual: writer
inputs: {p: string}
mana: {requests: 0}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.p}"}
"#,
        );
        let (cand, cand_rep) = parse_and_validate(
            r#"
ritual: writer
inputs: {p: string}
reagents: {file: {select: [write_text]}}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/test}}
mana: {requests: 0}
steps:
  - id: w
    operation: file.write_text
    open_target: true
    arguments: {root: /srv/test, path: "${inputs.p}", text: "hi"}
"#,
        );
        let diff = diff_revisions(&base, &base_rep, &cand, &cand_rep, &|_, _| None);
        assert_eq!(diff.kind, RevisionKind::GeneralRevision);
        assert!(diff.requires_confirm);
        assert_eq!(diff.effects.added_write_effects.len(), 1);
        assert_eq!(diff.effects.added_open_targets.len(), 1);
        assert!(diff.risk_flags.contains(&"adds_write_effects".to_string()));
        assert!(diff.risk_flags.contains(&"adds_open_target".to_string()));
    }

    #[test]
    fn detects_added_required_input_and_widened_mana() {
        let (base, base_rep) = parse_and_validate(
            r#"
ritual: evolve
inputs: {a: string}
mana: {requests: 0, tool_calls: 2}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.a}"}
"#,
        );
        let (cand, cand_rep) = parse_and_validate(
            r#"
ritual: evolve
inputs:
  a: string
  b: integer
mana: {requests: 0, tool_calls: 10}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.a}"}
"#,
        );
        let diff = diff_revisions(&base, &base_rep, &cand, &cand_rep, &|_, _| None);
        assert_eq!(diff.kind, RevisionKind::GeneralRevision);
        assert!(!diff.contract.compatible);
        assert_eq!(diff.contract.added_required_inputs, vec!["b"]);
        assert!(diff.mana.any_widened);
        assert!(diff.risk_flags.contains(&"widens_mana".to_string()));
        assert!(diff.risk_flags.contains(&"adds_required_inputs".to_string()));
    }
}
