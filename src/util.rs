//! Small shared helpers: time, identifiers, hashing, paths, configuration.

use serde::Deserialize;
use std::io::Read;
use std::path::PathBuf;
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

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Prefix of `s` at most `max_bytes` bytes long, cut on a UTF-8 char boundary.
pub(crate) fn truncate_bytes(s: &str, max_bytes: usize) -> &str {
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
pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() > max_chars {
        s.chars().take(max_chars).collect()
    } else {
        s.to_string()
    }
}

/// Shorten a hex digest or identifier to at most `len` bytes on a UTF-8 boundary.
pub(crate) fn short_hash(h: &str, len: usize) -> &str {
    truncate_bytes(h, len)
}

/// Whether `value` is a full Git commit SHA (40-char SHA-1 or 64-char SHA-256 hex).
pub(crate) fn is_commit_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn new_id(prefix: &str) -> String {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .expect("OS randomness is required for unique execution identifiers");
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
pub fn canonical_json(value: &serde_json::Value) -> String {
    fn write(v: &serde_json::Value, out: &mut String) {
        use serde_json::Value;
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    write(&m[k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(x, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(value, &mut out);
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
    let s = ((now_ms() - ms).max(0) / 1000) as u64;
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

#[derive(Clone, Debug)]
pub struct Paths {
    pub runtime: PathBuf,
    pub state: PathBuf,
    pub config: PathBuf,
}

impl Paths {
    /// The single home directory when one is in use (`SUMMONR_HOME` or
    /// `--home`), or `None` for the XDG layout.
    pub fn home(&self) -> Option<PathBuf> {
        let parent = self.state.parent()?;
        (self.config.parent() == Some(parent)
            && self.state.file_name() == Some("state".as_ref())
            && self.config.file_name() == Some("config".as_ref()))
        .then(|| parent.to_path_buf())
    }

    /// `SUMMONR_HOME` keeps everything under one directory (used by tests and
    /// the demo). Otherwise the XDG locations apply. There is no shared /tmp
    /// fallback for the socket.
    pub fn resolve() -> Result<Paths, crate::rpc::RpcErr> {
        if let Some(home) = std::env::var_os("SUMMONR_HOME") {
            let text = home.to_string_lossy();
            if text.trim().is_empty() {
                return Err(crate::rpc::RpcErr::invalid(
                    "SUMMONR_HOME is set but empty; pass a directory path or unset SUMMONR_HOME",
                ));
            }
            let h = PathBuf::from(home);
            // A Unix socket path is limited to about 100 bytes. A deep home
            // keeps its socket in the user's runtime directory instead, under
            // a name derived from the home so two homes never share a core.
            let mut runtime = h.join("run");
            if runtime.join("core.sock").as_os_str().len() > 100 {
                if let Ok(r) = std::env::var("XDG_RUNTIME_DIR") {
                    runtime = PathBuf::from(r).join(format!(
                        "summonr-{}",
                        short_hash(&sha256_hex(h.to_string_lossy().as_bytes()), 12)
                    ));
                }
            }
            return Ok(Paths {
                runtime,
                state: h.join("state"),
                config: h.join("config"),
            });
        }
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()));
        let xdg = |var: &str, fallback: &str| {
            std::env::var(var)
                .map(PathBuf::from)
                .unwrap_or_else(|_| home.join(fallback))
                .join("summonr")
        };
        let state = xdg("XDG_STATE_HOME", ".local/state");
        let runtime = match std::env::var("XDG_RUNTIME_DIR") {
            Ok(r) => PathBuf::from(r).join("summonr"),
            Err(_) => state.join("run"),
        };
        Ok(Paths {
            runtime,
            state,
            config: xdg("XDG_CONFIG_HOME", ".config"),
        })
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime.join("core.sock")
    }
    pub fn db(&self) -> PathBuf {
        self.state.join("summonr.db")
    }
    /// Directory for the group-accessible `agent.sock` (mode `0750`), kept
    /// separate from `runtime` (`0700`) so `core.sock` stays owner-only.
    pub fn agent_socket_dir(&self, agents: &AgentsConfig) -> PathBuf {
        if let Some(dir) = &agents.dir {
            return PathBuf::from(dir);
        }
        if let Some(home) = self.home() {
            return home.join("agents");
        }
        self.runtime
            .parent()
            .unwrap_or(&self.runtime)
            .join("summonr-agents")
    }
}

/// Create `path` with mode `0o700` if absent, or tighten an existing directory
/// to `0o700` when group/other bits are set. Returns `Ok(true)` when an
/// existing directory had looser permissions and was tightened.
pub fn ensure_private_dir(path: &std::path::Path) -> Result<bool, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    if !path.exists() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        return Ok(false);
    }
    let mode = std::fs::metadata(path)
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("cannot chmod {}: {e}", path.display()))?;
        return Ok(true);
    }
    Ok(false)
}

/// Tighten an existing file to `0o600` if group/other bits are set. Returns
/// `Ok(true)` when the file existed with looser permissions and was tightened.
pub fn tighten_private_file(path: &std::path::Path) -> Result<bool, String> {
    use std::os::unix::fs::PermissionsExt;
    if !path.exists() {
        return Ok(false);
    }
    let mode = std::fs::metadata(path)
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("cannot chmod {}: {e}", path.display()))?;
        return Ok(true);
    }
    Ok(false)
}

/// Entry returned by [`lookup_passwd`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswdEntry {
    pub uid: u32,
    pub gid: u32,
    pub home: String,
}

/// Look up an OS user in the passwd database via `getpwnam_r`.
/// Returns `Ok(None)` when no user with that name exists, or `Err` on invalid
/// input (e.g. interior NUL) or OS error.
pub fn lookup_passwd(user: &str) -> Result<Option<PasswdEntry>, String> {
    let cname = std::ffi::CString::new(user)
        .map_err(|_| format!("invalid OS username `{user}`"))?;
    let mut buf_len = 4096usize;
    loop {
        let mut buf = vec![0u8; buf_len];
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut res: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `getpwnam_r` writes into our owned `pwd` and `buf`.
        let rc = unsafe {
            libc::getpwnam_r(
                cname.as_ptr(),
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut res,
            )
        };
        if rc == libc::ERANGE && buf_len < 1_048_576 {
            buf_len *= 2;
            continue;
        }
        if rc != 0 {
            return Err(format!(
                "getpwnam_r({user}) failed: {}",
                std::io::Error::from_raw_os_error(rc)
            ));
        }
        if res.is_null() {
            return Ok(None);
        }
        // SAFETY: `res` is non-null and points to initialized `pwd` whose
        // strings live inside `buf`.
        let entry = unsafe {
            let pw = &*res;
            let home = if pw.pw_dir.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(pw.pw_dir)
                    .to_string_lossy()
                    .into_owned()
            };
            PasswdEntry {
                uid: pw.pw_uid,
                gid: pw.pw_gid,
                home,
            }
        };
        return Ok(Some(entry));
    }
}

