//! Zero-migration atomic JSON sidecar storage (`0o700` dir, `0o600` temp file
//! with `PID + AtomicU64` + `create_new(true)`, symlink refusal) and S7 secret
//! redaction for persisted records (`state/banes/`, `state/cantrips/`,
//! `state/writs/`) and Layer 0 reads.

use crate::rpc::RpcErr;
use crate::util::ensure_private_dir;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Maximum size of any sidecar JSON file we will read into memory (256 KiB).
pub const MAX_SIDECAR_FILE_BYTES: u64 = 256 * 1024;
/// Maximum recursion depth when redacting nested JSON values.
pub const MAX_REDACT_DEPTH: usize = 32;
/// Maximum persisted summary length after S7 redaction.
pub const MAX_SUMMARY_BYTES: usize = 1024;

/// Validate a sidecar record ID so it can never escape its directory.
pub fn validate_record_id(id: &str, kind: &str) -> Result<(), RpcErr> {
    if id.is_empty() || id.len() > 96 {
        return Err(RpcErr::invalid(format!(
            "{kind} id must be 1..=96 ASCII identifier characters"
        )));
    }
    if id.contains("..") || id.contains('/') || id.contains('\\') || id.contains('\0') {
        return Err(RpcErr::invalid(format!(
            "{kind} id `{id}` contains forbidden path characters"
        )));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(RpcErr::invalid(format!(
            "{kind} id `{id}` must contain only ASCII letters, digits, `-`, or `_`"
        )));
    }
    Ok(())
}

/// Refuse symlinks at `path` (if `path` exists).
pub fn refuse_symlink(path: &Path) -> Result<(), RpcErr> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(RpcErr::invalid(format!(
                    "refusing symlink at {}",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RpcErr::invalid(format!(
            "cannot inspect {}: {e}",
            path.display()
        ))),
    }
}

/// Ensure a sidecar subdirectory exists under `state_dir` with `0o700` perms,
/// refusing symlinks on both `state_dir` and `state_dir/<sub_dir>`.
pub fn ensure_sidecar_dir(state_dir: &Path, sub_dir: &str) -> Result<PathBuf, RpcErr> {
    validate_record_id(sub_dir, "sidecar directory")?;
    refuse_symlink(state_dir)?;
    ensure_private_dir(state_dir).map_err(RpcErr::invalid)?;
    let dir = state_dir.join(sub_dir);
    refuse_symlink(&dir)?;
    ensure_private_dir(&dir).map_err(RpcErr::invalid)?;
    Ok(dir)
}

struct TempFileGuard(PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Atomically write `value` as pretty JSON to `dir/<id>.json` using a `0o600`
/// `create_new(true)` temporary file named with `PID + AtomicU64`, `sync_all`,
/// symlink refusal on the target path, and `rename`.
pub fn write_atomic_json<T: Serialize>(
    state_dir: &Path,
    sub_dir: &str,
    id: &str,
    value: &T,
) -> Result<PathBuf, RpcErr> {
    validate_record_id(id, sub_dir)?;
    let dir = ensure_sidecar_dir(state_dir, sub_dir)?;
    let target = dir.join(format!("{id}.json"));
    refuse_symlink(&target)?;

    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| RpcErr::invalid(format!("cannot encode {sub_dir} record: {e}")))?;
    if bytes.len() as u64 > MAX_SIDECAR_FILE_BYTES {
        return Err(RpcErr::invalid(format!(
            "{sub_dir} record exceeds {MAX_SIDECAR_FILE_BYTES} bytes"
        )));
    }

    let pid = std::process::id();
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(".tmp-{id}-{pid}-{seq}.json"));
    refuse_symlink(&tmp_path)?;

    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|e| RpcErr::invalid(format!("cannot stage {}: {e}", tmp_path.display())))?;
    let guard = TempFileGuard(tmp_path);

    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| RpcErr::invalid(format!("cannot write {}: {e}", target.display())))?;
    drop(file);

    // Re-check target right before rename to close TOCTOU against symlinks.
    refuse_symlink(&target)?;
    std::fs::rename(&guard.0, &target)
        .map_err(|e| RpcErr::invalid(format!("cannot publish {}: {e}", target.display())))?;
    let _ = std::fs::File::open(&dir).and_then(|d| d.sync_all());
    Ok(target)
}

