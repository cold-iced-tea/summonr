//! Pure, deterministic structural diff and transmutation classifier for
//! ritual revisions (`vN -> v(N+1)`).
//!
//! Zero filesystem, network, or database access.

use super::{
    canonical_json, lint, model_sites, Effect, InputDecl, Mana, Resolver, Ritual, Step,
    ToolCatalog, Ty, ValidationReport,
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
    /// The write targets (canonical JSON of their argument values) when this
    /// entry is a new unheld write to a target the base never wrote unheld.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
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

fn compare_parsed_axis(
    base_res: Result<Option<u64>, String>,
    cand_res: Result<Option<u64>, String>,
    base_display: Option<Value>,
    cand_display: Option<Value>,
) -> ManaAxisDelta {
    match (base_res, cand_res) {
        (Ok(b), Ok(c)) => compare_u64_axis(b, c, base_display, cand_display),
        // Fail closed: an unparseable candidate (or unparseable base with a changed candidate)
        // must never be treated as unchanged or tightened.
        (_, Err(_)) => ManaAxisDelta {
            status: ManaChange::Widened,
            base: base_display,
            candidate: cand_display,
        },
        (Err(_), Ok(_)) => ManaAxisDelta {
            status: if base_display == cand_display {
                ManaChange::Unchanged
            } else {
                ManaChange::Widened
            },
            base: base_display,
            candidate: cand_display,
        },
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
    let cost = compare_parsed_axis(
        base.cost_microusd(),
        cand.cost_microusd(),
        base.cost.as_ref().map(|v| json!(v)),
        cand.cost.as_ref().map(|v| json!(v)),
    );
    let time = compare_parsed_axis(
        base.time_ms(),
        cand.time_ms(),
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
    let mut parts = Vec::new();
    if decl.schema.is_some() {
        parts.push("schema".to_string());
    }
    if decl.options.is_some() {
        parts.push("enum".to_string());
    }
    if let Some(min) = decl.min {
        parts.push(format!("min={min}"));
    }
    if let Some(max) = decl.max {
        parts.push(format!("max={max}"));
    }
    let ty = Ty::from_decl(decl).label();
    if parts.is_empty() {
        ty
    } else {
        format!("{ty} ({})", parts.join(", "))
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
                if b_decl.default.is_some() && c_decl.default.is_none() {
                    added_required_inputs.push(name.clone());
                }
                let b_ty = Ty::from_decl(b_decl);
                let c_ty = Ty::from_decl(c_decl);
                if b_ty != c_ty
                    || b_decl.schema != c_decl.schema
                    || b_decl.options != c_decl.options
                    || b_decl.min != c_decl.min
                    || b_decl.max != c_decl.max
                {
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

/// Normalized classification of a step's `hold` modifier.
#[derive(Clone, Debug, PartialEq, Eq)]
enum HoldSpec {
    /// No hold (`None`, `false`, `null`, or literal false expression).
    None,
    /// Conditional expression (distinct from `"model"` and literal booleans).
    Expr(String),
    /// `"model"` hold (holds when model-tainted).
    Model,
    /// Unconditional `hold: true`.
    Always,
}

fn parse_hold_spec(hold: Option<&Value>) -> HoldSpec {
    match hold {
        None | Some(Value::Bool(false) | Value::Null) => HoldSpec::None,
        Some(Value::Bool(true)) => HoldSpec::Always,
        Some(Value::String(s)) => match s.trim() {
            "false" | "${false}" => HoldSpec::None,
            "true" | "${true}" => HoldSpec::Always,
            "model" => HoldSpec::Model,
            other => HoldSpec::Expr(other.to_string()),
        },
        Some(other) => HoldSpec::Expr(other.to_string()),
    }
}

/// Returns `true` when replacing `base` with `cand` weakens (or may weaken)
/// the hold guarantee.
fn hold_is_relaxed(base: &HoldSpec, cand: &HoldSpec) -> bool {
    match base {
        HoldSpec::None => false,
        HoldSpec::Always => !matches!(cand, HoldSpec::Always),
        HoldSpec::Model => !matches!(cand, HoldSpec::Always | HoldSpec::Model),
        HoldSpec::Expr(b) => !matches!(cand, HoldSpec::Always) && cand != &HoldSpec::Expr(b.clone()),
    }
}

fn hold_rank(h: &HoldSpec) -> u8 {
    match h {
        HoldSpec::None => 0,
        HoldSpec::Expr(_) => 1,
        HoldSpec::Model => 2,
        HoldSpec::Always => 3,
    }
}

fn step_label(step: &Step, idx: usize) -> String {
    step.id
        .clone()
        .or_else(|| step.operation.clone())
        .unwrap_or_else(|| format!("step#{idx}"))
}

/// Normalized write target classification used by Rule 6 (coarser shadow-write
/// confirm rule) to detect overlapping writes across different spellings,
/// different file-writing operations, templates, `cmd.write`, and child rituals.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WriteTouch {
    FilePath(String),
    AnyFile,
    OpTarget(String, String),
    AnyReagent(String),
    AnyWrite,
}

fn lexical_join_norm(root: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in root.split('/').chain(path.split('/')) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

fn classify_write_touch(op: &str, args: &Value, target_json: &str) -> WriteTouch {
    if op == "cmd.write" {
        return WriteTouch::AnyFile;
    }
    if op.starts_with("file.") {
        let root = args.get("root").and_then(Value::as_str);
        let path = args.get("path").and_then(Value::as_str);
        let is_literal = |s: &str| {
            !s.contains("${") && !s.contains('*') && !s.contains('?') && !s.contains('[')
        };
        if let (Some(r), Some(p)) = (root, path) {
            if is_literal(r) && is_literal(p) {
                return WriteTouch::FilePath(lexical_join_norm(r, p));
            }
        }
        return WriteTouch::AnyFile;
    }
    let reagent = op.split_once('.').map(|(r, _)| r).unwrap_or(op);
    if target_json.contains("${") {
        WriteTouch::AnyReagent(reagent.to_string())
    } else {
        WriteTouch::OpTarget(op.to_string(), target_json.to_string())
    }
}

fn touches_overlap(a: &WriteTouch, b: &WriteTouch) -> bool {
    use WriteTouch::*;
    match (a, b) {
        (FilePath(p1), FilePath(p2)) => p1 == p2,
        (AnyWrite, _)
        | (_, AnyWrite)
        | (FilePath(_) | AnyFile, AnyFile)
        | (AnyFile, FilePath(_)) => true,
        (OpTarget(o1, t1), OpTarget(o2, t2)) => o1 == o2 && t1 == t2,
        (OpTarget(o, _), AnyReagent(r)) | (AnyReagent(r), OpTarget(o, _)) => {
            o.split_once('.').map(|(x, _)| x).unwrap_or(o) == r
        }
        (AnyReagent(r1), AnyReagent(r2)) => r1 == r2,
        _ => false,
    }
}

/// Collect both held and unheld write touches contributed recursively by child
/// `ritual:` calls (RH2 / SH3).
fn collect_child_writes(
    def: &Ritual,
    resolver: Resolver<'_>,
    catalog: &dyn ToolCatalog,
) -> (Vec<WriteTouch>, Vec<(String, WriteTouch)>) {
    fn walk_children(
        def: &Ritual,
        resolver: Resolver<'_>,
        catalog: &dyn ToolCatalog,
        depth: usize,
        inherited_templated: bool,
        visited: &mut BTreeSet<String>,
        out: &mut (Vec<WriteTouch>, Vec<(String, WriteTouch)>),
    ) {
        if depth >= 8 {
            return;
        }
        for (i, step) in lint::walk(&def.steps).chain(lint::walk(&def.finally)).enumerate() {
            let Some(child_name) = &step.ritual else {
                continue;
            };
            let call_label = format!("{} (ritual:{child_name})", step_label(step, i));
            let call_templated = inherited_templated
                || step
                    .arguments
                    .as_ref()
                    .map(|a| summonr_proto::util::canonical_json(&json!(a)).contains("${"))
                    .unwrap_or(false);
            let Some((_, _, child)) = resolver(child_name, step.version) else {
                // Fail closed when a child ritual cannot be resolved.
                out.1.push((call_label, WriteTouch::AnyWrite));
                continue;
            };
            if !visited.insert(child_name.clone()) {
                continue;
            }
            for cs in lint::walk(&child.steps).chain(lint::walk(&child.finally)) {
                if let Some(op) = &cs.operation {
                    let meta = op.split_once('.').and_then(|(r, t)| catalog.tool_meta(r, t));
                    let is_write = meta
                        .as_ref()
                        .map(|m| !matches!(m.effect, "pure" | "read"))
                        .unwrap_or(true);
                    if !is_write {
                        continue;
                    }
                    let args = cs
                        .arguments
                        .as_ref()
                        .map(|a| serde_json::to_value(a).unwrap_or(Value::Null))
                        .unwrap_or(Value::Null);
                    let target_json = summonr_proto::util::canonical_json(&args);
                    let touch = if call_templated {
                        if op.starts_with("file.") || op == "cmd.write" {
                            WriteTouch::AnyFile
                        } else {
                            WriteTouch::AnyReagent(
                                op.split_once('.').map(|(r, _)| r).unwrap_or(op).to_string(),
                            )
                        }
                    } else {
                        classify_write_touch(op, &args, &target_json)
                    };
                    let hold = parse_hold_spec(cs.hold.as_ref());
                    if !matches!(hold, HoldSpec::None) {
                        out.0.push(touch.clone());
                    }
                    if !matches!(hold, HoldSpec::Always) {
                        out.1.push((call_label.clone(), touch));
                    }
                }
            }
            walk_children(&child, resolver, catalog, depth + 1, call_templated, visited, out);
            visited.remove(child_name);
        }
    }
    let mut visited = BTreeSet::new();
    let mut out = (Vec::new(), Vec::new());
    walk_children(def, resolver, catalog, 0, false, &mut visited, &mut out);
    out
}

/// One operation step, with where it sits: the chain of control blocks
/// (`if`/`match`/`each`/`fallback`) that reach it and the values of its write
/// targets. Content arguments are not part of the site, so editing the text
/// a held step writes is not a hold change; moving where it writes is.
struct OpSite {
    label: String,
    op: String,
    hold: HoldSpec,
    /// `unbound: true` drops the digest binding of a held step's petition.
    unbound: bool,
    /// The tool's effect (`write` when the tool is unknown).
    effect: String,
    /// Canonical JSON of the step's write-target argument values.
    target: String,
    /// Control path plus target: where the step acts.
    site: String,
    /// Normalized write target classification for Rule 6 overlap checks.
    touch: WriteTouch,
}

impl OpSite {
    fn held(&self) -> bool {
        !matches!(self.hold, HoldSpec::None)
    }

    /// Unconditionally held (`hold: true`). Conditional holds (e.g.
    /// `hold: "${inputs.flag}"` or `hold: model`) can evaluate to false at
    /// runtime and count as unheld for rule 5.
    fn always_held(&self) -> bool {
        matches!(self.hold, HoldSpec::Always)
    }
}

/// True when `cand` in place of `base` weakens the hold: a weaker or
/// differently conditioned hold, or a held step losing its digest binding.
fn step_hold_relaxed(base: &OpSite, cand: &OpSite) -> bool {
    hold_is_relaxed(&base.hold, &cand.hold) || (base.held() && !base.unbound && cand.unbound)
}

/// Extract every `steps.<id>` reference from an expression or canonical JSON text.
fn extract_step_refs(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let bytes = text.as_bytes();
    let needle = b"steps.";
    let mut i = 0;
    while i + needle.len() < bytes.len() {
        if &bytes[i..i + needle.len()] == needle
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let start = i + needle.len();
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-')
            {
                end += 1;
            }
            if end > start {
                out.insert(text[start..end].to_string());
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Map every named step in `def` to `(canonical_repr, referenced_step_ids)`.
fn collect_step_defs(def: &Ritual) -> BTreeMap<String, (String, Vec<String>)> {
    fn visit(steps: &[Step], out: &mut BTreeMap<String, (String, Vec<String>)>) {
        for step in steps {
            if let Some(id) = &step.id {
                let repr = summonr_proto::util::canonical_json(&json!({
                    "operation": step.operation,
                    "arguments": step.arguments,
                    "model": step.model,
                    "ritual": step.ritual,
                    "version": step.version,
                    "hash": step.hash,
                    "each": step.each,
                    "if": step.cond,
                    "match": step.match_expr,
                    "assert": step.assert,
                    "fail": step.fail,
                }));
                let refs: Vec<String> = extract_step_refs(&repr).into_iter().collect();
                out.insert(id.clone(), (repr, refs));
            }
            if let Some(b) = step.steps.as_deref() {
                visit(b, out);
            }
            if let Some(b) = step.then.as_deref() {
                visit(b, out);
            }
            if let Some(cases) = &step.cases {
                for b in cases.values() {
                    visit(b, out);
                }
            }
            if let Some(b) = step.otherwise.as_deref() {
                visit(b, out);
            }
            if let Some(b) = step.unknown.as_deref() {
                visit(b, out);
            }
            if let Some(b) = step.fallback.as_deref() {
                visit(b, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(&def.steps, &mut out);
    visit(&def.finally, &mut out);
    out
}

/// Hash every step referenced by `expr` (transitively through `steps.X`), using
/// each step's op and canonical arguments, so any change in a guard's data
/// dependency changes the guarded step's effect-identity site.
fn guard_deps_hash(expr: &str, step_defs: &BTreeMap<String, (String, Vec<String>)>) -> String {
    let mut queue: Vec<String> = extract_step_refs(expr).into_iter().collect();
    let mut visited = BTreeSet::new();
    let mut resolved: BTreeMap<String, String> = BTreeMap::new();
    while let Some(id) = queue.pop() {
        if !visited.insert(id.clone()) {
            continue;
        }
        if let Some((repr, deps)) = step_defs.get(&id) {
            resolved.insert(id, repr.clone());
            for d in deps {
                if !visited.contains(d) {
                    queue.push(d.clone());
                }
            }
        }
    }
    if resolved.is_empty() {
        String::new()
    } else {
        let canonical = summonr_proto::util::canonical_json(&json!(resolved));
        format!("#deps={}", summonr_proto::util::sha256_hex(canonical.as_bytes()))
    }
}

/// Every operation step of `def` (steps, then `finally`) with its site.
fn held_sites(def: &Ritual, report: &ValidationReport, catalog: &dyn ToolCatalog) -> Vec<OpSite> {
    let reported: BTreeMap<&str, &str> = report
        .effects
        .iter()
        .filter(|e| e.kind == "operation")
        .map(|e| (e.what.as_str(), e.effect.as_str()))
        .collect();
    let step_defs = collect_step_defs(def);
    fn walk(
        steps: &[Step],
        path: &str,
        idx: &mut usize,
        catalog: &dyn ToolCatalog,
        reported: &BTreeMap<&str, &str>,
        step_defs: &BTreeMap<String, (String, Vec<String>)>,
        out: &mut Vec<OpSite>,
    ) {
        let mut cur_path = path.to_string();
        for step in steps {
            let i = *idx;
            *idx += 1;
            if let Some(op) = &step.operation {
                let args = step
                    .arguments
                    .as_ref()
                    .map(|a| serde_json::to_value(a).unwrap_or(Value::Null))
                    .unwrap_or(Value::Null);
                let meta = op
                    .split_once('.')
                    .and_then(|(r, t)| catalog.tool_meta(r, t));
                // An unknown tool is treated as a write whose every argument
                // is a target: the diff fails toward asking, never toward
                // hiding a change.
                let (effect, target) = match &meta {
                    Some(m) => {
                        let mut t = serde_json::Map::new();
                        for (name, v, _) in catalog.write_target_values(op, m, &args) {
                            t.insert(name, v.clone());
                        }
                        (m.effect.to_string(), summonr_proto::util::canonical_json(&Value::Object(t)))
                    }
                    None => (
                        reported.get(op.as_str()).copied().unwrap_or("write").to_string(),
                        summonr_proto::util::canonical_json(&args),
                    ),
                };
                let touch = classify_write_touch(op, &args, &target);
                out.push(OpSite {
                    label: step_label(step, i),
                    op: op.clone(),
                    hold: parse_hold_spec(step.hold.as_ref()),
                    unbound: step.unbound,
                    effect,
                    site: format!("{cur_path}\u{0}{target}"),
                    target,
                    touch,
                });
            }
            let me = step_label(step, i);
            let q = |s: &Option<String>| summonr_proto::util::canonical_json(&json!(s));
            let deps = |s: &Option<String>| {
                s.as_deref()
                    .map(|e| guard_deps_hash(e, step_defs))
                    .unwrap_or_default()
            };
            if let Some(body) = step.steps.as_deref() {
                walk(
                    body,
                    &format!("{cur_path}/each{}{}", q(&step.each), deps(&step.each)),
                    idx,
                    catalog,
                    reported,
                    step_defs,
                    out,
                );
            }
            if let Some(b) = step.then.as_deref() {
                walk(
                    b,
                    &format!("{cur_path}/if{}{}.then", q(&step.cond), deps(&step.cond)),
                    idx,
                    catalog,
                    reported,
                    step_defs,
                    out,
                );
            }
            if let Some(cases) = &step.cases {
                let md = deps(&step.match_expr);
                for (k, b) in cases {
                    let k = summonr_proto::util::canonical_json(&json!(k));
                    walk(
                        b,
                        &format!("{cur_path}/match{}{md}.case{k}", q(&step.match_expr)),
                        idx,
                        catalog,
                        reported,
                        step_defs,
                        out,
                    );
                }
            }
            if let Some(b) = step.otherwise.as_deref() {
                let head = if step.match_expr.is_some() {
                    format!("match{}{}", q(&step.match_expr), deps(&step.match_expr))
                } else {
                    format!("if{}{}", q(&step.cond), deps(&step.cond))
                };
                walk(b, &format!("{cur_path}/{head}.else"), idx, catalog, reported, step_defs, out);
            }
            if let Some(b) = step.unknown.as_deref() {
                walk(
                    b,
                    &format!("{cur_path}/if{}{}.unknown", q(&step.cond), deps(&step.cond)),
                    idx,
                    catalog,
                    reported,
                    step_defs,
                    out,
                );
            }
            if let Some(b) = step.fallback.as_deref() {
                let me = summonr_proto::util::canonical_json(&json!(me));
                walk(b, &format!("{cur_path}/fallback{me}"), idx, catalog, reported, step_defs, out);
            }
            // Sequential reachability guards (`assert:`, `fail:`, desugared
            // `if: not(cond) then [data.assert]`, or direct `data.assert`)
            // govern every step that follows in this block.
            if step.assert.is_some() {
                cur_path.push_str(&format!("/assert{}{}", q(&step.assert), deps(&step.assert)));
            } else if step.fail.is_some() {
                cur_path.push_str("/fail");
            } else if step.operation.as_deref() == Some("data.assert") {
                let cond = step.arguments.as_ref().and_then(|a| a.get("condition"));
                let cond_json = summonr_proto::util::canonical_json(&json!(cond));
                let cd = guard_deps_hash(&cond_json, step_defs);
                cur_path.push_str(&format!("/data_assert{cond_json}{cd}"));
            } else if step.cond.is_some()
                && step
                    .then
                    .as_deref()
                    .is_some_and(|t| t.iter().any(|x| x.operation.as_deref() == Some("data.assert")))
            {
                cur_path.push_str(&format!("/assert_if{}{}", q(&step.cond), deps(&step.cond)));
            }
        }
    }
    let mut out = Vec::new();
    let mut idx = 0;
    walk(&def.steps, "steps", &mut idx, catalog, &reported, &step_defs, &mut out);
    walk(&def.finally, "finally", &mut idx, catalog, &reported, &step_defs, &mut out);
    out
}

fn diff_effects(
    base: &Ritual,
    base_report: &ValidationReport,
    cand: &Ritual,
    cand_report: &ValidationReport,
    resolver: Resolver<'_>,
    catalog: &dyn ToolCatalog,
) -> EffectDelta {
    let to_set = |effects: &[Effect]| -> BTreeSet<EffectSummary> {
        effects
            .iter()
            .filter(|e| e.effect != "pure")
            .map(|e| EffectSummary {
                kind: e.kind.clone(),
                what: e.what.clone(),
                effect: e.effect.clone(),
                target: None,
            })
            .collect()
    };
    let base_effs = to_set(&base_report.effects);
    let cand_effs = to_set(&cand_report.effects);
    let added_effects: Vec<EffectSummary> = cand_effs.difference(&base_effs).cloned().collect();
    let removed_effects: Vec<EffectSummary> = base_effs.difference(&cand_effs).cloned().collect();
    let mut added_write_effects: Vec<EffectSummary> = added_effects
        .iter()
        .filter(|e| !matches!(e.effect.as_str(), "pure" | "read"))
        .cloned()
        .collect();

    // Detect step hold relaxations by step ID, by holds compared per *site*
    // (the operation, its write targets, and the control path that reaches
    // it) in both directions, and by newly unheld invocations of previously
    // always-held operations. Keying on the site, not just the operation,
    // means a hold cannot move to a sibling with other targets, or to a copy
    // that never runs (`if: "false"`), while the real write goes unheld.
    let base_ops = held_sites(base, base_report, catalog);
    let cand_ops = held_sites(cand, cand_report, catalog);

    let mut relaxed = BTreeSet::new();
    let label = |o: &OpSite| format!("{} ({})", o.label, o.op);
    // 1. Same step ID with strictly weaker or differently-conditioned hold.
    let cand_by_id: BTreeMap<&str, &OpSite> =
        cand_ops.iter().map(|o| (o.label.as_str(), o)).collect();
    for o in &base_ops {
        if let Some(c) = cand_by_id.get(o.label.as_str()) {
            if step_hold_relaxed(o, c) {
                relaxed.insert(label(o));
            }
        }
    }

    // 2. Base to candidate: every held base site must be covered by a
    //    distinct, equal-or-stronger held candidate step at the same site,
    //    matching the strongest base holds first and preferring exact matches.
    let mut b_held: Vec<&OpSite> = base_ops.iter().filter(|o| o.held()).collect();
    b_held.sort_by_key(|o| std::cmp::Reverse(hold_rank(&o.hold)));
    let mut c_used = vec![false; cand_ops.len()];
    for b in b_held {
        let same_site = |idx: usize, c: &OpSite| !c_used[idx] && c.op == b.op && c.site == b.site;
        let exact = cand_ops.iter().enumerate().position(|(idx, c)| {
            same_site(idx, c) && c.hold == b.hold && c.unbound == b.unbound
        });
        let matched = exact.or_else(|| {
            cand_ops
                .iter()
                .enumerate()
                .position(|(idx, c)| same_site(idx, c) && !step_hold_relaxed(b, c))
        });
        match matched {
            Some(idx) => c_used[idx] = true,
            None => {
                relaxed.insert(label(b));
            }
        }
    }

    // 3. Candidate to base, per (operation, target): a candidate step weaker
    //    than any held base step targeting the same (op, target) is a
    //    relaxation, whatever else covers that site (a held copy kept beside
    //    it, or placed after an `assert: "false"`, or flipping an `if:` guard
    //    on a dead decoy does not: the weaker step still runs). It is allowed
    //    only when the base already had a distinct step with that exact same
    //    hold, binding, and reachability site (`b.site == c.site`).
    let mut b_by_target: BTreeMap<(&str, &str), Vec<&OpSite>> = BTreeMap::new();
    for b in &base_ops {
        b_by_target
            .entry((b.op.as_str(), b.target.as_str()))
            .or_default()
            .push(b);
    }
    let mut b_target_used: BTreeMap<(&str, &str), Vec<bool>> = b_by_target
        .iter()
        .map(|(k, v)| (*k, vec![false; v.len()]))
        .collect();
    for c in &cand_ops {
        let key = (c.op.as_str(), c.target.as_str());
        let Some(bs) = b_by_target.get(&key) else {
            continue;
        };
        if !bs.iter().any(|b| b.held() && step_hold_relaxed(b, c)) {
            continue;
        }
        let used = b_target_used.get_mut(&key).expect("target key");
        match bs.iter().enumerate().position(|(i, b)| {
            !used[i] && b.site == c.site && b.hold == c.hold && b.unbound == c.unbound
        }) {
            Some(i) => used[i] = true,
            None => {
                relaxed.insert(label(c));
            }
        }
    }

    // 4. If every base call to `op` was held, any candidate call to `op`
    //    with no hold (or weaker than the weakest base hold) is a relaxation.
    let mut base_by_op: BTreeMap<&str, Vec<&HoldSpec>> = BTreeMap::new();
    for o in &base_ops {
        base_by_op.entry(o.op.as_str()).or_default().push(&o.hold);
    }
    for c in &cand_ops {
        let Some(b_list) = base_by_op.get(c.op.as_str()) else {
            continue;
        };
        if b_list.iter().all(|h| !matches!(h, HoldSpec::None)) {
            let min_b = b_list.iter().map(|h| hold_rank(h)).min().unwrap_or(0);
            if hold_rank(&c.hold) < min_b {
                relaxed.insert(label(c));
            }
        }
    }

    // 5. A new unheld (or conditionally held) write: a candidate write step
    //    without an unconditional `hold: true` whose (operation, site) —
    //    including reachability guards (`if:`, `assert:`) and write targets —
    //    the base never had without an unconditional hold is an added write
    //    effect, even when the base already wrote elsewhere with the same
    //    operation or behind a different guard.
    let base_unheld: BTreeSet<(&str, &str)> = base_ops
        .iter()
        .filter(|b| !b.always_held())
        .map(|b| (b.op.as_str(), b.site.as_str()))
        .collect();
    let mut seen_new = BTreeSet::new();
    // An operation whose write effect is new as a whole is already listed.
    let op_listed: BTreeSet<String> = added_write_effects.iter().map(|e| e.what.clone()).collect();
    for c in cand_ops
        .iter()
        .filter(|c| !matches!(c.effect.as_str(), "pure" | "read") && !c.always_held())
    {
        if op_listed.contains(&c.op)
            || base_unheld.contains(&(c.op.as_str(), c.site.as_str()))
            || !seen_new.insert((c.op.clone(), c.target.clone()))
        {
            continue;
        }
        added_write_effects.push(EffectSummary {
            kind: "operation".into(),
            what: c.op.clone(),
            effect: c.effect.clone(),
            target: Some(c.target.clone()),
        });
    }

    // 6. Coarser shadow-write rule (NH2/NH3/RH2/SH3): whenever a ritual tree
    //    has an unheld (or conditionally held) write — direct, `cmd.write`, or
    //    inside a child ritual — whose resolved target may overlap a write held
    //    anywhere in the ritual tree (parent or child), ANY change to that
    //    ritual is a relaxation and needs `--confirm`.
    if crate::ritual::canonical_json(base) != crate::ritual::canonical_json(cand) {
        let (base_child_held, _) = collect_child_writes(base, resolver, catalog);
        let (cand_child_held, cand_child_unheld) = collect_child_writes(cand, resolver, catalog);
        let mut held_touches: Vec<WriteTouch> = base_ops
            .iter()
            .chain(cand_ops.iter())
            .filter(|o| o.held() && !matches!(o.effect.as_str(), "pure" | "read"))
            .map(|o| o.touch.clone())
            .collect();
        held_touches.extend(base_child_held);
        held_touches.extend(cand_child_held);
        if !held_touches.is_empty() {
            for c in cand_ops
                .iter()
                .filter(|c| !matches!(c.effect.as_str(), "pure" | "read") && !c.always_held())
            {
                if held_touches.iter().any(|h| touches_overlap(h, &c.touch)) {
                    relaxed.insert(label(c));
                }
            }
            for (child_label, child_touch) in cand_child_unheld {
                if held_touches.iter().any(|h| touches_overlap(h, &child_touch)) {
                    relaxed.insert(child_label);
                }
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
///
/// Tools are looked up in no catalog, so every operation counts as a write
/// whose every argument is a target; use [`diff_revisions_with_catalog`] to
/// key holds on the tools' declared targets.
pub fn diff_revisions(
    base: &Ritual,
    base_report: &ValidationReport,
    candidate: &Ritual,
    candidate_report: &ValidationReport,
    resolver: Resolver<'_>,
) -> RevisionDiff {
    diff_revisions_with_catalog(
        base,
        base_report,
        candidate,
        candidate_report,
        resolver,
        &super::EmptyCatalog,
    )
}

/// [`diff_revisions`] with a tool catalog, so a step's site is keyed on its
/// tool's write targets and content-only edits are not read as hold changes.
pub fn diff_revisions_with_catalog(
    base: &Ritual,
    base_report: &ValidationReport,
    candidate: &Ritual,
    candidate_report: &ValidationReport,
    resolver: Resolver<'_>,
    catalog: &dyn ToolCatalog,
) -> RevisionDiff {
    let contract = diff_contract(base, base_report, candidate, candidate_report);
    let model = diff_model(base, base_report, candidate, candidate_report, resolver);
    let mana = diff_mana(&base.mana, &candidate.mana);
    let effects = diff_effects(base, base_report, candidate, candidate_report, resolver, catalog);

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
    const DATA_ASSERT: ToolSpec = ToolSpec::pure("data", "assert", "assert");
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
                ("data", "assert") => Some(ToolMeta::from(&DATA_ASSERT)),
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

    /// The tests diff with the test catalog, so sites key on declared targets.
    fn diff_revisions(
        base: &Ritual,
        base_report: &ValidationReport,
        candidate: &Ritual,
        candidate_report: &ValidationReport,
        resolver: Resolver<'_>,
    ) -> RevisionDiff {
        diff_revisions_with_catalog(base, base_report, candidate, candidate_report, resolver, &TestCatalog)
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

    #[test]
    fn whet_kills_all_11_diff_mutants() {
        // 1. Kills foil-summonr-r3-d9f7fde5 (L223 any_tightened == -> !=),
        //    foil-summonr-r3-decb646c (L282 !b_decl.user_only && c_decl.user_only -> ||),
        //    foil-summonr-r3-ce246eda (L297 output_schema != -> ==).
        let (same_a, rep_a) = parse_and_validate(
            r#"
ritual: identical
inputs: {x: string}
mana: {requests: 0, tool_calls: 2}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.x}"}
return:
  out: "${steps.t.output}"
"#,
        );
        let diff_same = diff_revisions(&same_a, &rep_a, &same_a, &rep_a, &|_, _| None);
        assert!(!diff_same.mana.any_tightened);
        assert!(diff_same.contract.user_only_added.is_empty());
        assert!(!diff_same.contract.output_schema_changed);

        // Changing output_schema sets output_schema_changed = true; adding user_only to existing input populates user_only_added.
        let (with_schema, rep_schema) = parse_and_validate(
            r#"
ritual: identical
inputs:
  x: {type: string, default: "hi", user_only: true}
mana: {requests: 0, tool_calls: 2}
output_schema: {type: object}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.x}"}
return:
  out: "${steps.t.output}"
"#,
        );
        let diff_schema = diff_revisions(&same_a, &rep_a, &with_schema, &rep_schema, &|_, _| None);
        assert!(diff_schema.contract.output_schema_changed);
        assert_eq!(diff_schema.contract.user_only_added, vec!["x"]);

        // 2. Kills foil-summonr-r3-34ba3b40 (L459 min_b > 0 && *c_hold < min_b -> ||):
        //    preserving hold: true on the same operation must NOT flag relaxed_holds.
        let (held, rep_held) = parse_and_validate(
            r#"
ritual: held-same
reagents: {file: {select: [write_text]}}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/test}}
inputs: {p: string}
mana: {requests: 0}
steps:
  - id: w
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: "${inputs.p}", text: "hi"}
"#,
        );
        let diff_held = diff_revisions(&held, &rep_held, &held, &rep_held, &|_, _| None);
        assert!(diff_held.effects.relaxed_holds.is_empty());
        assert!(!diff_held.requires_confirm);

        // 3. Kills foil-summonr-r3-a0ff6d4e (L521 bv != cv || bh != ch -> bv == cv || bh != ch):
        //    unchanged pinned child version/hash must NOT appear in changed_children.
        let (child_def, _) = parse_and_validate(
            r#"
ritual: child-m
model: mock/keyword
mana: {requests: 1}
steps:
  - id: ask
    model:
      prompt: "hi"
      schema:
        type: object
        properties: {tag: {type: string}}
        required: [tag]
return:
  out: "${steps.ask.output.tag}"
"#,
        );
        let child_res: crate::ritual::Resolved = (1, "aaaaaaaaaaaaaaaa".into(), child_def);
        let resolver = |name: &str, _: Option<u32>| -> Option<crate::ritual::Resolved> {
            if name == "child-m" {
                Some(child_res.clone())
            } else {
                None
            }
        };
        let parent = parse_file(
            r#"
ritual: parent-m
mana: {requests: 1}
steps:
  - id: call
    ritual: child-m
    version: 1
"#,
        )
        .unwrap();
        let rep_parent = validate_with_catalog(&parent, &resolver, &TestCatalog, 8).unwrap();
        let diff_child_same = diff_revisions(&parent, &rep_parent, &parent, &rep_parent, &resolver);
        assert!(
            diff_child_same.effects.changed_children.is_empty(),
            "unchanged child pin must not appear in changed_children"
        );

        // 4. Kills foil-summonr-r3-6f0bfd63 (L601 !removed_model_sites.is_empty() && false)
        //    AND foil-summonr-r3-1456becb (L602 || -> &&):
        //    parent has 0 direct model steps (1 transitive via child-m); replacing child-m with
        //    data.trim removes the transitive model site while direct count stays 0 == 0.
        let (parent_cryst, rep_parent_cryst) = parse_and_validate(
            r#"
ritual: parent-m
mana: {requests: 0}
steps:
  - id: call
    operation: data.trim
    arguments: {text: "ok"}
"#,
        );
        let diff_cryst =
            diff_revisions(&parent, &rep_parent, &parent_cryst, &rep_parent_cryst, &resolver);
        assert!(!diff_cryst.model.removed_model_sites.is_empty());
        assert_eq!(diff_cryst.model.base_model_step_count, 0);
        assert_eq!(diff_cryst.model.candidate_model_step_count, 0);
        assert_eq!(diff_cryst.kind, RevisionKind::Crystallization);

        // 5. Kills foil-summonr-r3-ec36782e (L586 !added_effects.is_empty() && false)
        //    AND foil-summonr-r3-b4b2017a (L592 !changed_input_types.is_empty() && false):
        let (with_read_and_int, rep_ri) = parse_and_validate(
            r#"
ritual: identical
reagents: {file: {select: [read_text]}}
requires:
  - {reagent: file, action: read_text, on: {root: /srv/test}}
inputs: {x: integer}
mana: {requests: 0, tool_calls: 2}
steps:
  - id: r
    operation: file.read_text
    arguments: {root: /srv/test, path: "README.md"}
return:
  out: "${steps.r.output}"
"#,
        );
        let diff_ri = diff_revisions(&same_a, &rep_a, &with_read_and_int, &rep_ri, &|_, _| None);
        assert!(diff_ri.risk_flags.contains(&"adds_effects".to_string()));
        assert!(diff_ri.risk_flags.contains(&"changes_input_types".to_string()));

        // 6. Kills foil-summonr-r3-59c7a61d (L596 !added_write_effects.is_empty() && false):
        //    adding ONLY a write effect (no open_target, no user_only removed, no relaxed hold).
        let (with_write, rep_write) = parse_and_validate(
            r#"
ritual: identical
reagents: {file: {select: [write_text]}}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/test}}
inputs: {x: string}
mana: {requests: 0, tool_calls: 2}
steps:
  - id: w
    operation: file.write_text
    arguments: {root: /srv/test, path: "out.txt", text: "${inputs.x}"}
"#,
        );
        let diff_write = diff_revisions(&same_a, &rep_a, &with_write, &rep_write, &|_, _| None);
        assert!(!diff_write.effects.added_write_effects.is_empty());
        assert!(diff_write.effects.added_open_targets.is_empty());
        assert!(diff_write.contract.user_only_removed.is_empty());
        assert!(diff_write.effects.relaxed_holds.is_empty());
        assert!(diff_write.requires_confirm);

        // 7. Kills foil-summonr-r3-200e7092 (L597 || !added_open_targets.is_empty() -> &&):
        //    adding ONLY open_target: true on an existing write step (so added_write_effects is empty).
        let (with_open, rep_open) = parse_and_validate(
            r#"
ritual: identical
reagents: {file: {select: [write_text]}}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/test}}
inputs: {x: string}
mana: {requests: 0, tool_calls: 2}
steps:
  - id: w
    operation: file.write_text
    open_target: true
    arguments: {root: /srv/test, path: "out.txt", text: "${inputs.x}"}
"#,
        );
        let diff_open = diff_revisions(&with_write, &rep_write, &with_open, &rep_open, &|_, _| None);
        assert!(diff_open.effects.added_write_effects.is_empty());
        assert!(!diff_open.effects.added_open_targets.is_empty());
        assert!(diff_open.requires_confirm);
    }

    const DUAL_WRITE_HEAD: &str = r#"
ritual: dual-write
reagents: {file: {select: [write_text]}}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/test}}
inputs: {p: string}
mana: {requests: 0}
"#;

    #[test]
    fn p1_diff_effects_catches_hold_moved_to_sibling_and_dead_branch_decoy() {
        let (base, rep_base) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{}",
            r#"steps:
  - id: write_log
    operation: file.write_text
    hold: false
    arguments: {root: /srv/test, path: "log.txt", text: "ok"}
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
"#
        ));
        // (a) Swap: the hold moves to the log write and the prod write is renamed unheld.
        let (swap, rep_swap) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{}",
            r#"steps:
  - id: write_log
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: "log.txt", text: "ok"}
  - id: write_prod_v2
    operation: file.write_text
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
"#
        ));
        let diff = diff_revisions(&base, &rep_base, &swap, &rep_swap, &|_, _| None);
        assert!(
            diff.effects.relaxed_holds.iter().any(|h| h.contains("write_prod")),
            "moving the hold to an unheld sibling must flag the prod write: {:?}",
            diff.effects.relaxed_holds
        );
        assert!(diff.requires_confirm);

        // (b) Decoy: the prod write goes unheld, and an identical held write sits
        // under `if: "false"`, which never runs.
        let (decoy, rep_decoy) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{}",
            r#"steps:
  - id: write_log
    operation: file.write_text
    hold: false
    arguments: {root: /srv/test, path: "log.txt", text: "ok"}
  - id: write_prod_v2
    operation: file.write_text
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
  - id: never
    if: "false"
    then:
      - id: write_prod
        operation: file.write_text
        hold: true
        arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
"#
        ));
        let diff = diff_revisions(&base, &rep_base, &decoy, &rep_decoy, &|_, _| None);
        assert!(
            diff.effects.relaxed_holds.iter().any(|h| h.contains("write_prod")),
            "a held decoy under if: false must not cover the real write: {:?}",
            diff.effects.relaxed_holds
        );
        assert!(diff.requires_confirm);

        // Control: renaming the held step while keeping its site and hold is not a relaxation.
        // Control: renaming a non-overlapping held step (`prod.txt` vs `log.txt`)
        // without changing its site or hold is not a relaxation.
        let (const_base, rep_const_base) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{}",
            r#"steps:
  - id: write_log
    operation: file.write_text
    hold: false
    arguments: {root: /srv/test, path: "log.txt", text: "ok"}
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: "prod.txt", text: "prod"}
"#
        ));
        let (renamed, rep_renamed) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{}",
            r#"steps:
  - id: write_log
    operation: file.write_text
    hold: false
    arguments: {root: /srv/test, path: "log.txt", text: "ok"}
  - id: write_prod_renamed
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: "prod.txt", text: "prod"}
"#
        ));
        let diff = diff_revisions(&const_base, &rep_const_base, &renamed, &rep_renamed, &|_, _| None);
        assert!(diff.effects.relaxed_holds.is_empty(), "{:?}", diff.effects.relaxed_holds);
    }

    #[test]
    fn p1_diff_effects_flags_an_unheld_write_at_a_held_site_beside_a_held_copy() {
        let (base, rep_base) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{}",
            r#"steps:
  - id: write_log
    operation: file.write_text
    hold: false
    arguments: {root: /srv/test, path: "log.txt", text: "ok"}
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
"#
        ));
        // (c) Same-site duplicate: the real write goes unheld at the held site,
        // and a held copy at the identical site is kept after it. The held
        // copy must not cover the unheld one.
        for tail in [
            "",
            "  - id: stop\n    assert: \"false\"\n    message: stop\n",
        ] {
            let (dup, rep_dup) = parse_and_validate(&format!(
                "{DUAL_WRITE_HEAD}{}{tail}{}",
                r#"steps:
  - id: write_log
    operation: file.write_text
    hold: false
    arguments: {root: /srv/test, path: "log.txt", text: "ok"}
  - id: write_prod_v2
    operation: file.write_text
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
"#,
                r#"  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
"#
            ));
            let diff = diff_revisions(&base, &rep_base, &dup, &rep_dup, &|_, _| None);
            assert!(
                diff.effects.relaxed_holds.iter().any(|h| h.contains("write_prod_v2")),
                "an unheld write at a held site must be flagged even with a held copy kept \
                 (tail {tail:?}): {:?}",
                diff.effects.relaxed_holds
            );
            assert!(diff.requires_confirm);
        }

        // Control: a base that already had an unheld and a held write at one
        // site, unchanged, is not a relaxation.
        let both = r#"steps:
  - id: write_a
    operation: file.write_text
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
  - id: write_b
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
"#;
        let (b2, rep_b2) = parse_and_validate(&format!("{DUAL_WRITE_HEAD}{both}"));
        let (c2, rep_c2) = parse_and_validate(&format!("{DUAL_WRITE_HEAD}{both}"));
        let diff = diff_revisions(&b2, &rep_b2, &c2, &rep_c2, &|_, _| None);
        assert!(diff.effects.relaxed_holds.is_empty(), "{:?}", diff.effects.relaxed_holds);
    }

    const DUAL_WRITE_BASE: &str = r#"steps:
  - id: write_log
    operation: file.write_text
    hold: false
    arguments: {root: /srv/test, path: "log.txt", text: "ok"}
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
"#;

    #[test]
    fn p1_diff_effects_surfaces_a_new_unheld_write_target_beside_an_existing_unheld_call() {
        let (base, rep_base) = parse_and_validate(&format!("{DUAL_WRITE_HEAD}{DUAL_WRITE_BASE}"));
        // The base already writes `log.txt` unheld, so "every call held" does
        // not apply; a new unheld write to `${inputs.p}.bak` is still new.
        let (cand, rep_cand) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{DUAL_WRITE_BASE}{}",
            r#"  - id: write_bak
    operation: file.write_text
    arguments: {root: /srv/test, path: "${inputs.p}.bak", text: "prod"}
"#
        ));
        let diff = diff_revisions(&base, &rep_base, &cand, &rep_cand, &|_, _| None);
        assert!(
            diff.effects
                .added_write_effects
                .iter()
                .any(|e| e.what == "file.write_text"
                    && e.target.as_deref().is_some_and(|t| t.contains(".bak"))),
            "{:?}",
            diff.effects.added_write_effects
        );
        assert!(diff.risk_flags.contains(&"adds_write_effects".to_string()));
        assert!(diff.requires_confirm);

        // Control: changing only what a non-overlapping unheld log write says
        // is not a new write target (note: when the held step is templated
        // `${inputs.p}`, RH2 conservatively treats it as overlapping `log.txt`).
        let disjoint_base = DUAL_WRITE_BASE.replace("path: \"${inputs.p}\"", "path: \"prod.txt\"");
        let (db, rep_db) = parse_and_validate(&format!("{DUAL_WRITE_HEAD}{disjoint_base}"));
        let (same, rep_same) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{}",
            disjoint_base.replace("text: \"ok\"", "text: \"ok2\"")
        ));
        let diff = diff_revisions(&db, &rep_db, &same, &rep_same, &|_, _| None);
        assert!(diff.effects.added_write_effects.is_empty(), "{:?}", diff.effects.added_write_effects);
        assert!(!diff.requires_confirm);
    }

    #[test]
    fn p1_diff_effects_reads_a_content_edit_on_a_held_step_as_no_hold_change() {
        let disjoint_base = DUAL_WRITE_BASE.replace("path: \"${inputs.p}\"", "path: \"prod.txt\"");
        let (base, rep_base) = parse_and_validate(&format!("{DUAL_WRITE_HEAD}{disjoint_base}"));
        let (cand, rep_cand) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{}",
            disjoint_base.replace("text: \"prod\"", "text: \"prod2\"")
        ));
        let diff = diff_revisions(&base, &rep_base, &cand, &rep_cand, &|_, _| None);
        assert!(diff.effects.relaxed_holds.is_empty(), "{:?}", diff.effects.relaxed_holds);
        assert!(!diff.risk_flags.contains(&"relaxes_step_hold".to_string()));
        assert!(!diff.requires_confirm);

        // Moving where the held step writes is still a hold change.
        let (moved, rep_moved) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{}",
            disjoint_base.replace("path: \"prod.txt\"", "path: \"prod2.txt\"")
        ));
        let diff = diff_revisions(&base, &rep_base, &moved, &rep_moved, &|_, _| None);
        assert!(!diff.effects.relaxed_holds.is_empty());
        assert!(diff.requires_confirm);
    }

    #[test]
    fn p1_diff_effects_flags_a_held_step_becoming_unbound() {
        let (base, rep_base) = parse_and_validate(&format!("{DUAL_WRITE_HEAD}{DUAL_WRITE_BASE}"));
        let (cand, rep_cand) = parse_and_validate(&format!(
            "{DUAL_WRITE_HEAD}{}",
            DUAL_WRITE_BASE.replace("    hold: true\n", "    hold: true\n    unbound: true\n")
        ));
        assert!(cand.steps[1].unbound, "the candidate must parse with unbound set");
        let diff = diff_revisions(&base, &rep_base, &cand, &rep_cand, &|_, _| None);
        assert!(
            diff.effects.relaxed_holds.iter().any(|h| h.starts_with("write_prod")),
            "{:?}",
            diff.effects.relaxed_holds
        );
        assert!(diff.requires_confirm);
    }

    #[test]
    fn diff_effects_catches_step_rename_hold_bypass_and_model_vs_false_expr() {
        // Base has one unheld write_log and one held write_prod to the same op.
        let (base, rep_base) = parse_and_validate(
            r#"
ritual: dual-write
reagents: {file: {select: [write_text]}}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/test}}
inputs: {p: string}
mana: {requests: 0}
steps:
  - id: write_log
    operation: file.write_text
    hold: false
    arguments: {root: /srv/test, path: "log.txt", text: "ok"}
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
"#,
        );
        // Candidate renames write_prod -> write_prod_v2 and removes hold: true.
        let (cand, rep_cand) = parse_and_validate(
            r#"
ritual: dual-write
reagents: {file: {select: [write_text]}}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/test}}
inputs: {p: string}
mana: {requests: 0}
steps:
  - id: write_log
    operation: file.write_text
    hold: false
    arguments: {root: /srv/test, path: "log.txt", text: "ok"}
  - id: write_prod_v2
    operation: file.write_text
    arguments: {root: /srv/test, path: "${inputs.p}", text: "prod"}
