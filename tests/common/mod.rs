use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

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
