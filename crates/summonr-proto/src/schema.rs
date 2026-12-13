//! A deliberately specified JSON Schema subset, checked before execution.
//! Unsupported assertions are errors, never silently ignored.
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};

/// Closed JSON Schema for a tool's object arguments (`additionalProperties: false`).
pub fn object_schema(props: &[(&str, Value)], required: &[&str]) -> Value {
    let mut map = Map::with_capacity(props.len());
    for (k, v) in props {
        map.insert((*k).to_string(), v.clone());
    }
    json!({
        "type": "object",
        "properties": Value::Object(map),
        "required": required,
        "additionalProperties": false,
    })
}

/// Whether `v` contains a `${...}` template placeholder anywhere inside.
pub fn contains_template(v: &Value) -> bool {
    match v {
        Value::String(s) => s.contains("${"),
        Value::Array(a) => a.iter().any(contains_template),
        Value::Object(m) => m.values().any(contains_template),
        _ => false,
    }
}

/// Validate tool arguments against `schema`. When `reject_templates` is true
/// (after template rendering), checks the entire object against `schema`; when
/// false (at compile time), validates required/known keys and checks every
/// literal value while skipping values containing `${...}`. Also validates the
/// nested `schema` argument for `data.parse_json`, `file.read_json`, and
/// `http.get_json`.
pub fn validate_arguments_against_schema(
    op: &str,
    schema: &Value,
    arguments: &Value,
    reject_templates: bool,
) -> Result<(), String> {
    if matches!(op, "data.parse_json" | "file.read_json" | "http.get_json") {
        if let Some(s) = arguments.get("schema") {
            validate(s)?;
        }
    }
    if reject_templates {
        return check(schema, arguments, "arguments");
    }
    let args = arguments.as_object().ok_or("arguments must be an object")?;
    check_argument_names(op, schema, args)?;
    for (name, v) in args {
        let sub = &schema["properties"][name];
        if contains_template(v) {
            continue;
        }
        check(sub, v, name)?;
    }
    Ok(())
}

/// Check argument names against a closed schema. An unknown name is reported
/// with the names the operation takes and, when one is close or is the only
/// required argument left unset, the name that was probably meant.
fn check_argument_names(op: &str, schema: &Value, args: &Map<String, Value>) -> Result<(), String> {
    let props = schema["properties"].as_object();
    let required: Vec<&str> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let missing: Vec<&str> = required.iter().copied().filter(|r| !args.contains_key(*r)).collect();
    let unknown: Vec<&str> = args
        .keys()
        .map(String::as_str)
        .filter(|k| props.is_none_or(|p| !p.contains_key(*k)))
        .collect();
    if unknown.is_empty() && missing.is_empty() {
        return Ok(());
    }
    let optional: Vec<&str> = props
        .into_iter()
        .flat_map(|p| p.keys().map(String::as_str))
        .filter(|k| !required.contains(k))
        .collect();
    let mut takes = if required.is_empty() && optional.is_empty() {
        "no arguments".to_string()
    } else {
        required.join(", ")
    };
    if !optional.is_empty() {
        let opt = optional.join(", ");
        takes = if required.is_empty() { format!("{opt} (optional)") } else { format!("{takes}; optional: {opt}") };
    }
    if unknown.is_empty() {
        let named: Vec<String> = missing.iter().map(|m| Value::from(*m).to_string()).collect();
        return Err(format!(
            "missing required argument{} {}; {op} takes {takes}",
            if missing.len() == 1 { "" } else { "s" },
            named.join(", ")
        ));
    }
    // The names an unknown argument may stand for: unset, and accepted.
    let unset: Vec<&str> = required
        .iter()
        .chain(optional.iter())
        .copied()
        .filter(|k| !args.contains_key(*k))
        .collect();
    let guess = |u: &str| {
        crate::util::did_you_mean(u, unset.iter().copied()).or(
            // The same role under another name: one unknown, one required left.
            (unknown.len() == 1 && missing.len() == 1).then(|| missing[0]),
        )
    };
    let named: Vec<String> = unknown.iter().map(|u| Value::from(*u).to_string()).collect();
    let mut msg = format!(
        "unknown argument{} {}",
        if unknown.len() == 1 { "" } else { "s" },
        named.join(", ")
    );
    let hints: Vec<String> = unknown
        .iter()
        .filter_map(|u| guess(u).map(|g| (u, g)))
        .map(|(u, g)| {
            if unknown.len() == 1 {
                format!("did you mean {}?", Value::from(g))
            } else {
                format!("did you mean {} for {}?", Value::from(g), Value::from(*u))
            }
        })
        .collect();
    msg = format!("{msg}; {op} takes {takes}");
    if !hints.is_empty() {
        msg = format!("{msg}; {}", hints.join(" "));
    }
    let guessed: Vec<&str> = unknown.iter().filter_map(|u| guess(u)).collect();
    let still_missing: Vec<String> = missing
        .iter()
        .filter(|m| !guessed.contains(m))
        .map(|m| Value::from(*m).to_string())
        .collect();
    if !still_missing.is_empty() {
        msg = format!("{msg}; missing required argument {}", still_missing.join(", "));
    }
    Err(msg)
}

const MAX_REF_DEPTH: usize = 32;
const MAX_SCHEMA_NODES: usize = 10_000;
const NON_NULL_TYPES: &[&str] = &["object", "array", "string", "boolean", "integer", "number"];

/// Parse a schema's `type` field into `(base_type, nullable)`.
/// Accepts a single supported type string or a two-element array of one
/// non-null supported type and `"null"` (in either order). Every other union
/// (e.g. `["string", "integer"]`, three elements, `["null", "null"]`, unknown
/// type names) is refused.
pub fn parse_type(v: &Value) -> Result<(&str, bool), String> {
    if let Some(t) = v.as_str().filter(|t| NON_NULL_TYPES.contains(t) || *t == "null") {
        return Ok((t, false));
    }
    if let Some(t) = v.as_array().and_then(|types| nullable_type_pair(types)) {
        return Ok((t, true));
    }
    Err("schema type must be a supported single type or [type, \"null\"]".into())
}

pub fn nullable_type_pair(types: &[Value]) -> Option<&str> {
    let [a, b] = types else { return None };
    match (a.as_str()?, b.as_str()?) {
        (t, "null") | ("null", t) if NON_NULL_TYPES.contains(&t) => Some(t),
        _ => None,
    }
}

pub fn validate(s: &Value) -> Result<(), String> {
    let root_defs = match s.get("$defs") {
        Some(v) => Some(
            v.as_object()
                .ok_or_else(|| "$defs must be an object".to_string())?,
        ),
        None => None,
    };
    let mut visiting = Vec::new();
    let mut nodes = 0usize;
    validate_with_defs(s, root_defs, true, 0, &mut visiting, &mut nodes)
}

fn cmp_json_number(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    let to_i128 = |v: &Value| {
        v.as_i64()
            .map(i128::from)
            .or_else(|| v.as_u64().map(i128::from))
    };
    if let (Some(ai), Some(bi)) = (to_i128(a), to_i128(b)) {
        return Some(ai.cmp(&bi));
    }
    a.as_f64()?.partial_cmp(&b.as_f64()?)
}

