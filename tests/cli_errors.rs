use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "summonr-cli-errors-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn error(&self, args: &[&str]) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &self.0)
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let body: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| panic!("{err}: {output:?}"));
        assert_eq!(body["ok"], false, "{body}");
        body["error"].clone()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn invalid_syntax_identifies_the_offending_argument() {
    let home = Home::new();
    for (args, index) in [
        (&["run", "r", "--unknown", "--json"][..], 2),
        (&["run", "r", "--json", "--json"][..], 3),
        (&["run", "r", "--json", "returning", "json"][..], 4),
        (&["run", "r", "extra", "--json"][..], 2),
        (&["run", "--json"][..], 1),
        (&["run", "r", "--url", "http://127.0.0.1", "--json"][..], 2),
        (&["run", "r", "--timeout", "3s", "--json"][..], 2),
        (
            &["--home", "another-home", "run", "r", "--unknown", "--json"][..],
            4,
        ),
        (&["run", "r", "--home", "--json"][..], 2),
    ] {
        let err = home.error(args);
        assert_eq!(err["code"], "invalid_syntax", "{args:?}: {err}");
        assert_eq!(err["arg_index"], json!(index), "{args:?}: {err}");
    }
}

#[test]
fn absent_input_file_has_no_syntax_index() {
    let home = Home::new();
    let err = home.error(&["run", "r", "--arg-file", "form=./form.txt", "--json"]);
    assert_eq!(err["code"], "invalid_input", "{err}");
    assert!(err.get("arg_index").is_none(), "{err}");
    assert!(
        err["message"].as_str().unwrap().contains("./form.txt"),
        "{err}"
    );
}

#[test]
fn core_status_reports_an_old_core_once_in_json() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    let home = Home::new();
    let runtime = home.0.join("run");
    std::fs::create_dir(&runtime).unwrap();
    let listener = UnixListener::bind(runtime.join("core.sock")).unwrap();
    let fake = std::thread::spawn(move || {
        // The status command first checks whether the socket is reachable.
        listener.accept().unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        let mut size = [0; 4];
        stream.read_exact(&mut size).unwrap();
        let mut frame = vec![0; u32::from_be_bytes(size) as usize];
        stream.read_exact(&mut frame).unwrap();
        let request: Value = serde_json::from_slice(&frame).unwrap();
        assert_eq!(request["method"], "ping");
        let reply = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": request["id"], "result": {
                "version": "0.2.0-test",
                "binary_path": "/home/alice/.cargo/bin/summonr"
            }
        })).unwrap();
        stream.write_all(&(reply.len() as u32).to_be_bytes()).unwrap();
        stream.write_all(&reply).unwrap();
    });
    let output = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .args(["core", "status", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    let warnings = body["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{body}");
    let warning = warnings[0].as_str().unwrap();
    assert!(warning.contains(env!("CARGO_PKG_VERSION")), "{warning}");
    assert!(warning.contains(env!("CARGO_BIN_EXE_summonr")), "{warning}");
    assert!(warning.contains("0.2.0-test"), "{warning}");
    assert!(warning.contains("/home/alice/.cargo/bin/summonr"), "{warning}");
    fake.join().unwrap();
}

#[test]
fn autostart_returns_the_migration_recovery_hint() {
    let home = Home::new();
    let state = home.0.join("state");
    std::fs::create_dir(&state).unwrap();
    let db = rusqlite::Connection::open(state.join("summonr.db")).unwrap();
    db.pragma_update(None, "user_version", i32::MAX).unwrap();
    drop(db);

    let output = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .args(["grimoire", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(8), "{output:?}");
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = body["error"]["message"].as_str().unwrap();
    assert!(error.contains("writer version unknown"), "{error}");
    assert!(error.contains("\nnext: install the same binary everywhere"), "{error}");
}

fn serve_fake_core(
    runtime: &std::path::Path,
    wait_reply: Option<Value>,
) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        Arc,
    };

    std::fs::create_dir_all(runtime).unwrap();
    let listener = UnixListener::bind(runtime.join("core.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    std::thread::spawn(move || {
        while !stop_flag.load(AtomicOrdering::Relaxed) {
            let stream = match listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(_) => break,
            };
            let reply_for_wait = wait_reply.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_nonblocking(false);
                loop {
                    let mut size = [0; 4];
                    if stream.read_exact(&mut size).is_err() {
                        break;
                    }
                    let mut frame = vec![0; u32::from_be_bytes(size) as usize];
                    if stream.read_exact(&mut frame).is_err() {
                        break;
                    }
                    let req: Value = serde_json::from_slice(&frame).unwrap();
                    let method = req["method"].as_str().unwrap_or("");
                    let result = match method {
                        "ping" => json!({
                            "version": env!("CARGO_PKG_VERSION"),
                            "binary_path": env!("CARGO_BIN_EXE_summonr")
                        }),
                        "invoke" | "revive" | "recast" => json!({
                            "summon": "s-test",
                            "ritual": "demo",
                            "version": 1,
                            "warnings": []
                        }),
                        "wait" => match &reply_for_wait {
                            Some(v) => v.clone(),
                            None => break, // drop connection before any verdict
                        },
                        other => panic!("unexpected RPC method `{other}`: {req}"),
                    };
                    let reply = serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": req["id"],
                        "result": result
                    }))
                    .unwrap();
                    let _ = stream.write_all(&(reply.len() as u32).to_be_bytes());
                    let _ = stream.write_all(&reply);
                }
            });
        }
    });
    stop
}

fn run_completed_cmd(args: &[&str], wait_reply: Option<Value>) -> (i32, Value) {
    let home = Home::new();
    let stop = serve_fake_core(&home.0.join("run"), wait_reply);
    let output = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .env("HOME", &home.0)
        .env_remove("SUMMONR_SOCKET")
        .env_remove("XDG_RUNTIME_DIR")
        .args(args)
        .output()
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    let code = output.status.code().unwrap_or(-1);
    let body: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("bad json for {args:?} (exit {code}): {e}\n{output:?}"));
    (code, body)
}