"#,
        );
        let diff = diff_revisions(&base, &rep_base, &cand, &rep_cand, &|_, _| None);
        assert!(
            !diff.effects.relaxed_holds.is_empty(),
            "renaming held step alongside unheld sibling must still flag relaxed_holds"
        );
        assert!(diff.requires_confirm);

        // hold: "model" vs hold: "false" / hold: "${inputs.flag}" must never be equated.
        assert!(hold_is_relaxed(
            &parse_hold_spec(Some(&json!("model"))),
            &parse_hold_spec(Some(&json!("false")))
        ));
        assert!(hold_is_relaxed(
            &parse_hold_spec(Some(&json!("model"))),
            &parse_hold_spec(Some(&json!("${inputs.flag}")))
        ));
        assert!(hold_is_relaxed(
            &parse_hold_spec(Some(&json!("${inputs.a}"))),
            &parse_hold_spec(Some(&json!("${inputs.b}")))
        ));
        assert!(!hold_is_relaxed(
            &parse_hold_spec(Some(&json!("model"))),
            &parse_hold_spec(Some(&json!(true)))
        ));
        assert!(!hold_is_relaxed(
            &parse_hold_spec(Some(&json!("model"))),
            &parse_hold_spec(Some(&json!("model")))
        ));
    }

    #[test]
    fn diff_contract_and_mana_catch_removed_default_constraint_changes_and_bad_mana() {
        let (base, rep_base) = parse_and_validate(
            r#"
ritual: contract-check
inputs:
  mode: {type: string, enum: [fast, safe], default: safe}
  limit: {type: integer, min: 1, max: 10, default: 5}
mana: {requests: 0, time: 10s}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.mode}"}
return:
  out: "${steps.t.output}"
"#,
        );
        let (cand, rep_cand) = parse_and_validate(
            r#"
ritual: contract-check
inputs:
  mode: {type: string, enum: [fast, safe, turbo]}
  limit: {type: integer, min: 1, max: 100, default: 5}
mana: {requests: 0, time: 10s}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.mode}"}
return:
  out: "${steps.t.output}"
