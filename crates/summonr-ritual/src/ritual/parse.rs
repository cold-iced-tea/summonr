use super::*;


fn normalize_ref(path: &str) -> String {
    let segs: Vec<&str> = path.split('.').collect();
    if segs.len() >= 2 && segs[0] == "steps" {
        if segs.len() == 2 {
            return format!("steps.{}.output", segs[1]);
        }
        if !matches!(segs[2], "output" | "status" | "kind" | "counts" | "values") {
            return format!("steps.{}.output.{}", segs[1], segs[2..].join("."));
        }
    }
    path.to_string()
}

fn is_bare_ref(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn normalize_template_str(s: &mut String) {
    let trimmed = s.trim();
    if let Some(rest) = trimmed.strip_prefix('$') {
        if !rest.starts_with('{') && is_bare_ref(rest) {
            *s = format!("${{{}}}", normalize_ref(rest));
            return;
        }
    }
    if !s.contains("${") {
        return;
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'$') && bytes.get(i + 2) == Some(&b'{') {
            out.push_str("$${");
            i += 3;
            continue;
        }
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
            let after = &s[i + 2..];
            if let Some(end) = after.find('}') {
                out.push_str("${");
                let inner = after[..end].trim();
                if !inner.is_empty()
                    && inner
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
                {
                    out.push_str(&normalize_ref(inner));
                } else {
                    out.push_str(&after[..end]);
                }
                out.push('}');
                i += 2 + end + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    *s = out;
}

fn normalize_template_value(v: &mut Value) {
    match v {
        Value::String(s) => normalize_template_str(s),
        Value::Array(a) => a.iter_mut().for_each(normalize_template_value),
        Value::Object(m) => m.values_mut().for_each(normalize_template_value),
        _ => {}
    }
}

fn normalize_expr_refs(src: &str) -> Result<String, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' || c == '\'' {
            let q = c;
            out.push(c);
            i += 1;
            while i < chars.len() {
                let ch = chars[i];
                out.push(ch);
                i += 1;
                if ch == '\\' && i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                } else if ch == q {
                    break;
                }
            }
        } else if c == '$' && chars.get(i + 1) == Some(&'{') {
            let start = i + 2;
            let mut end = start;
            while end < chars.len() && chars[end] != '}' && chars[end] != '{' {
                end += 1;
            }
            if end < chars.len() && chars[end] == '}' {
                let inner: String = chars[start..end].iter().collect();
                let trimmed = inner.trim();
                if !trimmed.is_empty() {
                    if !is_bare_ref(trimmed) {
                        return Err(format!(
                            "`${{{trimmed}}}` in a condition must be a single reference; use parentheses for grouping"
                        ));
                    }
                    out.push_str(&normalize_ref(trimmed));
                    i = end + 1;
                    continue;
                }
            }
            out.push(c);
            i += 1;
        } else if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || matches!(chars[i], '_' | '.'))
            {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if word.starts_with("steps.") {
                out.push_str(&normalize_ref(&word));
            } else {
                out.push_str(&word);
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    Ok(out)
}

fn data_assert_step(id: String, msg: String) -> Step {
    Step {
        id: Some(id),
        operation: Some("data.assert".into()),
        arguments: Some(BTreeMap::from([
            ("condition".into(), json!(false)),
            ("message".into(), Value::String(msg)),
        ])),
        ..Default::default()
    }
}

fn schema_uses_refs(v: &Value) -> bool {
    match v {
        Value::Object(m) => {
            m.contains_key("$defs")
                || m.contains_key("$ref")
                || m.values().any(schema_uses_refs)
        }
        Value::Array(a) => a.iter().any(schema_uses_refs),
        _ => false,
    }
}

fn resolve_ritual_schema(sc: Value, defs: &BTreeMap<String, Value>) -> Result<Value, String> {
    let mut expanded = expand_schema(sc)?;
    if defs.is_empty() && !schema_uses_refs(&expanded) {
        return Ok(expanded);
    }
    if !defs.is_empty() {
        let obj = expanded
            .as_object_mut()
            .ok_or_else(|| "schema must be an object".to_string())?;
        let mut merged = Map::new();
        for (k, v) in defs {
            merged.insert(k.clone(), v.clone());
        }
        if let Some(local) = obj.remove("$defs") {
            let local_obj = local
                .as_object()
                .ok_or_else(|| "`$defs` must be an object".to_string())?;
            for (k, v) in local_obj {
                if merged.contains_key(k) {
                    return Err(format!("duplicate `$defs` entry `{k}`"));
                }
                merged.insert(k.clone(), v.clone());
            }
        }
        obj.insert("$defs".into(), Value::Object(merged));
    }
    summonr_proto::schema::inline_refs(&expanded)
}

fn normalize_steps(
    steps: &mut [Step],
    defs: &BTreeMap<String, Value>,
    data_tools: &mut std::collections::BTreeSet<String>,
    lot_tools: &mut std::collections::BTreeSet<String>,
    desugared_assert: &mut bool,
    seq: &mut usize,
) -> Result<(), String> {
    for (idx, s) in steps.iter_mut().enumerate() {
        let step_label = s.id.clone().unwrap_or_else(|| format!("#{}", idx + 1));
        if let Some(msg) = s.fail.take() {
            if s.operation.is_some()
                || s.model.is_some()
                || s.ritual.is_some()
                || s.each.is_some()
                || s.cond.is_some()
                || s.match_expr.is_some()
                || s.cases.is_some()
                || s.assert.is_some()
                || s.message.is_some()
                || s.arguments.is_some()
                || s.verify.is_some()
                || s.hold.is_some()
                || s.petition_ttl.is_some()
                || s.forecast.is_some()
                || s.steps.is_some()
                || s.then.is_some()
                || s.otherwise.is_some()
                || s.unknown.is_some()
                || s.retry.is_some()
                || s.fallback.is_some()
                || s.parallel.is_some()
                || s.on_failure.is_some()
                || s.keep.is_some()
                || s.version.is_some()
                || s.hash.is_some()
            {
                return Err("`fail` step cannot be combined with other step kinds or modifiers".into());
            }
            *seq += 1;
            *desugared_assert = true;
            let id = s.id.take().unwrap_or_else(|| format!("_fail_{seq}"));
            let failed = data_assert_step(id, msg);
            s.id = failed.id;
            s.operation = failed.operation;
            s.arguments = failed.arguments;
        } else if let Some(cond) = s.assert.take() {
            if s.operation.is_some()
                || s.model.is_some()
                || s.ritual.is_some()
                || s.each.is_some()
                || s.cond.is_some()
                || s.match_expr.is_some()
                || s.cases.is_some()
                || s.arguments.is_some()
                || s.verify.is_some()
                || s.hold.is_some()
                || s.petition_ttl.is_some()
                || s.forecast.is_some()
                || s.steps.is_some()
                || s.then.is_some()
                || s.otherwise.is_some()
                || s.unknown.is_some()
                || s.retry.is_some()
                || s.fallback.is_some()
                || s.parallel.is_some()
                || s.on_failure.is_some()
                || s.keep.is_some()
                || s.version.is_some()
                || s.hash.is_some()
            {
                return Err("`assert` step cannot be combined with other step kinds or modifiers".into());
            }
            *seq += 1;
            *desugared_assert = true;
            let inner_id = format!("_assert_{seq}");
            let msg = s
                .message
                .take()
                .unwrap_or_else(|| format!("assertion failed: {cond}"));
            let norm_cond = normalize_expr_refs(&cond)?;
            s.cond = Some(format!("not ({norm_cond})"));
            s.then = Some(vec![data_assert_step(inner_id, msg)]);
        } else if s.message.is_some() {
            return Err("step modifier `message` only applies to `assert`".into());
        }

        if let Some(op) = s.operation.clone() {
            if let Some(tool) = op.strip_prefix("data.") {
                data_tools.insert(tool.to_string());
            } else if let Some(tool) = op.strip_prefix("lot.") {
                lot_tools.insert(tool.to_string());
            }
            if op == "data.parse_json" {
                if let Some(args) = &mut s.arguments {
                    if let Some(sc) = args.get_mut("schema") {
                        *sc = resolve_ritual_schema(sc.clone(), defs)
                            .map_err(|e| format!("steps.{step_label}.arguments.schema: {e}"))?;
                    }
                }
            }
            if matches!(op.as_str(), "data.map" | "data.fold") {
                if let Some(args) = &mut s.arguments {
                    if let Some(Value::String(inner_op)) = args.get("operation") {
                        if let Some(t) = inner_op.strip_prefix("data.") {
                            data_tools.insert(t.to_string());
                        }
                    }
                    if let Some(inner_args) = args.get_mut("arguments") {
                        normalize_template_value(inner_args);
                    }
                }
            }
            if op == "data.filter" {
                if let Some(args) = &mut s.arguments {
                    if let Some(Value::String(pred)) = args.get_mut("predicate") {
                        *pred = normalize_expr_refs(pred)?;
                    }
                }
            }
            if op == "data.switch" {
                if let Some(args) = &mut s.arguments {
                    if let Some(Value::Array(cases)) = args.get_mut("cases") {
                        for case in cases.iter_mut() {
                            if let Some(when) = case.get("when").and_then(Value::as_str) {
                                let norm = normalize_expr_refs(when)?;
                                case["when"] = Value::String(norm);
                            }
                        }
                    }
                }
            }
        }
        if let Some(args) = &mut s.arguments {
            for v in args.values_mut() {
                normalize_template_value(v);
            }
        }
        if let Some(v) = &mut s.verify {
            if let Some(tool) = v.observe.strip_prefix("data.") {
                data_tools.insert(tool.to_string());
            }
            for val in v.arguments.values_mut() {
                normalize_template_value(val);
            }
            for val in v.expect.values_mut() {
                normalize_template_value(val);
            }
        }
        if let Some(hold) = &mut s.hold {
            normalize_template_value(hold);
        }
        if let Some(m) = &mut s.model {
            normalize_template_str(&mut m.prompt);
            if let Some(sc) = &mut m.schema {
                *sc = resolve_ritual_schema(sc.clone(), defs)
                    .map_err(|e| format!("steps.{step_label}.model.schema: {e}"))?;
            }
            match &mut m.images {
                Some(Images::One(r)) => normalize_template_str(r),
                Some(Images::Many(rs)) => rs.iter_mut().for_each(normalize_template_str),
                None => {}
            }
            if let Some(ab) = &mut m.abstain_if {
                *ab = normalize_expr_refs(ab)?;
            }
        }
        if let Some(cond) = &mut s.cond {
            *cond = normalize_expr_refs(cond)?;
        }
        if let Some(m) = &mut s.match_expr {
            *m = normalize_expr_refs(m)?;
        }
        if let Some(each) = &mut s.each {
            if let Some((var, rhs)) = each.split_once(" in ") {
                *each = format!("{} in {}", var.trim(), normalize_ref(rhs.trim()));
            }
        }
        for inner in s.child_blocks_mut() {
            normalize_steps(inner, defs, data_tools, lot_tools, desugared_assert, seq)?;
        }
    }
    Ok(())
}

/// Desugar ergonomic authoring shorthands into canonical ritual form.
pub fn normalize(def: &mut Ritual) -> Result<(), String> {
    if !def.defs.is_empty() {
        let mut expanded_defs = BTreeMap::new();
        for (name, sc) in &def.defs {
            let exp = expand_schema(sc.clone())
                .map_err(|e| format!("$defs.{name}: {e}"))?;
            expanded_defs.insert(name.clone(), exp);
        }
        let defs_root = Value::Object(
            [(
                "$defs".to_string(),
                Value::Object(expanded_defs.clone().into_iter().collect()),
            )]
            .into_iter()
            .collect(),
        );
        summonr_proto::schema::validate(&defs_root).map_err(|e| format!("$defs: {e}"))?;
        def.defs = expanded_defs;
    }
    for decl in def.inputs.values_mut() {
        // `number` (the JSON Schema word) is the same type as `decimal`.
        if decl.ty == "number" {
            decl.ty = "decimal".into();
        }
    }
    for (name, decl) in &mut def.inputs {
        if let Some(sc) = &mut decl.schema {
            *sc = resolve_ritual_schema(sc.clone(), &def.defs)
                .map_err(|e| format!("inputs.{name}.schema: {e}"))?;
        }
    }
    if let Some(sc) = &mut def.output_schema {
        *sc = resolve_ritual_schema(sc.clone(), &def.defs)
            .map_err(|e| format!("output_schema: {e}"))?;
    }
    for v in def.ret.values_mut() {
        normalize_template_value(v);
    }
    let mut data_tools = std::collections::BTreeSet::new();
    let mut lot_tools = std::collections::BTreeSet::new();
    let mut desugared_assert = false;
    let mut seq = 0;
    normalize_steps(&mut def.steps, &def.defs, &mut data_tools, &mut lot_tools, &mut desugared_assert, &mut seq)?;
    normalize_steps(&mut def.finally, &def.defs, &mut data_tools, &mut lot_tools, &mut desugared_assert, &mut seq)?;

    let mut from_requires: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for req in &mut def.requires {
        for v in req.on.values_mut() {
            normalize_template_str(v);
        }
        for v in req.into.values_mut() {
            normalize_template_value(v);
        }
        let entry = from_requires.entry(req.reagent.clone()).or_default();
        if !entry.contains(&req.action) {
            entry.push(req.action.clone());
        }
    }
    for (reagent, select) in from_requires {
        def.reagents
            .entry(reagent)
            .or_insert(ReagentDecl { select, version: None });
    }
    if !data_tools.is_empty() && !def.reagents.contains_key("data") {
        def.reagents.insert(
            "data".into(),
            ReagentDecl {
                select: data_tools.into_iter().collect(),
                version: None,
            },
        );
    } else if desugared_assert {
        let entry = def.reagents.entry("data".into()).or_insert(ReagentDecl {
            select: Vec::new(),
            version: None,
        });
        if !entry.select.iter().any(|t| t == "assert") {
            entry.select.push("assert".into());
        }
    }
    if !lot_tools.is_empty() && !def.reagents.contains_key("lot") {
        def.reagents.insert(
            "lot".into(),
            ReagentDecl {
                select: lot_tools.into_iter().collect(),
                version: None,
            },
        );
    }
    Ok(())
}

/// Maximum nesting depth permitted in ritual YAML/JSON documents.
pub const MAX_PARSE_DEPTH: usize = 64;
/// Maximum total visited nodes permitted in ritual YAML/JSON documents
/// (prevents YAML anchor/alias billion-laughs expansion DoS).
pub const MAX_PARSE_NODES: usize = 50_000;

/// Reject duplicate map keys, excessive nesting depth, and alias-expansion bombs
/// anywhere in a YAML or JSON document before deserializing into `Ritual`.
struct NoDupKeys<'a> {
    depth: usize,
    nodes: &'a std::cell::Cell<usize>,
}