/// Non-blocking exclusive lock on `path` via `flock(LOCK_EX | LOCK_NB)`.
/// Returns `Ok(Some(file))` when acquired, `Ok(None)` when another process
/// holds it, or `Err` on I/O failure.
pub fn try_lock_file(path: &std::path::Path, create: bool) -> std::io::Result<Option<std::fs::File>> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let file = if create {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)?
    } else {
        std::fs::File::open(path)?
    };
    // SAFETY: `file.as_raw_fd()` is a live open file descriptor owned by `file`.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(err)
    }
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// `keyword` or `flag`: the spelling used in help and suggestions.
    pub style: Option<String>,
    /// Preferred inference model for the interactive demo.
    pub default_model: Option<String>,
    /// Models kept loaded in memory across runs (never unloaded; Ollama requests use `keep_alive: -1`).
    #[serde(default)]
    pub resident: Vec<String>,
    pub ollama_url: Option<String>,
    pub openai_url: Option<String>,
    pub anthropic_url: Option<String>,
    /// Named model providers (`<provider>/<model>`), each with a protocol `kind`,
    /// `url`, and optional `api_key_env`.
    #[serde(default)]
    pub providers: std::collections::BTreeMap<String, ProviderConfig>,
    /// Owner-configured per-model token pricing (`<provider>/<model>` or `<provider>/*`).
    #[serde(default)]
    pub pricing: std::collections::BTreeMap<String, PricingConfig>,
    /// Owner-configured shadow-cost rates for transaction costs (reported, never
    /// charged against a spending pool's monetary budget).
    #[serde(default)]
    pub shadow_costs: ShadowCostConfig,
    /// Owner-declared spending pools: a standing cost budget over a rolling
    /// window, drawn by every run of the listed familiars or rituals.
    #[serde(default)]
    pub pools: std::collections::BTreeMap<String, PoolConfig>,
    /// Owner-declared prices for operations that cost money, keyed
    /// `reagent.tool` or `cmd:NAME`; charged against cost ceilings and pools.
    #[serde(default)]
    pub costs: std::collections::BTreeMap<String, String>,
    /// Root directory of the fixture mailbox used by the `mail` reagent.
    pub mail_root: Option<String>,
    pub max_depth: Option<u32>,
    pub max_active_runs: Option<usize>,
    /// The `openssl` program used for RFC 3161 timestamps (default: `openssl` on PATH).
    pub openssl: Option<String>,
    /// Repositories the git, gh and trial reagents may touch, by name.
    #[serde(default)]
    pub repos: std::collections::BTreeMap<String, RepoConfig>,
    /// Scoped commands the `cmd` reagent may execute, by name.
    #[serde(default)]
    pub commands: std::collections::BTreeMap<String, CommandConfig>,
    /// External MCP servers (local stdio or remote Streamable HTTP) configured as reagents, by name.
    #[serde(default)]
    pub mcp_reagents: std::collections::BTreeMap<String, McpReagentConfig>,
    /// Colab reagent configuration (binds file transfers and bounded retry/reattach loops to a remote MCP reagent).
    #[serde(default)]
    pub colab: Option<ColabConfig>,
    /// Capability-sandboxed WebAssembly (WASI) reagents pinned by SHA-256, by name.
    #[serde(default)]
    pub wasm_reagents: std::collections::BTreeMap<String, WasmReagentConfig>,
    /// Outbound HTTP egress policy (host allow/deny lists and private-IP blocking).
    #[serde(default)]
    pub egress: EgressConfig,
    /// Named authenticated HTTP credential bindings (`http_auth.<name>`).
    #[serde(default)]
    pub http_auth: std::collections::BTreeMap<String, HttpAuthConfig>,
    /// Optional default TTL for pending petitions (e.g. `"24h"`).
    pub petition_ttl: Option<String>,
    /// Optional TLS certificate/key paths for `summonr listen` and `summonr mcp http`.
    pub tls: Option<TlsConfig>,
    /// Optional OAuth 2.1 Bearer JWT authentication for `summonr mcp http`.
    pub mcp_auth: Option<McpAuthConfig>,
    /// Additional allowed `Host` header values (host or host:port) for `summonr mcp http`.
    #[serde(default)]
    pub mcp_allowed_hosts: Vec<String>,
    /// Core daemon channel settings (`core.owner_channel: socket | key`).
    #[serde(default)]
    pub core: CoreConfig,
    /// Petition review policy (`petitions.independent_reviewer`).
    #[serde(default)]
    pub petitions: PetitionsConfig,
    /// The `git` and `gh` programs (default: the ones on PATH).
    pub git: Option<String>,
    pub gh: Option<String>,
    /// Explicit environment variable names passed through to `git` (e.g. `["SSH_AUTH_SOCK"]`).
    #[serde(default)]
    pub git_env: Vec<String>,
    /// Explicit environment variable names passed through to `gh` (e.g. `["GH_TOKEN"]`).
    #[serde(default)]
    pub gh_env: Vec<String>,
    /// Lowered limits for images sent to model steps (`max_bytes`, `max_per_step`).
    pub sight: Option<SightConfig>,
    /// Owner-configured runtime limits (`limits: {data_bytes: N}`).
    #[serde(default)]
    pub limits: LimitsConfig,
    /// Linux `SO_PEERCRED`-authenticated agent socket (`agent.sock`) mapping OS users to familiars.
    pub agents: Option<AgentsConfig>,
}

/// Owner-configured runtime limits (`limits:` in `config.yaml`).
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LimitsConfig {
    /// Maximum encoded JSON byte size for `data.*` values (default 1 MiB; 64 KiB..=16 MiB).
    pub data_bytes: Option<usize>,
}

/// Configuration for the Linux `SO_PEERCRED`-authenticated agent socket (`agent.sock`).
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentsConfig {
    /// Existing OS group name that owns `agent.sock` (mode 0660) and its directory (mode 0750).
    pub group: String,
    /// Map of OS user name -> familiar binding.
    #[serde(default)]
    pub users: std::collections::BTreeMap<String, AgentUserConfig>,
    /// Optional directory for `agent.sock` (mode 0750, group-owned). Useful on
    /// systemd Linux where `$XDG_RUNTIME_DIR` (`/run/user/<uid>`) is mode 0700.
    pub dir: Option<String>,
    /// Extra environment variable names passed through to possessed agent CLIs
    /// (`summonr possess` / `summonr launch`). Summonr's sensitive variables are always refused.
    #[serde(default)]
    pub possession_env: Vec<String>,
}

/// One OS user -> familiar mapping under `agents.users`.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentUserConfig {
    pub familiar: String,
}

/// Owner limits for `sight` images. They may only lower the defaults.
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SightConfig {
    pub max_bytes: Option<u64>,
    pub max_per_step: Option<usize>,
}

/// Configuration for a pinned, capability-sandboxed WebAssembly (WASI) reagent.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WasmReagentConfig {
    /// Absolute path to the `.wasm` module binary.
    pub module: String,
    /// Required 64-character lowercase hex SHA-256 of the `.wasm` module.
    pub sha256: String,
    /// WASI runtime binary (default: `wasmtime`).
    #[serde(default)]
    pub runtime: Option<String>,
    /// Declared tools exposed by this Wasm reagent.
    #[serde(default)]
    pub tools: std::collections::BTreeMap<String, WasmToolConfig>,
    /// Explicit preopened directories (`--dir`); empty by default (no filesystem access).
    #[serde(default)]
    pub preopen_dirs: Vec<String>,
    /// Optional linear-memory limit in MiB.
    #[serde(default)]
    pub max_memory_mb: Option<u64>,
    /// Optional deterministic WASI fuel limit.
    #[serde(default)]
    pub fuel: Option<u64>,
    /// Hard wall-clock timeout in milliseconds (default: 10000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Maximum stdout bytes accepted (default: 262144).
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WasmToolConfig {
    /// `"pure"`, `"read"`, or `"write"` (default `"write"` — fail closed).
    #[serde(default = "default_wasm_effect")]
    pub effect: String,
    #[serde(default)]
    pub description: String,
    /// Target argument names for write tools. Omitted (`None`) means every
    /// argument is a write target (safe default); `[]` means payload-only.
    #[serde(default)]
    pub targets: Option<Vec<String>>,
}

fn default_wasm_effect() -> String {
    "write".into()
}

/// Channel through which the `owner` principal authenticates.
#[derive(Deserialize, serde::Serialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OwnerChannel {
    /// Local unsigned `core.sock` from the core owner's OS UID (`SO_PEERCRED`).
    #[default]
    Socket,
    /// Only frames signed with the registered owner key (or org root key).
    Key,
}

impl OwnerChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Socket => "socket",
            Self::Key => "key",
        }
    }
}

/// Core daemon authentication settings (`core:` in `config.yaml`).
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CoreConfig {
    /// How `owner` authenticates (`socket` default, or `key` for signed-only cores).
    #[serde(default)]
    pub owner_channel: OwnerChannel,
}

/// Petition approval policy (`petitions:` in `config.yaml`).
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PetitionsConfig {
    /// When true, the principal who started a summon cannot permit its held petitions.
    #[serde(default)]
    pub independent_reviewer: bool,
}

/// Whether a spending pool funds routine production runs or R&D experiments.
#[derive(Deserialize, serde::Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PoolKind {
    #[default]
    Production,
    Exploration,
}

impl PoolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PoolKind::Production => "production",
            PoolKind::Exploration => "exploration",
        }
    }
}

fn default_warn_at() -> Vec<u8> {
    vec![50, 80]
}

/// A spending pool under `pools:`. Runs that match draw from it; a run's
/// ceilings for `cost`, `tokens`, `requests`, and `time` become the least of
/// its own `mana` and every matching pool's remainder.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PoolConfig {
    /// Optional monetary budget, e.g. `"$50"`.
    #[serde(default)]
    pub cost: Option<String>,
    /// Optional token budget over the window.
    #[serde(default)]
    pub tokens: Option<u64>,
    /// Optional model-request budget over the window.
    #[serde(default)]
    pub requests: Option<u64>,
    /// Optional wall-clock time budget over the window, e.g. `"2h"` or `"30m"`.
    #[serde(default)]
    pub time: Option<String>,
    /// The rolling window, e.g. `30d` or `12h`.
    pub every: String,
    /// Percentage thresholds at which the first crossing in a window records a
    /// structured warning in `audit_log` and on the crossing run (default `[50, 80]`).
    #[serde(default = "default_warn_at")]
    pub warn_at: Vec<u8>,
    /// `production` (default) or `exploration` (for `experiment sweep` only).
    #[serde(default)]
    pub kind: PoolKind,
    /// Optional UTC expiry date (`YYYY-MM-DD`); no new draws after this date.
    #[serde(default)]
    pub expires: Option<String>,
    /// Optional residual claimant / team owner recorded on each draw.
    #[serde(default)]
    pub owner: Option<String>,
    /// Optional cadastral cost center recorded on each draw.
    #[serde(default)]
    pub cost_center: Option<String>,
    /// Runs started by these familiars draw from the pool.
    #[serde(default)]
    pub familiars: Vec<String>,
    /// Runs of these rituals draw from the pool.
    #[serde(default)]
    pub rituals: Vec<String>,
}

impl PoolConfig {
    pub fn budget_microusd(&self) -> Result<Option<u64>, String> {
        self.cost.as_deref().map(parse_cost_microusd).transpose()
    }

    pub fn time_ms(&self) -> Result<Option<u64>, String> {
        self.time.as_deref().map(parse_duration).transpose()
    }

    pub fn has_any_budget(&self) -> bool {
        self.cost.is_some()
            || self.tokens.is_some()
            || self.requests.is_some()
            || self.time.is_some()
    }

    pub fn window_ms(&self) -> Result<u64, String> {
        parse_window(&self.every)
    }

    pub fn expires_ms(&self) -> Result<Option<i64>, String> {
        self.expires
            .as_deref()
            .map(crate::pact::expires_ms)
            .transpose()
    }