/// Atomically write `value` as pretty JSON directly under `state_dir/<name>.json`
/// (e.g. `state/apert.json`) using a `0o700` dir, `0o600` `create_new(true)`
/// temporary file named with `PID + AtomicU64`, `sync_all`, symlink refusal on
/// both `state_dir` and target, and atomic `rename`.
pub fn write_atomic_root_json<T: Serialize>(
    state_dir: &Path,
    name: &str,
    value: &T,
) -> Result<PathBuf, RpcErr> {
    validate_record_id(name, "sidecar file")?;
    refuse_symlink(state_dir)?;
    ensure_private_dir(state_dir).map_err(RpcErr::invalid)?;
    let target = state_dir.join(format!("{name}.json"));
    refuse_symlink(&target)?;

    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| RpcErr::invalid(format!("cannot encode {name} record: {e}")))?;
    if bytes.len() as u64 > MAX_SIDECAR_FILE_BYTES {
        return Err(RpcErr::invalid(format!(
            "{name} record exceeds {MAX_SIDECAR_FILE_BYTES} bytes"
        )));
    }

    let pid = std::process::id();
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = state_dir.join(format!(".tmp-{name}-{pid}-{seq}.json"));
    refuse_symlink(&tmp_path)?;

    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|e| RpcErr::invalid(format!("cannot stage {}: {e}", tmp_path.display())))?;
    let guard = TempFileGuard(tmp_path);

    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| RpcErr::invalid(format!("cannot write {}: {e}", target.display())))?;
    drop(file);

    refuse_symlink(&target)?;
    std::fs::rename(&guard.0, &target)
        .map_err(|e| RpcErr::invalid(format!("cannot publish {}: {e}", target.display())))?;
    let _ = std::fs::File::open(state_dir).and_then(|d| d.sync_all());
    Ok(target)
}

/// Safely open, read, and deserialize a single sidecar JSON file atomically
/// with `O_NOFOLLOW`, refusing symlinks, non-regular files, and oversized files.
pub fn read_json_file<T: DeserializeOwned>(path: &Path) -> Result<T, RpcErr> {
    use std::io::Read;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                RpcErr::invalid(format!("refusing symlink at {}", path.display()))
            } else if e.kind() == std::io::ErrorKind::NotFound {
                RpcErr::not_found(format!("cannot open {}: {e}", path.display()))
            } else {
                RpcErr::invalid(format!("cannot open {}: {e}", path.display()))
            }
        })?;
    let meta = file
        .metadata()
        .map_err(|e| RpcErr::invalid(format!("cannot stat {}: {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(RpcErr::invalid(format!(
            "expected regular file at {}",
            path.display()
        )));
    }
    if meta.len() > MAX_SIDECAR_FILE_BYTES {
        return Err(RpcErr::invalid(format!(
            "sidecar file {} exceeds {MAX_SIDECAR_FILE_BYTES} bytes",
            path.display()
        )));
    }
    let mut buf = Vec::new();
    file.take(MAX_SIDECAR_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| RpcErr::invalid(format!("cannot read {}: {e}", path.display())))?;
    if buf.len() as u64 > MAX_SIDECAR_FILE_BYTES {
        return Err(RpcErr::invalid(format!(
            "sidecar file {} exceeds {MAX_SIDECAR_FILE_BYTES} bytes",
            path.display()
        )));
    }
    serde_json::from_slice(&buf)
        .map_err(|e| RpcErr::invalid(format!("invalid JSON in {}: {e}", path.display())))
}

