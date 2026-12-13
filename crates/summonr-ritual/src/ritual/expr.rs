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
    /// `is_unknown(c)`: whether condition `c` is neither true nor false.
    IsUnknown,
    /// `if_unknown(c, fallback)`: `c` when it is decided, else `fallback`.
    IfUnknown,
}

const FUNCTIONS: &str = "lower, upper, trim, contains, starts_with, ends_with, count, is_unknown and if_unknown";
const FUNCTION_NAMES: [&str; 9] =
    ["lower", "upper", "trim", "contains", "starts_with", "ends_with", "count", "is_unknown", "if_unknown"];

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
            "is_unknown" => Func::IsUnknown,
            "if_unknown" => Func::IfUnknown,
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
            Func::IsUnknown => "is_unknown",
            Func::IfUnknown => "if_unknown",
        }
    }
    pub fn arity(self) -> usize {
        match self {
            Func::Lower | Func::Upper | Func::Trim | Func::Count | Func::IsUnknown => 1,
            Func::Contains | Func::StartsWith | Func::EndsWith | Func::IfUnknown => 2,
        }
    }
    /// True when the function returns a boolean, false when a string or
    /// (for `count`) an integer.
    pub fn returns_bool(self) -> bool {
        self.arity() == 2 || self == Func::IsUnknown
    }
    fn apply(self, args: &[Value], src: &[Expr], limit: usize) -> Result<Value, String> {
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
            Func::Lower => {
                let mut out = String::with_capacity(s[0].len().min(limit));
                for ch in s[0].chars() {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                        let size = out.len().saturating_add(2);
                        if size > limit {
                            return Err(crate::stdlib::data_limit_error("`lower` result", size, limit));
                        }
                    }
                }
                Value::String(out)
            }
            Func::Upper => {
                let mut out = String::with_capacity(s[0].len().min(limit));
                for ch in s[0].chars() {
                    for uc in ch.to_uppercase() {
                        out.push(uc);
                        let size = out.len().saturating_add(2);
                        if size > limit {
                            return Err(crate::stdlib::data_limit_error("`upper` result", size, limit));
                        }
                    }
                }
                Value::String(out)
            }
            Func::Trim => Value::String(s[0].trim().to_string()),
            Func::Contains => Value::Bool(s[0].contains(s[1])),
            Func::StartsWith => Value::Bool(s[0].starts_with(s[1])),
            Func::EndsWith => Value::Bool(s[0].ends_with(s[1])),
            Func::Count => unreachable!("handled above"),
            Func::IsUnknown | Func::IfUnknown => unreachable!("evaluated in three values"),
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
                    Some(&'\\') => {
                        i += 1;
                        match chars.get(i) {
                            Some(&'\\') => s.push('\\'),
                            Some(&'"') => s.push('"'),
                            Some(&'\'') => s.push('\''),
                            Some(&'n') => s.push('\n'),
                            Some(&'r') => s.push('\r'),
                            Some(&'t') => s.push('\t'),
                            Some(&other) => {
                                s.push('\\');
                                s.push(other);
                            }
                            None => return Err(format!("unterminated string in `{src}`")),
                        }
                    }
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
        } else if c == '?' {
            return Err(
                "`?` ternary expressions are not supported; use `data.switch` to pick a value across conditions"
                    .into(),
            );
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

/// The references a condition can be `unknown` through: every reference
/// except those under `is_unknown(..)` and the first argument of
/// `if_unknown(.., fallback)`, which give a plain boolean.
pub fn expr_refs_outside_unknown(e: &Expr, out: &mut Vec<Vec<String>>) {
    match e {
        Expr::Lit(_) | Expr::Call(Func::IsUnknown, _) => {}
        Expr::Ref(p) => out.push(p.clone()),
        Expr::Not(a) => expr_refs_outside_unknown(a, out),
        Expr::Call(Func::IfUnknown, args) => expr_refs_outside_unknown(&args[1], out),
        Expr::Call(_, args) | Expr::List(args) => args.iter().for_each(|a| expr_refs_outside_unknown(a, out)),
        Expr::And(a, b)
        | Expr::Or(a, b)
        | Expr::Eq(a, b)
        | Expr::Ne(a, b)
        | Expr::In(a, b)
        | Expr::Concat(a, b)
        | Expr::Order(a, b, _) => {
            expr_refs_outside_unknown(a, out);
            expr_refs_outside_unknown(b, out);
        }
        Expr::Quant(_, var, list, pred) => {
            expr_refs_outside_unknown(list, out);
            let mut inner = Vec::new();
            expr_refs_outside_unknown(pred, &mut inner);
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
    /// Whether `path` reads output that an abstention withheld. A condition
    /// that reads it is `unknown`; anything else must not read it at all.
    fn withheld(&self, _path: &[String]) -> bool {
        false
    }
    /// How many bytes one rendering against this environment may hold
    /// beyond the largest single value it refers to. A run answers with
    /// the owner's `limits.data_bytes`; offline it is the default.
    fn render_allowance(&self) -> usize {
        super::template::TEMPLATE_REPEAT_BYTES
    }
}

fn as_bool(v: Value, what: &str) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(b),
        other => Err(format!("{what} must be true or false, found {other}")),
    }
}

fn check_bool_expr(e: &Expr, what: &str) -> Result<(), String> {
    match e {
        Expr::Lit(Value::Bool(_))
        | Expr::Ref(_)
        | Expr::Not(_)
        | Expr::And(_, _)
        | Expr::Or(_, _)
        | Expr::Eq(_, _)
        | Expr::Ne(_, _)
        | Expr::Order(_, _, _)
        | Expr::In(_, _)
        | Expr::Quant(_, _, _, _) => Ok(()),
        Expr::Call(f, _) if f.returns_bool() => Ok(()),
        Expr::Call(f, _) => Err(format!(
            "{what} must be true or false, found `{}`",
            f.name()
        )),
        Expr::Lit(other) => Err(format!("{what} must be true or false, found {other}")),
        Expr::List(_) => Err(format!("{what} must be true or false, found a list")),
        Expr::Concat(_, _) => Err(format!("{what} must be true or false, found a string")),
    }
}

/// A size never smaller than `v`'s encoded JSON text bytes (escapes only add).
/// Iterative traversal avoids stack overflow on deeply nested JSON values.
pub(crate) fn encoded_size_floor(v: &Value) -> usize {
    let mut total: usize = 0;
    let mut stack = vec![v];
    while let Some(cur) = stack.pop() {
        match cur {
            Value::Null => total = total.saturating_add(4),
            Value::Bool(_) => total = total.saturating_add(5),
            Value::Number(n) => total = total.saturating_add(n.to_string().len()),
            Value::String(s) => total = total.saturating_add(s.len().saturating_add(2)),
            Value::Array(a) => {
                total = total.saturating_add(2 + a.len().saturating_sub(1));
                for x in a {
                    stack.push(x);
                }
            }
            Value::Object(m) => {
                total = total.saturating_add(2 + m.len().saturating_sub(1));
                for (k, x) in m {
                    total = total.saturating_add(k.len().saturating_add(3));
                    stack.push(x);
                }
            }
        }
    }
    total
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
/// (the owner's `limits.data_bytes`), like `data.join`. A reference to
/// withheld output is an error here; only a condition can be `unknown`.
pub fn eval_with_limit(e: &Expr, env: &dyn Env, limit: usize) -> Result<Value, String> {
    let mut quant_budget = MAX_QUANT_ITERS;
    eval3(e, env, limit, false, &mut quant_budget)?
        .ok_or_else(|| format!("`{}` is unknown here; only a condition can be", show(e)))
}

/// What a condition came to. `Unknown` when it read output that an
/// abstention withheld and Strong Kleene logic could not decide it anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
    True,
    False,
    Unknown,
}

impl Truth {
    pub fn as_str(self) -> &'static str {
        match self {
            Truth::True => "true",
            Truth::False => "false",
            Truth::Unknown => "unknown",
        }
    }
}

