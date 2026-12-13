mod common;
use common::{repo_root, CliHome};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

fn run_summonr(home: &CliHome, socket: Option<&Path>, args: &[&str]) -> std::process::Output {
    let mut c = home.cmd();
    c.args(args);
    if let Some(s) = socket {
        c.env("SUMMONR_SOCKET", s);
    }
    c.output().unwrap()
}

fn write_frame(s: &mut impl Write, v: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(v)?;
    s.write_all(&(body.len() as u32).to_be_bytes())?;
    s.write_all(&body)?;
    s.flush()
}

fn read_frame(s: &mut impl Read) -> std::io::Result<Option<Value>> {
    let mut len = [0u8; 4];
    match s.read(&mut len[..1]) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(e) => return Err(e),
    }
    s.read_exact(&mut len[1..])?;
    let n = u32::from_be_bytes(len) as usize;
    let mut body = vec![0u8; n];
    s.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body).unwrap()))
}

/// Start a test `agent.sock` bridge that answers `agent_whoami` as
/// `alice-agent` (OS user `summonr-agent`) and forwards allowed RPC calls to
/// the real owner core's `core.sock`.
fn spawn_agent_sock_bridge(
    agent_sock: PathBuf,
    owner_core_sock: PathBuf,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    let listener = UnixListener::bind(&agent_sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let owner_sock = owner_core_sock.clone();
                    std::thread::spawn(move || {
                        let _ = stream.set_nonblocking(false);
                        while let Ok(Some(req)) = read_frame(&mut stream) {
                            let id = req["id"].clone();
                            let method = req["method"].as_str().unwrap_or("");
                            let reply = if method == "agent_whoami" {
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "familiar": "alice-agent",
                                        "user": "summonr-agent",
                                        "version": env!("CARGO_PKG_VERSION"),
                                    }
                                })
                            } else {
                                let mut upstream = UnixStream::connect(&owner_sock).unwrap();
                                write_frame(&mut upstream, &req).unwrap();
                                read_frame(&mut upstream).unwrap().unwrap()
                            };
                            write_frame(&mut stream, &reply).unwrap();
                        }
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    })
}

