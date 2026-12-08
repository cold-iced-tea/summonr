use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_summonr(home: &Path, socket: Option<&Path>, args: &[&str]) -> std::process::Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_summonr"));
    c.env("SUMMONR_HOME", home).current_dir(home).args(args);
    if let Some(s) = socket {
        c.env("SUMMONR_SOCKET", s);
    } else {
        c.env_remove("SUMMONR_SOCKET");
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
    let owner_home = TempDir::new("summonr-possessed-owner");
    let agent_home = TempDir::new("summonr-possessed-agent");
    let sock_dir = TempDir::new("summonr-possessed-sock");
    let agent_sock = sock_dir.0.join("agent.sock");

    // 1. Set up the real owner core with an inscribed pure ritual.
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/rituals/total-receipt.yaml");
    let insc = run_summonr(&owner_home.0, None, &["inscribe", fixture.to_str().unwrap(), "--json"]);
    assert!(insc.status.success(), "{insc:?}");

    let owner_status = run_summonr(&owner_home.0, None, &["core", "status", "--json"]);
    assert!(owner_status.status.success(), "{owner_status:?}");
    let owner_status_json: Value = serde_json::from_slice(&owner_status.stdout).unwrap();
    let owner_core_sock = PathBuf::from(owner_status_json["data"]["socket"].as_str().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let bridge = spawn_agent_sock_bridge(agent_sock.clone(), owner_core_sock, stop.clone());

    // 2. `summonr core status` in possessed session reports possession over agent.sock.
    let status_txt = run_summonr(&agent_home.0, Some(&agent_sock), &["core", "status"]);
    assert!(status_txt.status.success(), "{status_txt:?}");
    let txt = String::from_utf8_lossy(&status_txt.stdout);
    assert!(
        txt.contains("possessed by `alice-agent`, connected through `agent.sock`"),
        "{txt}"
    );
    let status_json = run_summonr(&agent_home.0, Some(&agent_sock), &["core", "status", "--json"]);
    assert!(status_json.status.success(), "{status_json:?}");
    let sj: Value = serde_json::from_slice(&status_json.stdout).unwrap();
    assert_eq!(sj["data"]["possessed"], true);
    assert_eq!(sj["data"]["familiar"], "alice-agent");

    // 3. Allowed ritual runs over agent.sock and returns the real result.
    let run_out = run_summonr(
        &agent_home.0,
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
        let out = run_summonr(&agent_home.0, Some(&agent_sock), cmd);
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
        !agent_home.0.join("run/core.sock").exists(),
        "possessed CLI must never start a private core"
    );
    assert!(
        !agent_home.0.join("state/summonr.db").exists(),
        "possessed CLI must never create a private state db"
    );

    // 6. Unreachable SUMMONR_SOCKET fails closed with exit 8 and still never auto-starts.
    let dead_sock = sock_dir.0.join("missing.sock");
    let dead = run_summonr(&agent_home.0, Some(&dead_sock), &["core", "status", "--json"]);
    assert_eq!(dead.status.code(), Some(8), "{dead:?}");
    assert!(!agent_home.0.join("run/core.sock").exists());

    stop.store(true, Ordering::Relaxed);
    let _ = bridge.join();
    let _ = run_summonr(&owner_home.0, None, &["core", "stop", "--json"]);
}

#[test]
fn non_possessed_cli_behaviour_is_unchanged() {
    let home = TempDir::new("summonr-non-possessed");
    let st = run_summonr(&home.0, None, &["core", "status", "--json"]);
    assert!(st.status.success(), "{st:?}");
    let body: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(body["data"]["running"], false);
    assert!(body["data"].get("possessed").is_none());
}

#[test]
fn auto_spawned_core_strips_inherited_systemd_env() {
    let home = TempDir::new("summonr-autospawn-env");
    let bin = env!("CARGO_BIN_EXE_summonr");

    // Trigger auto-spawn while the calling shell has systemd supervision env vars set.
    let list = Command::new(bin)
        .args(["--home", home.0.to_str().unwrap(), "list", "--json"])
        .env("INVOCATION_ID", "leaked-from-shell")
        .env("NOTIFY_SOCKET", "/tmp/nonexistent-notify.sock")
        .output()
        .unwrap();
    assert!(list.status.success(), "list failed: {}", String::from_utf8_lossy(&list.stderr));

    // The auto-spawned core must report supervisor: null and allow `core stop`.
    let st = run_summonr(&home.0, None, &["core", "status", "--json"]);
    assert!(st.status.success(), "status failed: {}", String::from_utf8_lossy(&st.stderr));
    let body: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(body["data"]["running"], true);
    assert!(
        body["data"]["supervisor"].is_null(),
        "auto-spawned core inherited systemd supervisor: {body}"
    );

    let stop = run_summonr(&home.0, None, &["core", "stop", "--json"]);
    assert!(stop.status.success(), "core stop failed: {}", String::from_utf8_lossy(&stop.stderr));
}
