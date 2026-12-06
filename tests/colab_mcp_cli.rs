use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const BEARER_SECRET: &str = "SECRET-BEARER-TOKEN-DO-NOT-LEAK-987654321";
const PROXY_SECRET: &str = "SECRET-PROXY-TOKEN-DO-NOT-LEAK-123456789";
const RUNTIME_LIST_SECRET: &str = "SECRET-123";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct FakeState {
    mode: String,
    proxy_url: String,
    runtimes: Vec<Value>,
    create_calls: usize,
    exec_calls: usize,
    exec_ids: Vec<String>,
    deleted: Vec<String>,
    uploaded: HashMap<String, Vec<u8>>,
}

struct FakeServers {
    mcp_url: String,
    state: Arc<Mutex<FakeState>>,
    stop: Arc<AtomicBool>,
    mcp_thread: Option<std::thread::JoinHandle<()>>,
    proxy_thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeServers {
    fn start(mode: &str) -> Self {
        let proxy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        proxy_listener.set_nonblocking(true).unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_url = format!("http://{proxy_addr}");

        let mcp_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        mcp_listener.set_nonblocking(true).unwrap();
        let mcp_addr = mcp_listener.local_addr().unwrap();
        let mcp_url = format!("http://{mcp_addr}/mcp");

        let state = Arc::new(Mutex::new(FakeState {
            mode: mode.to_string(),
            proxy_url: proxy_url.clone(),
            runtimes: Vec::new(),
            create_calls: 0,
            exec_calls: 0,
            exec_ids: Vec::new(),
            deleted: Vec::new(),
            uploaded: HashMap::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));

        let st_proxy = state.clone();
        let stop_proxy = stop.clone();
        let proxy_thread = std::thread::spawn(move || {
            while !stop_proxy.load(Ordering::SeqCst) {
                match proxy_listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        handle_proxy(&mut stream, &st_proxy);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let st_mcp = state.clone();
        let stop_mcp = stop.clone();
        let mcp_thread = std::thread::spawn(move || {
            while !stop_mcp.load(Ordering::SeqCst) {
                match mcp_listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        handle_mcp(&mut stream, &st_mcp);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            mcp_url,
            state,
            stop,
            mcp_thread: Some(mcp_thread),
            proxy_thread: Some(proxy_thread),
        }
    }
}

impl Drop for FakeServers {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.mcp_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.proxy_thread.take() {
            let _ = t.join();
        }
    }
}

type HttpReq = (String, String, HashMap<String, String>, Vec<u8>);

fn read_http(stream: &mut std::net::TcpStream) -> Option<HttpReq> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).ok()? == 0 {
        return None;
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vl = v.trim().to_string();
            if kl == "content-length" {
                content_len = vl.parse().unwrap_or(0);
            }
            headers.insert(kl, vl);
        }
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body).ok()?;
    }
    Some((method, path, headers, body))
}

fn write_http(stream: &mut std::net::TcpStream, status: &str, ct: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn handle_proxy(stream: &mut std::net::TcpStream, state: &Arc<Mutex<FakeState>>) {
    let Some((method, path, headers, body)) = read_http(stream) else {
        return;
    };
    if headers.get("x-colab-runtime-proxy-token").map(String::as_str) != Some(PROXY_SECRET) {
        write_http(stream, "403 Forbidden", "text/plain", b"bad proxy token");
        return;
    }
    let mut st = state.lock().unwrap();
    if method == "PUT" {
        if st.mode == "fail_upload" {
            write_http(stream, "500 Internal Server Error", "text/plain", b"upload exploded");
            return;
        }
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let rel = path.trim_start_matches("/api/contents/").to_string();
        st.uploaded.insert(rel, v["content"].as_str().unwrap_or("").as_bytes().to_vec());
        write_http(stream, "201 Created", "application/json", b"{\"ok\":true}");
        return;
    }
    if method == "GET" {
        if path.ends_with("summary.json") {
            write_http(stream, "200 OK", "application/json", br#"{"em":0.84,"f1":0.89}"#);
            return;
        }
        if path.ends_with("optional.jsonl") {
            write_http(stream, "404 Not Found", "text/plain", b"not found");
            return;
        }
    }
    write_http(stream, "404 Not Found", "text/plain", b"unknown");
}

fn handle_mcp(stream: &mut std::net::TcpStream, state: &Arc<Mutex<FakeState>>) {
    let Some((_method, _path, headers, body)) = read_http(stream) else {
        return;
    };
    if headers.get("authorization").map(String::as_str) != Some(&format!("Bearer {BEARER_SECRET}")) {
        write_http(stream, "401 Unauthorized", "text/plain", b"unauthorized");
        return;
    }
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let rpc_method = req["method"].as_str().unwrap_or("");
    if rpc_method == "initialize" {
        let resp = json!({
            "jsonrpc": "2.0",
            "id": req["id"],
            "result": {"protocolVersion": "2025-03-26", "capabilities": {}}
        });
        write_http(stream, "200 OK", "application/json", resp.to_string().as_bytes());
        return;
    }
    if rpc_method == "notifications/initialized" {
        write_http(stream, "202 Accepted", "application/json", b"");
        return;
    }
    if rpc_method != "tools/call" {
        let resp = json!({"jsonrpc":"2.0","id":req["id"],"error":{"code":-32601,"message":"unknown"}});
        write_http(stream, "200 OK", "application/json", resp.to_string().as_bytes());
        return;
    }

    let tool = req["params"]["name"].as_str().unwrap_or("");
    let args = &req["params"]["arguments"];
    let mut st = state.lock().unwrap();
    let result = match tool {
        "list_runtime_specs" => json!({
            "structuredContent": {
                "specs": [
                    {"acceleratorType": "L4"},
                    {"acceleratorType": "T4"}
                ]
            },
            "isError": false
        }),
        "list_runtimes" => {
            // Even when list_runtimes returns connectionInfo.token, Summonr must never leak it.
            let runtimes: Vec<Value> = st
                .runtimes
                .iter()
                .map(|r| {
                    json!({
                        "name": r["name"],
                        "acceleratorType": r["acceleratorType"],
                        "state": "RUNNING",
                        "connectionInfo": {
                            "url": st.proxy_url,
                            "token": RUNTIME_LIST_SECRET,
                            "expireTime": "2026-12-06T12:00:00Z"
                        }
                    })
                })
                .collect();
            json!({
                "structuredContent": {"runtimes": runtimes},
                "isError": false
            })
        }
        "create_runtime" => {
            st.create_calls += 1;
            let acc = args["acceleratorType"].as_str().unwrap_or("L4");
            if st.mode == "fallback_t4" && acc == "L4" {
                json!({
                    "content": [{"type": "text", "text": "FAILED_PRECONDITION: no L4 capacity"}],
                    "isError": true
                })
            } else {
                let name = format!("runtimes/rt-{}", st.create_calls);
                st.runtimes.push(json!({"name": name, "acceleratorType": acc}));
                json!({
                    "structuredContent": {
                        "name": name,
                        "acceleratorType": acc,
                        "state": "RUNNING",
                        "connectionInfo": {
                            "url": st.proxy_url,
                            "token": RUNTIME_LIST_SECRET,
                            "expireTime": "2026-12-06T12:00:00Z"
                        }
                    },
                    "isError": false
                })
            }
        }
        "get_runtime" => {
            json!({
                "structuredContent": {
                    "name": args["name"],
                    "connectionInfo": {
                        "url": st.proxy_url,
                        "token": PROXY_SECRET,
                        "expireTime": "2026-12-06T12:00:00Z"
                    }
                },
                "isError": false
            })
        }
        "create_session" => json!({
            "structuredContent": {"name": "sessions/sess-1"},
            "isError": false
        }),
        "execute_code" => {
            st.exec_calls += 1;
            if let Some(eid) = args["executionId"].as_str() {
                st.exec_ids.push(eid.to_string());
            }
            if st.mode == "reattach" && st.exec_calls < 3 {
                json!({
                    "content": [{"type": "text", "text": "DEADLINE_EXCEEDED: still running"}],
                    "isError": true
                })
            } else {
                json!({
                    "structuredContent": {"status": "ok", "output": "done\n", "truncated": false},
                    "isError": false
                })
            }
        }
        "delete_runtime" => {
            let target = args["name"].as_str().unwrap_or("").to_string();
            st.deleted.push(target.clone());
            st.runtimes.retain(|r| r["name"].as_str() != Some(target.as_str()));
            json!({"structuredContent": {"deleted": target}, "isError": false})
        }
        other => json!({
            "content": [{"type": "text", "text": format!("unknown tool {other}")}],
            "isError": true
        }),
    };
    let resp = json!({"jsonrpc": "2.0", "id": req["id"], "result": result});
    write_http(stream, "200 OK", "application/json", resp.to_string().as_bytes());
}

struct Env {
    root: PathBuf,
    home: PathBuf,
    download_dir: PathBuf,
    servers: FakeServers,
}

impl Env {
    fn new(mode: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "summonr-colab-e2e-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        let home = root.join("home");
        let upload_dir = root.join("uploads");
        let download_dir = root.join("downloads");
        std::fs::create_dir_all(home.join("config")).unwrap();
        std::fs::create_dir_all(&upload_dir).unwrap();
        std::fs::create_dir_all(&download_dir).unwrap();

        let servers = FakeServers::start(mode);

        let tok_script = root.join("token.sh");
        std::fs::write(&tok_script, format!("#!/bin/sh\nprintf '%s\\n' '{BEARER_SECRET}'\n")).unwrap();
        std::fs::set_permissions(&tok_script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let bundle_file = upload_dir.join("tatqa-v3-bundle.tar.gz");
        std::fs::write(&bundle_file, b"fake-bundle-bytes").unwrap();

        let bundle_script = root.join("bundle.py");
        let bundle_json = json!({
            "bundle_path": bundle_file.to_string_lossy(),
            "remote_bundle_path": "content/tatqa-v3-bundle.tar.gz",
            "job_code": "print('running tatqa-v3')",
            "outputs": [
                {
                    "remote_path": "content/out/summary.json",
                    "local_path": download_dir.join("summary.json").to_string_lossy(),
                    "optional": false
                },
                {
                    "remote_path": "content/out/optional.jsonl",
                    "local_path": download_dir.join("optional.jsonl").to_string_lossy(),
                    "optional": true
                }
            ]
        });
        std::fs::write(
            &bundle_script,
            format!("#!/usr/bin/env python3\nprint({:?})\n", bundle_json.to_string()),
        )
        .unwrap();
        std::fs::set_permissions(&bundle_script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg_yaml = format!(
            concat!(
                "mcp_reagents:\n",
                "  colab_mcp:\n",
                "    url: {url}\n",
                "    token_command: [{tok}]\n",
                "    tools:\n",
                "      list_runtime_specs: {{effect: read}}\n",
                "      create_session: {{effect: write}}\n",
                "      delete_runtime: {{effect: write}}\n",
                "colab:\n",
                "  mcp: colab_mcp\n",
                "  upload_root: {up}\n",
                "  download_root: {down}\n",
                "commands:\n",
                "  colab-bundle:\n",
                "    effect: read\n",
                "    program: {bundle}\n",
                "    cwd: {up}\n",
                "    args: [\"${{job}}\"]\n",
                "    params:\n",
                "      job: {{enum: [tatqa-v3]}}\n",
            ),
            url = servers.mcp_url,
            tok = tok_script.display(),
            up = upload_dir.display(),
            down = download_dir.display(),
            bundle = bundle_script.display(),
        );
        std::fs::write(home.join("config/config.yaml"), cfg_yaml).unwrap();

        let env = Self { root, home, download_dir, servers };
        let ritual_path = repo_root().join("examples/colab/colab-job.yaml");
        let (code, _, err) = env.summonr(&["inscribe", ritual_path.to_str().unwrap()]);
        assert_eq!(code, 0, "inscribe failed: {err}");
        for grant_args in [
            vec!["allow", "colab-job", "--from", "colab_mcp", "--all"],
            vec!["allow", "colab-job", "--from", "colab", "--all"],
            vec!["allow", "colab-job", "--from", "cmd", "--select", "read", "--on", "command=colab-bundle"],
        ] {
            let (code, _, err) = env.summonr(&grant_args);
            assert_eq!(code, 0, "allow {grant_args:?} failed: {err}");
        }
        env
    }

    fn summonr(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .args(args)
            .env("SUMMONR_HOME", &self.home)
            .env("HOME", &self.home)
            .env_remove("SUMMONR_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CACHE_HOME")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &self.home)
            .env("HOME", &self.home)
            .env_remove("SUMMONR_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .args(["core", "stop", "--json"])
            .output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn colab_job_success_and_zero_token_leakage() {
    let env = Env::new("ok");
    let cassette = env.root.join("run.cassette.json");
    let (code, stdout, stderr) = env.summonr(&[
        "run",
        "colab-job",
        "--arg", "job=tatqa-v3",
        "--arg", "accelerator=L4",
        "--arg", "max_attempts=2",
        "--arg", "backoff_ms=5",
        "--record", cassette.to_str().unwrap(),
        "--wait",
        "--json",
    ]);
    assert_eq!(code, 0, "run failed: stdout={stdout}\nstderr={stderr}");
    let out: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(out["outcome"], "returned");
    let res = &out["data"]["result"];
    assert_eq!(res["state"], "done");
    assert_eq!(res["accelerator_used"], "L4");
    assert_eq!(res["runtimes_left"], 0);
    assert!(env.download_dir.join("summary.json").exists());
    assert!(!env.download_dir.join("optional.jsonl").exists());

    // Verify no secret token appears in stdout, record, epitaph, or cassette.
    let run_id = out["data"]["id"].as_str().unwrap();
    let (rc, rec_out, _) = env.summonr(&["record", run_id, "--json"]);
    assert_eq!(rc, 0);
    let (_, epi_out, _) = env.summonr(&["epitaph", run_id, "--json"]);
    let cassette_text = std::fs::read_to_string(&cassette).unwrap();
    for secret in [BEARER_SECRET, PROXY_SECRET, RUNTIME_LIST_SECRET] {
        assert!(!stdout.contains(secret), "secret `{secret}` leaked into stdout!");
        assert!(!rec_out.contains(secret), "secret `{secret}` leaked into record!");
        assert!(!epi_out.contains(secret), "secret `{secret}` leaked into epitaph!");
        assert!(!cassette_text.contains(secret), "secret `{secret}` leaked into cassette!");
    }
}

#[test]
fn colab_job_no_capacity_falls_back_to_t4() {
    let env = Env::new("fallback_t4");
    let (code, stdout, stderr) = env.summonr(&[
        "run",
        "colab-job",
        "--arg", "job=tatqa-v3",
        "--arg", "accelerator=L4",
        "--arg", "fallback_accelerator=T4",
        "--arg", "max_attempts=2",
        "--arg", "backoff_ms=5",
        "--wait",
        "--json",
    ]);
    assert_eq!(code, 0, "fallback failed: stdout={stdout}\nstderr={stderr}");
    let out: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(out["outcome"], "returned");
    assert_eq!(out["data"]["result"]["state"], "done");
    assert_eq!(out["data"]["result"]["accelerator_used"], "T4");
    assert_eq!(out["data"]["result"]["runtimes_left"], 0);
}

#[test]
fn colab_job_deadline_exceeded_reattaches_with_same_execution_id() {
    let env = Env::new("reattach");
    let (code, stdout, stderr) = env.summonr(&[
        "run",
        "colab-job",
        "--arg", "job=tatqa-v3",
        "--arg", "accelerator=L4",
        "--arg", "request_id=req-reattach",
        "--arg", "max_reattaches=5",
        "--wait",
        "--json",
    ]);
    assert_eq!(code, 0, "reattach failed: stdout={stdout}\nstderr={stderr}");
    let out: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(out["outcome"], "returned");
    assert_eq!(out["data"]["result"]["state"], "done");
    let st = env.servers.state.lock().unwrap();
    assert_eq!(st.exec_ids, vec!["req-reattach-exec", "req-reattach-exec", "req-reattach-exec"]);
    assert!(st.runtimes.is_empty());
}

#[test]
fn colab_job_failure_mid_job_still_deletes_runtime_in_finally() {
    let env = Env::new("fail_upload");
    let (code, stdout, _stderr) = env.summonr(&[
        "run",
        "colab-job",
        "--arg", "job=tatqa-v3",
        "--arg", "accelerator=L4",
        "--wait",
        "--json",
    ]);
    assert_ne!(code, 0, "expected upload failure: {stdout}");
    let st = env.servers.state.lock().unwrap();
    assert_eq!(st.deleted, vec!["runtimes/rt-1"], "finally must delete the created runtime");
    assert!(st.runtimes.is_empty(), "no runtime may remain after mid-job failure");
}

#[test]
fn colab_config_refuses_get_runtime_in_mcp_tools() {
    let root = std::env::temp_dir().join(format!("summonr-colab-cfg-refuse-{}", std::process::id()));
    let home = root.join("home");
    let dir = root.join("io");
    std::fs::create_dir_all(home.join("config")).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        home.join("config/config.yaml"),
        format!(
            concat!(
                "mcp_reagents:\n",
                "  colab_mcp:\n",
                "    url: http://127.0.0.1:9/mcp\n",
                "    tools:\n",
                "      get_runtime: {{effect: read}}\n",
                "colab:\n",
                "  mcp: colab_mcp\n",
                "  upload_root: {d}\n",
                "  download_root: {d}\n",
            ),
            d = dir.display()
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .args(["satchel", "--json"])
        .env("SUMMONR_HOME", &home)
        .env("HOME", &home)
        .env_remove("SUMMONR_SOCKET")
        .env_remove("XDG_RUNTIME_DIR")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert!(!out.status.success(), "config exposing get_runtime must be refused");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(combined.contains("get_runtime"), "expected clear error naming get_runtime: {combined}");
}

#[test]
fn colab_mcp_generic_tool_scrubs_connection_info_token() {
    let servers = FakeServers::start("ok");
    servers.state.lock().unwrap().runtimes.push(json!({
        "name": "runtimes/rt-existing",
        "acceleratorType": "L4"
    }));
    let root = std::env::temp_dir().join(format!("summonr-colab-scrub-{}", std::process::id()));
    let home = root.join("home");
    let dir = root.join("io");
    std::fs::create_dir_all(home.join("config")).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let tok_script = root.join("tok.sh");
    std::fs::write(&tok_script, format!("#!/bin/sh\nprintf '%s\\n' '{BEARER_SECRET}'\n")).unwrap();
    std::fs::set_permissions(&tok_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        home.join("config/config.yaml"),
        format!(
            concat!(
                "mcp_reagents:\n",
                "  colab_mcp:\n",
                "    url: {url}\n",
                "    token_command: [{tok}]\n",
                "    tools:\n",
                "      list_runtimes: {{effect: read}}\n",
                "      create_runtime: {{effect: write}}\n",
                "colab:\n",
                "  mcp: colab_mcp\n",
                "  upload_root: {d}\n",
                "  download_root: {d}\n",
            ),
            url = servers.mcp_url,
            tok = tok_script.display(),
            d = dir.display(),
        ),
    )
    .unwrap();
    let ritual = root.join("scrub.yaml");
    std::fs::write(
        &ritual,
        concat!(
            "ritual: scrub-test\n",
            "reagents:\n",
            "  colab_mcp: {select: [list_runtimes, create_runtime]}\n",
            "requires:\n",
            "  - {reagent: colab_mcp, action: list_runtimes}\n",
            "  - {reagent: colab_mcp, action: create_runtime}\n",
            "mana: {requests: 0, tool_calls: 10, time: 1m}\n",
            "steps:\n",
            "  - id: listed\n",
            "    operation: colab_mcp.list_runtimes\n",
            "    arguments: {}\n",
            "  - id: created\n",
            "    operation: colab_mcp.create_runtime\n",
            "    arguments: {acceleratorType: L4, requestId: req-1}\n",
            "return:\n",
            "  listed: \"${steps.listed.output}\"\n",
            "  created: \"${steps.created.output}\"\n",
        ),
    )
    .unwrap();

    let run_cmd = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_summonr"))
            .args(args)
            .env("SUMMONR_HOME", &home)
            .env("HOME", &home)
            .env_remove("SUMMONR_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .output()
            .unwrap()
    };
    assert!(run_cmd(&["inscribe", ritual.to_str().unwrap()]).status.success());
    assert!(run_cmd(&["allow", "scrub-test", "--from", "colab_mcp", "--all"]).status.success());

    let cassette = root.join("scrub.cassette.json");
    let run_out = run_cmd(&["run", "scrub-test", "--record", cassette.to_str().unwrap(), "--wait", "--json"]);
    let stdout = String::from_utf8_lossy(&run_out.stdout).to_string();
    assert!(run_out.status.success(), "scrub-test failed: {stdout}");
    let parsed: Value = serde_json::from_str(&stdout).unwrap();
    let run_id = parsed["data"]["id"].as_str().unwrap();
    let rec = String::from_utf8_lossy(&run_cmd(&["record", run_id, "--json"]).stdout).to_string();
    let epi = String::from_utf8_lossy(&run_cmd(&["epitaph", run_id, "--json"]).stdout).to_string();
    let cass = std::fs::read_to_string(&cassette).unwrap();

    let _ = run_cmd(&["core", "stop", "--json"]);
    let _ = std::fs::remove_dir_all(&root);

    for secret in [BEARER_SECRET, RUNTIME_LIST_SECRET] {
        assert!(!stdout.contains(secret), "secret `{secret}` leaked into stdout!");
        assert!(!rec.contains(secret), "secret `{secret}` leaked into record!");
        assert!(!epi.contains(secret), "secret `{secret}` leaked into epitaph!");
        assert!(!cass.contains(secret), "secret `{secret}` leaked into cassette!");
    }
}