impl<'a> NoDupKeys<'a> {
    fn new(nodes: &'a std::cell::Cell<usize>) -> Self {
        Self { depth: 0, nodes }
    }

    fn step_in<E: serde::de::Error>(&self) -> Result<Self, E> {
        let next_depth = self.depth + 1;
        if next_depth > MAX_PARSE_DEPTH {
            return Err(E::custom(format!(
                "ritual nesting depth exceeds maximum of {MAX_PARSE_DEPTH}"
            )));
        }
        Ok(Self {
            depth: next_depth,
            nodes: self.nodes,
        })
    }

    fn bump_node<E: serde::de::Error>(&self) -> Result<(), E> {
        let next = self.nodes.get() + 1;
        if next > MAX_PARSE_NODES {
            return Err(E::custom(format!(
                "ritual node count exceeds maximum of {MAX_PARSE_NODES} (possible YAML alias expansion)"
            )));
        }
        self.nodes.set(next);
        Ok(())
    }
}

impl<'de, 'a> serde::de::DeserializeSeed<'de> for NoDupKeys<'a> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        self.bump_node::<D::Error>()?;
        d.deserialize_any(self)
    }
}

impl<'de, 'a> serde::de::Visitor<'de> for NoDupKeys<'a> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any YAML or JSON value")
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> { Ok(()) }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> { Ok(()) }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> { Ok(()) }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> { Ok(()) }
    fn visit_str<E>(self, _: &str) -> Result<(), E> { Ok(()) }
    fn visit_bytes<E>(self, _: &[u8]) -> Result<(), E> { Ok(()) }
    fn visit_none<E>(self) -> Result<(), E> { Ok(()) }
    fn visit_unit<E>(self) -> Result<(), E> { Ok(()) }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let child = self.step_in::<A::Error>()?;
        while seq
            .next_element_seed(NoDupKeys {
                depth: child.depth,
                nodes: child.nodes,
            })?
            .is_some()
        {}
        Ok(())
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let child = self.step_in::<A::Error>()?;
        let mut seen = std::collections::HashSet::<String>::new();
        while let Some(k) = map.next_key::<String>()? {
            if !seen.insert(k.clone()) {
                return Err(serde::de::Error::custom(format!("duplicate key `{k}`")));
            }
            map.next_value_seed(NoDupKeys {
                depth: child.depth,
                nodes: child.nodes,
            })?;
        }
        Ok(())
    }
}

