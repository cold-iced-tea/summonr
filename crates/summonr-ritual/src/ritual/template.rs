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

/// How many bytes one rendering may hold beyond the largest single value
/// it refers to, unless the environment says otherwise (a run uses the
/// owner's `limits.data_bytes`, which has the same default).
pub const TEMPLATE_REPEAT_BYTES: usize = 1 << 20;

/// Bounds what one rendering can allocate, at the one place every reference
/// is substituted. The values a rendering copies in may together be as
/// large as the largest single one of them (it already exists, at whatever
/// size it has) plus the environment's `render_allowance`. So one large value may be
/// passed on, with small ones beside it; a large value repeated, or two
/// large values joined, is refused. Without it a template naming one large
/// value a thousand times allocates a thousand copies, and each step that
/// joins what came before doubles what the run holds.
///
/// The rule looks only at sizes, never at which reference named what: two
/// paths to the same data and two different values of the same size are
/// treated alike.
///
/// Several renderings whose results are kept together (the fields of one
/// set of arguments) share one budget through `render_value_sharing`.
#[derive(Default)]
pub struct RenderBudget {
    /// Bytes copied in so far.
    total: usize,
    /// The largest single value copied in.
    largest: usize,
}

impl RenderBudget {
    pub fn new() -> Self {
        Self::default()
    }

    fn charge(&mut self, r: &[String], bytes: usize, allowance: usize) -> Result<(), String> {
        self.total = self.total.saturating_add(bytes);
        self.largest = self.largest.max(bytes);
        if self.total > self.largest.saturating_add(allowance) {
            return Err(format!(
                "with `${{{}}}` this template holds more than {allowance} bytes beyond the largest value it refers to; refer to a large value once, and do not join two large values",
                r.join(".")
            ));
        }
        Ok(())
    }

    fn charge_literal(&mut self, bytes: usize, allowance: usize) -> Result<(), String> {
        self.total = self.total.saturating_add(bytes);
        if self.total > self.largest.saturating_add(allowance) {
            return Err(format!(
                "this template holds more than {allowance} bytes beyond the largest value it refers to"
            ));
        }
        Ok(())
    }
}

/// Maximum nesting depth allowed when sizing or rendering JSON template values.
pub const MAX_TEMPLATE_DEPTH: usize = 64;

/// What every value costs to hold, whatever is in it: a list of a hundred
/// thousand empty strings is not free to copy.
const VALUE_NODE_BYTES: usize = std::mem::size_of::<Value>();

/// Roughly the bytes a copy of a value allocates, without encoding it.
/// Uses an explicit stack and enforces `MAX_TEMPLATE_DEPTH` so deeply nested
/// JSON cannot overflow the Rust call stack.
fn value_bytes(v: &Value) -> Result<usize, String> {
    let mut total: usize = 0;
    let mut stack: Vec<(&Value, usize)> = vec![(v, 0)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > MAX_TEMPLATE_DEPTH {
            return Err(format!(
                "template value exceeds maximum nesting depth of {MAX_TEMPLATE_DEPTH}"
            ));
        }
        match cur {
            Value::Null | Value::Bool(_) | Value::Number(_) => {
                total = total.saturating_add(VALUE_NODE_BYTES);
            }
            Value::String(s) => {
                total = total.saturating_add(VALUE_NODE_BYTES.saturating_add(s.len()));
            }
            Value::Array(a) => {
                total = total.saturating_add(VALUE_NODE_BYTES);
                for elem in a {
                    stack.push((elem, depth + 1));
                }
            }
            Value::Object(m) => {
                total = total.saturating_add(VALUE_NODE_BYTES);
                for (k, val) in m {
                    total = total.saturating_add(k.len());
                    stack.push((val, depth + 1));
                }
            }
        }
    }
    Ok(total)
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
        let bytes = value_bytes(&val)?;
        budget.charge(r, bytes, env.render_allowance())?;
        return Ok(val);
    }
    let mut out = String::new();
    for p in parts {
        match p {
            TemplatePart::Lit(t) => {
                budget.charge_literal(t.len(), env.render_allowance())?;
                out.push_str(&t);
            }
            TemplatePart::Ref(r) => {
                let val = env.lookup(&r)?;
                // Into text a value costs exactly what it renders as.
                let text = scalar_template_string(&r, &val)?;
                budget.charge(&r, text.len(), env.render_allowance())?;
                out.push_str(&text);
            }
        }
    }
    Ok(Value::String(out))
}

pub fn render_value(v: &Value, env: &dyn Env) -> Result<Value, String> {
    render_value_within(v, env, &mut RenderBudget::new(), 0)
}

/// `render_value` against a budget shared with other renderings.
pub fn render_value_sharing(v: &Value, env: &dyn Env, budget: &mut RenderBudget) -> Result<Value, String> {
    render_value_within(v, env, budget, 0)
}