    /// A pool with no selectors applies to every run.
    pub fn applies(&self, ritual: &str, familiar: Option<&str>) -> bool {
        (self.familiars.is_empty() && self.rituals.is_empty())
            || self.rituals.iter().any(|r| r == ritual)
            || familiar.is_some_and(|f| self.familiars.iter().any(|x| x == f))
    }
}

/// Shadow-cost rates for transaction costs: human petition reviews, step retries,
/// and validation failures. Expressed in USD per event. Reported on runs, draws,
/// and `experiment weigh`, never charged against a pool's monetary budget.
#[derive(Deserialize, serde::Serialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ShadowCostConfig {
    /// Shadow cost (USD) per human petition hold/review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub petition_review_usd: Option<f64>,
    /// Shadow cost (USD) per step retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_usd: Option<f64>,
    /// Shadow cost (USD) per failed validation / assay trial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_failure_usd: Option<f64>,
}

impl ShadowCostConfig {
    pub fn validate(&self) -> Result<(), String> {
        for (name, v) in [
            ("petition_review_usd", self.petition_review_usd),
            ("retry_usd", self.retry_usd),
            ("validation_failure_usd", self.validation_failure_usd),
        ] {
            if let Some(x) = v {
                if !x.is_finite() || x < 0.0 {
                    return Err(format!("shadow_costs.{name} must be finite and non-negative"));
                }
            }
        }
        Ok(())
    }

    fn usd_to_microusd(v: Option<f64>) -> u64 {
        match v {
            Some(x) if x.is_finite() && x > 0.0 => (x * 1_000_000.0).ceil() as u64,
            _ => 0,
        }
    }

    pub fn cost_microusd(&self, petitions: u64, retries: u64, validation_failures: u64) -> u64 {
        petitions
            .saturating_mul(Self::usd_to_microusd(self.petition_review_usd))
            .saturating_add(retries.saturating_mul(Self::usd_to_microusd(self.retry_usd)))
            .saturating_add(
                validation_failures
                    .saturating_mul(Self::usd_to_microusd(self.validation_failure_usd)),
            )
    }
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

/// Owner-configured API pricing for a model or `<provider>/*` wildcard.
#[derive(Deserialize, serde::Serialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PricingConfig {
    pub input_per_mtok_usd: f64,
    pub output_per_mtok_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_per_mtok_usd: Option<f64>,
}

impl PricingConfig {
    /// Exact integer microdollar cost (ceiling-rounded) for a single model call.
    #[cfg(test)]
    pub fn cost_microusd(&self, prompt_tokens: u64, output_tokens: u64) -> Result<u64, String> {
        self.cost_microusd_with_cache(prompt_tokens, 0, output_tokens)
    }

    /// Exact integer microdollar cost (ceiling-rounded) for a single model call,
    /// applying `cached_input_per_mtok_usd` to the cached subset of `prompt_tokens`.
    pub fn cost_microusd_with_cache(
        &self,
        prompt_tokens: u64,
        cached_prompt_tokens: u64,
        output_tokens: u64,
    ) -> Result<u64, String> {
        let cached_rate_usd = self.cached_input_per_mtok_usd.unwrap_or(self.input_per_mtok_usd);
        if !self.input_per_mtok_usd.is_finite()
            || self.input_per_mtok_usd < 0.0
            || !self.output_per_mtok_usd.is_finite()
            || self.output_per_mtok_usd < 0.0
            || !cached_rate_usd.is_finite()
            || cached_rate_usd < 0.0
        {
            return Err("pricing rates must be finite and non-negative".into());
        }
        let cached = cached_prompt_tokens.min(prompt_tokens);
        let uncached = prompt_tokens - cached;
        let in_rate = (self.input_per_mtok_usd * 1_000_000.0).round() as u128;
        let cached_rate = (cached_rate_usd * 1_000_000.0).round() as u128;
        let out_rate = (self.output_per_mtok_usd * 1_000_000.0).round() as u128;
        let total = (uncached as u128)
            .saturating_mul(in_rate)
            .saturating_add((cached as u128).saturating_mul(cached_rate))
            .saturating_add((output_tokens as u128).saturating_mul(out_rate));
        let micro = total.div_ceil(1_000_000);
        u64::try_from(micro).map_err(|_| "cost overflow".into())
    }
}

/// Outbound HTTP egress policy enforced before any `http` reagent request.
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EgressConfig {
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    #[serde(default)]
    pub deny_hosts: Vec<String>,
    #[serde(default)]
    pub block_private_ips: bool,
}

fn default_auth_header() -> String {
    "Authorization".into()
}
fn default_auth_prefix() -> String {
    "Bearer ".into()
}

/// Owner-configured credential binding for `http` reagent calls (`auth: <name>`).
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HttpAuthConfig {
    /// Origin this credential is pinned to (e.g. `"https://api.example.com"`).
    pub origin: String,
    #[serde(default = "default_auth_header")]
    pub header: String,
    #[serde(default = "default_auth_prefix")]
    pub prefix: String,
    /// Environment variable holding the secret token.
    pub token_env: String,
}

/// TLS server certificate and private key (PEM files) for `listen` and `mcp http`.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    pub cert: String,
    pub key: String,
}

/// OAuth 2.1 Bearer JWT verification settings for `summonr mcp http`.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpAuthConfig {
    /// Expected token issuer (`iss` claim).
    pub issuer: String,
    /// Expected token audience (`aud` claim).
    pub audience: String,
    /// Authorization server metadata URLs advertised at `/.well-known/oauth-protected-resource`.
    #[serde(default)]
    pub authorization_servers: Vec<String>,
    /// Required OAuth scopes (`scope` / `scp` claims).
    #[serde(default)]
    pub required_scopes: Vec<String>,
    /// EdDSA (`ed25519:<base64url>`) public key for JWT signature verification.
    pub public_key: Option<String>,
    /// Environment variable holding an HS256 shared secret (never stored raw in config.yaml).
    pub hs256_secret_env: Option<String>,
    /// Clock skew tolerance in seconds (default: 60).
    #[serde(default = "default_clock_skew_secs")]
    pub clock_skew_secs: u64,
}

fn default_clock_skew_secs() -> u64 {
    60
}

