//! `summonr possess` / `summonr launch`: run, list, and end familiar possessions.
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::util::{Config, Paths};
use serde_json::{json, Value};
use std::ffi::{CStr, CString};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunOutcome {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stderr_hint: Option<String>,
}

/// Seam for launching a child process so tests never invoke `sudo`.
pub(crate) trait Runner {
    fn run(
        &self,
        argv: &[String],
        on_spawn: &mut dyn FnMut(u32) -> Result<(), RpcErr>,
    ) -> Result<RunOutcome, RpcErr>;
}

struct RealRunner;

impl Runner for RealRunner {
    fn run(
        &self,
        argv: &[String],
        on_spawn: &mut dyn FnMut(u32) -> Result<(), RpcErr>,
    ) -> Result<RunOutcome, RpcErr> {
        let (prog, rest) = argv
            .split_first()
            .ok_or_else(|| RpcErr::invalid("empty command argv"))?;
        // Keep `sudo` in the terminal's foreground process group so Ctrl-C
        // (`SIGINT`) and `SIGTERM` are relayed natively by `sudo` to its child
        // (direct `libc::kill` from the owner's process fails with EPERM on
        // processes owned by root / the target agent user).
        let mut child = Command::new(prog)
            .args(rest)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| RpcErr::new("launch_failed", 11, format!("cannot spawn `{prog}`: {e}")))?;

        let pid = child.id();
        let spawn_res = on_spawn(pid);
        let status = child
            .wait()
            .map_err(|e| RpcErr::new("launch_failed", 11, format!("failed waiting for child: {e}")));

        spawn_res?;
        let status = status?;
        Ok(RunOutcome {
            exit_code: status.code(),
            signal: status.signal(),
            stderr_hint: None,
        })
    }
}

/// Seam for RPC calls so unit tests can run without a socket.
pub(crate) trait CoreRpc {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr>;
}

impl CoreRpc for Client {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
        Client::call(self, method, params)
    }
}

/// Build the exact `sudo -n -u USER -- env -i K=V... CMD...` argv.
pub(crate) fn build_argv(user: &str, env: &[(String, String)], cmd: &[String]) -> Vec<String> {
    let mut out = vec![
        "sudo".to_string(),
        "-n".to_string(),
        "-u".to_string(),
        user.to_string(),
        "--".to_string(),
        "env".to_string(),
        "-i".to_string(),
    ];
    for (k, v) in env {
        out.push(format!("{k}={v}"));
    }
    out.extend(cmd.iter().cloned());
    out
}

/// Exact sudoers rule allowing `owner` to launch commands as `user` without a password prompt.
pub(crate) fn sudo_rule_hint(owner: &str, user: &str, _cmd0: &str) -> String {
    format!("{owner} ALL=({user}) NOPASSWD: /usr/bin/env  # lets {owner} run any command as less-privileged user {user}")
}

/// Build the exact argv used by `launch end` to terminate a possessed process group
/// under the same `NOPASSWD: /usr/bin/env` sudoers rule (avoiding EPERM from direct kill).
pub(crate) fn build_terminate_argv(target_user: &str, pgid: i32) -> Vec<String> {
    vec![
        "sudo".to_string(),
        "-n".to_string(),
        "-u".to_string(),
        target_user.to_string(),
        "--".to_string(),
        "/usr/bin/env".to_string(),
        "kill".to_string(),
        "-TERM".to_string(),
        "--".to_string(),
        format!("-{pgid}"),
    ]
}

pub(crate) fn current_username() -> String {
    // SAFETY: `geteuid` and `getpwuid_r` are safe with our owned buffer.
    let uid = unsafe { libc::geteuid() };
    let mut buf = vec![0u8; 4096];
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut res: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            pwd.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut res,
        )
    };
    if rc == 0 && !res.is_null() {
        // SAFETY: `res` is valid and `pw_name` is a NUL-terminated C string.
        let name = unsafe { CStr::from_ptr((*res).pw_name) };
        name.to_string_lossy().into_owned()
    } else {
        std::env::var("USER").unwrap_or_else(|_| format!("uid-{uid}"))
    }
}

