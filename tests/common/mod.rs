#![allow(dead_code)]

use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct CliHome(PathBuf);

impl CliHome {
    pub fn new(prefix: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.0.join(rel)
    }

    pub fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_summonr"));
        cmd.env("SUMMONR_HOME", &self.0)
            .env("HOME", &self.0)
            .env("PATH", path_without_summonr(std::env::var_os("PATH").as_deref()))
            .current_dir(&self.0)
            .env_remove("SUMMONR_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CACHE_HOME");
        cmd
    }

    pub fn run_json(&self, args: &[&str]) -> (i32, Value) {
        let mut cmd = self.cmd();
        cmd.args(args);
        if !args.contains(&"--json") {
            cmd.arg("--json");
        }
        let output = cmd.output().unwrap();
        let code = output.status.code().unwrap_or(-1);
        let value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "summonr {args:?} (exit {code}) bad json: {error}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            )
        });
        (code, value)
    }

    /// A run that ended `held`: exit code 6, with a write waiting for approval.
    pub fn held_json(&self, args: &[&str]) -> Value {
        let (code, value) = self.run_json(args);
        assert_eq!(code, 6, "summonr {args:?} did not end held (code {code}): {value}");
        value
    }

    pub fn ok_json(&self, args: &[&str]) -> Value {
        let (code, value) = self.run_json(args);
        assert_eq!(code, 0, "summonr {args:?} failed (code {code}): {value}");
        value
    }

    pub fn write_config(&self, yaml: &str) {
        let dir = self.0.join("config");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.yaml"), yaml).unwrap();
    }
}

/// `path` without the directories that hold a `summonr`. `self-install` replaces
/// every copy on `PATH` with a link to the binary it installs; a test installs
/// into a temporary directory, so with the caller's own `PATH` it would leave
/// the real `~/.local/bin/summonr` pointing at a directory that is then deleted.
pub fn path_without_summonr(path: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    let dirs = path.map(std::env::split_paths).into_iter().flatten();
    std::env::join_paths(dirs.filter(|d| d.join("summonr").symlink_metadata().is_err())).unwrap()
}

impl Drop for CliHome {
    fn drop(&mut self) {
        if self.0.join("run/core.sock").exists() {
            let _ = self.cmd().args(["core", "stop", "--json"]).output();
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Alice")
        .env("GIT_AUTHOR_EMAIL", "alice@example.com")
        .env("GIT_COMMITTER_NAME", "Alice")
        .env("GIT_COMMITTER_EMAIL", "alice@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Write an executable script via a short-lived child process so the test
/// process itself never opens a write file descriptor to the target inode.
///
/// Prevents `ETXTBSY` ("Text file busy") caused by concurrent test threads
/// forking while another thread holds a write fd open to a freshly created
/// script.
pub fn write_executable(path: &Path, content: &str) {
    let mut child = Command::new("/bin/sh")
        .env("PATH", "/usr/bin:/bin")
        .args([
            "-c",
            "rm -f \"$1\" && cat > \"$1\" && chmod 0755 \"$1\"",
            "_",
            &path.to_string_lossy(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn writer for {}: {e}", path.display()));
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(content.as_bytes())
            .unwrap_or_else(|e| panic!("failed writing {}: {e}", path.display()));
    }
    let out = child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("failed waiting for writer for {}: {e}", path.display()));
    assert!(
        out.status.success(),
        "writer for {} failed ({}): {}",
        path.display(),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}