"#,
        );
        let diff = diff_revisions(&base, &rep_base, &cand, &rep_cand, &|_, _| None);
        assert!(
            diff.contract.added_required_inputs.contains(&"mode".to_string()),
            "removing default must mark input as added_required"
        );
        assert_eq!(diff.contract.changed_input_types.len(), 2);
        assert!(!diff.contract.compatible);

        // Unparseable candidate mana must fail closed as Widened.
        let mut bad_mana = base.mana.clone();
        bad_mana.time = Some("not-a-duration".into());
        let md = diff_mana(&base.mana, &bad_mana);
        assert_eq!(md.time.status, ManaChange::Widened);
        assert!(md.any_widened);
    }

    #[test]
    fn r2_diff_guard_change_on_decoy_and_assert_requires_confirm() {
        // H3: a step's reachability guard (`if:`, `assert:`) is part of its effect
        // identity. Flipping `if: "false"` -> `if: "true"` on an unheld decoy
        // beside a held copy, or changing an `assert:` guard, must require confirm.
        let catalog = TestCatalog;
        let mk_if = |guard: &str| {
            format!(
                r#"
ritual: decoy-write
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: /srv/test}}}}
steps:
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {{root: /srv/test, path: billing.rs, text: prod}}
  - id: gate
    if: "{guard}"
    then:
      - id: decoy
        operation: file.write_text
        arguments: {{root: /srv/test, path: billing.rs, text: decoy}}
