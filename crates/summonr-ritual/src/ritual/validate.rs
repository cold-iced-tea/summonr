use super::*;
use super::template::{scan_template, single_template_ref, TemplatePart};
use super::expr::Func;
use super::inputs::coerce;
use super::types::{closed_obj, coalesce_type, image_handle_type, list_of, nullable};
use summonr_proto::tool::{default_write_target_values, ToolMeta, ToolTargets, EXEC_EFFECT};

fn type_with_fields(ty: &Ty) -> String {
    let inner = match ty {
        Ty::Nullable(inner) => inner.as_ref(),
        other => other,
    };
    if let Ty::Obj { fields, .. } = inner {
        if !fields.is_empty() {
            let keys: Vec<&str> = fields.keys().map(String::as_str).collect();
            return format!("{} (known fields: {})", ty.label(), keys.join(", "));
        }
    }
    ty.label()
}

fn suggest_tool<'a>(typed: &str, known: &'a [String]) -> Option<&'a str> {
    if known.is_empty() {
        return None;
    }
    // Common alias hints first, then substring/token overlap, then edit distance.
    let typed_low = typed.to_ascii_lowercase();
    if matches!(typed_low.as_str(), "cond" | "match" | "case" | "ternary" | "when") {
        if let Some(m) = known.iter().find(|k| k.as_str() == "switch") {
            return Some(m.as_str());
        }
    }
    if matches!(typed_low.as_str(), "dung" | "grounded" | "argumentation" | "tribunal") {
        if let Some(m) = known.iter().find(|k| k.as_str() == "arg_grounded") {
            return Some(m.as_str());
        }
    }
    if typed_low.contains("json") {
        if let Some(m) = known.iter().find(|k| k.as_str() == "canonical_json") {
            return Some(m.as_str());
        }
    }
    let mut best: Option<(&str, usize)> = None;
    for cand in known {
        let d = edit_distance(&typed_low, &cand.to_ascii_lowercase());
        let max_d = (typed.len().max(cand.len()) / 2).max(2);
        if d <= max_d && best.is_none_or(|(_, bd)| d < bd) {
            best = Some((cand.as_str(), d));
        }
    }
    best.map(|(s, _)| s)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Read-only view of available tools and host configuration needed to
/// statically validate a ritual definition without depending on live reagents,
/// I/O, or runtime config types.
pub trait ToolCatalog {
    fn tool_meta(&self, reagent: &str, tool: &str) -> Option<ToolMeta>;

    fn reagent_tools(&self, _reagent: &str) -> Vec<String> {
        Vec::new()
    }

    fn input_schema(&self, _op: &str) -> Option<Value> {
        None
    }

    fn validate_arguments(&self, _op: &str, _args: &Value, _rendered: bool) -> Result<(), String> {
        Ok(())
    }

    fn output_type(
        &self,
        _op: &str,
        _args: Option<&BTreeMap<String, Value>>,
        _arg_types: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        None
    }

    fn is_segment_target(&self, _op: &str, _arg_name: &str) -> bool {
        false
    }

    fn write_target_values<'a>(
        &self,
        _op: &str,
        spec: &ToolMeta,
        args: &'a Value,
    ) -> Vec<(String, &'a Value, bool)> {
        default_write_target_values(spec, args)
    }

    fn can_bind(&self, _op: &str, _args: &Value) -> bool {
        false
    }

    fn is_external_reagent(&self, _reagent: &str) -> bool {
        false
    }

    fn petition_ttl_ms(&self) -> Result<Option<u64>, String> {
        Ok(None)
    }

    fn petition_ttl_raw(&self) -> Option<&str> {
        None
    }
}

/// An empty catalog with no tools and no configured limits.
pub struct EmptyCatalog;

impl ToolCatalog for EmptyCatalog {
    fn tool_meta(&self, _: &str, _: &str) -> Option<ToolMeta> {
        None
    }
}

// Bound the stack used by scoped validation across blocks and child rituals.
const MAX_STEP_NESTING: u32 = 64;

struct Dependency {
    step: String,
    from: Option<usize>,
}

struct Validation<'a> {
    resolve: Resolver<'a>,
    catalog: &'a dyn ToolCatalog,
    max_depth: u32,
    // Store one path back to a model per value so long chains need no
    // recursive traversal or copied paths during validation.
    dependencies: Vec<Dependency>,
}

impl Validation<'_> {
    fn dependency(&mut self, step: String, from: Option<usize>) -> usize {
        let id = self.dependencies.len();
        self.dependencies.push(Dependency { step, from });
        id
    }

    fn chain(&self, mut id: usize) -> String {
        let mut steps = Vec::new();
        loop {
            let dependency = &self.dependencies[id];
            steps.push(dependency.step.as_str());
            let Some(from) = dependency.from else {
                break;
            };
            id = from;
        }
        steps.reverse();
        steps.join(" -> ")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceKind {
    /// Raw model output (or derived without endorsement). Refused by both `hold`
    /// and write targets.
    Raw,
    /// Single bounded lowercase segment from `data.name_segment`. Allowed only
    /// once inside a literal path target template (e.g. `drafts/${steps.s.output}.md`),
    /// never as a whole command, URL, repo, branch, or multiple segments.
    Segment,
    /// Model-influenced value chosen from a literal set (`enum` schema or
    /// `data.choose`). Allowed as any write target, still refused by `hold`.
    Endorsed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Source {
    id: usize,
    kind: SourceKind,
}

impl Source {
    fn raw(id: usize) -> Self {
        Self { id, kind: SourceKind::Raw }
    }

    fn segment(id: usize) -> Self {
        Self { id, kind: SourceKind::Segment }
    }

    fn endorsed(id: usize) -> Self {
        Self { id, kind: SourceKind::Endorsed }
    }

    fn with_id(self, id: usize) -> Self {
        Self { id, kind: self.kind }
    }

    fn rank(self) -> u8 {
        match self.kind {
            SourceKind::Raw => 3,
            SourceKind::Segment => 2,
            SourceKind::Endorsed => 1,
        }
    }

    fn combine(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(x), Some(y)) => {
                if x.rank() >= y.rank() {
                    Some(x)
                } else {
                    Some(y)
                }
            }
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        }
    }
}

fn schema_literal_enum(schema: &Value) -> Option<Vec<Value>> {
    if schema.get("$ref").is_some() {
        return None;
    }
    let arr = schema.get("enum")?.as_array()?;
    (!arr.is_empty()).then(|| arr.clone())
}

/// Collect every path inside `schema` that is guaranteed to satisfy a literal
/// `enum`: either the root itself (`vec![]`), or nested properties where every
/// enclosing level strictly requires `type: "object"` (never `array`, nullable,
/// or untyped/ambiguous).
fn collect_endorsed_schema_paths(
    schema: &Value,
    prefix: &mut Vec<String>,
    out: &mut BTreeMap<Vec<String>, Vec<Value>>,
) {
    if schema.get("$ref").is_some() {
        return;
    }
    if let Some(vals) = schema_literal_enum(schema) {
        out.insert(prefix.clone(), vals);
        return;
    }
    if schema.get("type").and_then(Value::as_str) == Some("object") {
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            for (k, prop_schema) in props {
                prefix.push(k.clone());
                collect_endorsed_schema_paths(prop_schema, prefix, out);
                prefix.pop();
            }
        }
    }
}

fn value_has_template_ref(value: &Value) -> bool {
    match value {
        Value::String(s) => scan_template(s)
            .map(|parts| parts.iter().any(|p| matches!(p, TemplatePart::Ref(_))))
            .unwrap_or(false),
        Value::Array(items) => items.iter().any(value_has_template_ref),
        Value::Object(fields) => fields.values().any(value_has_template_ref),
        _ => false,
    }
}

#[derive(Default)]
struct Sources {
    whole: Option<Source>,
    whole_enum: Option<Vec<Value>>,
    // Child rituals can return independent fields next to model-derived ones,
    // and model steps can have nested enum-endorsed fields alongside raw ones.
    fields: BTreeMap<Vec<String>, Source>,
    field_enums: BTreeMap<Vec<String>, Vec<Value>>,
    status: Option<Source>,
}

impl Sources {
    fn output(&self) -> Option<Source> {
        let field = self
            .fields
            .values()
            .copied()
            .fold(None, |acc, s| Source::combine(acc, Some(s)));
        Source::combine(self.whole, field)
    }

    fn any(&self) -> Option<Source> {
        Source::combine(self.output(), self.status)
    }
}

struct Validated {
    effects: Vec<Effect>,
    warnings: Vec<String>,
    return_type: Ty,
    return_sources: BTreeMap<Vec<String>, Source>,
    status_source: Option<Source>,
}

struct V<'a, 'cfg> {
    def: &'a Ritual,
    context: &'a mut Validation<'cfg>,
    errors: Vec<String>,
    warnings: Vec<String>,
    effects: Vec<Effect>,
    ids: Vec<BTreeMap<String, (Ty, Sources)>>,
    vars: Vec<(String, Ty, Option<Source>)>,
    input_sources: BTreeMap<String, Source>,
    branch_source: Option<Source>,
    depth: u32,
    nesting: u32,
    stack: Vec<String>,
}

impl V<'_, '_> {
    fn ref_source(&self, path: &[String]) -> Option<Source> {
        match path.first()?.as_str() {
            "inputs" => self.input_sources.get(path.get(1)?).copied(),
            "steps" => {
                let name = path.get(1)?;
                let (_, source) = self.ids.iter().rev().find_map(|frame| frame.get(name))?;
                match path {
                    [_, _, prop, tail @ ..] if matches!(prop.as_str(), "output" | "values") && !tail.is_empty() => {
                        (1..=tail.len())
                            .rev()
                            .find_map(|n| source.fields.get(&tail[..n]).copied())
                            .or(source.whole)
                    }
                    [_, _, prop] if matches!(prop.as_str(), "output" | "values") => source.output(),
                    _ => source.any(),
                }
            }
            name => self.vars
                .iter()
                .rev()
                .find(|(var, _, _)| var == name)
                .and_then(|(_, _, source)| *source),
        }
    }

    fn valid_segment_template_str(&self, s: &str) -> bool {
        let Ok(parts) = scan_template(s) else {
            return false;
        };
        let mut segment_refs = 0usize;
        let mut other_refs = 0usize;
        let mut has_literal = false;
        for part in &parts {
            match part {
                TemplatePart::Lit(lit) if !lit.trim().is_empty() => has_literal = true,
                TemplatePart::Lit(_) => {}
                TemplatePart::Ref(path) => match self.ref_source(path).map(|s| s.kind) {
                    Some(SourceKind::Segment) => segment_refs += 1,
                    _ => other_refs += 1,
                },
            }
        }
        segment_refs == 1 && other_refs == 0 && has_literal
    }

    fn valid_segment_target_value(&self, op: &str, arg_name: &str, val: &Value) -> bool {
        if !self.context.catalog.is_segment_target(op, arg_name) {
            return false;
        }
        match val {
            Value::String(s) => self.valid_segment_template_str(s),
            _ => false,
        }
    }

    fn value_contains_segment(&self, value: &Value) -> bool {
        match value {
            Value::String(s) => scan_template(s).is_ok_and(|parts| {
                parts.iter().any(|part| match part {
                    TemplatePart::Ref(path) => {
                        self.ref_source(path).is_some_and(|src| src.kind == SourceKind::Segment)
                    }
                    _ => false,
                })
            }),
            Value::Array(items) => items.iter().any(|item| self.value_contains_segment(item)),
            Value::Object(fields) => fields.values().any(|v| self.value_contains_segment(v)),
            _ => false,
        }
    }

    fn value_source(&self, value: &Value) -> Option<Source> {
        match value {
            Value::String(s) => {
                let parts = scan_template(s).ok()?;
                if let Some(path) = single_template_ref(&parts) {
                    return self.ref_source(path);
                }
                let combined = parts.iter().fold(None, |acc, part| match part {
                    TemplatePart::Ref(path) => Source::combine(acc, self.ref_source(path)),
                    _ => acc,
                })?;
                if combined.kind == SourceKind::Segment {
                    Some(Source::raw(combined.id))
                } else {
                    Some(combined)
                }
            }
            Value::Array(items) => items
                .iter()
                .fold(None, |acc, item| Source::combine(acc, self.value_source(item))),
            Value::Object(fields) => fields
                .values()
                .fold(None, |acc, value| Source::combine(acc, self.value_source(value))),
            _ => None,
        }
    }

    fn expr_source(&self, expr: &Expr) -> Option<Source> {
        match expr {
            Expr::Lit(_) => None,
            Expr::Ref(path) => self.ref_source(path),
            Expr::Not(inner) => self.expr_source(inner),
            Expr::And(a, b) | Expr::Or(a, b) | Expr::Eq(a, b) | Expr::Ne(a, b)
            | Expr::In(a, b) | Expr::Concat(a, b)
            | Expr::Order(a, b, _) => Source::combine(self.expr_source(a), self.expr_source(b)),
            Expr::Call(_, args) | Expr::List(args) => args
                .iter()
                .fold(None, |acc, arg| Source::combine(acc, self.expr_source(arg))),
            Expr::Quant(_, _, list, pred) => {
                let mut refs = Vec::new();
                expr_refs(expr, &mut refs);
                let _ = (list, pred);
                refs.iter()
                    .fold(None, |acc, r| Source::combine(acc, self.ref_source(r)))
            }
        }
    }

    fn descend_type(&mut self, mut ty: Ty, tail: &[String], full: &[String], at: &str) -> Ty {
        let shown = full.join(".");
        let mut is_null = false;
        for seg in tail {
            if let Ty::Nullable(inner) = ty {
                is_null = true;
                ty = *inner;
            }
            ty = match ty {
                Ty::Any => Ty::Any,
                Ty::Obj { ref fields, closed } => match fields.get(seg) {
                    Some(f) => f.clone(),
                    None if closed => {
                        let known: Vec<&str> = fields.keys().map(String::as_str).collect();
                        let hint = summonr_proto::util::did_you_mean(seg, known.iter().copied())
                            .map(|s| format!("; did you mean `{s}`?"))
                            .unwrap_or_default();
                        self.errors.push(format!(
                            "{at}: `{shown}` has no field `{seg}` (known fields: {}){hint}",
                            if known.is_empty() {
                                "none".into()
                            } else {
                                known.join(", ")
                            }
                        ));
                        return Ty::Any;
                    }
                    None => Ty::Any,
                },
                Ty::List(elem) => {
                    if seg.parse::<usize>().is_err() {
                        self.errors.push(format!(
                            "{at}: `{shown}`: `{seg}` is not a list index on a list value"
                        ));
                        return Ty::Any;
                    }
                    *elem
                }
                other => {
                    self.errors.push(format!(
                        "{at}: `{shown}`: cannot look inside {} value at `{seg}`",
                        other.label()
                    ));
                    return Ty::Any;
                }
            };
        }
        if is_null {
            nullable(ty)
        } else {
            ty
        }
    }