fn passwd_home(user: &str) -> Option<String> {
    let cname = CString::new(user).ok()?;
    let mut buf = vec![0u8; 4096];
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut res: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: `getpwnam_r` writes into our owned `pwd` and `buf`.
    let rc = unsafe {
        libc::getpwnam_r(
            cname.as_ptr(),
            pwd.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut res,
        )
    };
    if rc == 0 && !res.is_null() {
        // SAFETY: `res` is non-null and `pw_dir` is a valid C string.
        let dir = unsafe { CStr::from_ptr((*res).pw_dir) };
        Some(dir.to_string_lossy().into_owned())
    } else {
        None
    }
}

/// Build the cleared, allowlisted child environment for a possessed agent CLI.
pub(crate) fn build_env(
    target_user: &str,
    target_home: &str,
    socket_path: &Path,
    cfg: &Config,
    extra: &[String],
) -> Result<Vec<(String, String)>, RpcErr> {
    let mut env = Vec::new();
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
    env.push(("PATH".into(), path));
    env.push(("HOME".into(), target_home.to_string()));
    if let Ok(lang) = std::env::var("LANG") {
        env.push(("LANG".into(), lang));
    }
    if let Ok(term) = std::env::var("TERM") {
        env.push(("TERM".into(), term));
    }
    env.push(("USER".into(), target_user.to_string()));
    env.push((
        "SUMMONR_SOCKET".into(),
        socket_path.to_string_lossy().into_owned(),
    ));
    for name in extra {
        if crate::git_reagent::is_sensitive_env(name, Some(cfg)) {
            return Err(RpcErr::invalid(format!(
                "agents.possession_env: `{name}` is a Summonr sensitive variable and may not be passed to child processes"
            )));
        }
        if let Ok(val) = std::env::var(name) {
            env.push((name.clone(), val));
        }
    }
    Ok(env)
}

fn resolve_familiar_user(cfg: &Config, paths: &Paths, familiar: &str) -> Result<(String, std::path::PathBuf, Vec<String>), RpcErr> {
    let hint = format!(
        "Add a mapping in config.yaml:\n  agents:\n    group: summonr-agents\n    users:\n      summonr-agent: {{familiar: {familiar}}}"
    );
    let Some(agents) = &cfg.agents else {
        return Err(RpcErr::new(
            "not_authorized",
            4,
            format!("no `agents:` section configured in config.yaml. Possession requires a separate OS user.\n{hint}"),
        ));
    };
    let found = agents
        .users
        .iter()
        .find(|(_, binding)| binding.familiar == familiar)
        .map(|(user, _)| user.clone());
    let Some(user) = found else {
        return Err(RpcErr::new(
            "not_authorized",
            4,
            format!("familiar `{familiar}` is not mapped to an OS user in config.yaml.\n{hint}"),
        ));
    };
    let sock = paths.agent_socket_dir(agents).join("agent.sock");
    Ok((user, sock, agents.possession_env.clone()))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_possession(
    familiar: &str,
    cmd: &[String],
    cfg: &Config,
    paths: &Paths,
    rpc: &mut dyn CoreRpc,
    runner: &dyn Runner,
    owner: &str,
    target_home_override: Option<&str>,
) -> Result<i32, RpcErr> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (familiar, cmd, cfg, paths, rpc, runner, owner, target_home_override);
        return Err(RpcErr::new(
            "not_supported",
            11,
            "possession (`summonr possess` / `summonr launch`) requires Linux SO_PEERCRED and is not supported on this OS",
        ));
    }
    #[cfg(target_os = "linux")]
    {
        let (os_user, sock_path, extra_env) = resolve_familiar_user(cfg, paths, familiar)?;
        let target_home = match target_home_override {
            Some(h) => h.to_string(),
            None => passwd_home(&os_user).unwrap_or_else(|| format!("/home/{os_user}")),
        };
        let env = build_env(&os_user, &target_home, &sock_path, cfg, &extra_env)?;
        let argv = build_argv(&os_user, &env, cmd);
        let cmd0 = cmd.first().map(String::as_str).unwrap_or("");

        let mut possession_id: Option<String> = None;
        let outcome = runner.run(&argv, &mut |pid| {
            let started = rpc.call(
                "possession_start",
                json!({
                    "familiar": familiar,
                    "os_user": os_user,
                    "argv": cmd,
                    "unisolated": false,
                    "pid": pid as i64,
                }),
            )?;
            possession_id = started["id"].as_str().map(String::from);
            Ok(())
        })?;

        if let Some(ref hint_err) = outcome.stderr_hint {
            if hint_err.contains("a password is required") {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    format!(
                        "sudo requires a password (sudo -n refused). Add a NOPASSWD sudoers rule:\n  {}",
                        sudo_rule_hint(owner, &os_user, cmd0)
                    ),
                ));
            }
            if hint_err.contains("command not found") || hint_err.contains("No such file or directory") {
                return Err(RpcErr::new(
                    "launch_failed",
                    11,
                    format!(
                        "`{cmd0}` was not found on {os_user}'s PATH. Install `{cmd0}` system-wide (for example in /usr/local/bin)."
                    ),
                ));
            }
        }

        if let Some(id) = possession_id {
            if let Err(e) = rpc.call(
                "possession_end",
                json!({
                    "id": id,
                    "exit_code": outcome.exit_code,
                    "signal": outcome.signal,
                }),
            ) {
                eprintln!("warning: could not record possession end ({id}): {}", e.message);
            }
        }

        if let Some(sig) = outcome.signal {
            return Ok(128 + sig);
        }
        Ok(outcome.exit_code.unwrap_or(1))
    }
}

