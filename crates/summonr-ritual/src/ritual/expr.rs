use super::*;

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Lit(Value),
    Ref(Vec<String>),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Eq(Box<Expr>, Box<Expr>),
    Ne(Box<Expr>, Box<Expr>),
    Order(Box<Expr>, Box<Expr>, Compare),
    Call(Func, Vec<Expr>),
    /// `[a, b]`: a list of any expressions.
    List(Vec<Expr>),
    /// `x in LIST` (element equality) or `x in STRING` (substring).
    In(Box<Expr>, Box<Expr>),
    /// `a + b`: string concatenation; both sides must be strings.
    Concat(Box<Expr>, Box<Expr>),
    /// `all(var in list: pred)` or `any(var in list: pred)`.
    Quant(QuantKind, String, Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuantKind {
    All,
    Any,
}

impl QuantKind {
    pub fn name(self) -> &'static str {
        match self {
            QuantKind::All => "all",
            QuantKind::Any => "any",
        }
    }
}

/// The functions an expression may call: pure, bounded helpers. None converts
/// its arguments: the string helpers take strings only, and `count` takes a
/// list, an object or a string.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Func {
    Lower,
    Upper,
    Trim,
    Contains,
    StartsWith,
    EndsWith,
    Count,
}

const FUNCTIONS: &str = "lower, upper, trim, contains, starts_with, ends_with and count";
const FUNCTION_NAMES: [&str; 7] =
    ["lower", "upper", "trim", "contains", "starts_with", "ends_with", "count"];

