//! Shared bounded subprocess runner and environment/process-group primitives.
//!
//! Every reagent and backend that invokes an external program runs through this
//! module: no shell, explicit environment policy, process-group or session
//! isolation (`setsid` when `detach_session` is set), wall-clock deadline and
//! cancellation checks, and bounded stdout/stderr draining.

use crate::reagent::Fail;
use crate::util::Config;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const SENSITIVE_ENV: &[&str] = &[
    "SUMMONR_OPENAI_API_KEY",
    "OPENAI_API_KEY",
    "SUMMONR_ANTHROPIC_API_KEY",
    "ANTHROPIC_API_KEY",
    "SUMMONR_KEY_PASSPHRASE",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_REPO",
    "GH_HOST",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_EXEC_PATH",
    "GIT_TEMPLATE_DIR",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "BASH_ENV",
];

/// Minimal non-secret environment variables inherited by child processes.
pub(crate) const BASE_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "LANG",
    "TERM",
    "TMPDIR",
    "USER",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
];

/// Whether `name` is one of the variables Summonr keeps from every program
/// it runs (its own and its providers' credentials, dynamic loader/shell
/// hijackers, git config/SSH injection).
pub fn is_sensitive_env(name: &str, cfg: Option<&Config>) -> bool {
    if SENSITIVE_ENV.contains(&name)
        || name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
        || name.starts_with("GIT_SSH")
        || matches!(
            name,
            "GIT_CONFIG_PARAMETERS"
                | "GIT_CONFIG_COUNT"
                | "GIT_DIR"
                | "GIT_WORK_TREE"
                | "GIT_EXEC_PATH"
        )
    {
        return true;
    }
    cfg.is_some_and(|cfg| {
        cfg.http_auth.values().any(|e| e.token_env == name)
            || cfg.providers.values().any(|p| p.api_key_env.as_deref() == Some(name))
            || cfg.mcp_auth.as_ref().and_then(|a| a.hs256_secret_env.as_deref()) == Some(name)
    })
}

/// Clear the child's environment and populate only the minimal non-secret
/// baseline allowlist.
pub fn apply_base_env(c: &mut Command, cfg: Option<&Config>) {
    c.env_clear();
    for var in BASE_ENV_ALLOWLIST {
        if !is_sensitive_env(var, cfg) {
            if let Some(val) = std::env::var_os(var) {
                c.env(var, val);
            }
        }
    }
}

/// Build an explicit child environment starting from `BASE_ENV_ALLOWLIST` plus
/// owner-allowlisted variable names, refusing Summonr's own sensitive variables.
pub(crate) fn allowlisted_env(extra: &[String], cfg: &Config) -> Result<Vec<(String, String)>, Fail> {
    let mut out = Vec::new();
    for var in BASE_ENV_ALLOWLIST {
        if !is_sensitive_env(var, Some(cfg)) {
            if let Ok(val) = std::env::var(var) {
                out.push(((*var).to_string(), val));
            }
        }
    }
    for name in extra {
        if is_sensitive_env(name, Some(cfg)) {
            return Err(Fail::Invalid(format!(
                "environment variable `{name}` may not be passed to child processes"
            )));
        }
        if let Ok(val) = std::env::var(name) {
            out.push((name.clone(), val));
        }
    }
    Ok(out)
}

/// Programs run without a terminal: never wait on a credential prompt.
/// Always sets `GIT_SSH_COMMAND` on the child because child commands clear
/// inherited host env (`env_clear()`), so inspecting host env would leave
/// SSH interactive whenever the host happens to have `GIT_SSH_COMMAND` set.
pub(crate) fn no_prompts(c: &mut Command) {
    c.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GH_PROMPT_DISABLED", "1")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes");
}

/// A command that cannot prompt, read input, inherit ambient secrets, or be
/// redirected to another repository by inherited environment. `git` commands
/// also get a fixed locale for parsing.
pub fn command(prog: &str, git: bool, cfg: Option<&Config>) -> Command {
    let mut c = Command::new(prog);
    apply_base_env(&mut c, cfg);
    no_prompts(&mut c);
    if git {
        c.env("LC_ALL", "C");
    }
    c
}

