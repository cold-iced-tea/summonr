//! `summonr possess` / `summonr launch`: run, list, and end familiar possessions.
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::util::{Config, Paths};
use serde_json::{json, Value};
use std::ffi::{CStr, CString};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};

static ACTIVE_PGID: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward_signal(sig: libc::c_int) {
    let pgid = ACTIVE_PGID.load(Ordering::SeqCst);
    if pgid > 0 {
        // SAFETY: `kill` is async-signal-safe; negative pgid signals the child's process group.
        unsafe {
            libc::kill(-pgid, sig);
        }
    }
}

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
        let mut child = Command::new(prog)
            .args(rest)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .process_group(0)
            .spawn()
            .map_err(|e| RpcErr::new("launch_failed", 11, format!("cannot spawn `{prog}`: {e}")))?;

        let pid = child.id();
        ACTIVE_PGID.store(pid as i32, Ordering::SeqCst);
        // SAFETY: installing async-signal-safe forwarder for SIGINT/SIGTERM while child runs.
        let prev_int = unsafe { libc::signal(libc::SIGINT, forward_signal as *const () as libc::sighandler_t) };
        let prev_term = unsafe { libc::signal(libc::SIGTERM, forward_signal as *const () as libc::sighandler_t) };

        let spawn_res = on_spawn(pid);
        let status = child
            .wait()
            .map_err(|e| RpcErr::new("launch_failed", 11, format!("failed waiting for child: {e}")));

        ACTIVE_PGID.store(0, Ordering::SeqCst);
        // SAFETY: restoring previous signal handlers.
        unsafe {
            libc::signal(libc::SIGINT, prev_int);
            libc::signal(libc::SIGTERM, prev_term);
        }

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

/// Exact sudoers rule allowing `owner` to launch `cmd0` as `user` without a password prompt.
pub(crate) fn sudo_rule_hint(owner: &str, user: &str, cmd0: &str) -> String {
    format!("{owner} ALL=({user}) NOPASSWD: /usr/bin/env  # needed to run `{cmd0}` as {user}")
}

fn current_username() -> String {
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

pub(crate) fn command(op: &Op, paths: &Paths, client: &mut Client) -> Result<i32, RpcErr> {
    let sub = op.positionals.first().map(String::as_str);
    match sub {
        Some("list") | Some("end") => Err(RpcErr::new(
            "not_implemented",
            11,
            "possession list/end is pending Task 4",
        )),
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
        let mut cfg = Config::default();
        cfg.agents = Some(AgentsConfig {
            group: "summonr-agents".into(),
            dir: Some("/run/summonr-agents".into()),
            users: std::collections::BTreeMap::from([(
                "summonr-agent".into(),
                AgentUserConfig {
                    familiar: "lilith".into(),
                },
            )]),
            possession_env: vec![],
        });
        cfg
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
}
