//! MCP-backed reagent client: supports both owner-configured stdio MCP
//! servers (spawned directly, never via a shell) and remote Streamable HTTP
//! MCP servers with optional bearer tokens from an owner-configured
//! `token_command`.

use crate::reagents::proc::{
    allowlisted_env, apply_base_env, is_sensitive_env, run_bounded_launch, Launch, PgidGuard,
};
use crate::util::McpReagentConfig;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_BUFFERED_LINES: usize = 64;
const MAX_NON_MATCHING_MESSAGES: usize = 1024;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_TOKEN_TTL_SECS: u64 = 300;
const MAX_TOKEN_TTL_SECS: u64 = 3600;
const MAX_TOKEN_OUTPUT_BYTES: usize = 16 * 1024;

#[derive(Hash, PartialEq, Eq)]
struct TokenKey {
    command: Vec<String>,
    env: Vec<String>,
}

fn token_cache() -> &'static Mutex<HashMap<TokenKey, (String, Instant)>> {
    static CACHE: OnceLock<Mutex<HashMap<TokenKey, (String, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn obtain_token(
    cfg: &McpReagentConfig,
    deadline: Instant,
    root_cfg: Option<&crate::util::Config>,
    force_refresh: bool,
) -> Result<Option<String>, String> {
    if cfg.token_command.is_empty() {
        return Ok(None);
    }
    let key = TokenKey {
        command: cfg.token_command.clone(),
        env: cfg.token_env.clone(),
    };
    if !force_refresh {
        if let Ok(guard) = token_cache().lock() {
            if let Some((tok, exp)) = guard.get(&key) {
                if Instant::now() < *exp {
                    return Ok(Some(tok.clone()));
                }
            }
        }
    }
    let (prog, rest) = cfg
        .token_command
        .split_first()
        .ok_or_else(|| "mcp token_command must not be empty".to_string())?;
    let rest_refs: Vec<&str> = rest.iter().map(String::as_str).collect();
    let tok_deadline = deadline.min(Instant::now() + Duration::from_secs(30));
    let launch = if cfg.token_env.is_empty() {
        Launch::default()
    } else {
        let base = root_cfg.cloned().unwrap_or_default();
        let vars = allowlisted_env(&cfg.token_env, &base).map_err(|e| e.message().clone())?;
        Launch { env: Some(vars), stdin: None }
    };
    let (code, out, _err) = run_bounded_launch(
        prog,
        &rest_refs,
        Path::new("."),
        Some(tok_deadline),
        MAX_TOKEN_OUTPUT_BYTES,
        root_cfg,
        &launch,
    )
    .map_err(|e| format!("mcp token_command failed: {}", e.message()))?;
    if code != 0 {
        return Err(format!("mcp token_command `{prog}` exited with status {code}"));
    }
    let token = out.trim().to_string();
    if token.is_empty() || token.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(format!("mcp token_command `{prog}` returned an empty or invalid token"));
    }
    let ttl_secs = cfg
        .token_ttl_secs
        .unwrap_or(DEFAULT_TOKEN_TTL_SECS)
        .clamp(1, MAX_TOKEN_TTL_SECS);
    if let Ok(mut guard) = token_cache().lock() {
        guard.insert(key, (token.clone(), Instant::now() + Duration::from_secs(ttl_secs)));
    }
    Ok(Some(token))
}

fn parse_sse_jsonrpc(body: &str, expected_id: u64) -> Result<Value, String> {
    let mut data_buf = String::new();
    let flush = |buf: &mut String| -> Option<Value> {
        let trimmed = buf.trim();
        if trimmed.is_empty() {
            buf.clear();
            return None;
        }
        let parsed = serde_json::from_str::<Value>(trimmed).ok();
        buf.clear();
        if let Some(val) = parsed {
            if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
                return Some(val);
            }
        }
        None
    };
    for line in body.lines() {
        if line.is_empty() {
            if let Some(matched) = flush(&mut data_buf) {
                return Ok(matched);
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data_buf.is_empty() {
                data_buf.push('\n');
            }
            data_buf.push_str(rest.trim_start());
        }
    }
    if let Some(matched) = flush(&mut data_buf) {
        return Ok(matched);
    }
    Err(format!(
        "mcp HTTP SSE response contained no JSON-RPC message matching id {expected_id}"
    ))
}

#[derive(Debug)]
struct HttpReply {
    status: u16,
    session_id: Option<String>,
    content_type: String,
    body: String,
}