/// How the child process's environment is constructed.
pub enum EnvPolicy {
    /// Clear environment and populate only `BASE_ENV_ALLOWLIST` (excluding sensitive vars).
    Base,
    /// Clear environment and set only these explicit `(key, value)` pairs.
    Allowlist(Vec<(String, String)>),
    /// Completely empty environment (`env_clear()` only; never adds allowlist or `no_prompts`).
    Empty,
}

/// How stdout and stderr are bounded while a child process runs.
#[derive(Clone, Copy, Debug)]
pub enum OutputPolicy {
    /// Read all output until EOF (or grace period after exit).
    Unbounded,
    /// Keep only the last `usize` bytes of each stream, dropping earlier bytes.
    KeepTail(usize),
    /// Hard cap per stream: exceeding either cap kills the process group at once and fails.
    FailOver { stdout: usize, stderr: usize },
}

/// Kills a child's process group (`-pid`) once via `SIGKILL`, both on demand
/// and on drop. Disarms after the first kill so `Drop` never signals a reused PID.
pub(crate) struct PgidGuard(Option<libc::pid_t>);

impl PgidGuard {
    pub(crate) fn new(pid: libc::pid_t) -> Self {
        Self((pid > 0).then_some(pid))
    }

    pub(crate) fn kill_once(&mut self) {
        if let Some(pid) = self.0.take() {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
}

impl Drop for PgidGuard {
    fn drop(&mut self) {
        self.kill_once();
    }
}

/// Specification for one bounded subprocess invocation.
pub struct ProcSpec<'a> {
    pub prog: &'a str,
    pub args: &'a [&'a str],
    pub cwd: Option<&'a Path>,
    pub deadline: Option<Instant>,
    pub env: EnvPolicy,
    pub extra_env: &'a [(&'a str, &'a OsStr)],
    pub no_prompts: bool,
    pub stdin: Option<&'a [u8]>,
    pub output: OutputPolicy,
    /// If true, run `setsid()` in `pre_exec` to detach from any controlling `/dev/tty`
    /// as well as starting a new process group. Otherwise use `process_group(0)`.
    pub detach_session: bool,
    pub cfg: Option<&'a Config>,
}

/// Completed subprocess exit status and captured byte streams.
pub struct ProcOutput {
    pub status: ExitStatus,
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl ProcOutput {
    pub fn into_strings(self) -> (i32, String, String) {
        (
            self.code,
            String::from_utf8_lossy(&self.stdout).into_owned(),
            String::from_utf8_lossy(&self.stderr).into_owned(),
        )
    }
}

#[derive(Clone, Copy)]
enum StreamMode {
    Unbounded,
    KeepTail(usize),
    FailOver(usize),
}

struct Drain {
    buf: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<Result<(), String>>,
    mode: StreamMode,
    stream: &'static str,
}

impl Drain {
    fn start(
        mut r: impl Read + Send + 'static,
        mode: StreamMode,
        stream: &'static str,
        overflow: Option<Arc<AtomicBool>>,
    ) -> Self {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let (tx, done) = mpsc::channel();
        let shared = buf.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            let result = loop {
                match r.read(&mut chunk) {
                    Ok(0) => break Ok(()),
                    Ok(n) => {
                        let mut b = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        match mode {
                            StreamMode::Unbounded => b.extend_from_slice(&chunk[..n]),
                            StreamMode::KeepTail(0) => {}
                            StreamMode::KeepTail(k) => {
                                b.extend_from_slice(&chunk[..n]);
                                if b.len() > 2 * k {
                                    let cut = b.len() - k;
                                    b.drain(..cut);
                                }
                            }
                            StreamMode::FailOver(limit) => {
                                if b.len().saturating_add(n) > limit {
                                    if let Some(flag) = &overflow {
                                        flag.store(true, Ordering::SeqCst);
                                    }
                                    break Err(format!("{stream} exceeded {limit} bytes"));
                                }
                                b.extend_from_slice(&chunk[..n]);
                            }
                        }
                    }
                    Err(e) => {
                        if matches!(mode, StreamMode::FailOver(_)) {
                            break Err(format!("reading {stream}: {e}"));
                        }
                        break Ok(());
                    }
                }
            };
            let _ = tx.send(result);
        });
        Self { buf, done, mode, stream }
    }

    fn finish(self, until: Instant) -> Result<Vec<u8>, Fail> {
        let wait = until.saturating_duration_since(Instant::now());
        match self.done.recv_timeout(wait) {
            Ok(Err(msg)) => return Err(Fail::Failed(msg)),
            Err(_) if matches!(self.mode, StreamMode::FailOver(_)) => {
                return Err(Fail::Failed(format!("{} did not close after exit", self.stream)));
            }
            Ok(Ok(())) | Err(_) => {}
        }
        let b = self.buf.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let from = match self.mode {
            StreamMode::KeepTail(k) => b.len().saturating_sub(k),
            StreamMode::Unbounded | StreamMode::FailOver(_) => 0,
        };
        Ok(b[from..].to_vec())
    }
}