/// Format a `serde_yaml::Error` with line and column context when available.
pub fn format_yaml_error(e: &serde_yaml::Error) -> String {
    match e.location() {
        Some(loc) => format!("line {}, column {}: {e}", loc.line(), loc.column()),
        None => e.to_string(),
    }
}

pub fn definition_error(error: &impl std::fmt::Display) -> String {
    let message = error.to_string();
    if message.contains("unknown field `essence`") {
        format!("{message}. Rename `essence:` to `mana:`.")
    } else {
        message
    }
}

/// Lightweight AST that preserves exact map key insertion order from YAML or JSON.
enum OrderedValue {
    Scalar,
    String(String),
    Array(Vec<OrderedValue>),
    Object(Vec<(String, OrderedValue)>),
}

impl OrderedValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            OrderedValue::String(s) => Some(s.as_str()),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&[OrderedValue]> {
        match self {
            OrderedValue::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }
    fn as_object(&self) -> Option<&[(String, OrderedValue)]> {
        match self {
            OrderedValue::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }
    fn get(&self, key: &str) -> Option<&OrderedValue> {
        self.as_object()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
}

struct BoundedOrderedValue<'a> {
    depth: usize,
    nodes: &'a std::cell::Cell<usize>,
}

impl<'a> BoundedOrderedValue<'a> {
    fn new(nodes: &'a std::cell::Cell<usize>) -> Self {
        Self { depth: 0, nodes }
    }

