mod common;
use common::{repo_root, CliHome};
use serde_json::{json, Value};
use std::process::Command;
use std::sync::atomic::Ordering;

fn cli_error(home: &CliHome, args: &[&str]) -> Value {
    let output = home.cmd().args(args).output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let body: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{err}: {output:?}"));
    assert_eq!(body["ok"], false, "{body}");
    body["error"].clone()
}

#[test]
fn invalid_syntax_identifies_the_offending_argument() {
    let home = CliHome::new("summonr-cli-errors");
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
        let err = cli_error(&home, args);
        assert_eq!(err["code"], "invalid_syntax", "{args:?}: {err}");
        assert_eq!(err["arg_index"], json!(index), "{args:?}: {err}");
    }
}

#[test]
fn absent_input_file_has_no_syntax_index() {
    let home = CliHome::new("summonr-cli-errors");
    let err = cli_error(&home, &["run", "r", "--arg-file", "form=./form.txt", "--json"]);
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

    let home = CliHome::new("summonr-cli-errors");
    let runtime = home.join("run");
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
    let output = home.cmd().args(["core", "status", "--json"]).output().unwrap();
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
    let _ = std::fs::remove_file(runtime.join("core.sock"));
}

#[test]
fn autostart_returns_the_migration_recovery_hint() {
    let home = CliHome::new("summonr-cli-errors");
    let state = home.join("state");
    std::fs::create_dir(&state).unwrap();
    // Minimal valid 1-page SQLite3 database with `PRAGMA user_version = i32::MAX`
    // and no `core_meta` table.
    let mut sqlite_page = vec![0u8; 4096];
    sqlite_page[0..16].copy_from_slice(b"SQLite format 3\0");
    sqlite_page[16..24].copy_from_slice(&[0x10, 0x00, 1, 1, 0, 64, 32, 32]);
    sqlite_page[24..28].copy_from_slice(&1u32.to_be_bytes());
    sqlite_page[28..32].copy_from_slice(&1u32.to_be_bytes());
    sqlite_page[56..60].copy_from_slice(&1u32.to_be_bytes());
    sqlite_page[60..64].copy_from_slice(&i32::MAX.to_be_bytes());
    sqlite_page[92..96].copy_from_slice(&1u32.to_be_bytes());
    sqlite_page[96..100].copy_from_slice(&3_046_000u32.to_be_bytes());
    sqlite_page[100] = 0x0d;
    sqlite_page[105..107].copy_from_slice(&4096u16.to_be_bytes());
    std::fs::write(state.join("summonr.db"), sqlite_page).unwrap();

    let (code, body) = home.run_json(&["grimoire", "--json"]);
    assert_eq!(code, 8, "{body}");
    let error = body["error"]["message"].as_str().unwrap();
    assert!(error.contains("writer version unknown"), "{error}");
    assert!(error.contains("\nnext: install the same binary everywhere"), "{error}");
}

