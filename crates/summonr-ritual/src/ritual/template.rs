use super::*;


/// Tokenize a template string into literal text and `${ref}` segments.
/// `$${` escapes a literal `${`.
pub(super) enum TemplatePart {
    Lit(String),
    Ref(Vec<String>),
}

pub(super) fn scan_template(s: &str) -> Result<Vec<TemplatePart>, String> {
    let mut parts = Vec::new();
    let mut lit = String::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'$') && bytes.get(i + 2) == Some(&b'{') {
            lit.push_str("${");
            i += 3;
            continue;
        }
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
            if !lit.is_empty() {
                parts.push(TemplatePart::Lit(std::mem::take(&mut lit)));
            }
            let rest = &s[i + 2..];
            let end = rest
                .find('}')
                .ok_or_else(|| format!("unterminated `${{` in `{s}`"))?;
            let inner = rest[..end].trim();
            if inner.is_empty()
                || !inner
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
            {
                return Err(format!(
                    "`${{{inner}}}` is not a reference such as `${{inputs.count}}`"
                ));
            }
            parts.push(TemplatePart::Ref(
                inner.split('.').map(String::from).collect(),
            ));
            i += 2 + end + 1;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        lit.push(ch);
        i += ch.len_utf8();
    }
    if !lit.is_empty() {
        parts.push(TemplatePart::Lit(lit));
    }
    Ok(parts)
}

pub(super) fn single_template_ref(parts: &[TemplatePart]) -> Option<&[String]> {
    match parts {
        [TemplatePart::Ref(r)] => Some(r.as_slice()),
        [TemplatePart::Lit(a), TemplatePart::Ref(r)] if a.trim().is_empty() => Some(r.as_slice()),
        [TemplatePart::Ref(r), TemplatePart::Lit(b)] if b.trim().is_empty() => Some(r.as_slice()),
        [TemplatePart::Lit(a), TemplatePart::Ref(r), TemplatePart::Lit(b)]
            if a.trim().is_empty() && b.trim().is_empty() =>
        {
            Some(r.as_slice())
        }
        _ => None,
    }
}

/// Find the `${...}` references in a template string.
pub fn template_refs(s: &str) -> Result<Vec<Vec<String>>, String> {
    Ok(scan_template(s)?
        .into_iter()
        .filter_map(|p| match p {
            TemplatePart::Ref(r) => Some(r),
            TemplatePart::Lit(_) => None,
        })
        .collect())
}

fn scalar_template_string(r: &[String], val: &Value) -> Result<String, String> {
    match val {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Null => Err(format!(
            "`${{{}}}` is null; use `data.get` with a default, or `data.canonical_json` to embed JSON",
            r.join(".")
        )),
        Value::Object(_) => Err(format!(
            "`${{{}}}` is an object; use `data.get` with a default, or `data.canonical_json` to embed JSON",
            r.join(".")
        )),
        Value::Array(_) => Err(format!(
            "`${{{}}}` is an array; use `data.get` with a default, or `data.canonical_json` to embed JSON",
            r.join(".")
        )),
    }
}

/// How many bytes one rendering may add by repeating values it refers to.
pub const TEMPLATE_REPEAT_BYTES: usize = 1 << 20;

/// Bounds what one rendering can allocate. Each distinct reference may be
/// copied in once at whatever size it has, since the value already exists;
/// every further copy is paid for out of `TEMPLATE_REPEAT_BYTES`. Without
/// it a template naming one large value a thousand times allocates a
/// thousand copies.
struct RenderBudget {
    seen: std::collections::HashSet<Vec<String>>,
    allowed: usize,
    spent: usize,
}

impl RenderBudget {
    fn new() -> Self {
        Self { seen: Default::default(), allowed: TEMPLATE_REPEAT_BYTES, spent: 0 }
    }