#[test]
fn completed_run_commands_preserve_envelopes_and_exit_codes() {
    let cases: &[(&[&str], bool)] = &[
        (&["wait", "s-test", "--json"], true),
        (&["revive", "s-test", "--json"], false),
        (&["recast", "s-test", "step1", "--json"], false),
        (&["run", "demo", "--wait", "--json"], true),
    ];

    for (args, mirrors_outcome) in cases {
        // 1. Transport error before any verdict -> ok: false, non-zero transport exit (8).
        let (code, body) = run_completed_cmd(args, None);
        assert_eq!(code, 8, "transport error exit for {args:?}: {body}");
        assert_eq!(body["ok"], false, "transport error envelope for {args:?}: {body}");
        assert!(body["outcome"].is_null(), "{args:?}: {body}");
        assert_eq!(body["error"]["code"], "backend_unavailable", "{args:?}: {body}");

        // 2. Failed run -> envelope ok: true, exit code 11.
        let (code, body) = run_completed_cmd(
            args,
            Some(json!({
                "id": "s-test",
                "ritual": "demo",
                "version": 1,
                "status": "ended",
                "outcome": "failed",
                "error": "step exploded",
                "result": null
            })),
        );
        assert_eq!(code, 11, "failed run exit for {args:?}: {body}");
        assert_eq!(body["ok"], true, "failed run envelope ok for {args:?}: {body}");
        assert_eq!(
            body["outcome"],
            if *mirrors_outcome { json!("failed") } else { Value::Null },
            "{args:?}: {body}"
        );
        assert_eq!(body["data"]["outcome"], "failed", "{args:?}: {body}");

        // 3. Successful run -> envelope ok: true, exit code 0.
        let (code, body) = run_completed_cmd(
            args,
            Some(json!({
                "id": "s-test",
                "ritual": "demo",
                "version": 1,
                "status": "ended",
                "outcome": "returned",
                "error": null,
                "result": {"answer": 42}
            })),
        );
        assert_eq!(code, 0, "successful run exit for {args:?}: {body}");
        assert_eq!(body["ok"], true, "successful run envelope ok for {args:?}: {body}");
        assert_eq!(
            body["outcome"],
            if *mirrors_outcome { json!("returned") } else { Value::Null },
            "{args:?}: {body}"
        );
        assert_eq!(body["data"]["result"]["answer"], 42, "{args:?}: {body}");
    }
}