impl Func {
    fn named(name: &str) -> Option<Func> {
        Some(match name {
            "lower" => Func::Lower,
            "upper" => Func::Upper,
            "trim" => Func::Trim,
            "contains" => Func::Contains,
            "starts_with" => Func::StartsWith,
            "ends_with" => Func::EndsWith,
            "count" => Func::Count,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Func::Lower => "lower",
            Func::Upper => "upper",
            Func::Trim => "trim",
            Func::Contains => "contains",
            Func::StartsWith => "starts_with",
            Func::EndsWith => "ends_with",
            Func::Count => "count",
        }
    }
    pub fn arity(self) -> usize {
        match self {
            Func::Lower | Func::Upper | Func::Trim | Func::Count => 1,
            Func::Contains | Func::StartsWith | Func::EndsWith => 2,
        }
    }
    /// True when the function returns a boolean, false when a string or
    /// (for `count`) an integer.
    pub fn returns_bool(self) -> bool {
        self.arity() == 2
    }
    fn apply(self, args: &[Value], src: &[Expr]) -> Result<Value, String> {
        if self == Func::Count {
            // Exactly `data.count`: list length, object key count, or the
            // number of Unicode scalar values in a string.
            return Ok(match &args[0] {
                Value::Array(a) => Value::from(a.len()),
                Value::Object(m) => Value::from(m.len()),
                Value::String(s) => Value::from(s.chars().count()),
                other => {
                    return Err(format!(
                        "`count` takes a list, an object or a string; `{}` is {}",
                        show(&src[0]),
                        kind_of(other)
                    ))
                }
            });
        }
        let mut s = Vec::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            match a {
                Value::String(x) => s.push(x.as_str()),
                Value::Array(_) if self == Func::Contains && i == 0 => {
                    return Err(contains_on_list(&src[0], &src[1]));
                }
                other => {
                    return Err(format!(
                        "argument {} of `{}` must be a string, found {}",
                        i + 1,
                        self.name(),
                        kind_of(other)
                    ));
                }
            }
        }
        Ok(match self {
            Func::Lower => Value::String(s[0].to_lowercase()),
            Func::Upper => Value::String(s[0].to_uppercase()),
            Func::Trim => Value::String(s[0].trim().to_string()),
            Func::Contains => Value::Bool(s[0].contains(s[1])),
            Func::StartsWith => Value::Bool(s[0].starts_with(s[1])),
            Func::EndsWith => Value::Bool(s[0].ends_with(s[1])),
            Func::Count => unreachable!("handled above"),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Compare {
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Str(String),
    Num(Value),
    Order(Compare),
    Eq,
    Ne,
    Open,
    Close,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Plus,
}

pub(crate) const NO_ARITHMETIC: &str = "for numbers use data.arithmetic";

/// The error for `contains(LIST, x)`: `contains` is a string helper.
pub(crate) fn contains_on_list(list: &Expr, needle: &Expr) -> String {
    format!(
        "for list membership write `{} in {}`; `contains` takes strings",
        show(needle),
        show(list)
    )
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '(' {
            out.push(Tok::Open);
            i += 1;
        } else if c == ')' {
            out.push(Tok::Close);
            i += 1;
        } else if c == '[' {
            out.push(Tok::LBracket);
            i += 1;
        } else if c == ']' {
            out.push(Tok::RBracket);
            i += 1;
        } else if c == ',' {
            out.push(Tok::Comma);
            i += 1;
        } else if c == ':' {
            out.push(Tok::Colon);
            i += 1;
        } else if c == '+' {
            out.push(Tok::Plus);
            i += 1;
        } else if c == '=' && chars.get(i + 1) == Some(&'=') {
            out.push(Tok::Eq);
            i += 2;
        } else if c == '!' && chars.get(i + 1) == Some(&'=') {
            out.push(Tok::Ne);
            i += 2;
        } else if c == '<' || c == '>' {
            let equal = chars.get(i + 1) == Some(&'=');
            out.push(Tok::Order(match (c, equal) {
                ('<', false) => Compare::Lt,
                ('<', true) => Compare::Le,
                ('>', false) => Compare::Gt,
                _ => Compare::Ge,
            }));
            i += if equal { 2 } else { 1 };
        } else if c == '"' || c == '\'' {
            let mut s = String::new();
            i += 1;
            loop {
                match chars.get(i) {
                    Some(&ch) if ch == c => break,
                    Some(&ch) => s.push(ch),
                    None => return Err(format!("unterminated string in `{src}`")),
                }
                i += 1;
            }
            i += 1;
            out.push(Tok::Str(s));
        } else if c.is_ascii_digit()
            || (c == '-' && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            i += 1;
            // A sign inside a number belongs to an exponent (`1e-3`); any
            // other `+` is the concatenation operator.
            while i < chars.len()
                && (chars[i].is_ascii_digit()
                    || matches!(chars[i], '.' | 'e' | 'E')
                    || (matches!(chars[i], '+' | '-') && matches!(chars[i - 1], 'e' | 'E')))
            {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            let n: Value = serde_json::from_str(&s).map_err(|_| format!("bad number `{s}`"))?;
            if !n.is_number() {
                return Err(format!("bad number `{s}`"));
            }
            out.push(Tok::Num(n));
        } else if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || matches!(chars[i], '_' | '-' | '.'))
            {
                i += 1;
            }
            out.push(Tok::Word(chars[start..i].iter().collect()));
        } else if matches!(c, '-' | '*' | '/' | '%') {
            return Err(format!("`{c}` is not an expression operator; {NO_ARITHMETIC}"));
        } else {
            return Err(format!("unexpected `{c}` in `{src}`"));
        }
    }
    Ok(out)
}

const MAX_QUANT_DEPTH: usize = 3;
const MAX_QUANT_ITERS: usize = 10_000;

struct P {
    t: Vec<Tok>,
    i: usize,
    quant_depth: usize,
}

impl P {
    fn word(&self, w: &str) -> bool {
        matches!(self.t.get(self.i), Some(Tok::Word(x)) if x == w)
    }
    fn or(&mut self) -> Result<Expr, String> {
        let mut l = self.and()?;
        while self.word("or") {
            self.i += 1;
            l = Expr::Or(Box::new(l), Box::new(self.and()?));
        }
        Ok(l)
    }
    fn and(&mut self) -> Result<Expr, String> {
        let mut l = self.not()?;
        while self.word("and") {
            self.i += 1;
            l = Expr::And(Box::new(l), Box::new(self.not()?));
        }
        Ok(l)
    }
    fn not(&mut self) -> Result<Expr, String> {
        if self.word("not") {
            self.i += 1;
            return Ok(Expr::Not(Box::new(self.not()?)));
        }
        self.cmp()
    }
    fn cmp(&mut self) -> Result<Expr, String> {
        let l = self.sum()?;
        match self.t.get(self.i) {
            Some(Tok::Eq) => {
                self.i += 1;
                Ok(Expr::Eq(Box::new(l), Box::new(self.sum()?)))
            }
            Some(Tok::Ne) => {
                self.i += 1;
                Ok(Expr::Ne(Box::new(l), Box::new(self.sum()?)))
            }
            Some(Tok::Order(op)) => {
                let op = *op;
                self.i += 1;
                Ok(Expr::Order(Box::new(l), Box::new(self.sum()?), op))
            }
            Some(Tok::Word(w)) if w == "in" => {
                self.i += 1;
                Ok(Expr::In(Box::new(l), Box::new(self.sum()?)))
            }
            Some(Tok::Word(w)) if w == "not" && self.t.get(self.i + 1) == Some(&Tok::Word("in".into())) => {
                // `x not in y` is `not (x in y)`, with the same types and errors.
                self.i += 2;
                let r = self.sum()?;
                Ok(Expr::Not(Box::new(Expr::In(Box::new(l), Box::new(r)))))
            }
            _ => Ok(l),
        }
    }
    /// `a + b + c`: left-associative, tighter than comparisons and `in`.
    fn sum(&mut self) -> Result<Expr, String> {
        let mut l = self.atom()?;
        while self.t.get(self.i) == Some(&Tok::Plus) {
            self.i += 1;
            l = Expr::Concat(Box::new(l), Box::new(self.atom()?));
        }
        Ok(l)
    }
    fn atom(&mut self) -> Result<Expr, String> {
        let t = self.t.get(self.i).cloned().ok_or("expression ends early")?;
        self.i += 1;
        Ok(match t {
            Tok::Str(s) => Expr::Lit(Value::String(s)),
            Tok::Num(n) => Expr::Lit(n),
            Tok::Word(w) => match w.as_str() {
                "true" => Expr::Lit(Value::Bool(true)),
                "false" => Expr::Lit(Value::Bool(false)),
                "null" => Expr::Lit(Value::Null),
                "and" | "or" | "not" | "in" => return Err(format!("misplaced `{w}`")),
                "all" | "any" if self.t.get(self.i) == Some(&Tok::Open) => {
                    if self.quant_depth >= MAX_QUANT_DEPTH {
                        return Err(format!(
                            "quantifiers (`all`/`any`) may nest at most {MAX_QUANT_DEPTH} levels deep"
                        ));
                    }
                    let kind = if w == "all" { QuantKind::All } else { QuantKind::Any };
                    self.i += 1;
                    let var = match self.t.get(self.i) {
                        Some(Tok::Word(name)) if !name.contains('.') => {
                            let n = name.clone();
                            self.i += 1;
                            n
                        }
                        _ => return Err(format!("`{w}` expects `{w}(var in list: condition)`")),
                    };
                    if matches!(
                        var.as_str(),
                        "inputs" | "steps" | "output" | "true" | "false" | "null" | "and" | "or" | "not" | "in"
                    ) {
                        return Err(format!("`{w}` variable `{var}` is a reserved name"));
                    }
                    if !self.word("in") {
                        return Err(format!(
                            "`{w}` expects `in` after `{var}` (write `{w}({var} in list: condition)`)"
                        ));
                    }
                    self.i += 1;
                    self.quant_depth += 1;
                    let res = (|| -> Result<Expr, String> {
                        let list = self.or()?;
                        if self.t.get(self.i) != Some(&Tok::Colon) {
                            return Err(format!(
                                "`{w}` expects `:` before the condition (write `{w}({var} in list: condition)`)"
                            ));
                        }
                        self.i += 1;
                        let pred = self.or()?;
                        if self.t.get(self.i) != Some(&Tok::Close) {
                            return Err(format!("missing `)` after `{w}` expression"));
                        }
                        self.i += 1;
                        Ok(Expr::Quant(kind, var, Box::new(list), Box::new(pred)))
                    })();
                    self.quant_depth -= 1;
                    res?
                }
                _ if self.t.get(self.i) == Some(&Tok::Open) => {
                    let f = Func::named(&w).ok_or_else(|| {
                        let hint = match w.as_str() {
                            "len" | "length" | "size" => Some("count"),
                            _ => summonr_proto::util::did_you_mean(&w, FUNCTION_NAMES.into_iter()),
                        }
                        .map(|f| format!("; did you mean `{f}`?"))
                        .unwrap_or_default();
                        format!("unknown function `{w}`; expressions offer {FUNCTIONS}{hint}")
                    })?;
                    self.i += 1;
                    let mut args = Vec::new();
                    if self.t.get(self.i) != Some(&Tok::Close) {
                        loop {
                            args.push(self.or()?);
                            match self.t.get(self.i) {
                                Some(Tok::Comma) => self.i += 1,
                                Some(Tok::Close) => break,
                                _ => return Err(format!("missing `)` after the arguments of `{w}`")),
                            }
                        }
                    }
                    self.i += 1;
                    if args.len() != f.arity() {
                        let n = f.arity();
                        return Err(format!("`{w}` takes {n} argument{}, given {}", if n == 1 { "" } else { "s" }, args.len()));
                    }
                    Expr::Call(f, args)
                }
                _ => Expr::Ref(w.split('.').map(String::from).collect()),
            },
            Tok::Open => {
                let e = self.or()?;
                if self.t.get(self.i) != Some(&Tok::Close) {
                    return Err("missing `)`".into());
                }
                self.i += 1;
                e
            }
            Tok::LBracket => {
                let mut items = Vec::new();
                if self.t.get(self.i) != Some(&Tok::RBracket) {
                    loop {
                        items.push(self.or()?);
                        match self.t.get(self.i) {
                            Some(Tok::Comma) => self.i += 1,
                            Some(Tok::RBracket) => break,
                            _ => return Err("missing `]` after the elements of a list".into()),
                        }
                    }
                }
                self.i += 1;
                Expr::List(items)
            }
            Tok::Plus => return Err("`+` needs a string on each side".into()),
            other => return Err(format!("unexpected {other:?}")),
        })
    }
}

pub fn parse_expr(src: &str) -> Result<Expr, String> {
    if src.len() > 4096 {
        return Err("expression exceeds 4096 bytes".into());
    }
    let tokens = lex(src)?;
    if tokens.len() > 256 {
        return Err("expression exceeds 256 tokens".into());
    }
    let mut p = P { t: tokens, i: 0, quant_depth: 0 };
    let e = p.or()?;
    if p.i != p.t.len() {
        return Err(format!("unexpected trailing text in `{src}`"));
    }
    Ok(e)
}

pub fn expr_refs(e: &Expr, out: &mut Vec<Vec<String>>) {
    match e {
        Expr::Lit(_) => {}
        Expr::Ref(p) => out.push(p.clone()),
        Expr::Not(a) => expr_refs(a, out),
        Expr::Call(_, args) | Expr::List(args) => args.iter().for_each(|a| expr_refs(a, out)),
        Expr::And(a, b)
        | Expr::Or(a, b)
        | Expr::Eq(a, b)
        | Expr::Ne(a, b)
        | Expr::In(a, b)
        | Expr::Concat(a, b)
        | Expr::Order(a, b, _) => {
            expr_refs(a, out);
            expr_refs(b, out);
        }
        Expr::Quant(_, var, list, pred) => {
            expr_refs(list, out);
            let mut inner = Vec::new();
            expr_refs(pred, &mut inner);
            for p in inner {
                if p.first().map(String::as_str) != Some(var.as_str()) {
                    out.push(p);
                }
            }
        }
    }
}

pub trait Env {
    fn lookup(&self, path: &[String]) -> Result<Value, String>;
}

fn as_bool(v: Value, what: &str) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(b),
        other => Err(format!("{what} must be true or false, found {other}")),
    }
}