/// An external MCP server (local stdio or remote Streamable HTTP) configured by the owner as a reagent.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpReagentConfig {
    /// Local stdio MCP server command (mutually exclusive with `url`).
    #[serde(default)]
    pub command: Vec<String>,
    /// Remote Streamable HTTP MCP endpoint URL (`https://...`, or loopback `http://` for tests).
    #[serde(default)]
    pub url: Option<String>,
    /// Owner-configured command that prints a short-lived bearer token on stdout.
    /// Run by the core; never stored in config, never visible to models, never logged or recorded.
    #[serde(default)]
    pub token_command: Vec<String>,
    /// Environment variables allowlisted for `token_command` (Summonr's secrets remain refused).
    #[serde(default)]
    pub token_env: Vec<String>,
    /// Cache TTL in seconds for `token_command` output (default: 300, max: 3600).
    #[serde(default)]
    pub token_ttl_secs: Option<u64>,
    /// Static, non-secret HTTP headers sent on every request to a remote `url` server
    /// (for example `x-goog-user-project`). Credentials belong in `token_command`.
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub tools: std::collections::BTreeMap<String, McpToolConfig>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ColabConfig {
    /// Name of the remote MCP reagent in `mcp_reagents` pointing at Colab's MCP endpoint.
    pub mcp: String,
    /// Allowed root directory for `colab.upload` local files (absolute directory).
    pub upload_root: String,
    /// Allowed root directory for `colab.download` local files (absolute directory).
    pub download_root: String,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpToolConfig {
    /// Declared effect class (`read` or `write`; defaults to `write`).
    #[serde(default = "default_mcp_effect")]
    pub effect: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Target argument names for write tools. Omitted (`None`) means every
    /// argument is a write target (safe default); `[]` means payload-only.
    #[serde(default)]
    pub targets: Option<Vec<String>>,
}

fn default_mcp_effect() -> String {
    "write".into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SchemaMode {
    None,
    Prompt,
    Enforced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SeedMode {
    Ignored,
    Honored,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct AttunementLevel {
    pub schema: Option<SchemaMode>,
    pub seed: Option<SeedMode>,
    /// Learned or declared context window in tokens.
    #[serde(default, deserialize_with = "deserialize_provider_output_cap", skip_serializing_if = "Option::is_none")]
    pub context: Option<std::num::NonZeroU64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Attunement {
    #[serde(flatten)]
    pub base: AttunementLevel,
    #[serde(default)]
    pub models: std::collections::BTreeMap<String, AttunementLevel>,
}

/// A named model backend provider configured by the owner.
#[derive(Deserialize, Clone, Debug, PartialEq, Default, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    /// Protocol family: `openai` (default), `anthropic`, `ollama`, or
    /// `command` (a local program that answers a prompt).
    #[serde(default = "default_provider_kind")]
    pub kind: String,
    /// The server's URL. Required for every kind but `command`.
    #[serde(default)]
    pub url: String,
    /// Name of the environment variable holding the API key, if required.
    /// Summonr never stores raw API keys in config.yaml.
    pub api_key_env: Option<String>,
    /// Maximum generated tokens per request for an HTTP provider.
    #[serde(default, deserialize_with = "deserialize_provider_output_cap", skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<std::num::NonZeroU64>,
    /// Per-model context window sizes in tokens for an HTTP provider
    /// (exact model label, or `"*"` as a provider default).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub context: std::collections::BTreeMap<String, std::num::NonZeroU64>,
    /// Declared capabilities for an OpenAI-compatible or Ollama provider.
    pub attunement: Option<Attunement>,
    /// `kind: command`: the program to run (never through a shell).
    #[serde(default)]
    pub program: Option<String>,
    /// `kind: command`: arguments; `${model}` is the label after the
    /// provider name, `${prompt}` the prompt when `stdin: none`.
    #[serde(default)]
    pub args: Vec<String>,
    /// `kind: command`: absolute working directory (default: the system
    /// temporary directory).
    #[serde(default)]
    pub cwd: Option<String>,
    /// `kind: command`: environment variables passed through by name, as for
    /// `commands:`; Summonr's credentials are refused.
    #[serde(default)]
    pub env: Option<Vec<String>>,
    /// `kind: command`: `prompt` (default) writes the prompt to stdin;
    /// `none` passes it as `${prompt}` in `args` instead.
    #[serde(default)]
    pub stdin: Option<String>,
    /// `kind: command`: the most one call may take (default 600000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl ProviderConfig {
    /// Resolve declarations for the exact model label, with field-wise inheritance.
    pub fn resolved_attunement(&self, model: &str) -> Option<AttunementLevel> {
        let attunement = self.attunement.as_ref()?;
        let overrides = attunement.models.get(model).copied().unwrap_or_default();
        Some(AttunementLevel {
            schema: overrides.schema.or(attunement.base.schema),
            seed: overrides.seed.or(attunement.base.seed),
            context: overrides.context.or(attunement.base.context),
        })
    }

    /// Configured context window for `model` on this provider: exact `context:` entry,
    /// then `attunement` (per-model override, then base), then wildcard `context["*"]`.
    pub fn configured_context_window(&self, model: &str) -> Option<(u64, &'static str)> {
        if let Some(n) = self.context.get(model) {
            return Some((n.get(), "provider_config"));
        }
        if let Some(n) = self.resolved_attunement(model).and_then(|a| a.context) {
            return Some((n.get(), "attunement"));
        }
        if let Some(n) = self.context.get("*") {
            return Some((n.get(), "provider_config"));
        }
        None
    }
}

fn default_provider_kind() -> String {
    "openai".into()
}

fn deserialize_provider_output_cap<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<std::num::NonZeroU64>, D::Error> {
    std::num::NonZeroU64::deserialize(deserializer).map(Some)
}

/// Maximum per-command timeout for `commands.<name>.timeout_ms` (4 hours).
pub const MAX_CMD_TIMEOUT_MS: u64 = 14_400_000;

/// One scoped command the owner lets rituals invoke via the `cmd` reagent.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandConfig {
    /// The executable program (never passed to a shell).
    pub program: String,
    /// Argument templates. Plain arguments are passed verbatim; `${param}`
    /// or `--flag=${param}` placeholders are filled from validated `params`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Working directory (must be an absolute directory path).
    pub cwd: String,
    /// `read` (default) or `write`. `cmd.read` refuses `write` commands;
    /// `cmd.write` refuses `read` commands.
    #[serde(default = "default_cmd_effect")]
    pub effect: String,
    /// Parameter constraints keyed by parameter name.
    #[serde(default)]
    pub params: std::collections::BTreeMap<String, CommandParam>,
    /// Target parameter names for `write` commands. Omitted (`None`) means
    /// every parameter is a write target; `[]` means payload-only.
    #[serde(default)]
    pub targets: Option<Vec<String>>,
    /// When true, non-zero exit codes return `passed: false` instead of failing.
    #[serde(default)]
    pub allow_nonzero: bool,
    /// Optional configured `read` command name used to compute a resource
    /// digest when a `write` command is held as a petition.
    pub digest_command: Option<String>,
    /// Environment variables passed through from the core, by name. When
    /// set, the command gets exactly these (and never Summonr's secrets);
    /// when absent it inherits the core's environment minus those secrets.
    #[serde(default)]
    pub env: Option<Vec<String>>,
    /// Environment variables passed through only when set in the core's
    /// environment; an unset one is left out instead of refusing the command.
    /// Listing any also makes the environment an allowlist, as `env` does.
    #[serde(default)]
    pub env_optional: Vec<String>,
    /// A parameter written to the command's standard input instead of an
    /// argument. Unlike an argument it may span lines; it may not also
    /// appear in `args`, and it is required.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Optional per-command timeout in milliseconds (1..=14_400_000, up to 4 hours).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Constraints on one parameter of a configured `cmd` command.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandParam {
    /// Closed set of permitted values, if any.
    #[serde(rename = "enum", default)]
    pub options: Option<Vec<String>>,
    /// Maximum UTF-8 character length (default: 1024).
    pub max_length: Option<usize>,
    /// Allow values starting with `-` when passed as a standalone argument.
    #[serde(default)]
    pub allow_leading_dash: bool,
}

fn default_cmd_effect() -> String {
    "read".into()
}

/// One repository the owner lets rituals work on.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct RepoConfig {
    /// The main checkout.
    pub path: String,
    #[serde(default = "default_trunk")]
    pub trunk: String,
    #[serde(default = "default_remote")]
    pub remote: String,
    /// The test command `trial.run` may run, split into words (never a shell).
    pub test: Option<String>,
    /// Explicit environment variable names passed through to `trial.run`.
    #[serde(default)]
    pub test_env: Vec<String>,
    /// Ignored paths a worktree may lose when it is removed (e.g. `target/`).
    /// Any other ignored file keeps the worktree.
    #[serde(default)]
    pub disposable: Vec<String>,
    /// Optional existing absolute directory where `git.worktree_add` creates
    /// worktrees (`<worktree_root>/<branch-slug>`) instead of beside the main checkout.
    #[serde(default)]
    pub worktree_root: Option<String>,
}

fn default_trunk() -> String {
    "master".into()
}

fn default_remote() -> String {
    "origin".into()
}

fn normalize_url(raw: &str) -> String {
    let raw = raw.trim().trim_end_matches('/').to_string();
    if raw.starts_with("http://") || raw.starts_with("https://") {
        raw
    } else {
        format!("http://{raw}")
    }
}

/// A step's own `petition_ttl`: a duration greater than zero.
pub(crate) fn parse_step_petition_ttl(raw: &str) -> Result<u64, String> {
    match parse_duration(raw)? {
        0 => Err(format!("duration `{}` must be greater than zero", raw.trim())),
        ttl => Ok(ttl),
    }
}

fn validate_tool_targets(
    prefix: &str,
    effect: &str,
    targets: &[String],
    declared: Option<(&str, &std::collections::BTreeSet<String>)>,
) -> Result<(), String> {
    let is_non_write = if declared.is_some() {
        effect == "read"
    } else {
        matches!(effect, "read" | "pure")
    };
    if is_non_write && !targets.is_empty() {
        let kind = if declared.is_some() { "commands" } else { "tools" };
        return Err(format!("{prefix}: {effect} {kind} have no write targets"));
    }
    let mut seen = std::collections::HashSet::new();
    for t in targets {
        if t.trim().is_empty() {
            return Err(format!("{prefix}: target names must not be empty"));
        }
        if !seen.insert(t.as_str()) {
            return Err(format!("{prefix}: duplicate target `{t}`"));
        }
        if let Some((cmd_name, params)) = declared {
            if !params.contains(t) {
                return Err(format!(
                    "{prefix}: `{t}` is not a declared parameter of command `{cmd_name}`"
                ));
            }
        }
    }
    Ok(())
}

impl Config {
    /// The global `petition_ttl` in milliseconds, which is also the ceiling
    /// for a step's own `petition_ttl`. `None` means petitions do not expire.
    pub(crate) fn petition_ttl_ms(&self) -> Result<Option<u64>, String> {
        self.petition_ttl.as_deref().map(|raw| {
            parse_duration(raw).map_err(|e| format!("petition_ttl: {e}"))
        }).transpose()
    }

    /// When a petition filed at `now` expires. A step's own TTL (already
    /// checked against the ceiling at compile time) replaces the global one;
    /// the global one still bounds it, so a lowered ceiling is never exceeded.
    pub(crate) fn petition_expires_for(&self, now: i64, step_ttl: Option<u64>) -> Result<Option<i64>, String> {
        let global = self.petition_ttl_ms()?;
        let ttl = match (step_ttl, global) {
            (Some(step), Some(global)) => Some(step.min(global)),
            (step, global) => step.or(global),
        };
        ttl.map(|ttl| {
            i64::try_from(ttl).ok().and_then(|ttl| now.checked_add(ttl))
                .ok_or_else(|| "petition_ttl exceeds the supported timestamp range".to_owned())
        }).transpose()
    }

    pub(crate) fn petition_expires(&self, now: i64) -> Result<Option<i64>, String> {
        self.petition_expires_for(now, None)
    }

    pub fn load(paths: &Paths) -> Result<Config, String> {
        let p = paths.config.join("config.yaml");
        let cfg: Config = match std::fs::read_to_string(&p) {
            Ok(s) if s.trim().is_empty() => Config::default(),
            Ok(s) => serde_yaml::from_str(&s).map_err(|e| format!("{}: {e}", p.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(format!("cannot read {}: {e}", p.display())),
        };
        cfg.petition_expires(now_ms()).map_err(|e| format!("{}: {e}", p.display()))?;
        if let Some(auth) = &cfg.mcp_auth {
            if auth.issuer.trim().is_empty() || auth.audience.trim().is_empty() {
                return Err(format!("{}: mcp_auth requires non-empty issuer and audience", p.display()));
            }
            if auth.public_key.is_none() && auth.hs256_secret_env.is_none() {
                return Err(format!("{}: mcp_auth requires public_key or hs256_secret_env", p.display()));
            }
            if let Some(pk) = &auth.public_key {
                crate::keys::PublicKey::parse(pk)
                    .map_err(|e| format!("{}: invalid mcp_auth.public_key: {e}", p.display()))?;
            }
        }
        if let Some(sight) = &cfg.sight {
            use crate::reagents::sight_reagent::{DEFAULT_MAX_BYTES, DEFAULT_MAX_PER_STEP};
            if sight.max_bytes.is_some_and(|b| b > DEFAULT_MAX_BYTES)
                || sight.max_per_step.is_some_and(|n| n > DEFAULT_MAX_PER_STEP)
            {
                return Err(format!(
                    "{}: sight limits can only be lowered (max_bytes ≤ {DEFAULT_MAX_BYTES}, max_per_step ≤ {DEFAULT_MAX_PER_STEP})",
                    p.display()
                ));
            }
        }
        if let Some(bytes) = cfg.limits.data_bytes {
            use crate::stdlib::{MAX_DATA_BYTES, MIN_DATA_BYTES};
            if !(MIN_DATA_BYTES..=MAX_DATA_BYTES).contains(&bytes) {
                return Err(format!(
                    "{}: limits.data_bytes must be between {MIN_DATA_BYTES} (64 KiB) and {MAX_DATA_BYTES} (16 MiB), got {bytes}",
                    p.display()
                ));
            }
        }
        for (name, provider) in &cfg.providers {
            if provider.attunement.is_some() && !matches!(provider.kind.as_str(), "openai" | "ollama") {
                return Err(format!(
                    "{}: providers.{name}: attunement applies to openai and ollama providers",
                    p.display()
                ));
            }
            if provider.context.keys().any(|k| k.trim().is_empty()) {
                return Err(format!(
                    "{}: providers.{name}.context: model names must not be empty",
                    p.display()
                ));
            }
            if provider.kind == "command" {
                if provider.max_output_tokens.is_some() {
                    return Err(format!(
                        "{}: providers.{name}: max_output_tokens requires an HTTP model provider",
                        p.display()
                    ));
                }
                if !provider.context.is_empty() {
                    return Err(format!(
                        "{}: providers.{name}: context requires an HTTP model provider",
                        p.display()
                    ));
                }
                crate::command_backend::validate(name, provider, &cfg)
                    .map_err(|e| format!("{}: providers.{name}: {e}", p.display()))?;
            } else if provider.url.trim().is_empty() {
                return Err(format!("{}: providers.{name}: `url` is required for kind `{}`", p.display(), provider.kind));
            }
        }
        for model_id in &cfg.resident {
            let (provider, model) = crate::backend::split_model(model_id)
                .map_err(|e| format!("{}: resident: {e}", p.display()))?;
            if provider.trim().is_empty() || model.trim().is_empty() || model_id != model_id.trim() {
                return Err(format!(
                    "{}: resident: model `{model_id}` must be written backend/model without surrounding whitespace",
                    p.display()
                ));
            }
            let known_provider = matches!(provider, "ollama" | "openai" | "anthropic" | "mock")
                || cfg.providers.contains_key(provider);
            if !known_provider {
                return Err(format!(
                    "{}: resident: unknown provider `{provider}` in `{model_id}`; use ollama/, openai/, anthropic/, mock/, or a provider configured in `providers:`",
                    p.display()
                ));
            }
        }
        for (name, mcp) in &cfg.mcp_reagents {
            let has_cmd = !mcp.command.is_empty();
            let has_url = mcp.url.as_deref().is_some_and(|u| !u.trim().is_empty());
            if has_cmd == has_url {
                return Err(format!(
                    "{}: mcp_reagents.{name}: specify either `command` (stdio) or `url` (remote HTTP), not both",
                    p.display()
                ));
            }
            if let Some(raw_url) = &mcp.url {
                let parsed = url::Url::parse(raw_url).map_err(|e| {
                    format!("{}: mcp_reagents.{name}: invalid `url`: {e}", p.display())
                })?;
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    return Err(format!(
                        "{}: mcp_reagents.{name}: `url` must not contain credentials (use `token_command`)",
                        p.display()
                    ));
                }
                let is_loopback = matches!(
                    parsed.host_str(),
                    Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
                );
                if parsed.scheme() != "https" && !(parsed.scheme() == "http" && is_loopback) {
                    return Err(format!(
                        "{}: mcp_reagents.{name}: `url` must use https:// (or loopback http:// for local tests)",
                        p.display()
                    ));
                }
                if mcp.cwd.is_some() {
                    return Err(format!(
                        "{}: mcp_reagents.{name}: `cwd` applies only to stdio `command` servers",
                        p.display()
                    ));
                }
                for (header, value) in &mcp.headers {
                    if let Err(why) = check_static_mcp_header(header, value) {
                        return Err(format!("{}: mcp_reagents.{name}.headers.{header}: {why}", p.display()));
                    }
                }
            } else if !mcp.token_command.is_empty() || !mcp.token_env.is_empty() || mcp.token_ttl_secs.is_some() || !mcp.headers.is_empty() {
                return Err(format!(
                    "{}: mcp_reagents.{name}: `token_command`/`token_env`/`token_ttl_secs`/`headers` apply only to remote `url` servers",
                    p.display()
                ));
            }
            if let Some(ttl) = mcp.token_ttl_secs {
                if ttl == 0 || ttl > 3600 {
                    return Err(format!(
                        "{}: mcp_reagents.{name}: `token_ttl_secs` must be between 1 and 3600",
                        p.display()
                    ));
                }
            }
            for (tname, tool) in &mcp.tools {
                if let Some(targets) = &tool.targets {
                    validate_tool_targets(
                        &format!("{}: mcp_reagents.{name}.tools.{tname}.targets", p.display()),
                        &tool.effect,
                        targets,
                        None,
                    )?;
                }
            }
        }
        for (name, wasm) in &cfg.wasm_reagents {
            for (tname, tool) in &wasm.tools {
                if let Some(targets) = &tool.targets {
                    validate_tool_targets(
                        &format!("{}: wasm_reagents.{name}.tools.{tname}.targets", p.display()),
                        &tool.effect,
                        targets,
                        None,
                    )?;
                }
            }
        }
        for (name, cmd) in &cfg.commands {
            if let Some(targets) = &cmd.targets {
                let mut declared: std::collections::BTreeSet<String> =
                    cmd.params.keys().cloned().collect();
                if let Some(s) = &cmd.stdin {
                    declared.insert(s.clone());
                }
                for arg in &cmd.args {
                    let mut rest = arg.as_str();
                    while let Some(start) = rest.find("${") {
                        let after = &rest[start + 2..];
                        if let Some(end) = after.find('}') {
                            declared.insert(after[..end].to_string());
                            rest = &after[end + 1..];
                        } else {
                            break;
                        }
                    }
                }
                validate_tool_targets(
                    &format!("{}: commands.{name}.targets", p.display()),
                    &cmd.effect,
                    targets,
                    Some((name.as_str(), &declared)),
                )?;
            }
        }
        if let Some(colab) = &cfg.colab {
            match cfg.mcp_reagents.get(&colab.mcp) {
                Some(m) if m.url.as_deref().is_some_and(|u| !u.trim().is_empty()) => {
                    if m.tools.contains_key("get_runtime") {
                        return Err(format!(
                            "{}: mcp_reagents.{}.tools must not expose `get_runtime` (colab keeps connectionInfo.token internal)",
                            p.display(),
                            colab.mcp
                        ));
                    }
                }
                Some(_) => {
                    return Err(format!(
                        "{}: colab.mcp `{}` must be a remote HTTP MCP reagent (`url:`)",
                        p.display(),
                        colab.mcp
                    ));
                }
                None => {
                    return Err(format!(
                        "{}: colab.mcp `{}` is not declared under `mcp_reagents`",
                        p.display(),
                        colab.mcp
                    ));
                }
            }
            for (field, val) in [("upload_root", &colab.upload_root), ("download_root", &colab.download_root)] {
                let path = std::path::Path::new(val);
                if val.is_empty() || val.contains('\0') || !path.is_absolute() {
                    return Err(format!(
                        "{}: colab.{field} must be an absolute path",
                        p.display()
                    ));
                }
            }
        }
        for (key, cost) in &cfg.costs {
            parse_cost_microusd(cost).map_err(|e| format!("{}: costs.{key}: {e}", p.display()))?;
            match key.strip_prefix("cmd:") {
                Some(name) if !cfg.commands.contains_key(name) => {
                    return Err(format!("{}: costs.{key}: no command `{name}` under `commands:`", p.display()));
                }
                Some(_) => {}
                None => match key.split_once('.') {
                    Some((reagent, tool)) if !reagent.is_empty() && !tool.is_empty() => {}
                    _ => {
                        return Err(format!(
                            "{}: costs.{key}: name an operation (`reagent.tool`) or a command (`cmd:NAME`)",
                            p.display()
                        ))
                    }
                },
            }
        }
        cfg.shadow_costs
            .validate()
            .map_err(|e| format!("{}: {e}", p.display()))?;
        for (name, pool) in &cfg.pools {
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                return Err(format!("{}: pools.{name}: a pool name uses letters, digits, `-` or `_`", p.display()));
            }
            if !pool.has_any_budget() {
                return Err(format!(
                    "{}: pools.{name}: declare at least one of `cost`, `tokens`, `requests`, or `time`",
                    p.display()
                ));
            }
            pool.budget_microusd()
                .map_err(|e| format!("{}: pools.{name}.cost: {e}", p.display()))?;
            pool.time_ms()
                .map_err(|e| format!("{}: pools.{name}.time: {e}", p.display()))?;
            pool.window_ms()
                .map_err(|e| format!("{}: pools.{name}.every: {e}", p.display()))?;
            pool.expires_ms()
                .map_err(|e| format!("{}: pools.{name}.expires: {e}", p.display()))?;
            let mut seen_warn = std::collections::HashSet::new();
            for &pct in &pool.warn_at {
                if pct == 0 || pct > 100 {
                    return Err(format!(
                        "{}: pools.{name}.warn_at: threshold `{pct}` must be between 1 and 100",
                        p.display()
                    ));
                }
                if !seen_warn.insert(pct) {
                    return Err(format!(
                        "{}: pools.{name}.warn_at: duplicate threshold `{pct}`",
                        p.display()
                    ));
                }
            }
            if pool.owner.as_deref().is_some_and(|s| s.trim().is_empty()) {
                return Err(format!("{}: pools.{name}.owner: must not be empty", p.display()));
            }
            if pool.cost_center.as_deref().is_some_and(|s| s.trim().is_empty()) {
                return Err(format!("{}: pools.{name}.cost_center: must not be empty", p.display()));
            }
            if pool.familiars.iter().chain(&pool.rituals).any(|x| x.trim().is_empty()) {
                return Err(format!("{}: pools.{name}: empty familiar or ritual name", p.display()));
            }
        }
        for (name, cmd) in &cfg.commands {
            let mut seen: std::collections::BTreeSet<&str> =
                cmd.env.iter().flatten().map(String::as_str).collect();
            for var in &cmd.env_optional {
                if var.is_empty() || var.contains(['=', '\0']) {
                    return Err(format!(
                        "{}: commands.{name}: invalid `env_optional` name `{var}`; list variable names, not NAME=value",
                        p.display()
                    ));
                }
                if crate::git_reagent::is_sensitive_env(var, Some(&cfg)) {
                    return Err(format!(
                        "{}: commands.{name}: `env_optional` lists `{var}`, a credential Summonr never passes to commands",
                        p.display()
                    ));
                }
                if !seen.insert(var) {
                    return Err(format!(
                        "{}: commands.{name}: `{var}` is listed twice across `env` and `env_optional`",
                        p.display()
                    ));
                }
            }
            if let Some(ms) = cmd.timeout_ms {
                if ms == 0 {
                    return Err(format!(
                        "{}: commands.{name}: `timeout_ms` must be positive",
                        p.display()
                    ));
                }
                if ms > MAX_CMD_TIMEOUT_MS {
                    return Err(format!(
                        "{}: commands.{name}: `timeout_ms` ({ms}) exceeds maximum of {MAX_CMD_TIMEOUT_MS} ms (4 hours)",
                        p.display()
                    ));
                }
            }
        }
        for (name, repo) in &cfg.repos {
            if let Some(ref root) = repo.worktree_root {
                let rp = std::path::Path::new(root);
                if root.contains('\0') || !rp.is_absolute() || !std::fs::metadata(rp).is_ok_and(|m| m.is_dir()) {
                    return Err(format!(
                        "{}: repos.{name}.worktree_root: `{root}` must be an existing absolute directory",
                        p.display()
                    ));
                }
            }
            for entry in &repo.disposable {
                let trimmed = entry.trim().trim_end_matches('/');
                if trimmed.is_empty()
                    || trimmed.starts_with('/')
                    || trimmed.contains('\0')
                    || std::path::Path::new(trimmed)
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir))
                {
                    return Err(format!(
                        "{}: repos.{name}.disposable: `{entry}` must be a non-empty relative path without `..`",
                        p.display()
                    ));
                }
            }
        }
        crate::backend::register_config(&cfg);
        Ok(cfg)
    }

    /// Owner-configured `data.*` encoded JSON byte ceiling (default 1 MiB; 64 KiB..=16 MiB).
    pub fn data_bytes(&self) -> usize {
        self.limits
            .data_bytes
            .unwrap_or(crate::stdlib::DEFAULT_DATA_BYTES)
            .clamp(crate::stdlib::MIN_DATA_BYTES, crate::stdlib::MAX_DATA_BYTES)
    }

    /// `(max_bytes, max_per_step)` for images sent to a model step.
    pub fn sight_limits(&self) -> (u64, usize) {
        use crate::reagents::sight_reagent::{DEFAULT_MAX_BYTES, DEFAULT_MAX_PER_STEP};
        let s = self.sight.clone().unwrap_or_default();
        (
            s.max_bytes.map_or(DEFAULT_MAX_BYTES, |b| b.min(DEFAULT_MAX_BYTES)),
            s.max_per_step.map_or(DEFAULT_MAX_PER_STEP, |n| n.min(DEFAULT_MAX_PER_STEP)),
        )
    }

    pub fn ollama_url(&self) -> String {
        let raw = self
            .ollama_url
            .clone()
            .or_else(|| std::env::var("SUMMONR_OLLAMA_URL").ok())
            .or_else(|| std::env::var("OLLAMA_HOST").ok())
            .unwrap_or_else(|| "http://127.0.0.1:11434".into());
        normalize_url(&raw)
    }

    pub fn openai_url(&self) -> String {
        let raw = self
            .openai_url
            .clone()
            .or_else(|| self.providers.get("openai").map(|p| p.url.clone()))
            .or_else(|| std::env::var("SUMMONR_OPENAI_URL").ok())
            .or_else(|| std::env::var("OPENAI_BASE_URL").ok())
            .unwrap_or_else(|| "https://api.openai.com/v1".into());
        normalize_url(&raw)
    }

    pub fn anthropic_url(&self) -> String {
        let raw = self
            .anthropic_url
            .clone()
            .or_else(|| self.providers.get("anthropic").map(|p| p.url.clone()))
            .or_else(|| std::env::var("SUMMONR_ANTHROPIC_URL").ok())
            .or_else(|| std::env::var("ANTHROPIC_BASE_URL").ok())
            .unwrap_or_else(|| "https://api.anthropic.com/v1".into());
        normalize_url(&raw)
    }

    pub fn backend_url_for(&self, model_id: &str) -> String {
        match crate::backend::split_model(model_id) {
            Ok((b, _)) => match self.providers.get(b) {
                Some(p) => normalize_url(&p.url),
                None => match b {
                    "openai" => self.openai_url(),
                    "anthropic" => self.anthropic_url(),
                    _ => self.ollama_url(),
                },
            },
            Err(_) => self.ollama_url(),
        }
    }

    pub(crate) fn provider_output_cap(&self, model_id: &str) -> Option<u64> {
        let (provider, _) = crate::backend::split_model(model_id).ok()?;
        self.providers.get(provider)?.max_output_tokens.map(std::num::NonZero::get)
    }

    pub(crate) fn configured_context_window(&self, model_id: &str) -> Option<(u64, &'static str)> {
        let (provider, model) = crate::backend::split_model(model_id).ok()?;
        self.providers.get(provider)?.configured_context_window(model)
    }

    pub fn max_depth(&self) -> u32 {
        self.max_depth.unwrap_or(3)
    }

    /// Whether `model_id` is configured as a resident model (kept loaded across runs).
    pub fn is_resident(&self, model_id: &str) -> bool {
        self.resident.iter().any(|m| m == model_id)
    }

    /// The owner's declared price for one operation: `cmd:NAME` for a configured
    /// command, else `reagent.tool`. Returns the price's key and micro-dollars.
    pub fn operation_cost(&self, operation: &str, args: &serde_json::Value) -> Option<(String, u64)> {
        let command = matches!(operation, "cmd.read" | "cmd.write")
            .then(|| args["command"].as_str().map(|name| format!("cmd:{name}")))
            .flatten();
        command
            .into_iter()
            .chain(std::iter::once(operation.to_string()))
            .find_map(|key| {
                let price = parse_cost_microusd(self.costs.get(&key)?).ok()?;
                Some((key, price))
            })
    }

    /// Resolve owner-configured pricing for a model (`exact` -> `<provider>/*` -> `mock/*` $0 default).
    pub fn price_for(&self, model: &str) -> Option<PricingConfig> {
        if let Some(exact) = self.pricing.get(model) {
            return Some(exact.clone());
        }
        if let Some((provider, _)) = model.split_once('/') {
            if let Some(wild) = self.pricing.get(&format!("{provider}/*")) {
                return Some(wild.clone());
            }
            if provider == "mock" {
                return Some(PricingConfig {
                    input_per_mtok_usd: 0.0,
                    output_per_mtok_usd: 0.0,
                    cached_input_per_mtok_usd: None,
                });
            }
        }
        None
    }
}

