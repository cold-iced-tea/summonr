//! Shared dev-only test helpers and fixtures for Summonr workspace crates.

pub mod git_fixture;

use std::fs;
use std::ops::Deref;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

/// Owns a temporary root directory for the lifetime of a test fixture.
#[must_use = "the directory is deleted when its guard drops"]
pub struct TempDir(PathBuf);

/// Where each live `TempDir` is noted, beside the directories and not in
/// them (a test may count on its directory being empty): one directory of
/// notes per user. A note outlives its directory's guard only when the run
/// was killed. Each note holds the id of the process that wrote it.
fn notes_dir(root: &Path) -> Option<PathBuf> {
    Some(root.join(format!(".summonr-test-tempdirs-{}", my_uid()?)))
}

fn my_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata("/proc/self").ok().map(|m| m.uid())
}

/// Notes are believed, written and removed only in a real directory that
/// this user owns and nobody else can write to. The temp dir is shared:
/// anyone can make a directory there, or a link to one.
fn trusted(notes: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(notes)
        .is_ok_and(|m| m.is_dir() && Some(m.uid()) == my_uid() && m.mode() & 0o022 == 0)
}

/// A directory noted this long ago was left by a run that was killed: its
/// guard never dropped. No test runs for an hour.
const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(60 * 60);

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let root = std::env::temp_dir();
        // Once per test process, before it adds its own.
        static SWEPT: std::sync::Once = std::sync::Once::new();
        SWEPT.call_once(|| sweep_stale(&root, STALE_AFTER));
        let name = summonr_proto::util::new_id(prefix);
        let path = root.join(&name);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap_or_else(|error| {
                panic!("create temporary directory {}: {error}", path.display())
            });
        // Best effort: without its note the directory is only never swept.
        if let Some(notes) = notes_dir(&root) {
            let _ = fs::DirBuilder::new().mode(0o700).create(&notes);
            if trusted(&notes) {
                let _ = fs::write(notes.join(&name), std::process::id().to_string());
            }
        }
        Self(path)
    }
}

/// Removes the directories under `root` that an earlier `TempDir` of this
/// user made and never removed: those with a note older than `stale_after`
/// whose process is gone. Anything without a note is left alone, and so is
/// anything that cannot be removed.
fn sweep_stale(root: &Path, stale_after: std::time::Duration) {
    let Some(notes) = notes_dir(root).filter(|notes| trusted(notes)) else {
        return;
    };
    let Ok(entries) = fs::read_dir(&notes) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .ok()
            .filter(fs::Metadata::is_file)
            .and_then(|m| m.modified().ok())
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age >= stale_after);
        // A test held in a debugger, or a machine asleep, for an hour is
        // not a killed run: its process is still there.
        let alive = fs::read_to_string(entry.path())
            .ok()
            .and_then(|pid| pid.trim().parse::<u32>().ok())
            .is_some_and(|pid| Path::new("/proc").join(pid.to_string()).exists());
        if !stale || alive {
            continue;
        }
        let left = root.join(entry.file_name());
        if fs::symlink_metadata(&left).is_ok_and(|m| m.is_dir()) {
            let _ = fs::remove_dir_all(&left);
        }
        if !left.exists() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        self
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!("remove temporary directory {}: {error}", self.display());
            }
        }
        // The note goes only once the directory has: one that could not
        // be removed is still there for a later sweep.
        if self.0.exists() {
            return;
        }
        if let (Some(root), Some(name)) = (self.0.parent(), self.0.file_name()) {
            if let Some(notes) = notes_dir(root).filter(|notes| trusted(notes)) {
                let _ = fs::remove_file(notes.join(name));
            }
        }
    }
}

/// Write an executable script via a short-lived child process so the test
/// process itself never opens a write file descriptor to the target inode.
///
/// On Linux, a multithreaded test process calling `std::fs::write` races with
/// concurrent `fork()` calls in other test threads: a forked child inherits the
/// open write fd until `execve()`, causing `execve()` of the freshly written
/// script to fail with `ETXTBSY` ("Text file busy"). Doing the open/write/close
/// and `chmod` inside a waited child process guarantees `i_writecount == 0`
/// before this function returns.
pub fn write_executable(path: &Path, content: &str) {
    write_executable_mode(path, content, "0755");
}