fn resolve_ref<'a>(r: &'a str, root_defs: Option<&'a Map<String, Value>>) -> Result<(&'a str, &'a Value), String> {
    let name = r
        .strip_prefix("#/$defs/")
        .filter(|n| !n.is_empty() && !n.contains('/'))
        .ok_or_else(|| format!("unsupported $ref `{r}`; only local `#/$defs/<name>` is supported"))?;
    let target = root_defs
        .and_then(|defs| defs.get(name))
        .ok_or_else(|| format!("unresolved $ref `{r}`"))?;
    Ok((name, target))
}

fn validate_with_defs(
    s: &Value,
    root_defs: Option<&Map<String, Value>>,
    is_root: bool,
    depth: usize,
    visiting: &mut Vec<String>,
    nodes: &mut usize,
) -> Result<(), String> {
    if depth > MAX_REF_DEPTH {
        return Err(format!("schema/$ref nesting exceeds {MAX_REF_DEPTH} levels"));
    }
    *nodes += 1;
    if *nodes > MAX_SCHEMA_NODES {
        return Err(format!("schema expansion exceeds {MAX_SCHEMA_NODES} nodes"));
    }
    let o = s.as_object().ok_or("schema must be an object")?;
    for (k, v) in o {
        match k.as_str() {
            "$defs" => {
                if !is_root {
                    return Err("`$defs` is only supported at the schema root".into());
                }
                let defs = v.as_object().ok_or("`$defs` must be an object")?;
                for (name, def) in defs {
                    if name.trim().is_empty() || name.contains('/') {
                        return Err(format!("invalid `$defs` entry `{name}`"));
                    }
                    visiting.push(name.clone());
                    validate_with_defs(def, root_defs, false, depth, visiting, nodes)?;
                    visiting.pop();
                }
            }
            "$ref" => {
                let r = v.as_str().ok_or("`$ref` must be a string")?;
                let (name, target) = resolve_ref(r, root_defs)?;
                if visiting.iter().any(|n| n == name) {
                    return Err(format!("cyclic $ref `{r}`"));
                }
                visiting.push(name.to_string());
                validate_with_defs(target, root_defs, false, depth + 1, visiting, nodes)?;
                visiting.pop();
            }
            "type" => {
                parse_type(v)?;
            }
            "enum" if v.as_array().is_some_and(|a| !a.is_empty()) => (),
            "properties" => {
                for child in v
                    .as_object()
                    .ok_or("properties must be an object")?
                    .values()
                {
                    validate_with_defs(child, root_defs, false, depth + 1, visiting, nodes)?;
                }
            }
            "items" => validate_with_defs(v, root_defs, false, depth + 1, visiting, nodes)?,
            "required" => {
                let a = v.as_array().ok_or("required must be an array")?;
                let mut seen = std::collections::HashSet::new();
                for x in a {
                    let name = x.as_str().ok_or("required entries must be strings")?;
                    if !seen.insert(name) {
                        return Err("duplicate required field".into());
                    }
                }
            }
            "additionalProperties" if v.is_boolean() => (),
            "minimum" | "maximum" if v.is_number() => (),
            "minLength" | "maxLength" | "minItems" | "maxItems" if v.as_u64().is_some() => (),
            "title" | "description" if v.is_string() => (),
            "default" => (),
            _ => return Err(format!("unsupported or malformed schema keyword `{k}`")),
        }
    }
    if let (Some(a), Some(b)) = (o.get("minimum"), o.get("maximum")) {
        if cmp_json_number(a, b) == Some(std::cmp::Ordering::Greater) {
            return Err("minimum exceeds maximum".into());
        }
    }
    for (lo, hi) in [("minLength", "maxLength"), ("minItems", "maxItems")] {
        if let (Some(a), Some(b)) = (s[lo].as_u64(), s[hi].as_u64()) {
            if a > b {
                return Err(format!("{lo} exceeds {hi}"));
            }
        }
    }
    Ok(())
}

fn intersect_types(a: &Value, b: &Value) -> Result<Value, String> {
    let (ta, na) = parse_type(a)?;
    let (tb, nb) = parse_type(b)?;
    let allow_null = na && nb;
    let base = match (ta, tb) {
        (x, y) if x == y => Some(x),
        ("integer", "number") | ("number", "integer") => Some("integer"),
        ("null", _) if nb => Some("null"),
        (_, "null") if na => Some("null"),
        _ => None,
    };
    match (base, allow_null) {
        (Some("null"), _) | (None, true) => Ok(Value::String("null".into())),
        (Some(t), false) => Ok(Value::String(t.into())),
        (Some(t), true) => Ok(json!([t, "null"])),
        (None, false) => Err(format!("conflicting $ref and sibling `type` constraints: {a} vs {b}")),
    }
}

