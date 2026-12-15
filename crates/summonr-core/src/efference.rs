//! Running `scry residual` for the predicted-effects check.
//!
//! The forecast is written to a private file and `scry residual` is run on the
//! repository with a timeout and a bounded read of its output. Every failure
//! (no binary, a timeout, a signal, too much or unreadable output) is an
//! unknown residual, never a clear one. Judging the output is pure and lives
//! in [`summonr_proto::efference`].

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use summonr_proto::efference::{judge, Forecast, Residual, MAX_RESIDUAL_BYTES};

/// The `scry` program: configured, then `SUMMONR_SCRY_BIN`, then `scry` on PATH.
pub fn scry_program(configured: Option<&str>) -> PathBuf {
    configured
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("SUMMONR_SCRY_BIN").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("scry"))
}

/// The git work tree holding `path`: the nearest ancestor with a `.git`.
/// A path that does not exist yet is looked up from its nearest existing
/// ancestor, so a write that creates a file still finds its repository.
pub fn repo_top(path: &Path) -> Option<PathBuf> {
    let mut at = path;
    let existing = loop {
        if let Ok(p) = std::fs::canonicalize(at) {
            break p;
        }
        at = at.parent()?;
    };
    existing
        .ancestors()
        .take(256)
        .find(|dir| dir.join(".git").symlink_metadata().is_ok())
        .map(Path::to_path_buf)
}

/// Run `scry residual` for `forecast` on the work tree at `repo`.
/// `scratch` is a private directory the forecast file is written into.
pub fn run_residual(
    program: &Path,
    repo: &Path,
    forecast: &Forecast,
    scratch: &Path,
    timeout: Duration,
) -> Residual {
    if std::fs::create_dir_all(scratch).is_err() {
        return Residual::unknown(None, "the forecast could not be written for scry");
    }
    let file = scratch.join(format!(
        "forecast-{}-{}.json",
        std::process::id(),
        &summonr_proto::util::sha256_hex(
            format!("{}{:?}", forecast.digest(), Instant::now()).as_bytes()
        )[..16]
    ));
    let written = {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(&file)
            .and_then(|mut f| f.write_all(forecast.canonical().as_bytes()))
    };
    if written.is_err() {
        let _ = std::fs::remove_file(&file);
        return Residual::unknown(None, "the forecast could not be written for scry");
    }
    let out = run_bounded(program, repo, &file, timeout);
    let _ = std::fs::remove_file(&file);
    out
}

fn run_bounded(program: &Path, repo: &Path, file: &Path, timeout: Duration) -> Residual {
    let mut cmd = Command::new(program);
    cmd.arg("residual")
        .arg(repo)
        .arg("--forecast")
        .arg(file)
        .arg("--worktree")
        .current_dir(repo)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // A program written moments ago can briefly be "text file busy" while
    // another thread forks; that is retried, never read as clear.
    let mut spawned = cmd.spawn();
    for _ in 0..20 {
        match &spawned {
            Err(e) if e.raw_os_error() == Some(26) => {
                std::thread::sleep(Duration::from_millis(10));
                spawned = cmd.spawn();
            }
            _ => break,
        }
    }
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Residual::unknown(None, "the scry binary is missing")
        }
        Err(_) => return Residual::unknown(None, "scry could not be started"),
    };
    let reader = child.stdout.take().map(|mut stdout| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout
                .by_ref()
                .take(MAX_RESIDUAL_BYTES as u64 + 1)
                .read_to_end(&mut buf);
            let _ = std::io::copy(&mut stdout, &mut std::io::sink());
            buf
        })
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let Some(status) = status else {
        // The reader may be held open by a grandchild; do not wait on it.
        return Residual::unknown(None, "scry timed out");
    };
    let buf = reader.and_then(|h| h.join().ok()).unwrap_or_default();
    judge(status.code(), &buf)
}