pub fn write_executable_mode(path: &Path, content: &str, mode: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("/bin/sh")
        .env("PATH", "/usr/bin:/bin")
        .args([
            "-c",
            "rm -f \"$1\" && cat > \"$1\" && chmod \"$2\" \"$1\"",
            "_",
            &path.to_string_lossy(),
            mode,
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

/// Minimal valid 1x1 PNG image fixture.
pub const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d,
    0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
    0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xde, 0x00, 0x00, 0x00,
    0x0c, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0xc9, 0xfe, 0x92, 0xef, 0x00, 0x00, 0x00,
    0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// Minimal valid 1x1 JPEG image fixture.
pub const JPEG_1X1: &[u8] = &[
    0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01,
    0x01, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43,
    0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08, 0x07, 0x07, 0x07, 0x09,
    0x09, 0x08, 0x0a, 0x0c, 0x14, 0x0d, 0x0c, 0x0b, 0x0b, 0x0c, 0x19, 0x12,
    0x13, 0x0f, 0x14, 0x1d, 0x1a, 0x1f, 0x1e, 0x1d, 0x1a, 0x1c, 0x1c, 0x20,
    0x24, 0x2e, 0x27, 0x20, 0x22, 0x2c, 0x23, 0x1c, 0x1c, 0x28, 0x37, 0x29,
    0x2c, 0x30, 0x31, 0x34, 0x34, 0x34, 0x1f, 0x27, 0x39, 0x3d, 0x38, 0x32,
    0x3c, 0x2e, 0x33, 0x34, 0x32, 0xff, 0xdb, 0x00, 0x43, 0x01, 0x09, 0x09,
    0x09, 0x0c, 0x0b, 0x0c, 0x18, 0x0d, 0x0d, 0x18, 0x32, 0x21, 0x1c, 0x21,
    0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32,
    0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32,
    0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32,
    0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32,
    0x32, 0x32, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x00, 0x01, 0x00, 0x01, 0x03,
    0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xff, 0xc4, 0x00,
    0x1f, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05,
    0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0xff, 0xc4, 0x00, 0xb5, 0x10, 0x00,
    0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05, 0x04, 0x04, 0x00,
    0x00, 0x01, 0x7d, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
    0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81,
    0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24,
    0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25,
    0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a,
    0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56,
    0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a,
    0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86,
    0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99,
    0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3,
    0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6,
    0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9,
    0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1,
    0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xff, 0xc4, 0x00,
    0x1f, 0x01, 0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05,
    0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0xff, 0xc4, 0x00, 0xb5, 0x11, 0x00,
    0x02, 0x01, 0x02, 0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00,
    0x01, 0x02, 0x77, 0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31,
    0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08,
    0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15,
    0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18,
    0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39,
    0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55,
    0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84,
    0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97,
    0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa,
    0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4,
    0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7,
    0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea,
    0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xff, 0xda, 0x00,
    0x0c, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3f, 0x00, 0xe2,
    0xe8, 0xa2, 0x8a, 0xf9, 0x93, 0xf7, 0x13, 0xff, 0xd9,
];

/// Like cargo: a long build log on stderr, then the failure on stdout.
pub const LOUD_FAILURE: &str = "i=0\nwhile [ $i -lt 40 ]; do echo \"   Compiling crate-$i v1.0.0 (a long line of build noise that pads the log out)\" >&2; i=$((i+1)); done\necho 'test widget::spins ... FAILED'\nexit 101\n";

#[cfg(test)]
mod tempdir_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// No process has this id: it is above the kernel's highest.
    const GONE: u32 = u32::MAX;

    fn noted(root: &Path, name: &str, age_secs: u64, pid: u32) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("state.db"), b"left behind").unwrap();
        let note = notes_dir(root).unwrap().join(name);
        fs::write(&note, pid.to_string()).unwrap();
        fs::File::options()
            .write(true)
            .open(&note)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs))
            .unwrap();
        dir
    }

    fn root_with_notes() -> TempDir {
        let root = TempDir::new("summonr-sweep-root");
        fs::DirBuilder::new().mode(0o700).create(notes_dir(&root).unwrap()).unwrap();
        root
    }

    #[test]
    fn a_stale_noted_directory_is_swept_and_nothing_else() {
        let root = root_with_notes();
        let stale = noted(&root, "summonr-safe-killed", 2 * 60 * 60, GONE);
        let fresh = noted(&root, "summonr-safe-running", 60, GONE);
        let paused = noted(&root, "summonr-safe-paused", 2 * 60 * 60, std::process::id());
        let unnoted = root.join("summonr-drill-someone-elses");
        fs::create_dir(&unnoted).unwrap();

        sweep_stale(&root, STALE_AFTER);

        let notes = notes_dir(&root).unwrap();
        assert!(!stale.exists(), "a killed run's directory was left");
        assert!(!notes.join("summonr-safe-killed").exists(), "its note was left");
        assert!(fresh.exists(), "a running test's directory was removed");
        assert!(notes.join("summonr-safe-running").exists(), "a running test's note was removed");
        assert!(paused.exists(), "the directory of a process still alive was removed");
        assert!(unnoted.exists(), "a directory TempDir did not make was removed");
    }

    /// The temp dir is shared: notes anyone else could have written, or a
    /// link standing where the notes should be, are not acted on.
    #[test]
    fn notes_others_could_have_written_are_not_believed() {
        let root = root_with_notes();
        let stale = noted(&root, "summonr-safe-killed", 2 * 60 * 60, GONE);
        let notes = notes_dir(&root).unwrap();
        fs::set_permissions(&notes, fs::Permissions::from_mode(0o777)).unwrap();
        sweep_stale(&root, STALE_AFTER);
        assert!(stale.exists(), "a world-writable notes directory was believed");

        let real = root.join("real-notes");
        fs::rename(&notes, &real).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&real, &notes).unwrap();
        sweep_stale(&root, STALE_AFTER);
        assert!(stale.exists(), "a link to a notes directory was believed");
        assert!(real.join("summonr-safe-killed").exists());
    }

    #[test]
    fn a_new_directory_is_empty_noted_and_forgotten_on_drop() {
        let dir = TempDir::new("summonr-noted");
        let path = dir.to_path_buf();
        let note = notes_dir(&std::env::temp_dir()).unwrap().join(path.file_name().unwrap());
        assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
        assert_eq!(fs::read_to_string(&note).unwrap(), std::process::id().to_string());
        drop(dir);
        assert!(!path.exists());
        assert!(!note.exists());
    }
}