/// A size never smaller than `v`'s encoded JSON text bytes (escapes only add).
pub(crate) fn encoded_size_floor(v: &Value) -> usize {
    match v {
        Value::Null => 4,
        Value::Bool(_) => 5,
        Value::Number(n) => n.to_string().len(),
        Value::String(s) => s.len().saturating_add(2),
        Value::Array(a) => a
            .iter()
            .fold(2 + a.len().saturating_sub(1), |acc, x| acc.saturating_add(encoded_size_floor(x))),
        Value::Object(m) => m.iter().fold(2 + m.len().saturating_sub(1), |acc, (k, x)| {
            acc.saturating_add(k.len() + 3).saturating_add(encoded_size_floor(x))
        }),
    }
}

fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

/// Evaluate with the default `limits.data_bytes` cap on text built by `+`.
pub fn eval(e: &Expr, env: &dyn Env) -> Result<Value, String> {
    eval_with_limit(e, env, summonr_proto::config::DEFAULT_DATA_BYTES)
}

/// Evaluate an expression. Text built with `+` may not exceed `limit` bytes
/// (the owner's `limits.data_bytes`), like `data.join`.
pub fn eval_with_limit(e: &Expr, env: &dyn Env, limit: usize) -> Result<Value, String> {
    let mut quant_budget = MAX_QUANT_ITERS;
    eval_inner(e, env, limit, &mut quant_budget)
}

