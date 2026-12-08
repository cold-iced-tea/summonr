use super::*;
use super::template::{scan_template, single_template_ref, TemplatePart};
use super::inputs::coerce;
use super::types::{closed_obj, coalesce_type, image_handle_type, list_of, nullable, operation_output_type};

type ToolMetaLookup<'a> = &'a dyn Fn(&str, &str) -> Option<crate::reagent::ToolMeta>;

// Bound the stack used by scoped validation across blocks and child rituals.
const MAX_STEP_NESTING: u32 = 64;

struct Dependency {
    step: String,
    from: Option<usize>,
}

struct Validation<'a> {
    resolve: Resolver<'a>,
    tools: ToolMetaLookup<'a>,
    config: Option<&'a crate::util::Config>,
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

#[derive(Default)]
struct Sources {
    whole: Option<usize>,
    // Child rituals can return independent fields next to model-derived ones.
    fields: BTreeMap<String, usize>,
    status: Option<usize>,
}

impl Sources {
    fn output(&self) -> Option<usize> {
        self.whole.or_else(|| self.fields.values().next().copied())
    }

    fn any(&self) -> Option<usize> {
        self.output().or(self.status)
    }
}

struct Validated {
    effects: Vec<Effect>,
    warnings: Vec<String>,
    return_type: Ty,
    return_sources: BTreeMap<String, usize>,
    status_source: Option<usize>,
}

struct V<'a, 'cfg> {
    def: &'a Ritual,
    context: &'a mut Validation<'cfg>,
    errors: Vec<String>,
    warnings: Vec<String>,
    effects: Vec<Effect>,
    ids: Vec<BTreeMap<String, (Ty, Sources)>>,
    vars: Vec<(String, Ty, Option<usize>)>,
    input_sources: BTreeMap<String, usize>,
    branch_source: Option<usize>,
    depth: u32,
    nesting: u32,
    stack: Vec<String>,
}