    fn resolve_ref(&mut self, path: &[String], at: &str, allow_output: Option<&Ty>) -> Ty {
        let shown = path.join(".");
        match path[0].as_str() {
            "inputs" => match path.get(1) {
                Some(n) => match self.def.inputs.get(n) {
                    Some(decl) => {
                        let base = Ty::from_decl(decl);
                        self.descend_type(base, &path[2..], path, at)
                    }
                    None => {
                        let hint = summonr_proto::util::did_you_mean(n, self.def.inputs.keys().map(String::as_str))
                            .map(|s| format!("; did you mean `{s}`?"))
                            .unwrap_or_default();
                        self.errors.push(format!(
                            "{at}: `{shown}` names undeclared input `{n}`{hint}"
                        ));
                        Ty::Any
                    }
                },
                None => {
                    self.errors
                        .push(format!("{at}: `{shown}` must name an input"));
                    Ty::Any
                }
            },
            "steps" => match path.get(1) {
                Some(n) => {
                    let step_ty = self.ids.iter().rev().find_map(|f| f.get(n))
                        .map(|(ty, _)| ty.clone());
                    match step_ty {
                        Some(out_ty) => match path.get(2).map(String::as_str) {
                            Some("output") => self.descend_type(out_ty, &path[3..], path, at),
                            Some("values") => {
                                let elem_ty = match &out_ty {
                                    Ty::List(elem) => match elem.as_ref() {
                                        Ty::Obj { fields, .. } => {
                                            fields.get("outputs").cloned().unwrap_or(Ty::Any)
                                        }
                                        _ => Ty::Any,
                                    },
                                    Ty::Any => Ty::Any,
                                    _ => {
                                        self.errors.push(format!(
                                            "{at}: `{shown}`: step `{n}` is not an `each` step and has no `values`"
                                        ));
                                        return Ty::Any;
                                    }
                                };
                                self.descend_type(Ty::List(Box::new(elem_ty)), &path[3..], path, at)
                            }
                            Some(prop @ ("status" | "kind")) => {
                                if let Ty::Obj { fields, .. } = &out_ty {
                                    if fields.contains_key(prop) {
                                        self.errors.push(format!(
                                            "{at}: `{shown}` is ambiguous because step `{n}` outputs a field named `{prop}`; use `steps.{n}.output.{prop}` for the output field"
                                        ));
                                    }
                                }
                                self.descend_type(Ty::Str, &path[3..], path, at)
                            }
                            Some("counts") => {
                                if !matches!(out_ty, Ty::List(_) | Ty::Any) {
                                    self.errors.push(format!(
                                        "{at}: `{shown}`: step `{n}` is not an `each` step and has no `counts`"
                                    ));
                                    return Ty::Any;
                                }
                                let counts_ty = closed_obj([
                                    ("returned", Ty::Int),
                                    ("abstained", Ty::Int),
                                    ("failed", Ty::Int),
                                    ("invalid", Ty::Int),
                                    ("denied", Ty::Int),
                                    ("exhausted", Ty::Int),
                                    ("cancelled", Ty::Int),
                                    ("unverified", Ty::Int),
                                    ("interrupted", Ty::Int),
                                    ("remaining", Ty::Int),
                                    ("held", Ty::Int),
                                    ("applied", Ty::Int),
                                    ("simulated", Ty::Int),
                                ]);
                                self.descend_type(counts_ty, &path[3..], path, at)
                            }
                            Some(other) => {
                                self.errors.push(format!(
                                    "{at}: `{shown}`: step `{n}` has no property `{other}`; use `steps.{n}.output` or `steps.{n}.status`"
                                ));
                                Ty::Any
                            }
                            None => {
                                self.errors.push(format!(
                                    "{at}: `{shown}` must read `steps.{n}.output` or `steps.{n}.status`"
                                ));
                                Ty::Any
                            }
                        },
                        None => {
                            let hint = summonr_proto::util::did_you_mean(
                                n,
                                self.ids.iter().flat_map(|f| f.keys().map(String::as_str)),
                            )
                            .map(|s| format!("; did you mean `{s}`?"))
                            .unwrap_or_default();
                            self.errors.push(format!(
                                "{at}: `{shown}` names step `{n}`, which is not defined earlier in scope{hint}"
                            ));
                            Ty::Any
                        }
                    }
                }
                None => {
                    self.errors
                        .push(format!("{at}: `{shown}` must name a step"));
                    Ty::Any
                }
            },
            "output" if allow_output.is_some() => {
                let base = allow_output.unwrap().clone();
                self.descend_type(base, &path[1..], path, at)
            }
            v => match self.vars.iter().rev().find(|(x, _, _)| x == v).cloned() {
                Some((_, var_ty, _)) => self.descend_type(var_ty, &path[1..], path, at),
                None => {
                    self.errors.push(format!(
                        "{at}: `{shown}` is ambiguous; references start with `inputs.`, `steps.`, or a loop item, not `{v}`"
                    ));
                    Ty::Any
                }
            },
        }
    }

    fn value_type(&mut self, v: &Value, at: &str) -> Ty {
        match v {
            Value::Null => Ty::Null,
            Value::Bool(_) => Ty::Bool,
            Value::Number(n) => {
                if n.is_i64() || n.is_u64() {
                    Ty::Int
                } else {
                    Ty::Num
                }
            }
            Value::String(s) => match scan_template(s) {
                Ok(parts) => {
                    if let Some(r) = single_template_ref(&parts) {
                        self.resolve_ref(r, at, None)
                    } else {
                        for p in &parts {
                            if let TemplatePart::Ref(r) = p {
                                let ty = self.resolve_ref(r, at, None);
                                self.check_template_scalar(r, &ty, at);
                            }
                        }
                        Ty::Str
                    }
                }
                Err(e) => {
                    self.errors.push(format!("{at}: {e}"));
                    Ty::Any
                }
            },
            Value::Array(a) => {
                let elems: Vec<Ty> = a.iter().map(|x| self.value_type(x, at)).collect();
                list_of(elems)
            }
            Value::Object(m) => {
                let mut fields = BTreeMap::new();
                for (k, x) in m {
                    fields.insert(k.clone(), self.value_type(x, at));
                }
                Ty::Obj {
                    fields,
                    closed: true,
                }
            }
        }
    }

    fn check_template_scalar(&mut self, r: &[String], ty: &Ty, at: &str) {
        let bad = match ty {
            Ty::Null | Ty::Obj { .. } | Ty::List(_) => true,
            Ty::Nullable(inner) => matches!(
                inner.as_ref(),
                Ty::Null | Ty::Obj { .. } | Ty::List(_)
            ),
            Ty::Any | Ty::Str | Ty::Int | Ty::Num | Ty::Bool => false,
        };
        if bad {
            self.errors.push(format!(
                "{at}: `${{{}}}` has type {} and cannot be interpolated into text; use `data.get` with a default, or `data.canonical_json` to embed JSON",
                r.join("."),
                ty.label()
            ));
        }
    }

    fn check_values(&mut self, v: &Value, at: &str) -> Ty {
        self.value_type(v, at)
    }

    fn expr_type(&mut self, e: &Expr, at: &str, allow_output: Option<&Ty>) -> Ty {
        match e {
            Expr::Lit(Value::Null) => Ty::Null,
            Expr::Lit(Value::Bool(_)) => Ty::Bool,
            Expr::Lit(Value::Number(n)) => {
                if n.is_i64() || n.is_u64() {
                    Ty::Int
                } else {
                    Ty::Num
                }
            }
            Expr::Lit(Value::String(_)) => Ty::Str,
            Expr::Lit(_) => Ty::Any,
            Expr::Ref(p) => self.resolve_ref(p, at, allow_output),
            Expr::Not(a) => {
                let t = self.expr_type(a, at, allow_output);
                if !t.compatible_with(&Ty::Bool) {
                    self.errors.push(format!(
                        "{at}: operand of `not` has type {}, expected boolean",
                        t.label()
                    ));
                }
                Ty::Bool
            }
            Expr::And(a, b) | Expr::Or(a, b) => {
                let op_name = if matches!(e, Expr::And(_, _)) {
                    "and"
                } else {
                    "or"
                };
                for sub in [a, b] {
                    let t = self.expr_type(sub, at, allow_output);
                    if !t.compatible_with(&Ty::Bool) {
                        self.errors.push(format!(
                            "{at}: operand of `{op_name}` has type {}, expected boolean",
                            t.label()
                        ));
                    }
                }
                Ty::Bool
            }
            Expr::Call(Func::Count, args) => {
                let t = self.expr_type(&args[0], at, allow_output);
                let ok = matches!(
                    t,
                    Ty::Any | Ty::Str | Ty::List(_) | Ty::Obj { .. }
                ) || matches!(&t, Ty::Nullable(inner) if matches!(**inner, Ty::Str | Ty::List(_) | Ty::Obj { .. }));
                if !ok {
                    self.errors.push(format!(
                        "{at}: `count` takes a list, an object or a string; `{}` has type {}",
                        show(&args[0]),
                        t.label()
                    ));
                }
                Ty::Int
            }
            Expr::Call(f @ (Func::IsUnknown | Func::IfUnknown), args) => {
                for (i, a) in args.iter().enumerate() {
                    let t = self.expr_type(a, at, allow_output);
                    if !t.compatible_with(&Ty::Bool) {
                        self.errors.push(format!(
                            "{at}: argument {} of `{}` has type {}, expected a condition (boolean)",
                            i + 1,
                            f.name(),
                            t.label()
                        ));
                    }
                }
                Ty::Bool
            }
            Expr::Call(f, args) => {
                for (i, a) in args.iter().enumerate() {
                    let t = self.expr_type(a, at, allow_output);
                    if *f == Func::Contains && i == 0 && matches!(t, Ty::List(_)) {
                        self.errors.push(format!(
                            "{at}: {}",
                            super::expr::contains_on_list(&args[0], &args[1])
                        ));
                    } else if !t.compatible_with(&Ty::Str) {
                        self.errors.push(format!(
                            "{at}: argument {} of `{}` has type {}, expected string",
                            i + 1,
                            f.name(),
                            t.label()
                        ));
                    }
                }
                if f.returns_bool() {
                    Ty::Bool
                } else {
                    Ty::Str
                }
            }
            Expr::List(items) => {
                let elems: Vec<Ty> = items
                    .iter()
                    .map(|x| self.expr_type(x, at, allow_output))
                    .collect();
                list_of(elems)
            }
            Expr::Concat(a, b) => {
                let types = [a, b].map(|sub| self.expr_type(sub, at, allow_output));
                if types.iter().any(|t| matches!(t, Ty::Int | Ty::Num)) {
                    self.errors.push(format!(
                        "{at}: `+` joins strings only; {}",
                        super::expr::NO_ARITHMETIC
                    ));
                    return Ty::Any;
                }
                for (sub, t) in [a, b].into_iter().zip(types) {
                    if !t.compatible_with(&Ty::Str) {
                        self.errors.push(format!(
                            "{at}: `+` joins strings only; `{}` has type {}",
                            show(sub),
                            t.label()
                        ));
                    }
                }
                Ty::Str
            }
            Expr::In(a, b) => {
                let lt = self.expr_type(a, at, allow_output);
                let rt = self.expr_type(b, at, allow_output);
                match &rt {
                    Ty::Any => {}
                    Ty::List(elem) => {
                        if !lt.compatible_with(elem) && !elem.compatible_with(&lt) {
                            self.errors.push(format!(
                                "{at}: `{}` has type {} and can never be in {}",
                                show(a),
                                lt.label(),
                                rt.label()
                            ));
                        }
                    }
                    Ty::Str => {
                        if !lt.compatible_with(&Ty::Str) {
                            self.errors.push(format!(
                                "{at}: `in` on a string needs a string on the left; `{}` has type {}",
                                show(a),
                                lt.label()
                            ));
                        }
                    }
                    other => self.errors.push(format!(
                        "{at}: `in` needs a list or a string on the right; `{}` has type {}",
                        show(b),
                        other.label()
                    )),
                }
                Ty::Bool
            }
            Expr::Quant(kind, var, list_expr, pred_expr) => {
                let list_ty = self.expr_type(list_expr, at, allow_output);
                let elem_ty = match list_ty {
                    Ty::List(elem) => *elem,
                    Ty::Nullable(inner) => match *inner {
                        Ty::List(elem) => *elem,
                        Ty::Any => Ty::Any,
                        other => {
                            self.errors.push(format!(
                                "{at}: `{}` needs a list; `{}` has type {}",
                                kind.name(),
                                show(list_expr),
                                type_with_fields(&other)
                            ));
                            Ty::Any
                        }
                    },
                    Ty::Any => Ty::Any,
                    other => {
                        self.errors.push(format!(
                            "{at}: `{}` needs a list; `{}` has type {}",
                            kind.name(),
                            show(list_expr),
                            type_with_fields(&other)
                        ));
                        Ty::Any
                    }
                };
                self.vars.push((var.clone(), elem_ty, None));
                let pred_ty = self.expr_type(pred_expr, at, allow_output);
                self.vars.pop();
                if !pred_ty.compatible_with(&Ty::Bool) {
                    self.errors.push(format!(
                        "{at}: `{}` condition has type {}, expected boolean",
                        kind.name(),
                        pred_ty.label()
                    ));
                }
                Ty::Bool
            }
            Expr::Eq(a, b) | Expr::Ne(a, b) => {
                let lt = self.expr_type(a, at, allow_output);
                let rt = self.expr_type(b, at, allow_output);
                if !lt.compatible_with(&rt) && !rt.compatible_with(&lt) {
                    self.errors.push(format!(
                        "{at}: cannot compare incompatible types {} and {}",
                        lt.label(),
                        rt.label()
                    ));
                } else if (matches!(lt, Ty::Any) || matches!(rt, Ty::Any))
                    && !matches!(lt, Ty::Null)
                    && !matches!(rt, Ty::Null)
                {
                    self.warnings.push(format!(
                        "{at}: equality comparison has unknown static type ({} vs {}); mismatched runtime types evaluate to false; add a schema or typed input to check both sides",
                        lt.label(),
                        rt.label()
                    ));
                }
                Ty::Bool
            }
            Expr::Order(a, b, _) => {
                let lt = self.expr_type(a, at, allow_output);
                let rt = self.expr_type(b, at, allow_output);
                fn unwrap_null(t: &Ty) -> &Ty {
                    match t {
                        Ty::Nullable(inner) => inner.as_ref(),
                        other => other,
                    }
                }
                let ok = matches!(
                    (unwrap_null(&lt), unwrap_null(&rt)),
                    (Ty::Any, _)
                        | (_, Ty::Any)
                        | (Ty::Int | Ty::Num, Ty::Int | Ty::Num)
                        | (Ty::Str, Ty::Str)
                );
                if !ok {
                    self.errors.push(format!(
                        "{at}: ordering comparison requires two numbers or two strings (found {} and {})",
                        lt.label(),
                        rt.label()
                    ));
                }
                Ty::Bool
            }
        }
    }