/// List and deserialize all non-hidden `.json` sidecar files under
/// `state_dir/<sub_dir>`, skipping temp files and refusing symlinks.
pub fn list_json_files<T: DeserializeOwned>(
    state_dir: &Path,
    sub_dir: &str,
    prefix_filter: Option<&str>,
    max_entries: usize,
) -> Result<Vec<T>, RpcErr> {
    validate_record_id(sub_dir, "sidecar directory")?;
    let dir = state_dir.join(sub_dir);
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(RpcErr::invalid(format!(
                    "refusing symlink at {}",
                    dir.display()
                )));
            }
            if !meta.file_type().is_dir() {
                return Ok(Vec::new());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(RpcErr::invalid(format!(
                "cannot inspect {}: {e}",
                dir.display()
            )))
        }
    }
    let mut paths = Vec::new();
    let rd = std::fs::read_dir(&dir)
        .map_err(|e| RpcErr::invalid(format!("cannot read {}: {e}", dir.display())))?;
    for entry in rd {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') || !name_str.ends_with(".json") {
            continue;
        }
        if let Some(pref) = prefix_filter {
            if !name_str.starts_with(pref) {
                continue;
            }
        }
        paths.push(entry.path());
    }
    paths.sort();
    let mut out = Vec::new();
    for path in paths.into_iter().take(max_entries) {
        // Fail closed on any live or dangling symlink inside the sidecar directory.
        refuse_symlink(&path)?;
        if let Ok(item) = read_json_file::<T>(&path) {
            out.push(item);
        }
    }
    Ok(out)
}

// ----------------------------------------------------------------- S7 redaction

const S7_PLACEHOLDER: &str = "[REDACTED:S7]";

const SECRET_TOKEN_PREFIXES: &[&str] = &[
    "sk-",
    "sk_live_",
    "sk_test_",
    "pk_live_",
    "pk_test_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "AKIA",
    "ASIA",
    "AIza",
    "ya29.",
    "hf_",
    "npm_",
    "pypi-",
    "sq0atp-",
    "sq0csp-",
    "ed25519:",
    "s7_canary_",
    "S7_CANARY_",
    "SECRET_",
    "CANARY_SECRET_",
];

const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "api_key",
    "apikey",
    "api-key",
    "token",
    "access_token",
    "refresh_token",
    "private_key",
    "client_secret",
    "credential",
    "credentials",
    "authorization",
    "bearer",
    "auth_token",
    "session_key",
];

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=' | b':')
}

/// Deterministically redact S7 secrets (API keys, tokens, bearer headers,
/// PEM private keys, key=value credentials, JWTs, secret canaries) from
/// untrusted or persisted text. Applied on BOTH write and read.
pub fn redact_s7_text(input: &str) -> String {
    // Strip NUL bytes and control characters (except \n and \t).
    let cleaned: String = input
        .chars()
        .filter(|&c| c != '\0' && (!c.is_control() || c == '\n' || c == '\t'))
        .collect();

    // 1. Strip PEM private key blocks.
    let mut text = strip_pem_blocks(&cleaned);

    // 2. Redact URL userinfo credentials (`://user:pass@host`).
    text = redact_url_userinfo(&text);

    // 3. Redact Bearer / Basic authorization tokens.
    text = redact_auth_schemes(&text);

    // 4. Redact key=value / key: value secret assignments.
    text = redact_kv_secrets(&text);

    // 5. Redact prefixed secret tokens and JWTs.
    text = redact_prefixed_tokens(&text);

    // 6. Bound output length cleanly on a UTF-8 char boundary.
    if text.len() > MAX_SUMMARY_BYTES {
        let mut end = MAX_SUMMARY_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...[truncated]");
    }
    text
}

fn redact_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme_idx = scheme_pos + 3;
        out.push_str(&rest[..after_scheme_idx]);
        let after_scheme = &rest[after_scheme_idx..];
        let auth_end = after_scheme
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\''))
            .unwrap_or(after_scheme.len());
        let authority = &after_scheme[..auth_end];
        if let Some(at_pos) = authority.rfind('@') {
            if at_pos > 0 {
                out.push_str(S7_PLACEHOLDER);
                out.push('@');
                out.push_str(&authority[at_pos + 1..]);
                rest = &after_scheme[auth_end..];
                continue;
            }
        }
        rest = after_scheme;
    }
    out.push_str(rest);
    out
}