fn serve_fake_core(
    runtime: &std::path::Path,
    wait_reply: Option<Value>,
) -> (std::sync::Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>) {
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
    let handle = std::thread::spawn(move || {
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
    (stop, handle)
}

fn run_completed_cmd(args: &[&str], wait_reply: Option<Value>) -> (i32, Value) {
    let home = CliHome::new("summonr-cli-errors");
    let runtime = home.join("run");
    let (stop, handle) = serve_fake_core(&runtime, wait_reply);
    let (code, body) = home.run_json(args);
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
    let _ = std::fs::remove_file(runtime.join("core.sock"));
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
        r#"{"data":{"command":{"aliases":["invoke"],"clauses":["given k=v ...","reading k=PATH ...","through M","at k=v ...","version N","then return [json]","within 5m","returning json","rehearse R","recording PATH","replaying PATH","strict","simulating","brief","full","tethered"],"command":"run","data_shape":{"error":"why the run did not return, or null","id":"the summon id (s-…)","outcome":"with --wait: the run's verdict (returned, abstained, held, exhausted, cancelled, invalid, failed, unverified, interrupted, drifted); also at the envelope's top level","result":"the return value, or {partial: …} when the run did not return","ritual":"the ritual's name","status":"`running` or `ended`","usage":"requests, tokens and time used"},"envelope":{"data":"the reply, shaped as data_shape","error":"on ok: false, {code, message}. CLI syntax errors may include a zero-based arg_index","ok":"transport status: the request was understood and answered. A run that failed still has ok: true","outcome":"the run's verdict: data.outcome on run --wait, wait and record; passed or failed on drill; null on every other command and on a run not waited on"},"examples":["summonr run inbox-triage --arg count=10 --wait --json","summonr run route-form --arg-file form=./form.txt --simulate --wait","summonr run r --dry-run --json","summonr invoke inbox-triage given count=10 then return json","summonr invoke route-form reading form=./form.txt simulating then return"],"exit_codes":{"0":"returned or abstained (or accepted, without --wait)","1":"unexpected error","10":"exhausted","11":"failed, invalid, cancelled, interrupted or unverified","12":"drifted (with --replay --strict)","2":"invalid: bad syntax, ritual or input","3":"not found","4":"missing grants; `data.grant_commands` lists the `allow` commands","5":"conflict","6":"held: the run ended with a write waiting for approval (`data.held` lists the petitions); nothing failed","7":"--timeout passed; the summon is still running","8":"the core is unavailable"},"flags":[{"flag":"--arg k=v ...","keyword":"given k=v ...","meaning":"Typed ritual inputs"},{"flag":"--arg-file k=PATH ...","keyword":"reading k=PATH ...","meaning":"Ritual inputs whose values are a file's text (at most 1 MiB)"},{"flag":"--model M","keyword":"through M","meaning":"Model override"},{"flag":"--set k=v ...","keyword":"at k=v ...","meaning":"Runtime settings"},{"flag":"--version N","keyword":"version N","meaning":"Pin the preceding target or reagent"},{"flag":"--wait [--json]","keyword":"then return [json]","meaning":"Wait for completion"},{"flag":"--timeout 5m","keyword":"within 5m","meaning":"Bound the wait, not the work"},{"flag":"--json","keyword":"returning json","meaning":"Respond at acceptance as a JSON envelope"},{"flag":"--dry-run","keyword":"rehearse R","meaning":"Preview without executing"},{"flag":"--record PATH","keyword":"recording PATH","meaning":"Record model and tool traffic to a cassette"},{"flag":"--replay PATH","keyword":"replaying PATH","meaning":"Replay a cassette offline instead of calling models and tools"},{"flag":"--strict","keyword":"strict","meaning":"Fail a replay as drifted (exit 12) if recorded entries go unused"},{"flag":"--simulate","keyword":"simulating","meaning":"Answer writes with what they would do, changing nothing"},{"flag":"--brief","keyword":"brief","meaning":"Show only outcome, result, usage and child runs (always fits one reply)"},{"flag":"--full","keyword":"full","meaning":"Include full events, effects, inputs, and definitions in output"},{"flag":"--cancel-on-drop","keyword":"tethered","meaning":"With run --wait: cancel the summon if this client is killed or stops waiting"},{"flag":"--help","global":true,"keyword":null,"meaning":"Show this command's help (with --json, as a descriptor)"},{"flag":"--home PATH","global":true,"keyword":null,"meaning":"Use PATH as the Summonr home, as SUMMONR_HOME=PATH would (and over it); anywhere on the line"}],"summary":"Execute a saved ritual or a ritual file","usage":"summonr run RITUAL|FILE [--arg k=v ...] [--arg-file k=PATH ...] [--model M] [--set k=v ...] [--wait] [--timeout 5m] [--json]"}},"error":null,"ok":true,"outcome":null,"schema_version":1,"warnings":[]}"#,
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
  --full                 full                 Include full events, effects, inputs, and definitions in output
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
    6  held: the run ended with a write waiting for approval (`data.held` lists the petitions); nothing failed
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

    let home = CliHome::new("summonr-cli-errors");
    let dead_sock = home.join("missing-agent.sock");

    // 1. Help early returns happen before possession check (dead SUMMONR_SOCKET is ignored).
    let help_out = home
        .cmd()
        .env("SUMMONR_SOCKET", &dead_sock)
        .args(["help", "--json"])
        .output()
        .unwrap();
    assert!(help_out.status.success(), "{help_out:?}");
    let help_body: Value = serde_json::from_slice(&help_out.stdout).unwrap();
    assert_eq!(help_body["ok"], true);
    assert!(help_body["data"]["commands"].is_array());

    // 2. Possession boundary runs BEFORE mcp dispatch: a dead SUMMONR_SOCKET fails closed
    //    with exit 8 rather than dispatching `mcp`; owner sessions still validate mcp syntax (exit 2).
    let mcp_possessed_dead = home
        .cmd()
        .env("SUMMONR_SOCKET", &dead_sock)
        .args(["mcp", "http", "127.0.0.1:0", "--json"])
        .output()
        .unwrap();
    assert_eq!(mcp_possessed_dead.status.code(), Some(8), "{mcp_possessed_dead:?}");

    let mcp_bad_transport = home
        .cmd()
        .args(["mcp", "bogus", "--json"])
        .output()
        .unwrap();
    assert_eq!(mcp_bad_transport.status.code(), Some(2), "{mcp_bad_transport:?}");
    let body: Value = serde_json::from_slice(&mcp_bad_transport.stdout).unwrap();
    assert_eq!(body["error"]["code"], "invalid_syntax");
    assert_eq!(body["error"]["arg_index"], json!(1));

    let mcp_bad_clause = home
        .cmd()
        .args(["mcp", "http", "--name", "alice", "--json"])
        .output()
        .unwrap();
    assert_eq!(mcp_bad_clause.status.code(), Some(2), "{mcp_bad_clause:?}");
    let body: Value = serde_json::from_slice(&mcp_bad_clause.stdout).unwrap();
    assert_eq!(body["error"]["code"], "invalid_syntax");

    // 3 & 4. Possessed `core status` and possessed refusal over agent.sock.
    let agent_sock = home.join("agent.sock");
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

    let status_out = home
        .cmd()
        .env("SUMMONR_SOCKET", &agent_sock)
        .args(["core", "status", "--json"])
        .output()
        .unwrap();
    assert!(status_out.status.success(), "{status_out:?}");
    let status_body: Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_body["data"]["possessed"], true);
    assert_eq!(status_body["data"]["familiar"], "scout");

    let refused_out = home
        .cmd()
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
    let owner_home = CliHome::new("summonr-cli-errors");
    let owner_rt = owner_home.join("run");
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

    let circle_out = owner_home.cmd().args(["circle", "--json"]).output().unwrap();
    owner_stop.store(true, AtomicOrdering::Relaxed);
    owner_srv.join().unwrap();
    let _ = std::fs::remove_file(owner_rt.join("core.sock"));

    assert!(circle_out.status.success(), "{circle_out:?}");
    let circle_body: Value = serde_json::from_slice(&circle_out.stdout).unwrap();
    assert_eq!(circle_body["ok"], true);
    assert_eq!(circle_body["data"], json!([]));
}

#[test]
fn removed_terminal_ui_commands_are_unknown_and_no_args_prints_help() {
    let home = CliHome::new("summonr-cli-errors");

    // No arguments always prints help and exits 0.
    let no_args = home.cmd().output().unwrap();
    assert!(no_args.status.success(), "{no_args:?}");
    let stdout = String::from_utf8_lossy(&no_args.stdout);
    assert!(stdout.contains("SUMMONR"), "{stdout}");

    // Every removed terminal UI command (both spellings) returns unknown command (exit 2).
    for cmd in ["watch", "daemon", "panel", "console", "shell"] {
        let err = cli_error(&home, &[cmd, "--json"]);
        assert_eq!(err["code"], "invalid_syntax", "{cmd}: {err}");
        assert!(
            err["message"].as_str().unwrap_or("").contains("unknown command"),
            "{cmd}: {err}"
        );
    }
}

#[test]
fn history_limit_rejects_zero_and_over_1000() {
    let home = CliHome::new("summonr-cli-errors");
    for bad in ["0", "1001"] {
        let err = cli_error(&home, &["history", "--limit", bad, "--json"]);
        assert_eq!(err["code"], "invalid_syntax", "--limit {bad}: {err}");
        let err_kw = cli_error(&home, &["history", "limit", bad, "--json"]);
        assert_eq!(err_kw["code"], "invalid_syntax", "limit {bad}: {err_kw}");
    }

    let (code, body) = home.run_json(&["history", "--before", "s-unknown", "--json"]);
    assert_eq!(code, 3, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
}

#[test]
fn empty_summonr_home_and_empty_home_flag_fail_before_creating_anything() {
    let dir = CliHome::new("summonr-cli-errors");

    for (val, args) in [
        ("", &["list", "--json"][..]),
        ("   ", &["list", "--json"][..]),
        ("", &["list"][..]),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", val)
            .current_dir(dir.path())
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
        assert!(!dir.join("config").exists(), "config/ must not be created");
        assert!(!dir.join("state").exists(), "state/ must not be created");
        assert!(!dir.join("run").exists(), "run/ must not be created");
    }

    for args in [
        &["--home", "", "list", "--json"][..],
        &["--home=", "list", "--json"][..],
        &["--home", "   ", "list", "--json"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env_remove("SUMMONR_HOME")
            .current_dir(dir.path())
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
        assert!(!dir.join("config").exists(), "config/ must not be created");
        assert!(!dir.join("state").exists(), "state/ must not be created");
        assert!(!dir.join("run").exists(), "run/ must not be created");
    }
}

#[test]
fn cli_voice_suggestions_and_json_error_codes_stay_stable() {
    let home = CliHome::new("summonr-cli-errors");
    let run = |args: &[&str]| home.cmd().args(args).output().unwrap();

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
    let fixtures = repo_root().join("tests/fixtures/rituals");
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
    let home = CliHome::new("summonr-cli-errors");

    // 1. No config.yaml yet: config_loaded is false, config_valid is true, defaults reported.
    let run = |args: &[&str]| home.cmd().args(args).output().unwrap();

    let body = home.ok_json(&["core", "status", "--json"]);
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
    home.write_config("ollama_url: http://127.0.0.1:11499\n");
    let body = home.ok_json(&["core", "status", "--json"]);
    assert_eq!(body["data"]["running"], false, "{body}");
    assert_eq!(body["data"]["config_loaded"], true, "{body}");
    assert_eq!(body["data"]["config_valid"], true, "{body}");
    assert!(body["data"]["config_error"].is_null(), "{body}");
    assert_eq!(body["data"]["ollama_url"], "http://127.0.0.1:11499", "{body}");

    // 3. Unparseable config.yaml: config_loaded is false, config_valid is false, config_error names the problem.
    home.write_config("ollama_url: http://127.0.0.1:11434\nbogus_unknown_key: 123\n");
    let body = home.ok_json(&["core", "status", "--json"]);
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
    let (check_code, check_body) = home.run_json(&["launch", "check", "--json"]);
    assert_eq!(check_code, 15, "{check_body}");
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
fn help_pool_lists_existing_subcommands_and_flags() {
    let home = CliHome::new("summonr-cli-errors");

    let help_out = home.cmd().args(["help", "pool"]).output().unwrap();
    assert!(help_out.status.success(), "{help_out:?}");
    let help_txt = String::from_utf8_lossy(&help_out.stdout);
    for needle in ["list", "draws [POOL]", "kill NAME", "--presence PATH", "--json"] {
        assert!(help_txt.contains(needle), "help pool missing `{needle}`:\n{help_txt}");
    }

    let body = home.ok_json(&["help", "pool", "--json"]);
    let cmd = &body["data"]["command"];
    assert_eq!(cmd["command"], "pools", "{body}");
    assert_eq!(cmd["aliases"], json!(["pool"]), "{body}");
    assert_eq!(
        cmd["exit_codes"]["3"],
        "kill: no such spending pool in config.yaml",
        "{body}"
    );
}

#[test]
fn data_assert_ends_with_invalid_and_book_documents_invalid_outcome() {
    let home = CliHome::new("summonr-cli-errors");
    let ritual_path = home.join("guard-check.yaml");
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

    let drill_path = home.join("guard-check.drill.yaml");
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

    let run_cli = |args: &[&str]| home.cmd().args(args).output().unwrap();

    let ins = run_cli(&["inscribe", ritual_path.to_str().unwrap()]);
    assert!(ins.status.success(), "{ins:?}");

    let (failed_code, body) = home.run_json(&[
        "run",
        "guard-check",
        "--arg",
        "ok=false",
        "--wait",
        "--json",
    ]);
    assert_eq!(failed_code, 11, "{body}");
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

    let repo = repo_root();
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

    let home = CliHome::new("summonr-cli-errors");
    let ritual_path = home.join("echo-ok.yaml");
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

    assert!(home.cmd().args(["inscribe", ritual_path.to_str().unwrap()]).output().unwrap().status.success());

    let cli_run = home.ok_json(&["run", "echo-ok", "--arg", "ok=true", "--wait", "--json"]);
    assert_eq!(cli_run["outcome"], "returned", "{cli_run}");
    assert_eq!(cli_run["data"]["status"], "ended", "{cli_run}");
    assert_eq!(cli_run["data"]["outcome"], "returned", "{cli_run}");
    assert!(cli_run["data"].get("state").is_none(), "{cli_run}");
    let run_id = cli_run["data"]["id"].as_str().unwrap().to_string();

    let cli_rec_brief = home.ok_json(&["record", &run_id, "--json"]);
    assert_eq!(cli_rec_brief["outcome"], "returned", "{cli_rec_brief}");
    assert!(cli_rec_brief["data"].get("events").is_none(), "{cli_rec_brief}");

    let cli_rec = home.ok_json(&["record", &run_id, "--full", "--json"]);
    assert_eq!(cli_rec["outcome"], "returned", "{cli_rec}");
    assert!(cli_rec["data"]["events"].is_array(), "{cli_rec}");

    let cli_pet = home.ok_json(&["petition", "--json"]);
    assert!(cli_pet["data"].is_array(), "{cli_pet}");

    // Compare against MCP structuredContent for run_ritual, check_run, get_record, list_held_actions.
    let mut child = home
        .cmd()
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

    let repo = repo_root();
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

#[test]
fn ax_json_hygiene_and_compact_defaults() {
    let home = CliHome::new("summonr-ax-json-hygiene");
    let out_dir = home.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let ritual_path = home.join("write-big.yaml");
    let root = out_dir.display().to_string();
    std::fs::write(
        &ritual_path,
        format!(
            r#"ritual: write-big
language_version: 1
inputs:
  payload: {{type: string}}
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root}"}}
mana: {{requests: 0, tool_calls: 2}}
steps:
  - id: save
    operation: file.write_text
    hold: true
    arguments:
      root: "{root}"
      path: report.txt
      text: "${{inputs.payload}}"
return:
  held: "${{steps.save.output.held}}"
"#
        ),
    )
    .unwrap();

    // 1. compile --json omits `definition` by default and never duplicates `warnings`.
    let compiled = home.ok_json(&["compile", ritual_path.to_str().unwrap(), "--json"]);
    assert_eq!(compiled["data"]["valid"], true, "{compiled}");
    assert!(compiled["data"].get("definition").is_none(), "compile --json should omit definition by default: {compiled}");
    assert!(compiled["data"].get("warnings").is_none(), "warnings should only appear at top-level envelope: {compiled}");
    assert!(compiled["warnings"].is_array(), "{compiled}");

    let compiled_full = home.ok_json(&["compile", ritual_path.to_str().unwrap(), "--full", "--json"]);
    assert!(compiled_full["data"]["definition"].is_object(), "compile --full --json should include definition: {compiled_full}");

    // Save and grant.
    assert!(home.cmd().args(["inscribe", ritual_path.to_str().unwrap()]).output().unwrap().status.success());
    assert!(
        home.cmd()
            .args([
                "allow",
                "write-big",
                "--from",
                "file",
                "--select",
                "write_text",
                "--on",
                &format!("root={}", out_dir.display()),
            ])
            .output()
            .unwrap()
            .status
            .success()
    );

    // 2. Large input (>200 bytes) is compacted in default brief `--json` for `run --wait` and `record`.
    let big_payload = "x".repeat(4096);
    let run_out = home
        .cmd()
        .args(["run", "write-big", "--arg", &format!("payload={big_payload}"), "--wait", "--json"])
        .output()
        .unwrap();
    // The write is held, so the run ends `held`: exit code 6.
    assert_eq!(run_out.status.code(), Some(6), "{run_out:?}");
    assert!(
        !run_out.stderr.contains(&b'\r') && !run_out.stdout.contains(&b'\r'),
        "no spinner frames allowed under --json"
    );
    let run_json: Value = serde_json::from_slice(&run_out.stdout).unwrap();
    assert!(run_json["data"].get("effects").is_none(), "run --wait --json should default to brief: {run_json}");
    assert_eq!(run_json["data"]["inputs"]["payload"]["bytes"], 4096, "{run_json}");
    assert!(run_json["data"]["inputs"]["payload"]["sha256"].is_string(), "{run_json}");
    assert!(run_out.stdout.len() < 1500, "run --wait --json should stay compact (got {} bytes)", run_out.stdout.len());

    let run_id = run_json["data"]["id"].as_str().unwrap().to_string();
    let rec_brief_out = home.cmd().args(["record", &run_id, "--json"]).output().unwrap();
    assert!(rec_brief_out.status.success(), "{rec_brief_out:?}");
    assert!(rec_brief_out.stdout.len() < 1500, "record --json should stay compact (got {} bytes)", rec_brief_out.stdout.len());

    let rec_full = home.ok_json(&["record", &run_id, "--full", "--json"]);
    assert!(rec_full["data"]["events"].is_array(), "{rec_full}");
    assert_eq!(rec_full["data"]["inputs"]["payload"], big_payload);

    // Human `record --brief` should not print a stray `null` for petitions.
    let rec_human = home.cmd().args(["record", &run_id, "--brief"]).output().unwrap();
    let rec_human_str = String::from_utf8_lossy(&rec_human.stdout);
    assert!(!rec_human_str.contains("file.write_text null"), "stray null in record --brief:\n{rec_human_str}");

    // 3. `petition deny --json` omits the 4 KB `arguments` payload.
    let pid = run_json["data"]["petitions"][0]["id"].as_str().unwrap().to_string();
    let deny_out = home.cmd().args(["petition", "deny", &pid, "--json"]).output().unwrap();
    assert!(deny_out.status.success(), "{deny_out:?}");
    let deny_json: Value = serde_json::from_slice(&deny_out.stdout).unwrap();
    assert_eq!(deny_json["data"]["decided"][0]["status"], "denied", "{deny_json}");
    assert!(deny_json["data"]["decided"][0].get("arguments").is_none(), "deny --json should omit write arguments: {deny_json}");
    assert!(deny_out.stdout.len() < 500, "petition deny --json should stay compact (got {} bytes)", deny_out.stdout.len());

    // 4. `petition permit --json` returns digest + bytes without echoing `arguments`.
    let run2 = home.held_json(&["run", "write-big", "--arg", &format!("payload={big_payload}"), "--wait", "--json"]);
    let pid2 = run2["data"]["petitions"][0]["id"].as_str().unwrap().to_string();
    let permit_out = home.cmd().args(["petition", "permit", &pid2, "--json"]).output().unwrap();
    assert!(permit_out.status.success(), "{permit_out:?}");
    let permit_json: Value = serde_json::from_slice(&permit_out.stdout).unwrap();
    assert_eq!(permit_json["data"]["decided"][0]["status"], "applied", "{permit_json}");
    assert!(permit_json["data"]["decided"][0].get("arguments").is_none(), "permit --json should omit write arguments: {permit_json}");
    assert!(permit_json["data"]["decided"][0]["sha256"].is_string(), "{permit_json}");
    assert_eq!(permit_json["data"]["decided"][0]["bytes"], 4096, "{permit_json}");
    assert!(permit_out.stdout.len() < 600, "petition permit --json should stay compact (got {} bytes)", permit_out.stdout.len());
}

#[test]
fn ax_p2_self_discovery_and_diagnostics() {
    let home = CliHome::new("summonr-ax-p2");

    // 1. `summonr help ritual` + top-level `--help` mentions `--home` and `help ritual`.
    let help_ritual = home.ok_json(&["help", "ritual", "--json"]);
    assert_eq!(help_ritual["data"]["topic"], "ritual", "{help_ritual}");
    assert!(
        help_ritual["data"]["template"].as_str().unwrap().contains("language_version: 1"),
        "{help_ritual}"
    );
    let top_help = Command::new(env!("CARGO_BIN_EXE_summonr")).arg("--help").output().unwrap();
    let top_help_str = String::from_utf8_lossy(&top_help.stdout);
    assert!(top_help_str.contains("--home PATH"), "{top_help_str}");
    assert!(top_help_str.contains("help ritual"), "{top_help_str}");

    // 2. `summonr tools <reagent|reagent.tool> --json` returns filtered tools + input/output JSON Schemas.
    let file_list = home.ok_json(&["tools", "file.list", "--json"]);
    let arr = file_list["data"].as_array().unwrap();
    assert_eq!(arr.len(), 1, "{file_list}");
    assert_eq!(arr[0]["reagent"], "file");
    assert_eq!(arr[0]["tool"], "list");
    assert!(arr[0]["input_schema"]["properties"]["root"].is_object(), "{file_list}");
    assert!(arr[0]["output_schema"]["properties"]["entries"]["items"]["properties"]["name"].is_object(), "{file_list}");

    let bad_tool = home.cmd().args(["tools", "file.nope", "--json"]).output().unwrap();
    assert_eq!(bad_tool.status.code(), Some(3), "{bad_tool:?}");

    // 3. Compile diagnostics: known fields on object-vs-list mismatch, did-you-mean on unknown tool,
    //    and deduplicated unbound reagent error naming `requires:`.
    let bad_each = home.join("bad-each.yaml");
    std::fs::write(
        &bad_each,
        r#"ritual: bad-each
language_version: 1
requires:
  - reagent: file
    action: list
    on: {root: "/tmp"}
mana: {requests: 0, tool_calls: 4}
steps:
  - id: ls
    operation: file.list
    arguments: {root: "/tmp", path: "."}
  - id: loop
    each: entry in steps.ls.output
    steps:
      - id: noop
        operation: data.trim
        arguments: {text: "a"}
return:
  ok: true
"#,
    )
    .unwrap();
    let each_err = home.cmd().args(["compile", bad_each.to_str().unwrap(), "--json"]).output().unwrap();
    assert_eq!(each_err.status.code(), Some(2));
    let each_err_str = String::from_utf8_lossy(&each_err.stdout);
    assert!(each_err_str.contains("known fields: entries"), "{each_err_str}");

    let bad_data = home.join("bad-data.yaml");
    std::fs::write(
        &bad_data,
        r#"ritual: bad-data
language_version: 1
mana: {requests: 0, tool_calls: 2}
steps:
  - id: j
    operation: data.to_json
    arguments: {value: "hi"}
return:
  j: "${steps.j.output}"
"#,
    )
    .unwrap();
    let data_err = home.cmd().args(["compile", bad_data.to_str().unwrap(), "--json"]).output().unwrap();
    let data_err_str = String::from_utf8_lossy(&data_err.stdout);
    assert!(data_err_str.contains("did you mean `data.canonical_json`"), "{data_err_str}");

    let unbound = home.join("unbound.yaml");
    std::fs::write(
        &unbound,
        r#"ritual: unbound
language_version: 1
mana: {requests: 0, tool_calls: 4}
steps:
  - id: a
    operation: file.list
    arguments: {root: "/tmp", path: "."}
  - id: b
    operation: file.read_text
    arguments: {root: "/tmp", path: "x.txt"}
return:
  ok: true
"#,
    )
    .unwrap();
    let unbound_err = home.cmd().args(["compile", unbound.to_str().unwrap(), "--json"]).output().unwrap();
    let unbound_json: Value = serde_json::from_slice(&unbound_err.stdout).unwrap();
    let diags = unbound_json["data"]["diagnostics"].as_array().unwrap();
    let unbound_msgs: Vec<&str> = diags
        .iter()
        .filter_map(|d| d["message"].as_str())
        .filter(|m| m.contains("not bound under `reagents`"))
        .collect();
    assert_eq!(unbound_msgs.len(), 1, "unbound reagent error should not repeat per step: {unbound_json}");
    assert!(unbound_msgs[0].contains("requires:"), "{unbound_json}");

    // 4. `grant_commands` groups same-root actions with `--select` and preserves `--home`.
    let data_dir = home.join("inbox");
    std::fs::create_dir_all(&data_dir).unwrap();
    let root = data_dir.display().to_string();
    let two_reads = home.join("two-reads.yaml");
    std::fs::write(
        &two_reads,
        format!(
            r#"ritual: two-reads
language_version: 1
requires:
  - reagent: file
    action: list
    on: {{root: "{root}"}}
  - reagent: file
    action: read_text
    on: {{root: "{root}"}}
mana: {{requests: 0, tool_calls: 4}}
steps:
  - id: ls
    operation: file.list
    arguments: {{root: "{root}", path: ""}}
return:
  entries: "${{steps.ls.output.entries}}"
"#
        ),
    )
    .unwrap();
    assert!(home.cmd().args(["inscribe", two_reads.to_str().unwrap()]).output().unwrap().status.success());
    let home_dir = home.join("").display().to_string();
    let ungranted = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .args(["--home", &home_dir, "run", "two-reads", "--wait", "--json"])
        .output()
        .unwrap();
    assert_eq!(ungranted.status.code(), Some(4), "{ungranted:?}");
    let ungranted_json: Value = serde_json::from_slice(&ungranted.stdout).unwrap();
    let cmds = ungranted_json["data"]["grant_commands"].as_array().unwrap();
    assert_eq!(cmds.len(), 1, "same-root actions should be grouped into one allow command: {ungranted_json}");
    let cmd_str = cmds[0].as_str().unwrap();
    assert!(cmd_str.contains("--home "), "grant_commands must preserve --home: {cmd_str}");
    assert!(cmd_str.contains("--select list,read_text"), "grant_commands should group --select: {cmd_str}");

    // 5. `verify <run-id>` gives a clear hint instead of raw os error 2.
    let bad_verify = home.cmd().args(["verify", "s-12345", "--json"]).output().unwrap();
    assert_eq!(bad_verify.status.code(), Some(2), "{bad_verify:?}");
    let bad_verify_str = String::from_utf8_lossy(&bad_verify.stdout);
    assert!(bad_verify_str.contains("looks like a run or petition ID"), "{bad_verify_str}");
}

#[test]
fn ax_p0_and_p3_held_outcome_receipts_abstain_guard_and_approval_ux() {
    let home = CliHome::new("summonr-ax-p0-p3");
    let out_dir = home.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root = out_dir.display().to_string();

    // 1. P0-B: `abstain_if` inside `each` flowing unfiltered into a write warns at compile time.
    let leaky = home.join("leaky.yaml");
    std::fs::write(
        &leaky,
        format!(
            r#"ritual: leaky
language_version: 1
inputs:
  msgs: {{type: list}}
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root}"}}
mana: {{requests: 5, tool_calls: 10}}
steps:
  - id: triaged
    each: msg in inputs.msgs
    steps:
      - id: classify
        model:
          name: mock/keyword
          prompt: "${{msg}}"
          schema:
            type: object
            required: [label]
            additionalProperties: false
            properties:
              label: {{type: string}}
          abstain_if: 'output.label == "spam"'
    keep: [classify]
  - id: json_out
    operation: data.canonical_json
    arguments: {{value: "${{steps.triaged.output}}"}}
  - id: save
    operation: file.write_text
    hold: true
    arguments:
      root: "{root}"
      path: out.json
      text: "${{steps.json_out.output}}"
return:
  held: "${{steps.save.output.held}}"
"#
        ),
    )
    .unwrap();
    let leaky_compiled = home.ok_json(&["compile", leaky.to_str().unwrap(), "--json"]);
    let warns = leaky_compiled["warnings"].as_array().unwrap();
    assert!(
        warns.iter().any(|w| w.as_str().unwrap_or("").contains("abstain_if") && w.as_str().unwrap_or("").contains("status")),
        "expected abstain_if leak warning, got: {leaky_compiled}"
    );

    // Filtering by `status == "returned"` clears the warning.
    let filtered = home.join("filtered.yaml");
    std::fs::write(
        &filtered,
        format!(
            r#"ritual: filtered
language_version: 1
inputs:
  msgs: {{type: list}}
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root}"}}
mana: {{requests: 5, tool_calls: 10}}
steps:
  - id: triaged
    each: msg in inputs.msgs
    steps:
      - id: classify
        model:
          name: mock/keyword
          prompt: "${{msg}}"
          schema:
            type: object
            required: [label]
            additionalProperties: false
            properties:
              label: {{type: string}}
          abstain_if: 'output.label == "spam"'
    keep: [classify]
  - id: clean
    operation: data.filter
    arguments:
      values: "${{steps.triaged.output}}"
      predicate: 'item.status == "returned"'
  - id: json_out
    operation: data.canonical_json
    arguments: {{value: "${{steps.clean.output}}"}}
  - id: save
    operation: file.write_text
    hold: true
    arguments:
      root: "{root}"
      path: out.json
      text: "${{steps.json_out.output}}"
return:
  held: "${{steps.save.output.held}}"
"#
        ),
    )
    .unwrap();
    let filtered_compiled = home.ok_json(&["compile", filtered.to_str().unwrap(), "--json"]);
    assert!(
        !filtered_compiled["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("abstain_if")),
        "status filter should clear abstain_if leak warning: {filtered_compiled}"
    );

    // 2. P0-A + P0-C + P3-B: held run outcome, item counts, approval list UX, and linked petition receipts.
    let batch = home.join("batch.yaml");
    std::fs::write(
        &batch,
        format!(
            r#"ritual: batch-write
language_version: 1
model: mock/keyword
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root}"}}
mana: {{requests: 0, tool_calls: 10}}
steps:
  - id: items
    each: x in ["a", "b"]
    steps:
      - id: trim
        operation: data.trim
        arguments: {{text: "${{x}}"}}
    keep: [trim]
  - id: file_count
    operation: data.count
    arguments: {{value: "${{steps.items.output}}"}}
  - id: save
    operation: file.write_text
    hold: true
    arguments:
      root: "{root}"
      path: batch.txt
      text: "hello ${{steps.file_count.output}}"
return:
  held: "${{steps.save.output.held}}"
"#
        ),
    )
    .unwrap();
    home.ok_json(&["inscribe", batch.to_str().unwrap(), "--json"]);
    assert!(
        home.cmd()
            .args([
                "allow",
                "batch-write",
                "--from",
                "file",
                "--select",
                "write_text",
                "--on",
                &format!("root={root}"),
            ])
            .output()
            .unwrap()
            .status
            .success()
    );

    let run = home.held_json(&["run", "batch-write", "--wait", "--json"]);
    assert_eq!(run["outcome"], "held", "held run should surface outcome=held: {run}");
    assert_eq!(run["data"]["items"], json!({"returned": 2, "abstained": 0, "failed": 0}), "{run}");
    let run_id = run["data"]["id"].as_str().unwrap().to_string();
    let pid = run["data"]["petitions"][0]["id"].as_str().unwrap().to_string();

    // P3-B: `approval list` renders `file_count: 2` (not bare `2`) and `new file` (not `bound to missing`).
    let list_out = home.cmd().args(["approval", "list"]).output().unwrap();
    let list_str = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_str.contains("file_count: 2"), "expected labeled because key: {list_str}");
    assert!(list_str.contains("bound to new file"), "expected friendly new-file binding: {list_str}");

    // Permit the held write and verify P0-C linked petition receipts.
    assert!(home.cmd().args(["petition", "permit", &pid]).output().unwrap().status.success());

    let receipt = home.ok_json(&["receipt", &run_id, "--json"]);
    assert!(receipt["data"]["body_parsed"].is_object(), "expected body_parsed: {receipt}");
    assert!(receipt["data"]["link_parsed"].is_object(), "expected link_parsed: {receipt}");
    let pet_receipts = receipt["data"]["petition_receipts"].as_array().expect("expected linked petition_receipts");
    assert_eq!(pet_receipts.len(), 1, "{receipt}");
    assert_eq!(pet_receipts[0]["petition"], pid);
    assert_eq!(pet_receipts[0]["status"], "applied");
    assert_eq!(pet_receipts[0]["verifies"], true);
    assert!(pet_receipts[0]["sha256"].is_string(), "{receipt}");

    // Direct `receipt <p-id> --json` works too.
    let pet_direct = home.ok_json(&["receipt", &pid, "--json"]);
    assert_eq!(pet_direct["data"]["verifies"], true, "{pet_direct}");
    assert_eq!(pet_direct["data"]["body_parsed"]["petition"], pid, "{pet_direct}");
}

#[test]
fn ax_p3_each_values_and_fast_save_confirm() {
    let home = CliHome::new("summonr-ax-p3");
    let data_dir = home.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let root = data_dir.display().to_string();
    std::fs::write(data_dir.join("a.txt"), "  alpha  ").unwrap();

    // 1. P3-A: `steps.<each>.values` returns unwrapped kept outputs for `returned` items only.
    let r_path = home.join("each-values.yaml");
    std::fs::write(
        &r_path,
        format!(
            r#"ritual: each-values
language_version: 1
requires:
  - reagent: file
    action: list
    on: {{root: "{root}"}}
mana: {{requests: 0, tool_calls: 10}}
steps:
  - id: ls
    operation: file.list
    arguments: {{root: "{root}", path: ""}}
  - id: items
    each: x in ["  alpha  ", "  beta  "]
    steps:
      - id: cleaned
        operation: data.trim
        arguments: {{text: "${{x}}"}}
    keep: [cleaned]
return:
  unwrapped: "${{steps.items.values}}"
"#
        ),
    )
    .unwrap();
    home.ok_json(&["save", r_path.to_str().unwrap(), "--json"]);
    assert!(
        home.cmd()
            .args(["allow", "each-values", "--from", "file", "--select", "list", "--on", &format!("root={root}")])
            .output()
            .unwrap()
            .status
            .success()
    );
    let run1 = home.ok_json(&["run", "each-values", "--wait", "--json"]);
    assert_eq!(
        run1["data"]["result"]["unwrapped"],
        json!([{"cleaned": "alpha"}, {"cleaned": "beta"}]),
        "steps.<each>.values must unwrap runtime envelopes: {run1}"
    );

    // 2. P3-C: `save --replace --confirm` auto-confirms paused grants when authority did not widen.
    std::fs::write(
        &r_path,
        format!(
            r#"ritual: each-values
language_version: 1
description: updated pure description only
requires:
  - reagent: file
    action: list
    on: {{root: "{root}"}}
mana: {{requests: 0, tool_calls: 10}}
steps:
  - id: ls
    operation: file.list
    arguments: {{root: "{root}", path: ""}}
  - id: items
    each: x in ["  gamma  "]
    steps:
      - id: cleaned
        operation: data.trim
        arguments: {{text: "${{x}}"}}
    keep: [cleaned]
return:
  unwrapped: "${{steps.items.values}}"
"#
        ),
    )
    .unwrap();
    let saved = home.ok_json(&["save", r_path.to_str().unwrap(), "--replace", "--confirm", "--json"]);
    assert!(
        saved["data"]["grants_confirmed"].as_array().is_some_and(|a| !a.is_empty()),
        "expected unchanged-authority edit to auto-confirm: {saved}"
    );
    let run2 = home.ok_json(&["run", "each-values", "--wait", "--json"]);
    assert_eq!(run2["data"]["result"]["unwrapped"], json!([{"cleaned": "gamma"}]), "{run2}");

    // 3. P3-C safety: adding a new effect refuses auto-confirm and returns `grants_pending_confirm`.
    std::fs::write(
        &r_path,
        format!(
            r#"ritual: each-values
language_version: 1
requires:
  - reagent: file
    action: list
    on: {{root: "{root}"}}
  - reagent: file
    action: read_text
    on: {{root: "{root}"}}
mana: {{requests: 0, tool_calls: 10}}
steps:
  - id: ls
    operation: file.list
    arguments: {{root: "{root}", path: ""}}
  - id: rd
    operation: file.read_text
    arguments: {{root: "{root}", path: "a.txt"}}
return:
  text: "${{steps.rd.output.text}}"
"#
        ),
    )
    .unwrap();
    let widened = home.ok_json(&["save", r_path.to_str().unwrap(), "--replace", "--confirm", "--json"]);
    assert!(
        widened["data"].get("grants_confirmed").is_none(),
        "widened authority must NOT auto-confirm: {widened}"
    );
    assert!(
        widened["data"]["grants_pending_confirm"].as_str().is_some(),
        "widened authority should return confirm command: {widened}"
    );
}

#[test]
fn match_and_quantifiers_semantics_and_ward_isolation() {
    let home = CliHome::new("summonr-match-quant");
    let out_dir = home.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root = out_dir.display().to_string();

    // 1. Quantifiers `all(...)` and `any(...)` + `match:` with literal cases and `else`.
    let good = home.join("route-and-quant.yaml");
    std::fs::write(
        &good,
        format!(
            r#"ritual: route-and-quant
language_version: 1
inputs:
  files: {{type: list}}
  matter: {{type: string}}
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root}"}}
mana: {{requests: 0, tool_calls: 10}}
steps:
  - if: 'all(f in inputs.files: f.bytes < 8000)'
    then:
      - id: small_ok
        operation: data.value
        arguments: {{value: true}}
    else:
      - id: small_no
        operation: data.value
        arguments: {{value: false}}
  - id: small_res
    operation: data.coalesce
    arguments: {{values: ["${{steps.small_ok.output}}", "${{steps.small_no.output}}"]}}
  - if: 'any(f in inputs.files: starts_with(f.path, "/srv"))'
    then:
      - id: has_srv
        operation: data.value
        arguments: {{value: true}}
    else:
      - id: no_srv
        operation: data.value
        arguments: {{value: false}}
  - id: srv_res
    operation: data.coalesce
    arguments: {{values: ["${{steps.has_srv.output}}", "${{steps.no_srv.output}}"]}}
  - match: inputs.matter
    cases:
      ho-2026-014-kestrel-lease:
        - id: kestrel
          operation: data.value
          arguments: {{value: "kestrel-selected"}}
      ho-2026-021-bramble-estate:
        - id: bramble
          operation: data.value
          arguments: {{value: "bramble-selected"}}
    else:
      - id: fallback_case
        operation: data.value
        arguments: {{value: "other-selected"}}
  - id: chosen
    operation: data.coalesce
    arguments:
      values:
        - "${{steps.kestrel.output}}"
        - "${{steps.bramble.output}}"
        - "${{steps.fallback_case.output}}"
return:
  small_ok: "${{steps.small_res.output}}"
  has_srv: "${{steps.srv_res.output}}"
  chosen: "${{steps.chosen.output}}"
"#
        ),
    )
    .unwrap();
    home.ok_json(&["save", good.to_str().unwrap(), "--json"]);
    assert!(
        home.cmd()
            .args(["allow", "route-and-quant", "--from", "file", "--select", "write_text", "--on", &format!("root={root}")])
            .output()
            .unwrap()
            .status
            .success()
    );

    let r1 = home.ok_json(&[
        "run",
        "route-and-quant",
        "--arg",
        r#"files=[{"path":"/srv/a.md","bytes":1200},{"path":"/tmp/b.md","bytes":4000}]"#,
        "--arg",
        "matter=ho-2026-014-kestrel-lease",
        "--wait",
        "--json",
    ]);
    assert_eq!(r1["data"]["result"]["small_ok"], true, "{r1}");
    assert_eq!(r1["data"]["result"]["has_srv"], true, "{r1}");
    assert_eq!(r1["data"]["result"]["chosen"], "kestrel-selected", "{r1}");

    let r2 = home.ok_json(&[
        "run",
        "route-and-quant",
        "--arg",
        r#"files=[{"path":"/tmp/a.md","bytes":9000}]"#,
        "--arg",
        "matter=unknown-matter",
        "--wait",
        "--json",
    ]);
    assert_eq!(r2["data"]["result"]["small_ok"], false, "{r2}");
    assert_eq!(r2["data"]["result"]["has_srv"], false, "{r2}");
    assert_eq!(r2["data"]["result"]["chosen"], "other-selected", "{r2}");

    // 2. Write-target ward positive: model output chooses among literal `match` cases with literal write targets.
    let ward_ok = home.join("ward-ok.yaml");
    std::fs::write(
        &ward_ok,
        format!(
            r#"ritual: ward-ok
language_version: 1
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root}"}}
mana: {{requests: 2, tool_calls: 4}}
steps:
  - id: proposal
    model:
      name: mock/keyword
      prompt: "pick matter"
      schema:
        type: object
        required: [matter]
        additionalProperties: false
        properties:
          matter: {{type: string}}
  - match: steps.proposal.output.matter
    cases:
      kestrel:
        - id: w_kestrel
          operation: file.write_text
          hold: true
          arguments: {{root: "{root}", path: "kestrel.txt", text: "ok"}}
      bramble:
        - id: w_bramble
          operation: file.write_text
          hold: true
          arguments: {{root: "{root}", path: "bramble.txt", text: "ok"}}
return:
  ok: true
"#
        ),
    )
    .unwrap();
    let ok_compiled = home.ok_json(&["compile", ward_ok.to_str().unwrap(), "--json"]);
    assert_eq!(ok_compiled["data"]["valid"], true, "{ok_compiled}");

    // 3. Write-target ward negative A: model output inside a `match` case write target is REFUSED.
    let ward_bad1 = home.join("ward-bad1.yaml");
    std::fs::write(
        &ward_bad1,
        format!(
            r#"ritual: ward-bad1
language_version: 1
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root}"}}
mana: {{requests: 2, tool_calls: 4}}
steps:
  - id: proposal
    model:
      name: mock/keyword
      prompt: "pick matter"
      schema:
        type: object
        required: [matter, path]
        additionalProperties: false
        properties:
          matter: {{type: string}}
          path: {{type: string}}
  - match: steps.proposal.output.matter
    cases:
      kestrel:
        - id: w_kestrel
          operation: file.write_text
          hold: true
          arguments: {{root: "{root}", path: "${{steps.proposal.output.path}}", text: "ok"}}
return:
  ok: true
"#
        ),
    )
    .unwrap();
    let bad1 = home.cmd().args(["compile", ward_bad1.to_str().unwrap(), "--json"]).output().unwrap();
    assert_eq!(bad1.status.code(), Some(2), "{bad1:?}");
    assert!(
        String::from_utf8_lossy(&bad1.stdout).contains("write target depends on model output"),
        "{bad1:?}"
    );

    // 4. Write-target ward negative B: template in a `match` case key is REFUSED.
    let ward_bad2 = home.join("ward-bad2.yaml");
    std::fs::write(
        &ward_bad2,
        r#"ritual: ward-bad2
language_version: 1
inputs:
  x: {type: string}
mana: {requests: 0, tool_calls: 2}
steps:
  - match: inputs.x
    cases:
      "${inputs.x}":
        - id: a
          operation: data.value
          arguments: {value: 1}
return:
  ok: true
"#,
    )
    .unwrap();
    let bad2 = home.cmd().args(["compile", ward_bad2.to_str().unwrap(), "--json"]).output().unwrap();
    assert_eq!(bad2.status.code(), Some(2), "{bad2:?}");
    assert!(
        String::from_utf8_lossy(&bad2.stdout).contains("must be a literal"),
        "{bad2:?}"
    );

    // 5. `each` `keep:` may name a step inside a `match` case branch.
    let keep_match = home.join("keep-match.yaml");
    std::fs::write(
        &keep_match,
        r#"ritual: keep-match
language_version: 1
mana: {requests: 0, tool_calls: 10, items: 10}
steps:
  - id: loop1
    each: x in ["a", "b"]
    keep: [picked_a]
    steps:
      - match: x
        cases:
          a:
            - id: picked_a
              operation: data.value
              arguments: {value: 1}
        else:
          - id: picked_else
            operation: data.value
            arguments: {value: 2}
return:
  rows: "${steps.loop1.output}"
"#,
    )
    .unwrap();
    let keep_compiled = home.ok_json(&["compile", keep_match.to_str().unwrap(), "--json"]);
    assert_eq!(keep_compiled["data"]["valid"], true, "{keep_compiled}");

    // 6. Adversarial regression (hold: model floor): a model-driven `match` that fails
    // inside `each` (`on_failure: continue`) with an empty case branch must still taint
    // the loop result so a downstream `hold: model` write is held rather than applied.
    let floor_yaml = home.join("match-floor-each.yaml");
    std::fs::write(
        &floor_yaml,
        format!(
            r#"ritual: match-floor-each
language_version: 1
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root}"}}
mana: {{requests: 2, tool_calls: 10, items: 10}}
steps:
  - id: m
    model:
      name: mock/keyword
      prompt: "return list"
      schema:
        type: object
        required: [items]
        additionalProperties: false
        properties:
          items: {{type: array, items: {{type: string}}}}
  - id: loop1
    each: x in ["one"]
    on_failure: continue
    steps:
      - match: steps.m.output.items.99
        cases:
          ok: []
  - if: steps.loop1.output.0.status == "failed"
    then:
      - id: w
        operation: file.write_text
        arguments: {{root: "{root}", path: "laundered.txt", text: "should-be-held"}}
return:
  ok: true
"#
        ),
    )
    .unwrap();
    home.ok_json(&["inscribe", floor_yaml.to_str().unwrap(), "--json"]);
    home.ok_json(&[
        "allow",
        "match-floor-each",
        "--from",
        "file",
        "--select",
        "write_text",
        "--on",
        &format!("root={root}"),
        "--json",
    ]);
    let floor_out = home
        .cmd()
        .args(["run", "match-floor-each", "--wait", "--json"])
        .output()
        .unwrap();
    assert_eq!(floor_out.status.code(), Some(6), "{floor_out:?}");
    let floor_run: serde_json::Value =
        serde_json::from_slice(&floor_out.stdout).expect("valid json");
    assert_eq!(floor_run["outcome"], "held", "{floor_run}");
    assert_eq!(
        floor_run["data"]["petitions"][0]["status"], "pending",
        "{floor_run}"
    );
    assert!(
        !std::path::Path::new(&root).join("laundered.txt").exists(),
        "hold: model write must not execute unheld after model-driven match failure"
    );
}