/// Run a program directly (never via a shell) with explicit env, output,
/// process-group/session isolation, deadline, and cancellation handling.
pub fn run_process(spec: &ProcSpec<'_>) -> Result<ProcOutput, Fail> {
    run_process_arg0(spec, None)
}

/// Like [`run_process`], optionally forcing `argv[0]` on Unix (TM1: multicall
/// applet pinning).
pub fn run_process_arg0(spec: &ProcSpec<'_>, arg0: Option<&str>) -> Result<ProcOutput, Fail> {
    let mut cmd = Command::new(spec.prog);
    #[cfg(unix)]
    if let Some(a0) = arg0 {
        use std::os::unix::process::CommandExt;
        cmd.arg0(a0);
    }
    match &spec.env {
        EnvPolicy::Empty => {
            cmd.env_clear();
        }
        EnvPolicy::Base => {
            apply_base_env(&mut cmd, spec.cfg);
            if spec.no_prompts {
                no_prompts(&mut cmd);
            }
        }
        EnvPolicy::Allowlist(vars) => {
            cmd.env_clear();
            cmd.envs(vars.iter().map(|(k, v)| (k, v)));
            if spec.no_prompts {
                no_prompts(&mut cmd);
            }
        }
    }
    for (k, v) in spec.extra_env {
        cmd.env(k, v);
    }
    cmd.args(spec.args)
        .stdin(if spec.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = spec.cwd {
        cmd.current_dir(cwd);
    }
    if spec.detach_session {
        // SAFETY: `setsid` is async-signal-safe; it detaches the child from any
        // controlling `/dev/tty` and starts a new process group (pgid == pid).
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    } else {
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| Fail::Failed(format!("cannot run {}: {e}", spec.prog)))?;
    let mut pgid_guard = PgidGuard::new(child.id() as libc::pid_t);

    if let (Some(bytes), Some(mut pipe)) = (spec.stdin.map(<[u8]>::to_vec), child.stdin.take()) {
        // Write on its own thread so a child that ignores stdin cannot stall the wait loop.
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }

    let (out_mode, err_mode, overflow, grace) = match spec.output {
        OutputPolicy::Unbounded => (StreamMode::Unbounded, StreamMode::Unbounded, None, Duration::from_secs(2)),
        OutputPolicy::KeepTail(k) => (StreamMode::KeepTail(k), StreamMode::KeepTail(k), None, Duration::from_secs(2)),
        OutputPolicy::FailOver { stdout, stderr } => (
            StreamMode::FailOver(stdout),
            StreamMode::FailOver(stderr),
            Some(Arc::new(AtomicBool::new(false))),
            Duration::from_secs(1),
        ),
    };
    let out = Drain::start(child.stdout.take().expect("piped stdout"), out_mode, "stdout", overflow.clone());
    let err = Drain::start(child.stderr.take().expect("piped stderr"), err_mode, "stderr", overflow.clone());

    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                // Kill lingering descendants in the group so inherited pipes close promptly,
                // and disarm the guard so Drop never signals a reused PID.
                pgid_guard.kill_once();
                break st;
            }
            Ok(None) => {}
            Err(e) => {
                pgid_guard.kill_once();
                let _ = child.wait();
                return Err(Fail::Failed(format!("cannot wait for {}: {e}", spec.prog)));
            }
        }
        if spec.deadline.is_some_and(|d| Instant::now() >= d) {
            pgid_guard.kill_once();
            let _ = child.wait();
            return Err(Fail::Exhausted(format!("{} ran past the time limit", spec.prog)));
        }
        if overflow.as_ref().is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            pgid_guard.kill_once();
            let _ = child.wait();
            let until = Instant::now() + grace;
            let out_res = out.finish(until);
            let err_res = err.finish(until);
            out_res?;
            err_res?;
            return Err(Fail::Failed("output exceeded its cap (process group killed)".into()));
        }
        if crate::cancel::requested() {
            pgid_guard.kill_once();
            let _ = child.wait();
            return Err(Fail::Cancelled);
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let until = Instant::now() + grace;
    let stdout = out.finish(until)?;
    let stderr = err.finish(until)?;
    Ok(ProcOutput {
        code: status.code().unwrap_or(-1),
        status,
        stdout,
        stderr,
    })
}

