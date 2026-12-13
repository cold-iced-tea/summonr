//! The `colab` reagent: keeps Colab runtime proxy tokens strictly internal
//! (never exposed to models, records, epitaphs, or cassettes) and provides
//! bounded retry/reattach loops for `create_runtime` and `execute_code` on top
//! of an owner-configured remote Colab MCP server.

use crate::mcp_reagent;
use crate::reagent::{self, Authority, Fail, Reagent, ToolSpec};
use crate::ritual::{closed_obj, nullable, Ty};
use crate::util::{sha256_hex, ColabConfig, McpReagentConfig};
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

pub struct Colab;

const MAX_TRANSFER_BYTES: usize = 50 * 1024 * 1024;
const DEFAULT_MAX_ATTEMPTS: u64 = 5;
const MAX_ATTEMPTS_CAP: u64 = 30;
const DEFAULT_BACKOFF_MS: u64 = 5_000;
const MAX_BACKOFF_MS: u64 = 120_000;
const DEFAULT_MAX_REATTACHES: u64 = 20;
const MAX_REATTACHES_CAP: u64 = 100;
const MAX_OUTPUT_CHARS: usize = 256 * 1024;

const TOOLS: &[ToolSpec] = &[
    ToolSpec::read(
        "colab",
        "list_runtimes",
        "List active Colab runtimes with only name, accelerator, and state (never connectionInfo or proxy tokens)",
    ),
    ToolSpec::write(
        "colab",
        "acquire_runtime",
        "Create a Colab runtime with bounded retries on DEADLINE_EXCEEDED/FAILED_PRECONDITION and optional fallback accelerator",
        &["accelerator", "fallback_accelerator", "shape"],
    )
    .with_determinism("external"),
    ToolSpec::write(
        "colab",
        "upload",
        "Upload a file from the configured upload_root to a Colab runtime, keeping the runtime proxy token internal",
        &["runtime", "local_path", "remote_path"],
    )
    .with_determinism("external")
    .with_segments(&["local_path", "remote_path"]),
    ToolSpec::write(
        "colab",
        "download",
        "Download a file from a Colab runtime into the configured download_root, keeping the runtime proxy token internal",
        &["runtime", "local_path", "remote_path"],
    )
    .with_determinism("external")
    .with_segments(&["local_path", "remote_path"]),
    ToolSpec::write(
        "colab",
        "execute_wait",
        "Execute code in a Colab session, reattaching with the same executionId on DEADLINE_EXCEEDED until done",
        &["runtime", "session"],
    )
    .with_determinism("external"),
];

fn colab_cfg<'a>(auth: &'a Authority<'a>) -> Result<(&'a ColabConfig, &'a McpReagentConfig), Fail> {
    let cfg = auth
        .config
        .ok_or_else(|| Fail::Denied("colab reagent is not configured".into()))?;
    let colab = cfg
        .colab
        .as_ref()
        .ok_or_else(|| Fail::Denied("colab reagent is not configured in config.yaml".into()))?;
    let mcp = cfg.mcp_reagents.get(&colab.mcp).ok_or_else(|| {
        Fail::Denied(format!(
            "colab.mcp `{}` is not configured under mcp_reagents",
            colab.mcp
        ))
    })?;
    if mcp.url.as_deref().is_none_or(|u| u.trim().is_empty()) {
        return Err(Fail::Denied(format!(
            "colab.mcp `{}` must be a remote HTTP MCP reagent (`url:`)",
            colab.mcp
        )));
    }
    Ok((colab, mcp))
}

fn validate_remote_path(p: &str) -> Result<String, Fail> {
    let trimmed = p.trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.bytes().any(|b| b <= 0x1f || b == 0x7f || b == b'\\')
    {
        return Err(Fail::Invalid("invalid remote_path".into()));
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(Fail::Invalid("remote_path must not contain `.`, `..`, or empty segments".into()));
        }
    }
    Ok(trimmed.to_string())
}

fn validate_proxy_url(raw: &str, cfg: Option<&crate::util::Config>) -> Result<String, Fail> {
    let parsed = url::Url::parse(raw)
        .map_err(|_| Fail::Failed("colab runtime returned an invalid proxy URL".into()))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Fail::Failed(
            "colab runtime proxy URL must not embed credentials".into(),
        ));
    }
    let is_loopback = matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
    );
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && is_loopback) {
        return Err(Fail::Failed(
            "colab runtime proxy URL must use https://".into(),
        ));
    }
    crate::reagents::http_reagent::check_egress(cfg, &parsed)?;
    Ok(raw.trim_end_matches('/').to_string())
}