/// Conjoin sibling constraints `sibling` into an already-inlined `$ref` target
/// `base`, never weakening any constraint from either side.
fn merge_schema_constraints(
    base: &mut Map<String, Value>,
    sibling: Map<String, Value>,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_REF_DEPTH {
        return Err(format!("schema/$ref nesting exceeds {MAX_REF_DEPTH} levels"));
    }
    let base_closed = base.get("additionalProperties") == Some(&Value::Bool(false));
    let sib_closed = sibling.get("additionalProperties") == Some(&Value::Bool(false));
    for (k, val) in sibling {
        match k.as_str() {
            "title" | "description" | "default" => {
                base.insert(k, val);
            }
            "additionalProperties" => {
                let sv = val
                    .as_bool()
                    .ok_or("additionalProperties must be a boolean")?;
                let bv = base
                    .get("additionalProperties")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                base.insert(k, Value::Bool(bv && sv));
            }
            "type" => {
                if let Some(existing) = base.get("type") {
                    let merged = intersect_types(existing, &val)?;
                    base.insert(k, merged);
                } else {
                    base.insert(k, val);
                }
            }
            "enum" => {
                if let Some(existing) = base.get("enum").and_then(Value::as_array) {
                    let sib_arr = val.as_array().ok_or("enum must be an array")?;
                    let inter: Vec<Value> = existing
                        .iter()
                        .filter(|v| sib_arr.contains(v))
                        .cloned()
                        .collect();
                    if inter.is_empty() {
                        return Err(
                            "conflicting $ref and sibling `enum` constraints yield empty enum"
                                .into(),
                        );
                    }
                    base.insert(k, Value::Array(inter));
                } else {
                    base.insert(k, val);
                }
            }
            "required" => {
                let sib_arr = val.as_array().ok_or("required must be an array")?;
                let mut merged = base
                    .get("required")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for req in sib_arr {
                    if !merged.contains(req) {
                        merged.push(req.clone());
                    }
                }
                base.insert(k, Value::Array(merged));
            }
            "minimum" => {
                if let Some(existing) = base.get("minimum") {
                    if cmp_json_number(&val, existing) == Some(std::cmp::Ordering::Greater) {
                        base.insert(k, val);
                    }
                } else {
                    base.insert(k, val);
                }
            }
            "maximum" => {
                if let Some(existing) = base.get("maximum") {
                    if cmp_json_number(&val, existing) == Some(std::cmp::Ordering::Less) {
                        base.insert(k, val);
                    }
                } else {
                    base.insert(k, val);
                }
            }
            "minLength" | "minItems" => {
                let sv = val.as_u64().ok_or_else(|| format!("{k} must be u64"))?;
                let bv = base.get(&k).and_then(Value::as_u64).unwrap_or(0);
                base.insert(k, Value::from(bv.max(sv)));
            }
            "maxLength" | "maxItems" => {
                let sv = val.as_u64().ok_or_else(|| format!("{k} must be u64"))?;
                let merged = match base.get(&k).and_then(Value::as_u64) {
                    Some(bv) => bv.min(sv),
                    None => sv,
                };
                base.insert(k, Value::from(merged));
            }
            "properties" => {
                let sib_props = val
                    .as_object()
                    .ok_or("properties must be an object")?
                    .clone();
                if let Some(base_props) = base.get_mut("properties").and_then(Value::as_object_mut)
                {
                    if sib_closed {
                        for bk in base_props.keys() {
                            if !sib_props.contains_key(bk) {
                                return Err(format!(
                                    "conflicting $ref and sibling `additionalProperties: false` for property `{bk}`"
                                ));
                            }
                        }
                    }
                    for (pk, pv) in sib_props {
                        if let Some(existing_prop) =
                            base_props.get_mut(&pk).and_then(Value::as_object_mut)
                        {
                            let sib_obj = pv
                                .as_object()
                                .ok_or("property schema must be an object")?
                                .clone();
                            merge_schema_constraints(existing_prop, sib_obj, depth + 1)?;
                        } else if base_closed {
                            return Err(format!(
                                "sibling property `{pk}` conflicts with `$ref` `additionalProperties: false`"
                            ));
                        } else {
                            base_props.insert(pk, pv);
                        }
                    }
                } else if base_closed && !sib_props.is_empty() {
                    return Err(
                        "sibling `properties` conflicts with `$ref` `additionalProperties: false`"
                            .into(),
                    );
                } else {
                    base.insert(k, Value::Object(sib_props));
                }
            }
            "items" => {
                if let Some(existing_items) = base.get_mut("items").and_then(Value::as_object_mut) {
                    let sib_obj = val
                        .as_object()
                        .ok_or("items schema must be an object")?
                        .clone();
                    merge_schema_constraints(existing_items, sib_obj, depth + 1)?;
                } else {
                    base.insert(k, val);
                }
            }
            _ => {
                return Err(format!("unsupported sibling keyword `{k}` alongside `$ref`"));
            }
        }
    }
    if let (Some(a), Some(b)) = (base.get("minimum"), base.get("maximum")) {
        if cmp_json_number(a, b) == Some(std::cmp::Ordering::Greater) {
            return Err("conflicting $ref and sibling minimum/maximum bounds".into());
        }
    }
    for (lo, hi) in [("minLength", "maxLength"), ("minItems", "maxItems")] {
        if let (Some(a), Some(b)) = (
            base.get(lo).and_then(Value::as_u64),
            base.get(hi).and_then(Value::as_u64),
        ) {
            if a > b {
                return Err(format!("conflicting $ref and sibling {lo}/{hi} bounds"));
            }
        }
    }
    Ok(())
}

/// Inline local `#/$defs/<name>` references so downstream consumers (such as
/// inference backends) receive self-contained schemas.
pub fn inline_refs(s: &Value) -> Result<Value, String> {
    validate(s)?;
    let root_defs = s.get("$defs").and_then(|v| v.as_object());
    let mut nodes = 0usize;
    inline_refs_with_defs(s, root_defs, true, 0, &mut nodes)
}

fn inline_refs_with_defs(
    s: &Value,
    root_defs: Option<&Map<String, Value>>,
    is_root: bool,
    depth: usize,
    nodes: &mut usize,
) -> Result<Value, String> {
    if depth > MAX_REF_DEPTH {
        return Err(format!("$ref nesting exceeds {MAX_REF_DEPTH} levels"));
    }
    *nodes += 1;
    if *nodes > MAX_SCHEMA_NODES {
        return Err(format!(
            "schema expansion exceeds {MAX_SCHEMA_NODES} nodes"
        ));
    }
    let o = s.as_object().ok_or("schema must be an object")?;
    if let Some(r) = o.get("$ref").and_then(|v| v.as_str()) {
        let (_, target) = resolve_ref(r, root_defs)?;
        let mut resolved = inline_refs_with_defs(target, root_defs, false, depth + 1, nodes)?;
        let mut siblings = Map::new();
        for (k, v) in o {
            if k == "$ref" || (is_root && k == "$defs") {
                continue;
            }
            let val = match k.as_str() {
                "properties" => {
                    let mut out = Map::new();
                    for (pk, pv) in v.as_object().ok_or("properties must be an object")? {
                        out.insert(
                            pk.clone(),
                            inline_refs_with_defs(pv, root_defs, false, depth + 1, nodes)?,
                        );
                    }
                    Value::Object(out)
                }
                "items" => inline_refs_with_defs(v, root_defs, false, depth + 1, nodes)?,
                _ => v.clone(),
            };
            siblings.insert(k.clone(), val);
        }
        if !siblings.is_empty() {
            let resolved_obj = resolved
                .as_object_mut()
                .ok_or("resolved $ref target must be an object")?;
            merge_schema_constraints(resolved_obj, siblings, depth)?;
        }
        return Ok(resolved);
    }
    let mut out = Map::new();
    for (k, v) in o {
        if is_root && k == "$defs" {
            continue;
        }
        let val = match k.as_str() {
            "properties" => {
                let mut props = Map::new();
                for (pk, pv) in v.as_object().ok_or("properties must be an object")? {
                    props.insert(pk.clone(), inline_refs_with_defs(pv, root_defs, false, depth + 1, nodes)?);
                }
                Value::Object(props)
            }
            "items" => inline_refs_with_defs(v, root_defs, false, depth + 1, nodes)?,
            _ => v.clone(),
        };
        out.insert(k.clone(), val);
    }
    Ok(Value::Object(out))
}

pub fn check(s: &Value, v: &Value, path: &str) -> Result<(), String> {
    validate(s)?;
    let root_defs = s.get("$defs").and_then(|d| d.as_object());
    check_with_defs(s, root_defs, v, path, 0)
}