impl V<'_, '_> {
    fn ref_source(&self, path: &[String]) -> Option<usize> {
        match path.first()?.as_str() {
            "inputs" => self.input_sources.get(path.get(1)?).copied(),
            "steps" => {
                let name = path.get(1)?;
                let (_, source) = self.ids.iter().rev().find_map(|frame| frame.get(name))?;
                match path {
                    [_, _, output, field, ..] if output == "output" => {
                        source.whole.or_else(|| source.fields.get(field).copied())
                    }
                    [_, _, output] if output == "output" => source.output(),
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

    fn value_source(&self, value: &Value) -> Option<usize> {
        match value {
            Value::String(s) => scan_template(s).ok()?.iter().find_map(|part| match part {
                TemplatePart::Ref(path) => self.ref_source(path),
                _ => None,
            }),
            Value::Array(items) => items.iter().find_map(|item| self.value_source(item)),
            Value::Object(fields) => fields.values().find_map(|value| self.value_source(value)),
            _ => None,
        }
    }

    fn expr_source(&self, expr: &Expr) -> Option<usize> {
        match expr {
            Expr::Lit(_) => None,
            Expr::Ref(path) => self.ref_source(path),
            Expr::Not(inner) => self.expr_source(inner),
            Expr::And(a, b) | Expr::Or(a, b) | Expr::Eq(a, b) | Expr::Ne(a, b)
            | Expr::Order(a, b, _) => self.expr_source(a).or_else(|| self.expr_source(b)),
            Expr::Call(_, args) => args.iter().find_map(|arg| self.expr_source(arg)),
        }
    }

    fn did_you_mean<'b>(needle: &str, candidates: impl Iterator<Item = &'b str>) -> Option<&'b str> {
        let a: Vec<char> = needle.chars().collect();
        let max_dist = if a.len() <= 3 { 1 } else { 2 };
        let mut best: Option<(&'b str, usize)> = None;
        for cand in candidates {
            let b: Vec<char> = cand.chars().collect();
            if a.len().abs_diff(b.len()) > max_dist {
                continue;
            }
            let mut prev: Vec<usize> = (0..=b.len()).collect();
            let mut curr = vec![0; b.len() + 1];
            for (i, ca) in a.iter().enumerate() {
                curr[0] = i + 1;
                for (j, cb) in b.iter().enumerate() {
                    let cost = usize::from(ca != cb);
                    curr[j + 1] = (prev[j + 1] + 1)
                        .min(curr[j] + 1)
                        .min(prev[j] + cost);
                }
                std::mem::swap(&mut prev, &mut curr);
            }
            let d = prev[b.len()];
            if d > 0 && d <= max_dist && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((cand, d));
            }
        }
        best.map(|(s, _)| s)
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
                        let hint = Self::did_you_mean(seg, known.iter().copied())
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
                        let hint = Self::did_you_mean(n, self.def.inputs.keys().map(String::as_str))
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
                            let hint = Self::did_you_mean(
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
            Expr::Call(f, args) => {
                for (i, a) in args.iter().enumerate() {
                    let t = self.expr_type(a, at, allow_output);
                    if !t.compatible_with(&Ty::Str) {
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
                        | (Ty::Int, Ty::Int)
                        | (Ty::Num, Ty::Num)
                        | (Ty::Str, Ty::Str)
                );
                if !ok {
                    self.errors.push(format!(
                        "{at}: ordering comparison requires two integers, two decimals, or two strings (found {} and {})",
                        lt.label(),
                        rt.label()
                    ));
                }
                Ty::Bool
            }
        }
    }

    fn check_cond(&mut self, src: &str, at: &str, allow_output: Option<&Ty>) -> Option<usize> {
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
            if let Some(id) = &s.id {
                if self.ids.iter().any(|f| f.contains_key(id)) {
                    self.errors
                        .push(format!("step {at}: id `{id}` is already used in scope"));
                }
            } else if kind != Kind::If {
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
                    let verified = s.verify.iter()
                        .flat_map(|v| v.arguments.values().chain(v.expect.values()));
                    let source = s.arguments.iter()
                        .flat_map(|args| args.values())
                        .chain(verified)
                        .find_map(|value| self.value_source(value));
                    (self.operation(s, &at), Sources { whole: source, ..Sources::default() })
                }
                Kind::Model => (self.model(s, &at), Sources::default()),
                Kind::Ritual => self.ritual(s, &at),
                Kind::Each => {
                    let (ty, source) = self.each(s, &at);
                    (ty, Sources { whole: source, ..Sources::default() })
                }
                Kind::If => (self.branch(s, &at), Sources::default()),
            };
            sources.whole = sources.whole.or(self.branch_source);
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
                    sources.whole = sources.whole
                        .or_else(|| last.and_then(|(_, origins)| origins.any()));
                }
            }
            if let Some(id) = &s.id {
                let label = || format!("{} / {at}", self.def.ritual);
                if kind == Kind::Model || sources.whole.is_some() {
                    sources.whole = Some(self.context.dependency(label(), sources.whole));
                }
                for source in sources.fields.values_mut() {
                    *source = self.context.dependency(label(), Some(*source));
                }
                if let Some(status) = sources.status.as_mut() {
                    *status = self.context.dependency(label(), Some(*status));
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
        self.branch_source = source.or(outer_source);
        if s.then.is_none() {
            self.errors.push(format!("step {at}: `if` needs `then`"));
        }
        let existing: BTreeSet<_> = self.ids.last().unwrap().keys().cloned().collect();
        for branch in [&s.then, &s.otherwise].into_iter().flatten() {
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

    fn operation(&mut self, s: &Step, at: &str) -> Ty {
        let op = s.operation.as_deref().unwrap_or("");
        let Some((reagent, tool)) = op.split_once('.') else {
            self.errors.push(format!(
                "step {at}: operation `{op}` must be written reagent.tool"
            ));
            return Ty::Any;
        };
        let Some(decl) = self.def.reagents.get(reagent) else {
            self.errors.push(format!(
                "step {at}: reagent `{reagent}` is not bound under `reagents`"
            ));
            return Ty::Any;
        };
        if !decl.select.iter().any(|t| t == tool) {
            self.errors.push(format!(
                "step {at}: tool `{tool}` is not selected from reagent `{reagent}`"
            ));
        }
        let Some(spec) = (self.context.tools)(reagent, tool) else {
            self.errors.push(format!(
                "step {at}: reagent `{reagent}` has no tool `{tool}`"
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
                if let Err(e) = crate::lot_reagent::validate_distinct_by(expr_src) {
                    self.errors.push(format!("step {at} arguments.distinct_by: {e}"));
                }
            }
        }
        let mut arg_types = BTreeMap::new();
        let mut coalesced = None;
        let schema_opt = crate::reagent::input_schema(op);
        if let Some(args) = &s.arguments {
            for (key, v) in args {
                if key == "arguments" && matches!(op, "data.map" | "data.fold") {
                    continue;
                }
                let actual = match (op, key.as_str(), v) {
                    // A literal list keeps each element's type, so a
                    // trailing `""` or `0` makes the result non-null.
                    ("data.coalesce", "values", Value::Array(items)) => {
                        let elems: Vec<Ty> = items.iter().map(|x| self.value_type(x, &format!("step {at}"))).collect();
                        coalesced = Some(coalesce_type(&elems));
                        list_of(elems)
                    }
                    _ => self.check_values(v, &format!("step {at}")),
                };
                if let Some(sub) = schema_opt
                    .as_ref()
                    .and_then(|sc| sc["properties"].get(key))
                {
                    let expected = Ty::from_schema(sub);
                    if !actual.compatible_with(&expected) {
                        self.errors.push(format!(
                            "step {at}: argument `{key}` for `{op}` has type {}, expected {}",
                            actual.label(),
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
                            "step {at}: argument `value` for `data.count` has type {}, expected list, object, or string",
                            actual.label()
                        ));
                    }
                }
                arg_types.insert(key.clone(), actual);
            }
        }
        let args = serde_json::to_value(s.arguments.clone().unwrap_or_default()).unwrap();
        if schema_opt.is_some() {
            if let Err(e) = crate::reagent::validate_arguments(op, &args, false) {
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
                    let inner_schema = crate::reagent::input_schema(&inner_op);
                    self.vars.push(("item".into(), elem_ty, None));
                    self.vars.push(("index".into(), Ty::Int, None));
                    if op == "data.fold" {
                        let init_ty = arg_types.get("initial").cloned().unwrap_or(Ty::Any);
                        self.vars.push(("acc".into(), init_ty, None));
                    }
                    for (ik, iv) in inner_args {
                        let actual = self.check_values(iv, &format!("step {at} {inner_op}"));
                        if let Some(sub) = inner_schema
                            .as_ref()
                            .and_then(|sc| sc["properties"].get(ik))
                        {
                            let expected = Ty::from_schema(sub);
                            if !actual.compatible_with(&expected) {
                                self.errors.push(format!(
                                    "step {at}: argument `{ik}` for `{inner_op}` has type {}, expected {}",
                                    actual.label(),
                                    expected.label()
                                ));
                            }
                        }
                    }
                    if op == "data.fold" {
                        self.vars.pop();
                    }
                    self.vars.pop();
                    self.vars.pop();
                }
                notes.push(format!("pure collection body: data.{inner}; each item consumes item and tool-call mana"));
            }
        }
        if let Some(v) = &s.verify {
            if crate::reagent::input_schema(&v.observe).is_some() {
                if let Err(e) = crate::reagent::validate_arguments(
                    &v.observe,
                    &serde_json::to_value(&v.arguments).unwrap(),
                    false,
                ) {
                    self.errors.push(format!("step {at} verify: {e}"));
                }
            }
            let obs_schema = crate::reagent::input_schema(&v.observe);
            let mut obs_arg_types = BTreeMap::new();
            for (k, val) in &v.arguments {
                let actual = self.check_values(val, &format!("step {at} verify"));
                if let Some(sub) = obs_schema
                    .as_ref()
                    .and_then(|sc| sc["properties"].get(k))
                {
                    let expected = Ty::from_schema(sub);
                    if !actual.compatible_with(&expected) {
                        self.errors.push(format!(
                            "step {at} verify: argument `{k}` for `{}` has type {}, expected {}",
                            v.observe,
                            actual.label(),
                            expected.label()
                        ));
                    }
                }
                obs_arg_types.insert(k.clone(), actual);
            }
            let obs_out = operation_output_type(&v.observe, Some(&v.arguments), &obs_arg_types);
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
                    match (self.context.tools)(vr, vt) {
                        Some(spec) if spec.effect != "read" => self.errors.push(format!(
                            "step {at}: verify must observe with a read tool; `{}` is {}", v.observe, spec.effect
                        )),
                        Some(_) if !selected => self.errors.push(format!(
                            "step {at}: verify tool `{}` is not selected under `reagents`", v.observe
                        )),
                        Some(_) if !self.def.requires.iter().any(|r| r.reagent == vr && r.action == vt) => self.errors.push(format!(
                            "step {at}: verify uses `{}` but no entry under `requires` declares it", v.observe
                        )),
                        Some(_) => notes.push(format!("observed afterward by {}", v.observe)),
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
        if effect == crate::reagent::EXEC_EFFECT {
            notes.push("simulation and replay refuse this exec effect".into());
        }
        if s.unbound && matches!(effect, "read" | "pure") {
            self.errors.push(format!("step {at}: `unbound` applies to writes"));
        }
        let can_bind = crate::reagent::can_bind(self.context.config, op, &args);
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
                            self.context.chain(source)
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
            match crate::util::parse_step_petition_ttl(raw) {
                Err(e) => self.errors.push(format!("step {at} petition_ttl: {e}")),
                Ok(ttl) => match self.context.config.map(crate::util::Config::petition_ttl_ms).transpose() {
                    Err(e) => self.errors.push(format!("step {at} petition_ttl: {e}")),
                    Ok(Some(Some(ceiling))) if ttl > ceiling => self.errors.push(format!(
                        "step {at} petition_ttl: `{raw}` exceeds the configured global petition_ttl ceiling (`{}`)",
                        self.context.config.and_then(|c| c.petition_ttl.as_deref()).unwrap_or_default()
                    )),
                    Ok(_) => notes.push(format!("its petition expires {raw} after it is filed")),
                },
            }
        }
        if s.unbound {
            notes.push("unbound petition allowed when the target has no binding".into());
        }
        self.effects.push(Effect {
            step: at.into(),
            kind: "operation".into(),
            what: op.into(),
            effect: effect.into(),
            determinism: determinism.into(),
            unbound: s.unbound,
            notes,
        });
        coalesced.unwrap_or_else(|| operation_output_type(op, s.arguments.as_ref(), &arg_types))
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
            if let Err(e) = crate::backend::split_model(model) {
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
                if let Err(e) = crate::schema::validate(schema) {
                    self.errors.push(format!("step {at} schema: {e}"));
                    Ty::Any
                } else {
                    if let Some(order) = &m.schema_order {
                        if let Err(e) = crate::schema::validate_order(schema, order) {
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
        if let Err(e) = crate::backend::validate_settings(&settings) {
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
                    } else if let Err(e) = crate::backend::split_model(n) {
                        self.errors.push(format!("step {at}: `name`: {e}"));
                    }
                } else if let Some(dm) = &self.def.model {
                    if dm.contains("${") {
                        self.errors.push(format!(
                            "step {at}: ritual `model` cannot be a template (`{dm}`); declare a closed set with `one_of` and pick from it with `choose`"
                        ));
                    } else if let Err(e) = crate::backend::split_model(dm) {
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
                let source = self.context
                    .dependency(format!("{at} > {name} input {k}"), Some(source));
                input_sources.insert(k.clone(), source);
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
        let argument_source = input_sources.values().next().copied();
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
                    fields: validated.return_sources,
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

    fn each(&mut self, s: &Step, at: &str) -> (Ty, Option<usize>) {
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
                        other.label()
                    ));
                    Ty::Any
                }
            },
            Ty::Any => Ty::Any,
            other => {
                self.errors.push(format!(
                    "step {at}: `each` source `{source}` has type {}, expected a list",
                    other.label()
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
            self.context.dependency(format!("{} / {at} item {var}", self.def.ritual), Some(source))
        });
        self.vars.push((var, item_ty, item_source));
        self.steps(body, at);
        self.vars.pop();
        let body_all = self.ids.pop().unwrap_or_default();
        let loop_source = source_dependency
            .or_else(|| body_all.values().find_map(|(_, sources)| sources.any()));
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
                for branch in [&st.then, &st.otherwise].into_iter().flatten() {
                    pending.extend(branch);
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
    input_sources: BTreeMap<String, usize>,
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
        Some(schema) => match crate::schema::validate(schema) {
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
            if let Err(e) = crate::schema::validate(schema) {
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
        if let Err(e) = crate::util::parse_duration(t) {
            v.errors.push(format!("mana time: {e}"));
        }
    }
    if let Some(t) = &def.mana.cleanup_time {
        match crate::util::parse_duration(t) {
            Ok(ms) if ms > crate::exec::MAX_CLEANUP_MS => {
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
        if let Err(e) = crate::util::parse_cost_microusd(c) {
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
            return_sources.insert(k.clone(), source);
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
        Ok(Validated {
            effects: v.effects,
            warnings: v.warnings,
            return_type: final_ret,
            return_sources,
            status_source: v.ids[0].values().find_map(|(_, sources)| sources.any()),
        })
    } else {
        Err(v.errors)
    }
}

fn validate_root(
    def: &Ritual,
    resolve: Resolver,
    tools: ToolMetaLookup<'_>,
    config: Option<&crate::util::Config>,
    max_depth: u32,
) -> Result<Validated, Vec<String>> {
    let mut context = Validation {
        resolve,
        tools,
        config,
        max_depth,
        dependencies: Vec::new(),
    };
    validate_inner(def, &mut context, 0, 0, vec![def.ritual.clone()], BTreeMap::new())
}

/// Validate the complete definition before anything runs, and return every
/// declared effect, including those of rituals it calls.
pub fn validate(
    def: &Ritual,
    resolve: Resolver,
    tools: &ToolLookup,
    max_depth: u32,
) -> Result<Vec<Effect>, Vec<String>> {
    validate_root(
        def,
        resolve,
        &|r, t| tools(r, t).map(crate::reagent::ToolMeta::from),
        None,
        max_depth,
    )
    .map(|validated| validated.effects)
}

#[cfg(test)]
pub fn validate_with_warnings(
    def: &Ritual,
    resolve: Resolver,
    tools: &ToolLookup,
    max_depth: u32,
) -> Result<(Vec<Effect>, Vec<String>), Vec<String>> {
    validate_root(
        def,
        resolve,
        &|r, t| tools(r, t).map(crate::reagent::ToolMeta::from),
        None,
        max_depth,
    )
    .map(|validated| (validated.effects, validated.warnings))
}

pub fn validate_with_cfg(
    def: &Ritual,
    resolve: Resolver,
    cfg: &crate::util::Config,
    max_depth: u32,
) -> Result<Vec<Effect>, Vec<String>> {
    validate_with_warnings_cfg(def, resolve, cfg, max_depth).map(|(effects, _)| effects)
}

pub fn validate_with_warnings_cfg(
    def: &Ritual,
    resolve: Resolver,
    cfg: &crate::util::Config,
    max_depth: u32,
) -> Result<(Vec<Effect>, Vec<String>), Vec<String>> {
    validate_root(
        def,
        resolve,
        &|r, t| crate::reagent::tool_meta(Some(cfg), r, t),
        Some(cfg),
        max_depth,
    )
    .map(|validated| (validated.effects, validated.warnings))
}

pub type ValidatedWithTypes = (Vec<Effect>, BTreeMap<String, String>, Vec<String>);

/// Validate the complete definition and also return the statically inferred
/// type labels for each field under `return:` and any compile warnings.
pub fn validate_with_return_types_cfg(
    def: &Ritual,
    resolve: Resolver,
    cfg: &crate::util::Config,
    max_depth: u32,
) -> Result<ValidatedWithTypes, Vec<String>> {
    let validated = validate_root(
        def,
        resolve,
        &|r, t| crate::reagent::tool_meta(Some(cfg), r, t),
        Some(cfg),
        max_depth,
    )?;
    let mut types = BTreeMap::new();
    if let Ty::Obj { fields, .. } = validated.return_type {
        for (k, t) in fields {
            types.insert(k, t.label());
        }
    }
    Ok((validated.effects, types, validated.warnings))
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