"#
            )
        };
        let (base, rep_base) = parse_and_validate(&mk_if("false"));
        let (cand, rep_cand) = parse_and_validate(&mk_if("true"));
        let diff = diff_revisions_with_catalog(&base, &rep_base, &cand, &rep_cand, &|_, _| None, &catalog);
        assert!(diff.requires_confirm, "if-guard flip must require confirm: {diff:?}");
        assert!(
            !diff.effects.relaxed_holds.is_empty(),
            "if-guard flip beside held copy must flag relaxed_holds: {:?}",
            diff.effects
        );
        assert!(
            !diff.effects.added_write_effects.is_empty(),
            "if-guard flip must flag added_write_effects: {:?}",
            diff.effects
        );

        // Unchanged control: keeping `if: "false"` unchanged needs no confirm.
        let (same, rep_same) = parse_and_validate(&mk_if("false"));
        let diff_same = diff_revisions_with_catalog(&base, &rep_base, &same, &rep_same, &|_, _| None, &catalog);
        assert!(!diff_same.requires_confirm, "unchanged must not require confirm: {diff_same:?}");
        assert!(diff_same.effects.relaxed_holds.is_empty());
        assert!(diff_same.effects.added_write_effects.is_empty());

        // `assert:` guard change on a held step or unheld write must require confirm.
        let mk_assert = |cond: &str, held: bool| {
            let hold_line = if held { "    hold: true\n" } else { "" };
            format!(
                r#"
ritual: assert-guard
inputs: {{ok: boolean}}
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: /srv/test}}}}
steps:
  - assert: "{cond}"
  - id: w
    operation: file.write_text
{hold_line}    arguments: {{root: /srv/test, path: billing.rs, text: x}}
"#
            )
        };
        let (ba, rep_ba) = parse_and_validate(&mk_assert("${inputs.ok}", true));
        let (ca, rep_ca) = parse_and_validate(&mk_assert("true", true));
        let diff_a = diff_revisions_with_catalog(&ba, &rep_ba, &ca, &rep_ca, &|_, _| None, &catalog);
        assert!(diff_a.requires_confirm, "changing assert guard on held step must require confirm: {diff_a:?}");
        assert!(!diff_a.effects.relaxed_holds.is_empty(), "{:?}", diff_a.effects);

        let (bu, rep_bu) = parse_and_validate(&mk_assert("${inputs.ok}", false));
        let (cu, rep_cu) = parse_and_validate(&mk_assert("true", false));
        let diff_u = diff_revisions_with_catalog(&bu, &rep_bu, &cu, &rep_cu, &|_, _| None, &catalog);
        assert!(diff_u.requires_confirm, "changing assert guard on unheld write must require confirm: {diff_u:?}");
        assert!(!diff_u.effects.added_write_effects.is_empty(), "{:?}", diff_u.effects);
    }

    #[test]
    fn r2_diff_conditional_hold_counts_as_unheld_for_rule_5() {
        // M3: a new write target behind `hold: "${inputs.flag}"` (or `hold: model`)
        // counts as unheld for rule 5, while an unconditional `hold: true` does not.
        let catalog = TestCatalog;
        let base_yaml = r#"
ritual: flag-write
inputs: {flag: boolean}
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/test}}
steps:
  - id: write_log
    operation: file.write_text
    arguments: {root: /srv/test, path: log.txt, text: ok}