fn strip_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("-----BEGIN ") {
        out.push_str(&rest[..start]);
        let after_begin = &rest[start..];
        if let Some(end_marker) = after_begin.find("-----END ") {
            let tail = &after_begin[end_marker..];
            let block_end = tail
                .find("-----")
                .and_then(|p1| tail[p1 + 5..].find("-----").map(|p2| end_marker + p1 + 5 + p2 + 5))
                .unwrap_or(after_begin.len());
            out.push_str(S7_PLACEHOLDER);
            rest = &after_begin[block_end..];
        } else {
            out.push_str(S7_PLACEHOLDER);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

fn redact_auth_schemes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &lower[i..];
        let matched = if rem.starts_with("bearer ") {
            Some(7)
        } else if rem.starts_with("basic ") {
            Some(6)
        } else {
            None
        };
        if let Some(prefix_len) = matched {
            // Check word boundary before scheme.
            let boundary_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            if boundary_ok {
                out.push_str(&input[i..i + prefix_len]);
                let mut j = i + prefix_len;
                while j < bytes.len() && bytes[j] == b' ' {
                    out.push(' ');
                    j += 1;
                }
                let tok_start = j;
                while j < bytes.len() && is_token_char(bytes[j]) {
                    j += 1;
                }
                if j > tok_start {
                    out.push_str(S7_PLACEHOLDER);
                    i = j;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_kv_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let mut i = 0;
    while i < bytes.len() {
        let boundary_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if boundary_ok {
            if let Some(&key) = SENSITIVE_KEYS.iter().find(|k| lower[i..].starts_with(**k)) {
                let after_key = i + key.len();
                let mut j = after_key;
                // Allow JSON/YAML quoted keys such as `"password": "secret"`.
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    j += 1;
                }
                while j < bytes.len() && bytes[j] == b' ' {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'=' || bytes[j] == b':') {
                    let sep = j;
                    j += 1;
                    while j < bytes.len() && bytes[j] == b' ' {
                        j += 1;
                    }
                    // Consume optional quote and value (honoring backslash escapes).
                    let val_end = if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let quote = bytes[j];
                        let mut k = j + 1;
                        while k < bytes.len() {
                            if bytes[k] == b'\\' && k + 1 < bytes.len() {
                                k += 2;
                                continue;
                            }
                            if bytes[k] == quote {
                                k += 1;
                                break;
                            }
                            k += 1;
                        }
                        k
                    } else {
                        let mut k = j;
                        while k < bytes.len()
                            && !bytes[k].is_ascii_whitespace()
                            && !matches!(bytes[k], b',' | b';' | b')' | b']' | b'}')
                        {
                            k += 1;
                        }
                        k
                    };
                    if val_end > j {
                        out.push_str(&input[i..=sep]);
                        if j > sep + 1 {
                            out.push(' ');
                        }
                        out.push_str(S7_PLACEHOLDER);
                        i = val_end;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_prefixed_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let boundary_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if boundary_ok {
            let rem = &input[i..];
            let matched_prefix = SECRET_TOKEN_PREFIXES
                .iter()
                .find(|p| rem.starts_with(**p))
                .copied();
            if let Some(pref) = matched_prefix {
                let mut j = i + pref.len();
                while j < bytes.len() && is_token_char(bytes[j]) {
                    j += 1;
                }
                if j > i + pref.len() {
                    out.push_str(S7_PLACEHOLDER);
                    i = j;
                    continue;
                }
            }
            // JWT-like token: eyJ<part1>.<part2>.<part3>
            if rem.starts_with("eyJ") {
                let mut j = i;
                while j < bytes.len() && is_token_char(bytes[j]) {
                    j += 1;
                }
                let tok = &input[i..j];
                if tok.len() >= 24 && tok.split('.').count() == 3 {
                    out.push_str(S7_PLACEHOLDER);
                    i = j;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Recursively S7-redact all string values in a JSON tree (bounded depth).
pub fn redact_s7_value(value: &mut Value, depth: usize) {
    if depth >= MAX_REDACT_DEPTH {
        *value = Value::String(S7_PLACEHOLDER.to_string());
        return;
    }
    match value {
        Value::String(s) => {
            *s = redact_s7_text(s);
        }
        Value::Array(arr) => {
            for item in arr {
                redact_s7_value(item, depth + 1);
            }
        }
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                let kl = k.to_ascii_lowercase();
                if SENSITIVE_KEYS.iter().any(|sk| kl == *sk) {
                    *v = Value::String(S7_PLACEHOLDER.to_string());
                } else {
                    redact_s7_value(v, depth + 1);
                }
            }
        }
        _ => {}
    }
}