fn resolve_under_root(root: &str, candidate: &str, must_exist: bool) -> Result<PathBuf, Fail> {
    let root_canon = std::fs::canonicalize(root)
        .map_err(|e| Fail::Denied(format!("configured colab root `{root}` is unavailable: {e}")))?;
    let cand = Path::new(candidate);
    let joined = if cand.is_absolute() {
        cand.to_path_buf()
    } else {
        root_canon.join(cand)
    };
    if must_exist {
        let canon = std::fs::canonicalize(&joined)
            .map_err(|e| Fail::Failed(format!("cannot access `{}`: {e}", joined.display())))?;
        if !canon.starts_with(&root_canon) {
            return Err(Fail::Denied("path escapes configured colab upload_root".into()));
        }
        return Ok(canon);
    }
    // For outputs that may not exist yet: normalize relative components and ensure
    // the nearest existing ancestor canonicalizes inside download_root.
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(Fail::Denied("local_path must not contain `..`".into()));
            }
            Component::Normal(seg) => normalized.push(seg),
        }
    }
    let parent = normalized
        .parent()
        .ok_or_else(|| Fail::Invalid("local_path must have a parent directory".into()))?;
    // Find nearest existing ancestor and verify it stays inside root_canon.
    let mut anc = parent;
    while !anc.exists() {
        anc = anc
            .parent()
            .ok_or_else(|| Fail::Denied("local_path escapes configured colab download_root".into()))?;
    }
    let anc_canon = std::fs::canonicalize(anc)
        .map_err(|e| Fail::Failed(format!("cannot inspect `{}`: {e}", anc.display())))?;
    if !anc_canon.starts_with(&root_canon) {
        return Err(Fail::Denied("local_path escapes configured colab download_root".into()));
    }
    if let Ok(meta) = std::fs::symlink_metadata(&normalized) {
        if meta.file_type().is_symlink() {
            return Err(Fail::Denied("refusing to overwrite a symlink in download_root".into()));
        }
    }
    let rel_after_anc = normalized
        .strip_prefix(anc)
        .map_err(|_| Fail::Denied("local_path escapes configured colab download_root".into()))?;
    let final_path = anc_canon.join(rel_after_anc);
    if !final_path.starts_with(&root_canon) {
        return Err(Fail::Denied("local_path escapes configured colab download_root".into()));
    }
    Ok(final_path)
}

fn remaining_timeout(auth: &Authority) -> Result<Option<Duration>, Fail> {
    if crate::cancel::requested() {
        return Err(Fail::Cancelled);
    }
    match auth.deadline {
        Some(d) => {
            let rem = d.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                Err(Fail::Exhausted("colab operation reached the time limit".into()))
            } else {
                Ok(Some(rem))
            }
        }
        None => Ok(None),
    }
}

fn sleep_bounded(dur: Duration, deadline: Option<Instant>) -> Result<(), Fail> {
    let target = match deadline {
        Some(d) => (Instant::now() + dur).min(d),
        None => Instant::now() + dur,
    };
    crate::reagents::proc::sleep_until_or_cancel(target)
}

/// Call `get_runtime` internally and return `(proxy_url, proxy_token)`.
/// The token stays in local memory and is never returned to the caller or logged.
fn fetch_runtime_connection(
    mcp: &McpReagentConfig,
    runtime: &str,
    auth: &Authority,
) -> Result<(String, String), Fail> {
    let timeout = remaining_timeout(auth)?;
    let resp = mcp_reagent::call_tool(mcp, "get_runtime", &json!({"name": runtime}), timeout, auth.config)
        .map_err(|e| Fail::Failed(format!("get_runtime failed: {e}")))?;
    let conn = resp
        .get("connectionInfo")
        .or_else(|| resp.get("connection_info"))
        .unwrap_or(&resp);
    let url = conn
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| Fail::Failed("get_runtime response missing connectionInfo.url".into()))?;
    let token = conn
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| Fail::Failed("get_runtime response missing connectionInfo.token".into()))?;
    Ok((validate_proxy_url(url, auth.config)?, token.to_string()))
}

fn is_retryable_capacity(msg: &str) -> bool {
    let upper = msg.to_ascii_uppercase();
    upper.contains("FAILED_PRECONDITION") || upper.contains("RESOURCE_EXHAUSTED")
}