/// Seam for checking liveness and terminating a possession's process group.
pub(crate) trait ProcessControl {
    fn is_alive_owned_by(&self, pid: i32, target_user: &str) -> bool;
    fn terminate_group(&self, target_user: &str, pgid: i32) -> Result<(), String>;
}

struct RealProcessControl;

fn passwd_uid(user: &str) -> Option<u32> {
    let cname = CString::new(user).ok()?;
    let mut buf = vec![0u8; 4096];
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut res: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: `getpwnam_r` writes into our owned `pwd` and `buf`.
    let rc = unsafe {
        libc::getpwnam_r(
            cname.as_ptr(),
            pwd.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut res,
        )
    };
    if rc == 0 && !res.is_null() {
        // SAFETY: `res` is valid.
        Some(unsafe { (*res).pw_uid })
    } else {
        None
    }
}

impl ProcessControl for RealProcessControl {
    fn is_alive_owned_by(&self, pid: i32, target_user: &str) -> bool {
        if pid <= 0 {
            return false;
        }
        // SAFETY: signal 0 probes existence.
        let alive = unsafe { libc::kill(pid, 0) == 0 || *libc::__errno_location() == libc::EPERM };
        if !alive {
            return false;
        }
        let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
            return false;
        };
        let uid_line = status.lines().find(|l| l.starts_with("Uid:"));
        let Some(real_uid) = uid_line
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            return false;
        };
        let target_uid = passwd_uid(target_user);
        // SAFETY: `geteuid` is always safe.
        let owner_uid = unsafe { libc::geteuid() };
        target_uid == Some(real_uid) || real_uid == owner_uid
    }

    fn terminate_group(&self, target_user: &str, pgid: i32) -> Result<(), String> {
        if pgid <= 0 {
            return Err("invalid process group id".into());
        }
        let argv = build_terminate_argv(target_user, pgid);
        let out = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run sudo to terminate process group {pgid}: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let detail = if err.is_empty() {
                format!("exited with {}", out.status)
            } else {
                err
            };
            Err(format!("sudo/kill failed for process group {pgid}: {detail}"))
        }
    }
}