fn eval_inner(
    e: &Expr,
    env: &dyn Env,
    limit: usize,
    quant_budget: &mut usize,
) -> Result<Value, String> {
    Ok(match e {
        Expr::Lit(v) => v.clone(),
        Expr::Ref(p) => env.lookup(p)?,
        Expr::Not(a) => Value::Bool(!as_bool(
            eval_inner(a, env, limit, quant_budget)?,
            "operand of `not`",
        )?),
        Expr::Call(f, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval_inner(a, env, limit, quant_budget)?);
            }
            f.apply(&vals, args)?
        }
        Expr::List(items) => {
            // Checked element by element, so a list of large values is refused
            // before it is built, not after.
            let mut out = Vec::with_capacity(items.len());
            let mut size = 2usize;
            for item in items {
                let v = eval_inner(item, env, limit, quant_budget)?;
                size = size.saturating_add(encoded_size_floor(&v) + 1);
                if size > limit {
                    return Err(crate::stdlib::data_limit_error("list built with `[...]`", size, limit));
                }
                out.push(v);
            }
            Value::Array(out)
        }
        Expr::In(a, b) => {
            let needle = eval_inner(a, env, limit, quant_budget)?;
            let hay = eval_inner(b, env, limit, quant_budget)?;
            match (&needle, &hay) {
                (_, Value::Array(items)) => Value::Bool(items.iter().any(|x| values_equal(&needle, x))),
                (Value::String(n), Value::String(h)) => Value::Bool(h.contains(n.as_str())),
                (_, Value::String(_)) => {
                    return Err(format!(
                        "`in` on a string needs a string on the left; `{}` is {}",
                        show(a),
                        kind_of(&needle)
                    ))
                }
                _ => {
                    return Err(format!(
                        "`in` needs a list or a string on the right; `{}` is {}",
                        show(b),
                        kind_of(&hay)
                    ))
                }
            }
        }
        Expr::Concat(a, b) => {
            let l = eval_inner(a, env, limit, quant_budget)?;
            let r = eval_inner(b, env, limit, quant_budget)?;
            match (&l, &r) {
                (Value::String(l), Value::String(r)) => {
                    let len = l.len().saturating_add(r.len());
                    // The encoded JSON is at least the text plus its quotes.
                    if len.saturating_add(2) > limit {
                        return Err(crate::stdlib::data_limit_error(
                            "text built with `+`",
                            len.saturating_add(2),
                            limit,
                        ));
                    }
                    Value::String(format!("{l}{r}"))
                }
                (Value::Number(_), _) | (_, Value::Number(_)) => {
                    return Err(format!("`+` joins strings only; {NO_ARITHMETIC}"))
                }
                _ => {
                    let (bad, v) = if l.is_string() { (b, &r) } else { (a, &l) };
                    return Err(format!(
                        "`+` joins strings only; `{}` is {}",
                        show(bad),
                        kind_of(v)
                    ));
                }
            }
        }
        Expr::And(a, b) => Value::Bool(
            as_bool(eval_inner(a, env, limit, quant_budget)?, "operand of `and`")?
                && as_bool(eval_inner(b, env, limit, quant_budget)?, "operand of `and`")?,
        ),
        Expr::Or(a, b) => Value::Bool(
            as_bool(eval_inner(a, env, limit, quant_budget)?, "operand of `or`")?
                || as_bool(eval_inner(b, env, limit, quant_budget)?, "operand of `or`")?,
        ),
        Expr::Eq(a, b) => {
            let l = eval_inner(a, env, limit, quant_budget)?;
            let r = eval_inner(b, env, limit, quant_budget)?;
            Value::Bool(values_equal(&l, &r))
        }
        Expr::Ne(a, b) => {
            let l = eval_inner(a, env, limit, quant_budget)?;
            let r = eval_inner(b, env, limit, quant_budget)?;
            Value::Bool(!values_equal(&l, &r))
        }
        Expr::Order(a, b, op) => {
            let a = eval_inner(a, env, limit, quant_budget)?;
            let b = eval_inner(b, env, limit, quant_budget)?;
            let order = compare_values(&a, &b)?;
            Value::Bool(match op {
                Compare::Lt => order.is_lt(),
                Compare::Le => !order.is_gt(),
                Compare::Gt => order.is_gt(),
                Compare::Ge => !order.is_lt(),
            })
        }
        Expr::Quant(kind, var, list_expr, pred_expr) => {
            let list_val = eval_inner(list_expr, env, limit, quant_budget)?;
            let Value::Array(items) = list_val else {
                return Err(format!(
                    "`{}` needs a list; `{}` is {}",
                    kind.name(),
                    show(list_expr),
                    kind_of(&list_val)
                ));
            };
            struct BoundEnv<'a> {
                var: &'a str,
                val: &'a Value,
                inner: &'a dyn Env,
            }
            impl Env for BoundEnv<'_> {
                fn lookup(&self, path: &[String]) -> Result<Value, String> {
                    if path.first().map(String::as_str) == Some(self.var) {
                        descend(self.val.clone(), &path[1..], path)
                    } else {
                        self.inner.lookup(path)
                    }
                }
            }
            for item in &items {
                if *quant_budget == 0 {
                    return Err(format!(
                        "quantifier evaluation exceeded {MAX_QUANT_ITERS} iterations"
                    ));
                }
                *quant_budget -= 1;
                let bound = BoundEnv { var, val: item, inner: env };
                let ok = as_bool(
                    eval_inner(pred_expr, &bound, limit, quant_budget)?,
                    kind.name(),
                )?;
                match (kind, ok) {
                    (QuantKind::All, false) => return Ok(Value::Bool(false)),
                    (QuantKind::Any, true) => return Ok(Value::Bool(true)),
                    _ => {}
                }
            }
            Value::Bool(matches!(kind, QuantKind::All))
        }
    })
}