#[test]
fn possessed_cli_never_autostarts_runs_allowed_rituals_and_refuses_owner_commands() {
    let owner_home = CliHome::new("summonr-possessed-owner");
    let agent_home = CliHome::new("summonr-possessed-agent");
    let sock_dir = CliHome::new("summonr-possessed-sock");
    let agent_sock = sock_dir.join("agent.sock");

    // 1. Set up the real owner core with an inscribed pure ritual.
    let fixture = repo_root().join("tests/fixtures/rituals/total-receipt.yaml");
    owner_home.ok_json(&["inscribe", fixture.to_str().unwrap(), "--json"]);

    let owner_status_json = owner_home.ok_json(&["core", "status", "--json"]);
    let owner_core_sock = PathBuf::from(owner_status_json["data"]["socket"].as_str().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let bridge = spawn_agent_sock_bridge(agent_sock.clone(), owner_core_sock, stop.clone());

    // 2. `summonr core status` in possessed session reports possession over agent.sock.
    let status_txt = run_summonr(&agent_home, Some(&agent_sock), &["core", "status"]);
    assert!(status_txt.status.success(), "{status_txt:?}");
    let txt = String::from_utf8_lossy(&status_txt.stdout);
    assert!(
        txt.contains("possessed by `alice-agent`, connected through `agent.sock`"),
        "{txt}"
    );
    let status_json = run_summonr(&agent_home, Some(&agent_sock), &["core", "status", "--json"]);
    assert!(status_json.status.success(), "{status_json:?}");
    let sj: Value = serde_json::from_slice(&status_json.stdout).unwrap();
    assert_eq!(sj["data"]["possessed"], true);
    assert_eq!(sj["data"]["familiar"], "alice-agent");

    // 3. Allowed ritual runs over agent.sock and returns the real result.
    let run_out = run_summonr(
        &agent_home,
        Some(&agent_sock),
        &[
            "run",
            "total-receipt",
            "--arg",
            r#"text={"amounts_minor":[100,25]}"#,
            "--wait",
            "--json",
        ],
    );
    assert!(
        run_out.status.success(),
        "allowed run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
    let body: Value = serde_json::from_slice(&run_out.stdout).unwrap();
    assert_eq!(body["data"]["result"], json!({"total_minor": 125}));

    // 4. Owner-only commands are refused with exit 4 and a clear message + next: line.
    for cmd in [
        &["familiar", "allow", "alice-agent", "exhume"][..],
        &["inscribe", fixture.to_str().unwrap()][..],
        &["core", "stop"][..],
        &["allow", "total-receipt", "--from", "file", "--all"][..],
    ] {
        let out = run_summonr(&agent_home, Some(&agent_sock), cmd);
        assert_eq!(
            out.status.code(),
            Some(4),
            "expected exit 4 for {cmd:?}: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        let msg = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            msg.contains("this session is possessed by familiar `alice-agent`"),
            "{cmd:?}: {msg}"
        );
        assert!(msg.contains("belongs to the owner"), "{cmd:?}: {msg}");
        assert!(msg.contains("next:"), "{cmd:?}: {msg}");
    }

    // 5. No private core was ever started in agent_home!
    assert!(
        !agent_home.join("run/core.sock").exists(),
        "possessed CLI must never start a private core"
    );
    assert!(
        !agent_home.join("state/summonr.db").exists(),
        "possessed CLI must never create a private state db"
    );

    // 6. Unreachable SUMMONR_SOCKET fails closed with exit 8 and still never auto-starts.
    let dead_sock = sock_dir.join("missing.sock");
    let dead = run_summonr(&agent_home, Some(&dead_sock), &["core", "status", "--json"]);
    assert_eq!(dead.status.code(), Some(8), "{dead:?}");
    assert!(!agent_home.join("run/core.sock").exists());

    stop.store(true, Ordering::Relaxed);
    let _ = bridge.join();
    let _ = run_summonr(&owner_home, None, &["core", "stop", "--json"]);
}

#[test]
fn non_possessed_cli_behaviour_is_unchanged() {
    let home = CliHome::new("summonr-non-possessed");
    let body = home.ok_json(&["core", "status", "--json"]);
    assert_eq!(body["data"]["running"], false);
    assert!(body["data"].get("possessed").is_none());
}

#[test]
fn auto_spawned_core_strips_inherited_systemd_env() {
    let home = CliHome::new("summonr-autospawn-env");
    let bin = env!("CARGO_BIN_EXE_summonr");

    // Trigger auto-spawn while the calling shell has systemd supervision env vars set.
    let list = Command::new(bin)
        .args(["--home", home.path().to_str().unwrap(), "list", "--json"])
        .env("INVOCATION_ID", "leaked-from-shell")
        .env("NOTIFY_SOCKET", "/tmp/nonexistent-notify.sock")
        .output()
        .unwrap();
    assert!(list.status.success(), "list failed: {}", String::from_utf8_lossy(&list.stderr));

    // The auto-spawned core must report supervisor: null and allow `core stop`.
    let body = home.ok_json(&["core", "status", "--json"]);
    assert_eq!(body["data"]["running"], true);
    assert!(
        body["data"]["supervisor"].is_null(),
        "auto-spawned core inherited systemd supervisor: {body}"
    );

    let stop = run_summonr(&home, None, &["core", "stop", "--json"]);
    assert!(stop.status.success(), "core stop failed: {}", String::from_utf8_lossy(&stop.stderr));
}

#[test]
fn r22_0006_possessed_session_blocks_mcp_validate_and_pre_boundary_arg_files() {
    let owner_home = CliHome::new("summonr-r22-0006-owner");
    let agent_home = CliHome::new("summonr-r22-0006-agent");
    let sock_dir = CliHome::new("summonr-r22-0006-sock");
    let agent_sock = sock_dir.join("agent.sock");

    let fixture = repo_root().join("tests/fixtures/rituals/total-receipt.yaml");
    owner_home.ok_json(&["inscribe", fixture.to_str().unwrap(), "--json"]);
    let owner_core_sock = owner_home.join("run/core.sock");

    let stop = Arc::new(AtomicBool::new(false));
    let bridge = spawn_agent_sock_bridge(agent_sock.clone(), owner_core_sock, stop.clone());

    // 1. `summonr mcp http ...` must be refused with exit 4 (possession boundary BEFORE mcp)
    let mcp_out = run_summonr(
        &agent_home,
        Some(&agent_sock),
        &["mcp", "http", "127.0.0.1:0", "--json"],
    );
    assert_eq!(mcp_out.status.code(), Some(4), "{mcp_out:?}");

    // 2. `summonr validate <file>` must be refused with exit 4 (possession boundary BEFORE validate)
    let val_out = run_summonr(
        &agent_home,
        Some(&agent_sock),
        &["validate", fixture.to_str().unwrap(), "--json"],
    );
    assert_eq!(val_out.status.code(), Some(4), "{val_out:?}");

    // 3. Disallowed command with `--arg-file` pointing at a nonexistent file must fail with exit 4
    //    (possession boundary BEFORE read_arg_files, preventing local file existence oracle)
    let oracle_out = run_summonr(
        &agent_home,
        Some(&agent_sock),
        &["validate", fixture.to_str().unwrap(), "--arg-file", "k=/nonexistent/secret-probe", "--json"],
    );
    assert_eq!(oracle_out.status.code(), Some(4), "{oracle_out:?}");

    stop.store(true, Ordering::Relaxed);
    let _ = bridge.join();
    let _ = run_summonr(&owner_home, None, &["core", "stop", "--json"]);
}