#[test]
fn scry_exports_single_run_and_ensemble_as_scry_trace_v1() {
    let home = CliHome::new("summonr-scry-export");
    let work = home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let root = work.to_str().unwrap();

    // 1. Clean returning ritual -> scry-trace/1 with status "proved" and a Qed node.
    let pure_yaml = home.join("pure-scry.yaml");
    std::fs::write(
        &pure_yaml,
        r#"ritual: pure-scry
language_version: 1
mana: {requests: 0, tool_calls: 4}
steps:
  - id: v
    operation: data.value
    arguments: {value: "ok"}
return:
  v: "${steps.v.output}"
"#,
    )
    .unwrap();
    home.ok_json(&["inscribe", pure_yaml.to_str().unwrap(), "--json"]);
    let pure_run = home.ok_json(&["run", "pure-scry", "--wait", "--json"]);
    let pure_id = pure_run["data"]["id"].as_str().unwrap().to_string();

    // Stdout mode (`summonr scry last`).
    let stdout_out = home.cmd().args(["scry", "last"]).output().unwrap();
    assert!(stdout_out.status.success(), "{stdout_out:?}");
    let trace: serde_json::Value =
        serde_json::from_slice(&stdout_out.stdout).expect("scry-trace/1 JSON");
    assert_eq!(trace["format"], "scry-trace/1", "{trace}");
    assert_eq!(trace["status"], "proved", "{trace}");
    assert!(
        trace["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["kind"] == "Qed"),
        "{trace}"
    );

    // 2. Held ritual -> scry-trace/1 with status "held" and a Hole node.
    let held_yaml = home.join("held-scry.yaml");
    std::fs::write(
        &held_yaml,
        format!(
            r#"ritual: held-scry
language_version: 1
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root}"}}
mana: {{requests: 0, tool_calls: 4}}
steps:
  - id: w
    operation: file.write_text
    hold: true
    arguments: {{root: "{root}", path: "out.txt", text: "hi"}}
return:
  ok: true
"#
        ),
    )
    .unwrap();
    home.ok_json(&["inscribe", held_yaml.to_str().unwrap(), "--json"]);
    home.ok_json(&[
        "allow",
        "held-scry",
        "--from",
        "file",
        "--select",
        "write_text",
        "--on",
        &format!("root={root}"),
        "--json",
    ]);
    let held_out = home
        .cmd()
        .args(["run", "held-scry", "--wait", "--json"])
        .output()
        .unwrap();
    assert_eq!(held_out.status.code(), Some(6), "{held_out:?}");
    let held_run: serde_json::Value = serde_json::from_slice(&held_out.stdout).unwrap();
    let held_id = held_run["data"]["id"].as_str().unwrap().to_string();

    // File output mode using plain alias `view`.
    let out_file = home.join("held.scry-trace.json");
    let wrote = home.ok_json(&[
        "view",
        &held_id,
        "--out",
        out_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(wrote["data"]["format"], "scry-trace/1", "{wrote}");
    assert_eq!(wrote["data"]["status"], "held", "{wrote}");
    let held_trace: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out_file).unwrap()).unwrap();
    assert!(
        held_trace["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["kind"] == "Hole"),
        "{held_trace}"
    );

    // 3. Ensemble directory export (`summonr scry --out DIR --limit 10`).
    let ens_dir = home.join("ensemble");
    let ens = home.ok_json(&[
        "scry",
        "--out",
        ens_dir.to_str().unwrap(),
        "--limit",
        "10",
        "--json",
    ]);
    assert_eq!(ens["data"]["count"], 2, "{ens}");
    assert!(ens_dir.join(format!("{pure_id}.scry-trace.json")).exists());
    assert!(ens_dir.join(format!("{held_id}.scry-trace.json")).exists());
}

#[cfg(target_os = "linux")]
#[test]
fn diogenes_0019_0020_dev_full_stdout_and_stderr_never_panic() {
    use std::fs::OpenOptions;
    use std::process::{Command, Stdio};

    let Ok(dev_full) = OpenOptions::new().write(true).open("/dev/full") else {
        return;
    };
    let bin = env!("CARGO_BIN_EXE_summonr");

    // 1. Diogenes 0019: stdout -> /dev/full must exit cleanly (exit 1, never 101 panic).
    for args in [&["--version"][..], &["help"][..]] {
        let out_full = dev_full.try_clone().unwrap();
        let out = Command::new(bin)
            .args(args)
            .stdout(Stdio::from(out_full))
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let code = out.status.code().unwrap_or(-1);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_ne!(code, 101, "stdout /dev/full panicked for {args:?}: {stderr}");
        assert_ne!(code, 0, "stdout /dev/full must report non-zero exit for {args:?}");
        assert!(!stderr.contains("panicked at"), "unexpected panic for {args:?}: {stderr}");
    }

    // 2. Diogenes 0020: stderr -> /dev/full on CLI error paths must return normal error exit (never 101 panic).
    for args in [&["no-such-cmd"][..], &["compile", "/nonexistent_xyz_diogenes"][..]] {
        let err_full = dev_full.try_clone().unwrap();
        let out = Command::new(bin)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::from(err_full))
            .output()
            .unwrap();
        let code = out.status.code().unwrap_or(-1);
        assert_ne!(code, 101, "stderr /dev/full panicked for {args:?}");
        assert_ne!(code, 0, "stderr /dev/full must preserve error exit for {args:?}");
    }
}