fn number_as_i128(n: &serde_json::Number) -> Option<i128> {
    n.as_i64()
        .map(i128::from)
        .or_else(|| n.as_u64().map(i128::from))
}

fn compare_int_f64(i: i128, f: f64) -> Option<std::cmp::Ordering> {
    if f.is_nan() {
        return None;
    }
    if f >= (1u128 << 127) as f64 {
        return Some(std::cmp::Ordering::Less);
    }
    if f < i128::MIN as f64 {
        return Some(std::cmp::Ordering::Greater);
    }
    let trunc = f.trunc();
    let fi = trunc as i128;
    Some(match i.cmp(&fi) {
        std::cmp::Ordering::Equal => trunc.partial_cmp(&f)?,
        ord => ord,
    })
}

fn compare_numbers(x: &serde_json::Number, y: &serde_json::Number) -> Option<std::cmp::Ordering> {
    match (number_as_i128(x), number_as_i128(y)) {
        (Some(xi), Some(yi)) => Some(xi.cmp(&yi)),
        (Some(xi), None) => compare_int_f64(xi, y.as_f64()?),
        (None, Some(yi)) => compare_int_f64(yi, x.as_f64()?).map(std::cmp::Ordering::reverse),
        (None, None) => x.as_f64()?.partial_cmp(&y.as_f64()?),
    }
}