#[test]
fn help_json_and_human_snapshots_are_byte_identical() {
    let run_cli = |args: &[&str]| -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert!(out.stderr.is_empty(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };

    // JSON descriptors: aliases, exit_codes string key order, null fields (data_shape, global keyword).
    let expected_run_json = concat!(
        r#"{"data":{"command":{"aliases":["invoke"],"clauses":["given k=v ...","reading k=PATH ...","through M","at k=v ...","version N","then return [json]","within 5m","returning json","rehearse R","recording PATH","replaying PATH","strict","simulating","brief","tethered"],"command":"run","data_shape":{"error":"why the run did not return, or null","id":"the summon id (s-…)","outcome":"with --wait: the run's verdict (returned, abstained, exhausted, cancelled, invalid, failed, unverified, interrupted, drifted); also at the envelope's top level","result":"the return value, or {partial: …} when the run did not return","ritual":"the ritual's name","status":"`running` or `ended`","usage":"requests, tokens and time used"},"envelope":{"data":"the reply, shaped as data_shape","error":"on ok: false, {code, message}. CLI syntax errors may include a zero-based arg_index","ok":"transport status: the request was understood and answered. A run that failed still has ok: true","outcome":"the run's verdict: data.outcome on run --wait, wait and record; passed or failed on drill; null on every other command and on a run not waited on"},"examples":["summonr run inbox-triage --arg count=10 --wait --json","summonr run route-form --arg-file form=./form.txt --simulate --wait","summonr run r --dry-run --json","summonr invoke inbox-triage given count=10 then return json","summonr invoke route-form reading form=./form.txt simulating then return"],"exit_codes":{"0":"returned or abstained (or accepted, without --wait)","1":"unexpected error","10":"exhausted","11":"failed, invalid, cancelled, interrupted or unverified","12":"drifted (with --replay --strict)","2":"invalid: bad syntax, ritual or input","3":"not found","4":"missing grants; `data.grant_commands` lists the `allow` commands","5":"conflict","7":"--timeout passed; the summon is still running","8":"the core is unavailable"},"flags":[{"flag":"--arg k=v ...","keyword":"given k=v ...","meaning":"Typed ritual inputs"},{"flag":"--arg-file k=PATH ...","keyword":"reading k=PATH ...","meaning":"Ritual inputs whose values are a file's text (at most 1 MiB)"},{"flag":"--model M","keyword":"through M","meaning":"Model override"},{"flag":"--set k=v ...","keyword":"at k=v ...","meaning":"Runtime settings"},{"flag":"--version N","keyword":"version N","meaning":"Pin the preceding target or reagent"},{"flag":"--wait [--json]","keyword":"then return [json]","meaning":"Wait for completion"},{"flag":"--timeout 5m","keyword":"within 5m","meaning":"Bound the wait, not the work"},{"flag":"--json","keyword":"returning json","meaning":"Respond at acceptance as a JSON envelope"},{"flag":"--dry-run","keyword":"rehearse R","meaning":"Preview without executing"},{"flag":"--record PATH","keyword":"recording PATH","meaning":"Record model and tool traffic to a cassette"},{"flag":"--replay PATH","keyword":"replaying PATH","meaning":"Replay a cassette offline instead of calling models and tools"},{"flag":"--strict","keyword":"strict","meaning":"Fail a replay as drifted (exit 12) if recorded entries go unused"},{"flag":"--simulate","keyword":"simulating","meaning":"Answer writes with what they would do, changing nothing"},{"flag":"--brief","keyword":"brief","meaning":"Show only outcome, result, usage and child runs (always fits one reply)"},{"flag":"--cancel-on-drop","keyword":"tethered","meaning":"With run --wait: cancel the summon if this client is killed or stops waiting"},{"flag":"--help","global":true,"keyword":null,"meaning":"Show this command's help (with --json, as a descriptor)"},{"flag":"--home PATH","global":true,"keyword":null,"meaning":"Use PATH as the Summonr home, as SUMMONR_HOME=PATH would (and over it); anywhere on the line"}],"summary":"Execute a saved ritual or a ritual file","usage":"summonr run RITUAL|FILE [--arg k=v ...] [--arg-file k=PATH ...] [--model M] [--set k=v ...] [--wait] [--timeout 5m] [--json]"}},"error":null,"ok":true,"outcome":null,"schema_version":1,"warnings":[]}"#,
        "\n"
    );
    assert_eq!(run_cli(&["help", "run", "--json"]), expected_run_json);

    let expected_mcp_json = concat!(
        r#"{"data":{"command":{"aliases":[],"clauses":["as NAME","via PEER","socket PATH"],"command":"mcp","data_shape":null,"envelope":{"data":"the reply, shaped as data_shape","error":"on ok: false, {code, message}. CLI syntax errors may include a zero-based arg_index","ok":"transport status: the request was understood and answered. A run that failed still has ok: true","outcome":"the run's verdict: data.outcome on run --wait, wait and record; passed or failed on drill; null on every other command and on a run not waited on"},"examples":["summonr mcp --name codex","summonr mcp --socket /run/summonr-agents/agent.sock","summonr mcp --home ./lab"],"exit_codes":{"0":"success","1":"unexpected error","2":"invalid: bad syntax, ritual or input","3":"not found","4":"the familiar cannot sign","5":"conflict","8":"the core is unavailable"},"flags":[{"flag":"--name NAME","keyword":"as NAME","meaning":"Assign a name"},{"flag":"--via PEER","keyword":"via PEER","meaning":"With mcp: reach this pinned peer core instead of this device's"},{"flag":"--socket PATH","keyword":"socket PATH","meaning":"With mcp: connect to an owner's agent.sock (Linux SO_PEERCRED familiar boundary)"},{"flag":"--help","global":true,"keyword":null,"meaning":"Show this command's help (with --json, as a descriptor)"},{"flag":"--home PATH","global":true,"keyword":null,"meaning":"Use PATH as the Summonr home, as SUMMONR_HOME=PATH would (and over it); anywhere on the line"}],"summary":"Serve rituals to other agents over MCP: `mcp` (stdio) or `mcp http ADDR`","usage":"summonr mcp [stdio | http ADDR:PORT] [--name FAMILIAR] [--via PEER] [--socket PATH]"}},"error":null,"ok":true,"outcome":null,"schema_version":1,"warnings":[]}"#,
        "\n"
    );
    assert_eq!(run_cli(&["help", "mcp", "--json"]), expected_mcp_json);

    let expected_help_json = concat!(
        r#"{"data":{"command":{"aliases":[],"clauses":["returning json"],"command":"help","data_shape":{"command":"with COMMAND: this descriptor","commands":"without: every command"},"envelope":{"data":"the reply, shaped as data_shape","error":"on ok: false, {code, message}. CLI syntax errors may include a zero-based arg_index","ok":"transport status: the request was understood and answered. A run that failed still has ok: true","outcome":"the run's verdict: data.outcome on run --wait, wait and record; passed or failed on drill; null on every other command and on a run not waited on"},"examples":["summonr help run --json","summonr run --help"],"exit_codes":{"0":"success","1":"unexpected error","2":"invalid: bad syntax, ritual or input","3":"not found","4":"not authorized","5":"conflict","8":"the core is unavailable"},"flags":[{"flag":"--json","keyword":"returning json","meaning":"Respond at acceptance as a JSON envelope"},{"flag":"--help","global":true,"keyword":null,"meaning":"Show this command's help (with --json, as a descriptor)"},{"flag":"--home PATH","global":true,"keyword":null,"meaning":"Use PATH as the Summonr home, as SUMMONR_HOME=PATH would (and over it); anywhere on the line"}],"summary":"Show this help","usage":"summonr help [COMMAND | all | --all] [--json]"}},"error":null,"ok":true,"outcome":null,"schema_version":1,"warnings":[]}"#,
        "\n"
    );
    assert_eq!(run_cli(&["help", "help", "--json"]), expected_help_json);

    // Human help snapshots (flag style and keyword style).
    let expected_mcp_human = "\
summonr mcp — Serve rituals to other agents over MCP: `mcp` (stdio) or `mcp http ADDR`

usage: summonr mcp [stdio | http ADDR:PORT] [--name FAMILIAR] [--via PEER] [--socket PATH]

flags:
  as NAME                --name NAME          Assign a name
  via PEER               --via PEER           With mcp: reach this pinned peer core instead of this device's
  socket PATH            --socket PATH        With mcp: connect to an owner's agent.sock (Linux SO_PEERCRED familiar boundary)
  --help                                      Show this command's help (with --json, as a descriptor)
  --home PATH                                 Use PATH as the Summonr home, as SUMMONR_HOME=PATH would (and over it); anywhere on the line

examples:
  summonr mcp --name codex
  summonr mcp --socket /run/summonr-agents/agent.sock
  summonr mcp --home ./lab

exit codes:
    0  success
    1  unexpected error
    2  invalid: bad syntax, ritual or input
    3  not found
    4  the familiar cannot sign
    5  conflict
    8  the core is unavailable

With --json, `ok` is transport status (a failed run is ok: true); the run's verdict is the envelope's top-level `outcome`.
";
    assert_eq!(run_cli(&["help", "mcp"]), expected_mcp_human);

    let expected_run_flag_human = "\
summonr run — Execute a saved ritual or a ritual file
  also: invoke

usage: summonr run RITUAL|FILE [--arg k=v ...] [--arg-file k=PATH ...] [--model M] [--set k=v ...] [--wait] [--timeout 5m] [--json]

flags:
  --arg k=v ...          given k=v ...        Typed ritual inputs
  --arg-file k=PATH ...  reading k=PATH ...   Ritual inputs whose values are a file's text (at most 1 MiB)
  --model M              through M            Model override
  --set k=v ...          at k=v ...           Runtime settings
  --version N            version N            Pin the preceding target or reagent
  --wait [--json]        then return [json]   Wait for completion
  --timeout 5m           within 5m            Bound the wait, not the work
  --json                 returning json       Respond at acceptance as a JSON envelope
  --dry-run              rehearse R           Preview without executing
  --record PATH          recording PATH       Record model and tool traffic to a cassette
  --replay PATH          replaying PATH       Replay a cassette offline instead of calling models and tools
  --strict               strict               Fail a replay as drifted (exit 12) if recorded entries go unused
  --simulate             simulating           Answer writes with what they would do, changing nothing
  --brief                brief                Show only outcome, result, usage and child runs (always fits one reply)
  --cancel-on-drop       tethered             With run --wait: cancel the summon if this client is killed or stops waiting
  --help                                      Show this command's help (with --json, as a descriptor)
  --home PATH                                 Use PATH as the Summonr home, as SUMMONR_HOME=PATH would (and over it); anywhere on the line

examples:
  summonr run inbox-triage --arg count=10 --wait --json
  summonr run route-form --arg-file form=./form.txt --simulate --wait
  summonr run r --dry-run --json
  summonr invoke inbox-triage given count=10 then return json
  summonr invoke route-form reading form=./form.txt simulating then return

exit codes:
    0  returned or abstained (or accepted, without --wait)
    1  unexpected error
    2  invalid: bad syntax, ritual or input
    3  not found
    4  missing grants; `data.grant_commands` lists the `allow` commands
    5  conflict
    7  --timeout passed; the summon is still running
    8  the core is unavailable
   10  exhausted
   11  failed, invalid, cancelled, interrupted or unverified
   12  drifted (with --replay --strict)

With --json, `ok` is transport status (a failed run is ok: true); the run's verdict is the envelope's top-level `outcome`.
";
    assert_eq!(run_cli(&["invoke", "--help"]), expected_run_flag_human);
}

#[test]
fn run_dispatch_phases_order_and_routing() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        Arc,
    };

    let home = Home::new();
    let dead_sock = home.0.join("missing-agent.sock");

    // 1. Help early returns happen before possession check (dead SUMMONR_SOCKET is ignored).
    let help_out = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .env("SUMMONR_SOCKET", &dead_sock)
        .args(["help", "--json"])
        .output()
        .unwrap();
    assert!(help_out.status.success(), "{help_out:?}");
    let help_body: Value = serde_json::from_slice(&help_out.stdout).unwrap();
    assert_eq!(help_body["ok"], true);
    assert!(help_body["data"]["commands"].is_array());

    // 2. MCP early returns happen before possession check (bad transport & bad clause combos).
    let mcp_bad_transport = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .env("SUMMONR_SOCKET", &dead_sock)
        .args(["mcp", "bogus", "--json"])
        .output()
        .unwrap();
    assert_eq!(mcp_bad_transport.status.code(), Some(2), "{mcp_bad_transport:?}");
    let body: Value = serde_json::from_slice(&mcp_bad_transport.stdout).unwrap();
    assert_eq!(body["error"]["code"], "invalid_syntax");
    assert_eq!(body["error"]["arg_index"], json!(1));

    let mcp_bad_clause = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .env("SUMMONR_SOCKET", &dead_sock)
        .args(["mcp", "http", "--name", "alice", "--json"])
        .output()
        .unwrap();
    assert_eq!(mcp_bad_clause.status.code(), Some(2), "{mcp_bad_clause:?}");
    let body: Value = serde_json::from_slice(&mcp_bad_clause.stdout).unwrap();
    assert_eq!(body["error"]["code"], "invalid_syntax");

    // 3 & 4. Possessed `core status` and possessed refusal over agent.sock.
    let agent_sock = home.0.join("agent.sock");
    let listener = UnixListener::bind(&agent_sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let agent_srv = std::thread::spawn(move || {
        while !stop_flag.load(AtomicOrdering::Relaxed) {
            let mut stream = match listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(_) => break,
            };
            let _ = stream.set_nonblocking(false);
            let mut size = [0; 4];
            if stream.read_exact(&mut size).is_err() {
                continue;
            }
            let mut frame = vec![0; u32::from_be_bytes(size) as usize];
            if stream.read_exact(&mut frame).is_err() {
                continue;
            }
            let req: Value = serde_json::from_slice(&frame).unwrap();
            assert_eq!(req["method"], "agent_whoami");
            let reply = serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": req["id"],
                "result": {
                    "familiar": "scout",
                    "user": "summonr-scout",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }))
            .unwrap();
            let _ = stream.write_all(&(reply.len() as u32).to_be_bytes());
            let _ = stream.write_all(&reply);
        }
    });

    let status_out = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .env("SUMMONR_SOCKET", &agent_sock)
        .args(["core", "status", "--json"])
        .output()
        .unwrap();
    assert!(status_out.status.success(), "{status_out:?}");
    let status_body: Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_body["data"]["possessed"], true);
    assert_eq!(status_body["data"]["familiar"], "scout");

    let refused_out = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .env("SUMMONR_SOCKET", &agent_sock)
        .args(["core", "stop", "--json"])
        .output()
        .unwrap();
    assert_eq!(refused_out.status.code(), Some(4), "{refused_out:?}");
    let refused_body: Value = serde_json::from_slice(&refused_out.stdout).unwrap();
    assert_eq!(refused_body["error"]["code"], "not_authorized");
    assert!(
        refused_body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("belongs to the owner"),
        "{refused_body}"
    );

    stop.store(true, AtomicOrdering::Relaxed);
    agent_srv.join().unwrap();

    // 5. Owner connection path routes connected commands over core.sock.
    let owner_home = Home::new();
    let owner_rt = owner_home.0.join("run");
    std::fs::create_dir_all(&owner_rt).unwrap();
    let owner_listener = UnixListener::bind(owner_rt.join("core.sock")).unwrap();
    owner_listener.set_nonblocking(true).unwrap();
    let owner_stop = Arc::new(AtomicBool::new(false));
    let owner_flag = Arc::clone(&owner_stop);
    let owner_srv = std::thread::spawn(move || {
        while !owner_flag.load(AtomicOrdering::Relaxed) {
            let stream = match owner_listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(_) => break,
            };
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_nonblocking(false);
                loop {
                    let mut size = [0; 4];
                    if stream.read_exact(&mut size).is_err() {
                        break;
                    }
                    let mut frame = vec![0; u32::from_be_bytes(size) as usize];
                    if stream.read_exact(&mut frame).is_err() {
                        break;
                    }
                    let req: Value = serde_json::from_slice(&frame).unwrap();
                    let result = match req["method"].as_str().unwrap_or("") {
                        "ping" => json!({
                            "version": env!("CARGO_PKG_VERSION"),
                            "binary_path": env!("CARGO_BIN_EXE_summonr")
                        }),
                        "list" => json!([]),
                        other => panic!("unexpected owner RPC method `{other}`"),
                    };
                    let reply = serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": req["id"],
                        "result": result
                    }))
                    .unwrap();
                    let _ = stream.write_all(&(reply.len() as u32).to_be_bytes());
                    let _ = stream.write_all(&reply);
                }
            });
        }
    });

    let circle_out = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &owner_home.0)
        .env("HOME", &owner_home.0)
        .env_remove("SUMMONR_SOCKET")
        .env_remove("XDG_RUNTIME_DIR")
        .args(["circle", "--json"])
        .output()
        .unwrap();
    owner_stop.store(true, AtomicOrdering::Relaxed);
    owner_srv.join().unwrap();

    assert!(circle_out.status.success(), "{circle_out:?}");
    let circle_body: Value = serde_json::from_slice(&circle_out.stdout).unwrap();
    assert_eq!(circle_body["ok"], true);
    assert_eq!(circle_body["data"], json!([]));
}