fn http_post_jsonrpc(
    url: &str,
    headers: &std::collections::BTreeMap<String, String>,
    session_id: Option<&str>,
    token: Option<&str>,
    payload: &Value,
    deadline: Instant,
    root_cfg: Option<&crate::util::Config>,
) -> Result<HttpReply, String> {
    if crate::cancel::requested() {
        return Err("mcp reagent stopped: the run was cancelled".into());
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("mcp reagent timed out".into());
    }
    let parsed_url = crate::http_reagent::parse_url(url)
        .map_err(|e| format!("mcp HTTP invalid URL `{url}`: {e}"))?;
    let pinned_addrs = crate::http_reagent::resolve_egress(root_cfg, &parsed_url).map_err(|e| {
        match e {
            crate::reagent::Fail::Denied(m)
            | crate::reagent::Fail::Invalid(m)
            | crate::reagent::Fail::Failed(m)
            | crate::reagent::Fail::Exhausted(m) => m,
            _ => "mcp HTTP egress denied".into(),
        }
    })?;
    for (name, value) in headers {
        if !crate::http_reagent::is_valid_http_header_name(name)
            || !crate::http_reagent::is_valid_http_header_value(value)
        {
            return Err(format!("mcp HTTP invalid configured header `{name}`"));
        }
        if crate::http_reagent::is_forbidden_header(name, None) {
            return Err(format!("mcp HTTP forbidden configured header `{name}`"));
        }
    }
    if let Some(sid) = session_id {
        if !crate::http_reagent::is_valid_http_header_value(sid) {
            return Err("mcp HTTP invalid Mcp-Session-Id header".into());
        }
    }
    if let Some(t) = token {
        if !crate::http_reagent::is_valid_http_header_value(t) {
            return Err("mcp HTTP invalid bearer token header".into());
        }
    }
    let mut builder = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout_connect(remaining.min(Duration::from_secs(30)))
        .timeout(remaining);
    if let Some(addrs) = pinned_addrs {
        builder = builder.resolver(crate::http_reagent::PinnedResolver(addrs));
    }
    let agent = builder.build();
    let mut req = agent
        .post(parsed_url.as_str())
        .set("Content-Type", "application/json")
        .set("Accept", "application/json, text/event-stream");
    for (name, value) in headers {
        req = req.set(name, value);
    }
    if let Some(t) = token {
        req = req.set("Authorization", &format!("Bearer {t}"));
    }
    if let Some(sid) = session_id {
        req = req.set("Mcp-Session-Id", sid);
    }
    let body_bytes = serde_json::to_vec(payload)
        .map_err(|e| format!("mcp HTTP request serialization failed: {e}"))?;
    let resp = match req.send_bytes(&body_bytes) {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(t)) => {
            return Err(format!("mcp HTTP request failed: {}", t.kind()));
        }
    };
    let status = resp.status();
    let sid = match resp.header("mcp-session-id") {
        Some(raw) => {
            if !crate::http_reagent::is_valid_http_header_value(raw) {
                return Err("mcp HTTP server sent invalid Mcp-Session-Id header".into());
            }
            Some(raw.to_string())
        }
        None => None,
    };
    let content_type = resp.header("content-type").unwrap_or("").to_ascii_lowercase();
    let mut buf = Vec::new();
    resp.into_reader()
        .take(MAX_LINE_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("mcp HTTP response read failed: {e}"))?;
    if buf.len() > MAX_LINE_BYTES {
        return Err("mcp HTTP response exceeded 4 MiB limit".into());
    }
    let body = String::from_utf8(buf)
        .map_err(|e| format!("mcp HTTP server sent non-UTF-8 response: {e}"))?;
    Ok(HttpReply {
        status,
        session_id: sid,
        content_type,
        body,
    })
}

fn decode_http_jsonrpc(reply: &HttpReply, expected_id: u64) -> Result<Value, String> {
    if reply.content_type.contains("text/event-stream") {
        parse_sse_jsonrpc(&reply.body, expected_id)
    } else {
        let val = serde_json::from_str::<Value>(reply.body.trim())
            .map_err(|e| format!("mcp HTTP server sent invalid JSON: {e}"))?;
        if val.get("id").and_then(Value::as_u64) != Some(expected_id) {
            return Err(format!(
                "mcp HTTP JSON-RPC response id mismatch (expected {expected_id})"
            ));
        }
        Ok(val)
    }
}

