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