fn check_with_defs(
    s: &Value,
    root_defs: Option<&Map<String, Value>>,
    v: &Value,
    path: &str,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_REF_DEPTH {
        return Err(format!("$ref nesting exceeds {MAX_REF_DEPTH} levels"));
    }
    let at = if path.is_empty() {
        "output".to_owned()
    } else {
        path.to_owned()
    };
    if let Some(r) = s.get("$ref").and_then(|x| x.as_str()) {
        let (_, target) = resolve_ref(r, root_defs)?;
        check_with_defs(target, root_defs, v, path, depth + 1)?;
    }
    if let Some(type_val) = s.get("type") {
        let (t, is_nullable) = parse_type(type_val)?;
        let matches_base = match t {
            "object" => v.is_object(),
            "array" => v.is_array(),
            "string" => v.is_string(),
            "boolean" => v.is_boolean(),
            "integer" => v.is_i64() || v.is_u64(),
            "number" => v.is_number(),
            "null" => v.is_null(),
            _ => false,
        };
        if !(matches_base || (is_nullable && v.is_null())) {
            return Err(if is_nullable {
                format!("{at}: expected {t} or null")
            } else {
                format!("{at}: expected {t}")
            });
        }
    }
    if let Some(a) = s["enum"].as_array() {
        if !a.contains(v) {
            return Err(format!("{at}: value outside enum"));
        }
    }
    if let Some(o) = v.as_object() {
        if let Some(a) = s["required"].as_array() {
            for name in a {
                if !o.contains_key(name.as_str().unwrap()) {
                    return Err(format!("{at}: missing {name}"));
                }
            }
        }
        for (name, value) in o {
            if let Some(sub) = s["properties"].get(name) {
                check_with_defs(sub, root_defs, value, &format!("{at}.{name}"), depth + 1)?;
            } else if s["additionalProperties"] == false {
                return Err(format!("{at}: unexpected field {name}"));
            }
        }
    }
    if let Some(a) = v.as_array() {
        bounds_u64(s, a.len() as u64, "minItems", "maxItems", &at)?;
        if let Some(sub) = s.get("items") {
            for (i, value) in a.iter().enumerate() {
                check_with_defs(sub, root_defs, value, &format!("{at}[{i}]"), depth + 1)?;
            }
        }
    }
    if let Some(t) = v.as_str() {
        bounds_u64(s, t.chars().count() as u64, "minLength", "maxLength", &at)?;
    }
    if v.is_number() {
        bounds_number(s, v, "minimum", "maximum", &at)?;
    }
    Ok(())
}

fn bounds_u64(s: &Value, n: u64, lo: &str, hi: &str, at: &str) -> Result<(), String> {
    if s[lo].as_u64().is_some_and(|x| n < x) || s[hi].as_u64().is_some_and(|x| n > x) {
        Err(format!("{at}: outside {lo}/{hi} bounds"))
    } else {
        Ok(())
    }
}

fn bounds_number(s: &Value, n: &Value, lo: &str, hi: &str, at: &str) -> Result<(), String> {
    if s.get(lo)
        .filter(|v| v.is_number())
        .is_some_and(|x| cmp_json_number(n, x) == Some(std::cmp::Ordering::Less))
        || s.get(hi)
            .filter(|v| v.is_number())
            .is_some_and(|x| cmp_json_number(n, x) == Some(std::cmp::Ordering::Greater))
    {
        Err(format!("{at}: outside {lo}/{hi} bounds"))
    } else {
        Ok(())
    }
}

/// Explicit property order for a model step's output schema, keyed by JSON
/// Pointer to each object schema (`""` for the root schema, `"/properties/x"`
/// for a nested object property `x`, `"/properties/xs/items"` for an array's
/// item object, etc.).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaOrder {
    /// Author wrote `schema_order: true` / `inscribed_order: true`; replaced
    /// with `Map(...)` during parsing before normalization and hashing.
    Pending,
    /// Resolved property orders keyed by JSON Pointer to each object schema.
    Map(BTreeMap<String, Vec<String>>),
}

impl SchemaOrder {
    pub fn as_map(&self) -> Option<&BTreeMap<String, Vec<String>>> {
        match self {
            SchemaOrder::Map(m) => Some(m),
            SchemaOrder::Pending => None,
        }
    }
}

impl Serialize for SchemaOrder {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            SchemaOrder::Pending => s.serialize_bool(true),
            SchemaOrder::Map(m) => m.serialize(s),
        }
    }
}

/// Deserialize `Option<SchemaOrder>` from:
/// - `null` or `false` -> `None`
/// - `true` -> `Some(SchemaOrder::Pending)`
/// - map of pointer -> ordered property names -> `Some(SchemaOrder::Map(map))`
pub fn deserialize_opt_schema_order<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<SchemaOrder>, D::Error> {
    struct V;
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = Option<SchemaOrder>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a boolean or a map of JSON pointers to property name lists")
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E>(self, b: bool) -> Result<Self::Value, E> {
            if b {
                Ok(Some(SchemaOrder::Pending))
            } else {
                Ok(None)
            }
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            map: A,
        ) -> Result<Self::Value, A::Error> {
            let m = BTreeMap::<String, Vec<String>>::deserialize(
                serde::de::value::MapAccessDeserializer::new(map),
            )?;
            Ok(Some(SchemaOrder::Map(m)))
        }
    }
    d.deserialize_any(V)
}

/// RFC 6901 JSON Pointer segment escaping (`~` -> `~0`, `/` -> `~1`).
pub fn escape_pointer_segment(seg: &str) -> String {
    seg.replace('~', "~0").replace('/', "~1")
}

/// Validate that every entry in `order` refers to an object schema in `schema`
/// and lists exactly its `properties` keys without duplicates.
pub fn validate_order(schema: &Value, order: &SchemaOrder) -> Result<(), String> {
    let map = match order {
        SchemaOrder::Pending => {
            return Err(
                "schema_order: true requires a YAML or JSON text definition (key order is already lost in a pre-parsed JSON object)"
                    .into(),
            );
        }
        SchemaOrder::Map(m) => m,
    };
    for (ptr, keys) in map {
        let target = if ptr.is_empty() {
            Some(schema)
        } else {
            schema.pointer(ptr)
        };
        let Some(props) = target.and_then(|t| t.get("properties")).and_then(Value::as_object)
        else {
            return Err(format!(
                "schema_order path `{ptr}` does not point to an object schema with `properties`"
            ));
        };
        let mut seen = HashSet::new();
        for k in keys {
            if !seen.insert(k.as_str()) {
                return Err(format!("schema_order path `{ptr}` lists duplicate property `{k}`"));
            }
            if !props.contains_key(k) {
                return Err(format!(
                    "schema_order path `{ptr}` names unknown property `{k}`"
                ));
            }
        }
        if seen.len() != props.len() {
            let missing: Vec<&str> = props
                .keys()
                .filter(|k| !seen.contains(k.as_str()))
                .map(String::as_str)
                .collect();
            return Err(format!(
                "schema_order path `{ptr}` is missing properties: {}",
                missing.join(", ")
            ));
        }
    }
    Ok(())
}

/// Serialize a JSON Schema to compact JSON, emitting every object's `properties`
/// keys in the order specified by `order` (when present) and all other object
/// keys in deterministic alphabetical order.
pub fn serialize_with_order(schema: &Value, order: Option<&SchemaOrder>) -> String {
    let Some(map) = order.and_then(SchemaOrder::as_map) else {
        return schema.to_string();
    };
    if map.is_empty() {
        return schema.to_string();
    }
    let mut out = String::new();
    write_ordered_schema(&mut out, schema, "", map);
    out
}