#[test]
fn removed_terminal_ui_commands_are_unknown_and_no_args_prints_help() {
    let home = Home::new();

    // No arguments always prints help and exits 0.
    let no_args = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .output()
        .unwrap();
    assert!(no_args.status.success(), "{no_args:?}");
    let stdout = String::from_utf8_lossy(&no_args.stdout);
    assert!(stdout.contains("SUMMONR"), "{stdout}");

    // Every removed terminal UI command (both spellings) returns unknown command (exit 2).
    for cmd in ["scry", "watch", "daemon", "panel", "console", "shell"] {
        let err = home.error(&[cmd, "--json"]);
        assert_eq!(err["code"], "invalid_syntax", "{cmd}: {err}");
        assert!(
            err["message"].as_str().unwrap_or("").contains("unknown command"),
            "{cmd}: {err}"
        );
    }
}

#[test]
fn history_limit_rejects_zero_and_over_1000() {
    let home = Home::new();
    for bad in ["0", "1001"] {
        let err = home.error(&["history", "--limit", bad, "--json"]);
        assert_eq!(err["code"], "invalid_syntax", "--limit {bad}: {err}");
        let err_kw = home.error(&["history", "limit", bad, "--json"]);
        assert_eq!(err_kw["code"], "invalid_syntax", "limit {bad}: {err_kw}");
    }

    let output = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .current_dir(&home.0)
        .args(["history", "--before", "s-unknown", "--json"])
        .output()
        .unwrap();
    let _ = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .args(["core", "stop", "--json"])
        .output();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let body: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{err}: {output:?}"));
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
}