#[cfg(test)]
mod pricing_tests {
    use super::*;

    #[test]
    fn parse_and_format_costs() {
        assert_eq!(parse_cost_microusd("$0.25").unwrap(), 250_000);
        assert_eq!(parse_cost_microusd("0.25").unwrap(), 250_000);
        assert_eq!(parse_cost_microusd("25c").unwrap(), 250_000);
        assert_eq!(parse_cost_microusd("$1.000001").unwrap(), 1_000_001);
        assert_eq!(parse_cost_microusd("0").unwrap(), 0);
        assert!(parse_cost_microusd("-1").is_err());
        assert!(parse_cost_microusd("").is_err());
        assert!(parse_cost_microusd("$0.1234567").is_err());
        assert_eq!(fmt_cost_microusd(250_000), "$0.25");
        assert_eq!(fmt_cost_microusd(4_200), "$0.0042");
        assert_eq!(fmt_cost_microusd(1_500_000), "$1.50");
    }

    #[test]
    fn price_for_precedence_and_integer_math() {
        let mut cfg = Config::default();
        cfg.pricing.insert(
            "openai/*".into(),
            PricingConfig {
                input_per_mtok_usd: 1.0,
                output_per_mtok_usd: 2.0,
                cached_input_per_mtok_usd: None,
            },
        );
        cfg.pricing.insert(
            "openai/gpt-4.1-mini".into(),
            PricingConfig {
                input_per_mtok_usd: 0.40,
                output_per_mtok_usd: 1.60,
                cached_input_per_mtok_usd: None,
            },
        );
        let exact = cfg.price_for("openai/gpt-4.1-mini").unwrap();
        assert_eq!(exact.input_per_mtok_usd, 0.40);
        // 1_000 input ($0.0004 = 400 µ$) + 500 output ($0.0008 = 800 µ$) = 1_200 µ$
        assert_eq!(exact.cost_microusd(1_000, 500).unwrap(), 1_200);
        let wild = cfg.price_for("openai/gpt-4.1").unwrap();
        assert_eq!(wild.input_per_mtok_usd, 1.0);
        assert_eq!(cfg.price_for("mock/keyword").unwrap().input_per_mtok_usd, 0.0);
        assert!(cfg.price_for("anthropic/claude-sonnet-4").is_none());

        let cached = PricingConfig {
            input_per_mtok_usd: 1.0,
            output_per_mtok_usd: 2.0,
            cached_input_per_mtok_usd: Some(0.1),
        };
        assert_eq!(cached.cost_microusd_with_cache(1_000, 800, 500).unwrap(), 1_280);
        assert_eq!(cached.cost_microusd_with_cache(1_000, 5_000, 0).unwrap(), 100);

        let shadow = ShadowCostConfig {
            petition_review_usd: Some(0.50),
            retry_usd: Some(0.05),
            validation_failure_usd: Some(0.25),
        };
        assert_eq!(shadow.cost_microusd(2, 3, 1), 1_400_000);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn static_mcp_headers_refuse_credentials_and_line_breaks() {
        assert!(check_static_mcp_header("x-goog-user-project", "summonr-colab").is_ok());
        for bad in ["Authorization", "cookie", "x-api-key", "x-goog-api-key", "X-Auth-Token", "client-secret", "bad header", ""] {
            assert!(check_static_mcp_header(bad, "v").is_err(), "{bad} should be refused");
        }
        assert!(check_static_mcp_header("x-goog-user-project", "a\r\nInjected: 1").is_err());
    }

    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("10m").unwrap(), 600_000);
        assert_eq!(parse_duration("500ms").unwrap(), 500);
        assert!(parse_duration("10").is_err());
        assert!(parse_duration("5 parsecs").is_err());
        assert!(parse_duration("18446744073709551615h").is_err());
    }

    #[test]
    fn formats_durations_for_humans() {
        assert_eq!(fmt_duration_ms(0), "0s");
        assert_eq!(fmt_duration_ms(500), "500ms");
        assert_eq!(fmt_duration_ms(45_000), "45s");
        assert_eq!(fmt_duration_ms(90_000), "1m 30s");
        assert_eq!(fmt_duration_ms(9_000_000), "2h 30m");
        assert_eq!(fmt_duration_ms(36_000_000), "10h");
        assert_eq!(fmt_duration_ms(3_661_000), "1h 1m 1s");
        assert_eq!(new_id("s").len(), 34);
    }

    fn load_yaml(yaml: &str) -> Result<Config, String> {
        let dir = std::env::temp_dir().join(new_id("summonr-cfg"));
        let paths = Paths { runtime: dir.join("run"), state: dir.join("state"), config: dir.join("config") };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(paths.config.join("config.yaml"), yaml).unwrap();
        let r = Config::load(&paths);
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    #[test]
    fn command_env_optional_is_checked_at_load() {
        let base = "commands:\n  c:\n    program: 'true'\n    cwd: /tmp\n";
        let cfg = load_yaml(&format!("{base}    env: [A]\n    env_optional: [B]\n")).unwrap();
        assert_eq!(cfg.commands["c"].env_optional, vec!["B".to_string()]);
        // Required stays the default: an existing config is unchanged.
        let cfg = load_yaml(&format!("{base}    env: [A]\n")).unwrap();
        assert!(cfg.commands["c"].env_optional.is_empty());
        // (d) sensitive names are refused, whether built in or configured.
        for name in ["SUMMONR_KEY_PASSPHRASE", "OPENAI_API_KEY", "GIT_CONFIG_KEY_0"] {
            let e = load_yaml(&format!("{base}    env_optional: [{name}]\n")).unwrap_err();
            assert!(e.contains("commands.c") && e.contains(name), "{name}: {e}");
        }
        let e = load_yaml(&format!(
            "http_auth:\n  svc: {{origin: 'https://x.example', header: Authorization, token_env: SVC_TOKEN}}\n{base}    env_optional: [SVC_TOKEN]\n"
        ))
        .unwrap_err();
        assert!(e.contains("SVC_TOKEN"), "{e}");
        for bad in ["'A=B'", "''"] {
            let e = load_yaml(&format!("{base}    env_optional: [{bad}]\n")).unwrap_err();
            assert!(e.contains("env_optional"), "{bad}: {e}");
        }
        // A name may not be both required and optional, nor repeated.
        let e = load_yaml(&format!("{base}    env: [A]\n    env_optional: [A]\n")).unwrap_err();
        assert!(e.contains("`A`"), "{e}");
        let e = load_yaml(&format!("{base}    env_optional: [B, B]\n")).unwrap_err();
        assert!(e.contains("`B`"), "{e}");
    }

    #[test]
    fn resident_config_validates_and_defaults_empty() {
        let empty = load_yaml("").unwrap();
        assert!(empty.resident.is_empty());
        assert!(!empty.is_resident("ollama/m"));

        let ok = load_yaml(
            "providers:\n  gpu:\n    kind: ollama\n    url: http://127.0.0.1:11434\nresident: [ollama/qwen3:8b, gpu/llama3]\n",
        )
        .unwrap();
        assert_eq!(ok.resident, vec!["ollama/qwen3:8b", "gpu/llama3"]);
        assert!(ok.is_resident("ollama/qwen3:8b"));
        assert!(ok.is_resident("gpu/llama3"));
        assert!(!ok.is_resident("ollama/other"));

        for bad in ["qwen3:8b", "/m", "ollama/", " ollama/m", "ollama/ "] {
            let err = load_yaml(&format!("resident: [\"{bad}\"]\n")).unwrap_err();
            assert!(err.contains("resident"), "{bad}: {err}");
        }

        let err = load_yaml("resident: [mystery/m]\n").unwrap_err();
        assert!(
            err.contains("resident") && err.contains("unknown provider `mystery`"),
            "{err}"
        );
    }

    #[test]
    fn config_lowers_limits() {
        use crate::reagents::sight_reagent::{DEFAULT_MAX_BYTES, DEFAULT_MAX_PER_STEP};
        assert_eq!(Config::default().sight_limits(), (DEFAULT_MAX_BYTES, DEFAULT_MAX_PER_STEP));
        let cfg = load_yaml("sight: {max_bytes: 4194304, max_per_step: 4}\n").unwrap();
        assert_eq!(cfg.sight_limits(), (4_194_304, 4));
        let cfg = load_yaml("sight: {max_per_step: 2}\n").unwrap();
        assert_eq!(cfg.sight_limits(), (DEFAULT_MAX_BYTES, 2));
    }

    #[test]
    fn config_data_bytes_bounds() {
        use crate::stdlib::{DEFAULT_DATA_BYTES, MAX_DATA_BYTES, MIN_DATA_BYTES};
        assert_eq!(Config::default().data_bytes(), DEFAULT_DATA_BYTES);
        assert_eq!(
            load_yaml("limits: {data_bytes: 65536}\n").unwrap().data_bytes(),
            MIN_DATA_BYTES
        );
        assert_eq!(
            load_yaml("limits: {data_bytes: 16777216}\n").unwrap().data_bytes(),
            MAX_DATA_BYTES
        );
        assert_eq!(
            load_yaml("limits: {data_bytes: 4194304}\n").unwrap().data_bytes(),
            4_194_304
        );
        for bad in ["limits: {data_bytes: 65535}\n", "limits: {data_bytes: 16777217}\n", "limits: {data_bytes: 0}\n"] {
            let err = load_yaml(bad).unwrap_err();
            assert!(err.contains("limits.data_bytes"), "{bad}: {err}");
        }
        // Unknown fields under limits are refused.
        assert!(load_yaml("limits: {unknown: 1}\n").is_err());
    }

    #[test]
    fn config_cannot_raise_limits() {
        for yaml in ["sight: {max_bytes: 10485761}\n", "sight: {max_per_step: 9}\n"] {
            let e = load_yaml(yaml).unwrap_err();
            assert!(e.contains("sight limits can only be lowered"), "{e}");
        }
        load_yaml("sight: {max_bytes: 10485760, max_per_step: 8}\n").unwrap();
    }

    #[test]
    fn provider_output_cap_must_be_a_positive_integer() {
        let provider = "providers:\n  cap-config: {url: 'http://localhost:9'";
        for value in ["0", "-1", "1.5", "1.0", "'1024'", "true", "null", "[]"] {
            let yaml = format!("{provider}, max_output_tokens: {value}}}");
            let error = load_yaml(&yaml).unwrap_err();
            assert!(error.contains("max_output_tokens"), "{value}: {error}");
        }
        assert!(load_yaml(&format!("{provider}, max_output_token: 1}}")).is_err());
        load_yaml(&format!("{provider}, max_output_tokens: 1}}")).unwrap();
        load_yaml(&format!("{provider}}}")).unwrap();
    }

    #[test]
    fn attunement_parses_provider_and_model_levels() {
        let cfg = load_yaml(r#"
providers:
  attunement-levels:
    kind: ollama
    url: http://localhost:9
    attunement:
      schema: prompt
      seed: honored
      models:
        qwen: {seed: ignored}
        org/other: {schema: none}
"#).unwrap();
        let provider = &cfg.providers["attunement-levels"];
        assert_eq!(
            provider.resolved_attunement("qwen"),
            Some(AttunementLevel { schema: Some(SchemaMode::Prompt), seed: Some(SeedMode::Ignored), context: None }),
        );
        assert_eq!(
            provider.resolved_attunement("other"),
            Some(AttunementLevel { schema: Some(SchemaMode::Prompt), seed: Some(SeedMode::Honored), context: None }),
        );
        assert_eq!(
            provider.resolved_attunement("org/other"),
            Some(AttunementLevel { schema: Some(SchemaMode::None), seed: Some(SeedMode::Honored), context: None }),
        );
    }

    #[test]
    fn provider_context_window_parses_and_validates() {
        let cfg = load_yaml(r#"
providers:
  anth:
    kind: anthropic
    url: 'http://localhost:9'
    context:
      claude-sonnet: 200000
      "*": 100000
  local:
    kind: ollama
    url: 'http://localhost:11434'
    attunement:
      context: 8192
      models:
        qwen: {context: 32768}
"#).unwrap();
        assert_eq!(cfg.configured_context_window("anth/claude-sonnet"), Some((200_000, "provider_config")));
        assert_eq!(cfg.configured_context_window("anth/other"), Some((100_000, "provider_config")));
        assert_eq!(cfg.configured_context_window("local/qwen"), Some((32_768, "attunement")));
        assert_eq!(cfg.configured_context_window("local/other"), Some((8_192, "attunement")));

        // Zero or empty model name or command provider context is rejected.
        assert!(load_yaml("providers:\n  p: {url: 'http://localhost:9', context: {m: 0}}").is_err());
        assert!(load_yaml("providers:\n  p: {url: 'http://localhost:9', context: {'': 4096}}").is_err());
        assert!(load_yaml("providers:\n  p: {kind: command, program: /bin/true, context: {m: 4096}}").is_err());
    }

    #[test]
    fn config_rejects_unknown_duplicate_or_read_targets() {
        // Unknown parameter in commands.<name>.targets -> refused.
        let err = load_yaml(r#"
commands:
  deploy:
    program: /bin/echo
    args: ["${service}"]
    cwd: /tmp
    effect: write
    targets: [nonexistent]
"#).unwrap_err();
        assert!(err.contains("not a declared parameter"), "{err}");

        // Declared parameter in commands.<name>.targets -> accepted.
        load_yaml(r#"
commands:
  deploy:
    program: /bin/echo
    args: ["${service}", "${note}"]
    cwd: /tmp
    effect: write
    targets: [service]
"#).unwrap();

        // Duplicate target or non-empty target on read command/MCP/Wasm -> refused.
        assert!(load_yaml("commands:\n  c: {program: /bin/echo, args: ['${a}'], cwd: /tmp, effect: write, targets: [a, a]}\n").is_err());
        assert!(load_yaml("commands:\n  c: {program: /bin/echo, args: ['${a}'], cwd: /tmp, effect: read, targets: [a]}\n").is_err());
        assert!(load_yaml("mcp_reagents:\n  m: {command: ['true'], tools: {t: {effect: write, targets: [x, x]}}}\n").is_err());
        assert!(load_yaml("mcp_reagents:\n  m: {command: ['true'], tools: {t: {effect: read, targets: [x]}}}\n").is_err());
        assert!(load_yaml("wasm_reagents:\n  w: {module: /tmp/a.wasm, sha256: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', tools: {t: {effect: pure, targets: [x]}}}\n").is_err());
    }

    #[test]
    fn attunement_rejects_unknown_key() {
        for profile in ["{schema_mode: x}", "{models: {qwen: {schema_mode: x}}}"] {
            let error = load_yaml(&format!(
                "providers:\n  test-provider: {{url: 'http://localhost:9', attunement: {profile}}}",
            )).unwrap_err();
            assert!(error.contains("unknown field") && error.contains("schema_mode"), "{error}");
        }
    }

    #[test]
    fn attunement_rejects_unknown_value() {
        for (profile, value) in [
            ("{schema: strict}", "strict"),
            ("{seed: maybe}", "maybe"),
            ("{models: {qwen: {schema: strict}}}", "strict"),
        ] {
            let error = load_yaml(&format!(
                "providers:\n  test-provider: {{url: 'http://localhost:9', attunement: {profile}}}",
            )).unwrap_err();
            assert!(error.contains("unknown variant") && error.contains(value), "{error}");
        }
    }

    #[test]
    fn attunement_only_on_openai_and_ollama() {
        for kind in ["anthropic", "command"] {
            let error = load_yaml(&format!(
                "providers:\n  test-provider: {{kind: {kind}, url: 'http://localhost:9', attunement: {{}}}}",
            )).unwrap_err();
            assert!(error.contains("attunement applies to openai and ollama providers"), "{error}");
        }
        load_yaml("providers:\n  attunement-default-kind: {url: 'http://localhost:9', attunement: {schema: enforced}}").unwrap();
    }

    #[test]
    fn no_attunement_is_undeclared() {
        let cfg = load_yaml("providers:\n  attunement-absent: {url: 'http://localhost:9'}").unwrap();
        assert_eq!(cfg.providers["attunement-absent"].resolved_attunement("qwen"), None);
        assert!(!cfg.providers.contains_key("openai"));
    }

    #[test]
    fn attunement_modes_are_ordered_by_capability() {
        assert!(SchemaMode::None < SchemaMode::Prompt);
        assert!(SchemaMode::Prompt < SchemaMode::Enforced);
        assert!(SeedMode::Ignored < SeedMode::Honored);
    }

    #[test]
    fn formatting() {
        assert_eq!(fmt_dur(72_000), "01:12");
        assert_eq!(thousands(1234567), "1,234,567");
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
    fn lookup_passwd_resolves_root_and_handles_missing_and_nul() {
        let root = lookup_passwd("root").unwrap().expect("root user should exist");
        assert_eq!(root.uid, 0);
        assert!(!root.home.is_empty());
        assert_eq!(lookup_passwd("summonr-no-such-user-9f8e7d6c").unwrap(), None);
        assert!(lookup_passwd("bad\0user").is_err());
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

/// A static header for a remote MCP server must be a plain, non-secret value:
/// a valid header name, no line breaks, and never a credential or a header the
/// client manages itself.
pub(crate) fn check_static_mcp_header(name: &str, value: &str) -> Result<(), String> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("header names may contain only letters, digits and `-`".into());
    }
    let lower = name.to_ascii_lowercase();
    const MANAGED: &[&str] = &["authorization", "proxy-authorization", "cookie", "content-type", "content-length", "accept", "host", "mcp-session-id"];
    if MANAGED.contains(&lower.as_str()) {
        return Err(format!("`{name}` is set by Summonr or carries credentials; use `token_command` for credentials"));
    }
    if ["key", "token", "secret", "password", "auth"].iter().any(|w| lower.contains(w)) {
        return Err(format!("`{name}` looks like a credential; static headers are stored in plain config, so use `token_command` instead"));
    }
    if value.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
        return Err("header values may not contain line breaks".into());
    }
    Ok(())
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

pub(crate) fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// Write an executable script via a short-lived child process so the test
/// process itself never opens a write file descriptor to the target inode.
///
/// On Linux, a multithreaded test process calling `std::fs::write` races with
/// concurrent `fork()` calls in other test threads: a forked child inherits the
/// open write fd until `execve()`, causing `execve()` of the freshly written
/// script to fail with `ETXTBSY` ("Text file busy"). Doing the open/write/close
/// and `chmod` inside a waited child process guarantees `i_writecount == 0`
/// before this function returns.
#[cfg(test)]
pub(crate) fn write_executable(path: &std::path::Path, content: &str) {
    write_executable_mode(path, content, "0755");
}

#[cfg(test)]
pub(crate) fn write_executable_mode(path: &std::path::Path, content: &str, mode: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("/bin/sh")
        .env("PATH", "/usr/bin:/bin")
        .args([
            "-c",
            "rm -f \"$1\" && cat > \"$1\" && chmod \"$2\" \"$1\"",
            "_",
            &path.to_string_lossy(),
            mode,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn writer for {}: {e}", path.display()));
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(content.as_bytes())
            .unwrap_or_else(|e| panic!("failed writing {}: {e}", path.display()));
    }
    let out = child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("failed waiting for writer for {}: {e}", path.display()));
    assert!(
        out.status.success(),
        "writer for {} failed ({}): {}",
        path.display(),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}
