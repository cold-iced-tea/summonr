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

/// Bounds what one rendering can allocate. Each value referred to (an
/// input, a step's record, a loop variable) may be copied in once at
/// whatever size it has, since it already exists; every further copy of it
/// or of a part of it is paid for out of `TEMPLATE_REPEAT_BYTES`. Without
/// it a template naming one large value a thousand times allocates a
/// thousand copies.
///
/// Several renderings whose results are kept together (the fields of one
/// set of arguments) share one budget through `render_value_sharing`.
pub struct RenderBudget {
    /// For each root: its whole size, and the bytes copied from under it.
    roots: std::collections::HashMap<Vec<String>, (usize, usize)>,
    /// Bytes copied beyond each root's own size, over all roots.
    excess: usize,
}

impl Default for RenderBudget {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderBudget {
    pub fn new() -> Self {
        Self { roots: Default::default(), excess: 0 }
    }

    /// The value a reference is part of: an input, a step's record, or a
    /// loop variable. References are counted against it, not one by one,
    /// because two paths can name the same data (`x` and `x.a`, or a list
    /// index spelled `0` and `00`).
    fn root(r: &[String]) -> &[String] {
        match r.first().map(String::as_str) {
            Some("inputs" | "steps" | "stages") if r.len() >= 2 => &r[..2],
            _ => &r[..r.len().min(1)],
        }
    }

    fn charge(&mut self, r: &[String], bytes: usize, env: &dyn Env) -> Result<(), String> {
        let root = Self::root(r);
        // Everything under one root may be copied in once: parts of it
        // that do not overlap never add up to more than the whole. Each
        // root answers for itself: what was not copied from one root is
        // no allowance for copying another twice.
        let (whole, spent) = self.roots.entry(root.to_vec()).or_insert_with(|| {
            // A root the ritual may not read whole (an abstained step, whose
            // status alone is readable) is not read to be measured either.
            // Measured the same way however the first reference is used:
            // as text it costs less than as a value, and the order of a
            // template's fields must not decide whether it renders.
            let whole = if env.withheld(root) {
                bytes
            } else {
                env.lookup(root).map(|v| value_bytes(&v)).unwrap_or(0).max(bytes)
            };
            (whole, 0)
        });
        let before = spent.saturating_sub(*whole);
        *spent = spent.saturating_add(bytes);
        self.excess = self.excess.saturating_add(spent.saturating_sub(*whole) - before);
        if self.excess > TEMPLATE_REPEAT_BYTES {
            return Err(format!(
                "repeating `${{{}}}` makes this template pass {TEMPLATE_REPEAT_BYTES} bytes of repeated values; refer to a large value once",
                r.join(".")
            ));
        }
        Ok(())
    }
}

/// What every value costs to hold, whatever is in it: a list of a hundred
/// thousand empty strings is not free to copy.
const VALUE_NODE_BYTES: usize = std::mem::size_of::<Value>();

/// Roughly the bytes a copy of a value allocates, without encoding it.
fn value_bytes(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => VALUE_NODE_BYTES,
        Value::String(s) => VALUE_NODE_BYTES.saturating_add(s.len()),
        Value::Array(a) => a.iter().map(value_bytes).fold(VALUE_NODE_BYTES, usize::saturating_add),
        Value::Object(m) => m
            .iter()
            .map(|(k, v)| k.len().saturating_add(value_bytes(v)))
            .fold(VALUE_NODE_BYTES, usize::saturating_add),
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
        budget.charge(r, value_bytes(&val), env)?;
        return Ok(val);
    }
    let mut out = String::new();
    for p in parts {
        match p {
            TemplatePart::Lit(t) => out.push_str(&t),
            TemplatePart::Ref(r) => {
                let val = env.lookup(&r)?;
                // Into text a value costs exactly what it renders as.
                let text = scalar_template_string(&r, &val)?;
                budget.charge(&r, text.len(), env)?;
                out.push_str(&text);
            }
        }
    }
    Ok(Value::String(out))
}

pub fn render_value(v: &Value, env: &dyn Env) -> Result<Value, String> {
    render_value_within(v, env, &mut RenderBudget::new())
}