pub fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            compare_numbers(x, y) == Some(std::cmp::Ordering::Equal)
        }
        _ => a == b,
    }
}

pub fn compare_values(a: &Value, b: &Value) -> Result<std::cmp::Ordering, String> {
    match (a, b) {
        (Value::String(a), Value::String(b)) => Ok(a.cmp(b)),
        (Value::Number(a), Value::Number(b)) => {
            compare_numbers(a, b).ok_or_else(|| "unordered numbers".into())
        }
        _ => Err("ordering requires two numbers or two strings; no implicit conversion".into()),
    }
}

pub fn eval_condition(src: &str, env: &dyn Env) -> Result<bool, String> {
    eval_condition_with_limit(src, env, summonr_proto::config::DEFAULT_DATA_BYTES)
}

pub fn eval_condition_with_limit(src: &str, env: &dyn Env, limit: usize) -> Result<bool, String> {
    as_bool(eval_with_limit(&parse_expr(src)?, env, limit)?, "a condition")
}

/// Expression source for `e`, as an agent would write it, for error messages.
pub fn show(e: &Expr) -> String {
    // Binding strength: a child that binds looser than its place is parenthesised.
    fn level(e: &Expr) -> u8 {
        match e {
            Expr::Or(..) => 0,
            Expr::And(..) => 1,
            Expr::Not(..) => 2,
            Expr::Eq(..) | Expr::Ne(..) | Expr::Order(..) | Expr::In(..) => 3,
            Expr::Concat(..) => 4,
            Expr::Lit(_) | Expr::Ref(_) | Expr::Call(..) | Expr::List(_) | Expr::Quant(..) => 5,
        }
    }
    fn at(e: &Expr, min: u8) -> String {
        if level(e) < min {
            format!("({})", show(e))
        } else {
            show(e)
        }
    }
    let list = |xs: &[Expr]| xs.iter().map(show).collect::<Vec<_>>().join(", ");
    match e {
        Expr::Lit(Value::String(s)) if !s.contains('"') => format!("\"{s}\""),
        Expr::Lit(Value::String(s)) => format!("'{s}'"),
        Expr::Lit(v) => v.to_string(),
        Expr::Ref(p) => p.join("."),
        Expr::Not(a) => format!("not {}", at(a, 2)),
        Expr::And(a, b) => format!("{} and {}", at(a, 1), at(b, 2)),
        Expr::Or(a, b) => format!("{} or {}", at(a, 0), at(b, 1)),
        Expr::Eq(a, b) => format!("{} == {}", at(a, 4), at(b, 4)),
        Expr::Ne(a, b) => format!("{} != {}", at(a, 4), at(b, 4)),
        Expr::In(a, b) => format!("{} in {}", at(a, 4), at(b, 4)),
        Expr::Order(a, b, op) => {
            let op = match op {
                Compare::Lt => "<",
                Compare::Le => "<=",
                Compare::Gt => ">",
                Compare::Ge => ">=",
            };
            format!("{} {op} {}", at(a, 4), at(b, 4))
        }
        Expr::Concat(a, b) => format!("{} + {}", at(a, 4), at(b, 5)),
        Expr::Call(f, args) => format!("{}({})", f.name(), list(args)),
        Expr::List(items) => format!("[{}]", list(items)),
        Expr::Quant(kind, var, list_expr, pred_expr) => {
            format!("{}({var} in {}: {})", kind.name(), show(list_expr), show(pred_expr))
        }
    }
}

