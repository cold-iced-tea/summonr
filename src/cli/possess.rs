//! `summonr possess` / `summonr launch`: run, list, and end familiar possessions.
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::util::{Config, Paths};
use serde_json::{json, Value};
use std::ffi::CStr;
use std::io::Write;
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

    /// Stage forwarded `agents.possession_env` assignments into a private 0600
    /// file owned by `target_user` via stdin so secret values never appear on
    /// `sudo`/`env` command-line argv (`/proc/<pid>/cmdline`).
    fn stage_env_file(&self, target_user: &str, script: &str) -> Result<String, RpcErr>;

    /// Best-effort cleanup of a staged env file if launching the child fails
    /// before the wrapper shell unlinks it.
    fn cleanup_env_file(&self, target_user: &str, path: &str);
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

    fn stage_env_file(&self, target_user: &str, script: &str) -> Result<String, RpcErr> {
        let argv = build_sudo_env_argv(
            target_user,
            &[
                "-i",
                "PATH=/usr/local/bin:/usr/bin:/bin",
                "/bin/sh",
                "-c",
                "umask 077 && f=$(mktemp /tmp/.summonr-env.XXXXXX) && cat > \"$f\" && printf '%s' \"$f\"",
            ],
        );
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| RpcErr::new("launch_failed", 11, format!("cannot spawn sudo env stager: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(script.as_bytes()).map_err(|e| {
                RpcErr::new("launch_failed", 11, format!("cannot write forwarded env: {e}"))
            })?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| RpcErr::new("launch_failed", 11, format!("env stager wait failed: {e}")))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.contains("a password is required") {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    format!(
                        "sudo requires a password (sudo -n refused). Add a NOPASSWD sudoers rule:\n  {}",
                        sudo_rule_hint(&current_username(), target_user, "")
                    ),
                ));
            }
            return Err(RpcErr::new(
                "launch_failed",
                11,
                format!("failed to stage forwarded environment for `{target_user}`: {}", stderr.trim()),
            ));
        }
        let path = String::from_utf8(out.stdout)
            .map_err(|_| RpcErr::new("launch_failed", 11, "env stager returned non-UTF-8 path"))?
            .trim()
            .to_string();
        validate_staged_env_path(&path)?;
        Ok(path)
    }

    fn cleanup_env_file(&self, target_user: &str, path: &str) {
        if validate_staged_env_path(path).is_err() {
            return;
        }
        let argv = build_sudo_env_argv(target_user, &["rm", "-f", "--", path]);
        let _ = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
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

/// Validate a staged env file path returned by `mktemp /tmp/.summonr-env.XXXXXX`.
/// Rejects `..`, path separators after `/tmp/`, and control characters.
pub(crate) fn validate_staged_env_path(path: &str) -> Result<(), RpcErr> {
    let Some(suffix) = path.strip_prefix("/tmp/.summonr-env.") else {
        return Err(RpcErr::new(
            "launch_failed",
            11,
            "env stager returned an unexpected path",
        ));
    };
    if suffix.is_empty()
        || suffix.contains('/')
        || suffix.contains('\\')
        || suffix.contains("..")
        || suffix.chars().any(char::is_control)
    {
        return Err(RpcErr::new(
            "launch_failed",
            11,
            "env stager returned an invalid path",
        ));
    }
    Ok(())
}

/// Refuse a command `env` would not run as the program: an empty command, a
/// `cmd[0]` containing `=` (env reads it as another assignment, even after
/// `--`), or one starting with `-` (an option to whatever parses it next).
pub(crate) fn validate_possessed_cmd(cmd: &[String]) -> Result<(), RpcErr> {
    let Some(cmd0) = cmd.first() else {
        return Err(RpcErr::invalid("name the command to run"));
    };
    if cmd0.is_empty() || cmd0.contains('=') || cmd0.starts_with('-') {
        return Err(RpcErr::invalid(format!(
            "refusing command `{}`: a command name must not be empty, contain `=`, or start with `-`",
            super::output::sanitize_terminal_strict(cmd0)
        )));
    }
    Ok(())
}

/// Build the exact `sudo -n -u USER -- /usr/bin/env -i -- K=V... CMD...` argv.
///
/// `--` ends env's options only before its first operand, so it goes straight
/// after `-i`; after the assignments env would run a program named `--`.
/// env reads every leading `NAME=VALUE` operand as an assignment, so `cmd[0]`
/// is validated by [`validate_possessed_cmd`] rather than delimited.
pub(crate) fn build_argv(
    user: &str,
    env: &[(String, String)],
    cmd: &[String],
) -> Result<Vec<String>, RpcErr> {
    validate_possessed_cmd(cmd)?;
    let mut out = vec![
        "sudo".to_string(),
        "-n".to_string(),
        "-u".to_string(),
        user.to_string(),
        "--".to_string(),
        "/usr/bin/env".to_string(),
        "-i".to_string(),
        "--".to_string(),
    ];
    for (k, v) in env {
        if !is_valid_env_name(k) {
            return Err(RpcErr::invalid(format!(
                "`{}` is not a valid environment variable name",
                super::output::sanitize_terminal_strict(k)
            )));
        }
        out.push(format!("{k}={v}"));
    }
    out.extend(cmd.iter().cloned());
    Ok(out)
}

/// Shell wrapper script that loads a private staged env file, immediately
/// unlinks it, and `exec`s the possessed command without exposing forwarded
/// secret values in `/proc/<pid>/cmdline`.
const ENV_LOADER_SH: &str =
    "f=$1; shift; . \"$f\"; rc=$?; rm -f -- \"$f\"; [ \"$rc\" -eq 0 ] && exec \"$@\" || exit \"$rc\"";

/// Build the argv when forwarded `agents.possession_env` variables were staged
/// into `env_file` (mode 0600, owned by `user`), keeping their values off argv.
pub(crate) fn build_argv_with_env_file(
    user: &str,
    base_env: &[(String, String)],
    env_file: &str,
    cmd: &[String],
) -> Result<Vec<String>, RpcErr> {
    validate_possessed_cmd(cmd)?;
    let mut wrapped = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        ENV_LOADER_SH.to_string(),
        "_".to_string(),
        env_file.to_string(),
    ];
    wrapped.extend(cmd.iter().cloned());
    build_argv(user, base_env, &wrapped)
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Render forwarded environment assignments as a POSIX-shell script using
/// single-quote escaping so values cannot trigger shell expansion.
pub(crate) fn format_env_script(vars: &[(String, String)]) -> Result<String, RpcErr> {
    let mut out = String::new();
    for (k, v) in vars {
        if !is_valid_env_name(k) {
            return Err(RpcErr::invalid(format!(
                "agents.possession_env: `{k}` is not a valid environment variable name"
            )));
        }
        if v.contains('\0') {
            return Err(RpcErr::invalid(format!(
                "agents.possession_env: `{k}` contains a NUL byte"
            )));
        }
        let escaped = v.replace('\'', "'\\''");
        out.push_str(&format!("export {k}='{escaped}'\n"));
    }
    Ok(out)
}

/// Exact sudoers rule allowing `owner` to launch commands as `user` without a password prompt.
pub(crate) fn sudo_rule_hint(owner: &str, user: &str, _cmd0: &str) -> String {
    format!("{owner} ALL=({user}) NOPASSWD: /usr/bin/env  # lets {owner} run any command as less-privileged user {user}")
}

/// Build `sudo -n -u USER -- /usr/bin/env ARGS...` (matches the sudoers rule possession needs).
pub(crate) fn build_sudo_env_argv(user: &str, env_args: &[&str]) -> Vec<String> {
    let mut out = vec![
        "sudo".to_string(),
        "-n".to_string(),
        "-u".to_string(),
        user.to_string(),
        "--".to_string(),
        "/usr/bin/env".to_string(),
    ];
    out.extend(env_args.iter().map(|s| (*s).to_string()));
    out
}

/// Build the exact argv used by `launch end` to terminate a possessed process group
/// under the same `NOPASSWD: /usr/bin/env` sudoers rule (avoiding EPERM from direct kill).
/// Refuses `pgid <= 1` so `kill -TERM -- -1` can never broadcast to all processes of `target_user`.
pub(crate) fn build_terminate_argv(target_user: &str, pgid: i32) -> Result<Vec<String>, String> {
    if pgid <= 1 {
        return Err(format!(
            "refusing to signal invalid process group id {pgid} (must be > 1)"
        ));
    }
    let neg_pgid = format!("-{pgid}");
    Ok(build_sudo_env_argv(
        target_user,
        &["kill", "-TERM", "--", &neg_pgid],
    ))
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
    crate::util::lookup_passwd(user).ok().flatten().map(|e| e.home)
}

pub(crate) type EnvPairs = Vec<(String, String)>;

/// Build the cleared, allowlisted child environment for a possessed agent CLI.
/// Returns `(base_env, forwarded_env)` where `base_env` holds standard non-secret
/// process metadata and `forwarded_env` holds `agents.possession_env` values
/// (which must be passed via a private staged file rather than `sudo` argv).
pub(crate) fn build_env_parts(
    target_user: &str,
    target_home: &str,
    socket_path: &Path,
    cfg: &Config,
    extra: &[String],
) -> Result<(EnvPairs, EnvPairs), RpcErr> {
    let mut base = Vec::new();
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
    base.push(("PATH".into(), path));
    base.push(("HOME".into(), target_home.to_string()));
    if let Ok(lang) = std::env::var("LANG") {
        base.push(("LANG".into(), lang));
    }
    if let Ok(term) = std::env::var("TERM") {
        base.push(("TERM".into(), term));
    }
    base.push(("USER".into(), target_user.to_string()));
    base.push((
        "SUMMONR_SOCKET".into(),
        socket_path.to_string_lossy().into_owned(),
    ));
    let mut forwarded = Vec::new();
    for name in extra {
        if !is_valid_env_name(name) {
            return Err(RpcErr::invalid(format!(
                "agents.possession_env: `{name}` is not a valid environment variable name"
            )));
        }
        if summonr_reagents::git_reagent::is_sensitive_env(name, Some(cfg)) {
            return Err(RpcErr::invalid(format!(
                "agents.possession_env: `{name}` is a Summonr sensitive variable and may not be passed to child processes"
            )));
        }
        if let Ok(val) = std::env::var(name) {
            forwarded.push((name.clone(), val));
        }
    }
    Ok((base, forwarded))
}

#[cfg(test)]
pub(crate) fn build_env(
    target_user: &str,
    target_home: &str,
    socket_path: &Path,
    cfg: &Config,
    extra: &[String],
) -> Result<Vec<(String, String)>, RpcErr> {
    let (mut base, forwarded) = build_env_parts(target_user, target_home, socket_path, cfg, extra)?;
    base.extend(forwarded);
    Ok(base)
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
        let (base_env, forwarded_env) =
            build_env_parts(&os_user, &target_home, &sock_path, cfg, &extra_env)?;
        let staged_env_file = if forwarded_env.is_empty() {
            None
        } else {
            let script = format_env_script(&forwarded_env)?;
            Some(runner.stage_env_file(&os_user, &script)?)
        };
        let argv = match staged_env_file.as_deref() {
            Some(path) => build_argv_with_env_file(&os_user, &base_env, path, cmd),
            None => build_argv(&os_user, &base_env, cmd),
        };
        let argv = match argv {
            Ok(argv) => argv,
            Err(e) => {
                if let Some(path) = staged_env_file.as_deref() {
                    runner.cleanup_env_file(&os_user, path);
                }
                return Err(e);
            }
        };
        let cmd0 = cmd.first().map(String::as_str).unwrap_or("");

        let mut possession_id: Option<String> = None;
        let run_res = runner.run(&argv, &mut |pid| {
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
        });
        if let Some(ref path) = staged_env_file {
            if run_res.is_err() {
                runner.cleanup_env_file(&os_user, path);
            }
        }
        let outcome = run_res?;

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
    crate::util::lookup_passwd(user).ok().flatten().map(|e| e.uid)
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
        let argv = build_terminate_argv(target_user, pgid)?;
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
            let cfg = crate::util::load_config(paths).map_err(|e| RpcErr::new("invalid_config", 2, e))?;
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
                _ => Ok(json!({})),
            }
        }
    }

    struct StubRunner {
        outcome: RunOutcome,
        seen_argv: RefCell<Vec<String>>,
        staged_scripts: RefCell<Vec<(String, String)>>,
    }
    impl StubRunner {
        fn new(outcome: RunOutcome) -> Self {
            Self {
                outcome,
                seen_argv: RefCell::new(Vec::new()),
                staged_scripts: RefCell::new(Vec::new()),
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

        fn stage_env_file(&self, target_user: &str, script: &str) -> Result<String, RpcErr> {
            self.staged_scripts
                .borrow_mut()
                .push((target_user.to_string(), script.to_string()));
            Ok("/tmp/.summonr-env.stub01".to_string())
        }

        fn cleanup_env_file(&self, _target_user: &str, _path: &str) {}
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
        let argv = build_argv("summonr-agent", &env, &["claude".into(), "-c".into()]).unwrap();
        assert!(
            argv.windows(3).any(|w| w == ["/usr/bin/env", "-i", "--"]),
            "env options must end straight after -i: {argv:?}"
        );
        assert_eq!(argv[argv.len() - 2..], ["claude", "-c"], "{argv:?}");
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
        let argv = build_terminate_argv("summonr-agent", 4321).unwrap();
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

    #[test]
    fn bb_r16_0002_possess_argv_delimiter_abs_env_pgid_and_staged_path() {
        let env = vec![("USER".into(), "summonr-agent".into())];
        // 1. build_argv uses absolute /usr/bin/env, ends env's options right
        // after `-i`, and refuses a cmd[0] env would read as an assignment or
        // option (`--` does not stop env reading `NAME=VALUE`).
        for evil_cmd0 in ["LD_PRELOAD=/work/lib.so", "-S", "--chdir=/tmp", ""] {
            assert!(
                build_argv("summonr-agent", &env, &[evil_cmd0.into(), "arg".into()]).is_err(),
                "{evil_cmd0:?} must be refused"
            );
            assert!(
                build_argv_with_env_file("summonr-agent", &env, "/tmp/.summonr-env.x", &[evil_cmd0.into()])
                    .is_err(),
                "{evil_cmd0:?} must be refused with a staged env file"
            );
        }
        assert!(build_argv("summonr-agent", &env, &[]).is_err());
        let argv = build_argv("summonr-agent", &env, &["claude".into()]).unwrap();
        assert_eq!(argv[5..8], ["/usr/bin/env", "-i", "--"], "{argv:?}");

        // 2. build_terminate_argv refuses pgid <= 1 (never broadcasts kill -TERM -- -1).
        for bad_pgid in [-5, -1, 0, 1] {
            let err = build_terminate_argv("summonr-agent", bad_pgid).unwrap_err();
            assert!(err.contains("must be > 1"), "pgid={bad_pgid}: {err}");
        }
        assert!(build_terminate_argv("summonr-agent", 2).is_ok());

        // 3. validate_staged_env_path rejects traversal, separators, and control chars.
        assert!(validate_staged_env_path("/tmp/.summonr-env.AbC123").is_ok());
        for bad_path in [
            "",
            "/tmp/.summonr-env.",
            "/tmp/.summonr-env.x/../target",
            "/tmp/.summonr-env.a/b",
            "/tmp/.summonr-env.a\\b",
            "/tmp/.summonr-env.abc\n/etc/passwd",
            "/etc/passwd",
        ] {
            assert!(
                validate_staged_env_path(bad_path).is_err(),
                "must reject bad staged path: {bad_path:?}"
            );
        }
    }

    /// Run the part of a possession argv after `sudo -n -u USER --` for real,
    /// as the current user: the exact `/usr/bin/env ...` command sudo would exec.
    fn run_env_tail(argv: &[String]) -> std::process::Output {
        assert_eq!(argv[..5], ["sudo", "-n", "-u", "summonr-agent", "--"], "{argv:?}");
        std::process::Command::new(&argv[5])
            .args(&argv[6..])
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run /usr/bin/env")
    }

    #[test]
    fn p1_possess_argv_runs_the_command_under_real_env() {
        let env: EnvPairs = vec![
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), "/nonexistent-home".into()),
            ("USER".into(), "summonr-agent".into()),
            ("SUMMONR_SOCKET".into(), "/run/summonr-agents/agent.sock".into()),
        ];
        // SAFETY: test-local sentinel env var; env -i must clear it.
        unsafe { std::env::set_var("POSSESS_REAL_ENV_LEAK", "leaked") };
        let script = "printf '%s|%s|%s' \"$SUMMONR_SOCKET\" \"$USER\" \"${POSSESS_REAL_ENV_LEAK:-}\"";
        let cmd: Vec<String> = vec!["/bin/sh".into(), "-c".into(), script.into()];

        let argv = build_argv("summonr-agent", &env, &cmd).unwrap();
        let out = run_env_tail(&argv);
        assert!(
            out.status.success(),
            "env must exec the command, not `--`: status={:?} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "/run/summonr-agents/agent.sock|summonr-agent|"
        );

        // The staged-env-file path loads, unlinks, and execs through the same env.
        let dir = summonr_test_support::TempDir::new("possess-env");
        let staged = dir.join("staged.env");
        std::fs::write(&staged, format_env_script(&[("FORWARDED_TOKEN".into(), "it's $(fwd)".into())]).unwrap())
            .unwrap();
        let fwd_cmd: Vec<String> = vec![
            "/bin/sh".into(),
            "-c".into(),
            "printf '%s|%s' \"$FORWARDED_TOKEN\" \"$SUMMONR_SOCKET\"".into(),
        ];
        let argv = build_argv_with_env_file("summonr-agent", &env, staged.to_str().unwrap(), &fwd_cmd).unwrap();
        let out = run_env_tail(&argv);
        assert!(
            out.status.success(),
            "staged env path must run: status={:?} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "it's $(fwd)|/run/summonr-agents/agent.sock"
        );
        assert!(!staged.exists(), "the staged env file is unlinked before exec");
    }

    #[test]
    fn forwarded_possession_env_never_appears_in_argv() {
        let mut cfg = sample_cfg();
        cfg.agents.as_mut().unwrap().possession_env = vec!["POSSESS_TEST_SECRET_TOKEN".into()];
        let secret = "tok-super'secret$(id)`uname`";
        // SAFETY: test-local sentinel env var.
        unsafe { std::env::set_var("POSSESS_TEST_SECRET_TOKEN", secret) };
        let paths = sample_paths();
        let mut rpc = StubRpc::new();
        let runner = StubRunner::new(RunOutcome {
            exit_code: Some(0),
            signal: None,
            stderr_hint: None,
        });
        let code = run_possession(
            "lilith",
            &["claude".into(), "--continue".into()],
            &cfg,
            &paths,
            &mut rpc,
            &runner,
            "alice",
            Some("/home/summonr-agent"),
        )
        .unwrap();
        // SAFETY: clean up test-local sentinel env var.
        unsafe { std::env::remove_var("POSSESS_TEST_SECRET_TOKEN") };
        assert_eq!(code, 0);
        let argv = runner.seen_argv.borrow();
        assert!(
            !argv.iter().any(|a| a.contains("tok-super") || a.contains("POSSESS_TEST_SECRET_TOKEN")),
            "forwarded env secret must not appear in argv: {argv:?}"
        );
        assert!(
            argv.contains(&"/tmp/.summonr-env.stub01".to_string()),
            "expected staged env file path in argv: {argv:?}"
        );
        let staged = runner.staged_scripts.borrow();
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].0, "summonr-agent");
        assert_eq!(
            staged[0].1,
            "export POSSESS_TEST_SECRET_TOKEN='tok-super'\\''secret$(id)`uname`'\n"
        );
    }

    #[test]
    fn env_loader_sh_exports_special_chars_and_unlinks_file() {
        let dir = summonr_test_support::TempDir::new("summonr-possess-env-loader");
        let file = dir.join("staged.env");
        let val = "line1 'quoted' $(echo NO) `echo NO`\nline2";
        let script = format_env_script(&[("SUMMONR_TEST_LOADED".into(), val.into())]).unwrap();
        std::fs::write(&file, script).unwrap();
        let out = Command::new("/bin/sh")
            .args([
                "-c",
                ENV_LOADER_SH,
                "_",
                file.to_str().unwrap(),
                "/bin/sh",
                "-c",
                "printf '%s' \"$SUMMONR_TEST_LOADED\"",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), val);
        assert!(!file.exists(), "staged env file should be unlinked before exec");
    }
}