fn parse_tool_call_response(tool_name: &str, call_resp: &Value) -> Result<Value, String> {
    if let Some(err) = call_resp.get("error") {
        let msg = err["message"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| err.to_string());
        return Err(format!("mcp tool `{tool_name}` failed: {msg}"));
    }
    let result = &call_resp["result"];
    if result["isError"].as_bool() == Some(true) {
        let msg = result["content"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|c| c["text"].as_str())
            .map(String::from)
            .unwrap_or_else(|| result.to_string());
        return Err(format!("mcp tool `{tool_name}` failed: {msg}"));
    }
    if let Some(sc) = result.get("structuredContent").filter(|v| !v.is_null()) {
        return Ok(sc.clone());
    }
    if let Some(text) = result["content"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c["text"].as_str())
    {
        if let Ok(parsed) = serde_json::from_str::<Value>(text) {
            return Ok(parsed);
        }
        return Ok(Value::String(text.to_string()));
    }
    Ok(result.clone())
}

fn call_tool_http(
    cfg: &McpReagentConfig,
    url: &str,
    tool_name: &str,
    args: &Value,
    deadline: Instant,
    root_cfg: Option<&crate::util::Config>,
) -> Result<Value, String> {
    let mut token = obtain_token(cfg, deadline, root_cfg, false)?;
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "summonr", "version": env!("CARGO_PKG_VERSION")},
        }
    });
    let mut init_reply = http_post_jsonrpc(
        url,
        &cfg.headers,
        None,
        token.as_deref(),
        &init_req,
        deadline,
        root_cfg,
    )?;
    if init_reply.status == 401 && !cfg.token_command.is_empty() {
        token = obtain_token(cfg, deadline, root_cfg, true)?;
        init_reply = http_post_jsonrpc(
            url,
            &cfg.headers,
            None,
            token.as_deref(),
            &init_req,
            deadline,
            root_cfg,
        )?;
    }
    if !(200..300).contains(&init_reply.status) {
        return Err(format!("mcp HTTP initialize returned status {}", init_reply.status));
    }
    let init_resp = decode_http_jsonrpc(&init_reply, 1)?;
    if let Some(err) = init_resp.get("error") {
        return Err(format!("mcp reagent initialize failed: {err}"));
    }
    let session_id = init_reply.session_id;

    let notif = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let notif_reply = http_post_jsonrpc(
        url,
        &cfg.headers,
        session_id.as_deref(),
        token.as_deref(),
        &notif,
        deadline,
        root_cfg,
    )?;
    if !(200..300).contains(&notif_reply.status) {
        return Err(format!(
            "mcp HTTP notifications/initialized returned status {}",
            notif_reply.status
        ));
    }

    let call_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": if args.is_null() { json!({}) } else { args.clone() },
        }
    });
    let mut call_reply = http_post_jsonrpc(
        url,
        &cfg.headers,
        session_id.as_deref(),
        token.as_deref(),
        &call_req,
        deadline,
        root_cfg,
    )?;
    if call_reply.status == 401 && !cfg.token_command.is_empty() {
        token = obtain_token(cfg, deadline, root_cfg, true)?;
        call_reply = http_post_jsonrpc(
            url,
            &cfg.headers,
            session_id.as_deref(),
            token.as_deref(),
            &call_req,
            deadline,
            root_cfg,
        )?;
    }
    if !(200..300).contains(&call_reply.status) {
        return Err(format!("mcp HTTP tools/call returned status {}", call_reply.status));
    }
    let call_resp = decode_http_jsonrpc(&call_reply, 2)?;
    parse_tool_call_response(tool_name, &call_resp)
}

struct ChildGuard {
    child: Child,
    pgid: PgidGuard,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        let pgid = PgidGuard::new(child.id() as libc::pid_t);
        Self { child, pgid }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.pgid.kill_once();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_line_reader(stdout: impl std::io::Read + Send + 'static) -> mpsc::Receiver<Result<String, String>> {
    let (tx, rx) = mpsc::sync_channel(MAX_BUFFERED_LINES);
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut buf = Vec::new();
            let mut limited = (&mut reader).take(MAX_LINE_BYTES as u64 + 1);
            match limited.read_until(b'\n', &mut buf) {
                Ok(0) => {
                    let _ = tx.send(Err("mcp reagent closed stdout before replying".into()));
                    break;
                }
                Ok(n) if n > MAX_LINE_BYTES => {
                    let _ = tx.send(Err("mcp reagent response exceeded 4 MiB limit".into()));
                    break;
                }
                Ok(_) => match String::from_utf8(buf) {
                    Ok(s) => {
                        if tx.send(Ok(s)).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(format!("mcp reagent sent non-UTF-8 output: {e}")));
                        break;
                    }
                },
                Err(e) => {
                    let _ = tx.send(Err(format!("mcp reagent read failed: {e}")));
                    break;
                }
            }
        }
    });
    rx
}