/// Walk a value by path. Reading a field or index into null, a missing key in
/// an object, or an out-of-range index is an error. (Skipped steps are handled
/// by `Scope::lookup` before descending.)
pub fn descend(mut v: Value, path: &[String], full: &[String]) -> Result<Value, String> {
    for seg in path {
        v = match v {
            Value::Null => {
                return Err(format!(
                    "`{}`: cannot read `{seg}` from null; check for null first or use `data.get` with a default",
                    full.join(".")
                ))
            }
            Value::Object(mut m) => m
                .remove(seg)
                .ok_or_else(|| format!("`{}` has no field `{seg}`", full.join(".")))?,
            Value::Array(mut a) => {
                let i: usize = seg
                    .parse()
                    .map_err(|_| format!("`{}`: `{seg}` is not a list index", full.join(".")))?;
                if i >= a.len() {
                    return Err(format!("`{}`: index {i} is out of range", full.join(".")));
                }
                a.swap_remove(i)
            }
            _ => {
                return Err(format!(
                    "`{}`: cannot look inside a plain value at `{seg}`",
                    full.join(".")
                ))
            }
        };
    }
    Ok(v)
}

/// Parse and validate a `lot.draw` `distinct_by` expression (must reference only `item` or `index`).
pub fn validate_distinct_by(expr_src: &str) -> Result<Expr, String> {
    if expr_src.contains("${") {
        return Err(
            "`distinct_by` cannot contain `${...}`: write an expression over `item` (for example `item.family`)"
                .into(),
        );
    }
    let expr = parse_expr(expr_src)?;
    let mut refs = Vec::new();
    expr_refs(&expr, &mut refs);
    for path in &refs {
        if !matches!(path.first().map(String::as_str), Some("item" | "index")) {
            return Err(format!(
                "`distinct_by` references `{}`; only `item` and `index` are in scope",
                path.join(".")
            ));
        }
    }
    Ok(expr)
}

