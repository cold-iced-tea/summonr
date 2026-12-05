use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "summonr-attune-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("config")).unwrap();
        Self(path)
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_summonr"));
        cmd.env("SUMMONR_HOME", &self.0).current_dir(&self.0);
        cmd
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        let output = self.command().args(args).arg("--json").output().unwrap();
        let envelope = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!("{error}: {output:?}");
        });
        (output.status.code().unwrap(), envelope)
    }

    fn mcp(&self, args: &[&str], method: &str, params: Value) -> Value {
        let mut child = self
            .command()
            .arg("mcp")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
        )
        .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap_or_else(|error| {
            panic!("{error}: {output:?}");
        })["result"]
            .clone()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = self.command().args(["core", "stop"]).output();
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn handle_request(mut stream: TcpStream, prompt_tokens: u64) -> Option<Value> {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(&mut stream);
    let mut start = String::new();
    reader.read_line(&mut start).unwrap();
    let mut length = 0;
    loop {
        let mut header = String::new();
        assert_ne!(reader.read_line(&mut header).unwrap(), 0);
        if header == "\r\n" {
            break;
        }
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let (reply, request) = if start.starts_with("GET /v1/models ") {
        (
            json!({"data": [{"id": "m", "owned_by": "test-engine"}]}),
            None,
        )
    } else {
        assert!(start.starts_with("POST /v1/chat/completions "), "{start}");
        let request: Value = serde_json::from_slice(&body).unwrap();
        let user = request["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap();
        let content = if user.contains("zq_marker") {
            r#"{"zq_marker":"blue"}"#
        } else if let Some(seed) = request["seed"].as_u64() {
            if seed == 7 {
                "The sea is calm."
            } else {
                "The sea is wild."
            }
        } else {
            "Blue."
        };
        (
            json!({
                "choices": [{"message": {"content": content}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 4}
            }),
            Some(request),
        )
    };
    let reply = reply.to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len(),
    ).unwrap();
    request
}

fn fake_engine(
    home: &Home,
    prompt_tokens: u64,
    cap: usize,
) -> (std::thread::JoinHandle<Vec<Value>>, usize) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    fs::write(
        home.0.join("config/config.yaml"),
        format!("providers:\n  fake:\n    kind: openai\n    url: {url}\n    max_output_tokens: {cap}\n    attunement: {{schema: enforced, seed: honored}}\npricing:\n  fake/m: {{input_per_mtok_usd: 1, output_per_mtok_usd: 2}}\n"),
    ).unwrap();
    listener.set_nonblocking(true).unwrap();
    let expected = if prompt_tokens > 4000 { 1 } else { 10 };
    let handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut fingerprints = 0;
        let mut requests = Vec::new();
        while fingerprints == 0 || requests.len() < expected {
            match listener.accept() {
                Ok((stream, _)) => match handle_request(stream, prompt_tokens) {
                    Some(request) => requests.push(request),
                    None => fingerprints += 1,
                },
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "missing probe requests"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        }
        requests
    });
    (handle, expected)
}

#[test]
fn attune_cli_records_schema_drift_and_accounting() {
    let home = Home::new();
    let (server, expected) = fake_engine(&home, 10, 128);
    let (code, envelope) = home.run(&["attune", "fake/m"]);
    assert_eq!(code, 12, "{envelope}");
    assert_eq!(envelope["ok"], true);
    let data = &envelope["data"];
    let schema = data["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|cap| cap["name"] == "schema")
        .unwrap();
    assert_eq!(schema["observed"], "prompt");
    assert_eq!(data["engine"]["model"], "m");
    assert_eq!(
        data["cost"],
        json!({"requests": expected, "tokens": 140, "cost_microusd": 180})
    );
    let id = data["summon"].as_str().unwrap();
    let (code, record) = home.run(&["elegy", id]);
    assert_eq!(code, 0, "{record}");
    assert_eq!(record["data"]["ritual"], "attune");
    assert_eq!(record["data"]["result"], *data);
    assert_eq!(record["data"]["requests"], expected);
    assert_eq!(record["data"]["tokens"], 140);
    assert_eq!(record["data"]["cost_microusd"], 180);
    let events = record["data"]["events"].as_array().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event["kind"] == "model.attempt")
            .count(),
        expected
    );
    assert!(events
        .iter()
        .any(|event| event["kind"] == "attune.report" && event["data"] == *data));
    let requests = server.join().unwrap();
    assert_eq!(requests[0]["max_tokens"], 128);
    for [decoder, prompt] in requests[1..7].as_chunks::<2>().0 {
        assert!(decoder.get("response_format").is_some());
        assert!(prompt.get("response_format").is_none());
    }
}