    fn charge(&mut self, r: &[String], bytes: usize) -> Result<(), String> {
        if !self.seen.contains(r) {
            self.seen.insert(r.to_vec());
            self.allowed = self.allowed.saturating_add(bytes);
        }
        self.spent = self.spent.saturating_add(bytes);
        if self.spent > self.allowed {
            return Err(format!(
                "repeating `${{{}}}` makes this template pass {TEMPLATE_REPEAT_BYTES} bytes of repeated values; refer to a large value once",
                r.join(".")
            ));
        }
        Ok(())
    }
}

/// Roughly the bytes a value holds, without encoding it.
fn value_bytes(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => 8,
        Value::String(s) => s.len(),
        Value::Array(a) => a.iter().map(value_bytes).fold(8, usize::saturating_add),
        Value::Object(m) => m
            .iter()
            .map(|(k, v)| k.len().saturating_add(value_bytes(v)))
            .fold(8, usize::saturating_add),
    }
}

/// A string that is exactly one `${ref}` yields the referenced typed value.
/// Any other string has its references substituted as text (scalars only).
pub fn render_template(s: &str, env: &dyn Env) -> Result<Value, String> {
    render_template_within(s, env, &mut RenderBudget::new())
}

fn render_template_within(s: &str, env: &dyn Env, budget: &mut RenderBudget) -> Result<Value, String> {
    let parts = scan_template(s)?;
    if let Some(r) = single_template_ref(&parts) {
        let val = env.lookup(r)?;
        budget.charge(r, value_bytes(&val))?;
        return Ok(val);
    }
    let mut out = String::new();
    for p in parts {
        match p {
            TemplatePart::Lit(t) => out.push_str(&t),
            TemplatePart::Ref(r) => {
                let val = env.lookup(&r)?;
                budget.charge(&r, value_bytes(&val))?;
                out.push_str(&scalar_template_string(&r, &val)?);
            }
        }
    }
    Ok(Value::String(out))
}

pub fn render_value(v: &Value, env: &dyn Env) -> Result<Value, String> {
    render_value_within(v, env, &mut RenderBudget::new())
}

fn render_value_within(v: &Value, env: &dyn Env, budget: &mut RenderBudget) -> Result<Value, String> {
    Ok(match v {
        Value::String(s) => render_template_within(s, env, budget)?,
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| render_value_within(x, env, budget))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, x) in m {
                out.insert(k.clone(), render_value_within(x, env, budget)?);
            }
            Value::Object(out)
        }
        other => other.clone(),
    })
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    struct One(Value);
    impl Env for One {
        fn lookup(&self, _path: &[String]) -> Result<Value, String> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn a_large_value_may_be_used_once_at_any_size() {
        let big = "x".repeat(4 * TEMPLATE_REPEAT_BYTES);
        let env = One(json!(big));
        assert_eq!(render_value(&json!({"a": "${v}"}), &env).unwrap()["a"], json!(big));
        let text = render_template("see: ${v}", &env).unwrap();
        assert_eq!(text.as_str().unwrap().len(), big.len() + 5);
    }

    #[test]
    fn repeating_a_large_value_is_refused() {
        let env = One(json!("x".repeat(TEMPLATE_REPEAT_BYTES)));
        // Twice is one free copy and one paid copy: exactly the allowance.
        assert!(render_template("${v}${v}", &env).is_ok());
        let err = render_template("${v}${v}${v}", &env).unwrap_err();
        assert!(err.contains("`${v}`") && err.contains("refer to a large value once"), "{err}");
        // The same across the fields of one rendering, typed values included.
        let many: Vec<Value> = (0..1000).map(|_| json!("${v}")).collect();
        assert!(render_value(&json!({"all": many}), &env).is_err());
        let nested = One(json!({"k": ["y".repeat(TEMPLATE_REPEAT_BYTES)]}));
        assert!(render_value(&json!(["${v}", "${v}", "${v}"]), &nested).is_err());
    }

    #[test]
    fn small_values_repeat_freely() {
        let env = One(json!("ab"));
        let many: Vec<Value> = (0..10_000).map(|_| json!("${v}-${v}")).collect();
        assert_eq!(render_value(&json!(many), &env).unwrap().as_array().unwrap().len(), 10_000);
    }
}