/// `render_value` against a budget shared with other renderings.
pub fn render_value_sharing(v: &Value, env: &dyn Env, budget: &mut RenderBudget) -> Result<Value, String> {
    render_value_within(v, env, budget)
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

    /// Looks a path up in a value, reading list indices as numbers.
    struct Tree(Value);
    impl Env for Tree {
        fn lookup(&self, path: &[String]) -> Result<Value, String> {
            let mut cur = &self.0;
            for seg in path {
                cur = match cur {
                    Value::Array(a) => a.get(seg.parse::<usize>().map_err(|e| e.to_string())?),
                    other => other.get(seg.as_str()),
                }
                .ok_or_else(|| format!("no `{seg}`"))?;
            }
            Ok(cur.clone())
        }
    }

    #[test]
    fn another_spelling_of_a_list_index_is_the_same_reference() {
        let env = Tree(json!({"items": ["x".repeat(TEMPLATE_REPEAT_BYTES)]}));
        let spellings: Vec<Value> = (1..=8).map(|n| json!(format!("${{items.{}}}", "0".repeat(n)))).collect();
        assert!(render_value(&json!(spellings), &env).is_err());
    }

    /// Each stage's output is its own value: what other stages returned
    /// is no allowance for copying this one twice.
    #[test]
    fn another_stages_output_does_not_pay_for_a_repeat() {
        let env = Tree(json!({"stages": {
            "big": {"output": {"text": "x".repeat(4 * TEMPLATE_REPEAT_BYTES)}},
            "prev": {"output": {"text": "y".repeat(2 * TEMPLATE_REPEAT_BYTES)}}}}));
        let twice = json!("${stages.prev.output.text}${stages.prev.output.text}");
        assert!(render_value(&twice, &env).is_err());
        assert!(render_value(&json!("${stages.prev.output.text}${stages.big.output.text}"), &env).is_ok());
    }

    /// A small part of one value pays nothing toward repeating another.
    #[test]
    fn an_unused_remainder_of_one_root_does_not_pay_for_another() {
        let env = Tree(json!({"stages": {
            "a": {"output": {"tag": "", "text": "x".repeat(4 * TEMPLATE_REPEAT_BYTES)}},
            "b": {"output": {"tag": "", "text": "x".repeat(4 * TEMPLATE_REPEAT_BYTES)}},
            "c": {"output": {"text": "y".repeat(2 * TEMPLATE_REPEAT_BYTES)}}}}));
        let grown = json!("${stages.a.output.tag}${stages.b.output.tag}${stages.c.output.text}${stages.c.output.text}");
        assert!(render_value(&grown, &env).is_err());
    }

    /// The same references in either order render alike.
    #[test]
    fn the_order_of_fields_does_not_decide_the_outcome() {
        let env = Tree(json!({"inputs": {"big": "x".repeat(TEMPLATE_REPEAT_BYTES)}}));
        let mut budget = RenderBudget::new();
        render_value_sharing(&json!("prefix ${inputs.big}"), &env, &mut budget).unwrap();
        render_value_sharing(&json!("${inputs.big}"), &env, &mut budget).unwrap();
        let mut budget = RenderBudget::new();
        render_value_sharing(&json!("${inputs.big}"), &env, &mut budget).unwrap();
        render_value_sharing(&json!("prefix ${inputs.big}"), &env, &mut budget).unwrap();
    }

    /// A root that may not be read whole is not read to be measured.
    #[test]
    fn a_withheld_root_is_not_looked_up() {
        struct Abstained(std::cell::Cell<usize>);
        impl Env for Abstained {
            fn lookup(&self, path: &[String]) -> Result<Value, String> {
                if path.len() == 3 && path[2] == "status" {
                    return Ok(json!("abstained"));
                }
                self.0.set(self.0.get() + 1);
                Err("withheld".into())
            }
            fn withheld(&self, path: &[String]) -> bool {
                path.len() != 3 || path[2] != "status"
            }
        }
        let env = Abstained(std::cell::Cell::new(0));
        assert_eq!(render_value(&json!("${steps.ask.status}"), &env).unwrap(), json!("abstained"));
        assert_eq!(env.0.get(), 0, "the whole step was read to size a status read");
    }

    #[test]
    fn a_value_and_a_part_of_it_are_the_same_data() {
        let env = Tree(json!({"inputs": {"x": {"a": "x".repeat(2 * TEMPLATE_REPEAT_BYTES)}}}));
        assert!(render_value(&json!({"left": "${inputs.x}", "right": "${inputs.x.a}"}), &env).is_err());
        // Parts that do not overlap are each used once.
        let env = Tree(json!({"inputs": {"x": {
            "a": "x".repeat(2 * TEMPLATE_REPEAT_BYTES), "b": "y".repeat(2 * TEMPLATE_REPEAT_BYTES)}}}));
        assert!(render_value(&json!({"left": "${inputs.x.a}", "right": "${inputs.x.b}"}), &env).is_ok());
    }

    #[test]
    fn object_keys_that_look_like_numbers_are_different_values() {
        let env = Tree(json!({"inputs": {"obj": {
            "0": "x".repeat(2 * TEMPLATE_REPEAT_BYTES), "00": "y".repeat(2 * TEMPLATE_REPEAT_BYTES)}}}));
        assert!(render_value(&json!(["${inputs.obj.0}", "${inputs.obj.00}"]), &env).is_ok());
    }

    #[test]
    fn a_list_of_empty_strings_is_not_free_to_repeat() {
        let env = Tree(json!({"items": vec![""; 100_000]}));
        let many: Vec<Value> = (0..1000).map(|_| json!("${items}")).collect();
        assert!(render_value(&json!(many), &env).is_err());
    }

    #[test]
    fn a_number_in_text_costs_what_it_renders_as() {
        let env = Tree(json!({"n": 1, "big": 1234567890123456789u64}));
        // About 128 KiB of text: well inside the allowance.
        assert!(render_template(&"${n}".repeat(131_074), &env).is_ok());
        // Sixty thousand nineteen-digit numbers are over a megabyte.
        assert!(render_template(&"${big}".repeat(60_000), &env).is_err());
    }

    #[test]
    fn renderings_kept_together_share_one_budget() {
        let env = Tree(json!({"payload": "x".repeat(TEMPLATE_REPEAT_BYTES)}));
        let mut budget = RenderBudget::new();
        let mut kept = Vec::new();
        let mut refused = false;
        for _ in 0..8 {
            match render_value_sharing(&json!("${payload}"), &env, &mut budget) {
                Ok(v) => kept.push(v),
                Err(_) => {
                    refused = true;
                    break;
                }
            }
        }
        assert!(refused, "kept {} copies", kept.len());
    }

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