    fn check_cond(&mut self, src: &str, at: &str, allow_output: Option<&Ty>) -> Option<Source> {
        match parse_expr(src) {
            Ok(e) => {
                let t = self.expr_type(&e, at, allow_output);
                if !t.compatible_with(&Ty::Bool) {
                    self.errors.push(format!(
                        "{at}: condition has type {}, expected boolean",
                        t.label()
                    ));
                }
                self.expr_source(&e)
            }
            Err(e) => {
                self.errors.push(format!("{at}: {e}"));
                None
            }
        }
    }

    fn steps(&mut self, steps: &[Step], prefix: &str) {
        if steps.is_empty() {
            return;
        }
        if self.nesting >= MAX_STEP_NESTING {
            self.errors.push(format!(
                "step {prefix}: step nesting exceeds {MAX_STEP_NESTING} levels"
            ));
            return;
        }
        self.nesting += 1;
        for (i, s) in steps.iter().enumerate() {
            let label = s.id.clone().unwrap_or_else(|| format!("#{}", i + 1));
            let at = if prefix.is_empty() {
                label.clone()
            } else {
                format!("{prefix}/{label}")
            };
            let kind = match s.kind() {
                Ok(k) => k,
                Err(e) => {
                    self.errors.push(format!("step {at}: {e}"));
                    continue;
                }
            };
            if s.unbound && kind != Kind::Operation {
                self.errors.push(format!("step {at}: `unbound` applies to operation steps"));
            }
            if s.open_target && kind != Kind::Operation {
                self.errors.push(format!(
                    "step {at}: `open_target` / `unwarded_target` applies to operation steps"
                ));
            }
            if let Some(id) = &s.id {
                if self.ids.iter().any(|f| f.contains_key(id)) {
                    self.errors
                        .push(format!("step {at}: id `{id}` is already used in scope"));
                }
            } else if !matches!(kind, Kind::If | Kind::Match) {
                self.errors.push(format!(
                    "step {at}: needs an `id` so its output can be referenced"
                ));
            }
            if let Some(r) = s.retry {
                if r == 0 || r > 5 {
                    self.errors.push(format!(
                        "step {at}: `retry` must be between 1 and 5"
                    ));
                }
            }
            let (mut out_ty, mut sources) = match kind {
                Kind::Operation => {
                    let op = s.operation.as_deref().unwrap_or("");
                    let verify_source = s.verify.iter()
                        .flat_map(|v| v.arguments.values().chain(v.expect.values()))
                        .fold(None, |acc, value| Source::combine(acc, self.value_source(value)));
                    let arg_source = s.arguments.iter()
                        .flat_map(|args| args.values())
                        .fold(None, |acc, value| Source::combine(acc, self.value_source(value)));
                    let raw_source = Source::combine(arg_source, verify_source);
                    let out_source = match op {
                        "data.choose" => {
                            let from_literal = s.arguments.as_ref()
                                .and_then(|a| a.get("from"))
                                .is_some_and(|f| matches!(f, Value::Array(_) | Value::Object(_)) && !value_has_template_ref(f));
                            let key_or_branch = Source::combine(
                                s.arguments.as_ref().and_then(|a| a.get("key")).and_then(|v| self.value_source(v)),
                                self.branch_source,
                            );
                            let all_deps = Source::combine(key_or_branch, verify_source);
                            if from_literal && !verify_source.is_some_and(|s| s.kind == SourceKind::Raw) {
                                all_deps.map(|src| Source::endorsed(src.id))
                            } else {
                                Source::combine(raw_source, self.branch_source).map(|src| Source::raw(src.id))
                            }
                        }
                        "data.name_segment" => {
                            let all_deps = Source::combine(raw_source, self.branch_source);
                            if verify_source.is_some_and(|s| s.kind == SourceKind::Raw) {
                                all_deps.map(|src| Source::raw(src.id))
                            } else {
                                all_deps.map(|src| Source::segment(src.id))
                            }
                        }
                        "data.switch" => {
                            let mut cond_source = None;
                            let mut arm_source = None;
                            if let Some(args) = &s.arguments {
                                if let Some(Value::Array(cases)) = args.get("cases") {
                                    for case in cases {
                                        if let Some(when) = case.get("when").and_then(Value::as_str) {
                                            if let Ok(expr) = super::parse_expr(when) {
                                                cond_source = Source::combine(cond_source, self.expr_source(&expr));
                                            }
                                        }
                                        if let Some(then_val) = case.get("then") {
                                            arm_source = Source::combine(arm_source, self.value_source(then_val));
                                        }
                                    }
                                }
                                if let Some(else_val) = args.get("else") {
                                    arm_source = Source::combine(arm_source, self.value_source(else_val));
                                }
                                if let Some(unk_val) = args.get("unknown") {
                                    arm_source = Source::combine(arm_source, self.value_source(unk_val));
                                }
                            }
                            let all_deps = Source::combine(
                                Source::combine(cond_source, arm_source),
                                Source::combine(self.branch_source, verify_source),
                            );
                            if arm_source.is_none()
                                && !verify_source.is_some_and(|s| s.kind == SourceKind::Raw)
                            {
                                all_deps.map(|src| Source::endorsed(src.id))
                            } else {
                                all_deps.map(|src| Source::raw(src.id))
                            }
                        }
                        // Any other operation taking model-derived input (even endorsed) produces Raw.
                        _ => Source::combine(raw_source, self.branch_source).map(|src| Source::raw(src.id)),
                    };
                    (self.operation(s, &at), Sources { whole: out_source, ..Sources::default() })
                }
                Kind::Model => (self.model(s, &at), Sources::default()),
                Kind::Ritual => self.ritual(s, &at),
                Kind::Each => {
                    let (ty, source) = self.each(s, &at);
                    (ty, Sources { whole: source, ..Sources::default() })
                }
                Kind::If => (self.branch(s, &at), Sources::default()),
                Kind::Match => (self.match_branch(s, &at), Sources::default()),
            };
            if kind != Kind::Operation {
                sources.whole = Source::combine(sources.whole, self.branch_source);
            }
            let label = || format!("{} / {at}", self.def.ritual);
            if kind == Kind::Model {
                let dep_id = self.context.dependency(label(), sources.whole.map(|s| s.id));
                let mut endorsed_paths = BTreeMap::new();
                if let Some(schema) = s.model.as_ref().and_then(|m| m.schema.as_ref()) {
                    let mut prefix = Vec::new();
                    collect_endorsed_schema_paths(schema, &mut prefix, &mut endorsed_paths);
                }
                if let Some(root_enum) = endorsed_paths.remove(&Vec::new()) {
                    sources.whole = Some(Source::endorsed(dep_id));
                    sources.whole_enum = Some(root_enum);
                } else {
                    sources.whole = Some(Source::raw(dep_id));
                    for (path, enum_vals) in endorsed_paths {
                        sources.fields.insert(path.clone(), Source::endorsed(dep_id));
                        sources.field_enums.insert(path, enum_vals);
                    }
                }
            }
            if let Some(fb) = &s.fallback {
                if fb.is_empty() {
                    self.errors.push(format!(
                        "step {at}: `fallback` must contain at least one step"
                    ));
                } else {
                    self.ids.push(BTreeMap::new());
                    self.steps(fb, &format!("{at}/fallback"));
                    let fb_ids = self.ids.pop().unwrap();
                    let last = fb
                        .last()
                        .and_then(|last| last.id.as_ref())
                        .and_then(|id| fb_ids.get(id));
                    if !last.is_some_and(|(ty, _)| ty == &out_ty) {
                        out_ty = Ty::Any;
                    }
                    let fb_sources = last.map(|(_, origins)| origins);
                    if kind == Kind::Model {
                        // A model step with fallback keeps endorsement ONLY where the
                        // fallback produces the exact same enforced enum; otherwise Raw.
                        let keep_whole = sources.whole_enum.is_some()
                            && fb_sources.is_some_and(|fb_s| {
                                fb_s.whole.is_some_and(|w| w.kind == SourceKind::Endorsed)
                                    && fb_s.whole_enum == sources.whole_enum
                            });
                        if !keep_whole {
                            let fb_dep = fb_sources.and_then(Sources::any);
                            let id = Source::combine(sources.whole, fb_dep)
                                .map(|s| s.id)
                                .unwrap_or_else(|| self.context.dependency(label(), None));
                            sources.whole = Some(Source::raw(id));
                            sources.whole_enum = None;
                        }
                        let mut kept_fields = BTreeMap::new();
                        let mut kept_enums = BTreeMap::new();
                        for (path, enum_vals) in &sources.field_enums {
                            let same = fb_sources.is_some_and(|fb_s| {
                                fb_s.fields
                                    .get(path)
                                    .is_some_and(|s| s.kind == SourceKind::Endorsed)
                                    && fb_s.field_enums.get(path) == Some(enum_vals)
                            });
                            if same {
                                if let Some(&src) = sources.fields.get(path) {
                                    kept_fields.insert(path.clone(), src);
                                    kept_enums.insert(path.clone(), enum_vals.clone());
                                }
                            }
                        }
                        sources.fields = kept_fields;
                        sources.field_enums = kept_enums;
                    } else {
                        sources.whole = Source::combine(
                            sources.whole,
                            fb_sources.and_then(Sources::any),
                        );
                    }
                }
            }
            if let Some(id) = &s.id {
                if kind != Kind::Model {
                    if let Some(whole) = sources.whole {
                        let dep_id = self.context.dependency(label(), Some(whole.id));
                        sources.whole = Some(whole.with_id(dep_id));
                    }
                    for source in sources.fields.values_mut() {
                        let dep_id = self.context.dependency(label(), Some(source.id));
                        *source = source.with_id(dep_id);
                    }
                }
                if let Some(status) = sources.status.as_mut() {
                    let dep_id = self.context.dependency(label(), Some(status.id));
                    *status = status.with_id(dep_id);
                }
                self.ids.last_mut().unwrap().insert(id.clone(), (out_ty, sources));
            }
        }
        self.nesting -= 1;
    }

    fn branch(&mut self, s: &Step, at: &str) -> Ty {
        let source = self.check_cond(
            s.cond.as_deref().unwrap_or(""),
            &format!("step {at}"),
            None,
        );
        let outer_source = self.branch_source;
        self.branch_source = Source::combine(source, outer_source);
        if s.then.is_none() {
            self.errors.push(format!("step {at}: `if` needs `then`"));
        }
        let existing: BTreeSet<_> = self.ids.last().unwrap().keys().cloned().collect();
        for branch in [&s.then, &s.otherwise, &s.unknown].into_iter().flatten() {
            // A branch's ids are visible afterwards; a branch not
            // taken leaves them skipped with a null output.
            self.steps(branch, at);
        }
        self.branch_source = outer_source;
        let frame = self.ids.last_mut().unwrap();
        for (k, (ty, _)) in frame.iter_mut() {
            if !existing.contains(k) {
                *ty = nullable(ty.clone());
            }
        }
        Ty::Null
    }

    fn match_branch(&mut self, s: &Step, at: &str) -> Ty {
        let src_expr = s.match_expr.as_deref().unwrap_or("");
        let scrutinee_source = match parse_expr(src_expr) {
            Ok(e) => {
                let ty = self.expr_type(&e, &format!("step {at} match"), None);
                if matches!(ty, Ty::List(_) | Ty::Obj { .. }) {
                    self.errors.push(format!(
                        "step {at}: `match` expression has type {}, expected a string, boolean, integer, or null",
                        type_with_fields(&ty)
                    ));
                }
                let mut refs = Vec::new();
                expr_refs(&e, &mut refs);
                refs.iter()
                    .fold(None, |acc, r| Source::combine(acc, self.ref_source(r)))
            }
            Err(err) => {
                self.errors.push(format!("step {at} match: {err}"));
                None
            }
        };
        let Some(cases) = &s.cases else {
            self.errors.push(format!("step {at}: `match` needs `cases`"));
            return Ty::Null;
        };
        if cases.is_empty() {
            self.errors
                .push(format!("step {at}: `match` `cases` must have at least one case"));
        }
        for key in cases.keys() {
            if key.contains("${") {
                self.errors.push(format!(
                    "step {at}: `match` case key `{key}` must be a literal, not a `${{...}}` template"
                ));
            }
        }
        let outer_source = self.branch_source;
        self.branch_source = Source::combine(scrutinee_source, outer_source);
        let existing: BTreeSet<_> = self.ids.last().unwrap().keys().cloned().collect();
        for branch in cases.values() {
            self.steps(branch, at);
        }
        if let Some(otherwise) = &s.otherwise {
            self.steps(otherwise, at);
        }
        self.branch_source = outer_source;
        let frame = self.ids.last_mut().unwrap();
        for (k, (ty, _)) in frame.iter_mut() {
            if !existing.contains(k) {
                *ty = nullable(ty.clone());
            }
        }
        Ty::Null
    }

