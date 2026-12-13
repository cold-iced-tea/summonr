use super::*;

// --------------------------------------------------------------------- schema

/// The subset of JSON Schema that output contracts use: type, enum, required,
/// properties, items.
pub fn check_schema(schema: &Value, v: &Value, path: &str) -> Result<(), String> {
    summonr_proto::schema::check(schema, v, path)
}

// --------------------------------------------------------------------- inputs

pub fn coerce(name: &str, decl: &InputDecl, raw: &Value) -> Result<Value, String> {
    let bad = |want: &str| format!("input `{name}` must be {want}, found {raw}");
    let v = match (decl.ty.as_str(), raw) {
        ("integer", Value::Number(n)) if n.is_i64() || n.is_u64() => raw.clone(),
        ("integer", Value::String(s)) => json!(s.parse::<i64>().map_err(|_| bad("an integer"))?),
        ("integer", _) => return Err(bad("an integer")),
        ("decimal", Value::Number(n)) => {
            let f = n.as_f64().ok_or_else(|| bad("a finite decimal"))?;
            if !f.is_finite() {
                return Err(bad("a finite decimal"));
            }
            json!(f)
        }
        ("decimal", Value::String(s)) => {
            let n = s.parse::<f64>().map_err(|_| bad("a finite decimal"))?;
            if !n.is_finite() {
                return Err(bad("a finite decimal"));
            }
            json!(n)
        }
        ("decimal", _) => return Err(bad("a decimal")),
        ("boolean", Value::Bool(_))
        | ("string", Value::String(_))
        | ("list" | "array", Value::Array(_))
        | ("object", Value::Object(_)) => raw.clone(),
        ("boolean", Value::String(s)) => match s.as_str() {
            "true" => json!(true),
            "false" => json!(false),
            _ => return Err(bad("true or false")),
        },
        ("boolean", _) => return Err(bad("true or false")),
        ("string", _) => return Err(bad("a string")),
        ("list" | "array", Value::String(s)) => {
            let v: Value =
                serde_json::from_str(s).map_err(|_| bad("a JSON list such as '[\"a\",\"b\"]'"))?;
            if !v.is_array() {
                return Err(bad("a JSON list"));
            }
            v
        }
        ("list" | "array", _) => return Err(bad("a list")),
        ("object", Value::String(s)) => {
            let v: Value = serde_json::from_str(s).map_err(|_| bad("a JSON object such as '{\"a\":1}'"))?;
            if !v.is_object() {
                return Err(bad("a JSON object"));
            }
            v
        }
        ("object", _) => return Err(bad("an object")),
        (other, _) => return Err(format!("input `{name}` has unsupported type `{other}`")),
    };
    let out_of_range = if let Some(i) = v.as_i64() {
        let n = i as i128;
        decl.min.is_some_and(|m| cmp_i128_f64(n, m) == std::cmp::Ordering::Less)
            || decl.max.is_some_and(|m| cmp_i128_f64(n, m) == std::cmp::Ordering::Greater)
    } else if let Some(u) = v.as_u64() {
        let n = u as i128;
        decl.min.is_some_and(|m| cmp_i128_f64(n, m) == std::cmp::Ordering::Less)
            || decl.max.is_some_and(|m| cmp_i128_f64(n, m) == std::cmp::Ordering::Greater)
    } else if let Some(n) = v.as_f64() {
        decl.min.is_some_and(|m| n < m) || decl.max.is_some_and(|m| n > m)
    } else {
        false
    };
    if out_of_range {
        return Err(format!(
            "input `{name}` = {v} is outside its declared range{}{}",
            decl.min.map(|m| format!(", min {m}")).unwrap_or_default(),
            decl.max.map(|m| format!(", max {m}")).unwrap_or_default()
        ));
    }
    if let Some(schema) = &decl.schema {
        check_schema(schema, &v, &format!("input `{name}`"))?;
    }
    if let Some(options) = &decl.options {
        if !options.iter().any(|o| values_equal(o, &v)) {
            return Err(format!(
                "input `{name}` must be one of {}",
                Value::Array(options.clone())
            ));
        }
    }
    Ok(v)
}