/// Serialize a provider request body (`Value`) to compact JSON, serializing the
/// nested schema at `schema_path` (e.g. `&["format"]` or
/// `&["response_format", "json_schema", "schema"]`) using `order`.
pub fn serialize_body_with_ordered_schema(
    body: &Value,
    schema_path: &[&str],
    order: Option<&SchemaOrder>,
) -> String {
    let Some(map) = order.and_then(SchemaOrder::as_map) else {
        return body.to_string();
    };
    if map.is_empty() {
        return body.to_string();
    }
    let mut out = String::new();
    write_body_at_path(&mut out, body, schema_path, map);
    out
}

fn write_body_at_path(
    out: &mut String,
    value: &Value,
    schema_path: &[&str],
    order: &BTreeMap<String, Vec<String>>,
) {
    if schema_path.is_empty() {
        write_ordered_schema(out, value, "", order);
        return;
    }
    let Some(obj) = value.as_object() else {
        out.push_str(&value.to_string());
        return;
    };
    out.push('{');
    for (idx, (k, v)) in obj.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(k).expect("string key serializes"));
        out.push(':');
        if k == schema_path[0] {
            write_body_at_path(out, v, &schema_path[1..], order);
        } else {
            out.push_str(&v.to_string());
        }
    }
    out.push('}');
}

fn write_ordered_schema(
    out: &mut String,
    value: &Value,
    ptr: &str,
    order: &BTreeMap<String, Vec<String>>,
) {
    let Some(obj) = value.as_object() else {
        out.push_str(&value.to_string());
        return;
    };
    out.push('{');
    for (idx, (k, v)) in obj.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(k).expect("string key serializes"));
        out.push(':');
        match k.as_str() {
            "properties" => {
                if let Some(props) = v.as_object() {
                    write_ordered_properties(out, props, ptr, order);
                } else {
                    out.push_str(&v.to_string());
                }
            }
            "items" => {
                let child_ptr = format!("{ptr}/items");
                write_ordered_schema(out, v, &child_ptr, order);
            }
            _ => out.push_str(&v.to_string()),
        }
    }
    out.push('}');
}

