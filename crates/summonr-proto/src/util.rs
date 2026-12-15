//! Pure shared helpers: time, identifiers, hashing, formatting, parsing, and sanitization.

#[cfg(test)]
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(test)]
static CLOCK_OFFSET_MS: AtomicI64 = AtomicI64::new(0);

#[cfg(test)]
pub fn set_clock_offset_ms(offset_ms: i64) {
    CLOCK_OFFSET_MS.store(offset_ms, Ordering::SeqCst);
}

#[cfg(test)]
fn dynamic_clock_offset_ms() -> i64 {
    let base = CLOCK_OFFSET_MS.load(Ordering::SeqCst);
    let env_off = std::env::var("SUMMONR_CLOCK_OFFSET_MS")
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    base.saturating_add(env_off)
}

#[cfg(not(test))]
fn dynamic_clock_offset_ms() -> i64 {
    0
}

pub fn now_ms() -> i64 {
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    wall.saturating_add(dynamic_clock_offset_ms())
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Prefix of `s` at most `max_bytes` bytes long, cut on a UTF-8 char boundary.
pub fn truncate_bytes(s: &str, max_bytes: usize) -> &str {
    let mut end = s.len().min(max_bytes);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Nearest match to `needle` within a small Levenshtein edit distance
/// (1 for inputs of 4 chars or fewer, 2 for longer inputs, and at most a
/// third of the longer word's length), or `None`.
pub fn did_you_mean<'a>(
    needle: &str,
    candidates: impl Iterator<Item = &'a str>,
) -> Option<&'a str> {
    let a: Vec<char> = needle.chars().collect();
    let max_dist = if a.len() <= 4 { 1 } else { 2 };
    let mut best: Option<(&'a str, usize)> = None;
    for cand in candidates {
        let b: Vec<char> = cand.chars().collect();
        if a.len().abs_diff(b.len()) > max_dist {
            continue;
        }
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        let mut curr = vec![0; b.len() + 1];
        for (i, ca) in a.iter().enumerate() {
            curr[0] = i + 1;
            for (j, cb) in b.iter().enumerate() {
                let cost = usize::from(ca != cb);
                curr[j + 1] = (prev[j + 1] + 1)
                    .min(curr[j] + 1)
                    .min(prev[j] + cost);
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        let d = prev[b.len()];
        if d > 0
            && d <= max_dist
            && d * 3 <= a.len().max(b.len())
            && best.is_none_or(|(_, bd)| d < bd)
        {
            best = Some((cand, d));
        }
    }
    best.map(|(s, _)| s)
}

/// Prefix of `s` at most `max_chars` Unicode scalar values long.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() > max_chars {
        s.chars().take(max_chars).collect()
    } else {
        s.to_string()
    }
}

/// Shorten a hex digest or identifier to at most `len` bytes on a UTF-8 boundary.
pub fn short_hash(h: &str, len: usize) -> &str {
    truncate_bytes(h, len)
}

/// Whether `value` is a full Git commit SHA (40-char SHA-1 or 64-char SHA-256 hex).
pub fn is_commit_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn new_id(prefix: &str) -> String {
    let mut b = [0u8; 16];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut b);
    format!("{prefix}-{}", hex(&b))
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(data);
    hex(d.as_slice())
}

/// SHA-256 hex of `value` serialized with object keys sorted at every depth.
pub fn canonical_sha256(value: &serde_json::Value) -> String {
    sha256_hex(canonical_json(value).as_bytes())
}

