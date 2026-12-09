//! Pure, deterministic transformations. No filesystem, network, clock, model, or ambient authority.
use serde_json::{json, Value};

pub fn schema(name: &str) -> Option<Value> {
    schema_with_limit(name, crate::stdlib::MAX_DATA_BYTES)
}

pub fn schema_with_limit(name: &str, limit: usize) -> Option<Value> {
    let (properties, required) = match name {
        "parse_json" => (
            json!({"text":{"type":"string","maxLength":limit},"schema":{"type":"object"}}),
            vec!["text"],
        ),
        "project" => (
            json!({"value":{"type":"object"},"fields":{"type":"array","maxItems":10000,"items":{"type":"string"}}}),
            vec!["value", "fields"],
        ),
        "count" => (json!({"value":{}}), vec!["value"]),
        "sum_integers" => (
            json!({"values":{"type":"array","maxItems":10000,"items":{"type":"integer"}}}),
            vec!["values"],
        ),
        "assert" => (
            json!({"condition":{"type":"boolean"},"message":{"type":"string","maxLength":1024}}),
            vec!["condition"],
        ),
        _ => return crate::stdlib::schema_with_limit(name, limit),
    };
    Some(
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
    )
}

#[cfg(test)]
pub fn call(name: &str, args: &Value) -> Result<Value, String> {
    call_with_limit(name, args, crate::stdlib::DEFAULT_DATA_BYTES)
}

pub fn call_with_limit(name: &str, args: &Value, limit: usize) -> Result<Value, String> {
    let schema =
        schema_with_limit(name, limit).ok_or_else(|| format!("unknown data operation {name}"))?;
    crate::stdlib::bounded_with_limit(args.clone(), limit)?;
    crate::schema::check(&schema, args, "arguments")?;
    let out = match name {
        "parse_json" => {
            let result: Value = serde_json::from_str(args["text"].as_str().unwrap())
                .map_err(|e| format!("invalid JSON: {e}"))?;
            if let Some(schema) = args.get("schema") {
                crate::schema::check(schema, &result, "parsed")?;
            }
            crate::stdlib::bounded_with_limit(result, limit)?
        }
        "project" => {
            let mut out = serde_json::Map::new();
            for field in args["fields"].as_array().unwrap() {
                let key = field.as_str().unwrap();
                if out.contains_key(key) {
                    return Err(format!("duplicate projected field {key}"));
                }
                let value = args["value"]
                    .get(key)
                    .ok_or_else(|| format!("missing projected field {key}"))?;
                out.insert(key.to_owned(), value.clone());
            }
            Value::Object(out)
        }
        "count" => {
            let n = match &args["value"] {
                Value::Array(a) => a.len(),
                Value::Object(o) => o.len(),
                Value::String(s) => s.chars().count(),
                _ => return Err("count needs an array, object, or string".into()),
            };
            json!(n)
        }
        "sum_integers" => {
            let mut total = 0i64;
            for value in args["values"].as_array().unwrap() {
                let n = value
                    .as_i64()
                    .ok_or("sum_integers accepts signed 64-bit integers")?;
                total = total.checked_add(n).ok_or("integer sum overflow")?;
            }
            json!(total)
        }
        "assert" if args["condition"] == true => json!({"passed":true}),
        "assert" => {
            return Err(args["message"]
                .as_str()
                .unwrap_or("deterministic assertion failed")
                .to_owned())
        }
        _ => return crate::stdlib::call_with_limit(name, args, limit),
    };
    crate::stdlib::bounded_with_limit(out, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn computes_without_inference_and_rejects_ambiguous_values() {
        assert_eq!(
            call("sum_integers", &json!({"values":[100,25,-5]})).unwrap(),
            120
        );
        assert!(call("sum_integers", &json!({"values":[i64::MAX,1]})).is_err());
        assert!(call("sum_integers", &json!({"values":[1.5]})).is_err());
        assert_eq!(call("count", &json!({"value":"é🙂"})).unwrap(), 2);
        assert_eq!(
            call("project", &json!({"value":{"a":1,"b":2},"fields":["b"]})).unwrap(),
            json!({"b":2})
        );
        assert!(call("project", &json!({"value":{},"fields":["missing"]})).is_err());
        assert!(call("assert", &json!({"condition":false})).is_err());
    }
    #[test]
    fn parsing_is_not_guessing_or_repair() {
        assert_eq!(
            call(
                "parse_json",
                &json!({"text":"[1,2]","schema":{"type":"array","items":{"type":"integer"}}})
            )
            .unwrap(),
            json!([1, 2])
        );
        for text in ["not json", "```json\\n{}\\n```", "{'x':1}"] {
            assert!(call("parse_json", &json!({"text":text})).is_err());
        }
        assert!(call("parse_json", &json!({"text":"{}","schema":{"oneOf":[]}})).is_err());

        // Parsed arrays exceeding the 10,000-item stdlib cap must be rejected.
        let big = format!("[{}]", vec!["0"; 10_001].join(","));
        let err = call("parse_json", &json!({"text": big})).unwrap_err();
        assert!(err.contains("array exceeds 10000 items"), "{err}");

        // Nested arrays exceeding the cap are rejected too.
        let big_nested = format!(r#"{{"items":[{}]}}"#, vec!["0"; 10_001].join(","));
        let err_nested = call("parse_json", &json!({"text": big_nested})).unwrap_err();
        assert!(err_nested.contains("array exceeds 10000 items"), "{err_nested}");
    }
}