    fn step_in<E: serde::de::Error>(&self) -> Result<Self, E> {
        let next_depth = self.depth + 1;
        if next_depth > MAX_PARSE_DEPTH {
            return Err(E::custom(format!(
                "ritual nesting depth exceeds maximum of {MAX_PARSE_DEPTH}"
            )));
        }
        Ok(Self {
            depth: next_depth,
            nodes: self.nodes,
        })
    }

    fn bump_node<E: serde::de::Error>(&self) -> Result<(), E> {
        let next = self.nodes.get() + 1;
        if next > MAX_PARSE_NODES {
            return Err(E::custom(format!(
                "ritual node count exceeds maximum of {MAX_PARSE_NODES} (possible YAML alias expansion)"
            )));
        }
        self.nodes.set(next);
        Ok(())
    }
}

impl<'de, 'a> serde::de::DeserializeSeed<'de> for BoundedOrderedValue<'a> {
    type Value = OrderedValue;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        self.bump_node::<D::Error>()?;
        d.deserialize_any(self)
    }
}

impl<'de, 'a> serde::de::Visitor<'de> for BoundedOrderedValue<'a> {
    type Value = OrderedValue;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("any YAML or JSON value")
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(OrderedValue::Scalar)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(OrderedValue::Scalar)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(OrderedValue::Scalar)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(OrderedValue::Scalar)
    }
    fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
        Ok(OrderedValue::String(s.to_string()))
    }
    fn visit_string<E>(self, s: String) -> Result<Self::Value, E> {
        Ok(OrderedValue::String(s))
    }
    fn visit_bytes<E>(self, _: &[u8]) -> Result<Self::Value, E> {
        Ok(OrderedValue::Scalar)
    }
    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(OrderedValue::Scalar)
    }
    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(OrderedValue::Scalar)
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> Result<Self::Value, A::Error> {
        let child = self.step_in::<A::Error>()?;
        let mut out = Vec::new();
        while let Some(v) = seq.next_element_seed(BoundedOrderedValue {
            depth: child.depth,
            nodes: child.nodes,
        })? {
            out.push(v);
        }
        Ok(OrderedValue::Array(out))
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let child = self.step_in::<A::Error>()?;
        let mut out = Vec::new();
        while let Some(k) = map.next_key::<String>()? {
            let v = map.next_value_seed(BoundedOrderedValue {
                depth: child.depth,
                nodes: child.nodes,
            })?;
            out.push((k, v));
        }
        Ok(OrderedValue::Object(out))
    }
}