/// Evaluate a condition in three values.
pub fn eval_truth(e: &Expr, env: &dyn Env, limit: usize) -> Result<Truth, String> {
    let mut quant_budget = MAX_QUANT_ITERS;
    Ok(match eval3(e, env, limit, true, &mut quant_budget)? {
        None => Truth::Unknown,
        Some(v) => {
            if as_bool(v, "a condition")? {
                Truth::True
            } else {
                Truth::False
            }
        }
    })
}

/// Strong Kleene evaluation: `None` is `unknown`. With `three` unset a
/// withheld reference is the lookup's error instead, except under
/// `is_unknown` and `if_unknown`, whose first argument is always a condition.
fn eval3(
    e: &Expr,
    env: &dyn Env,
    limit: usize,
    three: bool,
    quant_budget: &mut usize,
) -> Result<Option<Value>, String> {
    // A known operand, or the whole expression is unknown.
    macro_rules! known {
        ($x:expr) => {
            match eval3($x, env, limit, three, quant_budget)? {
                Some(v) => v,
                None => return Ok(None),
            }
        };
    }
    macro_rules! tri {
        ($x:expr, $what:expr) => {
            eval3($x, env, limit, three, quant_budget)?
                .map(|v| as_bool(v, $what))
                .transpose()?
        };
    }
    Ok(Some(match e {
        Expr::Lit(v) => v.clone(),
        Expr::Ref(p) => {
            if three && env.withheld(p) {
                return Ok(None);
            }
            env.lookup(p)?
        }
        Expr::Not(a) => Value::Bool(!as_bool(known!(a), "operand of `not`")?),
        Expr::Call(Func::IsUnknown, args) => {
            check_bool_expr(&args[0], "argument of `is_unknown`")?;
            Value::Bool(
                eval3(&args[0], env, limit, true, quant_budget)?
                    .map(|v| as_bool(v, "argument of `is_unknown`"))
                    .transpose()?
                    .is_none(),
            )
        }
        Expr::Call(Func::IfUnknown, args) => {
            check_bool_expr(&args[0], "argument 1 of `if_unknown`")?;
            check_bool_expr(&args[1], "argument 2 of `if_unknown`")?;
            match eval3(&args[0], env, limit, true, quant_budget)? {
                Some(v) => Value::Bool(as_bool(v, "argument 1 of `if_unknown`")?),
                None => Value::Bool(as_bool(known!(&args[1]), "argument 2 of `if_unknown`")?),
            }
        }
        Expr::Call(f, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(known!(a));
            }
            f.apply(&vals, args, limit)?
        }
        Expr::List(items) => {
            // Checked element by element, so a list of large values is refused
            // before it is built, not after.
            let mut out = Vec::with_capacity(items.len());
            let mut size = 2usize;
            for item in items {
                let v = known!(item);
                size = size.saturating_add(encoded_size_floor(&v) + 1);
                if size > limit {
                    return Err(crate::stdlib::data_limit_error("list built with `[...]`", size, limit));
                }
                out.push(v);
            }
            Value::Array(out)
        }
        Expr::In(a, b) => {
            let (needle, hay) = (known!(a), known!(b));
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
            let (l, r) = (known!(a), known!(b));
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
        // `false and unknown` is false and `true or unknown` is true, on
        // either side; a decided left operand still short-circuits.
        Expr::And(a, b) => match tri!(a, "operand of `and`") {
            Some(false) => Value::Bool(false),
            left => match (left, tri!(b, "operand of `and`")) {
                (_, Some(false)) => Value::Bool(false),
                (Some(_), Some(_)) => Value::Bool(true),
                _ => return Ok(None),
            },
        },
        Expr::Or(a, b) => match tri!(a, "operand of `or`") {
            Some(true) => Value::Bool(true),
            left => match (left, tri!(b, "operand of `or`")) {
                (_, Some(true)) => Value::Bool(true),
                (Some(_), Some(_)) => Value::Bool(false),
                _ => return Ok(None),
            },
        },
        Expr::Eq(a, b) => Value::Bool(values_equal(&known!(a), &known!(b))),
        Expr::Ne(a, b) => Value::Bool(!values_equal(&known!(a), &known!(b))),
        Expr::Order(a, b, op) => {
            let (a, b) = (known!(a), known!(b));
            let order = compare_values(&a, &b)?;
            Value::Bool(match op {
                Compare::Lt => order.is_lt(),
                Compare::Le => !order.is_gt(),
                Compare::Gt => order.is_gt(),
                Compare::Ge => !order.is_lt(),
            })
        }
        Expr::Quant(kind, var, list_expr, pred_expr) => {
            let list_val = known!(list_expr);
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
                        descend(self.val, &path[1..], path)
                    } else {
                        self.inner.lookup(path)
                    }
                }
                fn withheld(&self, path: &[String]) -> bool {
                    if path.first().map(String::as_str) == Some(self.var) {
                        false
                    } else {
                        self.inner.withheld(path)
                    }
                }
            }
            let mut saw_unknown = false;
            for item in &items {
                if *quant_budget == 0 {
                    return Err(format!(
                        "quantifier evaluation exceeded {MAX_QUANT_ITERS} iterations"
                    ));
                }
                *quant_budget -= 1;
                let bound = BoundEnv { var, val: item, inner: env };
                let ok = eval3(pred_expr, &bound, limit, three, quant_budget)?
                    .map(|v| as_bool(v, kind.name()))
                    .transpose()?;
                match (kind, ok) {
                    (QuantKind::All, Some(false)) => return Ok(Some(Value::Bool(false))),
                    (QuantKind::Any, Some(true)) => return Ok(Some(Value::Bool(true))),
                    (_, None) => saw_unknown = true,
                    _ => {}
                }
            }
            if saw_unknown {
                return Ok(None);
            }
            Value::Bool(matches!(kind, QuantKind::All))
        }
    }))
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