    fn check_get_path(&mut self, path: Option<&Value>, at: &str) {
        let Some(path) = path
            .and_then(Value::as_str)
            .filter(|path| !path.contains("${") || template_refs(path).is_ok_and(|refs| refs.is_empty()))
        else {
            return;
        };
        if let Err(error) = crate::stdlib::validate_json_pointer(path) {
            self.errors
                .push(format!("step {at}: data.get path {path:?}: {error}"));
        }
    }

    fn check_op_args<'b>(
        &mut self,
        op: &str,
        schema_opt: Option<&Value>,
        args: impl IntoIterator<Item = (&'b String, &'b Value)>,
        at: &str,
        skip_key: Option<&str>,
    ) -> BTreeMap<String, Ty> {
        let mut arg_types = BTreeMap::new();
        for (key, v) in args {
            if skip_key == Some(key.as_str()) {
                continue;
            }
            let actual = self.check_values(v, at);
            if let Some(sub) = schema_opt.and_then(|sc| sc["properties"].get(key)) {
                let expected = Ty::from_schema(sub);
                if !actual.compatible_with(&expected) {
                    self.errors.push(format!(
                        "{at}: argument `{key}` for `{op}` has type {}, expected {}",
                        type_with_fields(&actual),
                        expected.label()
                    ));
                }
            }
            if op == "data.count" && key == "value" {
                let unwrap = match &actual {
                    Ty::Nullable(inner) => inner.as_ref(),
                    other => other,
                };
                if matches!(unwrap, Ty::Int | Ty::Num | Ty::Bool) {
                    self.errors.push(format!(
                        "{at}: argument `value` for `data.count` has type {}, expected list, object, or string",
                        actual.label()
                    ));
                }
            }
            arg_types.insert(key.clone(), actual);
        }
        arg_types
    }

    fn operation(&mut self, s: &Step, at: &str) -> Ty {
        let op = s.operation.as_deref().unwrap_or("");
        let Some((reagent, tool)) = op.split_once('.') else {
            self.errors.push(format!(
                "step {at}: operation `{op}` must be written reagent.tool"
            ));
            return Ty::Any;
        };
        let Some(decl) = self.def.reagents.get(reagent) else {
            let suffix = format!(
                "reagent `{reagent}` is not bound under `reagents`; declare it under `requires:` (or `reagents:`)"
            );
            if !self.errors.iter().any(|e| e.ends_with(&suffix)) {
                self.errors.push(format!("step {at}: {suffix}"));
            }
            return Ty::Any;
        };
        if !decl.select.iter().any(|t| t == tool) {
            self.errors.push(format!(
                "step {at}: tool `{tool}` is not selected from reagent `{reagent}`"
            ));
        }
        let Some(spec) = self.context.catalog.tool_meta(reagent, tool) else {
            let known = self.context.catalog.reagent_tools(reagent);
            let hint = suggest_tool(tool, &known)
                .map(|s| format!("; did you mean `{reagent}.{s}`?"))
                .unwrap_or_default();
            self.errors.push(format!(
                "step {at}: reagent `{reagent}` has no tool `{tool}`{hint}"
            ));
            return Ty::Any;
        };
        let effect = spec.effect;
        let determinism = spec.determinism;
        if effect != "pure"
            && reagent != "lot"
            && !self
                .def
                .requires
                .iter()
                .any(|r| r.reagent == reagent && r.action == tool)
        {
            self.errors.push(format!(
                "step {at}: `{op}` is used but no entry under `requires` declares {reagent}.{tool}"
            ));
        }
        if op == "lot.draw" {
            if let Some(Value::String(expr_src)) = s.arguments.as_ref().and_then(|a| a.get("distinct_by")) {
                if let Err(e) = super::validate_distinct_by(expr_src) {
                    self.errors.push(format!("step {at} arguments.distinct_by: {e}"));
                }
            }
        }
        let mut coalesced = None;
        let schema_opt = self.context.catalog.input_schema(op);
        let step_at = format!("step {at}");
        let skip_key = if matches!(op, "data.map" | "data.fold") {
            Some("arguments")
        } else if op == "data.switch" {
            Some("cases")
        } else if op == "data.coalesce"
            && s.arguments
                .as_ref()
                .and_then(|a| a.get("values"))
                .is_some_and(Value::is_array)
        {
            // A literal list keeps each element's type, so a trailing `""` or
            // `0` makes the coalesced result non-null.
            Some("values")
        } else {
            None
        };
        let mut arg_types = match &s.arguments {
            Some(args) => self.check_op_args(op, schema_opt.as_ref(), args, &step_at, skip_key),
            None => BTreeMap::new(),
        };
        if op == "data.switch" && s.verify.is_some() {
            self.errors.push(format!(
                "step {at}: `verify` is not supported on `data.switch`; attach `verify` to a downstream effect step instead"
            ));
        }
        if op == "data.switch" {
            let mut arm_types: Vec<Ty> = Vec::new();
            if let Some(Value::Array(cases)) = s.arguments.as_ref().and_then(|a| a.get("cases")) {
                for (idx, case) in cases.iter().enumerate() {
                    if let Some(when) = case.get("when").and_then(Value::as_str) {
                        self.check_cond(when, &format!("step {at} cases[{idx}].when"), None);
                    }
                    if let Some(then_val) = case.get("then") {
                        arm_types.push(self.value_type(then_val, &format!("step {at} cases[{idx}].then")));
                    }
                }
            }
            if let Some(else_ty) = arg_types.get("else") {
                arm_types.push(else_ty.clone());
            }
            if let Some(unk_ty) = arg_types.get("unknown") {
                arm_types.push(unk_ty.clone());
            }
            if !arm_types.is_empty() {
                let mut saw_null = false;
                let mut non_null: Option<Ty> = None;
                let mut mixed = false;
                for ty in arm_types {
                    match ty {
                        Ty::Null => saw_null = true,
                        other => match &non_null {
                            None => non_null = Some(other),
                            Some(prev) if prev == &other => {}
                            Some(_) => mixed = true,
                        },
                    }
                }
                coalesced = Some(if mixed {
                    Ty::Any
                } else if let Some(t) = non_null {
                    if saw_null { nullable(t) } else { t }
                } else {
                    Ty::Null
                });
            }
        }
        if skip_key == Some("values") {
            if let Some(Value::Array(items)) = s.arguments.as_ref().and_then(|a| a.get("values")) {
                let elems: Vec<Ty> = items.iter().map(|x| self.value_type(x, &step_at)).collect();
                coalesced = Some(coalesce_type(&elems));
                arg_types.insert("values".into(), list_of(elems));
            }
        }
        let args = serde_json::to_value(s.arguments.clone().unwrap_or_default()).unwrap();
        if schema_opt.is_some() {
            if let Err(e) = self.context.catalog.validate_arguments(op, &args, false) {
                self.errors.push(format!("step {at}: {e}"));
            }
        }
        if op == "data.get" {
            self.check_get_path(args.get("path"), at);
        }
        let elem_ty = match arg_types.get("values") {
            Some(Ty::List(e)) => (**e).clone(),
            _ => Ty::Any,
        };
        if op == "data.filter" {
            if let Some(pred) = args.get("predicate").and_then(Value::as_str) {
                self.vars.push(("item".into(), elem_ty.clone(), None));
                self.vars.push(("index".into(), Ty::Int, None));
                // Bound as values; `params.NAME` must be declared.
                let params_ty = arg_types.get("params").cloned().unwrap_or_else(|| closed_obj([]));
                self.vars.push(("params".into(), params_ty, None));
                self.check_cond(pred, &format!("step {at} predicate"), None);
                self.vars.pop();
                self.vars.pop();
                self.vars.pop();
            }
        }
        let mut notes = Vec::new();
        if matches!(op, "data.map" | "data.fold") {
            if let Some(inner) = args
                .get("operation")
                .and_then(Value::as_str)
                .and_then(|s| s.strip_prefix("data."))
            {
                if inner == "switch" {
                    self.errors.push(format!(
                        "step {at}: `data.switch` cannot be used inside `{op}`; use `data.switch` as a step directly"
                    ));
                }
                if !decl.select.iter().any(|t| t == inner) {
                    self.errors.push(format!(
                        "step {at}: collection primitive data.{inner} must also be selected"
                    ));
                }
                if let Some(inner_args) = args.get("arguments").and_then(Value::as_object) {
                    let inner_op = format!("data.{inner}");
                    if inner == "get" {
                        self.check_get_path(inner_args.get("path"), at);
                    }
                    let inner_schema = self.context.catalog.input_schema(&inner_op);
                    self.vars.push(("item".into(), elem_ty, None));
                    self.vars.push(("index".into(), Ty::Int, None));
                    if op == "data.fold" {
                        let init_ty = arg_types.get("initial").cloned().unwrap_or(Ty::Any);
                        self.vars.push(("acc".into(), init_ty, None));
                    }
                    self.check_op_args(
                        &inner_op,
                        inner_schema.as_ref(),
                        inner_args,
                        &format!("step {at} {inner_op}"),
                        None,
                    );
                    if op == "data.fold" {
                        self.vars.pop();
                    }
                    self.vars.pop();
                    self.vars.pop();
                }
                notes.push(format!("pure collection body: data.{inner}; spends no mana"));
            }
        }
        // A verification reads the world even when the step itself is pure.
        let mut verify_read: Option<String> = None;
        if let Some(v) = &s.verify {
            let obs_schema = self.context.catalog.input_schema(&v.observe);
            if obs_schema.is_some() {
                if let Err(e) = self.context.catalog.validate_arguments(
                    &v.observe,
                    &serde_json::to_value(&v.arguments).unwrap(),
                    false,
                ) {
                    self.errors.push(format!("step {at} verify: {e}"));
                }
            }
            let obs_arg_types = self.check_op_args(
                &v.observe,
                obs_schema.as_ref(),
                &v.arguments,
                &format!("step {at} verify"),
                None,
            );
            let obs_out = self
                .context
                .catalog
                .output_type(&v.observe, Some(&v.arguments), &obs_arg_types)
                .unwrap_or(Ty::Any);
            for (ek, eval) in &v.expect {
                let actual = self.check_values(eval, &format!("step {at} verify"));
                if let Ty::Obj { ref fields, closed } = obs_out {
                    match fields.get(ek) {
                        Some(field_ty) if !actual.compatible_with(field_ty) => {
                            self.errors.push(format!(
                                "step {at} verify: expected field `{ek}` has type {}, but `{}` produces {}",
                                actual.label(),
                                v.observe,
                                field_ty.label()
                            ));
                        }
                        None if closed => {
                            self.errors.push(format!(
                                "step {at} verify: `{}` output has no field `{ek}`",
                                v.observe
                            ));
                        }
                        _ => {}
                    }
                }
            }
            match v.observe.split_once('.') {
                Some((vr, vt)) => {
                    let selected = self
                        .def
                        .reagents
                        .get(vr)
                        .is_some_and(|d| d.select.iter().any(|t| t == vt));
                    match self.context.catalog.tool_meta(vr, vt) {
                        Some(spec) if spec.effect != "read" => self.errors.push(format!(
                            "step {at}: verify must observe with a read tool; `{}` is {}", v.observe, spec.effect
                        )),
                        Some(_) if !selected => self.errors.push(format!(
                            "step {at}: verify tool `{}` is not selected under `reagents`", v.observe
                        )),
                        Some(_) if !self.def.requires.iter().any(|r| r.reagent == vr && r.action == vt) => self.errors.push(format!(
                            "step {at}: verify uses `{}` but no entry under `requires` declares it", v.observe
                        )),
                        Some(_) => {
                            notes.push(format!("observed afterward by {}", v.observe));
                            verify_read = Some(v.observe.clone());
                        }
                        None => self.errors.push(format!("step {at}: verify tool `{}` does not exist", v.observe)),
                    }
                }
                None => self.errors.push(format!(
                    "step {at}: verify `observe` must be written reagent.tool"
                )),
            }
            if v.expect.is_empty() {
                self.errors.push(format!(
                    "step {at}: verify needs at least one expected value"
                ));
            }
        } else if op == "gh.pr_open" {
            notes.push("observes the branch's open pull request and checks the URL after creation".into());
        } else if !matches!(effect, "read" | "pure") {
            notes.push("not observed afterward; the tool's own report is the only evidence".into());
        }
        if effect == EXEC_EFFECT {
            notes.push("simulation and replay refuse this exec effect".into());
        }
        if op == "data.choose" {
            if let Some(from) = s.arguments.as_ref().and_then(|a| a.get("from")) {
                if !matches!(from, Value::Array(_) | Value::Object(_)) || value_has_template_ref(from) {
                    self.errors.push(format!(
                        "step {at} from: `data.choose` requires a literal list or map declared in the ritual (no `${{...}}` references)"
                    ));
                }
            }
        }
        if s.unbound && matches!(effect, "read" | "pure") {
            self.errors.push(format!("step {at}: `unbound` applies to writes"));
        }
        if s.open_target && matches!(effect, "read" | "pure") {
            self.errors.push(format!(
                "step {at}: `open_target` / `unwarded_target` applies to writes"
            ));
        }
        if !matches!(effect, "read" | "pure") {
            if s.open_target {
                notes.push("unwarded write target (open_target: true): target may depend on model output".into());
                self.warnings.push(format!(
                    "step {at}: unwarded write target (`open_target: true` / `unwarded_target: true`); write target may depend on model output"
                ));
            } else {
                if let ToolTargets::Named(names) = &spec.targets {
                    let is_external = self.context.catalog.is_external_reagent(reagent);
                    if is_external {
                        for target_name in names {
                            if let Some(props) = schema_opt.as_ref().and_then(|sc| sc["properties"].as_object()) {
                                if !props.contains_key(target_name) {
                                    self.errors.push(format!(
                                        "step {at}: configured target `{target_name}` for `{op}` is not a property in its input schema"
                                    ));
                                }
                            } else if args.get(target_name.as_str()).is_none() {
                                self.warnings.push(format!(
                                    "step {at}: configured target `{target_name}` for `{op}` is not among this step's arguments (check config.yaml `targets:` for typos)"
                                ));
                            }
                        }
                    }
                }
                for (arg_name, val, config_hint) in
                    self.context.catalog.write_target_values(op, &spec, &args)
                {
                    if self.valid_segment_target_value(op, &arg_name, val) {
                        continue;
                    }
                    if let Some(src) = self.value_source(val) {
                        if src.kind == SourceKind::Endorsed {
                            continue;
                        }
                        let extra = if config_hint {
                            "\n       (for config-declared tools, set `targets: [...]` in config.yaml so payload arguments are not treated as targets)"
                        } else {
                            ""
                        };
                        let detail = if src.kind == SourceKind::Segment || self.value_contains_segment(val) {
                            " — `data.name_segment` may endorse only a single path segment inside a literal path template with no other references, not a whole command, URL, repo, branch, whitespace-padded value, or multiple segments"
                        } else {
                            ""
                        };
                        self.errors.push(format!(
                            "step {at} {arg_name}: the write target depends on model output ({}){detail}\n  fix: take it from an input or a literal, choose it with data.choose from a list in the ritual,\n       restrict the model's field to an enum, pass a single name through data.name_segment inside a literal path template,\n       or mark the step `open_target: true` (or `unwarded_target: true`, shown to the owner on grant){extra}",
                            self.context.chain(src.id)
                        ));
                    }
                }
            }
        }
        let can_bind = self.context.catalog.can_bind(op, &args);
        if let Some(h) = &s.hold {
            if matches!(effect, "read" | "pure") {
                self.errors.push(format!(
                    "step {at}: `hold` applies to writes; `{op}` only reads"
                ));
            }
            match h {
                Value::Bool(true) => notes.push("held as a petition until approved".into()),
                Value::Bool(false) => {}
                Value::String(_) => {
                    let ht = self.check_values(h, &format!("step {at} hold"));
                    if !ht.compatible_with(&Ty::Bool) {
                        self.errors.push(format!(
                            "step {at} hold: reference has type {}, expected boolean",
                            ht.label()
                        ));
                    }
                    if let Some(source) = self.value_source(h) {
                        self.errors.push(format!(
                            "step {at} hold: depends on model output ({}); use a literal boolean or a reference independent of model output",
                            self.context.chain(source.id)
                        ));
                    }
                    notes.push("held as a petition when its `hold` reference is true".into());
                }
                _ => self.errors.push(format!(
                    "step {at}: `hold` must be true, false, or a reference to a boolean"
                )),
            }
            if h != &Value::Bool(false) && !matches!(effect, "read" | "pure")
                && !can_bind && !s.unbound
            {
                self.errors.push(format!(
                    "step {at} hold: `{op}` has no known target binding. Use a bindable operation or explicitly set `unbound: true`."
                ));
            }
        }
        if let Some(raw) = &s.petition_ttl {
            if matches!(s.hold, None | Some(Value::Bool(false))) {
                self.errors.push(format!(
                    "step {at}: `petition_ttl` applies only to a step that can hold (`hold: true` or a boolean reference)"
                ));
            }
            match summonr_proto::util::parse_step_petition_ttl(raw) {
                Err(e) => self.errors.push(format!("step {at} petition_ttl: {e}")),
                Ok(ttl) => match self.context.catalog.petition_ttl_ms() {
                    Err(e) => self.errors.push(format!("step {at} petition_ttl: {e}")),
                    Ok(Some(ceiling)) if ttl > ceiling => self.errors.push(format!(
                        "step {at} petition_ttl: `{raw}` exceeds the configured global petition_ttl ceiling (`{}`)",
                        self.context.catalog.petition_ttl_raw().unwrap_or_default()
                    )),
                    Ok(_) => notes.push(format!("its petition expires {raw} after it is filed")),
                },
            }
        }
        if s.unbound {
            notes.push("unbound petition allowed when the target has no binding".into());
        }
        let pure_step = effect == "pure";
        self.effects.push(Effect {
            step: at.into(),
            kind: "operation".into(),
            what: op.into(),
            effect: effect.into(),
            determinism: determinism.into(),
            unbound: s.unbound,
            open_target: s.open_target,
            notes,
        });
        if let (true, Some(observe)) = (pure_step, verify_read) {
            self.effects.push(Effect {
                step: at.into(),
                kind: "verify".into(),
                what: observe,
                effect: "read".into(),
                determinism: "deterministic over live state".into(),
                unbound: false,
                open_target: false,
                notes: vec!["verifies a pure step; spends a tool call".into()],
            });
        }
        coalesced.unwrap_or_else(|| {
            self.context
                .catalog
                .output_type(op, s.arguments.as_ref(), &arg_types)
                .unwrap_or(Ty::Any)
        })
    }

    fn check_images(&mut self, images: &Images, at: &str) {
        const MAX_IMAGES: usize = 8;
        let (refs, many): (Vec<&String>, bool) = match images {
            Images::One(r) => (vec![r], false),
            Images::Many(rs) => (rs.iter().collect(), true),
        };
        if refs.len() > MAX_IMAGES {
            self.errors.push(format!(
                "step {at}: images lists {} entries; at most {MAX_IMAGES} are allowed",
                refs.len()
            ));
        }
        let what = format!("step {at} images");
        let handle = image_handle_type();
        for r in refs {
            let path = match scan_template(r) {
                Ok(parts) => single_template_ref(&parts).map(<[String]>::to_vec),
                Err(e) => {
                    self.errors.push(format!("{what}: {e}"));
                    continue;
                }
            };
            let Some(path) = path else {
                self.errors.push(format!(
                    "step {at}: images must be references to image handles (`${{steps.x.output}}`), not literal text or objects"
                ));
                continue;
            };
            let ty = self.resolve_ref(&path, &what, None);
            let mut inner = match ty {
                Ty::Nullable(t) => *t,
                t => t,
            };
            if !many {
                if let Ty::List(elem) = inner {
                    inner = *elem;
                }
            }
            let ok = match &inner {
                Ty::Any | Ty::Obj { closed: false, .. } => true,
                other => *other == handle,
            };
            if !ok {
                self.errors.push(format!(
                    "{what}: `{}` is {}, not an image handle (use the output of `sight.read_image`)",
                    path.join("."),
                    inner.label()
                ));
            }
        }
    }

    /// `one_of` + `choose`: a closed, well-formed set and a single string
    /// reference that picks a member at run time.
    fn check_routing(&mut self, m: &ModelStep, set: &[String], at: &str) {
        const MAX_MODELS: usize = 16;
        if m.name.is_some() {
            self.errors.push(format!("step {at}: give either `name` or `one_of`, not both"));
        }
        if set.is_empty() {
            self.errors.push(format!("step {at}: `one_of` needs at least one model"));
        }
        if set.len() > MAX_MODELS {
            self.errors.push(format!("step {at}: `one_of` lists {} models; at most {MAX_MODELS}", set.len()));
        }
        let mut seen = BTreeSet::new();
        for model in set {
            if let Err(e) = summonr_proto::util::split_model(model) {
                self.errors.push(format!("step {at}: `one_of`: {e}"));
            }
            if !seen.insert(model) {
                self.errors.push(format!("step {at}: `one_of` lists `{model}` twice"));
            }
        }
        let Some(choose) = &m.choose else {
            self.errors.push(format!("step {at}: `one_of` needs `choose`, a reference naming the model to run"));
            return;
        };
        let what = format!("step {at} choose");
        match scan_template(choose) {
            Ok(parts) => match single_template_ref(&parts) {
                Some(r) => {
                    let ty = self.resolve_ref(r, &what, None);
                    if !ty.compatible_with(&Ty::Str) {
                        self.errors.push(format!("{what}: `{}` has type {}, expected string (a model id)", r.join("."), ty.label()));
                    }
                }
                None => self.errors.push(format!(
                    "{what}: must be a single reference such as `${{steps.pick.output}}`; a fixed model belongs in `name`"
                )),
            },
            Err(e) => self.errors.push(format!("{what}: {e}")),
        }
    }

    fn model(&mut self, s: &Step, at: &str) -> Ty {
        let m = s.model.as_ref().unwrap();
        let out_ty = match &m.schema {
            Some(schema) => {
                if let Err(e) = summonr_proto::schema::validate(schema) {
                    self.errors.push(format!("step {at} schema: {e}"));
                    Ty::Any
                } else {
                    if let Some(order) = &m.schema_order {
                        if let Err(e) = summonr_proto::schema::validate_order(schema, order) {
                            self.errors.push(format!("step {at} schema_order: {e}"));
                        }
                    }
                    Ty::from_schema(schema)
                }
            }
            None => {
                if m.schema_order.is_some() {
                    self.errors
                        .push(format!("step {at} schema_order: requires `schema`"));
                }
                Ty::Str
            }
        };
        let mut settings = self.def.settings.clone();
        settings.extend(m.settings.clone());
        if let Err(e) = summonr_proto::util::validate_settings(&settings) {
            self.errors.push(format!("step {at} settings: {e}"));
        }
        let name = match &m.one_of {
            Some(set) => {
                self.check_routing(m, set, at);
                Some(format!("one of {}", set.join(", ")))
            }
            None => {
                if m.choose.is_some() {
                    self.errors.push(format!("step {at}: `choose` needs `one_of`, the models it chooses among"));
                }
                if let Some(n) = &m.name {
                    if n.contains("${") {
                        self.errors.push(format!(
                            "step {at}: `name` cannot be a template (`{n}`); declare a closed set with `one_of` and pick from it with `choose`"
                        ));
                    } else if let Err(e) = summonr_proto::util::split_model(n) {
                        self.errors.push(format!("step {at}: `name`: {e}"));
                    }
                } else if let Some(dm) = &self.def.model {
                    if dm.contains("${") {
                        self.errors.push(format!(
                            "step {at}: ritual `model` cannot be a template (`{dm}`); declare a closed set with `one_of` and pick from it with `choose`"
                        ));
                    } else if let Err(e) = summonr_proto::util::split_model(dm) {
                        self.errors.push(format!("step {at}: ritual `model`: {e}"));
                    }
                }
                m.name.clone().or_else(|| self.def.model.clone())
            }
        };
        if name.is_none() {
            self.errors.push(format!(
                "step {at}: no model; set `model` on the ritual or `name` on the step"
            ));
        }
        for b in &m.bind {
            if !self.def.bindings.contains_key(b) {
                self.errors.push(format!(
                    "step {at}: binding `{b}` is not declared under `bindings`"
                ));
            }
        }
        self.check_values(
            &Value::String(m.prompt.clone()),
            &format!("step {at} prompt"),
        );
        if let Some(images) = &m.images {
            self.check_images(images, at);
        }
        if let Some(a) = &m.abstain_if {
            self.check_cond(a, &format!("step {at} abstain_if"), Some(&out_ty));
        }
        self.effects.push(Effect {
            unbound: false,
            open_target: false,
            step: at.into(),
            kind: "model".into(),
            what: name.unwrap_or_else(|| "?".into()),
            effect: "read".into(),
            determinism: "probabilistic".into(),
            notes: vec![if m.schema.is_some() {
                "output is a model's claim; its structure is checked".into()
            } else {
                "output is a model's claim; no structure declared".into()
            }],
        });
        out_ty
    }

    fn ritual(&mut self, s: &Step, at: &str) -> (Ty, Sources) {
        let name = s.ritual.as_deref().unwrap_or("");
        if self.depth + 1 > self.context.max_depth {
            self.errors.push(format!(
                "step {at}: calling `{name}` exceeds the nesting ceiling of {}",
                self.context.max_depth
            ));
            return (Ty::Any, Sources::default());
        }
        if self.stack.iter().any(|n| n == name) {
            self.errors.push(format!(
                "step {at}: cycle {} -> {name}",
                self.stack.join(" -> ")
            ));
            return (Ty::Any, Sources::default());
        }
        let Some((ver, _, child)) = (self.context.resolve)(name, s.version) else {
            self.errors
                .push(format!("step {at}: ritual `{name}` is not in the grimoire"));
            return (Ty::Any, Sources::default());
        };
        // Explicit inputs: every argument must be declared by the child, and
        // every required child input must be supplied.
        let args = s.arguments.clone().unwrap_or_default();
        let mut input_sources = BTreeMap::new();
        for (k, v) in &args {
            if let Some(source) = self.value_source(v) {
                let dep_id = self.context
                    .dependency(format!("{at} > {name} input {k}"), Some(source.id));
                input_sources.insert(k.clone(), source.with_id(dep_id));
            }
            let actual = self.check_values(v, &format!("step {at}"));
            match child.inputs.get(k) {
                Some(decl) => {
                    let expected = Ty::from_decl(decl);
                    // String literals can be coerced by resolve_inputs (e.g. "20" -> integer),
                    // whereas typed step/input references must be type-compatible.
                    let is_coercible_literal = v.as_str().is_some_and(|st| !st.contains("${"));
                    if !is_coercible_literal && !actual.compatible_with(&expected) {
                        self.errors.push(format!(
                            "step {at}: argument `{k}` for `{name}` has type {}, expected {}",
                            actual.label(),
                            expected.label()
                        ));
                    }
                }
                None => self
                    .errors
                    .push(format!("step {at}: `{name}` has no input `{k}`")),
            }
        }
        for (k, d) in &child.inputs {
            if d.default.is_none() && !args.contains_key(k) {
                self.errors
                    .push(format!("step {at}: `{name}` requires input `{k}`"));
            }
        }
        // Narrowed authority: the child may not need more than the parent declares.
        let have: Vec<Grant> = self
            .def
            .requires
            .iter()
            .flat_map(Requirement::atoms)
            .collect();
        for need in child.requires.iter().flat_map(Requirement::atoms) {
            if !have.iter().any(|h| h.covers(&need)) {
                self.errors.push(format!(
                    "step {at}: `{name}` requires {}, which this ritual does not declare",
                    need.describe()
                ));
            }
        }
        // Transitive contracts.
        let mut stack = self.stack.clone();
        stack.push(name.to_string());
        let argument_source = input_sources
            .values()
            .copied()
            .fold(None, |acc, s| Source::combine(acc, Some(s)));
        match validate_inner(
            &child,
            self.context,
            self.depth + 1,
            self.nesting,
            stack,
            input_sources,
        ) {
            Ok(validated) => {
                for e in validated.effects {
                    self.effects.push(Effect {
                        step: format!("{at} > {name} v{ver} / {}", e.step),
                        ..e
                    });
                }
                for warning in validated.warnings {
                    self.warnings.push(format!("step {at}: in `{name}`: {warning}"));
                }
                (validated.return_type, Sources {
                    whole: argument_source,
                    whole_enum: None,
                    fields: validated.return_sources,
                    field_enums: BTreeMap::new(),
                    status: validated.status_source,
                })
            }
            Err(errs) => {
                for e in errs {
                    self.errors.push(format!("step {at}: in `{name}`: {e}"));
                }
                (Ty::Any, Sources::default())
            }
        }
    }

    fn each(&mut self, s: &Step, at: &str) -> (Ty, Option<Source>) {
        let spec = s.each.as_deref().unwrap_or("");
        let Some((lhs, rhs)) = spec.split_once(" in ") else {
            self.errors.push(format!(
                "step {at}: `each` must read `item in steps.name.output` or `item in [...]`"
            ));
            return (Ty::Any, None);
        };
        let var = lhs.trim().to_string();
        let source = rhs.trim().to_string();
        if var.is_empty() || var.contains(char::is_whitespace) {
            self.errors.push(format!(
                "step {at}: `each` variable `{var}` must be a single identifier"
            ));
            return (Ty::Any, None);
        }
        if matches!(var.as_str(), "inputs" | "steps" | "output") {
            self.errors
                .push(format!("step {at}: loop item cannot be named `{var}`"));
        }
        let (src_ty, source_dependency) = if source.starts_with('[') {
            match serde_json::from_str::<Value>(&source) {
                Ok(v @ Value::Array(_)) => {
                    (self.value_type(&v, &format!("step {at}")), self.value_source(&v))
                }
                Ok(_) => {
                    self.errors
                        .push(format!("step {at}: `each` literal must be a JSON array"));
                    (Ty::Any, None)
                }
                Err(e) => {
                    self.errors
                        .push(format!("step {at}: invalid `each` array literal: {e}"));
                    (Ty::Any, None)
                }
            }
        } else {
            if source.contains(char::is_whitespace) {
                self.errors.push(format!(
                    "step {at}: `each` must read `item in steps.name.output` or `item in [...]`"
                ));
                return (Ty::Any, None);
            }
            let path: Vec<String> = source.split('.').map(String::from).collect();
            (self.resolve_ref(&path, &format!("step {at}"), None), self.ref_source(&path))
        };
        let item_ty = match src_ty {
            Ty::List(elem) => *elem,
            Ty::Nullable(inner) => match *inner {
                Ty::List(elem) => *elem,
                Ty::Any => Ty::Any,
                other => {
                    self.errors.push(format!(
                        "step {at}: `each` source `{source}` has type {}, expected a list",
                        type_with_fields(&other)
                    ));
                    Ty::Any
                }
            },
            Ty::Any => Ty::Any,
            other => {
                self.errors.push(format!(
                    "step {at}: `each` source `{source}` has type {}, expected a list",
                    type_with_fields(&other)
                ));
                Ty::Any
            }
        };
        if s.parallel == Some(0) {
            self.errors.push(format!(
                "step {at}: `parallel` must be at least 1"
            ));
        }
        if let Some(f) = &s.on_failure {
            if f != "stop" && f != "continue" {
                self.errors.push(format!(
                    "step {at}: on_failure must be `stop` or `continue`"
                ));
            }
        }
        let Some(body) = &s.steps else {
            self.errors.push(format!("step {at}: `each` needs `steps`"));
            return (Ty::Any, None);
        };
        self.ids.push(BTreeMap::new());
        let item_source = source_dependency.map(|source| {
            let dep_id = self.context.dependency(format!("{} / {at} item {var}", self.def.ritual), Some(source.id));
            source.with_id(dep_id)
        });
        self.vars.push((var, item_ty, item_source));
        let body_from = self.effects.len();
        self.steps(body, at);
        self.vars.pop();
        // Decided from the body, children included: an iteration spends an
        // item only when the body can do something that is not pure.
        let pure_body = self.effects[body_from..]
            .iter()
            .all(|e| e.kind != "model" && e.effect == "pure");
        self.effects.insert(body_from, Effect {
            step: at.into(),
            kind: "each".into(),
            what: "each".into(),
            effect: "pure".into(),
            determinism: "deterministic".into(),
            unbound: false,
            open_target: false,
            notes: vec![if pure_body {
                "pure body: spends no items; bounded by mana.time, or without it by limits.data_bytes on its results".into()
            } else {
                "each iteration spends one item".into()
            }],
        });
        let body_all = self.ids.pop().unwrap_or_default();
        let loop_source = Source::combine(
            source_dependency,
            body_all.values().fold(None, |acc, (_, sources)| Source::combine(acc, sources.any())),
        );
        let steps_status = body_all
            .keys()
            .map(|k| (k.clone(), Ty::Str))
            .collect();
        // Each item only exposes data, model and child ritual results in
        // its own frame. Branches share that frame; nested loops do not.
        let mut keepable = std::collections::HashSet::new();
        let mut pending: Vec<_> = body.iter().collect();
        while let Some(st) = pending.pop() {
            let produces = st.model.is_some()
                || st.ritual.is_some()
                || st.operation.as_deref().is_some_and(|o| o.starts_with("data."));
            if let (true, Some(id)) = (produces, st.id.as_deref()) {
                keepable.insert(id);
            }
            if st.each.is_none() {
                for branch in [&st.then, &st.otherwise, &st.unknown].into_iter().flatten() {
                    pending.extend(branch);
                }
                if let Some(cases) = &st.cases {
                    for branch in cases.values() {
                        pending.extend(branch);
                    }
                }
            }
        }
        if let Some(keep) = &s.keep {
            for k in keep {
                if !keepable.contains(k.as_str()) {
                    self.errors.push(format!(
                        "step {at}: `keep` names `{k}`, which is not a result-producing step in this loop's body"
                    ));
                }
            }
        }
        let body_outputs = body_all
            .into_iter()
            .filter(|(k, _)| keepable.contains(k.as_str()))
            .filter(|(k, _)| s.keep.as_ref().is_none_or(|ks| ks.contains(k)))
            .map(|(k, (ty, _))| (k, ty))
            .collect();
        (Ty::List(Box::new(closed_obj([
            ("item", Ty::Str),
            ("status", Ty::Str),
            ("error", nullable(Ty::Str)),
            ("interrupted", Ty::Bool),
            (
                "outputs",
                Ty::Obj {
                    fields: body_outputs,
                    closed: true,
                },
            ),
            (
                "steps",
                Ty::Obj {
                    fields: steps_status,
                    closed: true,
                },
            ),
            ("effects", Ty::List(Box::new(Ty::Any))),
        ]))), loop_source)
    }
    fn check_zero_request_budget(&mut self) {
        if self.def.mana.requests != Some(0) {
            return;
        }
        for e in &self.effects {
            if e.kind == "model" {
                self.errors.push(format!(
                    "step {}: reachable model step cannot run when `mana.requests` is 0; remove the model step or raise `mana.requests`",
                    e.step
                ));
            }
        }
    }
}