#[test]
fn attune_exhausted_returns_and_records_partial_report() {
    let home = Home::new();
    let (server, _) = fake_engine(&home, 5000, 128);
    let (code, envelope) = home.run(&["probe", "fake/m"]);
    assert_eq!(code, 10, "{envelope}");
    let data = &envelope["data"];
    assert_eq!(data["cost"]["requests"], 1);
    for cap in data["capabilities"].as_array().unwrap() {
        assert_eq!(cap["observed"], "inconclusive");
    }
    let (code, record) = home.run(&["record", data["summon"].as_str().unwrap()]);
    assert_eq!(code, 0, "{record}");
    assert_eq!(record["data"]["outcome"], "exhausted");
    assert_eq!(record["data"]["result"], *data);
    assert_eq!(server.join().unwrap().len(), 1);
}

#[test]
fn attune_unknown_provider_exit_3() {
    let home = Home::new();
    let (code, envelope) = home.run(&["attune", "unknown/m"]);
    assert_eq!(code, 3, "{envelope}");
    assert_eq!(envelope["error"]["code"], "not_found");
}

#[test]
fn attune_builtin_provider_unreachable_is_retained() {
    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    fs::write(
        home.0.join("config/config.yaml"),
        format!("openai_url: {url}\n"),
    )
    .unwrap();

    let (code, envelope) = home.run(&["probe", "openai/m"]);
    assert_eq!(code, 8, "{envelope}");
    let data = &envelope["data"];
    assert_eq!(data["engine"]["attunement"], "undeclared");
    assert_eq!(data["cost"]["requests"], 1);
    let (code, record) = home.run(&["record", data["summon"].as_str().unwrap()]);
    assert_eq!(code, 0, "{record}");
    assert_eq!(record["data"]["outcome"], "failed");
    assert_eq!(record["data"]["result"], *data);
}

#[test]
fn familiar_with_attune_grant_probes() {
    let home = Home::new();
    let (server, expected) = fake_engine(&home, 10, 128);
    let (code, created) = home.run(&["familiar", "new", "alpha"]);
    assert_eq!(code, 0, "{created}");
    for args in [&[][..], &["as", "alpha"][..]] {
        let listed = home.mcp(args, "tools/list", json!({}));
        let tool = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "attune_provider")
            .unwrap();
        assert_eq!(tool["inputSchema"]["required"], json!(["model"]));
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }

    let args = &["as", "alpha"];
    let tool_call = || {
        home.mcp(
            args,
            "tools/call",
            json!({
                "name": "attune_provider", "arguments": {"model": "fake/m"}
            }),
        )
    };
    let denied = tool_call();
    assert_eq!(denied["isError"], true, "{denied}");
    assert_eq!(denied["structuredContent"]["error"], "not_authorized");

    let (code, grant) = home.run(&["familiar", "allow", "alpha", "attuning", "fake"]);
    assert_eq!(code, 0, "{grant}");
    assert_eq!(grant["data"]["allowed"], json!(["attune:fake"]));
    let other_provider = home.mcp(
        args,
        "tools/call",
        json!({
            "name": "attune_provider", "arguments": {"model": "fake-other/m"}
        }),
    );
    assert_eq!(
        other_provider["structuredContent"]["error"],
        "not_authorized"
    );

    let reply = tool_call();
    assert_eq!(reply["isError"], false, "{reply}");
    let report = &reply["structuredContent"];
    assert_eq!(report["exit_code"], 12, "{report}");
    assert_eq!(report["cost"]["requests"], expected);
    let id = report["summon"].as_str().unwrap();
    let (code, record) = home.run(&["elegy", id]);
    assert_eq!(code, 0, "{record}");
    assert_eq!(record["data"]["familiar"], "familiar:alpha");
    assert_eq!(record["data"]["result"], *report);
    let checked = home.mcp(
        args,
        "tools/call",
        json!({
            "name": "check_run", "arguments": {"run_id": id}
        }),
    );
    assert_eq!(checked["isError"], false, "{checked}");

    let (code, withdrawn) = home.run(&["familiar", "withdraw", "alpha", "--attune", "fake"]);
    assert_eq!(code, 0, "{withdrawn}");
    assert_eq!(withdrawn["data"]["allowed"], json!([]));
    assert_eq!(tool_call()["structuredContent"]["error"], "not_authorized");
    assert_eq!(server.join().unwrap().len(), expected);
}