fn is_deadline_exceeded(msg: &str) -> bool {
    msg.to_ascii_uppercase().contains("DEADLINE_EXCEEDED")
}

/// Recursively remove `connectionInfo` / `connection_info` from any JSON value
/// returned by the Colab MCP server so runtime proxy tokens can never reach
/// step outputs, records, epitaphs, or cassettes.
pub(crate) fn scrub_connection_info(val: &mut Value) {
    match val {
        Value::Object(map) => {
            map.remove("connectionInfo");
            map.remove("connection_info");
            for v in map.values_mut() {
                scrub_connection_info(v);
            }
        }
        Value::Array(arr) => {
            for v in arr.iter_mut() {
                scrub_connection_info(v);
            }
        }
        _ => {}
    }
}

fn is_uuid4(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if b != b'-' {
                    return false;
                }
            }
            14 => {
                if b != b'4' {
                    return false;
                }
            }
            19 => {
                if !matches!(b, b'8' | b'9' | b'a' | b'b' | b'A' | b'B') {
                    return false;
                }
            }
            _ => {
                if !b.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

/// Produce a deterministic RFC 4122 UUID4 from `seed` (or keep `seed` lowercased if already UUID4).
fn deterministic_uuid4(seed: &str) -> String {
    if is_uuid4(seed) {
        return seed.to_ascii_lowercase();
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(seed.as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn variant_for_accelerator(acc: &str) -> &'static str {
    if acc.eq_ignore_ascii_case("NONE") {
        "VARIANT_CPU"
    } else if acc.starts_with('V') || acc.starts_with('v') {
        "VARIANT_TPU"
    } else {
        "VARIANT_GPU"
    }
}

fn list_runtimes(mcp: &McpReagentConfig, auth: &Authority) -> Result<Value, Fail> {
    let timeout = remaining_timeout(auth)?;
    let resp = mcp_reagent::call_tool(mcp, "list_runtimes", &json!({}), timeout, auth.config)
        .map_err(|e| Fail::Failed(format!("colab.list_runtimes failed: {e}")))?;
    // Real Colab MCP returns `{}` (no `runtimes` key) when there are no active runtimes.
    let items = resp
        .get("runtimes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let runtimes: Vec<Value> = items
        .into_iter()
        .map(|rt| {
            let name = rt
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let accelerator = rt
                .pointer("/runtimeSpec/accelerator")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let state = rt
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            json!({
                "name": name,
                "accelerator": accelerator,
                "state": state,
            })
        })
        .collect();
    Ok(json!({"runtimes": runtimes}))
}

fn acquire_runtime(mcp: &McpReagentConfig, args: &Value, auth: &Authority) -> Result<Value, Fail> {
    let primary = args["accelerator"].as_str().unwrap_or("");
    let fallback = args["fallback_accelerator"]
        .as_str()
        .filter(|s| !s.is_empty());
    let shape = args["shape"].as_str().unwrap_or("SHAPE_STANDARD");
    let base_seed = args["request_id"].as_str().unwrap_or("");
    let max_attempts = args["max_attempts"]
        .as_u64()
        .unwrap_or(DEFAULT_MAX_ATTEMPTS)
        .clamp(1, MAX_ATTEMPTS_CAP);
    let backoff_ms = args["backoff_ms"]
        .as_u64()
        .unwrap_or(DEFAULT_BACKOFF_MS)
        .clamp(1, MAX_BACKOFF_MS);

    let mut plan: Vec<(&str, String)> = vec![(primary, deterministic_uuid4(base_seed))];
    if let Some(fb) = fallback {
        if fb != primary {
            plan.push((fb, deterministic_uuid4(&format!("{base_seed}:fallback:{fb}"))));
        }
    }

    let mut total_attempts: u64 = 0;
    for (acc, req_id) in plan {
        let variant = variant_for_accelerator(acc);
        for attempt in 1..=max_attempts {
            if auth.deadline.is_some_and(|d| Instant::now() >= d) {
                return Ok(json!({
                    "state": "no_capacity",
                    "runtime": null,
                    "accelerator": null,
                    "attempts": total_attempts,
                }));
            }
            let timeout = remaining_timeout(auth)?;
            total_attempts += 1;
            let payload = json!({
                "runtime": {
                    "runtimeSpec": {
                        "variant": variant,
                        "accelerator": acc,
                        "shape": shape,
                    }
                },
                "requestId": req_id,
            });
            match mcp_reagent::call_tool(mcp, "create_runtime", &payload, timeout, auth.config) {
                Ok(val) => {
                    let runtime_name = val
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            Fail::Failed("create_runtime response missing runtime `name`".into())
                        })?;
                    return Ok(json!({
                        "state": "acquired",
                        "runtime": runtime_name,
                        "accelerator": acc,
                        "attempts": total_attempts,
                    }));
                }
                Err(msg) if is_deadline_exceeded(&msg) => {
                    // DEADLINE_EXCEEDED: repeat the identical call with the same UUID4 requestId.
                    if attempt < max_attempts {
                        sleep_bounded(Duration::from_millis(backoff_ms), auth.deadline)?;
                    }
                }
                Err(msg) if is_retryable_capacity(&msg) => {
                    if attempt < max_attempts {
                        sleep_bounded(Duration::from_millis(backoff_ms), auth.deadline)?;
                    }
                }
                Err(msg) => {
                    if msg.contains("cancelled") {
                        return Err(Fail::Cancelled);
                    }
                    return Err(Fail::Failed(format!("colab.acquire_runtime failed: {msg}")));
                }
            }
        }
    }

    Ok(json!({
        "state": "no_capacity",
        "runtime": null,
        "accelerator": null,
        "attempts": total_attempts,
    }))
}

fn read_bounded_regular_file(local_path: &Path, max_bytes: usize) -> Result<Vec<u8>, Fail> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(local_path)
        .map_err(|e| Fail::Failed(format!("cannot open `{}`: {e}", local_path.display())))?;
    let meta = file
        .metadata()
        .map_err(|e| Fail::Failed(format!("cannot stat `{}`: {e}", local_path.display())))?;
    if !meta.is_file() {
        return Err(Fail::Invalid(format!(
            "colab.upload local_path `{}` must be a regular file",
            local_path.display()
        )));
    }
    if meta.len() > max_bytes as u64 {
        return Err(Fail::Invalid(format!(
            "colab.upload file exceeds 50 MiB limit ({} bytes)",
            meta.len()
        )));
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Fail::Failed(format!("cannot read `{}`: {e}", local_path.display())))?;
    if bytes.len() > max_bytes {
        return Err(Fail::Invalid("colab.upload file exceeds 50 MiB limit".into()));
    }
    Ok(bytes)
}

fn colab_http_agent(rem: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout_connect(rem.min(Duration::from_secs(30)))
        .timeout(rem)
        .build()
}

fn upload(colab: &ColabConfig, mcp: &McpReagentConfig, args: &Value, auth: &Authority) -> Result<Value, Fail> {
    let runtime = args["runtime"].as_str().unwrap_or("");
    let local_arg = args["local_path"].as_str().unwrap_or("");
    let remote_path = validate_remote_path(args["remote_path"].as_str().unwrap_or(""))?;
    let local_path = resolve_under_root(&colab.upload_root, local_arg, true)?;

    let bytes = read_bounded_regular_file(&local_path, MAX_TRANSFER_BYTES)?;
    let digest = sha256_hex(&bytes);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let (proxy_url, proxy_token) = fetch_runtime_connection(mcp, runtime, auth)?;
    let target = format!("{proxy_url}/api/contents/{remote_path}");
    let rem = remaining_timeout(auth)?.unwrap_or(Duration::from_secs(120));
    let agent = colab_http_agent(rem);
    let body = json!({
        "type": "file",
        "format": "base64",
        "content": b64,
    });
    let payload = serde_json::to_vec(&body)
        .map_err(|e| Fail::Failed(format!("upload serialization failed: {e}")))?;
    let resp = agent
        .put(&target)
        .set("X-Colab-Runtime-Proxy-Token", &proxy_token)
        .set("Content-Type", "application/json")
        .send_bytes(&payload);
    drop(proxy_token);
    match resp {
        Ok(r) if (200..300).contains(&r.status()) => Ok(json!({
            "remote_path": remote_path,
            "bytes": bytes.len(),
            "sha256": digest,
        })),
        Ok(r) => Err(Fail::Failed(format!("colab upload returned HTTP {}", r.status()))),
        Err(ureq::Error::Status(code, _)) => {
            Err(Fail::Failed(format!("colab upload returned HTTP {code}")))
        }
        Err(ureq::Error::Transport(t)) => {
            Err(Fail::Failed(format!("colab upload transport error: {}", t.kind())))
        }
    }
}

fn download(colab: &ColabConfig, mcp: &McpReagentConfig, args: &Value, auth: &Authority) -> Result<Value, Fail> {
    let runtime = args["runtime"].as_str().unwrap_or("");
    let remote_path = validate_remote_path(args["remote_path"].as_str().unwrap_or(""))?;
    let local_arg = args["local_path"].as_str().unwrap_or("");
    let optional = args["optional"].as_bool().unwrap_or(false);
    let local_path = resolve_under_root(&colab.download_root, local_arg, false)?;

    let (proxy_url, proxy_token) = fetch_runtime_connection(mcp, runtime, auth)?;
    let target = format!("{proxy_url}/files/{remote_path}");
    let rem = remaining_timeout(auth)?.unwrap_or(Duration::from_secs(120));
    let agent = colab_http_agent(rem);
    let resp = agent
        .get(&target)
        .set("X-Colab-Runtime-Proxy-Token", &proxy_token)
        .call();
    drop(proxy_token);

    let r = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) if optional => {
            return Ok(json!({
                "local_path": local_path.to_string_lossy(),
                "bytes": 0,
                "sha256": null,
                "found": false,
            }));
        }
        Err(ureq::Error::Status(code, _)) => {
            return Err(Fail::Failed(format!("colab download returned HTTP {code}")));
        }
        Err(ureq::Error::Transport(t)) => {
            return Err(Fail::Failed(format!("colab download transport error: {}", t.kind())));
        }
    };
    let mut buf = Vec::new();
    r.into_reader()
        .take(MAX_TRANSFER_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| Fail::Failed(format!("colab download read failed: {e}")))?;
    if buf.len() > MAX_TRANSFER_BYTES {
        return Err(Fail::Failed("colab download exceeded 50 MiB limit".into()));
    }
    write_download_atomic(&colab.download_root, &local_path, &buf)?;
    let digest = sha256_hex(&buf);
    Ok(json!({
        "local_path": local_path.to_string_lossy(),
        "bytes": buf.len(),
        "sha256": digest,
        "found": true,
    }))
}