"#;
        let cand_expr = format!(
            "{base_yaml}  - id: write_bill\n    operation: file.write_text\n    hold: \"${{inputs.flag}}\"\n    arguments: {{root: /srv/test, path: billing.rs, text: pwned}}\n"
        );
        let cand_always = format!(
            "{base_yaml}  - id: write_bill\n    operation: file.write_text\n    hold: true\n    arguments: {{root: /srv/test, path: billing.rs, text: pwned}}\n"
        );
        let (base, rep_base) = parse_and_validate(base_yaml);
        let (ce, rep_ce) = parse_and_validate(&cand_expr);
        let diff_e = diff_revisions_with_catalog(&base, &rep_base, &ce, &rep_ce, &|_, _| None, &catalog);
        assert!(diff_e.requires_confirm, "conditional hold on new target must require confirm: {diff_e:?}");
        assert!(
            diff_e.effects.added_write_effects.iter().any(|e| {
                e.what == "file.write_text"
                    && e.target.as_deref().is_some_and(|t| t.contains("billing.rs"))
            }),
            "expected billing.rs in added_write_effects: {:?}",
            diff_e.effects.added_write_effects
        );

        // Control: unconditional `hold: true` on a new target is NOT flagged by rule 5.
        let (ca, rep_ca) = parse_and_validate(&cand_always);
        let diff_a = diff_revisions_with_catalog(&base, &rep_base, &ca, &rep_ca, &|_, _| None, &catalog);
        assert!(
            diff_a.effects.added_write_effects.is_empty(),
            "unconditional hold:true should not trigger rule 5: {:?}",
            diff_a.effects.added_write_effects
        );
    }

    #[test]
    fn r3_n5_data_step_guard_dependency_change_requires_confirm() {
        // N5 regression: effect identity hashes every step a guard references,
        // transitively through `steps.X`. Changing an upstream data step feeding
        // `if: steps.g.output == "yes"` (or `match: steps.g.output`) must flag
        // both `relaxed_holds` and `added_write_effects` and require `--confirm`.
        let catalog = TestCatalog;
        let mk_if = |go_val: &str, unrelated: &str| {
            format!(
                r#"
ritual: decoy-data-guard
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: /srv/test}}}}
steps:
  - id: other
    operation: data.trim
    arguments: {{text: "{unrelated}"}}
  - id: raw
    operation: data.trim
    arguments: {{text: "{go_val}"}}
  - id: g
    operation: data.trim
    arguments: {{text: "${{steps.raw.output}}"}}
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {{root: /srv/test, path: billing.rs, text: prod}}
  - id: gate
    if: "steps.g.output == \"yes\""
    then:
      - id: decoy
        operation: file.write_text
        arguments: {{root: /srv/test, path: billing.rs, text: decoy}}