impl<'de> serde::Deserialize<'de> for OrderedValue {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::DeserializeSeed;
        let nodes = std::cell::Cell::new(0usize);
        BoundedOrderedValue::new(&nodes).deserialize(d)
    }
}

fn steps_have_pending_schema_order(steps: &[Step]) -> bool {
    lint::walk(steps).any(|s| {
        s.model
            .as_ref()
            .is_some_and(|m| m.schema_order == Some(summonr_proto::schema::SchemaOrder::Pending))
    })
}

fn has_pending_schema_order(def: &Ritual) -> bool {
    steps_have_pending_schema_order(&def.steps) || steps_have_pending_schema_order(&def.finally)
}

fn extract_order_from_schema(
    node: &OrderedValue,
    defs: &BTreeMap<String, &OrderedValue>,
    ptr: &str,
    depth: usize,
    out: &mut BTreeMap<String, Vec<String>>,
    compact_paths: &mut BTreeSet<String>,
) -> Result<(), String> {
    if depth > 32 {
        return Err("schema nesting depth exceeds maximum of 32".into());
    }
    match node {
        OrderedValue::Array(arr) if arr.len() == 1 => {
            let is_typed_list = matches!(arr[0], OrderedValue::Object(_) | OrderedValue::Array(_))
                || arr[0]
                    .as_str()
                    .is_some_and(|s| inputs::is_compact_type_token(s.trim()));
            if is_typed_list {
                let child_ptr = format!("{ptr}/items");
                extract_order_from_schema(&arr[0], defs, &child_ptr, depth + 1, out, compact_paths)?;
            }
        }
        OrderedValue::Object(entries) => {
            let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
            let is_json_schema = inputs::is_json_schema_keys(&keys);
            if is_json_schema {
                if let Some(ref_str) = node.get("$ref").and_then(OrderedValue::as_str) {
                    if let Some(name) = ref_str.strip_prefix("#/$defs/") {
                        if let Some(target) = defs.get(name) {
                            extract_order_from_schema(
                                target,
                                defs,
                                ptr,
                                depth + 1,
                                out,
                                compact_paths,
                            )?;
                        }
                    }
                }
                if let Some(props) = node.get("properties").and_then(OrderedValue::as_object) {
                    let names: Vec<String> = props.iter().map(|(k, _)| k.clone()).collect();
                    out.insert(ptr.to_string(), names);
                    for (pk, pv) in props {
                        let child_ptr = format!(
                            "{ptr}/properties/{}",
                            summonr_proto::schema::escape_pointer_segment(pk)
                        );
                        extract_order_from_schema(pv, defs, &child_ptr, depth + 1, out, compact_paths)?;
                    }
                }
                if let Some(items) = node.get("items") {
                    let child_ptr = format!("{ptr}/items");
                    extract_order_from_schema(items, defs, &child_ptr, depth + 1, out, compact_paths)?;
                }
            } else {
                let mut names = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    let name = k.strip_suffix('?').unwrap_or(k).to_string();
                    let child_ptr = format!(
                        "{ptr}/properties/{}",
                        summonr_proto::schema::escape_pointer_segment(&name)
                    );
                    extract_order_from_schema(v, defs, &child_ptr, depth + 1, out, compact_paths)?;
                    names.push(name);
                }
                out.insert(ptr.to_string(), names);
                compact_paths.insert(ptr.to_string());
            }
        }
        _ => {}
    }
    Ok(())
}

fn reorder_compact_required(
    schema: &mut Value,
    order: &BTreeMap<String, Vec<String>>,
    compact_paths: &BTreeSet<String>,
) {
    for ptr in compact_paths {
        let Some(keys) = order.get(ptr) else {
            continue;
        };
        let target = if ptr.is_empty() {
            Some(&mut *schema)
        } else {
            schema.pointer_mut(ptr)
        };
        let Some(obj) = target.and_then(Value::as_object_mut) else {
            continue;
        };
        let Some(req) = obj.get("required").and_then(Value::as_array) else {
            continue;
        };
        let req_set: BTreeSet<&str> = req.iter().filter_map(Value::as_str).collect();
        let ordered: Vec<Value> = keys
            .iter()
            .filter(|k| req_set.contains(k.as_str()))
            .map(|k| Value::String(k.clone()))
            .collect();
        if ordered.len() == req.len() {
            obj.insert("required".into(), Value::Array(ordered));
        }
    }
}