fn read_response(
    rx: &mpsc::Receiver<Result<String, String>>,
    expected_id: u64,
    deadline: Instant,
) -> Result<Value, String> {
    let mut skipped: usize = 0;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err("mcp reagent timed out".into());
        }
        if crate::cancel::requested() {
            // The caller stops the server's process group when this returns.
            return Err("mcp reagent stopped: the run was cancelled".into());
        }
        // Wait in slices, so a cancel is seen while the server is busy.
        let line = match rx.recv_timeout((deadline - now).min(Duration::from_millis(100))) {
            Ok(line) => line?,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("mcp reagent timed out".into()),
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            skipped += 1;
            if skipped > MAX_NON_MATCHING_MESSAGES {
                return Err(format!(
                    "mcp reagent exceeded {MAX_NON_MATCHING_MESSAGES} non-matching messages before replying"
                ));
            }
            continue;
        }
        let msg: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("mcp reagent sent invalid JSON: {e}"))?;
        if msg.get("id").and_then(Value::as_u64) == Some(expected_id) {
            return Ok(msg);
        }
        skipped += 1;
        if skipped > MAX_NON_MATCHING_MESSAGES {
            return Err(format!(
                "mcp reagent exceeded {MAX_NON_MATCHING_MESSAGES} non-matching messages before replying"
            ));
        }
    }
}

pub fn call_tool(
    cfg: &McpReagentConfig,
    tool_name: &str,
    args: &Value,
    timeout: Option<Duration>,
    root_cfg: Option<&crate::util::Config>,
) -> Result<Value, String> {
    let deadline = Instant::now() + timeout.unwrap_or(DEFAULT_TIMEOUT);
    if let Some(url) = cfg.url.as_deref() {
        return call_tool_http(cfg, url, tool_name, args, deadline, root_cfg);
    }
    let (prog, rest) = cfg
        .command
        .split_first()
        .ok_or_else(|| "mcp reagent `command` must not be empty".to_string())?;
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(prog);
    apply_base_env(&mut cmd, root_cfg);
    cmd.args(rest)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(cwd) = &cfg.cwd {
        crate::util::validate_root(cwd)
            .map_err(|e| format!("mcp reagent invalid cwd `{cwd}`: {e}"))?;
        cmd.current_dir(cwd);
    }
    for (k, v) in &cfg.env {
        if is_sensitive_env(k, root_cfg) {
            return Err(format!("mcp reagent refuses sensitive env var `{k}`"));
        }
        cmd.env(k, v);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("cannot start mcp reagent `{prog}`: {e}"))?;
    let mut guard = ChildGuard::new(child);
    let mut stdin = guard
        .child
        .stdin
        .take()
        .ok_or_else(|| "mcp reagent stdin unavailable".to_string())?;
    let stdout = guard
        .child
        .stdout
        .take()
        .ok_or_else(|| "mcp reagent stdout unavailable".to_string())?;
    let rx = spawn_line_reader(stdout);

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "summonr", "version": env!("CARGO_PKG_VERSION")},
        }
    });
    writeln!(stdin, "{init_req}").map_err(|e| format!("mcp reagent write failed: {e}"))?;
    stdin
        .flush()
        .map_err(|e| format!("mcp reagent flush failed: {e}"))?;
    let init_resp = read_response(&rx, 1, deadline)?;
    if let Some(err) = init_resp.get("error") {
        return Err(format!("mcp reagent initialize failed: {err}"));
    }

    let notif = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let call_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": if args.is_null() { json!({}) } else { args.clone() },
        }
    });
    let payload = format!("{notif}\n{call_req}\n");
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        stdin.write_all(payload.as_bytes())?;
        stdin.flush()
    });
    let call_resp = read_response(&rx, 2, deadline)?;
    // Kill the child process group before joining the writer so a server that
    // replied without draining a large request cannot block `writer.join()`.
    drop(guard);
    let _ = writer.join();

    parse_tool_call_response(tool_name, &call_resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reagent::{self, Authority, Fail};
    use crate::ritual::Grant;
    use crate::util::{Config, McpToolConfig};
    use std::collections::{BTreeMap, HashSet};
    use std::sync::Mutex;

    fn mock_mcp_config() -> Config {
        let script = r#"
import json, sys
for line in sys.stdin:
    req = json.loads(line)
    m = req.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":{"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"mock","version":"1.0"}}}), flush=True)
    elif m == "tools/call":
        args = req["params"]["arguments"]
        total = args["a"] + args["b"]
        print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":{"content":[{"type":"text","text":json.dumps({"sum":total})}],"structuredContent":{"sum":total},"isError":False}}), flush=True)