fn write_ordered_properties(
    out: &mut String,
    props: &Map<String, Value>,
    parent_ptr: &str,
    order: &BTreeMap<String, Vec<String>>,
) {
    out.push('{');
    let mut emitted = 0usize;
    let mut seen = HashSet::new();
    if let Some(keys) = order.get(parent_ptr) {
        for k in keys {
            if let Some(v) = props.get(k) {
                if emitted > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).expect("string key serializes"));
                out.push(':');
                let child_ptr = format!("{parent_ptr}/properties/{}", escape_pointer_segment(k));
                write_ordered_schema(out, v, &child_ptr, order);
                seen.insert(k.as_str());
                emitted += 1;
            }
        }
    }
    for (k, v) in props {
        if seen.contains(k.as_str()) {
            continue;
        }
        if emitted > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(k).expect("string key serializes"));
        out.push(':');
        let child_ptr = format!("{parent_ptr}/properties/{}", escape_pointer_segment(k));
        write_ordered_schema(out, v, &child_ptr, order);
        emitted += 1;
    }
    out.push('}');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn unsupported_assertions_never_pass_silently() {
        for s in [
            json!({"oneOf":[]}),
            json!({"required":[3]}),
            json!({"enum":[]}),
            json!({"properties":{"nested":{"pattern":"x"}}}),
        ] {
            assert!(validate(&s).is_err(), "{s}");
        }
    }

    #[test]
    fn nullable_type_pairs_are_accepted_and_other_unions_refused() {
        for s in [
            json!({"type": ["null", "string"]}),
            json!({"type": ["string", "null"]}),
            json!({"type": ["boolean", "null"]}),
            json!({"type": ["integer", "null"]}),
            json!({"type": ["number", "null"]}),
            json!({"type": ["array", "null"], "items": {"type": "string"}}),
            json!({"type": ["object", "null"], "additionalProperties": false, "properties": {"a": {"type": "integer"}}}),
        ] {
            assert!(validate(&s).is_ok(), "{s}");
            assert!(check(&s, &json!(null), "").is_ok(), "null for {s}");
        }
        let s = json!({"type": ["string", "null"], "minLength": 1});
        assert!(check(&s, &json!("ok"), "").is_ok());
        assert!(check(&s, &json!(null), "").is_ok());
        assert!(check(&s, &json!(3), "").is_err());
        assert!(check(&s, &json!(""), "").is_err());

        for bad in [
            json!({"type": ["string", "integer"]}),
            json!({"type": ["string", "null", "integer"]}),
            json!({"type": ["null", "null"]}),
            json!({"type": ["strng", "null"]}),
            json!({"type": ["string"]}),
            json!({"type": []}),
            json!({"type": [1, "null"]}),
        ] {
            assert!(validate(&bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn checks_nested_closed_objects_and_bounds() {
        let s = json!({"type":"object","additionalProperties":false,"required":["n"],"properties":{"n":{"type":"integer","minimum":1,"maximum":3}}});
        assert!(check(&s, &json!({"n":2}), "").is_ok());
        for v in [
            json!({"n":0}),
            json!({"n":4}),
            json!({"n":2,"extra":true}),
            json!({}),
        ] {
            assert!(check(&s, &v, "").is_err());
        }
        assert!(check(&json!({"type":"string","maxLength":1}), &json!("é"), "").is_ok());
    }

    #[test]
    fn supports_local_defs_and_refs_and_rejects_cycles() {
        let s = json!({
            "$defs": {
                "verdict": {"type": "string", "enum": ["supported", "contradicted", "insufficient"]},
                "claim": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["verdict", "quote"],
                    "properties": {
                        "verdict": {"$ref": "#/$defs/verdict"},
                        "quote": {"type": "string"}
                    }
                }
            },
            "type": "object",
            "required": ["review"],
            "properties": {
                "review": {"$ref": "#/$defs/claim"}
            }
        });
        assert!(check(&s, &json!({"review":{"verdict":"supported","quote":"ok"}}), "").is_ok());
        assert!(check(&s, &json!({"review":{"verdict":"bogus","quote":"ok"}}), "").is_err());

        let inlined = inline_refs(&s).unwrap();
        assert!(inlined.get("$defs").is_none());
        assert_eq!(inlined["properties"]["review"]["properties"]["verdict"]["type"], "string");
        assert!(check(&inlined, &json!({"review":{"verdict":"supported","quote":"ok"}}), "").is_ok());

        let cyclic = json!({
            "$defs": {
                "a": {"$ref": "#/$defs/b"},
                "b": {"$ref": "#/$defs/a"}
            },
            "$ref": "#/$defs/a"
        });
        assert!(validate(&cyclic).is_err());
        let missing = json!({"$defs": {}, "$ref": "#/$defs/nope"});
        assert!(validate(&missing).is_err());
    }

    #[test]
    fn whet_kills_8_schema_recursion_and_validation_mutants() {
        // 1. NAMED foil-summonr-004c5564 (L380 check_with_defs depth + 1 -> depth + 0):
        //    at depth == MAX_REF_DEPTH, resolving one $ref must trip depth > MAX_REF_DEPTH.
        let mut defs = Map::new();
        defs.insert("leaf".into(), json!({"type": "string"}));
        let ref_schema = json!({"$ref": "#/$defs/leaf"});
        let err = check_with_defs(&ref_schema, Some(&defs), &json!("ok"), "", MAX_REF_DEPTH)
            .expect_err("depth + 1 at MAX_REF_DEPTH must reject");
        assert!(err.contains("$ref nesting exceeds"), "unexpected: {err}");

        // 2. foil-summonr-81102b34 (L314 inline_refs_with_defs $ref depth + 1 -> depth + 0)
        let mut nodes = 0;
        assert!(
            inline_refs_with_defs(&ref_schema, Some(&defs), false, MAX_REF_DEPTH, &mut nodes)
                .is_err()
        );

        // 3. foil-summonr-78cb2766 (L324 $ref + properties depth + 1 -> depth + 0)
        defs.insert("obj".into(), json!({"type": "object"}));
        let ref_with_props = json!({
            "$ref": "#/$defs/obj",
            "properties": {
                "outer": {
                    "type": "object",
                    "properties": {"inner": {"type": "string"}}
                }
            }
        });
        let mut nodes = 0;
        assert!(
            inline_refs_with_defs(&ref_with_props, Some(&defs), false, MAX_REF_DEPTH - 1, &mut nodes)
                .is_err()
        );

        // 4. foil-summonr-aea38fb7 (L328 $ref + items depth + 1 -> depth + 0)
        defs.insert("arr".into(), json!({"type": "array"}));
        let ref_with_items = json!({
            "$ref": "#/$defs/arr",
            "items": {"type": "array", "items": {"type": "string"}}
        });
        let mut nodes = 0;
        assert!(
            inline_refs_with_defs(&ref_with_items, Some(&defs), false, MAX_REF_DEPTH - 1, &mut nodes)
                .is_err()
        );

        // 5. foil-summonr-2b9d8c6a (L345 properties depth + 1 -> depth + 0)
        let plain_props = json!({"type": "object", "properties": {"a": {"type": "string"}}});
        let mut nodes = 0;
        assert!(
            inline_refs_with_defs(&plain_props, None, false, MAX_REF_DEPTH, &mut nodes).is_err()
        );

        // 6. foil-summonr-db76dcc1 (L349 items depth + 1 -> depth + 0)
        let plain_items = json!({"type": "array", "items": {"type": "string"}});
        let mut nodes = 0;
        assert!(
            inline_refs_with_defs(&plain_items, None, false, MAX_REF_DEPTH, &mut nodes).is_err()
        );

        // 7. foil-summonr-ae437f29 (L222 name.trim().is_empty() || name.contains('/') -> &&)
        let bad_def_name = json!({
            "type": "object",
            "$defs": {"bad/name": {"type": "string"}}
        });
        assert!(validate(&bad_def_name).is_err());

        // 8. foil-summonr-ea662374 (L389 "integer" => v.is_i64() || v.is_u64() -> &&)
        assert!(check(&json!({"type": "integer"}), &json!(-5), "").is_ok());
        assert!(check(&json!({"type": "integer"}), &json!(u64::MAX), "").is_ok());
    }

    #[test]
    fn whet_kills_17_remaining_schema_mutants() {
        let obj_map = |v: Value| v.as_object().unwrap().clone();

        // 1. L80 (unknown.is_empty() && missing.is_empty() -> ||) [foil-summonr-43069f99]
        let s_req = json!({
            "type": "object",
            "properties": {"alpha": {"type": "string"}},
            "required": ["alpha"]
        });
        assert!(check_argument_names("op", &s_req, &obj_map(json!({"alpha": "x"}))).is_ok());
        assert!(check_argument_names("op", &s_req, &obj_map(json!({}))).is_err());
        assert!(check_argument_names("op", &s_req, &obj_map(json!({"alpha": "x", "extra": 1}))).is_err());

        // 2. L88 (required.is_empty() && optional.is_empty() -> ||) [foil-summonr-7c1c8fc2]
        //    L93 (!optional.is_empty() -> && false) [foil-summonr-5cd4babb]
        //    L95 (required.is_empty() -> && false) [foil-summonr-119185a4]
        //    L97 (unknown.is_empty() -> && false) [foil-summonr-fe97ac7e]
        //    L101 (missing.len() == 1 -> !=) [foil-summonr-ea3fb588]
        let s_req_only = json!({
            "type": "object",
            "properties": {"a": {"type": "string"}, "b": {"type": "string"}},
            "required": ["a", "b"]
        });
        let e_miss1 = check_argument_names("op", &s_req_only, &obj_map(json!({"a": "1"}))).unwrap_err();
        assert!(e_miss1.starts_with("missing required argument \"b\"; op takes a, b"), "{e_miss1}");
        let e_miss2 = check_argument_names("op", &s_req_only, &obj_map(json!({}))).unwrap_err();
        assert!(e_miss2.starts_with("missing required arguments \"a\", \"b\"; op takes a, b"), "{e_miss2}");

        let s_opt_only = json!({
            "type": "object",
            "properties": {"opt": {"type": "string"}}
        });
        let e_opt_only = check_argument_names("op", &s_opt_only, &obj_map(json!({"bad": 1}))).unwrap_err();
        assert!(e_opt_only.contains("op takes opt (optional)"), "{e_opt_only}");

        let s_req_and_opt = json!({
            "type": "object",
            "properties": {"req": {"type": "string"}, "opt": {"type": "string"}},
            "required": ["req"]
        });
        let e_both = check_argument_names("op", &s_req_and_opt, &obj_map(json!({}))).unwrap_err();
        assert!(e_both.contains("op takes req; optional: opt"), "{e_both}");

        // 3. L115 (unknown.len() == 1 && missing.len() == 1 -> !=) [foil-summonr-99db875c]
        //    L121 (unknown.len() == 1 -> !=) [foil-summonr-6d1c374f]
        //    L128 (unknown.len() == 1 -> !=) [foil-summonr-5ff01476]
        //    L136 (!hints.is_empty() -> && false) [foil-summonr-3d6cbc48]
        //    L145 (!still_missing.is_empty() -> && false) [foil-summonr-6deb9a96]
        let e_single_unk = check_argument_names("op", &s_req, &obj_map(json!({"zzz": 1}))).unwrap_err();
        assert!(e_single_unk.starts_with("unknown argument \"zzz\";"), "{e_single_unk}");
        assert!(e_single_unk.contains("did you mean \"alpha\"?"), "{e_single_unk}");
        assert!(!e_single_unk.contains(" for \"zzz\""), "{e_single_unk}");

        let s_two_req = json!({
            "type": "object",
            "properties": {"alpha": {"type": "string"}, "bravo": {"type": "string"}},
            "required": ["alpha", "bravo"]
        });
        let e_two_unk = check_argument_names(
            "op",
            &s_two_req,
            &obj_map(json!({"alpa": 1, "brvo": 2})),
        )
        .unwrap_err();
        assert!(e_two_unk.starts_with("unknown arguments "), "{e_two_unk}");
        assert!(e_two_unk.contains("did you mean \"alpha\" for \"alpa\"?"), "{e_two_unk}");

        let e_still_miss = check_argument_names(
            "op",
            &s_two_req,
            &obj_map(json!({"zzz": 1})),
        )
        .unwrap_err();
        assert!(e_still_miss.contains("; missing required argument "), "{e_still_miss}");

        // 4. L161 (NON_NULL_TYPES.contains(t) || *t == "null" -> !=) [foil-summonr-4c334bf4]
        assert_eq!(parse_type(&json!("null")).unwrap(), ("null", false));
        assert!(parse_type(&json!("bogus")).is_err());

        // 5. L194 (!n.is_empty() && !n.contains('/') -> ||) [foil-summonr-c409c78f]
        let empty_ref = json!({"$ref": "#/$defs/", "$defs": {"a": {"type": "string"}}});
        assert!(validate(&empty_ref).unwrap_err().contains("unsupported $ref"));
        let slash_ref = json!({"$ref": "#/$defs/a/b", "$defs": {"a": {"type": "string"}}});
        assert!(validate(&slash_ref).unwrap_err().contains("unsupported $ref"));

        // 6. L373 (if path.is_empty() { "output" } else { path } -> && false) [foil-summonr-2837095f]
        let err_root = check(&json!({"type": "string"}), &json!(42), "").unwrap_err();
        assert!(err_root.starts_with("output: expected string"), "{err_root}");

        // 7. L558 (seen.len() != props.len() -> ==) [foil-summonr-7e80280d]
        let ord_schema = json!({
            "type": "object",
            "properties": {"z": {"type": "string"}, "a": {"type": "string"}}
        });
        let mut full_map = BTreeMap::new();
        full_map.insert(String::new(), vec!["z".into(), "a".into()]);
        assert!(validate_order(&ord_schema, &SchemaOrder::Map(full_map.clone())).is_ok());
        let mut partial_map = BTreeMap::new();
        partial_map.insert(String::new(), vec!["z".into()]);
        assert!(validate_order(&ord_schema, &SchemaOrder::Map(partial_map))
            .unwrap_err()
            .contains("missing properties"));

        // 8. L613 (schema_path.is_empty() -> && false) [foil-summonr-07921ef4]
        //    L628 (k == schema_path[0] -> !=) [foil-summonr-cf6da310]
        let body = json!({
            "model": "m",
            "format": ord_schema
        });
        let ordered = serialize_body_with_ordered_schema(
            &body,
            &["format"],
            Some(&SchemaOrder::Map(full_map)),
        );
        let z_pos = ordered.find("\"z\"").expect("z key present");
        let a_pos = ordered.find("\"a\"").expect("a key present");
        assert!(z_pos < a_pos, "expected z before a in ordered body: {ordered}");
    }

    #[test]
    fn inline_refs_preserves_ref_constraints_with_siblings() {
        let s = json!({
            "$defs": {
                "strict": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "minLength": 2, "maxLength": 10},
                        "role": {"type": "string", "enum": ["admin", "user"]}
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }
            },
            "$ref": "#/$defs/strict",
            "additionalProperties": true,
            "required": ["role"],
            "properties": {
                "name": {"type": "string", "maxLength": 20, "minLength": 4},
                "role": {"type": "string", "enum": ["user", "guest"]}
            }
        });
        let inlined = inline_refs(&s).unwrap();
        // additionalProperties must stay false (never weakened to true).
        assert_eq!(inlined["additionalProperties"], json!(false));
        // required must union both sides.
        let req = inlined["required"].as_array().unwrap();
        assert!(req.contains(&json!("name")));
        assert!(req.contains(&json!("role")));
        // name bounds must tighten: minLength = max(2, 4) = 4, maxLength = min(10, 20) = 10.
        assert_eq!(inlined["properties"]["name"]["minLength"], json!(4));
        assert_eq!(inlined["properties"]["name"]["maxLength"], json!(10));
        // role enum must intersect to ["user"].
        assert_eq!(inlined["properties"]["role"]["enum"], json!(["user"]));
        // Check agrees with inlined schema.
        assert!(check(&inlined, &json!({"name": "alice", "role": "user"}), "").is_ok());
        assert!(check(&inlined, &json!({"name": "alice", "role": "admin"}), "").is_err());
        assert!(check(&inlined, &json!({"name": "alice", "role": "user", "extra": 1}), "").is_err());

        // Disjoint sibling enum must fail closed.
        let conflict = json!({
            "$defs": { "a": {"type": "string", "enum": ["x"]} },
            "$ref": "#/$defs/a",
            "enum": ["y"]
        });
        assert!(inline_refs(&conflict).is_err());

        // Sibling adding a new property to a closed $ref target must fail closed.
        let closed_conflict = json!({
            "$defs": {
                "closed": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}},
                    "additionalProperties": false
                }
            },
            "$ref": "#/$defs/closed",
            "properties": {"b": {"type": "string"}}
        });
        assert!(inline_refs(&closed_conflict).is_err());
    }

    #[test]
    fn validate_and_check_enforce_uniform_nesting_depth_and_exact_int_bounds() {
        // Build a deeply nested properties schema (> MAX_REF_DEPTH).
        let mut deep_props = json!({"type": "string"});
        let mut deep_val = json!("leaf");
        for _ in 0..=MAX_REF_DEPTH {
            deep_props = json!({"type": "object", "properties": {"n": deep_props}});
            deep_val = json!({"n": deep_val});
        }
        assert!(validate(&deep_props).is_err());
        assert!(inline_refs(&deep_props).is_err());
        assert!(check_with_defs(&deep_props, None, &deep_val, "", 0).is_err());

        // Build a deeply nested items schema (> MAX_REF_DEPTH).
        let mut deep_items = json!({"type": "integer"});
        let mut deep_arr = json!(1);
        for _ in 0..=MAX_REF_DEPTH {
            deep_items = json!({"type": "array", "items": deep_items});
            deep_arr = json!([deep_arr]);
        }
        assert!(validate(&deep_items).is_err());
        assert!(check_with_defs(&deep_items, None, &deep_arr, "", 0).is_err());

        // Exact 64-bit integer bounds beyond f64's 53-bit mantissa precision.
        let exact = json!({
            "type": "integer",
            "minimum": 9007199254740993_i64,
            "maximum": 9007199254740993_i64
        });
        assert!(check(&exact, &json!(9007199254740993_i64), "").is_ok());
        assert!(check(&exact, &json!(9007199254740992_i64), "").is_err());
        assert!(check(&exact, &json!(9007199254740994_i64), "").is_err());
    }

    #[test]
    fn whet_r33_validate_exact_depth_nodes_and_ref_depth_increment() {
        // Kills foil-summonr-b7c8f976 (L222: depth > MAX_REF_DEPTH -> >=)
        let mut exact_depth = json!({"type": "integer"});
        for _ in 0..MAX_REF_DEPTH {
            exact_depth = json!({"type": "array", "items": exact_depth});
        }
        assert!(
            validate(&exact_depth).is_ok(),
            "nesting at exact MAX_REF_DEPTH must succeed"
        );

        // Kills foil-summonr-1d3ecede (L226: *nodes > MAX_SCHEMA_NODES -> >=)
        let mut props = Map::new();
        for i in 0..(MAX_SCHEMA_NODES - 1) {
            props.insert(format!("p{i}"), json!({"type": "string"}));
        }
        let exact_nodes = json!({"type": "object", "properties": Value::Object(props)});
        assert!(
            validate(&exact_nodes).is_ok(),
            "schema with exact MAX_SCHEMA_NODES nodes must succeed"
        );

        // Kills foil-summonr-4c67d839 (L253: depth + 1 -> depth + 0 on $ref)
        let mut defs = Map::new();
        for i in 0..MAX_REF_DEPTH {
            defs.insert(
                format!("d{i}"),
                json!({"$ref": format!("#/$defs/d{}", i + 1)}),
            );
        }
        defs.insert(format!("d{MAX_REF_DEPTH}"), json!({"type": "string"}));
        let deep_ref = json!({
            "$defs": Value::Object(defs),
            "$ref": "#/$defs/d0"
        });
        assert!(
            validate(&deep_ref).is_err(),
            "$ref chain exceeding MAX_REF_DEPTH must fail"
        );
    }

    #[test]
    fn whet_r36_schema_merge_and_inline_boundaries() {
        // 1. foil-summonr-ee6fb439 (L295: validate_with_defs a > b -> a >= b for minLength/maxLength & minItems/maxItems)
        assert!(validate(&json!({"type": "string", "minLength": 3, "maxLength": 3})).is_ok());
        assert!(validate(&json!({"type": "array", "items": {"type": "string"}, "minItems": 2, "maxItems": 2})).is_ok());

        // 2. foil-summonr-ef710fc3 (L306: intersect_types allow_null = na && nb -> na || nb)
        assert_eq!(
            intersect_types(&json!(["string", "null"]), &json!("string")).unwrap(),
            json!("string")
        );
        assert_eq!(
            intersect_types(&json!(["string", "null"]), &json!(["string", "null"])).unwrap(),
            json!(["string", "null"])
        );

        // 3. foil-summonr-94d41d5f (L329: merge_schema_constraints depth > MAX_REF_DEPTH -> >=)
        let mut base = json!({"type": "string"}).as_object().unwrap().clone();
        let sib = json!({"minLength": 1}).as_object().unwrap().clone();
        assert!(merge_schema_constraints(&mut base, sib, MAX_REF_DEPTH).is_ok());

        // 4. foil-summonr-3e0fff7b (L333: sib_closed == Some(&Value::Bool(false)) -> !=)
        let mut base_open = json!({
            "type": "object",
            "properties": {"a": {"type": "string"}}
        })
        .as_object()
        .unwrap()
        .clone();
        let sib_open = json!({
            "properties": {"b": {"type": "integer"}}
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(merge_schema_constraints(&mut base_open, sib_open, 0).is_ok());
        let mut base_for_closed_sib = json!({
            "type": "object",
            "properties": {"a": {"type": "string"}}
        })
        .as_object()
        .unwrap()
        .clone();
        let sib_closed = json!({
            "additionalProperties": false,
            "properties": {"b": {"type": "integer"}}
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(merge_schema_constraints(&mut base_for_closed_sib, sib_closed, 0).is_err());

        // 5. foil-summonr-bd35a240 (L392: merge minimum == Greater -> != Greater)
        // 6. foil-summonr-c5cf5a33 (L401: merge maximum == Less -> != Less)
        // 10. foil-summonr-7267d30e (L480: merge minimum > maximum == Greater -> != Greater)
        let mut base_num = json!({"type": "integer", "minimum": 10, "maximum": 20})
            .as_object()
            .unwrap()
            .clone();
        let sib_num = json!({"minimum": 5, "maximum": 30})
            .as_object()
            .unwrap()
            .clone();
        merge_schema_constraints(&mut base_num, sib_num, 0).unwrap();
        assert_eq!(base_num["minimum"], json!(10));
        assert_eq!(base_num["maximum"], json!(20));

        // 7. foil-summonr-d4cab0c3 (L445: properties merge depth + 1 -> depth + 0)
        let mut base_prop_depth = json!({
            "type": "object",
            "properties": {"a": {"type": "string"}}
        })
        .as_object()
        .unwrap()
        .clone();
        let sib_prop_depth = json!({
            "properties": {"a": {"minLength": 1}}
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(merge_schema_constraints(&mut base_prop_depth, sib_prop_depth, MAX_REF_DEPTH).is_err());

        // 8. foil-summonr-50096e82 (L454: base_closed && !sib_props.is_empty() -> ||)
        let mut base_no_props = json!({"type": "object"}).as_object().unwrap().clone();
        let sib_with_props = json!({"properties": {"x": {"type": "string"}}})
            .as_object()
            .unwrap()
            .clone();
        assert!(merge_schema_constraints(&mut base_no_props, sib_with_props, 0).is_ok());
        assert!(base_no_props.contains_key("properties"));

        // 9. foil-summonr-78e27d69 (L469: items merge depth + 1 -> depth + 0)
        let mut base_items_depth = json!({
            "type": "array",
            "items": {"type": "string"}
        })
        .as_object()
        .unwrap()
        .clone();
        let sib_items_depth = json!({
            "items": {"minLength": 1}
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(merge_schema_constraints(&mut base_items_depth, sib_items_depth, MAX_REF_DEPTH).is_err());

        // 11. foil-summonr-a07c7444 (L489: merge minLength/maxLength a > b -> a >= b)
        let mut base_len = json!({"type": "string", "minLength": 4})
            .as_object()
            .unwrap()
            .clone();
        let sib_len = json!({"maxLength": 4}).as_object().unwrap().clone();
        assert!(merge_schema_constraints(&mut base_len, sib_len, 0).is_ok());

        // 12. foil-summonr-24136e77 (L513: inline_refs_with_defs depth > MAX_REF_DEPTH -> >=)
        let mut nodes = 0;
        assert!(
            inline_refs_with_defs(&json!({"type": "string"}), None, false, MAX_REF_DEPTH, &mut nodes)
                .is_ok()
        );

        // 13. foil-summonr-e62c51d4 (L517: inline_refs_with_defs *nodes > MAX_SCHEMA_NODES -> >=)
        let mut nodes_exact = MAX_SCHEMA_NODES - 1;
        assert!(
            inline_refs_with_defs(&json!({"type": "string"}), None, false, 0, &mut nodes_exact)
                .is_ok()
        );
    }
}