fn render_value_within(
    v: &Value,
    env: &dyn Env,
    budget: &mut RenderBudget,
    depth: usize,
) -> Result<Value, String> {
    if depth > MAX_TEMPLATE_DEPTH {
        return Err(format!(
            "template value exceeds maximum nesting depth of {MAX_TEMPLATE_DEPTH}"
        ));
    }
    Ok(match v {
        Value::String(s) => render_template_within(s, env, budget)?,
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| render_value_within(x, env, budget, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, x) in m {
                out.insert(k.clone(), render_value_within(x, env, budget, depth + 1)?);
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

    /// One large value may be passed on with small ones beside it; two
    /// large values may not be joined, whichever they are.
    #[test]
    fn two_large_values_are_not_joined() {
        let env = Tree(json!({"stages": {
            "big": {"output": {"text": "x".repeat(4 * TEMPLATE_REPEAT_BYTES), "tag": "t"}},
            "prev": {"output": {"text": "y".repeat(2 * TEMPLATE_REPEAT_BYTES)}}}}));
        assert!(render_value(&json!("${stages.prev.output.text}${stages.prev.output.text}"), &env).is_err());
        assert!(render_value(&json!("${stages.prev.output.text}${stages.big.output.text}"), &env).is_err());
        assert!(render_value(&json!({"a": "${stages.prev.output.text}", "b": "${stages.big.output.text}"}), &env).is_err());
        assert!(render_value(&json!("${stages.big.output.tag}: ${stages.big.output.text}"), &env).is_ok());
    }

    /// Whatever a loop variable or an input is called, and however much of
    /// the environment one reference takes in, only sizes count.
    #[test]
    fn names_do_not_change_what_is_allowed() {
        let env = Tree(json!({
            "stages": "x".repeat(TEMPLATE_REPEAT_BYTES),
            "inputs": {"a": "y".repeat(TEMPLATE_REPEAT_BYTES)}}));
        assert!(render_value(&json!(["${stages}", "${stages}", "${stages}"]), &env).is_err());
        assert!(render_value(&json!(["${inputs}", "${inputs}", "${inputs}"]), &env).is_err());
        assert!(render_value(&json!(["${inputs}", "${inputs.a}", "${inputs.a}"]), &env).is_err());
    }

    /// What a chain of steps can hold grows by a fixed amount a step, not
    /// by doubling: a step may not join two earlier large values.
    #[test]
    fn joining_what_came_before_does_not_double() {
        let unit = TEMPLATE_REPEAT_BYTES;
        let env = Tree(json!({"a": "x".repeat(unit), "b": "y".repeat(2 * unit), "c": "z".repeat(3 * unit)}));
        // b + a is the largest plus the allowance: allowed, exactly.
        assert!(render_template("${a}${b}", &env).is_ok());
        assert!(render_template("${a}${b}${c}", &env).is_err());
        assert!(render_template("${b}${c}", &env).is_err());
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
        let env = Tree(json!({"inputs": {"big": "x".repeat(TEMPLATE_REPEAT_BYTES - 16)}}));
        let mut budget = RenderBudget::new();
        render_value_sharing(&json!("prefix ${inputs.big}"), &env, &mut budget).unwrap();
        render_value_sharing(&json!("${inputs.big}"), &env, &mut budget).unwrap();
        let mut budget = RenderBudget::new();
        render_value_sharing(&json!("${inputs.big}"), &env, &mut budget).unwrap();
        render_value_sharing(&json!("prefix ${inputs.big}"), &env, &mut budget).unwrap();
    }

    /// Nothing but the reference itself is read to measure it.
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
        // Twice is the largest value and the allowance, exactly.
        assert!(render_template("${v}${v}", &env).is_ok());
        let err = render_template("${v}${v}${v}", &env).unwrap_err();
        assert!(err.contains("`${v}`") && err.contains("refer to a large value once"), "{err}");
        // The same across the fields of one rendering, typed values included.
        let many: Vec<Value> = (0..1000).map(|_| json!("${v}")).collect();
        assert!(render_value(&json!({"all": many}), &env).is_err());
        let nested = One(json!({"k": ["y".repeat(TEMPLATE_REPEAT_BYTES)]}));
        assert!(render_value(&json!(["${v}", "${v}", "${v}"]), &nested).is_err());
    }

    /// A run's environment carries the owner's data limit as its allowance.
    #[test]
    fn the_environment_sets_the_allowance() {
        struct Roomy(Tree);
        impl Env for Roomy {
            fn lookup(&self, path: &[String]) -> Result<Value, String> {
                self.0.lookup(path)
            }
            fn render_allowance(&self) -> usize {
                4 * TEMPLATE_REPEAT_BYTES
            }
        }
        let tree = || Tree(json!({"a": "x".repeat(2 * TEMPLATE_REPEAT_BYTES), "b": "y".repeat(2 * TEMPLATE_REPEAT_BYTES)}));
        let both = json!({"values": "${a}", "against": "${b}"});
        assert!(render_value(&both, &tree()).is_err());
        assert!(render_value(&both, &Roomy(tree())).is_ok());
        assert!(render_value(&json!(["${a}", "${a}", "${b}", "${b}"]), &Roomy(tree())).is_err());
    }

    #[test]
    fn small_values_repeat_freely() {
        let env = One(json!("ab"));
        let many: Vec<Value> = (0..10_000).map(|_| json!("${v}-${v}")).collect();
        assert_eq!(render_value(&json!(many), &env).unwrap().as_array().unwrap().len(), 10_000);
    }

    /// Bandit Bob R10 #4 (`summonr-wave3-bb-r10-0004`):
    /// (1) `TemplatePart::Lit` bytes are charged against `RenderBudget`;
    /// (2) `value_bytes` and `render_value_within` reject nesting beyond `MAX_TEMPLATE_DEPTH`;
    /// (3) `"  ${inputs.n}  "` preserves surrounding whitespace as a string instead of coercing to integer.
    #[test]
    fn bb_r10_0004_literal_budget_depth_cap_and_whitespace_preservation() {
        struct TightEnv(Value);
        impl Env for TightEnv {
            fn lookup(&self, path: &[String]) -> Result<Value, String> {
                Tree(self.0.clone()).lookup(path)
            }
            fn render_allowance(&self) -> usize {
                1024
            }
        }

        // 1. Large literal exceeding `render_allowance` is rejected even with a tiny ref.
        let env = TightEnv(json!({"inputs": {"x": "ok", "n": 42}}));
        let huge_lit = format!("{}${{inputs.x}}", "a".repeat(2048));
        let err = render_template(&huge_lit, &env).unwrap_err();
        assert!(err.contains("1024 bytes"), "{err}");

        // 2. Deeply nested JSON array is rejected cleanly instead of overflowing stack.
        let mut deep = json!("leaf");
        for _ in 0..(MAX_TEMPLATE_DEPTH + 10) {
            deep = Value::Array(vec![deep]);
        }
        let err = render_value(&deep, &env).unwrap_err();
        assert!(err.contains("maximum nesting depth"), "{err}");
        let deep_env = TightEnv(json!({"deep": deep}));
        let err = render_template("${deep}", &deep_env).unwrap_err();
        assert!(err.contains("maximum nesting depth"), "{err}");

        // 3. Whitespace around `${inputs.n}` is preserved as string, never coerced to integer.
        let padded = render_template("  ${inputs.n}  ", &env).unwrap();
        assert_eq!(padded, json!("  42  "));
        let exact = render_template("${inputs.n}", &env).unwrap();
        assert_eq!(exact, json!(42));
    }

    /// Tycho Phase 14 whet (`foil-summonr-ec298bca`):
    /// `scan_template` must push non-empty literal prefixes before `${ref}` and
    /// must NOT push empty `Lit("")` segments when `${ref}` begins at index 0.
    #[test]
    fn whet_p14_kills_scan_template_lit_empty_polarity_mutant() {
        let only_ref = scan_template("${a}").unwrap();
        assert_eq!(only_ref.len(), 1);
        assert!(matches!(&only_ref[0], TemplatePart::Ref(r) if r == &["a"]));

        let with_lit = scan_template("hi${a}").unwrap();
        assert_eq!(with_lit.len(), 2);
        assert!(matches!(&with_lit[0], TemplatePart::Lit(s) if s == "hi"));
        assert!(matches!(&with_lit[1], TemplatePart::Ref(r) if r == &["a"]));
    }

    #[test]
    fn whet_r35_scan_template_escape_and_bare_dollar_boundaries() {
        // Kills foil-summonr-8719cd26 (L17: `bytes.get(i + 1) == Some(&b'$')` -> `i + 0`):
        let non_escape = scan_template("$x{a}").unwrap();
        assert_eq!(non_escape.len(), 1);
        assert!(matches!(&non_escape[0], TemplatePart::Lit(s) if s == "$x{a}"));

        let escaped = scan_template("$${a}").unwrap();
        assert_eq!(escaped.len(), 1);
        assert!(matches!(&escaped[0], TemplatePart::Lit(s) if s == "${a}"));

        // Kills foil-summonr-ad30cc16 (L22: `bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{')` -> `||`):
        let bare_dollar = scan_template("$foo").unwrap();
        assert_eq!(bare_dollar.len(), 1);
        assert!(matches!(&bare_dollar[0], TemplatePart::Lit(s) if s == "$foo"));

        let bare_brace = scan_template("a{b}").unwrap();
        assert_eq!(bare_brace.len(), 1);
        assert!(matches!(&bare_brace[0], TemplatePart::Lit(s) if s == "a{b}"));
    }
}

