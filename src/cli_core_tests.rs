//! Unit tests spanning `summonr-core` (`Core` / `agent.sock`) and root CLI
//! command handlers (`cli::core`, `cli::runs`, `cli::grimoire`, `cli::trust`).

use crate::cli::core::{restart_core, stop_running_core, stop_running_core_with_warning};
use crate::core::agent_socket::ResolvedAgents;
use crate::core::principal::{PrincipalGuard, PrincipalId};
use crate::core::Core;
use summonr_proto::ipc_frame::{read_frame, write_frame};
use crate::util::Paths;
use serde_json::json;
use std::collections::HashMap;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};
use summonr_test_support::TempDir;

#[test]
fn unknown_supervisor_allows_stop_with_warning_naming_unit() {
    let dir = TempDir::new("summonr-sup-unk");
    let paths = Paths {
        runtime: dir.join("run"),
        state: dir.join("state"),
        config: dir.join("config"),
    };
    let core = Core::open(paths.clone()).unwrap();
    core.set_supervisor("unknown", "app-kitty-1234.scope", true);
    let serving = core.clone();
    let handle = std::thread::spawn(move || serving.serve());
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && UnixStream::connect(paths.socket()).is_err() {
        std::thread::sleep(Duration::from_millis(20));
    }

    let ping = crate::rpc::Client::connect_existing(&paths)
        .unwrap()
        .call("ping", json!({}))
        .unwrap();
    assert_eq!(ping["supervisor"]["kind"], "unknown");
    assert_eq!(ping["supervisor"]["unit"], "app-kitty-1234.scope");

    // Stop succeeds and returns a warning naming the unit.
    let (stopped, warning) = stop_running_core_with_warning(&paths).unwrap();
    assert!(stopped);
    let warning = warning.expect("expected warning for unknown supervisor");
    assert!(
        warning.contains("unknown") && warning.contains("app-kitty-1234.scope"),
        "{warning}"
    );
    handle.join().unwrap().unwrap();
}

#[test]
fn supervised_core_refuses_stop_and_restart_and_reports_supervisor_in_ping() {
    let dir = TempDir::new("summonr-sup");
    let paths = Paths {
        runtime: dir.join("run"),
        state: dir.join("state"),
        config: dir.join("config"),
    };
    let core = Core::open(paths.clone()).unwrap();
    core.set_supervisor("systemd", "summonr-core.service", false);
    let serving = core.clone();
    let handle = std::thread::spawn(move || serving.serve());
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && UnixStream::connect(paths.socket()).is_err() {
        std::thread::sleep(Duration::from_millis(20));
    }

    // `ping` (used by `core status`) reports the supervisor.
    let ping = crate::rpc::Client::connect_existing(&paths)
        .unwrap()
        .call("ping", json!({}))
        .unwrap();
    assert_eq!(ping["supervisor"]["kind"], "systemd");
    assert_eq!(ping["supervisor"]["unit"], "summonr-core.service");
    assert_eq!(
        ping["supervisor"]["restart_command"],
        "sudo systemctl restart summonr-core"
    );
    assert_eq!(
        ping["supervisor"]["stop_command"],
        "sudo systemctl stop summonr-core"
    );

    // `core restart` refuses and prints the systemctl restart command; core stays running.
    let err = restart_core(&paths).unwrap_err();
    assert_eq!(err.code, "state_conflict");
    assert_eq!(err.exit, 5);
    assert!(
        err.message.contains("sudo systemctl restart summonr-core"),
        "{}",
        err.message
    );

    // `core stop` refuses and prints the systemctl stop command; core stays running.
    let err = stop_running_core(&paths).unwrap_err();
    assert_eq!(err.code, "state_conflict");
    assert_eq!(err.exit, 5);
    assert!(
        err.message.contains("sudo systemctl stop summonr-core"),
        "{}",
        err.message
    );

    // Direct RPC `shutdown` also refuses.
    let err = crate::rpc::Client::connect_existing(&paths)
        .unwrap()
        .call("shutdown", json!({}))
        .unwrap_err();
    assert_eq!(err.code, "state_conflict");
    assert!(
        err.message.contains("sudo systemctl restart summonr-core"),
        "{}",
        err.message
    );

    // Core is still alive and answering pings.
    assert!(crate::rpc::Client::connect_existing(&paths)
        .unwrap()
        .call("ping", json!({}))
        .is_ok());

    // Clear supervisor and stop cleanly so the test thread exits.
    core.clear_supervisor();
    assert!(stop_running_core(&paths).unwrap());
    handle.join().unwrap().unwrap();
}