fn apply_schema_orders_to_steps(
    steps: &mut [Step],
    raw_steps: Option<&[OrderedValue]>,
    top_defs: &BTreeMap<String, &OrderedValue>,
) -> Result<(), String> {
    let Some(raw_steps) = raw_steps else {
        return Ok(());
    };
    for (step, raw_step) in steps.iter_mut().zip(raw_steps.iter()) {
        if let Some(m) = &mut step.model {
            if m.schema_order == Some(summonr_proto::schema::SchemaOrder::Pending) {
                if let Some(raw_schema) = raw_step.get("model").and_then(|rm| rm.get("schema")) {
                    let mut defs = top_defs.clone();
                    if let Some(local_defs) =
                        raw_schema.get("$defs").and_then(OrderedValue::as_object)
                    {
                        for (k, v) in local_defs {
                            defs.insert(k.clone(), v);
                        }
                    }
                    let mut order = BTreeMap::new();
                    let mut compact_paths = BTreeSet::new();
                    extract_order_from_schema(
                        raw_schema,
                        &defs,
                        "",
                        0,
                        &mut order,
                        &mut compact_paths,
                    )?;
                    if let Some(schema) = &mut m.schema {
                        reorder_compact_required(schema, &order, &compact_paths);
                    }
                    m.schema_order = Some(summonr_proto::schema::SchemaOrder::Map(order));
                } else {
                    m.schema_order = Some(summonr_proto::schema::SchemaOrder::Map(BTreeMap::new()));
                }
            }
        }
        apply_schema_orders_to_steps(
            step.steps.as_deref_mut().unwrap_or(&mut []),
            raw_step.get("steps").and_then(OrderedValue::as_array),
            top_defs,
        )?;
        apply_schema_orders_to_steps(
            step.then.as_deref_mut().unwrap_or(&mut []),
            raw_step.get("then").and_then(OrderedValue::as_array),
            top_defs,
        )?;
        apply_schema_orders_to_steps(
            step.otherwise.as_deref_mut().unwrap_or(&mut []),
            raw_step.get("else").and_then(OrderedValue::as_array),
            top_defs,
        )?;
        if let Some(cases) = &mut step.cases {
            if let Some(raw_cases) = raw_step.get("cases") {
                for (k, branch) in cases.iter_mut() {
                    apply_schema_orders_to_steps(
                        branch.as_mut_slice(),
                        raw_cases.get(k).and_then(OrderedValue::as_array),
                        top_defs,
                    )?;
                }
            }
        }
        apply_schema_orders_to_steps(
            step.unknown.as_deref_mut().unwrap_or(&mut []),
            raw_step.get("unknown").and_then(OrderedValue::as_array),
            top_defs,
        )?;
        apply_schema_orders_to_steps(
            step.fallback.as_deref_mut().unwrap_or(&mut []),
            raw_step.get("fallback").and_then(OrderedValue::as_array),
            top_defs,
        )?;
    }
    Ok(())
}

fn apply_pending_schema_orders(def: &mut Ritual, raw: &OrderedValue) -> Result<(), String> {
    let mut top_defs = BTreeMap::new();
    for key in ["$defs", "defs"] {
        if let Some(entries) = raw.get(key).and_then(OrderedValue::as_object) {
            for (k, v) in entries {
                top_defs.insert(k.clone(), v);
            }
        }
    }
    apply_schema_orders_to_steps(
        &mut def.steps,
        raw.get("steps").and_then(OrderedValue::as_array),
        &top_defs,
    )?;
    apply_schema_orders_to_steps(
        &mut def.finally,
        raw.get("finally").and_then(OrderedValue::as_array),
        &top_defs,
    )
}

fn collect_step_schema_orders(
    steps: &[Step],
    prefix: &str,
    out: &mut BTreeMap<String, summonr_proto::schema::SchemaOrder>,
) {
    for (idx, s) in steps.iter().enumerate() {
        let label = s
            .id
            .clone()
            .unwrap_or_else(|| format!("#{}", idx + 1));
        let key = if prefix.is_empty() {
            label
        } else {
            format!("{prefix}/{label}")
        };
        if let Some(order) = s.model.as_ref().and_then(|m| m.schema_order.clone()) {
            out.insert(key.clone(), order);
        }
        for inner in s.child_blocks() {
            collect_step_schema_orders(inner, &key, out);
        }
    }
}

/// Collect every model step's explicit `schema_order` in a ritual, keyed by step path.
pub fn collect_schema_orders(def: &Ritual) -> BTreeMap<String, summonr_proto::schema::SchemaOrder> {
    let mut out = BTreeMap::new();
    collect_step_schema_orders(&def.steps, "", &mut out);
    collect_step_schema_orders(&def.finally, "finally", &mut out);
    out
}

fn finalize_parsed(
    mut def: Ritual,
    parse_ordered: impl FnOnce() -> Result<OrderedValue, String>,
) -> Result<Ritual, String> {
    let needs_order = has_pending_schema_order(&def);
    normalize(&mut def)?;
    if needs_order {
        let raw = parse_ordered()?;
        apply_pending_schema_orders(&mut def, &raw)?;
    }
    Ok(def)
}

/// Hard upper bound on ritual YAML/JSON definition source size (1 MiB).
pub const MAX_RITUAL_SOURCE_BYTES: usize = 1024 * 1024;

/// Parse an untrusted YAML/JSON document into a `serde_json::Value` with hard
/// bounds on nesting depth, total visited nodes (preventing YAML alias/anchor
/// billion-laughs expansion), and duplicate mapping keys.
pub fn parse_yaml_value(text: &str) -> Result<Value, String> {
    use serde::de::DeserializeSeed;
    let nodes = std::cell::Cell::new(0usize);
    let de = serde_yaml::Deserializer::from_str(text);
    NoDupKeys::new(&nodes)
        .deserialize(de)
        .map_err(|e| format_yaml_error(&e))?;
    serde_yaml::from_str(text).map_err(|e| format_yaml_error(&e))
}