/// How a configured command differs from the defaults: an exact
/// environment (`Some`: only these variables) and text for its stdin.
#[derive(Default)]
pub struct Launch {
    pub env: Option<Vec<(String, String)>>,
    pub stdin: Option<String>,
}

#[cfg(test)]
pub(crate) fn run_bounded_as(
    prog: &str,
    args: &[&str],
    cwd: &Path,
    deadline: Option<Instant>,
    git: bool,
    cfg: Option<&Config>,
) -> Result<(i32, String, String), Fail> {
    let env = if git {
        if let Some(c) = cfg.filter(|c| !c.git_env.is_empty()) {
            EnvPolicy::Allowlist(allowlisted_env(&c.git_env, c)?)
        } else {
            EnvPolicy::Base
        }
    } else {
        EnvPolicy::Base
    };
    let lc_all = [("LC_ALL", OsStr::new("C"))];
    run_process(&ProcSpec {
        prog,
        args,
        cwd: Some(cwd),
        deadline,
        env,
        extra_env: if git { &lc_all } else { &[] },
        no_prompts: true,
        stdin: None,
        output: OutputPolicy::Unbounded,
        detach_session: false,
        cfg,
    })
    .map(ProcOutput::into_strings)
}

/// Run a program in its own process group, keeping only the last `keep` bytes
/// of stdout and stderr, with an optional explicit environment and stdin.
pub fn run_bounded_launch(
    prog: &str,
    args: &[&str],
    cwd: &Path,
    deadline: Option<Instant>,
    keep: usize,
    cfg: Option<&Config>,
    launch: &Launch,
) -> Result<(i32, String, String), Fail> {
    run_bounded_launch_arg0(prog, None, args, cwd, deadline, keep, cfg, launch)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_bounded_launch_arg0(
    prog: &str,
    arg0: Option<&str>,
    args: &[&str],
    cwd: &Path,
    deadline: Option<Instant>,
    keep: usize,
    cfg: Option<&Config>,
    launch: &Launch,
) -> Result<(i32, String, String), Fail> {
    let env = match &launch.env {
        Some(vars) => EnvPolicy::Allowlist(vars.clone()),
        None => EnvPolicy::Base,
    };
    run_process_arg0(
        &ProcSpec {
            prog,
            args,
            cwd: Some(cwd),
            deadline,
            env,
            extra_env: &[],
            no_prompts: true,
            stdin: launch.stdin.as_deref().map(str::as_bytes),
            output: OutputPolicy::KeepTail(keep),
            detach_session: false,
            cfg,
        },
        arg0,
    )
    .map(ProcOutput::into_strings)
}

#[cfg(test)]
pub(crate) fn run_bounded_kept(
    prog: &str,
    args: &[&str],
    cwd: &Path,
    deadline: Option<Instant>,
    keep: usize,
    cfg: Option<&Config>,
) -> Result<(i32, String, String), Fail> {
    run_bounded_launch(prog, args, cwd, deadline, keep, cfg, &Launch::default())
}

/// Sleep until `until`, waking frequently to honor run cancellation.
pub(crate) fn sleep_until_or_cancel(until: Instant) -> Result<(), Fail> {
    loop {
        if crate::cancel::requested() {
            return Err(Fail::Cancelled);
        }
        let now = Instant::now();
        if now >= until {
            return Ok(());
        }
        std::thread::sleep((until - now).min(Duration::from_millis(25)));
    }
}

/// Last non-blank line of a subprocess's stderr, trimmed (or `""` if none).
pub(crate) fn last_error_line(stderr: &str) -> &str {
    stderr
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::trim)
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_env_blocks_tokens_and_hijackers_and_no_prompts_sets_ssh_batch_mode() {
        for var in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "DYLD_INSERT_LIBRARIES",
            "GIT_SSH",
            "GIT_SSH_COMMAND",
            "GIT_EXEC_PATH",
            "GIT_TEMPLATE_DIR",
            "GIT_ASKPASS",
            "SSH_ASKPASS",
            "GIT_CONFIG_SYSTEM",
            "BASH_ENV",
        ] {
            assert!(
                is_sensitive_env(var, None),
                "expected `{var}` to be treated as sensitive"
            );
        }
        assert!(!is_sensitive_env("PATH", None));
        assert!(!is_sensitive_env("MY_SAFE_APP_VAR", None));

        // no_prompts must unconditionally set GIT_SSH_COMMAND on the cleared child
        // command so SSH never falls back to interactive mode.
        let mut cmd = Command::new("true");
        cmd.env_clear();
        no_prompts(&mut cmd);
        let envs: std::collections::BTreeMap<_, _> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(
            envs.get("GIT_SSH_COMMAND").map(String::as_str),
            Some("ssh -oBatchMode=yes")
        );
        assert_eq!(envs.get("GIT_TERMINAL_PROMPT").map(String::as_str), Some("0"));
        assert_eq!(envs.get("SSH_ASKPASS_REQUIRE").map(String::as_str), Some("never"));
    }

    #[test]
    fn whet_r31_is_sensitive_env_matches_http_auth_token_env_exactly() {
        // Kills foil-summonr-f448ac54 (L70: e.token_env == name -> e.token_env != name)
        let cfg: Config = serde_yaml::from_str(
            r#"
http_auth:
  api:
    origin: https://api.example.com
    token_env: API_BEARER_SECRET
"#,
        )
        .unwrap();
        assert!(is_sensitive_env("API_BEARER_SECRET", Some(&cfg)));
        assert!(!is_sensitive_env("UNRELATED_SAFE_VAR", Some(&cfg)));
    }

    #[test]
    fn whet_r33_is_sensitive_env_matches_provider_api_key_env_exactly() {
        // Kills foil-summonr-9695a9ac (L71: p.api_key_env.as_deref() == Some(name) -> !=)
        let cfg: Config = serde_yaml::from_str(
            r#"
providers:
  custom:
    kind: openai
    url: https://api.example.com/v1
    api_key_env: CUSTOM_PROVIDER_KEY
"#,
        )
        .unwrap();
        assert!(is_sensitive_env("CUSTOM_PROVIDER_KEY", Some(&cfg)));
        assert!(!is_sensitive_env("UNRELATED_SAFE_VAR", Some(&cfg)));
    }

    #[test]
    fn whet_r36_pgid_guard_rejects_zero_pid() {
        // Kills foil-summonr-8b87074b (L166: (pid > 0).then_some(pid) -> (pid >= 0).then_some(pid))
        // Take before asserting so Drop never calls kill(-0, SIGKILL) even under mutation.
        let mut guard = PgidGuard::new(0);
        let stored = guard.0.take();
        assert_eq!(stored, None, "PgidGuard::new(0) must store None");
    }

    #[test]
    fn r9_l5_is_sensitive_env_blocks_git_config_and_dir_vars() {
        for var in [
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_EXEC_PATH",
        ] {
            assert!(
                is_sensitive_env(var, None),
                "L5: {var} must be refused by is_sensitive_env"
            );
        }
    }
}