pub(crate) fn format_possession_table(rows: &[Value]) -> String {
    if rows.is_empty() {
        return "No possessions recorded.".to_string();
    }
    let mut lines = vec![format!(
        "{:<18} {:<14} {:<16} {:<8} {:<10} {}",
        "ID", "FAMILIAR", "OS_USER", "PID", "STATE", "COMMAND"
    )];
    for r in rows {
        let id = r["id"].as_str().unwrap_or("");
        let fam = r["familiar"].as_str().unwrap_or("");
        let user = r["os_user"].as_str().unwrap_or("");
        let pid = r["pid"].as_i64().unwrap_or(0);
        let state = if r["ended_ms"].is_null() {
            "live".to_string()
        } else if let Some(sig) = r["signal"].as_i64() {
            format!("sig:{sig}")
        } else if let Some(code) = r["exit_code"].as_i64() {
            format!("exit:{code}")
        } else {
            "ended".to_string()
        };
        let cmd = r["argv"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        lines.push(format!(
            "{id:<18} {fam:<14} {user:<16} {pid:<8} {state:<10} {cmd}"
        ));
    }
    lines.join("\n")
}

pub(crate) fn end_possession(
    id: &str,
    rpc: &mut dyn CoreRpc,
    proc_ctl: &dyn ProcessControl,
) -> Result<Value, RpcErr> {
    let list = rpc.call("possession_list", json!({}))?;
    let row = list
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"].as_str() == Some(id)))
        .cloned()
        .ok_or_else(|| RpcErr::not_found(format!("no possession `{id}` found")))?;
    if !row["ended_ms"].is_null() {
        return Ok(json!({"id": id, "status": "already_ended"}));
    }
    let pid = row["pid"].as_i64().unwrap_or(0) as i32;
    let os_user = row["os_user"].as_str().unwrap_or("");
    if !proc_ctl.is_alive_owned_by(pid, os_user) {
        rpc.call("possession_end", json!({"id": id, "exit_code": null, "signal": null}))?;
        return Ok(json!({"id": id, "status": "already_ended"}));
    }
    proc_ctl
        .terminate_group(os_user, pid)
        .map_err(|e| RpcErr::new("end_failed", 11, format!("cannot signal process group {pid}: {e}")))?;
    rpc.call(
        "possession_end",
        json!({"id": id, "exit_code": null, "signal": libc::SIGTERM}),
    )?;
    Ok(json!({"id": id, "status": "terminated", "signal": libc::SIGTERM}))
}

pub(crate) fn command(op: &Op, paths: &Paths, client: &mut Client) -> Result<i32, RpcErr> {
    let sub = op.positionals.first().map(String::as_str);
    match sub {
        Some("list") => {
            let res = client.call("possession_list", json!({}));
            Ok(crate::finish(res, op.json, |v| {
                let rows = v.as_array().map(Vec::as_slice).unwrap_or(&[]);
                println!("{}", format_possession_table(rows));
            }))
        }
        Some("end") => {
            let id = op
                .positionals
                .get(1)
                .map(String::as_str)
                .ok_or_else(|| RpcErr::syntax("`launch end` requires one possession ID"))?;
            let res = end_possession(id, client, &RealProcessControl);
            Ok(crate::finish(res, op.json, |v| {
                if v["status"] == "already_ended" {
                    println!("possession {id} has already ended.");
                } else {
                    println!("sent SIGTERM to possession {id}.");
                }
            }))
        }
        Some(familiar) => {
            let cfg = Config::load(paths).map_err(|e| RpcErr::new("invalid_config", 2, e))?;
            let owner = current_username();
            run_possession(
                familiar,
                &op.argv,
                &cfg,
                paths,
                client,
                &RealRunner,
                &owner,
                None,
            )
        }
        None => Err(RpcErr::syntax("expected familiar name (`-- CMD`), `list`, or `end ID`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{AgentUserConfig, AgentsConfig};
    use std::cell::RefCell;

    fn sample_cfg() -> Config {
        Config {
            agents: Some(AgentsConfig {
                group: "summonr-agents".into(),
                dir: Some("/run/summonr-agents".into()),
                users: std::collections::BTreeMap::from([(
                    "summonr-agent".into(),
                    AgentUserConfig {
                        familiar: "lilith".into(),
                    },
                )]),
                possession_env: vec![],
            }),
            ..Default::default()
        }
    }

    fn sample_paths() -> Paths {
        Paths {
            runtime: std::path::PathBuf::from("/tmp/summonr-test-run"),
            state: std::path::PathBuf::from("/tmp/summonr-test-state"),
            config: std::path::PathBuf::from("/tmp/summonr-test-config"),
        }
    }

    struct StubRpc {
        calls: RefCell<Vec<(String, Value)>>,
    }
    impl StubRpc {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
            }
        }
    }
    impl CoreRpc for StubRpc {
        fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
            self.calls.borrow_mut().push((method.to_string(), params));
            match method {
                "possession_start" => Ok(json!({"id": "po-test123"})),
                "possession_end" => Ok(json!({})),
                _ => Ok(json!({})),
            }
        }
    }

    struct StubRunner {
        outcome: RunOutcome,
        seen_argv: RefCell<Vec<String>>,
    }
    impl StubRunner {
        fn new(outcome: RunOutcome) -> Self {
            Self {
                outcome,
                seen_argv: RefCell::new(Vec::new()),
            }
        }
    }
    impl Runner for StubRunner {
        fn run(
            &self,
            argv: &[String],
            on_spawn: &mut dyn FnMut(u32) -> Result<(), RpcErr>,
        ) -> Result<RunOutcome, RpcErr> {
            *self.seen_argv.borrow_mut() = argv.to_vec();
            if self.outcome.stderr_hint.is_none() {
                on_spawn(9876)?;
            }
            Ok(self.outcome.clone())
        }
    }

    #[test]
    fn build_argv_clears_env_and_sets_socket() {
        let cfg = sample_cfg();
        // SAFETY: test-local sentinel env var.
        unsafe { std::env::set_var("GH_TOKEN", "ghp_never_leak_possess") };
        let env = build_env(
            "summonr-agent",
            "/home/summonr-agent",
            Path::new("/run/summonr-agents/agent.sock"),
            &cfg,
            &[],
        )
        .unwrap();
        let argv = build_argv("summonr-agent", &env, &["claude".into(), "-c".into()]);
        assert!(argv.windows(2).any(|w| w == ["env", "-i"]), "{argv:?}");
        assert!(
            argv.contains(&"SUMMONR_SOCKET=/run/summonr-agents/agent.sock".to_string()),
            "{argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a.starts_with("GH_TOKEN=")),
            "GH_TOKEN must not leak: {argv:?}"
        );
    }

    #[test]
    fn unmapped_familiar_prints_config_fix() {
        let cfg = Config::default();
        let paths = sample_paths();
        let mut rpc = StubRpc::new();
        let runner = StubRunner::new(RunOutcome {
            exit_code: Some(0),
            signal: None,
            stderr_hint: None,
        });
        let err = run_possession(
            "lilith",
            &["claude".into()],
            &cfg,
            &paths,
            &mut rpc,
            &runner,
            "alice",
            Some("/home/summonr-agent"),
        )
        .unwrap_err();
        assert_eq!(err.exit, 4);
        assert!(err.message.contains("agents:"), "{}", err.message);
        assert!(err.message.contains("users:"), "{}", err.message);
        assert!(err.message.contains("{familiar: lilith}"), "{}", err.message);
    }

    #[test]
    fn sudo_missing_prints_rule() {
        let cfg = sample_cfg();
        let paths = sample_paths();
        let mut rpc = StubRpc::new();
        let runner = StubRunner::new(RunOutcome {
            exit_code: Some(1),
            signal: None,
            stderr_hint: Some("sudo: a password is required".into()),
        });
        let err = run_possession(
            "lilith",
            &["claude".into()],
            &cfg,
            &paths,
            &mut rpc,
            &runner,
            "alice",
            Some("/home/summonr-agent"),
        )
        .unwrap_err();
        assert_eq!(err.exit, 4);
        let hint = sudo_rule_hint("alice", "summonr-agent", "claude");
        assert!(err.message.contains(&hint), "{}", err.message);
    }

    #[test]
    fn child_exit_code_is_returned_and_recorded() {
        let cfg = sample_cfg();
        let paths = sample_paths();
        let mut rpc = StubRpc::new();
        let runner = StubRunner::new(RunOutcome {
            exit_code: Some(3),
            signal: None,
            stderr_hint: None,
        });
        let code = run_possession(
            "lilith",
            &["claude".into(), "-c".into()],
            &cfg,
            &paths,
            &mut rpc,
            &runner,
            "alice",
            Some("/home/summonr-agent"),
        )
        .unwrap();
        assert_eq!(code, 3);
        let calls = rpc.calls.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "possession_start");
        assert_eq!(calls[0].1["familiar"], "lilith");
        assert_eq!(calls[0].1["pid"], 9876);
        assert_eq!(calls[1].0, "possession_end");
        assert_eq!(calls[1].1["id"], "po-test123");
        assert_eq!(calls[1].1["exit_code"], 3);
    }

    struct StubProc {
        alive: bool,
        signalled: RefCell<Vec<(String, i32)>>,
    }
    impl ProcessControl for StubProc {
        fn is_alive_owned_by(&self, _pid: i32, _target_user: &str) -> bool {
            self.alive
        }
        fn terminate_group(&self, target_user: &str, pgid: i32) -> Result<(), String> {
            self.signalled.borrow_mut().push((target_user.to_string(), pgid));
            Ok(())
        }
    }

    #[test]
    fn list_shows_live_and_recent() {
        let rows = vec![
            json!({
                "id": "po-live1",
                "familiar": "lilith",
                "os_user": "summonr-agent",
                "argv": ["claude", "-c"],
                "unisolated": false,
                "pid": 1111,
                "started_ms": 2000,
                "ended_ms": null,
                "exit_code": null,
                "signal": null
            }),
            json!({
                "id": "po-done1",
                "familiar": "builder",
                "os_user": "summonr-agent",
                "argv": ["codex"],
                "unisolated": false,
                "pid": 1000,
                "started_ms": 1000,
                "ended_ms": 1500,
                "exit_code": 0,
                "signal": null
            }),
        ];
        let table = format_possession_table(&rows);
        assert!(table.contains("po-live1") && table.contains("live"), "{table}");
        assert!(table.contains("po-done1") && table.contains("exit:0"), "{table}");
    }

    #[test]
    fn end_signals_process_group_and_records() {
        struct ListRpc {
            rows: Value,
            ended: RefCell<Vec<Value>>,
        }
        impl CoreRpc for ListRpc {
            fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
                match method {
                    "possession_list" => Ok(self.rows.clone()),
                    "possession_end" => {
                        self.ended.borrow_mut().push(params);
                        Ok(json!({}))
                    }
                    _ => Ok(json!({})),
                }
            }
        }

        let mut rpc = ListRpc {
            rows: json!([
                {"id": "po-alive", "familiar": "lilith", "os_user": "summonr-agent", "pid": 4321, "ended_ms": null},
                {"id": "po-dead", "familiar": "lilith", "os_user": "summonr-agent", "pid": 4322, "ended_ms": null},
                {"id": "po-done", "familiar": "lilith", "os_user": "summonr-agent", "pid": 4323, "ended_ms": 9999}
            ]),
            ended: RefCell::new(Vec::new()),
        };

        let alive_ctl = StubProc { alive: true, signalled: RefCell::new(Vec::new()) };
        let res1 = end_possession("po-alive", &mut rpc, &alive_ctl).unwrap();
        assert_eq!(res1["status"], "terminated");
        assert_eq!(
            *alive_ctl.signalled.borrow(),
            vec![("summonr-agent".to_string(), 4321)]
        );
        assert_eq!(rpc.ended.borrow()[0]["signal"], libc::SIGTERM);

        let dead_ctl = StubProc { alive: false, signalled: RefCell::new(Vec::new()) };
        let res2 = end_possession("po-dead", &mut rpc, &dead_ctl).unwrap();
        assert_eq!(res2["status"], "already_ended");
        assert!(dead_ctl.signalled.borrow().is_empty());

        let res3 = end_possession("po-done", &mut rpc, &alive_ctl).unwrap();
        assert_eq!(res3["status"], "already_ended");
    }

    #[test]
    fn end_terminate_argv_uses_sudo_env_kill() {
        let argv = build_terminate_argv("summonr-agent", 4321);
        assert_eq!(
            argv,
            vec![
                "sudo",
                "-n",
                "-u",
                "summonr-agent",
                "--",
                "/usr/bin/env",
                "kill",
                "-TERM",
                "--",
                "-4321",
            ]
        );
    }
}
