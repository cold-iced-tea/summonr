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