"#;
        let mut tools = BTreeMap::new();
        tools.insert(
            "add".into(),
            McpToolConfig {
                effect: "read".into(),
                description: Some("Add two numbers".into()),
                targets: None,
            },
        );
        let mut mcp_reagents = BTreeMap::new();
        mcp_reagents.insert(
            "calc".into(),
            McpReagentConfig {
                command: vec!["python3".into(), "-c".into(), script.into()],
                tools,
                ..Default::default()
            },
        );
        Config {
            mcp_reagents,
            ..Default::default()
        }
    }

    #[test]
    fn mcp_grants_cannot_be_scoped() {
        // Nothing maps a scope key to an MCP tool's arguments, so a scoped
        // grant would read as a limit it never enforces.
        let on: BTreeMap<String, String> = [("account".to_string(), "sandbox".to_string())].into();
        let err = reagent::validate_grant_scope("calc", &on, &BTreeMap::new()).unwrap_err();
        assert!(err.contains("cannot be scoped"), "{err}");
        assert!(reagent::validate_grant_scope("calc", &BTreeMap::new(), &on).is_err());
        assert!(reagent::validate_grant_scope("calc", &BTreeMap::new(), &BTreeMap::new()).is_ok());

        // A scoped grant already stored (or narrowed from `requires`) covers nothing.
        let cfg = mock_mcp_config();
        let selected = Mutex::new(HashSet::new());
        let scoped = vec![crate::ritual::Grant {
            reagent: "calc".into(),
            action: "add".into(),
            on,
            into: BTreeMap::new(),
            ..Default::default()
        }];
        let auth = Authority {
            deadline: None,
            on_item: None,
            grants: &scoped,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg), summon_id: None, floor: None };
        let r = reagent::authorize(None, "calc.add", &json!({"a": 2, "b": 3, "account": "production"}), &auth);
        assert!(matches!(&r, Err(Fail::Denied(m)) if m.contains("scoped")), "{r:?}");
    }

    #[test]
    fn mcp_reagent_enforces_grants_and_calls_stdio_server() {
        let cfg = mock_mcp_config();
        let selected = Mutex::new(HashSet::new());

        // Without grant: denied.
        let no_grants = vec![];
        let auth_denied = Authority {
            deadline: None,
            on_item: None,
            grants: &no_grants,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg), summon_id: None, floor: None };
        assert!(matches!(
            reagent::authorize(None, "calc.add", &json!({"a": 2, "b": 3}), &auth_denied),
            Err(Fail::Denied(_))
        ));

        // With grant: succeeds and returns structuredContent.
        let grants = vec![Grant {
            reagent: "calc".into(),
            action: "add".into(),
            on: BTreeMap::new(),
            into: BTreeMap::new(),
            ..Default::default()
        }];
        let auth_ok = Authority {
            deadline: None,
            on_item: None,
            grants: &grants,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg), summon_id: None, floor: None };
        let out = reagent::call(None, "calc", "add", &json!({"a": 2, "b": 3}), &auth_ok).unwrap();
        assert_eq!(out, json!({"sum": 5}));

        // Undeclared tool: refused.
        assert!(reagent::call(None, "calc", "nope", &json!({}), &auth_ok).is_err());

        // Ritual validation via validate_with_cfg accepts configured MCP reagents.
        let def = crate::ritual::parse_file(
            r#"
ritual: use-calc
requires:
  - {reagent: calc, action: add}
steps:
  - id: s
    operation: calc.add
    arguments: {a: 2, b: 3}
return:
  sum: $steps.s.sum
"#,
        )
        .unwrap();
        let none = |_: &str, _: Option<u32>| None;
        crate::reagent::validate_ritual(&def, &none, Some(&cfg), 3).unwrap();
    }

    #[test]
    fn hung_mcp_server_times_out_cleanly() {
        let mut tools = BTreeMap::new();
        tools.insert(
            "hang".into(),
            McpToolConfig {
                effect: "read".into(),
                description: None,
                targets: None,
            },
        );
        let srv = McpReagentConfig {
            command: vec![
                "python3".into(),
                "-c".into(),
                "import time; time.sleep(10)".into(),
            ],
            tools,
            ..Default::default()
        };
        let err = call_tool(&srv, "hang", &json!({}), Some(Duration::from_millis(120)), None).unwrap_err();
        assert!(err.contains("timed out") || err.contains("closed stdout"), "{err}");
    }

    #[test]
    fn hung_mcp_server_kills_whole_process_group() {
        let mut tools = BTreeMap::new();
        tools.insert(
            "hang".into(),
            McpToolConfig {
                effect: "read".into(),
                description: None,
                targets: None,
            },
        );
        let srv = McpReagentConfig {
            command: vec!["sh".into(), "-c".into(), "sleep 33.9 & wait".into()],
            tools,
            ..Default::default()
        };
        let err = call_tool(&srv, "hang", &json!({}), Some(Duration::from_millis(200)), None).unwrap_err();
        assert!(err.contains("timed out") || err.contains("closed stdout"), "{err}");
        std::thread::sleep(Duration::from_millis(150));
        let left = Command::new("pgrep").args(["-f", "sleep 33.9"]).output().unwrap();
        assert!(left.stdout.is_empty(), "grandchild sleep should be killed with the MCP server's process group");
    }

    #[test]
    fn remote_http_mcp_uses_token_command_refreshes_on_401_and_handles_sse() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let req_count = Arc::new(AtomicUsize::new(0));
        let req_count_srv = req_count.clone();

        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(7) {
                let mut s = stream.unwrap();
                let mut reader = BufReader::new(s.try_clone().unwrap());
                let mut headers = Vec::new();
                let mut content_len = 0usize;
                let mut auth_header = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        break;
                    }
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        break;
                    }
                    let lower = trimmed.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                    if let Some(v) = trimmed.strip_prefix("Authorization:").or_else(|| trimmed.strip_prefix("authorization:")) {
                        auth_header = v.trim().to_string();
                    }
                    headers.push(trimmed.to_string());
                }
                let mut body = vec![0u8; content_len];
                reader.read_exact(&mut body).unwrap();
                let msg: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                assert!(
                    headers.iter().any(|h| h.eq_ignore_ascii_case("x-goog-user-project: demo-project")),
                    "static header missing: {headers:?}"
                );
                let n = req_count_srv.fetch_add(1, Ordering::SeqCst);

                // First request arrives with stale token -> return 401 to force refresh.
                if n == 0 {
                    assert_eq!(auth_header, "Bearer tok-1");
                    let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    s.write_all(resp.as_bytes()).unwrap();
                    continue;
                }
                assert_eq!(auth_header, "Bearer tok-2");
                let method = msg["method"].as_str().unwrap_or("");
                let (ct, payload) = match method {
                    "initialize" => (
                        "application/json",
                        json!({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":"2025-03-26","capabilities":{}}})
                            .to_string(),
                    ),
                    "notifications/initialized" => ("application/json", String::new()),
                    "tools/call" => {
                        let a = msg["params"]["arguments"]["a"].as_i64().unwrap_or(0);
                        let b = msg["params"]["arguments"]["b"].as_i64().unwrap_or(0);
                        let rpc = json!({
                            "jsonrpc": "2.0",
                            "id": msg["id"],
                            "result": {
                                "content": [{"type": "text", "text": json!({"sum": a + b}).to_string()}],
                                "structuredContent": {"sum": a + b},
                                "isError": false
                            }
                        });
                        ("text/event-stream", format!("event: message\ndata: {rpc}\n\n"))
                    }
                    _ => ("application/json", json!({"jsonrpc":"2.0","id":msg["id"],"error":{"code":-32601,"message":"unknown"}}).to_string()),
                };
                let status = if method == "notifications/initialized" {
                    "202 Accepted"
                } else {
                    "200 OK"
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nMcp-Session-Id: sess-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                s.write_all(resp.as_bytes()).unwrap();
            }
        });

        let dir = summonr_test_support::TempDir::new("summonr-mcp-tok");
        let counter = dir.join("tok-count");
        let tok_script = dir.join("tok.sh");
        crate::util::write_executable(
            &tok_script,
            &format!(
                "#!/bin/sh\nn=0\nif [ -f '{c}' ]; then n=$(cat '{c}'); fi\nn=$((n + 1))\necho \"$n\" > '{c}'\nprintf 'tok-%s\\n' \"$n\"\n",
                c = counter.display()
            ),
        );

        let mut tools = BTreeMap::new();
        tools.insert(
            "add".into(),
            McpToolConfig {
                effect: "read".into(),
                description: Some("Add remotely".into()),
                targets: None,
            },
        );
        let mut mcp_reagents = BTreeMap::new();
        mcp_reagents.insert(
            "remote_calc".into(),
            McpReagentConfig {
                url: Some(format!("http://{addr}/mcp")),
                token_command: vec![tok_script.to_string_lossy().into_owned()],
                token_ttl_secs: Some(60),
                headers: [("x-goog-user-project".to_string(), "demo-project".to_string())].into(),
                tools,
                ..Default::default()
            },
        );
        let cfg = Config { mcp_reagents, ..Default::default() };
        let grants = vec![Grant {
            reagent: "remote_calc".into(),
            action: "add".into(),
            on: BTreeMap::new(),
            into: BTreeMap::new(),
            ..Default::default()
        }];
        let selected = Mutex::new(HashSet::new());
        let auth = Authority {
            deadline: None,
            on_item: None,
            grants: &grants,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg),
            summon_id: None,
            floor: None,
        };

        // Call 1: gets tok-1 -> 401 -> refreshes to tok-2 -> succeeds via SSE.
        let out1 = reagent::call(None, "remote_calc", "add", &json!({"a": 4, "b": 6}), &auth).unwrap();
        assert_eq!(out1, json!({"sum": 10}));

        // Call 2: reuses cached tok-2 (counter stays at 2).
        let out2 = reagent::call(None, "remote_calc", "add", &json!({"a": 7, "b": 8}), &auth).unwrap();
        assert_eq!(out2, json!({"sum": 15}));
        assert_eq!(std::fs::read_to_string(&counter).unwrap().trim(), "2");

        server.join().unwrap();
    }

    #[test]
    fn stdio_mcp_large_payload_honors_deadline_without_deadlock() {
        let script = r#"
import json, sys, time
line = sys.stdin.readline()
req = json.loads(line)
print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":{"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"stall","version":"1.0"}}}), flush=True)
time.sleep(30)
"#;
        let cfg = McpReagentConfig {
            command: vec!["python3".into(), "-u".into(), "-c".into(), script.into()],
            ..Default::default()
        };
        let started = Instant::now();
        let err = call_tool(
            &cfg,
            "big",
            &json!({"data": "x".repeat(128 * 1024)}),
            Some(Duration::from_millis(200)),
            None,
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "unexpected error: {err}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "deadlocked on large stdin: took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn stdio_mcp_early_reply_without_draining_large_request_does_not_hang() {
        let script = r#"
import json, sys, time
line = sys.stdin.readline()
req = json.loads(line)
print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":{"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"early","version":"1.0"}}}), flush=True)
# Reply to id=2 immediately without draining the large request from stdin, then sleep.
print(json.dumps({"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"{\"ok\":true}"}],"structuredContent":{"ok":True},"isError":False}}), flush=True)
time.sleep(30)
"#;
        let cfg = McpReagentConfig {
            command: vec!["python3".into(), "-u".into(), "-c".into(), script.into()],
            ..Default::default()
        };
        let started = Instant::now();
        let out = call_tool(
            &cfg,
            "big",
            &json!({"data": "x".repeat(128 * 1024)}),
            Some(Duration::from_secs(5)),
            None,
        )
        .unwrap();
        assert_eq!(out, json!({"ok": true}));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "hung in writer.join() after early reply: took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn mcp_http_enforces_egress_session_header_and_sse_id_match() {
        // 1. parse_sse_jsonrpc rejects responses lacking expected_id instead of returning last_json.
        let sse = "data: {\"jsonrpc\":\"2.0\",\"id\":999,\"result\":{\"ok\":true}}\n\n";
        let err = parse_sse_jsonrpc(sse, 2).unwrap_err();
        assert!(err.contains("matching id 2"), "unexpected SSE error: {err}");
        let ok_sse = "data: {\"jsonrpc\":\"2.0\",\"id\":999,\"result\":{}}\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"ok\":true}}\n\n";
        assert_eq!(parse_sse_jsonrpc(ok_sse, 2).unwrap()["id"], 2);

        // 2. http_post_jsonrpc enforces config.egress (blocks private IPs / denied hosts).
        let mut root_cfg = crate::util::Config::default();
        root_cfg.egress.block_private_ips = true;
        let err = http_post_jsonrpc(
            "http://169.254.169.254/mcp",
            &std::collections::BTreeMap::new(),
            None,
            None,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            Instant::now() + Duration::from_secs(2),
            Some(&root_cfg),
        )
        .unwrap_err();
        assert!(err.contains("egress"), "expected egress block, got: {err}");

        // 3. http_post_jsonrpc rejects CR/LF in Mcp-Session-Id before sending.
        root_cfg.egress.block_private_ips = false;
        let err = http_post_jsonrpc(
            "http://127.0.0.1:9/mcp",
            &std::collections::BTreeMap::new(),
            Some("sess-1\r\nX-Injected: evil"),
            None,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            Instant::now() + Duration::from_secs(2),
            Some(&root_cfg),
        )
        .unwrap_err();
        assert!(err.contains("Mcp-Session-Id"), "expected Mcp-Session-Id rejection, got: {err}");
    }

    #[test]
    fn bb_r9_0006_mcp_reagent_forbids_headers_sensitive_env_bad_cwd_and_caps_notifications() {
        // 1. http_post_jsonrpc refuses forbidden HTTP headers (Host, Transfer-Encoding, Proxy-Authorization, Authorization).
        let mut root_cfg = crate::util::Config::default();
        root_cfg.egress.block_private_ips = false;
        for bad_hdr in ["Host", "Transfer-Encoding", "Content-Length", "Proxy-Authorization", "Authorization"] {
            let mut hdrs = std::collections::BTreeMap::new();
            hdrs.insert(bad_hdr.to_string(), "evil".to_string());
            let err = http_post_jsonrpc(
                "http://127.0.0.1:9/mcp",
                &hdrs,
                None,
                None,
                &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
                Instant::now() + Duration::from_secs(2),
                Some(&root_cfg),
            )
            .unwrap_err();
            assert!(
                err.contains("forbidden configured header"),
                "header `{bad_hdr}` must be rejected, got: {err}"
            );
        }

        // 2. stdio call_tool refuses sensitive env vars (LD_PRELOAD, provider keys).
        let mut env = std::collections::BTreeMap::new();
        env.insert("LD_PRELOAD".to_string(), "/tmp/evil.so".to_string());
        let cfg_env = McpReagentConfig {
            command: vec!["true".into()],
            env,
            ..Default::default()
        };
        let err_env = call_tool(&cfg_env, "t", &json!({}), Some(Duration::from_secs(2)), None).unwrap_err();
        assert!(err_env.contains("sensitive env var"), "expected sensitive env rejection: {err_env}");

        // 3. stdio call_tool refuses unvalidated / relative cwd.
        let cfg_cwd = McpReagentConfig {
            command: vec!["true".into()],
            cwd: Some("../relative/escape".into()),
            ..Default::default()
        };
        let err_cwd = call_tool(&cfg_cwd, "t", &json!({}), Some(Duration::from_secs(2)), None).unwrap_err();
        assert!(err_cwd.contains("invalid cwd"), "expected invalid cwd rejection: {err_cwd}");

        // 4. read_response caps non-matching notifications instead of looping until deadline.
        let (tx, rx) = mpsc::sync_channel(MAX_BUFFERED_LINES);
        let producer = std::thread::spawn(move || {
            for i in 0..(MAX_NON_MATCHING_MESSAGES + 10) {
                let line = format!("{{\"jsonrpc\":\"2.0\",\"method\":\"notify\",\"params\":{{\"i\":{i}}}}}\n");
                if tx.send(Ok(line)).is_err() {
                    break;
                }
            }
        });
        let err_flood = read_response(&rx, 1, Instant::now() + Duration::from_secs(5)).unwrap_err();
        drop(rx);
        let _ = producer.join();
        assert!(
            err_flood.contains("non-matching messages"),
            "expected notification flood cap error, got: {err_flood}"
        );
    }

    #[test]
    fn whet_r36_obtain_token_rejects_empty_and_newline_tokens() {
        // Kills foil-summonr-746d3609 (L86: token.is_empty() || token.bytes().any(...) -> &&)
        let deadline = Instant::now() + Duration::from_secs(5);
        let empty_cfg = McpReagentConfig {
            token_command: vec!["/bin/true".into()],
            ..Default::default()
        };
        let err_empty = obtain_token(&empty_cfg, deadline, None, true).unwrap_err();
        assert!(
            err_empty.contains("empty or invalid token"),
            "unexpected error for empty token: {err_empty}"
        );

        let nl_cfg = McpReagentConfig {
            token_command: vec!["/bin/printf".into(), "tok1\ntok2".into()],
            ..Default::default()
        };
        let err_nl = obtain_token(&nl_cfg, deadline, None, true).unwrap_err();
        assert!(
            err_nl.contains("empty or invalid token"),
            "unexpected error for newline token: {err_nl}"
        );
    }
}