#[test]
fn possessed_cli_elegy_and_grimoire_read_succeed_over_agent_socket() {
    let dir = TempDir::new("summonr-agent-cli");
    let paths = Paths {
        runtime: dir.join("run"),
        state: dir.join("state"),
        config: dir.join("config"),
    };
    let core = Core::open(paths.clone()).unwrap();
    let _owner = PrincipalGuard::enter(PrincipalId::Owner);

    let allowed_path = dir.join("allowed-ritual.yaml");
    std::fs::write(
        &allowed_path,
        serde_yaml::to_string(&json!({
            "ritual": "allowed-ritual",
            "steps": [{"id": "a", "operation": "data.trim", "arguments": {"text": " ok "}}],
            "return": {"v": "${steps.a.output}"}
        }))
        .unwrap(),
    )
    .unwrap();
    core.dispatch("inscribe", json!({"path": allowed_path})).unwrap();
    core.dispatch("familiar_new", json!({"name": "builder"})).unwrap();
    core.dispatch(
        "familiar_allow",
        json!({"name": "builder", "rituals": ["allowed-ritual"]}),
    )
    .unwrap();

    let resolved = ResolvedAgents {
        gid: 2000,
        group: "summonr-agents".into(),
        dir: paths.runtime.join("agents"),
        by_uid: HashMap::from([(1001, ("summonr-agent".into(), "builder".into()))]),
    };

    let started = core
        .handle_agent_request_as_uid(
            &resolved,
            1001,
            &json!({"method": "invoke", "params": {"target": "allowed-ritual"}}),
        )
        .unwrap();
    let sid = started["summon"].as_str().unwrap().to_string();
    let waited = core
        .handle_agent_request_as_uid(
            &resolved,
            1001,
            &json!({"method": "wait", "params": {"summon": sid}}),
        )
        .unwrap();
    assert_eq!(waited["outcome"], "returned");

    let sock = paths.runtime.join("test-agent.sock");
    std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&sock).unwrap();
    let serving = core.clone();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        while let Ok(Some(req)) = read_frame(&mut stream) {
            let id = req["id"].clone();
            let reply = match serving.handle_agent_request_as_uid(&resolved, 1001, &req) {
                Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
                Err(e) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32000,
                        "message": e.message,
                        "data": {"code": e.code, "exit": e.exit, "detail": e.data}
                    }
                }),
            };
            if write_frame(&mut stream, &reply).is_err() {
                break;
            }
        }
    });

    let mut client = crate::rpc::Client::connect_socket(&sock).unwrap();
    let elegy_op = crate::grammar::parse(&["record".into(), sid, "--json".into()]).unwrap();
    assert_eq!(crate::cli::runs::elegy_command(&elegy_op, &mut client), 0);

    let read_op = crate::grammar::parse(&[
        "grimoire".into(),
        "read".into(),
        "allowed-ritual".into(),
        "--json".into(),
    ])
    .unwrap();
    assert_eq!(
        crate::cli::grimoire::grimoire_command(&read_op, &mut client),
        0
    );

    drop(client);
    server.join().unwrap();
}

#[test]
fn witness_compare_cli_json_exits_15_on_truncation() {
    let dir = TempDir::new("summonr-witness-cli");
    let sock = dir.join("witness-fake.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let req = read_frame(&mut stream).unwrap().unwrap();
        assert_eq!(req["method"], "witness_compare");
        assert_eq!(req["params"]["live"], true);
        write_frame(
            &mut stream,
            &json!({
                "jsonrpc": "2.0",
                "id": req["id"],
                "result": {
                    "ok": false,
                    "witnesses": 1,
                    "split_view": false,
                    "truncated": true,
                    "invalid": false,
                    "conflicts": [{
                        "reason": "local_behind",
                        "b": "a",
                        "local_seq": 0,
                        "witnessed_seq": 6
                    }]
                }
            }),
        )
        .unwrap();
    });

    let op = crate::grammar::parse(&[
        "witness".into(),
        "compare".into(),
        "--live".into(),
        "--json".into(),
    ])
    .unwrap();
    let mut client = crate::rpc::Client::connect_socket(&sock).unwrap();
    let exit_code = crate::cli::trust::witness_command(&op, &mut client);
    assert_eq!(exit_code, 15);
    server.join().unwrap();
}