/// Inputs marked `user_only` that a caller tried to move off their default.
pub fn user_only_changes(def: &Ritual, supplied: &Map<String, Value>) -> Vec<String> {
    def.inputs
        .iter()
        .filter(|(name, decl)| {
            decl.user_only
                && supplied.get(*name).is_some_and(|raw| {
                    let given = coerce(name, decl, raw).ok();
                    let default = decl
                        .default
                        .as_ref()
                        .and_then(|d| coerce(name, decl, d).ok());
                    given != default
                })
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Exact comparison between an `i128` integer value and an `f64` bound without
/// rounding `i64`/`u64` integers above `2^53` via `as f64`.
fn cmp_i128_f64(n: i128, bound: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if bound.is_nan() {
        return Ordering::Equal;
    }
    if bound.is_infinite() {
        return if bound.is_sign_positive() {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    // 2^127 as f64 is exact; every i128 is strictly less than 2^127.
    const TWO_POW_127: f64 = 170141183460469231731687303715884105728.0;
    if bound >= TWO_POW_127 {
        return Ordering::Less;
    }
    if bound < -TWO_POW_127 {
        return Ordering::Greater;
    }
    let floor = bound.floor();
    let floor_i = floor as i128;
    match n.cmp(&floor_i) {
        Ordering::Less => Ordering::Less,
        Ordering::Greater => Ordering::Greater,
        Ordering::Equal => {
            if bound > floor {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        }
    }
}

/// Apply declared types, defaults and constraints. Unknown inputs and missing
/// required inputs are errors; nothing is guessed.
pub fn resolve_inputs(def: &Ritual, supplied: &Map<String, Value>) -> Result<Value, String> {
    resolve_inputs_filtered(def, supplied, None)
}

/// Like `resolve_inputs`, but only requires inputs whose names appear in
/// `requires` (`${inputs.<name>...}`) — used by `petition request` so callers
/// do not have to supply unrelated runtime inputs just to grant authority.
pub fn resolve_authority_inputs(def: &Ritual, supplied: &Map<String, Value>) -> Result<Value, String> {
    fn collect_str(s: &str, out: &mut BTreeSet<String>) {
        if let Ok(refs) = template_refs(s) {
            for path in refs {
                if path.first().map(String::as_str) == Some("inputs") {
                    if let Some(name) = path.get(1) {
                        if !name.is_empty() {
                            out.insert(name.clone());
                        }
                    }
                }
            }
        }
    }
    fn collect_value(v: &Value, out: &mut BTreeSet<String>) {
        match v {
            Value::String(s) => collect_str(s, out),
            Value::Array(items) => {
                for item in items {
                    collect_value(item, out);
                }
            }
            Value::Object(map) => {
                for val in map.values() {
                    collect_value(val, out);
                }
            }
            _ => {}
        }
    }
    let mut needed = BTreeSet::new();
    for req in &def.requires {
        for v in req.on.values() {
            collect_str(v, &mut needed);
        }
        for v in req.into.values() {
            collect_value(v, &mut needed);
        }
    }
    resolve_inputs_filtered(def, supplied, Some(&needed))
}

fn resolve_inputs_filtered(
    def: &Ritual,
    supplied: &Map<String, Value>,
    only_require: Option<&BTreeSet<String>>,
) -> Result<Value, String> {
    for k in supplied.keys() {
        if !def.inputs.contains_key(k) {
            let known: Vec<&str> = def.inputs.keys().map(String::as_str).collect();
            return Err(format!(
                "ritual `{}` has no input `{k}`; declared inputs: {}",
                def.ritual,
                if known.is_empty() {
                    "none".into()
                } else {
                    known.join(", ")
                }
            ));
        }
    }
    let mut out = Map::new();
    for (name, decl) in &def.inputs {
        if only_require.is_some_and(|req| !req.contains(name) && !supplied.contains_key(name)) {
            continue;
        }
        let v = match (supplied.get(name), &decl.default) {
            (Some(raw), _) => coerce(name, decl, raw)?,
            (None, Some(d)) => coerce(name, decl, d)?,
            (None, None) => {
                return Err(format!(
                    "ritual `{}` requires input `{name}` ({}) and declares no default",
                    def.ritual, decl.ty
                ))
            }
        };
        out.insert(name.clone(), v);
    }
    Ok(Value::Object(out))
}

// ------------------------------------------------------------ load and prepare

const MAX_SCHEMA_DEPTH: usize = 32;

/// Expand compact schema shorthands into standard JSON Schema objects.
pub fn expand_schema(v: Value) -> Result<Value, String> {
    expand_schema_depth(v, 0)
}

pub(super) fn is_compact_type_token(t: &str) -> bool {
    matches!(
        t,
        "string" | "integer" | "number" | "decimal" | "boolean" | "null" | "object" | "array" | "list"
    ) || ((t.starts_with("list<") || t.starts_with("array<")) && t.ends_with('>'))
}

pub(super) fn is_json_schema_keys(keys: &[&str]) -> bool {
    const SCHEMA_KEYWORDS: &[&str] = &[
        "type",
        "properties",
        "enum",
        "items",
        "additionalProperties",
        "required",
        "$schema",
        "anyOf",
        "oneOf",
        "allOf",
        "minimum",
        "maximum",
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
        "title",
        "description",
        "default",
        "pattern",
        "format",
        "$defs",
        "$ref",
    ];
    const STRUCTURAL_KEYS: &[&str] = &[
        "properties",
        "enum",
        "items",
        "additionalProperties",
        "required",
        "$schema",
        "anyOf",
        "oneOf",
        "allOf",
        "$defs",
        "$ref",
    ];
    let has_structural = keys.iter().any(|k| STRUCTURAL_KEYS.contains(k));
    has_structural
        || (keys.contains(&"type") && keys.iter().all(|k| SCHEMA_KEYWORDS.contains(k)))
}

fn expand_schema_depth(v: Value, depth: usize) -> Result<Value, String> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(format!("schema nesting exceeds {MAX_SCHEMA_DEPTH} levels"));
    }
    match v {
        Value::String(s) => {
            let t = s.trim();
            match t {
                "string" | "integer" | "number" | "boolean" | "null" | "object" | "array" => {
                    Ok(json!({"type": t}))
                }
                "decimal" => Ok(json!({"type": "number"})),
                "list" => Ok(json!({"type": "array"})),
                _ => {
                    let inner = t
                        .strip_prefix("list<")
                        .or_else(|| t.strip_prefix("array<"))
                        .and_then(|rest| rest.strip_suffix('>'));
                    if let Some(item) = inner {
                        Ok(json!({
                            "type": "array",
                            "items": expand_schema_depth(Value::String(item.trim().to_string()), depth + 1)?
                        }))
                    } else {
                        Err(format!("unknown compact schema type `{s}`"))
                    }
                }
            }
        }
        Value::Array(arr) if !arr.is_empty() => {
            let is_typed_list = arr.len() == 1
                && (arr[0].is_object()
                    || arr[0].is_array()
                    || arr[0]
                        .as_str()
                        .is_some_and(|s| is_compact_type_token(s.trim())));
            if is_typed_list {
                let item = arr.into_iter().next().unwrap();
                Ok(json!({
                    "type": "array",
                    "items": expand_schema_depth(item, depth + 1)?
                }))
            } else if summonr_proto::schema::nullable_type_pair(&arr).is_some() {
                Ok(json!({"type": arr}))
            } else if arr.iter().all(serde_json::Value::is_string) {
                Ok(json!({"type": "string", "enum": arr}))
            } else {
                Ok(json!({"enum": arr}))
            }
        }
        Value::Object(mut m) => {
            let key_list: Vec<&str> = m.keys().map(String::as_str).collect();
            let is_json_schema = is_json_schema_keys(&key_list);
            if is_json_schema {
                if let Some(Value::Object(defs)) = m.remove("$defs") {
                    let mut out = Map::new();
                    for (k, val) in defs {
                        out.insert(k, expand_schema_depth(val, depth + 1)?);
                    }
                    m.insert("$defs".into(), Value::Object(out));
                }
                if let Some(items) = m.remove("items") {
                    m.insert("items".into(), expand_schema_depth(items, depth + 1)?);
                }
                if let Some(Value::Object(props)) = m.remove("properties") {
                    let mut out = Map::new();
                    for (k, val) in props {
                        out.insert(k, expand_schema_depth(val, depth + 1)?);
                    }
                    m.insert("properties".into(), Value::Object(out));
                }
                for key in ["anyOf", "oneOf", "allOf"] {
                    if let Some(Value::Array(variants)) = m.remove(key) {
                        let mut out = Vec::with_capacity(variants.len());
                        for var in variants {
                            out.push(expand_schema_depth(var, depth + 1)?);
                        }
                        m.insert(key.into(), Value::Array(out));
                    }
                }
                return Ok(Value::Object(m));
            }
            let mut props = Map::new();
            let mut required = Vec::new();
            for (k, val) in m {
                let (name, opt) = match k.strip_suffix('?') {
                    Some(n) => (n.to_string(), true),
                    None => (k, false),
                };
                if !opt {
                    required.push(Value::String(name.clone()));
                }
                props.insert(name, expand_schema_depth(val, depth + 1)?);
            }
            Ok(json!({
                "type": "object",
                "additionalProperties": false,
                "required": required,
                "properties": props,
            }))
        }
        other => Err(format!("invalid schema `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_authority_inputs_respects_escapes_and_array_into_values() {
        let def = parse_file(
            r#"
ritual: auth-inputs-test
inputs:
  root: string
  dest_a: string
  dest_b: string
  escaped_only: string
  runtime_only: string
requires:
  - reagent: mail
    action: move
    on:
      folder: "$${inputs.escaped_only}/${inputs.root}"
    into:
      folder:
        - "${inputs.dest_a}"
        - "archive/${inputs.dest_b}"
        - "$${inputs.escaped_only}"
steps:
  - id: s
    operation: mail.move
    arguments:
      message: "m1"
      folder: "${inputs.dest_a}"
return:
  ok: true
"#,
        )
        .unwrap();

        // Missing `dest_b` inside the `into.folder` array must fail.
        let partial = Map::from_iter([
            ("root".into(), json!("inbox")),
            ("dest_a".into(), json!("processed")),
        ]);
        let err = resolve_authority_inputs(&def, &partial).unwrap_err();
        assert!(err.contains("dest_b"), "expected missing dest_b error, got: {err}");

        // Supplying only the real authority inputs succeeds without requiring
        // `escaped_only` (written as `$${inputs.escaped_only}`) or `runtime_only`.
        let mut full = partial;
        full.insert("dest_b".into(), json!("done"));
        let resolved = resolve_authority_inputs(&def, &full).unwrap();
        assert_eq!(resolved["root"], json!("inbox"));
        assert_eq!(resolved["dest_a"], json!("processed"));
        assert_eq!(resolved["dest_b"], json!("done"));
        assert!(resolved.get("escaped_only").is_none());
        assert!(resolved.get("runtime_only").is_none());
    }

    #[test]
    fn integer_min_max_exact_above_2_pow_53() {
        let def = parse_file(
            r#"
ritual: exact-int-bounds
inputs:
  n: {type: integer, min: 0, max: 9007199254740992}
steps: []
return:
  n: ${inputs.n}
"#,
        )
        .unwrap();
        let decl = &def.inputs["n"];
        // Exact max (2^53) succeeds.
        assert_eq!(coerce("n", decl, &json!(9007199254740992_i64)).unwrap(), json!(9007199254740992_i64));
        // 2^53 + 1 must fail closed instead of rounding down to 2^53 in f64.
        let err = coerce("n", decl, &json!(9007199254740993_i64)).unwrap_err();
        assert!(err.contains("outside its declared range"), "unexpected error: {err}");
        // Negative boundary -2^53 - 1 against min -2^53 must also fail closed.
        let def_neg = parse_file(
            r#"
ritual: exact-neg-bounds
inputs:
  n: {type: integer, min: -9007199254740992, max: 0}
steps: []
return:
  n: ${inputs.n}
"#,
        )
        .unwrap();
        let err_neg = coerce("n", &def_neg.inputs["n"], &json!(-9007199254740993_i64)).unwrap_err();
        assert!(err_neg.contains("outside its declared range"), "unexpected error: {err_neg}");
    }

    #[test]
    fn parse_file_rejects_oversized_ritual_source() {
        let huge = format!(
            "ritual: huge\ndescription: \"{}\"\nsteps: []\nreturn: {{ok: true}}\n",
            "a".repeat(super::super::parse::MAX_RITUAL_SOURCE_BYTES + 1024)
        );
        let err = parse_file(&huge).unwrap_err();
        assert!(err.contains("exceeds maximum size"), "expected size cap error, got: {err}");
    }

    #[test]
    fn whet_r11_kills_u64_above_i64_max_min_max_range_mutants() {
        // Kills foil-summonr-f6cdc071 (L70) and foil-summonr-4cfe09f8 (L71):
        // u64 value > i64::MAX exercises the `else if let Some(u) = v.as_u64()` branch.
        let big_u64: u64 = (i64::MAX as u64) + 100;
        let big_val = json!(big_u64);

        let mk = |min: Option<f64>, max: Option<f64>| InputDecl {
            ty: "integer".into(),
            default: None,
            min,
            max,
            options: None,
            user_only: false,
            schema: None,
        };
        assert!(coerce("n", &mk(Some(0.0), None), &big_val).is_ok());
        assert!(coerce("n", &mk(Some(1e20), None), &big_val).is_err());
        assert!(coerce("n", &mk(None, Some(1e20)), &big_val).is_ok());
        assert!(coerce("n", &mk(None, Some(100.0)), &big_val).is_err());
    }

    #[test]
    fn whet_r29_decimal_max_user_only_and_two_pow_127_boundaries() {
        // Kills foil-summonr-6a251aec (L73: `decl.max.is_some_and(|m| n > m)` -> `>=`):
        // Decimal value equal to exact max must be accepted; above max must be rejected.
        let dec_decl = InputDecl {
            ty: "decimal".into(),
            default: None,
            min: Some(0.5),
            max: Some(1.5),
            options: None,
            user_only: false,
            schema: None,
        };
        assert_eq!(coerce("rate", &dec_decl, &json!(1.5)).unwrap(), json!(1.5));
        assert!(coerce("rate", &dec_decl, &json!(1.51)).is_err());

        // Kills foil-summonr-02850bb5 (L110: `given != default` -> `==`):
        // Supplying the default for a user_only input is not a change; supplying a different
        // value must be flagged.
        let def = parse_file(
            r#"
ritual: user-only-boundary
inputs:
  mode: {type: string, default: "safe", user_only: true}
steps: []
return:
  mode: ${inputs.mode}
"#,
        )
        .unwrap();
        let mut same = Map::new();
        same.insert("mode".into(), json!("safe"));
        assert!(user_only_changes(&def, &same).is_empty());

        let mut changed = Map::new();
        changed.insert("mode".into(), json!("unsafe"));
        assert_eq!(user_only_changes(&def, &changed), vec!["mode".to_string()]);

        // Kills foil-summonr-bee949ce (L133: `bound >= TWO_POW_127` -> `>`):
        // Every i128 (including i128::MAX = 2^127 - 1) is strictly less than 2^127.
        const TWO_POW_127: f64 = 170141183460469231731687303715884105728.0;
        assert_eq!(
            cmp_i128_f64(i128::MAX, TWO_POW_127),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn whet_r35_decimal_min_and_cmp_i128_f64_boundaries() {
        // Kills foil-summonr-6355320f (L73: `decl.min.is_some_and(|m| n < m)` -> `<=`):
        let dec_decl = InputDecl {
            ty: "decimal".into(),
            default: None,
            min: Some(0.5),
            max: Some(1.5),
            options: None,
            user_only: false,
            schema: None,
        };
        assert_eq!(coerce("rate", &dec_decl, &json!(0.5)).unwrap(), json!(0.5));
        assert!(coerce("rate", &dec_decl, &json!(0.49)).is_err());

        // Kills foil-summonr-f3338f3b (L136: `if bound < -TWO_POW_127` -> `<=`):
        // i128::MIN equals -2^127 exactly, so cmp_i128_f64(i128::MIN, -2^127) must be Equal.
        let two_pow_127: f64 = 2.0_f64.powi(127);
        assert_eq!(
            cmp_i128_f64(i128::MIN, -two_pow_127),
            std::cmp::Ordering::Equal
        );
        assert_eq!(
            cmp_i128_f64(i128::MIN, -two_pow_127 * 2.0),
            std::cmp::Ordering::Greater
        );

        // Kills foil-summonr-e8439840 (L145: `if bound > floor` -> `>=`):
        assert_eq!(cmp_i128_f64(5, 5.0), std::cmp::Ordering::Equal);
        assert_eq!(cmp_i128_f64(5, 5.5), std::cmp::Ordering::Less);
        let int_decl = InputDecl {
            ty: "integer".into(),
            default: None,
            min: Some(5.0),
            max: Some(10.0),
            options: None,
            user_only: false,
            schema: None,
        };
        assert_eq!(coerce("n", &int_decl, &json!(5)).unwrap(), json!(5));
    }
}