fn write_download_atomic(download_root: &str, local_path: &Path, buf: &[u8]) -> Result<(), Fail> {
    let root_canon = std::fs::canonicalize(download_root).map_err(|e| {
        Fail::Denied(format!(
            "configured colab root `{download_root}` is unavailable: {e}"
        ))
    })?;
    let parent = local_path
        .parent()
        .ok_or_else(|| Fail::Invalid("local_path must have a parent directory".into()))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| Fail::Failed(format!("cannot create {}: {e}", parent.display())))?;
    let verify_parent = |tmp: Option<&Path>| -> Result<(), Fail> {
        let parent_canon = std::fs::canonicalize(parent).map_err(|e| {
            if let Some(t) = tmp {
                let _ = std::fs::remove_file(t);
            }
            Fail::Failed(format!("cannot inspect {}: {e}", parent.display()))
        })?;
        if !parent_canon.starts_with(&root_canon) {
            if let Some(t) = tmp {
                let _ = std::fs::remove_file(t);
            }
            return Err(Fail::Denied(
                "local_path escapes configured colab download_root".into(),
            ));
        }
        Ok(())
    };
    verify_parent(None)?;
    let tmp = parent.join(format!(".summonr-tmp-{}", crate::util::new_id("d")));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| Fail::Failed(format!("cannot create {}: {e}", tmp.display())))?;
    if let Err(e) = file.write_all(buf).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(Fail::Failed(format!("cannot write {}: {e}", tmp.display())));
    }
    drop(file);
    // Re-canonicalize parent immediately before rename to guard against parent-dir symlink swap.
    verify_parent(Some(&tmp))?;
    if let Err(e) = std::fs::rename(&tmp, local_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Fail::Failed(format!(
            "cannot move {}: {e}",
            local_path.display()
        )));
    }
    Ok(())
}