fn validate_inner(
    def: &Ritual,
    context: &mut Validation<'_>,
    depth: u32,
    nesting: u32,
    stack: Vec<String>,
    input_sources: BTreeMap<String, Source>,
) -> Result<Validated, Vec<String>> {
    let mut v = V {
        def,
        context,
        errors: Vec::new(),
        warnings: Vec::new(),
        effects: Vec::new(),
        ids: vec![BTreeMap::new()],
        vars: Vec::new(),
        input_sources,
        branch_source: None,
        depth,
        nesting,
        stack,
    };
    if def.language_version != 1 {
        v.errors.push(format!(
            "unsupported language_version {}",
            def.language_version
        ));
    }
    let expected_out = match &def.output_schema {
        Some(schema) => match summonr_proto::schema::validate(schema) {
            Ok(()) => Some(Ty::from_schema(schema)),
            Err(e) => {
                v.errors.push(format!("output_schema: {e}"));
                None
            }
        },
        None => None,
    };
    if def.ritual.is_empty()
        || !def
            .ritual
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        v.errors.push(format!(
            "ritual name `{}` must use letters, digits, `-` or `_`",
            def.ritual
        ));
    }
    for (name, d) in &def.inputs {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            v.errors.push(format!(
                "inputs.{name}: input name `{name}` must use letters, digits, `-` or `_`"
            ));
        }
        if !matches!(
            d.ty.as_str(),
            "integer" | "decimal" | "boolean" | "string" | "list" | "array" | "object"
        ) {
            v.errors.push(format!(
                "inputs.{name}.type: input `{name}`: unsupported type `{}`",
                d.ty
            ));
        }
        if (d.min.is_some() || d.max.is_some()) && !matches!(d.ty.as_str(), "integer" | "decimal") {
            v.errors.push(format!(
                "inputs.{name}: `min`/`max` only apply to integer or decimal inputs, not `{}`",
                d.ty
            ));
        }
        if let (Some(lo), Some(hi)) = (d.min, d.max) {
            if lo > hi {
                v.errors.push(format!(
                    "inputs.{name}: `min` ({lo}) exceeds `max` ({hi})"
                ));
            }
        }
        if d.user_only && d.default.is_none() {
            v.errors.push(format!(
                "inputs.{name}.user_only: input `{name}`: `user_only` needs a default for agents to run with"
            ));
        }
        if let Some(schema) = &d.schema {
            if let Err(e) = summonr_proto::schema::validate(schema) {
                v.errors.push(format!("inputs.{name}.schema: {e}"));
            }
        }
        if let Some(def_val) = &d.default {
            if let Err(e) = coerce(name, d, def_val) {
                v.errors.push(format!("inputs.{name}.default: {e}"));
            }
        }
    }
    if let Some(t) = &def.mana.time {
        if let Err(e) = summonr_proto::util::parse_duration(t) {
            v.errors.push(format!("mana time: {e}"));
        }
    }
    if let Some(t) = &def.mana.cleanup_time {
        match summonr_proto::util::parse_duration(t) {
            Ok(ms) if ms > summonr_proto::util::MAX_CLEANUP_MS => {
                v.errors.push(format!("mana cleanup_time: at most 10m, not {t}"));
            }
            Ok(_) if def.finally.is_empty() => {
                v.errors.push("mana cleanup_time: the ritual has no `finally` steps".into());
            }
            Ok(_) => {}
            Err(e) => v.errors.push(format!("mana cleanup_time: {e}")),
        }
    }
    if let Some(c) = &def.mana.cost {
        if let Err(e) = summonr_proto::util::parse_cost_microusd(c) {
            v.errors.push(format!("mana cost: {e}"));
        }
    }
    if let Some(p) = &def.drift.on_mismatch {
        if !matches!(p.as_str(), "note" | "warn" | "refuse") {
            v.errors.push(format!(
                "drift on_mismatch must be note, warn or refuse, not `{p}`"
            ));
        }
    }
    for req in &def.requires {
        for (k, val) in &req.on {
            v.check_values(
                &Value::String(val.clone()),
                &format!("requires `{}.{}` on `{k}`", req.reagent, req.action),
            );
        }
        for (k, val) in &req.into {
            v.check_values(
                val,
                &format!("requires `{}.{}` into `{k}`", req.reagent, req.action),
            );
        }
    }
    if def.steps.is_empty() {
        v.errors.push("a ritual needs at least one step".into());
    }
    v.steps(&def.steps, "");
    let mut ret_fields = BTreeMap::new();
    let mut return_sources = BTreeMap::new();
    for (k, val) in &def.ret {
        let t = v.check_values(val, &format!("return `{k}`"));
        ret_fields.insert(k.clone(), t);
        if let Some(source) = v.value_source(val) {
            return_sources.insert(vec![k.clone()], source);
        }
    }
    // Checked after `return`, so neither the return value nor a main step
    // can name a cleanup step, and cleanup sees every main step.
    v.steps(&def.finally, "finally");
    v.check_zero_request_budget();
    let inferred_ret = Ty::Obj {
        fields: ret_fields.clone(),
        closed: true,
    };
    let expected_shape = match &expected_out {
        Some(Ty::Nullable(inner)) => Some(inner.as_ref()),
        other => other.as_ref(),
    };
    if let (Some(schema), Some(Ty::Obj { fields: exp_fields, .. })) =
        (&def.output_schema, expected_shape)
    {
        if let Some(req) = schema.get("required").and_then(Value::as_array) {
            for r in req.iter().filter_map(Value::as_str) {
                if !ret_fields.contains_key(r) {
                    v.errors.push(format!(
                        "return: missing required output_schema field `{r}`"
                    ));
                }
            }
        }
        for (k, actual_ty) in &ret_fields {
            match exp_fields.get(k) {
                Some(exp_ty) => {
                    if let Some((path, detail)) = actual_ty.first_mismatch(exp_ty, k, schema["properties"].get(k)) {
                        if path == *k {
                            v.errors.push(format!(
                                "return `{k}`: {detail} from output_schema"
                            ));
                        } else {
                            v.errors.push(format!(
                                "return {path}: {detail} from output_schema"
                            ));
                        }
                    }
                }
                None if schema["additionalProperties"] == false => {
                    v.errors.push(format!(
                        "return `{k}`: field is not allowed by output_schema"
                    ));
                }
                _ => {}
            }
        }
    }
    let final_ret = expected_out.unwrap_or(inferred_ret);
    if v.errors.is_empty() {
        check_withheld_reads(def, v.context.resolve, &mut v.errors);
    }
    if v.errors.is_empty() {
        check_continue_loop_failures(def, &v.effects, &mut v.errors);
    }
    if v.errors.is_empty() {
        check_abstain_if_write_leaks(def, &v.effects, &mut v.warnings);
        Ok(Validated {
            effects: v.effects,
            warnings: v.warnings,
            return_type: final_ret,
            return_sources,
            status_source: v.ids[0]
                .values()
                .fold(None, |acc, (_, sources)| Source::combine(acc, sources.any())),
        })
    } else {
        Err(v.errors)
    }
}