#[cfg(test)]
mod quant_bound_tests {
    use super::*;

    struct MapEnv(serde_json::Map<String, Value>);
    impl Env for MapEnv {
        fn lookup(&self, path: &[String]) -> Result<Value, String> {
            let first = path.first().ok_or_else(|| "empty path".to_string())?;
            let root = self
                .0
                .get(first)
                .cloned()
                .ok_or_else(|| format!("unknown `{first}`"))?;
            descend(root, &path[1..], path)
        }
    }

    #[test]
    fn quantifier_nesting_depth_is_capped() {
        let ok3 = parse_expr("all(a in [1]: all(b in [1]: all(c in [1]: a == c)))");
        assert!(ok3.is_ok(), "{ok3:?}");
        let bad4 = parse_expr(
            "all(a in [1]: all(b in [1]: all(c in [1]: all(d in [1]: a == d))))",
        );
        let err = bad4.unwrap_err();
        assert!(err.contains("nest at most 3 levels deep"), "{err}");
    }

    #[test]
    fn quantifier_iteration_budget_prevents_blowup() {
        let expr = parse_expr("all(a in xs: all(b in xs: all(c in xs: a >= 0)))").unwrap();
        let mut m = serde_json::Map::new();
        m.insert(
            "xs".into(),
            Value::Array((0..25).map(Value::from).collect()),
        );
        let env = MapEnv(m);
        let err = eval(&expr, &env).unwrap_err();
        assert!(err.contains("10000 iterations"), "{err}");
    }
}
