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
    validate_with_defs(s, root_defs, true, &mut visiting, &mut nodes)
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
    visiting: &mut Vec<String>,
    nodes: &mut usize,
) -> Result<(), String> {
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
                    validate_with_defs(def, root_defs, false, visiting, nodes)?;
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
                validate_with_defs(target, root_defs, false, visiting, nodes)?;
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
                    validate_with_defs(child, root_defs, false, visiting, nodes)?;
                }
            }
            "items" => validate_with_defs(v, root_defs, false, visiting, nodes)?,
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
    for (lo, hi) in [
        ("minimum", "maximum"),
        ("minLength", "maxLength"),
        ("minItems", "maxItems"),
    ] {
        if let (Some(a), Some(b)) = (s[lo].as_f64(), s[hi].as_f64()) {
            if a > b {
                return Err(format!("{lo} exceeds {hi}"));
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
        if let Some(resolved_obj) = resolved.as_object_mut() {
            for (k, v) in o {
                if k == "$ref" || (is_root && k == "$defs") {
                    continue;
                }
                let val = match k.as_str() {
                    "properties" => {
                        let mut out = Map::new();
                        for (pk, pv) in v.as_object().ok_or("properties must be an object")? {
                            out.insert(pk.clone(), inline_refs_with_defs(pv, root_defs, false, depth + 1, nodes)?);
                        }
                        Value::Object(out)
                    }
                    "items" => inline_refs_with_defs(v, root_defs, false, depth + 1, nodes)?,
                    _ => v.clone(),
                };
                resolved_obj.insert(k.clone(), val);
            }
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
                check_with_defs(sub, root_defs, value, &format!("{at}.{name}"), depth)?;
            } else if s["additionalProperties"] == false {
                return Err(format!("{at}: unexpected field {name}"));
            }
        }
    }
    if let Some(a) = v.as_array() {
        bounds(s, a.len() as f64, "minItems", "maxItems", &at)?;
        if let Some(sub) = s.get("items") {
            for (i, value) in a.iter().enumerate() {
                check_with_defs(sub, root_defs, value, &format!("{at}[{i}]"), depth)?;
            }
        }
    }
    if let Some(t) = v.as_str() {
        bounds(s, t.chars().count() as f64, "minLength", "maxLength", &at)?;
    }
    if let Some(n) = v.as_f64() {
        bounds(s, n, "minimum", "maximum", &at)?;
    }
    Ok(())
}

fn bounds(s: &Value, n: f64, lo: &str, hi: &str, at: &str) -> Result<(), String> {
    if s[lo].as_f64().is_some_and(|x| n < x) || s[hi].as_f64().is_some_and(|x| n > x) {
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
}