pub fn parse_file(text: &str) -> Result<Ritual, String> {
    if text.len() > MAX_RITUAL_SOURCE_BYTES {
        return Err(format!(
            "ritual source exceeds maximum size of {MAX_RITUAL_SOURCE_BYTES} bytes (got {} bytes)",
            text.len()
        ));
    }
    use serde::de::DeserializeSeed;
    let nodes = std::cell::Cell::new(0usize);
    let de = serde_yaml::Deserializer::from_str(text);
    NoDupKeys::new(&nodes)
        .deserialize(de)
        .map_err(|e| format_yaml_error(&e))?;
    let def: Ritual = serde_yaml::from_str(text).map_err(|e| {
        definition_error(&format_yaml_error(&e))
    })?;
    finalize_parsed(def, || {
        serde_yaml::from_str(text).map_err(|e| format_yaml_error(&e))
    })
}

/// JSON is parsed strictly as JSON; builders are never executed here.
pub fn parse_definition(path: &Path, text: &str) -> Result<Ritual, String> {
    if text.len() > MAX_RITUAL_SOURCE_BYTES {
        return Err(format!(
            "{}: ritual source exceeds maximum size of {MAX_RITUAL_SOURCE_BYTES} bytes (got {} bytes)",
            path.display(),
            text.len()
        ));
    }
    let json_err = |e: &serde_json::Error, detail: &dyn std::fmt::Display| {
        format!(
            "{}: line {}, column {}: invalid JSON definition: {detail}",
            path.display(),
            e.line(),
            e.column()
        )
    };
    let def: Ritual = match path.extension().and_then(|s| s.to_str()) {
        Some("json") => {
            use serde::de::DeserializeSeed;
            let nodes = std::cell::Cell::new(0usize);
            let mut de = serde_json::Deserializer::from_str(text);
            NoDupKeys::new(&nodes)
                .deserialize(&mut de)
                .map_err(|e| json_err(&e, &e))?;
            de.end().map_err(|e| json_err(&e, &e))?;
            serde_json::from_str(text).map_err(|e| json_err(&e, &definition_error(&e)))?
        }
        Some("py") => {
            return Err("Python builders are not executable ritual inputs. Run a trusted builder explicitly with Python, then compile its emitted .json definition.".into());
        }
        _ => return parse_file(text).map_err(|e| format!("{}: {e}", path.display())),
    };
    finalize_parsed(def, || {
        serde_json::from_str(text).map_err(|e| json_err(&e, &e))
    })
}

pub fn canonical_json(def: &Ritual) -> String {
    canonical_value(def, false).to_string()
}

pub fn canonical_value(def: &Ritual, legacy: bool) -> Value {
    // serde_json maps are ordered by key, so this form is stable.
    let mut value = serde_json::to_value(def).expect("Ritual is serializable");
    if legacy {
        let fields = value.as_object_mut().expect("Ritual is an object");
        let mana = fields.remove("mana").expect("Ritual has a mana field");
        fields.insert("essence".into(), mana);
    }
    value
}

pub fn content_hash(def: &Ritual) -> String {
    sha256_hex(canonical_json(def).as_bytes())
}

pub fn legacy_content_hash(def: &Ritual) -> String {
    sha256_hex(canonical_value(def, true).to_string().as_bytes())
}

/// Decode persisted definitions and signed-pack definitions without changing their stored bytes.
/// Authoring routes deserialize Ritual directly and reject the old spelling.
pub fn decode_stored_value(mut value: Value) -> serde_json::Result<(Ritual, bool)> {
    let mut legacy = false;
    if let Some(fields) = value.as_object_mut() {
        if fields.contains_key("mana") && fields.contains_key("essence") {
            return Err(serde::de::Error::custom(
                "stored ritual cannot contain both `mana` and legacy `essence`",
            ));
        }
        if let Some(mana) = fields.remove("essence") {
            fields.insert("mana".into(), mana);
            legacy = true;
        }
    }
    serde_json::from_value(value).map(|definition| (definition, legacy))
}

pub fn decode_stored(text: &str) -> serde_json::Result<Ritual> {
    decode_stored_value(serde_json::from_str(text)?).map(|(definition, _)| definition)
}

/// What a resolver returns for a saved ritual: version, content hash, definition.
pub type Resolved = (u32, String, Ritual);
pub type Resolver<'a> = &'a dyn Fn(&str, Option<u32>) -> Option<Resolved>;

fn pin_steps(steps: &mut [Step], resolve: Resolver) -> Result<(), String> {
    for s in steps {
        if let Some(name) = s.ritual.clone() {
            let (ver, hash, _) = resolve(&name, s.version).ok_or_else(|| match s.version {
                Some(v) => format!("ritual step: `{name}` version {v} is not in the grimoire"),
                None => format!("ritual step: `{name}` is not in the grimoire; inscribe it first"),
            })?;
            s.version = Some(ver);
            s.hash = Some(hash);
        }
        for inner in s.child_blocks_mut() {
            pin_steps(inner, resolve)?;
        }
    }
    Ok(())
}