/// A condition from source, in three values.
pub fn eval_truth_src(src: &str, env: &dyn Env, limit: usize) -> Result<Truth, String> {
    eval_truth(&parse_expr(src)?, env, limit)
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
        Expr::Lit(Value::String(s))
            if !s.contains('"')
                && !s.contains('\\')
                && !s.contains('\n')
                && !s.contains('\r')
                && !s.contains('\t') =>
        {
            format!("\"{s}\"")
        }
        Expr::Lit(Value::String(s))
            if !s.contains('\'')
                && !s.contains('\\')
                && !s.contains('\n')
                && !s.contains('\r')
                && !s.contains('\t') =>
        {
            format!("'{s}'")
        }
        Expr::Lit(Value::String(s)) => {
            let mut out = String::with_capacity(s.len() + 2);
            out.push('"');
            for ch in s.chars() {
                match ch {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    other => out.push(other),
                }
            }
            out.push('"');
            out
        }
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
pub fn descend(root: &Value, path: &[String], full: &[String]) -> Result<Value, String> {
    // Walked by reference: only the part asked for is copied, however
    // large the value it is taken from.
    let mut v = root;
    for seg in path {
        v = match v {
            Value::Null => {
                return Err(format!(
                    "`{}`: cannot read `{seg}` from null; check for null first or use `data.get` with a default",
                    full.join(".")
                ))
            }
            Value::Object(m) => m
                .get(seg)
                .ok_or_else(|| format!("`{}` has no field `{seg}`", full.join(".")))?,
            Value::Array(a) => {
                let i: usize = seg
                    .parse()
                    .map_err(|_| format!("`{}`: `{seg}` is not a list index", full.join(".")))?;
                a.get(i)
                    .ok_or_else(|| format!("`{}`: index {i} is out of range", full.join(".")))?
            }
            _ => {
                return Err(format!(
                    "`{}`: cannot look inside a plain value at `{seg}`",
                    full.join(".")
                ))
            }
        };
    }
    Ok(v.clone())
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
mod truth_tests {
    use super::*;
    use serde_json::json;

    /// `w` is withheld; `t`, `f` and `s` are known.
    struct E;
    impl Env for E {
        fn lookup(&self, path: &[String]) -> Result<Value, String> {
            match path[0].as_str() {
                "t" => Ok(json!(true)),
                "f" => Ok(json!(false)),
                "s" => Ok(json!("x")),
                other => Err(format!("`{other}` is withheld")),
            }
        }
        fn withheld(&self, path: &[String]) -> bool {
            path[0] == "w"
        }
    }

    fn truth(src: &str) -> Truth {
        eval_truth(&parse_expr(src).unwrap(), &E, 1 << 20).unwrap()
    }

    #[test]
    fn strong_kleene_table() {
        use Truth::{False, True, Unknown};
        for (src, want) in [
            ("w == 'x'", Unknown),
            ("w != 'x'", Unknown),
            ("not (w == 'x')", Unknown),
            ("w in ['x']", Unknown),
            ("'x' in [s, w]", Unknown),
            ("contains(w, 'x')", Unknown),
            ("count(w) > 0", Unknown),
            ("w + 'a' == 'xa'", Unknown),
            ("f and w == 'x'", False),
            ("w == 'x' and f", False),
            ("t and w == 'x'", Unknown),
            ("w == 'x' and t", Unknown),
            ("t or w == 'x'", True),
            ("w == 'x' or t", True),
            ("f or w == 'x'", Unknown),
            ("w == 'x' or f", Unknown),
            ("w == 'x' or w != 'x'", Unknown),
            ("is_unknown(w == 'x')", True),
            ("is_unknown(s == 'x')", False),
            ("is_unknown(f and w == 'x')", False),
            ("not is_unknown(w == 'x')", False),
            ("if_unknown(w == 'x', false)", False),
            ("if_unknown(w == 'x', true)", True),
            ("if_unknown(s == 'x', false)", True),
            ("if_unknown(s == 'y', true)", False),
            ("s == 'x'", True),
        ] {
            assert_eq!(truth(src), want, "{src}");
        }
    }

    #[test]
    fn unknown_exists_only_in_conditions() {
        // Outside a condition a withheld reference is the lookup's error.
        let plain = eval_with_limit(&parse_expr("w == 'x'").unwrap(), &E, 1 << 20);
        assert!(plain.unwrap_err().contains("withheld"));
        // `is_unknown` and `if_unknown` give a plain boolean anywhere.
        assert_eq!(eval_with_limit(&parse_expr("is_unknown(w == 'x')").unwrap(), &E, 1 << 20).unwrap(), json!(true));
        assert_eq!(eval_with_limit(&parse_expr("if_unknown(w == 'x', false)").unwrap(), &E, 1 << 20).unwrap(), json!(false));
        // A real error is still an error, in either mode.
        assert!(eval_truth(&parse_expr("missing == 'x'").unwrap(), &E, 1 << 20).is_err());
        assert!(eval_truth(&parse_expr("s and t").unwrap(), &E, 1 << 20).is_err());
    }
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

    #[test]
    fn whet_r11_kills_expr_returns_bool_and_contains_list_mutants() {
        // Kills foil-summonr-f2dcbf96 (self.arity() == 2 || self == Func::IsUnknown -> != 2).
        assert!(!Func::Lower.returns_bool());
        assert!(!Func::Upper.returns_bool());
        assert!(!Func::Trim.returns_bool());
        assert!(!Func::Count.returns_bool());
        assert!(Func::IsUnknown.returns_bool());
        assert!(Func::Contains.returns_bool());
        assert!(Func::StartsWith.returns_bool());
        assert!(Func::EndsWith.returns_bool());

        // Kills foil-summonr-4801454e (Value::Array(_) if self == Func::Contains && i == 0 -> !=).
        let mut m = serde_json::Map::new();
        m.insert("xs".into(), serde_json::json!(["a", "b"]));
        let env = MapEnv(m);

        let err_contains = eval(&parse_expr("contains(xs, \"a\")").unwrap(), &env).unwrap_err();
        assert!(
            err_contains.contains("list") || err_contains.contains("any("),
            "contains on list must emit list-specific hint: {err_contains}"
        );
        let err_starts = eval(&parse_expr("starts_with(xs, \"a\")").unwrap(), &env).unwrap_err();
        assert!(
            err_starts.contains("argument 1 of `starts_with` must be a string"),
            "starts_with on list must emit generic string error: {err_starts}"
        );
    }

    #[test]
    fn bb_r17_0004_expr_unicode_limit_quotes_is_unknown_and_depth() {
        // 1. Upper/Lower Unicode expansion enforces limits.data_bytes.
        // U+0390 (ΐ, 2 UTF-8 bytes) uppercases to 6 UTF-8 bytes (3x expansion).
        let mut m = serde_json::Map::new();
        m.insert("s".into(), serde_json::json!("\u{0390}".repeat(10)));
        let env = MapEnv(m);
        let expr_up = parse_expr("upper(s)").unwrap();
        let err = eval_with_limit(&expr_up, &env, 32).unwrap_err();
        assert!(err.contains("limit") || err.contains("bytes"), "{err}");
        assert!(eval_with_limit(&expr_up, &env, 128).is_ok());

        // 2. lex/show round-trips mixed quotes, backslashes, and newlines.
        let tricky = "she said \"it's \\fine\nnow\"";
        let lit = Expr::Lit(Value::String(tricky.into()));
        let shown = show(&lit);
        let reparsed = parse_expr(&shown).expect("shown mixed-quote string must parse");
        assert_eq!(reparsed, lit);

        // 3. IsUnknown/IfUnknown reject statically non-boolean expressions even when referencing withheld values.
        struct WithheldEnv;
        impl Env for WithheldEnv {
            fn lookup(&self, path: &[String]) -> Result<Value, String> {
                if path == ["w"] {
                    Err("withheld".into())
                } else {
                    Ok(Value::String("hi".into()))
                }
            }
            fn withheld(&self, path: &[String]) -> bool {
                path == ["w"]
            }
        }
        assert!(eval_truth(&parse_expr("is_unknown(upper(w))").unwrap(), &WithheldEnv, 1024).is_err());
        assert!(eval_truth(&parse_expr("is_unknown(w + 'a')").unwrap(), &WithheldEnv, 1024).is_err());
        assert!(eval_truth(&parse_expr("if_unknown(count(w), false)").unwrap(), &WithheldEnv, 1024).is_err());
        assert!(eval_truth(&parse_expr("if_unknown(w == 'a', 'not-bool')").unwrap(), &WithheldEnv, 1024).is_err());

        // 4. encoded_size_floor handles deeply nested JSON iteratively without stack overflow.
        let mut deep = Value::Null;
        for _ in 0..5000 {
            deep = Value::Array(vec![deep]);
        }
        assert!(encoded_size_floor(&deep) >= 10000);
    }

    #[test]
    fn whet_r35_lower_and_upper_exact_limit_boundary() {
        // Kills foil-summonr-8553fc80 (L141: `if size > limit` -> `>=` in Func::Lower)
        // and foil-summonr-1173a411 (L154: `if size > limit` -> `>=` in Func::Upper).
        let mut m = serde_json::Map::new();
        m.insert("s".into(), serde_json::json!("AbCd")); // len 4 -> size = 4 + 2 = 6
        let env = MapEnv(m);

        let expr_low = parse_expr("lower(s)").unwrap();
        assert_eq!(
            eval_with_limit(&expr_low, &env, 6).unwrap(),
            serde_json::json!("abcd")
        );
        let err_low = eval_with_limit(&expr_low, &env, 5).unwrap_err();
        assert!(err_low.contains("limit") || err_low.contains("bytes"), "{err_low}");

        let expr_up = parse_expr("upper(s)").unwrap();
        assert_eq!(
            eval_with_limit(&expr_up, &env, 6).unwrap(),
            serde_json::json!("ABCD")
        );
        let err_up = eval_with_limit(&expr_up, &env, 5).unwrap_err();
        assert!(err_up.contains("limit") || err_up.contains("bytes"), "{err_up}");
    }
}