#[test]
fn empty_summonr_home_and_empty_home_flag_fail_before_creating_anything() {
    let dir = Home::new();

    for (val, args) in [
        ("", &["list", "--json"][..]),
        ("   ", &["list", "--json"][..]),
        ("", &["list"][..]),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", val)
            .current_dir(&dir.0)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{val:?} {args:?}: {output:?}");
        if args.contains(&"--json") {
            let body: Value = serde_json::from_slice(&output.stdout)
                .unwrap_or_else(|err| panic!("{err}: {output:?}"));
            assert_eq!(body["ok"], false, "{body}");
            assert!(
                body["error"]["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("SUMMONR_HOME"),
                "{body}"
            );
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("SUMMONR_HOME"), "{stderr}");
        }
        assert!(!dir.0.join("config").exists(), "config/ must not be created");
        assert!(!dir.0.join("state").exists(), "state/ must not be created");
        assert!(!dir.0.join("run").exists(), "run/ must not be created");
    }

    for args in [
        &["--home", "", "list", "--json"][..],
        &["--home=", "list", "--json"][..],
        &["--home", "   ", "list", "--json"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env_remove("SUMMONR_HOME")
            .current_dir(&dir.0)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let body: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| panic!("{err}: {output:?}"));
        assert_eq!(body["ok"], false, "{body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("--home"),
            "{body}"
        );
        assert!(!dir.0.join("config").exists(), "config/ must not be created");
        assert!(!dir.0.join("state").exists(), "state/ must not be created");
        assert!(!dir.0.join("run").exists(), "run/ must not be created");
    }
}