/// Embed bound documents using `read_doc` and pin child rituals, so the saved
/// definition no longer depends on files or on later versions of anything it calls.
pub fn prepare_with_reader(
    def: &mut Ritual,
    resolve: Resolver,
    read_doc: &dyn Fn(&str) -> Result<String, String>,
) -> Result<(), String> {
    for (name, b) in def.bindings.iter_mut() {
        if b.content.is_none() {
            let rel = b
                .document
                .clone()
                .ok_or_else(|| format!("binding `{name}` needs `document` or `content`"))?;
            let text = read_doc(&rel).map_err(|e| format!("binding `{name}`: {e}"))?;
            b.content = Some(text);
        }
        b.hash = Some(sha256_hex(b.content.as_deref().unwrap_or("").as_bytes()));
    }
    pin_steps(&mut def.steps, resolve)?;
    pin_steps(&mut def.finally, resolve)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whet_r29_normalize_ref_two_segment_steps_shorthand() {
        // Kills foil-summonr-b7ed3a49 (L6: `segs.len() >= 2` -> `segs.len() > 2`).
        assert_eq!(normalize_ref("steps.fetch"), "steps.fetch.output");
        assert_eq!(normalize_ref("steps.fetch.output"), "steps.fetch.output");
        assert_eq!(normalize_ref("steps.fetch.field"), "steps.fetch.output.field");
        assert_eq!(normalize_ref("inputs.text"), "inputs.text");
    }

    #[test]
    fn r22_0003_normalize_expr_refs_preserves_minus_operator() {
        assert_eq!(
            normalize_expr_refs("steps.count-1 > 0").unwrap(),
            "steps.count.output-1 > 0"
        );
        assert_eq!(
            normalize_expr_refs("steps.a-steps.b").unwrap(),
            "steps.a.output-steps.b.output"
        );
        // Braced hyphenated step reference still normalizes cleanly
        assert_eq!(
            normalize_expr_refs("${steps.my-step} > 0").unwrap(),
            "steps.my-step.output > 0"
        );
    }

    #[test]
    fn r22_0003_assert_rejects_forbidden_modifiers() {
        for modifier in [
            "on_failure: continue",
            "retry: 2",
            "fallback:\n      - fail: nope",
            "parallel: 2",
            "keep: [a]",
            "version: 1",
            "hash: abcdef",
        ] {
            let yaml = format!(
                "ritual: bad-assert\nmana: {{requests: 0}}\nsteps:\n  - assert: \"true\"\n    {modifier}\nreturn: {{ok: true}}\n"
            );
            let err = parse_file(&yaml).unwrap_err();
            assert!(
                err.contains("`assert` step cannot be combined"),
                "expected assert modifier rejection for `{modifier}`, got: {err}"
            );
        }
    }

    #[test]
    fn r22_0003_yaml_json_depth_alias_and_trailing_garbage_rejected() {
        // 1. Deeply nested YAML (> MAX_PARSE_DEPTH) is rejected
        let mut deep_yaml = String::from("ritual: deep\nmana: {requests: 0}\nsteps: []\nreturn: ");
        for _ in 0..(MAX_PARSE_DEPTH + 5) {
            deep_yaml.push_str("{a: ");
        }
        deep_yaml.push('1');
        for _ in 0..(MAX_PARSE_DEPTH + 5) {
            deep_yaml.push('}');
        }
        let err = parse_file(&deep_yaml).unwrap_err();
        assert!(err.contains("nesting depth exceeds"), "{err}");

        // 2. YAML billion-laughs anchor/alias bomb is rejected by MAX_PARSE_NODES
        let bomb = "a: &a [1, 1, 1, 1, 1, 1, 1, 1, 1, 1]\n\
                    b: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a, *a]\n\
                    c: &c [*b, *b, *b, *b, *b, *b, *b, *b, *b, *b]\n\
                    d: &d [*c, *c, *c, *c, *c, *c, *c, *c, *c, *c]\n\
                    e: &e [*d, *d, *d, *d, *d, *d, *d, *d, *d, *d]\n";
        let err = parse_file(bomb).unwrap_err();
        assert!(err.contains("node count exceeds"), "{err}");

        // 3. JSON with trailing garbage after root object is rejected via de.end()
        let trailing_json = r#"{"ritual":"x","mana":{"requests":0},"steps":[],"return":{"ok":true}} trailing"#;
        let err = parse_definition(Path::new("bad.json"), trailing_json).unwrap_err();
        assert!(err.contains("invalid JSON definition"), "{err}");
    }

    #[test]
    fn whet_r35_is_bare_ref_first_char_boundary() {
        // Kills foil-summonr-3c6a7a5d (L22: `(first.is_ascii_alphabetic() || first == '_')` -> `first != '_'`):
        assert!(is_bare_ref("_inputs.x"));
        assert!(is_bare_ref("inputs.x"));
        assert!(!is_bare_ref("123"));
        assert!(!is_bare_ref("-foo"));

        let mut price = "$100".to_string();
        normalize_template_str(&mut price);
        assert_eq!(price, "$100");

        let mut underscored = "$_a".to_string();
        normalize_template_str(&mut underscored);
        assert_eq!(underscored, "${_a}");
    }
}