fn format_execution_output(val: &Value) -> (String, bool, bool) {
    let mut parts: Vec<String> = Vec::new();
    for key in ["stdout", "stderr", "result"] {
        if let Some(s) = val.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            parts.push(s.to_string());
        }
    }
    let mut failed = false;
    if let Some(err) = val.get("executionError").and_then(Value::as_object) {
        failed = true;
        let name = err.get("name").and_then(Value::as_str).unwrap_or("Error");
        let value = err.get("value").and_then(Value::as_str).unwrap_or("");
        let mut msg = if value.is_empty() {
            name.to_string()
        } else {
            format!("{name}: {value}")
        };
        if let Some(tb) = err.get("traceback").and_then(Value::as_array) {
            let lines: Vec<&str> = tb.iter().filter_map(Value::as_str).collect();
            if !lines.is_empty() {
                msg.push('\n');
                msg.push_str(&lines.join("\n"));
            }
        }
        parts.push(msg);
    }
    let combined = parts.join("\n");
    let truncated = val["outputTruncated"].as_bool().unwrap_or(false)
        || combined.chars().count() > MAX_OUTPUT_CHARS;
    let output: String = combined.chars().take(MAX_OUTPUT_CHARS).collect();
    (output, truncated, failed)
}

fn execute_wait(mcp: &McpReagentConfig, args: &Value, auth: &Authority) -> Result<Value, Fail> {
    let runtime = args["runtime"].as_str().unwrap_or("");
    let session = args["session"].as_str().unwrap_or("");
    let code = args["code"].as_str().unwrap_or("");
    let execution_seed = args["execution_id"].as_str().unwrap_or("");
    let execution_id = deterministic_uuid4(execution_seed);
    let max_reattaches = args["max_reattaches"]
        .as_u64()
        .unwrap_or(DEFAULT_MAX_REATTACHES)
        .clamp(1, MAX_REATTACHES_CAP);

    let started = Instant::now();
    // Colab accepts exactly one target: an existing session, or a runtime
    // (which opens a new session that stays open).
    let mut payload = json!({"code": code, "executionId": execution_id});
    if session.is_empty() {
        if runtime.is_empty() {
            return Err(Fail::Failed("colab.execute_wait needs a session or a runtime".into()));
        }
        payload["runtime"] = json!(runtime);
    } else {
        payload["session"] = json!(session);
    }

    for attempt in 1..=max_reattaches {
        if auth.deadline.is_some_and(|d| Instant::now() >= d) {
            return Ok(json!({
                "state": "timed_out",
                "output": "",
                "truncated": false,
                "duration_ms": started.elapsed().as_millis() as u64,
                "attempts": attempt - 1,
            }));
        }
        let timeout = remaining_timeout(auth)?;
        match mcp_reagent::call_tool(mcp, "execute_code", &payload, timeout, auth.config) {
            Ok(val) => {
                let (output, truncated, failed) = format_execution_output(&val);
                return Ok(json!({
                    "state": if failed { "failed" } else { "done" },
                    "output": output,
                    "truncated": truncated,
                    "duration_ms": started.elapsed().as_millis() as u64,
                    "attempts": attempt,
                }));
            }
            Err(msg) if is_deadline_exceeded(&msg) => {}
            Err(msg) => {
                if msg.contains("cancelled") {
                    return Err(Fail::Cancelled);
                }
                return Err(Fail::Failed(format!("colab.execute_wait failed: {msg}")));
            }
        }
    }

    Ok(json!({
        "state": "timed_out",
        "output": "",
        "truncated": false,
        "duration_ms": started.elapsed().as_millis() as u64,
        "attempts": max_reattaches,
    }))
}