/// `value` as JSON with object keys sorted at every depth and no whitespace.
/// Uses an explicit heap stack (no recursion, immune to stack-overflow DoS)
/// and normalizes `-0.0` floats to `0.0`.
pub fn canonical_json(value: &serde_json::Value) -> String {
    use serde_json::Value;

    enum Frame<'a> {
        Val(&'a Value),
        Raw(&'static str),
        Key(&'a str),
    }

    let mut out = String::new();
    let mut stack = vec![Frame::Val(value)];
    while let Some(frame) = stack.pop() {
        match frame {
            Frame::Raw(s) => out.push_str(s),
            Frame::Key(k) => {
                out.push_str(&Value::String(k.to_string()).to_string());
                out.push(':');
            }
            Frame::Val(Value::Object(m)) => {
                out.push('{');
                stack.push(Frame::Raw("}"));
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                for (i, k) in keys.into_iter().enumerate().rev() {
                    stack.push(Frame::Val(&m[k]));
                    stack.push(Frame::Key(k.as_str()));
                    if i > 0 {
                        stack.push(Frame::Raw(","));
                    }
                }
            }
            Frame::Val(Value::Array(a)) => {
                out.push('[');
                stack.push(Frame::Raw("]"));
                for (i, x) in a.iter().enumerate().rev() {
                    stack.push(Frame::Val(x));
                    if i > 0 {
                        stack.push(Frame::Raw(","));
                    }
                }
            }
            Frame::Val(Value::Number(n)) => {
                if !n.is_i64()
                    && !n.is_u64()
                    && n.as_f64()
                        .is_some_and(|f| f == 0.0 && f.is_sign_negative())
                {
                    out.push_str("0.0");
                } else {
                    out.push_str(&n.to_string());
                }
            }
            Frame::Val(other) => out.push_str(&other.to_string()),
        }
    }
    out
}

/// Parse a monetary amount such as `"$0.25"`, `"0.25"`, `"25c"`, or `"$1.50"`
/// into integer microdollars (1 USD = 1_000_000 µ$). Up to 6 decimal places.
pub fn parse_cost_microusd(s: &str) -> Result<u64, String> {
    let raw = s.trim();
    if raw.is_empty() {
        return Err("cost must not be empty (e.g. \"$0.25\" or \"25c\")".into());
    }
    if raw.starts_with('-') {
        return Err(format!("cost `{s}` must not be negative"));
    }
    if let Some(cents_str) = raw.strip_suffix('c') {
        let cents_str = cents_str.trim();
        let micro_cents = parse_decimal_scaled(cents_str, 4)
            .map_err(|e| format!("cost `{s}`: {e}"))?;
        return Ok(micro_cents);
    }
    let dollars = raw.strip_prefix('$').unwrap_or(raw).trim();
    parse_decimal_scaled(dollars, 6).map_err(|e| format!("cost `{s}`: {e}"))
}

fn parse_decimal_scaled(s: &str, scale: usize) -> Result<u64, String> {
    if s.is_empty() {
        return Err("expected a number".into());
    }
    let (whole_s, frac_s) = match s.split_once('.') {
        Some((w, f)) => (w, f),
        None => (s, ""),
    };
    if frac_s.contains('.') {
        return Err("invalid decimal number".into());
    }
    if whole_s.is_empty() && frac_s.is_empty() {
        return Err("expected digits".into());
    }
    if !whole_s.bytes().all(|b| b.is_ascii_digit()) || !frac_s.bytes().all(|b| b.is_ascii_digit()) {
        return Err("must contain only digits and an optional decimal point".into());
    }
    if frac_s.len() > scale {
        return Err(format!("supports at most {scale} decimal places"));
    }
    let whole: u64 = if whole_s.is_empty() {
        0
    } else {
        whole_s.parse().map_err(|_| "number overflow".to_string())?
    };
    let mult = 10u64.pow(scale as u32);
    let mut frac: u64 = 0;
    for b in frac_s.bytes() {
        frac = frac * 10 + (b - b'0') as u64;
    }
    let frac_scaled = frac * 10u64.pow((scale - frac_s.len()) as u32);
    whole
        .checked_mul(mult)
        .and_then(|w| w.checked_add(frac_scaled))
        .ok_or_else(|| "cost overflow".into())
}

/// Format integer microdollars as human-readable USD (e.g. `$0.0042`, `$0.25`, `$1.50`).
pub fn fmt_cost_microusd(microusd: u64) -> String {
    let whole = microusd / 1_000_000;
    let frac = microusd % 1_000_000;
    let frac_s = format!("{frac:06}");
    let trimmed = frac_s.trim_end_matches('0');
    if trimmed.len() <= 2 {
        format!("${whole}.{:02}", frac / 10_000)
    } else {
        format!("${whole}.{trimmed}")
    }
}

/// Format milliseconds as a human-readable duration (`10h`, `2h 30m`, `45s`, `500ms`, `0s`).
pub fn fmt_duration_ms(ms: u64) -> String {
    if ms == 0 {
        return "0s".into();
    }
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    let mut parts = Vec::with_capacity(3);
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if mins > 0 {
        parts.push(format!("{mins}m"));
    }
    if secs > 0 {
        parts.push(format!("{secs}s"));
    }
    parts.join(" ")
}

/// Parse a duration such as `500ms`, `30s`, `10m`, `2h` into milliseconds.
pub fn parse_duration(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let (num, unit) = match s.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => s.split_at(i),
        None => return Err(format!("duration `{s}` needs a unit: ms, s, m, or h")),
    };
    let n: u64 = num
        .parse()
        .map_err(|_| format!("duration `{s}` must start with a whole number"))?;
    match unit {
        "ms" => Ok(n),
        "s" => n
            .checked_mul(1000)
            .ok_or_else(|| "duration overflow".into()),
        "m" => n
            .checked_mul(60_000)
            .ok_or_else(|| "duration overflow".into()),
        "h" => n
            .checked_mul(3_600_000)
            .ok_or_else(|| "duration overflow".into()),
        _ => Err(format!(
            "duration `{s}` has unknown unit `{unit}`; use ms, s, m, or h"
        )),
    }
}

/// Upper bound on a ritual's `cleanup_time` budget (10 minutes).
pub const MAX_CLEANUP_MS: u64 = 600_000;

/// A step's own `petition_ttl`: a duration greater than zero.
pub fn parse_step_petition_ttl(raw: &str) -> Result<u64, String> {
    match parse_duration(raw)? {
        0 => Err(format!("duration `{}` must be greater than zero", raw.trim())),
        ttl => Ok(ttl),
    }
}

/// Whether `c` is an invisible, BiDi-override, line/paragraph separator,
/// or Unicode Tag smuggling character.
fn is_bidi_or_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Pure lexical check that a file/sight `root` is an absolute path without NUL,
/// dot segments, backslashes, control characters, or BiDi/invisible characters.
pub fn validate_root(root: &str) -> Result<(), String> {
    if !std::path::Path::new(root).is_absolute()
        || root.contains('\0')
        || root.contains('\\')
        || root.chars().any(|c| c.is_control() || is_bidi_or_invisible(c))
        || root.split('/').any(|x| x == ".." || x == ".")
    {
        return Err(
            "file root must be an absolute directory without dot components, backslashes, or control/invisible characters"
                .into(),
        );
    }
    Ok(())
}

/// Split a `backend/model` identifier into `(backend, model)`.
pub fn split_model(id: &str) -> Result<(&str, &str), String> {
    match id.split_once('/') {
        Some((b, m)) if !b.is_empty() && !m.is_empty() => Ok((b, m)),
        _ => Err(format!(
            "model `{id}` must be written backend/model, such as ollama/qwen3 or openai/gpt-4o-mini"
        )),
    }
}

/// Validate a model step's or ritual's `settings` map against the allowed keys and bounds.
pub fn validate_settings(
    settings: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<(), String> {
    crate::schema::check(
        &serde_json::json!({"type":"object","additionalProperties":false,"properties":{
            "think":{"type":"boolean"},"temperature":{"type":"number","minimum":0},
            "seed":{"type":"integer"},"num_predict":{"type":"integer","minimum":-2},
            "max_tokens":{"type":"integer","minimum":1},
            "num_ctx":{"type":"integer","minimum":1},"top_k":{"type":"integer","minimum":0},
            "top_p":{"type":"number","minimum":0,"maximum":1}
        }}),
        &serde_json::to_value(settings).map_err(|e| e.to_string())?,
        "settings",
    )
}

/// A pool window: a duration (`12h`) or whole days (`30d`), never zero.
pub fn parse_window(s: &str) -> Result<u64, String> {
    let t = s.trim();
    let ms = match t.strip_suffix('d') {
        Some(days) => days
            .parse::<u64>()
            .map_err(|_| format!("window `{s}` must be a whole number of days, e.g. 30d"))?
            .checked_mul(86_400_000)
            .ok_or_else(|| format!("window `{s}` is too long"))?,
        None => parse_duration(t)?,
    };
    if ms == 0 {
        return Err(format!("window `{s}` must be longer than zero"));
    }
    Ok(ms)
}

/// The end of `date` (YYYY-MM-DD), UTC, in milliseconds.
pub fn expires_ms(date: &str) -> Result<i64, String> {
    let bad = || format!("`expires` must be a date such as 2027-11-16, found `{date}`");
    let parts: Vec<&str> = date.split('-').collect();
    let [ys, ms, ds] = parts.as_slice() else {
        return Err(bad());
    };
    if ys.len() != 4 || ms.len() != 2 || ds.len() != 2 {
        return Err(bad());
    }
    let (y, m, d): (i64, i64, i64) = (
        ys.parse().map_err(|_| bad())?,
        ms.parse().map_err(|_| bad())?,
        ds.parse().map_err(|_| bad())?,
    );
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days_in = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=12).contains(&m)
        || d < 1
        || d > days_in[(m - 1) as usize]
        || !(1970..=9999).contains(&y)
    {
        return Err(bad());
    }
    // Days from the civil date (Howard Hinnant's algorithm), then the day's last millisecond.
    let (yy, mm) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Ok((days + 1) * 86_400_000 - 1)
}

/// Last `n` lines of `text`, joined with `\n`.
pub fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

pub fn fmt_dur(ms: i64) -> String {
    let s = (ms.max(0) / 1000) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

pub fn fmt_offset(ms: i64) -> String {
    let ms = ms.max(0);
    format!(
        "+{:02}:{:02}.{}",
        ms / 60_000,
        (ms / 1000) % 60,
        (ms % 1000) / 100
    )
}

/// A UTC time as `YYYY-MM-DDTHH:MMZ`, for marks people read and paste.
pub fn iso_minute(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}Z", rem / 3600, rem % 3600 / 60)
}

pub fn now_iso() -> String {
    iso_minute(now_ms())
}

pub fn fmt_ago(ms: i64) -> String {
    let now = now_ms();
    let diff_ms: u64 = if now <= ms {
        0
    } else {
        (i128::from(now) - i128::from(ms))
            .try_into()
            .unwrap_or(u64::MAX)
    };
    let s = diff_ms / 1000;
    match s {
        0..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86_399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Neutralize terminal control sequences and Unicode bidi overrides in untrusted
/// or model-written text before printing to a human terminal.
///
/// Keeps `\n` and `\t` verbatim so multi-line or tabular text stays readable;
/// renders all other C0 controls (including ESC `\x1b` and CR `\r`), DEL/C1
/// controls (including 8-bit CSI `\u{9B}`), Unicode bidi controls, and `⟦`
/// itself as `⟦U+XXXX⟧`. Never applied to `--json` envelopes.
pub fn sanitize_terminal(text: &str) -> String {
    sanitize_terminal_inner(text, true)
}

/// Strict variant used for raw source review (`proposal show`) and single-line
/// presence banners, which also renders `\t` and `\n` visibly as `⟦U+0009⟧`/`⟦U+000A⟧`.
pub fn sanitize_terminal_strict(text: &str) -> String {
    sanitize_terminal_inner(text, false)
}

fn sanitize_terminal_inner(text: &str, keep_layout_ws: bool) -> String {
    let hidden = |c: char| -> bool {
        if keep_layout_ws && (c == '\t' || c == '\n') {
            return false;
        }
        matches!(
            c,
            '\u{0}'..='\u{1F}' | '\u{7F}'..='\u{9F}' | '⟦'
        ) || is_bidi_or_invisible(c)
    };
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if hidden(c) {
            out.push_str(&format!("⟦U+{:04X}⟧", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(fmt_dur(72_000), "01:12");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }

    #[test]
    fn clock_offset_shifts_now_ms() {
        let before = now_ms();
        set_clock_offset_ms(3_600_000);
        let shifted = now_ms();
        set_clock_offset_ms(0);
        assert!(shifted - before >= 3_599_000, "{before} -> {shifted}");
    }

    #[test]
    fn sanitize_terminal_escapes_controls_and_keeps_newlines_and_tabs() {
        let raw = "ok\tcol\nnext\x1b[2J\r\u{0007}\u{009B}31m\u{202E}evil⟦";
        let clean = sanitize_terminal(raw);
        assert_eq!(
            clean,
            "ok\tcol\nnext⟦U+001B⟧[2J⟦U+000D⟧⟦U+0007⟧⟦U+009B⟧31m⟦U+202E⟧evil⟦U+27E6⟧"
        );
        assert!(!clean.contains('\x1b'));
        assert!(!clean.contains('\r'));
        assert!(!clean.contains('\u{009B}'));
        assert!(!clean.contains('\u{202E}'));
        assert!(clean.contains("ok\tcol\nnext"));
        assert_eq!(sanitize_terminal_strict("a\tb"), "a⟦U+0009⟧b");
    }
}

#[cfg(test)]
mod canonical_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_sha256_ignores_key_order() {
        let a = json!({"a":1,"b":{"y":2,"x":3}});
        let b = json!({"b":{"x":3,"y":2},"a":1});
        assert_eq!(canonical_sha256(&a), canonical_sha256(&b));
        assert_ne!(
            canonical_sha256(&json!([1, 2])),
            canonical_sha256(&json!([2, 1]))
        );
    }
}

#[cfg(test)]
mod iso_tests {
    #[test]
    fn iso_minute_formats_utc() {
        assert_eq!(super::iso_minute(0), "1970-01-01T00:00Z");
        assert_eq!(super::iso_minute(1_794_733_320_000), "2026-11-15T09:02Z");
        assert_eq!(super::iso_minute(951_782_400_000), "2000-02-29T00:00Z");
    }
}

#[test]
fn canonical_nested_unicode_fixed_vector() {
    let v = serde_json::json!({"b":-42, "a":[true,null,{"z":"é","x":1}]});
    assert_eq!(
        canonical_json(&v),
        r#"{"a":[true,null,{"x":1,"z":"é"}],"b":-42}"#
    );
    assert_eq!(
        canonical_sha256(&v),
        "7544ffdcab63fdf881639265027da54a1e2ea598ae3c3377f9c4d05ced1dfb1f"
    );
}

#[test]
fn r20_0006_canonical_json_handles_deep_nesting_and_negative_zero() {
    assert_eq!(
        canonical_json(&serde_json::json!(-0.0)),
        canonical_json(&serde_json::json!(0.0))
    );
    assert_eq!(
        canonical_sha256(&serde_json::json!({"x": -0.0})),
        canonical_sha256(&serde_json::json!({"x": 0.0}))
    );

    // Build a 10,000-deep nested array and verify canonical_sha256 does not stack overflow.
    let depth = 10_000usize;
    let mut v = serde_json::Value::Null;
    for _ in 0..depth {
        v = serde_json::Value::Array(vec![v]);
    }
    let out = canonical_json(&v);
    assert_eq!(out.len(), depth * 2 + 4);
    let _hash = canonical_sha256(&v);
    // Dismantle iteratively so Value's recursive Drop cannot overflow on small test stacks.
    while let serde_json::Value::Array(mut arr) = v {
        v = arr.pop().unwrap_or(serde_json::Value::Null);
    }
}

#[test]
fn r20_0006_sanitize_terminal_escapes_zwsp_tags_and_strict_newlines() {
    let raw = "ok\nFAKE\u{E0041}\u{200B}\u{2028}\u{2029}\u{2060}\u{FEFF}";
    let strict = sanitize_terminal_strict(raw);
    assert!(!strict.contains('\n'), "strict must escape newline: {strict}");
    assert!(!strict.contains('\u{E0041}'));
    assert!(!strict.contains('\u{200B}'));
    assert!(!strict.contains('\u{2028}'));
    assert!(!strict.contains('\u{2029}'));
    assert!(!strict.contains('\u{2060}'));
    assert!(!strict.contains('\u{FEFF}'));
    assert!(strict.contains("⟦U+000A⟧"));
    assert!(strict.contains("⟦U+E0041⟧"));
    assert!(strict.contains("⟦U+200B⟧"));

    let normal = sanitize_terminal(raw);
    assert!(normal.contains('\n'), "non-strict keeps \\n");
    assert!(!normal.contains('\u{E0041}'));
    assert!(!normal.contains('\u{200B}'));
}

#[test]
fn r20_0006_validate_root_rejects_backslash_control_bidi_and_fmt_ago_no_panic() {
    assert!(validate_root("/work/a\\b").is_err());
    assert!(validate_root("/work/a\x1bb").is_err());
    assert!(validate_root("/work/a\u{202E}b").is_err());
    assert!(validate_root("/work/a\u{200B}b").is_err());
    assert!(validate_root("/work/a\u{E0041}b").is_err());
    assert!(validate_root("/work/clean/path").is_ok());

    let ago_min = fmt_ago(i64::MIN);
    assert!(ago_min.ends_with("d ago"), "unexpected fmt_ago(i64::MIN): {ago_min}");
    let ago_max = fmt_ago(i64::MAX);
    assert_eq!(ago_max, "0s ago");
}

#[test]
fn r2_sanitize_terminal_escapes_invisible_fillers() {
    let fillers = [
        ('\u{00AD}', "⟦U+00AD⟧"),
        ('\u{115F}', "⟦U+115F⟧"),
        ('\u{1160}', "⟦U+1160⟧"),
        ('\u{180E}', "⟦U+180E⟧"),
        ('\u{2061}', "⟦U+2061⟧"),
        ('\u{2064}', "⟦U+2064⟧"),
        ('\u{3164}', "⟦U+3164⟧"),
        ('\u{FE00}', "⟦U+FE00⟧"),
        ('\u{FE0F}', "⟦U+FE0F⟧"),
        ('\u{FFA0}', "⟦U+FFA0⟧"),
        ('\u{FFF9}', "⟦U+FFF9⟧"),
        ('\u{FFFB}', "⟦U+FFFB⟧"),
    ];
    for (ch, expected) in fillers {
        let s = format!("a{ch}b");
        let esc = sanitize_terminal_strict(&s);
        assert_eq!(esc, format!("a{expected}b"), "filler U+{:04X}", ch as u32);
        assert!(validate_root(&format!("/work/a{ch}b")).is_err());
    }
}