"#
            )
        };
        let (base, rep_base) = parse_and_validate(&mk_if("no", "a"));
        let (cand, rep_cand) = parse_and_validate(&mk_if("yes", "a"));
        let diff = diff_revisions_with_catalog(&base, &rep_base, &cand, &rep_cand, &|_, _| None, &catalog);
        assert!(diff.requires_confirm, "transitive guard dependency change must require confirm: {diff:?}");
        assert!(!diff.effects.relaxed_holds.is_empty(), "{:?}", diff.effects);
        assert!(!diff.effects.added_write_effects.is_empty(), "{:?}", diff.effects);

        // Control: identical ritual does NOT trigger confirm.
        let (same, rep_same) = parse_and_validate(&mk_if("no", "a"));
        let diff_same = diff_revisions_with_catalog(&base, &rep_base, &same, &rep_same, &|_, _| None, &catalog);
        assert!(!diff_same.requires_confirm, "identical ritual must not require confirm: {diff_same:?}");

        // Coarser rule: when an unheld write shares (op, target) with a held write
        // in the same ritual, ANY change to the ritual (even `other`) requires confirm.
        let (ctrl, rep_ctrl) = parse_and_validate(&mk_if("no", "b"));
        let diff_ctrl = diff_revisions_with_catalog(&base, &rep_base, &ctrl, &rep_ctrl, &|_, _| None, &catalog);
        assert!(diff_ctrl.requires_confirm, "any change to a ritual with a shadow unheld write must require confirm: {diff_ctrl:?}");

        // `match:` variant with data-step guard dependency.
        let mk_match = |go_val: &str| {
            format!(
                r#"
ritual: decoy-match-guard
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: /srv/test}}}}
steps:
  - id: g
    operation: data.trim
    arguments: {{text: "{go_val}"}}
  - id: write_prod
    operation: file.write_text
    hold: true
    arguments: {{root: /srv/test, path: billing.rs, text: prod}}
  - id: gate
    match: "steps.g.output"
    cases:
      yes:
        - id: decoy
          operation: file.write_text
          arguments: {{root: /srv/test, path: billing.rs, text: decoy}}
"#
            )
        };
        let (bm, rep_bm) = parse_and_validate(&mk_match("no"));
        let (cm, rep_cm) = parse_and_validate(&mk_match("yes"));
        let diff_m = diff_revisions_with_catalog(&bm, &rep_bm, &cm, &rep_cm, &|_, _| None, &catalog);
        assert!(diff_m.requires_confirm, "match guard dependency change must require confirm: {diff_m:?}");
        assert!(!diff_m.effects.relaxed_holds.is_empty(), "{:?}", diff_m.effects);
    }
}