impl Reagent for Colab {
    fn name(&self) -> &'static str {
        "colab"
    }
    fn tools(&self) -> &'static [ToolSpec] {
        TOOLS
    }
    fn output_type(
        &self,
        tool: &str,
        _: Option<&BTreeMap<String, Value>>,
        _: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        Some(match tool {
            "list_runtimes" => closed_obj([(
                "runtimes",
                Ty::List(Box::new(closed_obj([
                    ("name", Ty::Str),
                    ("accelerator", Ty::Str),
                    ("state", Ty::Str),
                ]))),
            )]),
            "acquire_runtime" => closed_obj([
                ("state", Ty::Str),
                ("runtime", nullable(Ty::Str)),
                ("accelerator", nullable(Ty::Str)),
                ("attempts", Ty::Int),
            ]),
            "upload" => closed_obj([
                ("remote_path", Ty::Str),
                ("bytes", Ty::Int),
                ("sha256", Ty::Str),
            ]),
            "download" => closed_obj([
                ("local_path", Ty::Str),
                ("bytes", Ty::Int),
                ("sha256", nullable(Ty::Str)),
                ("found", Ty::Bool),
            ]),
            "execute_wait" => closed_obj([
                ("state", Ty::Str),
                ("output", Ty::Str),
                ("truncated", Ty::Bool),
                ("duration_ms", Ty::Int),
                ("attempts", Ty::Int),
            ]),
            _ => return None,
        })
    }
    fn schema(&self, name: &str) -> Option<Value> {
        let non_empty = json!({"type": "string", "minLength": 1, "maxLength": 512});
        Some(match name {
            "list_runtimes" => reagent::object_schema(&[], &[]),
            "acquire_runtime" => reagent::object_schema(
                &[
                    ("accelerator", json!({"type": "string", "minLength": 1, "maxLength": 64})),
                    ("fallback_accelerator", json!({"type": "string", "maxLength": 64})),
                    ("shape", json!({"type": "string", "enum": ["SHAPE_STANDARD", "SHAPE_HIGHMEM"]})),
                    ("request_id", json!({"type": "string", "minLength": 1, "maxLength": 128})),
                    ("max_attempts", json!({"type": "integer", "minimum": 1, "maximum": MAX_ATTEMPTS_CAP})),
                    ("backoff_ms", json!({"type": "integer", "minimum": 1, "maximum": MAX_BACKOFF_MS})),
                ],
                &["accelerator", "request_id"],
            ),
            "upload" => reagent::object_schema(
                &[
                    ("runtime", non_empty.clone()),
                    ("local_path", non_empty.clone()),
                    ("remote_path", non_empty),
                ],
                &["runtime", "local_path", "remote_path"],
            ),
            "download" => reagent::object_schema(
                &[
                    ("runtime", non_empty.clone()),
                    ("remote_path", non_empty.clone()),
                    ("local_path", non_empty),
                    ("optional", json!({"type": "boolean"})),
                ],
                &["runtime", "remote_path", "local_path"],
            ),
            "execute_wait" => reagent::object_schema(
                &[
                    ("runtime", non_empty.clone()),
                    ("session", non_empty),
                    ("code", json!({"type": "string", "minLength": 1, "maxLength": 262144})),
                    ("execution_id", json!({"type": "string", "minLength": 1, "maxLength": 128})),
                    ("max_reattaches", json!({"type": "integer", "minimum": 1, "maximum": MAX_REATTACHES_CAP})),
                ],
                &["runtime", "session", "code", "execution_id"],
            ),
            _ => return None,
        })
    }
    fn authorize(&self, _: Option<&str>, name: &str, args: &Value, auth: &Authority) -> Result<(), Fail> {
        colab_cfg(auth)?;
        if matches!(name, "upload" | "download") {
            validate_remote_path(args["remote_path"].as_str().unwrap_or(""))?;
        }
        reagent::require(auth, reagent::need("colab", name, &[], &[]))
    }
    fn call(&self, root: Option<&str>, name: &str, args: &Value, auth: &Authority) -> Result<Value, Fail> {
        self.authorize(root, name, args, auth)?;
        let (colab, mcp) = colab_cfg(auth)?;
        match name {
            "list_runtimes" => list_runtimes(mcp, auth),
            "acquire_runtime" => acquire_runtime(mcp, args, auth),
            "upload" => upload(colab, mcp, args, auth),
            "download" => download(colab, mcp, args, auth),
            "execute_wait" => execute_wait(mcp, args, auth),
            other => Err(Fail::Failed(format!("reagent `colab` has no tool `{other}`"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_uuid4_is_valid_and_stable() {
        let a = deterministic_uuid4("colab-job-req-1");
        let b = deterministic_uuid4("colab-job-req-1");
        let c = deterministic_uuid4("colab-job-req-1:fallback:T4");
        assert!(is_uuid4(&a), "must be valid UUID4: {a}");
        assert_eq!(a, b);
        assert_ne!(a, c);
        let existing = "550E8400-E29B-41D4-A716-446655440000";
        assert_eq!(deterministic_uuid4(existing), existing.to_ascii_lowercase());
    }

    #[test]
    fn write_download_atomic_does_not_follow_sibling_tmp_symlink() {
        let base = std::env::temp_dir().join(crate::util::new_id("colab-dl-test"));
        let download_root = base.join("download_root");
        let outside = base.join("outside");
        std::fs::create_dir_all(&download_root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let outside_target = outside.join("target");
        std::fs::write(&outside_target, "original").unwrap();

        // Pre-existing symlink at the old predictable `<stem>.tmp.summonr` path.
        std::os::unix::fs::symlink(&outside_target, download_root.join("out.tmp.summonr")).unwrap();

        let local_path =
            resolve_under_root(download_root.to_str().unwrap(), "out.bin", false).unwrap();
        write_download_atomic(download_root.to_str().unwrap(), &local_path, b"downloaded")
            .unwrap();

        assert_eq!(std::fs::read_to_string(&outside_target).unwrap(), "original");
        assert_eq!(std::fs::read_to_string(&local_path).unwrap(), "downloaded");

        // Parent directory swapped to a symlink pointing outside download_root is refused.
        let sub_link = download_root.join("swapped");
        std::os::unix::fs::symlink(&outside, &sub_link).unwrap();
        let err_parent = write_download_atomic(
            download_root.to_str().unwrap(),
            &sub_link.join("escaped.bin"),
            b"bad",
        )
        .expect_err("symlinked parent escaping download_root must be refused");
        assert!(
            matches!(err_parent, Fail::Denied(_)),
            "expected Denied, got {err_parent:?}"
        );
        assert!(!outside.join("escaped.bin").exists());

        // Dangling symlink at local_path itself is refused by resolve_under_root.
        std::os::unix::fs::symlink(outside.join("missing"), download_root.join("dangling.bin"))
            .unwrap();
        let err = resolve_under_root(download_root.to_str().unwrap(), "dangling.bin", false)
            .expect_err("dangling symlink must be refused");
        assert!(matches!(err, Fail::Denied(_)), "expected Denied, got {err:?}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn colab_security_egress_no_ambient_proxy_and_bounded_regular_file_upload() {
        // 1. validate_proxy_url enforces http_reagent::check_egress.
        let mut private_cfg = crate::util::Config::default();
        private_cfg.egress.block_private_ips = true;
        let err_loopback = validate_proxy_url("http://127.0.0.1:9999", Some(&private_cfg))
            .expect_err("egress block_private_ips must block loopback proxy_url");
        assert!(
            matches!(err_loopback, Fail::Denied(_)),
            "expected Denied for loopback, got {err_loopback:?}"
        );

        let mut allow_cfg = crate::util::Config::default();
        allow_cfg.egress.block_private_ips = false;
        allow_cfg.egress.allow_hosts = vec!["allowed.colab.example".into()];
        let err_evil = validate_proxy_url("https://evil.example/proxy", Some(&allow_cfg))
            .expect_err("egress allow_hosts must block non-allowlisted proxy_url");
        assert!(
            matches!(err_evil, Fail::Denied(_)),
            "expected Denied for non-allowlisted host, got {err_evil:?}"
        );
        let ok_url = validate_proxy_url("https://allowed.colab.example/", Some(&allow_cfg))
            .expect("allowlisted https proxy_url should pass");
        assert_eq!(ok_url, "https://allowed.colab.example");

        // 2. read_bounded_regular_file rejects FIFOs (without hanging), directories,
        // symlinks (O_NOFOLLOW), and oversized files.
        let dir = summonr_test_support::TempDir::new("summonr-colab-upload-sec");
        std::fs::create_dir_all(&dir).unwrap();

        let fifo = dir.join("pipe.fifo");
        let fifo_c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        let rc = unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed");
        let err_fifo = read_bounded_regular_file(&fifo, 1024)
            .expect_err("FIFO must be rejected immediately without hanging");
        assert!(
            matches!(err_fifo, Fail::Invalid(_)),
            "expected Invalid for FIFO, got {err_fifo:?}"
        );

        let err_dir = read_bounded_regular_file(&dir, 1024)
            .expect_err("directory must be rejected");
        assert!(matches!(err_dir, Fail::Invalid(_)));

        let reg = dir.join("ok.bin");
        std::fs::write(&reg, b"0123456789").unwrap();
        let link = dir.join("sym.bin");
        std::os::unix::fs::symlink(&reg, &link).unwrap();
        assert!(
            read_bounded_regular_file(&link, 1024).is_err(),
            "symlink must be rejected by O_NOFOLLOW"
        );

        let err_big = read_bounded_regular_file(&reg, 5)
            .expect_err("file exceeding max_bytes must be rejected");
        assert!(matches!(err_big, Fail::Invalid(_)));

        let got = read_bounded_regular_file(&reg, 10).unwrap();
        assert_eq!(got, b"0123456789");
    }
}