#[test]
fn cli_voice_suggestions_and_json_error_codes_stay_stable() {
    let home = Home::new();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &home.0)
            .args(args)
            .output()
            .unwrap()
    };

    // 1. Unknown verb & unknown clause in JSON mode keep exit 2 and invalid_syntax.
    for (args, needle, idx) in [
        (&["status", "--json"][..], "summonr core status", 0),
        (&["ps", "--json"][..], "summonr circle", 0),
        (&["summons", "--json"][..], "summonr circle", 0),
        (&["inscrib", "--json"][..], "summonr inscribe", 0),
        (&["xyzzyplugh", "--json"][..], "summonr help", 0),
        (&["allow", "r", "--frm", "file", "--json"][..], "--from", 2),
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(body["ok"], false, "{body}");
        assert_eq!(body["error"]["code"], "invalid_syntax", "{args:?}: {body}");
        assert_eq!(body["error"]["arg_index"], json!(idx), "{args:?}: {body}");
        let msg = body["error"]["message"].as_str().unwrap();
        assert!(msg.contains(needle), "{args:?}: {msg}");
        assert!(!msg.starts_with("argument "), "{args:?}: {msg}");
    }

    // 2. Save two rituals in the temp home, run one, and create a familiar.
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rituals");
    for file in ["classify-message.yaml", "inbox-triage.yaml"] {
        let p = fixtures.join(file);
        let out = run(&["inscribe", p.to_str().unwrap(), "--json"]);
        assert!(out.status.success(), "inscribe {file}: {out:?}");
    }

    // Unknown ritual name suggests the nearest saved ritual (both human and JSON).
    let out = run(&["run", "classify-mesage", "--model", "mock/keyword"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("did you mean `classify-message`?"), "{stderr}");

    let out = run(&["run", "classify-mesage", "--model", "mock/keyword", "--json"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("did you mean `classify-message`?"),
        "{body}"
    );

    // Unknown ritual name with --version still reports missing ritual (not missing version),
    // while an existing ritual with a missing version reports missing version.
    let out = run(&["grimoire", "read", "classify-mesage", "--version", "2", "--json"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("did you mean `classify-message`?"),
        "{body}"
    );

    let out = run(&["grimoire", "read", "classify-message", "--version", "99", "--json"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert_eq!(
        body["error"]["message"],
        "ritual `classify-message` has no version 99"
    );

    // Run classify-message once to produce a real summon ID, then query a 1-char typo.
    let out = run(&[
        "run",
        "classify-message",
        "--arg",
        "text=your receipt",
        "--model",
        "mock/keyword",
        "--wait",
        "--json",
    ]);
    assert!(out.status.success(), "run classify-message: {out:?}");
    let run_body: Value = serde_json::from_slice(&out.stdout).unwrap();
    let real_id = run_body["data"]["id"].as_str().unwrap().to_string();
    let mut chars: Vec<char> = real_id.chars().collect();
    let last = chars.last_mut().unwrap();
    *last = if *last == '0' { '1' } else { '0' };
    let typo_id: String = chars.into_iter().collect();

    let out = run(&["elegy", &typo_id, "--json"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains(&format!("did you mean `{real_id}`?")),
        "{body}"
    );

    // Unknown familiar name suggests the nearest active familiar.
    let out = run(&["familiar", "new", "scribe", "--json"]);
    assert!(out.status.success(), "familiar new: {out:?}");
    let out = run(&["familiar", "revoke", "scrib", "--json"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("did you mean `scribe`?"),
        "{body}"
    );

    let _ = run(&["core", "stop"]);
}

#[test]
fn stopped_core_status_parses_config_and_reports_parse_errors() {
    let home = Home::new();
    let cfg_dir = home.0.join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();

    // 1. No config.yaml yet: config_loaded is false, config_valid is true, defaults reported.
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &home.0)
            .args(args)
            .output()
            .unwrap()
    };

    let out = run(&["core", "status", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["data"]["running"], false, "{body}");
    assert_eq!(body["data"]["config_loaded"], false, "{body}");
    assert_eq!(body["data"]["config_valid"], true, "{body}");
    assert!(body["data"]["config_error"].is_null(), "{body}");
    assert!(
        body["data"]["ollama_url"]
            .as_str()
            .is_some_and(|u| u.starts_with("http")),
        "{body}"
    );

    // 2. Valid config.yaml: config_loaded is true, config_valid is true, custom ollama_url reported.
    let cfg_path = cfg_dir.join("config.yaml");
    std::fs::write(&cfg_path, "ollama_url: http://127.0.0.1:11499\n").unwrap();
    let out = run(&["core", "status", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["data"]["running"], false, "{body}");
    assert_eq!(body["data"]["config_loaded"], true, "{body}");
    assert_eq!(body["data"]["config_valid"], true, "{body}");
    assert!(body["data"]["config_error"].is_null(), "{body}");
    assert_eq!(body["data"]["ollama_url"], "http://127.0.0.1:11499", "{body}");

    // 3. Unparseable config.yaml: config_loaded is false, config_valid is false, config_error names the problem.
    std::fs::write(
        &cfg_path,
        "ollama_url: http://127.0.0.1:11434\nbogus_unknown_key: 123\n",
    )
    .unwrap();
    let out = run(&["core", "status", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["data"]["running"], false, "{body}");
    assert_eq!(body["data"]["config_loaded"], false, "{body}");
    assert_eq!(body["data"]["config_valid"], false, "{body}");
    let err = body["data"]["config_error"]
        .as_str()
        .expect("config_error must be a string when invalid");
    assert!(err.contains("bogus_unknown_key"), "{err}");
    assert!(body["data"]["ollama_url"].is_null(), "{body}");

    // Human `core status` also reports the invalid config instead of saying any command starts a core.
    let human = run(&["core", "status"]);
    assert!(human.status.success(), "{human:?}");
    let human_txt = String::from_utf8_lossy(&human.stdout);
    assert!(human_txt.contains("bogus_unknown_key"), "{human_txt}");
    assert!(!human_txt.contains("Any command starts one."), "{human_txt}");

    // 4. `launch check --json` on the same broken config reports the parse error with a "fix config.yaml" fix,
    // without suggesting pasting an `agents:` block.
    let check_out = run(&["launch", "check", "--json"]);
    assert_eq!(check_out.status.code(), Some(15), "{check_out:?}");
    let check_body: Value = serde_json::from_slice(&check_out.stdout).unwrap();
    let cfg_check = &check_body["data"]["checks"][0];
    assert_eq!(cfg_check["id"], "config", "{cfg_check}");
    assert_eq!(cfg_check["status"], "fail", "{cfg_check}");
    assert!(
        cfg_check["detail"]
            .as_str()
            .unwrap()
            .contains("bogus_unknown_key"),
        "{cfg_check}"
    );
    let fix = cfg_check["fix"].as_str().unwrap();
    assert!(
        fix.to_ascii_lowercase().contains("fix") && fix.contains("config.yaml"),
        "{fix}"
    );
    assert!(
        !fix.contains("agents:"),
        "parse error fix must not suggest adding agents:: {fix}"
    );
}

#[test]
fn pool_draws_cli_filters_and_help_pool_work_end_to_end() {
    let home = Home::new();
    let cfg_dir = home.0.join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.yaml"),
        "pools:\n  alpha:\n    requests: 10\n    every: 30d\n    cost_center: cc-alpha\n    rituals: [classify-message]\n  beta:\n    requests: 10\n    every: 30d\n    cost_center: cc-beta\n    rituals: [classify-message]\n",
    )
    .unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &home.0)
            .args(args)
            .output()
            .unwrap()
    };

    // `help pool` lists list, draws, kill, and filter flags.
    let help_out = run(&["help", "pool"]);
    assert!(help_out.status.success(), "{help_out:?}");
    let help_txt = String::from_utf8_lossy(&help_out.stdout);
    for needle in ["list", "draws", "kill", "--cost-center", "--caller", "--ritual-hash"] {
        assert!(help_txt.contains(needle), "help pool missing `{needle}`:\n{help_txt}");
    }

    let ins = run(&["inscribe", "tests/fixtures/rituals/classify-message.yaml", "--json"]);
    assert!(ins.status.success(), "{ins:?}");
    let ins_body: Value = serde_json::from_slice(&ins.stdout).unwrap();
    let hash = ins_body["data"]["hash"].as_str().unwrap().to_string();

    let r = run(&[
        "run",
        "classify-message",
        "--arg",
        "text=receipt",
        "--model",
        "mock/keyword",
        "--wait",
        "--json",
    ]);
    assert!(r.status.success(), "{r:?}");

    // Filter by `--cost-center` (matches only `alpha`, not `beta`).
    let cc_out = run(&["pools", "draws", "--cost-center", "cc-alpha", "--json"]);
    assert!(cc_out.status.success(), "{cc_out:?}");
    let cc_body: Value = serde_json::from_slice(&cc_out.stdout).unwrap();
    let cc_rows = cc_body["data"].as_array().unwrap();
    assert_eq!(cc_rows.len(), 1, "{cc_body}");
    assert_eq!(cc_rows[0]["pool"], "alpha", "{cc_body}");

    // Filter by keyword spelling (`pool`, `caller`, `ritual-hash`, `limit`).
    let kw_out = run(&[
        "pool",
        "draws",
        "pool",
        "beta",
        "caller",
        "owner",
        "ritual-hash",
        &hash,
        "limit",
        "1",
        "returning",
        "json",
    ]);
    assert!(kw_out.status.success(), "{kw_out:?}");
    let kw_body: Value = serde_json::from_slice(&kw_out.stdout).unwrap();
    let kw_rows = kw_body["data"].as_array().unwrap();
    assert_eq!(kw_rows.len(), 1, "{kw_body}");
    assert_eq!(kw_rows[0]["pool"], "beta", "{kw_body}");

    // Non-matching caller returns 0 rows.
    let empty_out = run(&["pools", "draws", "--caller", "familiar:nobody", "--json"]);
    assert!(empty_out.status.success(), "{empty_out:?}");
    let empty_body: Value = serde_json::from_slice(&empty_out.stdout).unwrap();
    assert_eq!(empty_body["data"].as_array().unwrap().len(), 0, "{empty_body}");

    let _ = run(&["core", "stop"]);
}

#[test]
fn data_assert_ends_with_invalid_and_book_documents_invalid_outcome() {
    let home = Home::new();
    let ritual_path = home.0.join("guard-check.yaml");
    std::fs::write(
        &ritual_path,
        r#"ritual: guard-check
mana: {requests: 0, tool_calls: 4}
inputs:
  ok: {type: boolean}
steps:
  - id: explicit_guard
    operation: data.assert
    arguments:
      condition: "${inputs.ok}"
      message: "guard rejected input"
  - assert: inputs.ok
    message: "shorthand guard rejected input"
return:
  ok: "${inputs.ok}"
"#,
    )
    .unwrap();

    let drill_path = home.0.join("guard-check.drill.yaml");
    std::fs::write(
        &drill_path,
        r#"drill: guard-check-cases
ritual: guard-check
cases:
  - id: false-is-invalid
    inputs: {ok: false}
    expect: {outcome: invalid}
"#,
    )
    .unwrap();

    let run_cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &home.0)
            .args(args)
            .output()
            .unwrap()
    };

    let ins = run_cli(&["inscribe", ritual_path.to_str().unwrap()]);
    assert!(ins.status.success(), "{ins:?}");

    let failed_run = run_cli(&[
        "run",
        "guard-check",
        "--arg",
        "ok=false",
        "--wait",
        "--json",
    ]);
    assert_eq!(failed_run.status.code(), Some(11), "{failed_run:?}");
    let body: Value = serde_json::from_slice(&failed_run.stdout).unwrap();
    assert_eq!(body["outcome"], "invalid", "{body}");
    assert_eq!(body["data"]["outcome"], "invalid", "{body}");
    assert!(
        body["data"]["error"]
            .as_str()
            .unwrap()
            .contains("guard rejected input"),
        "{body}"
    );

    let drill_out = run_cli(&["drill", "guard-check", "--against", drill_path.to_str().unwrap()]);
    assert!(drill_out.status.success(), "{drill_out:?}");

    let _ = run_cli(&["core", "stop"]);

    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let data_md = std::fs::read_to_string(repo.join("book/src/language/data.md")).unwrap();
    let assert_row = data_md
        .lines()
        .find(|l| l.contains("| `data.assert` |"))
        .expect("data.assert row in data.md");
    assert!(
        assert_row.contains("`invalid`"),
        "data.md must state `data.assert` ends the run as `invalid`: {assert_row}"
    );

    let format_md =
        std::fs::read_to_string(repo.join("book/src/language/ritual-format.md")).unwrap();
    assert!(
        format_md.contains("`data.assert`") && format_md.contains("`invalid`") && format_md.contains("- assert:"),
        "ritual-format.md must note `- assert:` / `- fail:` end runs as `invalid`"
    );
    let assert_bullet = format_md
        .lines()
        .find(|l| l.contains("- assert:"))
        .expect("assert shorthand bullet in ritual-format.md");
    assert!(
        assert_bullet.contains("`invalid`"),
        "ritual-format.md shorthand line must state `invalid` outcome: {assert_bullet}"
    );

    for rel in ["book/src/language/outcomes.md", "book/src/start/words.md"] {
        let page = std::fs::read_to_string(repo.join(rel)).unwrap();
        let invalid_row = page
            .lines()
            .find(|l| l.starts_with("| `invalid` |"))
            .unwrap_or_else(|| panic!("missing `invalid` row in {rel}"));
        let failed_row = page
            .lines()
            .find(|l| l.starts_with("| `failed` |"))
            .unwrap_or_else(|| panic!("missing `failed` row in {rel}"));
        assert!(
            invalid_row.contains("data.assert") || invalid_row.contains("data.*"),
            "{rel} `invalid` row must mention data.*/data.assert checks: {invalid_row}"
        );
        assert!(
            !failed_row.contains("assertion"),
            "{rel} `failed` row must not claim assertions end as `failed`: {failed_row}"
        );
    }
}

#[test]
fn cli_json_and_mcp_response_mapping_matches_live_shapes_and_book() {
    use std::io::Write;
    use std::process::Stdio;

    let home = Home::new();
    let ritual_path = home.0.join("echo-ok.yaml");
    std::fs::write(
        &ritual_path,
        r#"ritual: echo-ok
mana: {requests: 0, tool_calls: 2}
inputs:
  ok: {type: boolean}
steps:
  - id: check
    operation: data.assert
    arguments: {condition: "${inputs.ok}", message: "not ok"}
return:
  ok: "${inputs.ok}"
"#,
    )
    .unwrap();

    let run_cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &home.0)
            .args(args)
            .output()
            .unwrap()
    };

    assert!(run_cli(&["inscribe", ritual_path.to_str().unwrap()]).status.success());

    let cli_run_out = run_cli(&["run", "echo-ok", "--arg", "ok=true", "--wait", "--json"]);
    assert!(cli_run_out.status.success(), "{cli_run_out:?}");
    let cli_run: Value = serde_json::from_slice(&cli_run_out.stdout).unwrap();
    assert_eq!(cli_run["outcome"], "returned", "{cli_run}");
    assert_eq!(cli_run["data"]["status"], "ended", "{cli_run}");
    assert_eq!(cli_run["data"]["outcome"], "returned", "{cli_run}");
    assert!(cli_run["data"].get("state").is_none(), "{cli_run}");
    let run_id = cli_run["data"]["id"].as_str().unwrap().to_string();

    let cli_rec_out = run_cli(&["record", &run_id, "--json"]);
    assert!(cli_rec_out.status.success(), "{cli_rec_out:?}");
    let cli_rec: Value = serde_json::from_slice(&cli_rec_out.stdout).unwrap();
    assert_eq!(cli_rec["outcome"], "returned", "{cli_rec}");
    assert!(cli_rec["data"]["events"].is_array(), "{cli_rec}");

    let cli_pet_out = run_cli(&["petition", "--json"]);
    assert!(cli_pet_out.status.success(), "{cli_pet_out:?}");
    let cli_pet: Value = serde_json::from_slice(&cli_pet_out.stdout).unwrap();
    assert!(cli_pet["data"].is_array(), "{cli_pet}");

    // Compare against MCP structuredContent for run_ritual, check_run, get_record, list_held_actions.
    let mut child = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .env("SUMMONR_HOME", &home.0)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for msg in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "run_ritual", "arguments": {"name": "echo-ok", "inputs": {"ok": true}}}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "check_run", "arguments": {"run_id": run_id}}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "get_record", "arguments": {"run_id": run_id}}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "list_held_actions", "arguments": {}}}),
        ] {
            writeln!(stdin, "{msg}").unwrap();
        }
    }
    let mcp_out = child.wait_with_output().unwrap();
    assert!(mcp_out.status.success(), "{mcp_out:?}");
    let replies: std::collections::BTreeMap<u64, Value> = String::from_utf8_lossy(&mcp_out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| Some((v["id"].as_u64()?, v["result"]["structuredContent"].clone())))
        .collect();

    for id in [2u64, 3u64] {
        let sc = &replies[&id];
        assert_eq!(sc["state"], "returned", "{sc}");
        assert!(sc.get("outcome").is_none(), "MCP compact response uses `state`, not `outcome`: {sc}");
        assert!(sc["run_id"].is_string(), "{sc}");
        assert_eq!(sc["result"], json!({"ok": true}), "{sc}");
    }
    assert!(replies[&4]["run"].is_object() && replies[&4]["events"].is_array(), "{}", replies[&4]);
    assert!(replies[&5]["held"].is_array() && replies[&5]["note"].is_string(), "{}", replies[&5]);

    let _ = run_cli(&["core", "stop"]);

    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mcp_md = std::fs::read_to_string(repo.join("book/src/cli-mcp/mcp.md")).unwrap();
    for needle in ["`state`", "`outcome`", "`run_id`", "`held`", "`get_record`", "`list_held_actions`"] {
        assert!(mcp_md.contains(needle), "mcp.md missing {needle} in CLI/MCP mapping");
    }
    let cli_md = std::fs::read_to_string(repo.join("book/src/cli-mcp/cli.md")).unwrap();
    assert!(
        cli_md.contains("`state`") && cli_md.contains("mcp.md"),
        "cli.md JSON envelope section must cross-reference MCP's `state` mapping"
    );
}