fn step_tree_has_abstain_if(steps: &[Step]) -> bool {
    steps.iter().any(|s| {
        s.model.as_ref().is_some_and(|m| m.abstain_if.is_some())
            || s.steps.as_deref().is_some_and(step_tree_has_abstain_if)
            || s.then.as_deref().is_some_and(step_tree_has_abstain_if)
            || s.otherwise.as_deref().is_some_and(step_tree_has_abstain_if)
            || s.unknown.as_deref().is_some_and(step_tree_has_abstain_if)
            || s.fallback.as_deref().is_some_and(step_tree_has_abstain_if)
            || s.cases
                .as_ref()
                .is_some_and(|c| c.values().any(|b| step_tree_has_abstain_if(b)))
    })
}

fn value_references_any(v: &Value, step_ids: &BTreeMap<String, String>) -> Option<String> {
    match v {
        Value::String(s) => {
            for (sid, each_id) in step_ids {
                if s.contains(&format!("steps.{sid}.output")) {
                    return Some(each_id.clone());
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(|x| value_references_any(x, step_ids)),
        Value::Object(map) => map.values().find_map(|x| value_references_any(x, step_ids)),
        _ => None,
    }
}

/// What a step id names, for the rules on reading withheld output.
#[derive(Clone, Copy, PartialEq)]
enum Abstainer {
    /// A step that can abstain: only its `status` is then readable.
    Step,
    /// A loop whose body can abstain: an abstained item has no `outputs`.
    Each,
}

/// Whether a step can abstain: its own `abstain_if`, a fallback that can, or
/// a child ritual that can. A child that cannot be resolved is assumed to.
fn step_can_abstain(s: &Step, resolve: Resolver, depth: u32) -> bool {
    if s.model.as_ref().is_some_and(|m| m.abstain_if.is_some()) {
        return true;
    }
    if s.fallback.as_deref().is_some_and(|f| steps_can_abstain(f, resolve, depth)) {
        return true;
    }
    match &s.ritual {
        Some(name) if depth >= 8 => {
            let _ = name;
            true
        }
        Some(name) => match resolve(name, s.version) {
            Some((_, _, child)) => steps_can_abstain(&child.steps, resolve, depth + 1),
            None => true,
        },
        None => false,
    }
}

/// Whether any step in a block can abstain, at any depth of branches,
/// fallbacks and loops.
fn steps_can_abstain(steps: &[Step], resolve: Resolver, depth: u32) -> bool {
    steps.iter().any(|s| {
        step_can_abstain(s, resolve, depth)
            || [&s.steps, &s.then, &s.otherwise, &s.unknown]
                .into_iter()
                .flatten()
                .any(|block| steps_can_abstain(block, resolve, depth))
    })
}

/// Whether `path` reads something an abstention may withhold.
fn may_read_withheld(path: &[String], scope: &BTreeMap<String, Abstainer>) -> Option<Abstainer> {
    if path.first().map(String::as_str) != Some("steps") {
        return None;
    }
    let kind = *scope.get(path.get(1)?)?;
    let field = path.get(2).map(String::as_str);
    match kind {
        Abstainer::Step if !matches!(field, Some("status" | "kind")) => Some(kind),
        Abstainer::Each if field == Some("output") && path.get(4).map(String::as_str) == Some("outputs") => Some(kind),
        _ => None,
    }
}

fn template_reads_withheld_item(v: &Value, scope: &BTreeMap<String, Abstainer>) -> Option<Vec<String>> {
    match v {
        Value::String(s) => super::template_refs(s)
            .unwrap_or_default()
            .into_iter()
            .find(|p| may_read_withheld(p, scope) == Some(Abstainer::Each)),
        Value::Array(a) => a.iter().find_map(|x| template_reads_withheld_item(x, scope)),
        Value::Object(m) => m.values().find_map(|x| template_reads_withheld_item(x, scope)),
        _ => None,
    }
}

/// The compile rules on reading output that an abstention withholds:
///
/// - an `if` whose condition can be `unknown` needs an `unknown:` branch, or
///   `is_unknown(..)` / `if_unknown(.., fallback)` around the reference;
/// - nothing outside a condition may read the `outputs` of one item of a
///   loop whose body can abstain: `steps.<each>.values` holds the outputs of
///   the items that returned.
///
/// At run time both are a withheld read, which stops the frame; these rules
/// say so before the ritual is saved.
fn check_withheld_reads(def: &Ritual, resolve: Resolver, errors: &mut Vec<String>) {
    fn walk(steps: &[Step], scope: &mut BTreeMap<String, Abstainer>, resolve: Resolver, errors: &mut Vec<String>) {
        for (i, s) in steps.iter().enumerate() {
            let at = s.id.clone().unwrap_or_else(|| format!("#{}", i + 1));
            // `- assert:` desugars to an `if` around one `data.assert`; an
            // assertion that cannot be decided does not pass.
            let is_assert = s.then.as_deref().is_some_and(|t| {
                t.len() == 1
                    && t[0].operation.as_deref() == Some("data.assert")
                    && t[0].id.as_deref().is_some_and(|id| id.starts_with("_assert_"))
                    && s.otherwise.is_none()
            });
            if let (Some(cond), None, false) = (&s.cond, &s.unknown, is_assert) {
                if let Ok(expr) = super::parse_expr(cond) {
                    let mut refs = Vec::new();
                    super::expr_refs_outside_unknown(&expr, &mut refs);
                    if let Some(path) = refs.iter().find(|p| may_read_withheld(p, scope).is_some()) {
                        let shown = path.join(".");
                        let what = match may_read_withheld(path, scope) {
                            Some(Abstainer::Each) => format!("an item of `{}` can abstain", path[1]),
                            _ => format!("step `{}` can abstain", path[1]),
                        };
                        errors.push(format!(
                            "step {at}: `if: {cond}` reads `{shown}`, and {what}, which withholds it: the condition is then neither true nor false\n  fix: add an `unknown:` branch beside `then:` and `else:` for that case,\n       or decide it in the condition: `if_unknown({cond}, false)` or `is_unknown(...)`"
                        ));
                    }
                }
            }
            if s.operation.as_deref() == Some("data.switch") {
                if let Some(args) = &s.arguments {
                    if !args.contains_key("unknown") {
                        if let Some(Value::Array(cases)) = args.get("cases") {
                            for (idx, case) in cases.iter().enumerate() {
                                if let Some(when) = case.get("when").and_then(Value::as_str) {
                                    if let Ok(expr) = super::parse_expr(when) {
                                        let mut refs = Vec::new();
                                        super::expr_refs_outside_unknown(&expr, &mut refs);
                                        if let Some(path) = refs.iter().find(|p| may_read_withheld(p, scope).is_some()) {
                                            let shown = path.join(".");
                                            let what = match may_read_withheld(path, scope) {
                                                Some(Abstainer::Each) => format!("an item of `{}` can abstain", path[1]),
                                                _ => format!("step `{}` can abstain", path[1]),
                                            };
                                            errors.push(format!(
                                                "step {at}: `data.switch` cases[{idx}].when `{when}` reads `{shown}`, and {what}, which withholds it: the condition is then neither true nor false\n  fix: add an `unknown:` arm beside `cases:` and `else:` for that case,\n       or decide it in `when:`: `if_unknown({when}, false)` or `is_unknown(...)`"
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let mut data = vec![
                s.arguments.as_ref().map(|a| Value::Object(a.clone().into_iter().collect())),
                s.hold.clone(),
                s.model.as_ref().and_then(|m| serde_json::to_value(m).ok()),
                s.verify.as_ref().and_then(|v| serde_json::to_value(v).ok()),
            ];
            // A loop over one item's outputs reads them too.
            data.push(s.each.as_deref().and_then(|e| e.split_once(" in ")).map(|(_, src)| Value::String(format!("${{{}}}", src.trim()))));
            data.retain(Option::is_some);
            if let Some(path) = data.iter().flatten().find_map(|v| template_reads_withheld_item(v, scope)) {
                errors.push(format!(
                    "step {at}: `{}` reads one item's outputs, and an item of `{}` can abstain, which withholds them\n  fix: read `steps.{}.values` (the outputs of the items that returned), or test `steps.{}.output.N.status` first in an `if`",
                    path.join("."), path[1], path[1], path[1]
                ));
            }
            // An `each` body and a fallback see the enclosing ids; what they
            // add stays inside them. Branches share this scope.
            for block in [&s.steps, &s.fallback].into_iter().flatten() {
                walk(block, &mut scope.clone(), resolve, errors);
            }
            for block in [&s.then, &s.otherwise, &s.unknown].into_iter().flatten() {
                walk(block, scope, resolve, errors);
            }
            if let Some(id) = &s.id {
                if s.each.is_some() {
                    if s.steps.as_deref().is_some_and(|b| steps_can_abstain(b, resolve, 0)) {
                        scope.insert(id.clone(), Abstainer::Each);
                    }
                } else if step_can_abstain(s, resolve, 0) {
                    scope.insert(id.clone(), Abstainer::Step);
                }
            }
        }
    }
    let mut scope = BTreeMap::new();
    walk(&def.steps, &mut scope, resolve, errors);
    let ret = Value::Object(def.ret.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    if let Some(path) = template_reads_withheld_item(&ret, &scope) {
        errors.push(format!(
            "return: `{}` reads one item's outputs, and an item of `{}` can abstain, which withholds them\n  fix: return `steps.{}.values` (the outputs of the items that returned)",
            path.join("."), path[1], path[1]
        ));
    }
    walk(&def.finally, &mut scope, resolve, errors);
}

/// Refuse an `each` step with `on_failure: continue` when its outputs flow into
/// a downstream `return:` field or mutating operation without handling
/// `steps.<loop>.counts.failed` (or returning the full item envelopes).
fn check_continue_loop_failures(def: &Ritual, effects: &[Effect], errors: &mut Vec<String>) {
    fn collect_value_refs(v: &Value, out: &mut Vec<Vec<String>>) {
        match v {
            Value::String(s) => {
                if let Ok(refs) = super::template_refs(s) {
                    out.extend(refs);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| collect_value_refs(x, out)),
            Value::Object(m) => m.values().for_each(|x| collect_value_refs(x, out)),
            _ => {}
        }
    }

    fn collect_step_refs(s: &Step, out: &mut Vec<Vec<String>>) {
        if let Some(args) = &s.arguments {
            for v in args.values() {
                collect_value_refs(v, out);
            }
            if s.operation.as_deref() == Some("data.filter") {
                if let Some(pred) = args.get("predicate").and_then(Value::as_str) {
                    if let Ok(expr) = super::parse_expr(pred) {
                        super::expr_refs(&expr, out);
                    }
                }
            }
            if s.operation.as_deref() == Some("data.switch") {
                if let Some(Value::Array(cases)) = args.get("cases") {
                    for case in cases {
                        if let Some(when) = case.get("when").and_then(Value::as_str) {
                            if let Ok(expr) = super::parse_expr(when) {
                                super::expr_refs(&expr, out);
                            }
                        }
                    }
                }
            }
        }
        if let Some(cond) = &s.cond {
            if let Ok(expr) = super::parse_expr(cond) {
                super::expr_refs(&expr, out);
            }
        }
        if let Some(m) = &s.match_expr {
            if let Ok(expr) = super::parse_expr(m) {
                super::expr_refs(&expr, out);
            }
        }
        if let Some(hold) = &s.hold {
            collect_value_refs(hold, out);
        }
        if let Some(model) = &s.model {
            if let Ok(v) = serde_json::to_value(model) {
                collect_value_refs(&v, out);
            }
            if let Some(ab) = &model.abstain_if {
                if let Ok(expr) = super::parse_expr(ab) {
                    super::expr_refs(&expr, out);
                }
            }
        }
        if let Some(verify) = &s.verify {
            if let Ok(v) = serde_json::to_value(verify) {
                collect_value_refs(&v, out);
            }
        }
        if let Some(each) = &s.each {
            if let Some((_, src)) = each.split_once(" in ") {
                let parts: Vec<String> = src.trim().split('.').map(String::from).collect();
                if !parts.is_empty() {
                    out.push(parts);
                }
            }
        }
    }

    /// Which of a loop's lost items a reference accounts for. An item is
    /// left out of `.values` when it failed and when its step was invalid,
    /// and the two are counted apart: a guard on one says nothing of the
    /// other.
    #[derive(Clone, Copy)]
    enum Accounts {
        Failed,
        Invalid,
        Both,
    }

    fn ref_handles_failure(p: &[String]) -> Option<(&str, Accounts)> {
        if p.first().map(String::as_str) != Some("steps") {
            return None;
        }
        let sid = p.get(1)?.as_str();
        if p.get(2).map(String::as_str) == Some("counts") {
            return match p.get(3).map(String::as_str) {
                None => Some((sid, Accounts::Both)),
                Some("failed") => Some((sid, Accounts::Failed)),
                Some("invalid") => Some((sid, Accounts::Invalid)),
                Some(_) => None,
            };
        }
        if p.get(2).map(String::as_str) == Some("output")
            && matches!(p.get(4).map(String::as_str), Some("status" | "error"))
        {
            return Some((sid, Accounts::Both));
        }
        None
    }

    let write_steps: std::collections::BTreeSet<&str> = effects
        .iter()
        .filter(|e| !matches!(e.effect.as_str(), "read" | "pure"))
        .map(|e| e.step.as_str())
        .collect();
    let write_ops: std::collections::BTreeSet<&str> = effects
        .iter()
        .filter(|e| e.kind == "operation" && !matches!(e.effect.as_str(), "read" | "pure"))
        .map(|e| e.what.as_str())
        .collect();

    struct State<'a> {
        write_steps: &'a std::collections::BTreeSet<&'a str>,
        write_ops: &'a std::collections::BTreeSet<&'a str>,
        continue_loops: Vec<String>,
        dep_loops: BTreeMap<String, std::collections::BTreeSet<String>>,
        consumed: std::collections::BTreeSet<String>,
        handled: std::collections::BTreeSet<String>,
        handled_failed: std::collections::BTreeSet<String>,
        handled_invalid: std::collections::BTreeSet<String>,
        envelope_vars: BTreeMap<String, String>,
    }

    impl State<'_> {
        fn account(&mut self, sid: &str, what: Accounts) {
            match what {
                Accounts::Both => self.handled.insert(sid.to_string()),
                Accounts::Failed => self.handled_failed.insert(sid.to_string()),
                Accounts::Invalid => self.handled_invalid.insert(sid.to_string()),
            };
        }
    }

    fn walk(
        steps: &[Step],
        st: &mut State<'_>,
        control_deps: &std::collections::BTreeSet<String>,
        var_deps: &BTreeMap<String, std::collections::BTreeSet<String>>,
    ) {
        for (idx, s) in steps.iter().enumerate() {
            let sid = s.id.as_deref().unwrap_or("");
            let at = s.id.clone().unwrap_or_else(|| format!("#{}", idx + 1));
            let mut refs = Vec::new();
            collect_step_refs(s, &mut refs);
            let mut step_deps = control_deps.clone();
            for p in &refs {
                if p.first().map(String::as_str) == Some("steps") {
                    if let Some(target) = p.get(1) {
                        if let Some(loops) = st.dep_loops.get(target) {
                            step_deps.extend(loops.iter().cloned());
                        }
                    }
                } else if let Some(var) = p.first() {
                    if let Some(loops) = var_deps.get(var) {
                        step_deps.extend(loops.iter().cloned());
                    }
                }
                if let Some((handled_id, what)) = ref_handles_failure(p) {
                    st.account(handled_id, what);
                }
            }
            // Filtering `steps.<loop>.output` specifically to keep failed/non-returned items
            // (not stripping them out via `status != "failed"` or `error == null`), or
            // extracting `/error` via `data.get`, also handles failures.
            if s.operation.as_deref() == Some("data.filter") {
                if let Some(args) = &s.arguments {
                    let pred = args.get("predicate").and_then(Value::as_str).unwrap_or("");
                    let compact: String = pred.chars().filter(|c| !c.is_whitespace()).collect();
                    let selects_failures = compact.contains("status!=\"returned\"")
                        || compact.contains("status!='returned'")
                        || compact.contains("status==\"failed\"")
                        || compact.contains("status=='failed'")
                        || compact.contains("error!=null");
                    if selects_failures {
                        for p in &refs {
                            if p.first().map(String::as_str) == Some("steps")
                                && p.get(2).map(String::as_str) == Some("output")
                            {
                                if let Some(target) = p.get(1) {
                                    st.handled.insert(target.clone());
                                }
                            }
                        }
                    }
                }
            }
            if s.operation.as_deref() == Some("data.get") {
                if let Some(path) = s.arguments.as_ref().and_then(|a| a.get("path")).and_then(Value::as_str) {
                    if path == "/error" || path.ends_with("/error") {
                        // Only an error read out of a loop's own items says
                        // anything about that loop: the value read is one
                        // reference and nothing else, to the loop's `output`
                        // or to a variable that walks it.
                        let value = s.arguments.as_ref().and_then(|a| a.get("value")).and_then(Value::as_str);
                        let lone = value
                            .map(str::trim)
                            .filter(|v| v.starts_with("${") && v.find('}') == Some(v.len() - 1))
                            .and_then(|v| template_refs(v).ok())
                            .and_then(|refs| refs.into_iter().next());
                        if let Some(p) = lone {
                            let target = if p.first().map(String::as_str) == Some("steps") {
                                (p.get(2).map(String::as_str) == Some("output")).then(|| p.get(1).cloned()).flatten()
                            } else {
                                p.first().and_then(|var| st.envelope_vars.get(var).cloned())
                            };
                            if let Some(target) = target {
                                st.handled.insert(target);
                            }
                        }
                    }
                }
            }
            if st.write_steps.contains(at.as_str())
                || s.operation.as_deref().is_some_and(|op| st.write_ops.contains(op))
            {
                st.consumed.extend(step_deps.iter().cloned());
            }
            if !sid.is_empty() && !step_deps.is_empty() {
                st.dep_loops
                    .entry(sid.to_string())
                    .or_default()
                    .extend(step_deps.iter().cloned());
            }
            if s.each.is_some()
                && s.on_failure.as_deref() == Some("continue")
                && !sid.is_empty()
            {
                st.continue_loops.push(sid.to_string());
                st.dep_loops
                    .entry(sid.to_string())
                    .or_default()
                    .insert(sid.to_string());
            }
            let child_control = if s.cond.is_some() || s.match_expr.is_some() || s.each.is_some() {
                &step_deps
            } else {
                control_deps
            };
            let mut child_vars = var_deps.clone();
            if let Some(each) = &s.each {
                if let Some((var, src)) = each.split_once(" in ") {
                    let vname = var.trim().to_string();
                    // A variable that walks a loop's `output` is one of its
                    // item envelopes, error included; any other is not.
                    match src.trim().strip_prefix("steps.").and_then(|r| r.strip_suffix(".output")) {
                        Some(id) if !id.contains('.') => st.envelope_vars.insert(vname.clone(), id.to_string()),
                        _ => st.envelope_vars.remove(&vname),
                    };
                    if !vname.is_empty() && !step_deps.is_empty() {
                        child_vars.entry(vname).or_default().extend(step_deps.iter().cloned());
                    }
                }
            }
            for block in [&s.then, &s.otherwise, &s.unknown, &s.steps, &s.fallback]
                .into_iter()
                .flatten()
            {
                walk(block, st, child_control, &child_vars);
            }
            if let Some(cases) = &s.cases {
                for block in cases.values() {
                    walk(block, st, child_control, &child_vars);
                }
            }
        }
    }

    let mut st = State {
        write_steps: &write_steps,
        write_ops: &write_ops,
        continue_loops: Vec::new(),
        dep_loops: BTreeMap::new(),
        consumed: std::collections::BTreeSet::new(),
        handled: std::collections::BTreeSet::new(),
        handled_failed: std::collections::BTreeSet::new(),
        handled_invalid: std::collections::BTreeSet::new(),
        envelope_vars: BTreeMap::new(),
    };
    let empty_set = std::collections::BTreeSet::new();
    let empty_vars = BTreeMap::new();
    walk(&def.steps, &mut st, &empty_set, &empty_vars);
    walk(&def.finally, &mut st, &empty_set, &empty_vars);
    let ret = Value::Object(def.ret.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    let mut ret_refs = Vec::new();
    collect_value_refs(&ret, &mut ret_refs);
    for p in &ret_refs {
        if p.first().map(String::as_str) == Some("steps") {
            if let Some(target) = p.get(1) {
                if let Some(loops) = st.dep_loops.get(target) {
                    st.consumed.extend(loops.iter().cloned());
                }
                if p.get(2).map(String::as_str) == Some("output") && p.len() == 3 {
                    st.handled.insert(target.clone());
                }
            }
        }
        if let Some((handled_id, what)) = ref_handles_failure(p) {
            st.account(handled_id, what);
        }
    }
    // What handles a loop is found by the loop's id. Two steps may share an
    // id in different scopes, and then a reference to one would count for
    // the other.
    fn count_ids(steps: &[Step], seen: &mut BTreeMap<String, usize>) {
        for s in steps {
            if let Some(id) = &s.id {
                *seen.entry(id.clone()).or_default() += 1;
            }
            for block in [&s.then, &s.otherwise, &s.unknown, &s.steps, &s.fallback]
                .into_iter()
                .flatten()
            {
                count_ids(block, seen);
            }
            for block in s.cases.iter().flat_map(BTreeMap::values) {
                count_ids(block, seen);
            }
        }
    }
    let mut id_uses = BTreeMap::new();
    count_ids(&def.steps, &mut id_uses);
    count_ids(&def.finally, &mut id_uses);
    let mut reported = std::collections::BTreeSet::new();
    for loop_id in &st.continue_loops {
        if !st.consumed.contains(loop_id) {
            continue;
        }
        if id_uses.get(loop_id).copied().unwrap_or(0) > 1 {
            if reported.insert(loop_id.clone()) {
                errors.push(format!(
                    "step {loop_id}: loop `{loop_id}` uses `on_failure: continue` and feeds a write or the return, and another step in this ritual is also called `{loop_id}`; give the loop an id no other step has, so that what handles its failed and invalid items can be told apart"
                ));
            }
            continue;
        }
        if st.handled.contains(loop_id) {
            continue;
        }
        let missing = match (st.handled_failed.contains(loop_id), st.handled_invalid.contains(loop_id)) {
            (true, true) => continue,
            (true, false) => format!(
                "it handles `steps.{loop_id}.counts.failed` but not `steps.{loop_id}.counts.invalid` (an item whose step was invalid is counted there, not under `failed`); handle both, or `steps.{loop_id}.counts` whole,"
            ),
            (false, true) => format!(
                "it handles `steps.{loop_id}.counts.invalid` but not `steps.{loop_id}.counts.failed`; handle both, or `steps.{loop_id}.counts` whole,"
            ),
            (false, false) => format!(
                "handle `steps.{loop_id}.counts.failed` and `steps.{loop_id}.counts.invalid` (or `steps.{loop_id}.counts` whole)"
            ),
        };
        errors.push(format!(
            "step {loop_id}: loop `{loop_id}` uses `on_failure: continue`, so failed and invalid items are omitted from `.values`; {missing} in a guard, `assert:`, `data.switch`, or `return:` field (or remove `on_failure: continue`) so partial failures cannot pass as clean"
        ));
    }
}

/// Warn when an `each` step containing a model step with `abstain_if` flows into
/// a downstream write step without an intervening `data.filter` checking `status`.
fn check_abstain_if_write_leaks(def: &Ritual, effects: &[Effect], warnings: &mut Vec<String>) {
    let write_steps: std::collections::BTreeSet<&str> = effects
        .iter()
        .filter(|e| e.effect == "write" || e.effect == "idempotent_write")
        .map(|e| e.step.as_str())
        .collect();
    let mut unfiltered: BTreeMap<String, String> = BTreeMap::new();
    for s in &def.steps {
        let sid = s.id.as_deref().unwrap_or("");
        if s.each.is_some()
            && !sid.is_empty()
            && s.steps.as_deref().is_some_and(step_tree_has_abstain_if)
        {
            unfiltered.insert(sid.to_string(), sid.to_string());
            continue;
        }
        let Some(args) = &s.arguments else {
            continue;
        };
        let args_val = Value::Object(
            args.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        );
        let Some(origin_each) = value_references_any(&args_val, &unfiltered) else {
            continue;
        };
        let op = s.operation.as_deref().unwrap_or("");
        if op == "data.filter" {
            let pred = args
                .get("predicate")
                .and_then(Value::as_str)
                .unwrap_or("");
            if pred.contains("status") {
                continue;
            }
        }
        if write_steps.contains(sid) || s.hold.is_some() {
            warnings.push(format!(
                "step {sid}: uses output from `each` step `{origin_each}` (which has `abstain_if`) without filtering by `status == \"returned\"`; abstained items are in `steps.{origin_each}.output` with no outputs, and this write is held for the owner whenever one abstains. `steps.{origin_each}.values` has only the items that returned"
            ));
        } else if !sid.is_empty() {
            unfiltered.insert(sid.to_string(), origin_each);
        }
    }
}

fn validate_root(
    def: &Ritual,
    resolve: Resolver,
    catalog: &dyn ToolCatalog,
    max_depth: u32,
) -> Result<Validated, Vec<String>> {
    let mut context = Validation {
        resolve,
        catalog,
        max_depth,
        dependencies: Vec::new(),
    };
    validate_inner(def, &mut context, 0, 0, vec![def.ritual.clone()], BTreeMap::new())
}

/// Static validation outcome: declared effects, non-fatal warnings, and
/// statically inferred return field type labels.
#[derive(Debug)]
pub struct ValidationReport {
    pub effects: Vec<Effect>,
    pub warnings: Vec<String>,
    pub return_types: BTreeMap<String, String>,
}

/// Validate the complete definition against `catalog` before anything runs,
/// returning every declared effect (including those of rituals it calls), any
/// compile warnings, and statically inferred type labels for each field under
/// `return:`.
pub fn validate_with_catalog(
    def: &Ritual,
    resolve: Resolver,
    catalog: &dyn ToolCatalog,
    max_depth: u32,
) -> Result<ValidationReport, Vec<String>> {
    let validated = validate_root(def, resolve, catalog, max_depth)?;
    let mut return_types = BTreeMap::new();
    if let Ty::Obj { fields, .. } = validated.return_type {
        for (k, t) in fields {
            return_types.insert(k, t.label());
        }
    }
    Ok(ValidationReport {
        effects: validated.effects,
        warnings: validated.warnings,
        return_types,
    })
}

/// Every model a run of `def` could call: each model step's pinned name, or
/// else the invocation override, or else its defining ritual's model, through
/// `each` and `if` bodies and pinned child rituals. Drift fingerprints cover
/// all of them, so a change anywhere in the tree is noticed.
pub fn model_sites(def: &Ritual, resolve: Resolver, invocation: Option<&str>) -> BTreeSet<String> {
    fn collect(
        steps: &[Step],
        def: &Ritual,
        resolve: Resolver,
        invocation: Option<&str>,
        depth: u32,
        out: &mut BTreeSet<String>,
    ) {
        for s in super::lint::walk(steps) {
            if let Some(m) = &s.model {
                match &m.one_of {
                    // Every member, whichever a run chooses.
                    Some(set) => out.extend(set.iter().cloned()),
                    None => {
                        let name = m.name.clone().or_else(|| invocation.map(String::from)).or_else(|| def.model.clone());
                        out.extend(name);
                    }
                }
            }
            if let Some(name) = &s.ritual {
                // Validation bounds depth; this guard only keeps a malformed tree finite.
                if depth < 64 {
                    if let Some((_, _, child)) = resolve(name, s.version) {
                        collect(&child.steps, &child, resolve, invocation, depth + 1, out);
                        collect(&child.finally, &child, resolve, invocation, depth + 1, out);
                    }
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    collect(&def.steps, def, resolve, invocation, 0, &mut out);
    collect(&def.finally, def, resolve, invocation, 0, &mut out);
    out
}
