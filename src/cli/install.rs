//! `summonr self-install`: install this binary as the one canonical
//! `summonr` and make every other copy a link to it.
//!
//! Two steps, so nothing runs as root that does not have to:
//!
//! * **User step** (`summonr self-install`, never as root): checks that this
//!   binary was built from a clean checkout at a commit tagged
//!   `v<version>` on `origin/master` (or `--dev`), refuses if any known
//!   state database is newer than this binary, and installs into the
//!   canonical directory if the user owns it. Otherwise it prints the exact
//!   root commands. Once the canonical binary is this one, it replaces the
//!   other copies on PATH and in MCP client configs with links, and prints
//!   systemd drop-ins for units that start another path.
//! * **Root step** (`sudo …/.summonr-staged self-install --system --sha256 HEX`):
//!   runs no git, no build and no links. It checks its own bytes against the
//!   hash, refuses a database newer than itself, and writes only the
//!   canonical file: through directory handles that never follow symlinks,
//!   into a directory only root can write, via an exclusive temporary file
//!   and an atomic rename, then reads the result back and checks the hash.

use crate::build_info;
use crate::cli::doctor::{self, Env, Report, Site};
use crate::grammar::Op;
use crate::rpc::RpcErr;
use crate::util::Paths;
use serde_json::{json, Value};
use std::ffi::CString;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use summonr_proto::util::sanitize_terminal_strict;

const STAGED: &str = ".summonr-staged";

fn euid() -> u32 {
    unsafe { libc::geteuid() }
}

fn refuse(message: impl Into<String>) -> RpcErr {
    RpcErr::new("invalid", 2, message)
}

/// Quote one word for a POSIX shell.
pub(crate) fn shq(word: &str) -> String {
    if !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+=:@,".contains(&b)) {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

fn shq_path(p: &Path) -> String {
    shq(&p.to_string_lossy())
}

// ---------------------------------------------------------------- source

/// What the binary says about its own build.
#[derive(Debug, Clone)]
pub(crate) struct Build {
    pub sha: String,
    pub version: String,
    pub release: bool,
    pub dev_reason: String,
}

impl Build {
    fn this() -> Build {
        Build {
            sha: build_info::SHA.into(),
            version: build_info::VERSION.into(),
            release: build_info::is_release(),
            dev_reason: build_info::DEV_REASON.into(),
        }
    }
}

fn git(repo: &Path, args: &[&str]) -> Result<(bool, String), String> {
    let out = crate::build_git::command(repo)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    Ok((out.status.success(), String::from_utf8_lossy(&out.stdout).trim_end().to_string()))
}

/// Check that `repo` is the clean, tagged master commit this binary was
/// built from. With `dev`, only check that the binary is marked dev.
pub(crate) fn check_source(repo: &Path, build: &Build, dev: bool) -> Result<Vec<String>, RpcErr> {
    if dev {
        if build.release {
            return Err(refuse("this is a release build; install it without `--dev`"));
        }
        return Ok(vec![format!("dev build ({}); its version says dev", build.dev_reason)]);
    }
    let rebuild = "cargo build --release --locked -j 4";
    if build.sha == "unknown" {
        return Err(refuse(format!(
            "this binary was not built from a git checkout; build it from a clean, tagged master commit ({rebuild}), or pass `--dev`"
        )));
    }
    let (ok, head) = git(repo, &["rev-parse", "--verify", "HEAD"]).map_err(refuse)?;
    if !ok {
        return Err(refuse(format!(
            "{} is not a git checkout; pass `--repo PATH` for the checkout this binary was built from",
            repo.display()
        )));
    }
    if head != build.sha {
        return Err(refuse(format!(
            "the checkout at {} is at {}, but this binary was built from {}; rebuild ({rebuild})",
            repo.display(),
            &head[..head.len().min(12)],
            &build.sha[..build.sha.len().min(12)],
        )));
    }
    let (ok, status) = git(repo, &["status", "--porcelain=v1", "--untracked-files=normal"]).map_err(refuse)?;
    if !ok {
        return Err(refuse(format!("git status failed in {}; refusing to treat the checkout as clean", repo.display())));
    }
    if !status.is_empty() {
        let lines: Vec<&str> = status.lines().collect();
        let shown: Vec<&str> = lines.iter().take(5).copied().collect();
        return Err(refuse(format!(
            "refusing to install from a dirty tree: {} has {} uncommitted change(s) ({}{}); commit them and tag a release, or pass `--dev` for a dev install",
            repo.display(),
            lines.len(),
            shown.join(", "),
            if lines.len() > 5 { ", …" } else { "" },
        )));
    }
    let (ok, index) = git(repo, &["ls-files", "-v"]).map_err(refuse)?;
    let hidden = crate::build_git::hidden_changes(&index);
    if !ok || !hidden.is_empty() {
        return Err(refuse(format!(
            "refusing to install from a dirty tree: {} has {} index entr(ies) marked skip-worktree or assume-unchanged ({}), which `git status` does not check; clear them (`git update-index --no-skip-worktree --no-assume-unchanged FILE`), or pass `--dev`",
            repo.display(),
            hidden.len(),
            hidden.iter().take(5).cloned().collect::<Vec<_>>().join(", "),
        )));
    }
    let tag = format!("v{}", build.version);
    let (_, tags) = git(repo, &["tag", "--points-at", "HEAD"]).map_err(refuse)?;
    if !tags.lines().any(|t| t == tag) {
        return Err(refuse(format!(
            "refusing to install an untagged commit: HEAD is not tagged {tag}; tag the release on master, or pass `--dev`"
        )));
    }
    let (on_master, _) = git(repo, &["merge-base", "--is-ancestor", "HEAD", "refs/remotes/origin/master"]).map_err(refuse)?;
    if !on_master {
        return Err(refuse(
            "refusing to install a commit that is not on origin/master (`git fetch origin` first if it was just merged), or pass `--dev`",
        ));
    }
    if !build.release {
        return Err(refuse(format!(
            "this binary is marked dev ({}) although the checkout is now clean; rebuild ({rebuild})",
            build.dev_reason
        )));
    }
    Ok(vec![format!("clean checkout at {tag} ({}) on origin/master", &head[..12])])
}

// ------------------------------------------------------------- databases

/// What to do with a database whose schema cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unknown {
    /// Refuse: it may be newer than this binary.
    Refuse,
    /// Note it: the root step, which can read it, checks it again and refuses.
    RootChecks,
    /// The canonical binary is already installed; this pass only links other copies.
    LinkOnly,
    /// `--force-unknown-schema`: the owner says it is not newer.
    Forced,
}

/// `x.y.z` (ignoring any `-pre` or `+build`) as numbers.
fn semver(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    let out = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(out)
}

/// Refuse to replace an installed binary with an older version (numeric
/// semver, never text). A binary without a build marker predates 0.6.0,
/// where the marker was introduced, so it is older than any binary that
/// carries one.
pub(crate) fn check_downgrade(installed: Option<&build_info::Embedded>, candidate: &str, allow: bool) -> Result<Option<String>, RpcErr> {
    let Some(installed) = installed else { return Ok(None) };
    let (Some(have), Some(want)) = (semver(&installed.version), semver(candidate)) else {
        return Err(refuse(format!(
            "cannot compare versions {} (installed) and {candidate}; refusing",
            installed.version
        )));
    };
    if have > want {
        if allow {
            return Ok(Some(format!("downgrading {} to {candidate} (--allow-downgrade)", installed.label())));
        }
        return Err(RpcErr::new(
            "conflict",
            5,
            format!(
                "refusing to downgrade: the installed binary is {}, newer than this one ({candidate}); install that version or newer, or pass `--allow-downgrade`",
                installed.label()
            ),
        ));
    }
    Ok(None)
}

/// The state databases this install would serve: the invoking user's, and
/// every `SUMMONR_HOME` a systemd unit that starts summonr sets.
fn known_databases(paths: &Paths, report: &Report) -> Vec<(String, PathBuf)> {
    let mut out = vec![("this user".to_string(), paths.db())];
    for s in report.sites.iter().filter(|s| s.kind == "unit" || s.kind == "user-unit") {
        if let Some(home) = &s.summonr_home {
            let current_db = home.join("current").join("state").join("summonr.db");
            let db = if home.join("current").is_dir() {
                current_db
            } else {
                home.join("state").join("summonr.db")
            };
            if !out.iter().any(|(_, p)| *p == db) {
                out.push((format!("{} ({})", s.source.display(), s.detail), db));
            }
        }
    }
    out
}

/// Refuse when any database is newer than this binary: installing it would
/// leave a reader older than the database it serves.
pub(crate) fn check_databases(dbs: &[(String, PathBuf)], schema: i64, label: &str, unknown: Unknown) -> Result<Vec<Value>, RpcErr> {
    let mut seen = Vec::new();
    for (who, db) in dbs {
        match summonr_core::core::upgrade::state_schema_from_header(db) {
            Ok(None) => {}
            Ok(Some(v)) if v > schema => {
                return Err(RpcErr::new(
                    "conflict",
                    5,
                    format!(
                        "refusing to downgrade: the state database {} ({who}) is at schema {v}, newer than schema {schema} of this binary ({label}); install a build at least as new as the one that wrote it",
                        db.display()
                    ),
                ));
            }
            Ok(Some(v)) => seen.push(json!({"database": db, "for": who, "schema": v, "migrates": v < schema})),
            Err(e) => match unknown {
                Unknown::Refuse => {
                    return Err(RpcErr::new(
                        "conflict",
                        5,
                        format!(
                            "refusing to install: cannot tell the schema of the state database {} ({who}): {e}; an unknown schema may be newer than this binary. Fix the cause, or pass `--force-unknown-schema` if you know it is not newer",
                            db.display()
                        ),
                    ));
                }
                Unknown::RootChecks => seen.push(json!({"database": db, "for": who, "unreadable": e, "checked_by": "the root step"})),
                Unknown::LinkOnly => seen.push(json!({"database": db, "for": who, "unreadable": e, "note": "canonical binary already installed; linking only"})),
                Unknown::Forced => seen.push(json!({"database": db, "for": who, "unreadable": e, "forced": true})),
            },
        }
    }
    Ok(seen)
}

// ------------------------------------------------------- safe file access

fn cstr(s: &[u8]) -> Result<CString, String> {
    CString::new(s).map_err(|_| "path contains a NUL byte".to_string())
}

fn last_err(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

fn fstat(fd: i32) -> Result<libc::stat, String> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(last_err("fstat"));
    }
    Ok(st)
}

/// A directory opened component by component from `/` without following
/// symlinks. Every ancestor is owned by root or `owner` and, unless sticky,
/// writable by no one else; the directory itself is owned by `owner` and
/// writable by no one else. So no other user can swap anything inside it.
/// What [`SafeDir::install`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Installed {
    /// The file already was this binary; nothing changed.
    pub already: bool,
    /// The name the previous binary is kept under, if one was kept.
    pub prev: Option<String>,
}

#[derive(Debug)]
pub(crate) struct SafeDir {
    fd: OwnedFd,
    pub path: PathBuf,
}

impl SafeDir {
    pub(crate) fn open(path: &Path, owner: u32) -> Result<SafeDir, String> {
        if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
            return Err(format!("{} must be an absolute path without `.` or `..`", path.display()));
        }
        let open_dir = |at: i32, name: &CString| -> Result<OwnedFd, String> {
            let fd = unsafe {
                libc::openat(at, name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            };
            if fd < 0 {
                return Err(last_err(&format!("cannot open {} as a real directory (symlinks are refused)", path.display())));
            }
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        };
        let mut fd = open_dir(libc::AT_FDCWD, &cstr(b"/")?)?;
        let comps: Vec<&std::ffi::OsStr> = path
            .components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(n),
                _ => None,
            })
            .collect();
        let mut walked = PathBuf::from("/");
        for (i, name) in comps.iter().enumerate() {
            let st = fstat(fd.as_raw_fd())?;
            check_ancestor(&walked, &st, owner)?;
            fd = open_dir(fd.as_raw_fd(), &cstr(name.as_bytes())?)?;
            walked.push(name);
            if i + 1 == comps.len() {
                let st = fstat(fd.as_raw_fd())?;
                if st.st_uid != owner {
                    return Err(format!("{} is owned by uid {}, not uid {owner}", walked.display(), st.st_uid));
                }
                if st.st_mode & 0o022 != 0 {
                    return Err(format!("{} is writable by group or others (mode {:o}); refusing", walked.display(), st.st_mode & 0o7777));
                }
            }
        }
        if comps.is_empty() {
            return Err("refusing to install into /".into());
        }
        Ok(SafeDir { fd, path: path.to_path_buf() })
    }

    fn raw(&self) -> i32 {
        self.fd.as_raw_fd()
    }

    fn lstat(&self, name: &str) -> Result<Option<libc::stat>, String> {
        let n = cstr(name.as_bytes())?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(self.raw(), n.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            let e = std::io::Error::last_os_error();
            return if e.kind() == std::io::ErrorKind::NotFound { Ok(None) } else { Err(format!("stat {name}: {e}")) };
        }
        Ok(Some(st))
    }

    fn unlink_if_present(&self, name: &str) -> Result<(), String> {
        let n = cstr(name.as_bytes())?;
        if unsafe { libc::unlinkat(self.raw(), n.as_ptr(), 0) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("cannot remove {}: {e}", self.path.join(name).display()));
            }
        }
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        let (f, t) = (cstr(from.as_bytes())?, cstr(to.as_bytes())?);
        if unsafe { libc::renameat(self.raw(), f.as_ptr(), self.raw(), t.as_ptr()) } != 0 {
            return Err(last_err(&format!("cannot rename {from} to {to} in {}", self.path.display())));
        }
        Ok(())
    }

    fn sync(&self) -> Result<(), String> {
        if unsafe { libc::fsync(self.raw()) } != 0 {
            return Err(last_err("fsync directory"));
        }
        Ok(())
    }

    /// Read a regular file in this directory without following a symlink.
    fn read(&self, name: &str) -> Result<(Vec<u8>, libc::stat), String> {
        use std::io::Read;
        let n = cstr(name.as_bytes())?;
        let fd = unsafe { libc::openat(self.raw(), n.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK) };
        if fd < 0 {
            return Err(last_err(&format!("cannot open {}", self.path.join(name).display())));
        }
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        let st = fstat(file.as_raw_fd())?;
        if st.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(format!("{} is not a regular file", self.path.join(name).display()));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|e| format!("read {name}: {e}"))?;
        Ok((bytes, st))
    }

    /// Create `tmp` exclusively (never through a symlink), write `bytes`,
    /// fsync and set `mode`. On any failure `tmp` is removed.
    fn write_new(&self, tmp: &str, bytes: &[u8], mode: u32) -> Result<(), String> {
        self.unlink_if_present(tmp)?;
        let t = cstr(tmp.as_bytes())?;
        let fd = unsafe {
            libc::openat(
                self.raw(),
                t.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o700 as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(last_err(&format!("cannot create {}", self.path.join(tmp).display())));
        }
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        let written = file
            .write_all(bytes)
            .map_err(|e| format!("write: {e}"))
            .and_then(|_| if unsafe { libc::fsync(file.as_raw_fd()) } == 0 { Ok(()) } else { Err(last_err("fsync")) })
            .and_then(|_| if unsafe { libc::fchmod(file.as_raw_fd(), mode as libc::mode_t) } == 0 { Ok(()) } else { Err(last_err("fchmod")) });
        drop(file);
        if written.is_err() {
            let _ = self.unlink_if_present(tmp);
        }
        written
    }

    /// A hard link `to` for `from` (a file or a symlink itself). Never
    /// replaces anything: fails if `to` exists.
    fn link_no_replace(&self, from: &str, to: &str) -> Result<(), std::io::Error> {
        let (f, t) = (cstr(from.as_bytes()).map_err(std::io::Error::other)?, cstr(to.as_bytes()).map_err(std::io::Error::other)?);
        if unsafe { libc::linkat(self.raw(), f.as_ptr(), self.raw(), t.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// The bytes now installed at `name`: the file itself, or for a symlink
    /// the file it reaches. A link is followed only to a regular file that
    /// anyone may read and that is an ELF binary, so root never copies a
    /// private file it was pointed at.
    fn current_bytes(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        use std::io::Read;
        let Some(st) = self.lstat(name)? else { return Ok(None) };
        match st.st_mode & libc::S_IFMT {
            libc::S_IFREG => Ok(Some(self.read(name)?.0)),
            libc::S_IFLNK => {
                let shown = self.path.join(name);
                let n = cstr(name.as_bytes())?;
                let fd = unsafe { libc::openat(self.raw(), n.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK) };
                if fd < 0 {
                    return Err(last_err(&format!("cannot read the binary {} links to", shown.display())));
                }
                let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
                let st = fstat(file.as_raw_fd())?;
                if st.st_mode & libc::S_IFMT != libc::S_IFREG || st.st_mode & 0o004 == 0 {
                    return Err(format!("{} links to something that is not a world-readable regular file; refusing to copy it", shown.display()));
                }
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).map_err(|e| format!("read {}: {e}", shown.display()))?;
                if !bytes.starts_with(b"\x7fELF") {
                    return Err(format!("{} links to a file that is not a binary; refusing to keep it", shown.display()));
                }
                Ok(Some(bytes))
            }
            _ => Err(format!("{} is not a file or a symlink", self.path.join(name).display())),
        }
    }

    /// Keep the binary now at `name` as `name.prev-<sha12>`, a copy named by
    /// its own hash that is never overwritten: a second install keeps the
    /// first one's previous binary. Returns the name kept.
    fn keep_previous(&self, name: &str, old: &[u8]) -> Result<String, String> {
        let old_hash = doctor::sha256_hex(old);
        let prev = format!("{name}.prev-{}", &old_hash[..12]);
        if self.lstat(&prev)?.is_some() {
            let (kept, _) = self.read(&prev)?;
            if doctor::sha256_hex(&kept) != old_hash {
                return Err(format!("{} exists and is not the previous binary; refusing to overwrite it", self.path.join(&prev).display()));
            }
            return Ok(prev);
        }
        let is_file = self.lstat(name)?.is_some_and(|st| st.st_mode & libc::S_IFMT == libc::S_IFREG);
        let tmp = format!(".{name}-prev-{}", std::process::id());
        if is_file {
            // Same inode, so the bytes are exactly the old binary.
            self.unlink_if_present(&tmp)?;
            self.link_no_replace(name, &tmp).map_err(|e| format!("cannot keep the previous binary: {e}"))?;
        } else {
            self.write_new(&tmp, old, 0o755)?;
        }
        let kept = self.link_no_replace(&tmp, &prev);
        let _ = self.unlink_if_present(&tmp);
        kept.map_err(|e| format!("cannot keep the previous binary as {prev}: {e}"))?;
        Ok(prev)
    }

    /// Write `bytes` as `name` (mode 0755): exclusive temporary file, fsync,
    /// atomic rename, fsync the directory, then read it back and compare
    /// hashes. Does nothing when `name` already is this binary. With
    /// `keep_prev`, the binary already at `name` (or, for a symlink, the
    /// binary it reaches) is kept as `name.prev-<sha12>`, never overwritten.
    /// If the result does not read back right, the old `name` is put back.
    /// No temporary name outlives the call.
    pub(crate) fn install(&self, name: &str, bytes: &[u8], sha256: &str, keep_prev: bool) -> Result<Installed, String> {
        let old = self.current_bytes(name);
        if let Ok(Some(old)) = &old {
            let st = self.lstat(name)?;
            let in_place = st.is_some_and(|st| st.st_mode & libc::S_IFMT == libc::S_IFREG && st.st_mode & 0o7777 == 0o755 && st.st_uid == euid());
            if in_place && doctor::sha256_hex(old) == sha256 {
                return Ok(Installed { already: true, prev: None });
            }
        }
        let prev = match (keep_prev, old) {
            (true, Ok(Some(old))) => Some(self.keep_previous(name, &old)?),
            (true, Err(e)) => return Err(format!("cannot keep the previous binary: {e}")),
            _ => None,
        };
        let pid = std::process::id();
        let tmp = format!(".{name}-new-{pid}");
        let undo = format!(".{name}-old-{pid}");
        self.write_new(&tmp, bytes, 0o755)?;
        // Hold the old entry under a temporary name until the new one reads
        // back right, so a bad install can be undone.
        self.unlink_if_present(&undo)?;
        let had_old = match self.link_no_replace(name, &undo) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                let _ = self.unlink_if_present(&tmp);
                return Err(format!("cannot hold the old binary: {e}"));
            }
        };
        if let Err(e) = self.rename(&tmp, name) {
            let _ = self.unlink_if_present(&tmp);
            let _ = self.unlink_if_present(&undo);
            return Err(e);
        }
        let checked = self.sync().and_then(|()| {
            let (back, st) = self.read(name)?;
            let got = doctor::sha256_hex(&back);
            if got != sha256 {
                return Err(format!("installed {} but read back sha256 {got}, expected {sha256}", self.path.join(name).display()));
            }
            if st.st_mode & 0o7777 != 0o755 || st.st_uid != euid() {
                return Err(format!("{} has unexpected mode {:o} or owner {}", self.path.join(name).display(), st.st_mode & 0o7777, st.st_uid));
            }
            Ok(())
        });
        if let Err(e) = checked {
            let restored = if had_old { self.rename(&undo, name).and_then(|()| self.sync()).is_ok() } else { self.unlink_if_present(name).is_ok() };
            let _ = self.unlink_if_present(&undo);
            return Err(if restored { format!("{e}; the previous {name} was put back") } else { format!("{e}; could not put the previous {name} back") });
        }
        self.unlink_if_present(&undo)?;
        Ok(Installed { already: false, prev })
    }

    /// Make `name` a symlink to `target`, atomically replacing whatever is
    /// there. Returns false when it already was that link.
    pub(crate) fn link(&self, name: &str, target: &Path) -> Result<bool, String> {
        if let Some(st) = self.lstat(name)? {
            if st.st_mode & libc::S_IFMT == libc::S_IFLNK && self.readlink(name)? == target {
                return Ok(false);
            }
            if st.st_mode & libc::S_IFMT == libc::S_IFDIR {
                return Err(format!("{} is a directory", self.path.join(name).display()));
            }
        }
        let tmp = format!(".{name}-link-{}", std::process::id());
        self.unlink_if_present(&tmp)?;
        let (tgt, t) = (cstr(target.as_os_str().as_bytes())?, cstr(tmp.as_bytes())?);
        if unsafe { libc::symlinkat(tgt.as_ptr(), self.raw(), t.as_ptr()) } != 0 {
            return Err(last_err(&format!("cannot create a link in {}", self.path.display())));
        }
        if let Err(e) = self.rename(&tmp, name) {
            let _ = self.unlink_if_present(&tmp);
            return Err(e);
        }
        self.sync()?;
        if self.readlink(name)? != target {
            return Err(format!("{} did not become a link to {}", self.path.join(name).display(), target.display()));
        }
        Ok(true)
    }

    fn readlink(&self, name: &str) -> Result<PathBuf, String> {
        let n = cstr(name.as_bytes())?;
        let mut buf = vec![0u8; 4096];
        let len = unsafe { libc::readlinkat(self.raw(), n.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if len < 0 {
            return Err(last_err(&format!("readlink {name}")));
        }
        buf.truncate(len as usize);
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(&buf)))
    }
}

fn check_ancestor(dir: &Path, st: &libc::stat, owner: u32) -> Result<(), String> {
    if st.st_uid != 0 && st.st_uid != owner {
        return Err(format!("{} is owned by uid {}; refusing a path another user controls", dir.display(), st.st_uid));
    }
    let sticky = st.st_mode & libc::S_ISVTX != 0;
    if st.st_mode & 0o022 != 0 && (owner == 0 || !sticky) {
        return Err(format!("{} is writable by group or others (mode {:o}); refusing", dir.display(), st.st_mode & 0o7777));
    }
    Ok(())
}

// ------------------------------------------------------------------ units

/// A drop-in that points a unit's summonr `Exec*=` lines at the canonical
/// path. Returns (drop-in directory, file name, content lines).
pub(crate) fn unit_drop_in(unit_file: &Path, canonical: &Path) -> Option<(PathBuf, String, Vec<String>)> {
    let text = std::fs::read_to_string(unit_file).ok()?;
    let unit_name = match unit_file.parent().and_then(Path::file_name).and_then(|n| n.to_str()) {
        Some(dir) if dir.ends_with(".service.d") => dir.trim_end_matches(".d").to_string(),
        _ => unit_file.file_name()?.to_str()?.to_string(),
    };
    // Per key: its lines (after any reset) and whether one was rewritten.
    let mut by_key: Vec<(String, Vec<String>, bool)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        if !doctor::EXEC_KEYS.contains(&key) {
            continue;
        }
        let entry = match by_key.iter_mut().find(|(k, _, _)| k == key) {
            Some(e) => e,
            None => {
                by_key.push((key.to_string(), Vec::new(), false));
                by_key.last_mut().unwrap()
            }
        };
        if value.trim().is_empty() {
            entry.1.clear();
            entry.2 = false;
            continue;
        }
        let prefix_len = value.len() - value.trim_start_matches(['-', '@', ':', '+', '!']).len();
        let (prefix, rest) = value.split_at(prefix_len);
        let rest = rest.trim_start();
        let (program, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if Path::new(program).file_name().is_some_and(|n| n == "summonr") && Path::new(program) != canonical {
            entry.2 = true;
            let args = if args.is_empty() { String::new() } else { format!(" {args}") };
            entry.1.push(format!("{prefix}{}{args}", canonical.display()));
        } else {
            entry.1.push(value.to_string());
        }
    }
    if !by_key.iter().any(|(_, _, changed)| *changed) {
        return None;
    }
    let mut lines = vec!["[Service]".to_string()];
    for (key, values, _) in by_key.into_iter().filter(|(_, _, changed)| *changed) {
        lines.push(format!("{key}="));
        lines.extend(values.into_iter().map(|v| format!("{key}={v}")));
    }
    let dir = unit_file.parent()?;
    let dir = if dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".service.d")) {
        dir.to_path_buf()
    } else {
        dir.join(format!("{unit_name}.d"))
    };
    Some((dir, "zz-summonr-binary.conf".into(), lines))
}

fn drop_in_commands(site: &Site, canonical: &Path) -> Vec<String> {
    let Some((dir, file, lines)) = unit_drop_in(&site.source, canonical) else { return Vec::new() };
    let system = site.kind == "unit";
    let sudo = if system { "sudo " } else { "" };
    let quoted: Vec<String> = lines.iter().map(|l| shq(l)).collect();
    vec![
        format!("{sudo}install -d -m 0755 {}", shq_path(&dir)),
        format!(
            "printf '%s\\n' {} | {sudo}tee {} >/dev/null",
            quoted.join(" "),
            shq_path(&dir.join(file))
        ),
        if system { "sudo systemctl daemon-reload".into() } else { "systemctl --user daemon-reload".into() },
    ]
}

/// Units that start summonr from anywhere but the canonical path. A system
/// unit must name the canonical path itself, never a link another user
/// could repoint; a user unit only has to resolve to it.
fn units_to_fix(report: &Report) -> Vec<&Site> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for s in &report.sites {
        let fix = match s.kind {
            "unit" => s.path.as_deref() != Some(report.canonical.as_path()),
            "user-unit" => s.resolved != report.canonical_real,
            _ => false,
        };
        if fix && !seen.contains(&&s.source) {
            seen.push(&s.source);
            out.push(s);
        }
    }
    out
}

/// Copies `self-install` must not replace with a link: cargo build output
/// (the next build rewrites it), and anything that is not a summonr binary,
/// such as a wrapper script named `summonr`.
fn leave_alone(link: &Path, parent: &Path) -> Option<String> {
    if parent.parent().is_some_and(|target| target.join("CACHEDIR.TAG").is_file()) {
        return Some("it is build output in a cargo target directory".into());
    }
    let meta = std::fs::symlink_metadata(link).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    if !meta.file_type().is_file() {
        return Some("it is not a regular file".into());
    }
    let mut magic = [0u8; 4];
    let is_elf = std::fs::File::open(link)
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic))
        .is_ok_and(|()| magic == *b"\x7fELF");
    (!is_elf).then(|| "it is not a binary (a wrapper script?); point it at the canonical path yourself".into())
}

// ------------------------------------------------------------- the steps

/// The root step as one fail-closed command line. Root never opens the
/// build by path: the user's shell opens it and root's `install` reads it
/// from standard input, into a root-only file (`0600`). The external
/// `sha256sum -c` is the gate (the `--sha256` the binary checks itself is
/// only a cross-check); only after it passes is the file made executable
/// and run. Any failure removes the staged file.
fn root_command(exe: &Path, bin_dir: &Path, hash: &str, op: &Op) -> String {
    let staged = shq_path(&bin_dir.join(STAGED));
    let mut run = format!("sudo {staged} self-install --system --sha256 {hash} --bin-dir {}", shq_path(bin_dir));
    for (on, flag) in [(op.dev, " --dev"), (op.allow_downgrade, " --allow-downgrade"), (op.force_unknown_schema, " --force-unknown-schema")] {
        if on {
            run.push_str(flag);
        }
    }
    format!(
        "sudo install -m 0600 -o root -g root -T /dev/stdin {staged} < {} && echo {} | sudo sha256sum -c - && sudo chmod 0755 {staged} && {run} || {{ sudo rm -f {staged}; false; }}",
        shq_path(exe),
        shq(&format!("{hash}  {}", bin_dir.join(STAGED).display())),
    )
}

fn read_self() -> Result<(PathBuf, Vec<u8>, String), RpcErr> {
    let path = std::fs::read_link("/proc/self/exe").map_err(|e| RpcErr::new("failed", 11, format!("cannot find this binary: {e}")))?;
    // Read through /proc/self/exe: the file this process runs, even if the
    // path was replaced since it started.
    let bytes = std::fs::read("/proc/self/exe").map_err(|e| RpcErr::new("failed", 11, format!("cannot read this binary: {e}")))?;
    let hash = doctor::sha256_hex(&bytes);
    Ok((path, bytes, hash))
}

fn binary_json(path: &Path, hash: &str) -> Value {
    json!({"path": path, "sha256": hash, "build": build_info::label(), "schema": summonr_core::core::SCHEMA_VERSION})
}

pub(crate) fn self_install_command(op: &Op, paths: &Paths) -> i32 {
    let res = if euid() == 0 { root_step(op, paths) } else { user_step(op, paths) };
    let drifted = res.as_ref().is_ok_and(|d| d["drifted"] == true);
    let code = crate::finish(res, op.json, print_result);
    if code == 0 && drifted { 12 } else { code }
}

fn print_result(d: &Value) {
    let t = |v: &Value| sanitize_terminal_strict(v.as_str().unwrap_or("")).clone();
    println!("binary     {} ({}, sha256 {})", t(&d["binary"]["path"]), t(&d["binary"]["build"]), t(&d["binary"]["sha256"]));
    println!("canonical  {}", t(&d["canonical"]["path"]));
    for f in d["source"].as_array().into_iter().flatten() {
        println!("source     {}", t(f));
    }
    for s in d["steps"].as_array().into_iter().flatten() {
        println!("✓ {}", t(s));
    }
    if let Some(cmds) = d["root_commands"].as_array().filter(|c| !c.is_empty()) {
        println!();
        println!("{}", t(&d["root_note"]));
        for c in cmds {
            println!("  {}", t(c));
        }
    }
    if let Some(cmds) = d["unit_commands"].as_array().filter(|c| !c.is_empty()) {
        println!();
        println!("Point these systemd units at {} (then restart them in the upgrade order):", t(&d["canonical"]["path"]));
        for c in cmds {
            println!("  {}", t(c));
        }
    }
    for n in d["notes"].as_array().into_iter().flatten() {
        println!("· {}", t(n));
    }
    if let Some(next) = d["next"].as_str() {
        println!();
        println!("next: {}", sanitize_terminal_strict(next));
    }
}

fn user_step(op: &Op, paths: &Paths) -> Result<Value, RpcErr> {
    if op.system {
        return Err(refuse("`--system` is the root step; run the command `summonr self-install` prints, with sudo"));
    }
    if op.sha256.is_some() {
        return Err(refuse("`--sha256` belongs to the root step (`--system`)"));
    }
    let env = Env::from_process(op.bin_dir.as_deref())?;
    let canonical = env.canonical.clone();
    let bin_dir = canonical.parent().expect("canonical has a parent").to_path_buf();
    let (exe, bytes, hash) = read_self()?;
    let before = doctor::scan(&env);
    let user_dir = SafeDir::open(&bin_dir, euid());
    let expected_uid = if user_dir.is_ok() { euid() } else { 0 };
    let canonical_current = before.canonical_binary().and_then(|b| b.sha256.as_deref()) == Some(hash.as_str())
        && std::fs::symlink_metadata(&canonical).is_ok_and(|m| {
            use std::os::unix::fs::MetadataExt;
            m.file_type().is_file() && m.mode() & 0o7777 == 0o755 && m.uid() == expected_uid
        });

    // 1. What is being installed.
    let build = Build::this();
    let source = if canonical_current && !op.dev {
        if !build.release {
            return Err(refuse(format!("the canonical binary is a dev build ({}); pass `--dev` to link to it anyway", build.dev_reason)));
        }
        vec!["the canonical binary is already this release build; linking only".to_string()]
    } else {
        let repo = op.demo_repo.as_deref().map(PathBuf::from).unwrap_or_else(|| PathBuf::from(build_info::SOURCE_DIR));
        check_source(&repo, &build, op.dev)?
    };

    // 2. Never install a binary older than the one installed, or than a
    // database it would serve. A database this user cannot read is checked
    // again by the root step, when there is one.
    let mut notes = Vec::new();
    let mut needs_root = false;
    if !canonical_current {
        notes.extend(check_downgrade(before.canonical_binary().and_then(|b| b.build.as_ref()), build_info::VERSION, op.allow_downgrade)?);
        if !bin_dir.is_dir() {
            return Err(refuse(format!("{} does not exist; create it first (owner-only writable)", bin_dir.display())));
        }
        if let Err(why) = &user_dir {
            // Only offer a privileged stage-and-exec command when the
            // destination and every parent are root-owned and not group- or
            // world-writable. Refuse every other destination.
            if let Err(root_why) = SafeDir::open(&bin_dir, 0) {
                return Err(refuse(format!(
                    "unsafe install directory {}: {root_why} (and not this user's to write: {why})",
                    bin_dir.display()
                )));
            }
            needs_root = true;
        }
    }
    let unknown = if op.force_unknown_schema {
        Unknown::Forced
    } else if canonical_current {
        Unknown::LinkOnly
    } else if needs_root {
        Unknown::RootChecks
    } else {
        Unknown::Refuse
    };
    let databases = check_databases(&known_databases(paths, &before), summonr_core::core::SCHEMA_VERSION, &build_info::label(), unknown)?;

    let mut steps = Vec::new();
    let mut root_commands = Vec::new();
    let would = if op.dry_run { "would " } else { "" };

    // 3. The canonical binary.
    let mut pending_root = false;
    if canonical_current {
        steps.push(format!("{} already holds this binary", canonical.display()));
    } else {
        match user_dir {
            Ok(dir) => {
                let kept = if op.dry_run { None } else { dir.install("summonr", &bytes, &hash, true).map_err(|e| RpcErr::new("failed", 11, e))?.prev };
                steps.push(format!("{would}install {} (sha256 {})", canonical.display(), &hash[..12]));
                if let Some(prev) = kept {
                    steps.push(format!("kept the previous binary as {}", bin_dir.join(prev).display()));
                }
            }
            Err(why) => {
                pending_root = true;
                notes.push(format!("{} is not this user's to write ({why})", bin_dir.display()));
                root_commands.push(root_command(&exe, &bin_dir, &hash, op));
            }
        }
    }

    // 4. Links and units, only once the canonical binary is this one, so no
    // copy is ever pointed at an older binary than it was.
    let mut unit_commands = Vec::new();
    if !pending_root {
        let canonical_real = std::fs::canonicalize(&canonical).unwrap_or_else(|_| canonical.clone());
        let mut candidates: Vec<PathBuf> = Vec::new();
        for s in before.sites.iter().filter(|s| matches!(s.kind, "path" | "mcp")) {
            if let Some(p) = &s.path {
                candidates.push(p.clone());
            }
        }
        if let Some(home) = &env.home {
            for rel in [".local/bin/summonr", ".cargo/bin/summonr"] {
                let p = home.join(rel);
                if std::fs::symlink_metadata(&p).is_ok() {
                    candidates.push(p);
                }
            }
        }
        candidates.sort();
        candidates.dedup();
        for link in candidates {
            if link == canonical {
                continue;
            }
            let already = std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink())
                && std::fs::read_link(&link).ok().as_deref() == Some(canonical.as_path());
            if already {
                continue;
            }
            let (Some(parent), Some(name)) = (link.parent(), link.file_name().and_then(|n| n.to_str())) else { continue };
            let parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
            if std::fs::canonicalize(&link).ok() == Some(canonical_real.clone())
                && !std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_file())
            {
                // A link (perhaps relative, or via another link) that already
                // reaches the canonical binary.
                continue;
            }
            if let Some(why) = leave_alone(&link, &parent) {
                notes.push(format!("left {} alone: {why}", link.display()));
                continue;
            }
            match SafeDir::open(&parent, euid()) {
                Ok(dir) => {
                    if !op.dry_run {
                        dir.link(name, &canonical).map_err(|e| RpcErr::new("failed", 11, e))?;
                    }
                    steps.push(format!("{would}link {} -> {}", link.display(), canonical.display()));
                }
                Err(why) => {
                    if SafeDir::open(&parent, 0).is_ok() {
                        root_commands.push(format!("sudo ln -sfn -- {} {}", shq_path(&canonical), shq_path(&link)));
                    } else {
                        notes.push(format!("cannot link {}: {why}; point whatever uses it at {}", link.display(), canonical.display()));
                    }
                }
            }
        }
        for s in units_to_fix(&before) {
            unit_commands.extend(drop_in_commands(s, &canonical));
        }
    }

    let after = if op.dry_run || pending_root { before } else { doctor::scan(&env) };
    let drifted = !pending_root && !after.problems.is_empty() && unit_commands.is_empty() && root_commands.is_empty();
    let next = if pending_root {
        Some("run the root command above, then run this same `summonr self-install` again to link the other copies".to_string())
    } else if !root_commands.is_empty() || !unit_commands.is_empty() {
        Some("run the commands above, then `summonr doctor` to confirm one binary everywhere".to_string())
    } else if !after.problems.is_empty() {
        Some("`summonr doctor` lists what still differs".to_string())
    } else {
        None
    };
    Ok(json!({
        "binary": binary_json(&exe, &hash),
        "canonical": {"path": canonical, "current": canonical_current},
        "source": source,
        "databases": databases,
        "dry_run": op.dry_run,
        "steps": steps,
        "root_note": "Run this one command (it stops at the first failure and removes the staged file; if cancelled with Ctrl-C, remove the staged file with `sudo rm -f`). Root reads the build only through your shell's redirect, never by path; `sha256sum -c` is the gate that stops a swapped file, before root runs it:",
        "root_commands": root_commands,
        "unit_commands": unit_commands,
        "notes": notes,
        "pending_root": pending_root,
        "doctor": doctor::report_json(&after),
        "drifted": drifted,
        "next": next,
    }))
}

fn root_step(op: &Op, paths: &Paths) -> Result<Value, RpcErr> {
    if !op.system {
        return Err(refuse(
            "running as root: only the root step runs here (`--system --sha256 HEX`, printed by `summonr self-install` run as your user); this never builds, runs git or links as root",
        ));
    }
    let expected = op.sha256.as_deref().ok_or_else(|| refuse("`--system` needs `--sha256 HEX`, the hash `summonr self-install` printed"))?;
    if expected.len() != 64 || !expected.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(refuse("`--sha256` must be 64 lowercase hex digits"));
    }
    let (exe, bytes, hash) = read_self()?;
    if hash != expected {
        return Err(refuse(format!("this binary's sha256 is {hash}, not {expected}; refusing to install it")));
    }
    let build = Build::this();
    if op.dev && build.release {
        return Err(refuse("this is a release build; install it without `--dev`"));
    }
    if !op.dev && !build.release {
        return Err(refuse(format!("this is a dev build ({}); refusing without `--dev`", build.dev_reason)));
    }
    let env = Env::from_process(op.bin_dir.as_deref())?;
    let canonical = env.canonical.clone();
    let bin_dir = canonical.parent().expect("canonical has a parent").to_path_buf();
    let report = doctor::scan(&env);
    let dir = SafeDir::open(&bin_dir, 0).map_err(|e| refuse(format!("unsafe install directory: {e}")))?;
    let mut steps = Vec::new();
    let mut notes = Vec::new();
    let would = if op.dry_run { "would " } else { "" };
    let current = report.canonical_binary().and_then(|b| b.sha256.as_deref()) == Some(hash.as_str())
        && std::fs::symlink_metadata(&canonical).is_ok_and(|m| {
            use std::os::unix::fs::MetadataExt;
            m.file_type().is_file() && m.mode() & 0o7777 == 0o755 && m.uid() == euid()
        });
    let unknown = if op.force_unknown_schema { Unknown::Forced } else { Unknown::Refuse };
    let databases = check_databases(&known_databases(paths, &report), summonr_core::core::SCHEMA_VERSION, &build_info::label(), unknown)?;
    if current {
        // A re-run: change nothing, so the kept previous binary stays the one
        // from before the first run.
        steps.push(format!("{} already holds this binary (sha256 {}); nothing to install", canonical.display(), &hash[..12]));
    } else {
        notes.extend(check_downgrade(report.canonical_binary().and_then(|b| b.build.as_ref()), build_info::VERSION, op.allow_downgrade)?);
        let kept = if op.dry_run { None } else { dir.install("summonr", &bytes, &hash, true).map_err(|e| RpcErr::new("failed", 11, e))?.prev };
        steps.push(format!("{would}install {} (sha256 {})", canonical.display(), &hash[..12]));
        if let Some(prev) = kept {
            steps.push(format!("kept the previous binary as {}", bin_dir.join(prev).display()));
        }
    }
    if exe.parent() == Some(bin_dir.as_path()) && exe.file_name().is_some_and(|n| n == STAGED) && !op.dry_run {
        dir.unlink_if_present(STAGED).map_err(|e| RpcErr::new("failed", 11, e))?;
        steps.push(format!("removed {}", exe.display()));
    }
    let unit_commands: Vec<String> = units_to_fix(&report).into_iter().flat_map(|s| drop_in_commands(s, &canonical)).collect();
    Ok(json!({
        "binary": binary_json(&exe, &hash),
        "canonical": {"path": canonical, "current": !op.dry_run},
        "source": ["root step: hash checked; no git, no build"],
        "databases": databases,
        "dry_run": op.dry_run,
        "steps": steps,
        "root_commands": [],
        "unit_commands": unit_commands,
        "notes": notes,
        "pending_root": false,
        "drifted": false,
        "next": "as your user, run `summonr self-install` again (from the same build) to link the other copies",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::doctor::tests::Fixture;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A checkout whose HEAD is tagged v0.6.0 and is origin/master.
    fn release_repo(fx: &Fixture) -> (PathBuf, Build) {
        let repo = fx.dir("repo");
        run(&repo, &["init", "-q", "-b", "master"]);
        std::fs::write(repo.join("Cargo.toml"), "x").unwrap();
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-q", "-m", "one"]);
        run(&repo, &["tag", "v0.6.0"]);
        run(&repo, &["update-ref", "refs/remotes/origin/master", "HEAD"]);
        let sha = run(&repo, &["rev-parse", "HEAD"]);
        (repo, Build { sha, version: "0.6.0".into(), release: true, dev_reason: String::new() })
    }

    #[test]
    fn a_clean_tagged_master_commit_is_accepted() {
        let fx = Fixture::new("src-ok");
        let (repo, build) = release_repo(&fx);
        let facts = check_source(&repo, &build, false).unwrap();
        assert!(facts[0].contains("v0.6.0"), "{facts:?}");
    }

    #[test]
    fn a_dirty_tree_is_refused() {
        let fx = Fixture::new("src-dirty");
        let (repo, build) = release_repo(&fx);
        std::fs::write(repo.join("Cargo.toml"), "changed").unwrap();
        let err = check_source(&repo, &build, false).unwrap_err();
        assert_eq!(err.exit, 2);
        assert!(err.message.contains("dirty tree") && err.message.contains("Cargo.toml"), "{}", err.message);
        // An untracked file is dirty too.
        run(&repo, &["checkout", "-q", "--", "Cargo.toml"]);
        std::fs::write(repo.join("stray.rs"), "x").unwrap();
        let err = check_source(&repo, &build, false).unwrap_err();
        assert!(err.message.contains("stray.rs"), "{}", err.message);
    }

    #[test]
    fn skip_worktree_and_assume_unchanged_edits_are_dirty() {
        let fx = Fixture::new("src-hidden");
        let (repo, build) = release_repo(&fx);
        for flag in ["--skip-worktree", "--assume-unchanged"] {
            run(&repo, &["update-index", flag, "Cargo.toml"]);
            std::fs::write(repo.join("Cargo.toml"), "summonr-EVIL").unwrap();
            assert_eq!(run(&repo, &["status", "--porcelain"]), "", "git status hides the edit ({flag})");
            let err = check_source(&repo, &build, false).unwrap_err();
            assert!(err.message.contains("dirty tree") && err.message.contains("Cargo.toml"), "{flag}: {}", err.message);
            run(&repo, &["update-index", &flag.replace("--", "--no-"), "Cargo.toml"]);
            run(&repo, &["checkout", "-q", "--", "Cargo.toml"]);
        }
        assert!(check_source(&repo, &build, false).is_ok());
    }

    #[test]
    fn git_runs_without_any_inherited_git_variable() {
        // A uniquely named variable, so no other test's git calls change.
        unsafe { std::env::set_var("GIT_SUMMONR_TEST_PROBE", "1") };
        let cmd = crate::build_git::command(Path::new("/"));
        let envs: Vec<_> = cmd.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.is_some())).collect();
        unsafe { std::env::remove_var("GIT_SUMMONR_TEST_PROBE") };
        assert!(envs.contains(&("GIT_SUMMONR_TEST_PROBE".to_string(), false)), "removed: {envs:?}");
        for (key, set) in &envs {
            assert!(!set || key == "GIT_OPTIONAL_LOCKS" || key == "GIT_NO_REPLACE_OBJECTS", "{key} set");
        }
        assert_eq!(crate::build_git::hidden_changes("H a\nS b\nh c\ns d\nM e\n"), ["b", "c", "d"]);
    }

    #[test]
    fn a_commit_off_master_is_refused() {
        let fx = Fixture::new("src-branch");
        let (repo, _) = release_repo(&fx);
        run(&repo, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(repo.join("Cargo.toml"), "feature").unwrap();
        run(&repo, &["commit", "-q", "-am", "two"]);
        run(&repo, &["tag", "-f", "v0.6.0"]);
        let sha = run(&repo, &["rev-parse", "HEAD"]);
        let build = Build { sha, version: "0.6.0".into(), release: true, dev_reason: String::new() };
        let err = check_source(&repo, &build, false).unwrap_err();
        assert!(err.message.contains("not on origin/master"), "{}", err.message);
    }

    #[test]
    fn untagged_mismatched_and_dev_builds_are_refused_without_dev() {
        let fx = Fixture::new("src-misc");
        let (repo, build) = release_repo(&fx);
        let untagged = Build { version: "0.6.1".into(), ..build.clone() };
        assert!(check_source(&repo, &untagged, false).unwrap_err().message.contains("not tagged v0.6.1"));
        let other = Build { sha: "f".repeat(40), ..build.clone() };
        assert!(check_source(&repo, &other, false).unwrap_err().message.contains("rebuild"));
        let dev = Build { release: false, dev_reason: "dirty tree".into(), ..build.clone() };
        assert!(check_source(&repo, &dev, false).unwrap_err().message.contains("marked dev"));
        // `--dev` accepts a dev build and refuses a release build.
        assert!(check_source(&repo, &dev, true).unwrap()[0].contains("dev build"));
        assert!(check_source(&repo, &build, true).is_err());
        let not_git = fx.dir("plain");
        assert!(check_source(&not_git, &build, false).unwrap_err().message.contains("not a git checkout"));
    }

    fn header_db(path: &Path, version: i32) {
        let mut page = vec![0u8; 100];
        page[..16].copy_from_slice(b"SQLite format 3\0");
        page[60..64].copy_from_slice(&version.to_be_bytes());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, page).unwrap();
    }

    #[test]
    fn a_database_newer_than_the_binary_refuses_the_install() {
        let fx = Fixture::new("downgrade");
        let older = fx.root.join("a/state/summonr.db");
        let newer = fx.root.join("b/state/summonr.db");
        header_db(&older, 20);
        header_db(&newer, 22);
        let dbs = vec![("user".to_string(), older.clone()), ("witness".to_string(), newer.clone()), ("none".into(), fx.root.join("c/summonr.db"))];
        let err = check_databases(&dbs, 21, "0.6.0+abc", Unknown::Refuse).unwrap_err();
        assert_eq!(err.exit, 5);
        assert!(err.message.contains("refusing to downgrade") && err.message.contains("schema 22") && err.message.contains("0.6.0+abc"), "{}", err.message);
        let ok = check_databases(&dbs[..1], 21, "x", Unknown::Refuse).unwrap();
        assert_eq!(ok[0]["migrates"], true);
    }

    #[test]
    fn a_database_whose_schema_cannot_be_read_refuses_the_install() {
        let fx = Fixture::new("unknown-schema");
        let db = fx.root.join("a/state/summonr.db");
        header_db(&db, 20);
        // A WAL that is not one: the schema is unknown.
        std::fs::write(format!("{}-wal", db.display()), b"garbage garbage garbage garbage garbage").unwrap();
        let dbs = vec![("witness".to_string(), db)];
        let err = check_databases(&dbs, 21, "x", Unknown::Refuse).unwrap_err();
        assert_eq!(err.exit, 5);
        assert!(err.message.contains("cannot tell the schema") && err.message.contains("--force-unknown-schema"), "{}", err.message);
        let noted = check_databases(&dbs, 21, "x", Unknown::RootChecks).unwrap();
        assert_eq!(noted[0]["checked_by"], "the root step");
        let forced = check_databases(&dbs, 21, "x", Unknown::Forced).unwrap();
        assert_eq!(forced[0]["forced"], true);
    }

    #[test]
    fn an_older_version_never_replaces_a_newer_installed_binary() {
        let installed = |v: &str| build_info::Embedded { version: v.into(), sha: "a".repeat(40), channel: "release".into(), dirty: false };
        let err = check_downgrade(Some(&installed("0.6.1")), "0.6.0", false).unwrap_err();
        assert_eq!(err.exit, 5);
        assert!(err.message.contains("refusing to downgrade") && err.message.contains("--allow-downgrade"), "{}", err.message);
        // Numeric, not text: 0.10.0 is newer than 0.9.0.
        assert!(check_downgrade(Some(&installed("0.10.0")), "0.9.0", false).is_err());
        assert_eq!(check_downgrade(Some(&installed("0.9.0")), "0.10.0", false).unwrap(), None);
        assert_eq!(check_downgrade(Some(&installed("0.6.0")), "0.6.0", false).unwrap(), None);
        assert!(check_downgrade(Some(&installed("0.6.1")), "0.6.0", true).unwrap().unwrap().contains("downgrading"));
        // No marker: older than 0.6.0, where the marker was introduced.
        assert_eq!(check_downgrade(None, "0.6.0", false).unwrap(), None);
    }

    #[test]
    fn the_root_command_is_one_fail_closed_line_that_never_opens_the_build_as_root() {
        let op = crate::grammar::parse(&["self-install".to_string()]).unwrap();
        let cmd = root_command(Path::new("/home/a b/summonr"), Path::new("/usr/local/bin"), &"c".repeat(64), &op);
        let staged = "/usr/local/bin/.summonr-staged";
        let expected = format!(
            "sudo install -m 0600 -o root -g root -T /dev/stdin {staged} < '/home/a b/summonr' && echo '{h}  {staged}' | sudo sha256sum -c - && sudo chmod 0755 {staged} && sudo {staged} self-install --system --sha256 {h} --bin-dir /usr/local/bin || {{ sudo rm -f {staged}; false; }}",
            h = "c".repeat(64)
        );
        assert_eq!(cmd, expected);
        // Run it with stand-ins for sudo, install, sha256sum and chmod: a
        // failed hash check stops before chmod and the run, and removes the
        // staged file.
        let fx = Fixture::new("rootcmd");
        let bin = fx.dir("fake");
        let log = fx.root.join("log");
        for (name, body) in [
            ("sudo", "\"$@\""),
            ("install", "echo install >> \"$LOG\"; cat > \"${9}\""),
            ("sha256sum", "echo sha256sum >> \"$LOG\"; exit 1"),
            ("chmod", "echo chmod >> \"$LOG\""),
            ("rm", "echo rm \"$@\" >> \"$LOG\""),
        ] {
            let f = bin.join(name);
            std::fs::write(&f, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let src = fx.root.join("build");
        std::fs::write(&src, b"x").unwrap();
        let dir = fx.dir("dest");
        let cmd = root_command(&src, &dir, &"c".repeat(64), &op);
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(&cmd)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("LOG", &log)
            .output()
            .unwrap();
        assert!(!out.status.success(), "a failed hash check fails the whole command");
        let steps = std::fs::read_to_string(&log).unwrap();
        assert_eq!(steps.lines().collect::<Vec<_>>(), ["install", "sha256sum", &format!("rm -f {}", dir.join(STAGED).display())], "{steps}");
    }

    #[test]
    fn install_writes_verifies_and_keeps_the_previous_binary() {
        let fx = Fixture::new("install");
        let dir_path = fx.dir("bin");
        std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = SafeDir::open(&dir_path, euid()).unwrap();
        let old = b"old binary".to_vec();
        assert_eq!(dir.install("summonr", &old, &doctor::sha256_hex(&old), true).unwrap(), Installed { already: false, prev: None });
        let new = b"new binary".to_vec();
        let prev = format!("summonr.prev-{}", &doctor::sha256_hex(&old)[..12]);
        let got = dir.install("summonr", &new, &doctor::sha256_hex(&new), true).unwrap();
        assert_eq!(got, Installed { already: false, prev: Some(prev.clone()) });
        assert_eq!(std::fs::read(dir_path.join("summonr")).unwrap(), new);
        assert_eq!(std::fs::read(dir_path.join(&prev)).unwrap(), old);
        assert_eq!(std::fs::metadata(dir_path.join("summonr")).unwrap().permissions().mode() & 0o7777, 0o755);
        // A re-run with the same binary changes nothing: the previous binary
        // is still the old one, not the new one.
        assert_eq!(dir.install("summonr", &new, &doctor::sha256_hex(&new), true).unwrap(), Installed { already: true, prev: None });
        assert_eq!(std::fs::read(dir_path.join(&prev)).unwrap(), old);
        // A third binary keeps the second under its own name; the first stays.
        let third = b"third binary".to_vec();
        dir.install("summonr", &third, &doctor::sha256_hex(&third), true).unwrap();
        assert_eq!(std::fs::read(dir_path.join(&prev)).unwrap(), old);
        assert_eq!(std::fs::read(dir_path.join(format!("summonr.prev-{}", &doctor::sha256_hex(&new)[..12]))).unwrap(), new);
        // A wrong expected hash fails after writing, says so, and puts the
        // previous binary back.
        let err = dir.install("summonr", b"x", &"0".repeat(64), false).unwrap_err();
        assert!(err.contains("read back") && err.contains("put back"), "{err}");
        assert_eq!(std::fs::read(dir_path.join("summonr")).unwrap(), third);
        // No temporary files are left behind.
        let names: Vec<String> = std::fs::read_dir(&dir_path).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().all(|n| !n.starts_with('.')), "{names:?}");
    }

    #[test]
    fn a_symlinked_canonical_keeps_the_bytes_it_reached() {
        let fx = Fixture::new("install-link");
        let dir_path = fx.dir("bin");
        std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = SafeDir::open(&dir_path, euid()).unwrap();
        let elsewhere = fx.root.join("cargo-summonr");
        let old = b"\x7fELF old binary".to_vec();
        std::fs::write(&elsewhere, &old).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir_path.join("summonr")).unwrap();
        let new = b"new binary".to_vec();
        let got = dir.install("summonr", &new, &doctor::sha256_hex(&new), true).unwrap();
        let prev = format!("summonr.prev-{}", &doctor::sha256_hex(&old)[..12]);
        assert_eq!(got.prev.as_deref(), Some(prev.as_str()));
        let meta = std::fs::symlink_metadata(dir_path.join(&prev)).unwrap();
        assert!(meta.file_type().is_file(), "a copy of the bytes, not the link");
        assert_eq!(std::fs::read(dir_path.join(&prev)).unwrap(), old);
        assert_eq!(std::fs::read(&elsewhere).unwrap(), old, "the link target is untouched");
        // A link to a private or non-binary file is never copied.
        let secret = fx.root.join("secret");
        std::fs::write(&secret, b"\x7fELF private").unwrap();
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
        let other = fx.dir("bin2");
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&secret, other.join("summonr")).unwrap();
        let dir2 = SafeDir::open(&other, euid()).unwrap();
        let err = dir2.install("summonr", &new, &doctor::sha256_hex(&new), true).unwrap_err();
        assert!(err.contains("world-readable"), "{err}");
        let names: Vec<String> = std::fs::read_dir(&other).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["summonr"], "nothing copied, no temporaries");
    }

    #[test]
    fn unsafe_directories_are_refused() {
        let fx = Fixture::new("unsafe");
        let open = fx.dir("open");
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(SafeDir::open(&open, euid()).unwrap_err().contains("writable by group or others"));
        let real = fx.dir("real");
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
        let via = fx.root.join("via-link");
        std::os::unix::fs::symlink(&real, &via).unwrap();
        assert!(SafeDir::open(&via, euid()).unwrap_err().contains("symlinks are refused"));
        // A directory below a group-writable, non-sticky parent.
        let below = fx.dir("open/below");
        std::fs::set_permissions(&below, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(SafeDir::open(&below, euid()).unwrap_err().contains("writable by group or others"));
        // The root step demands root ownership and no group/world-writable ancestors.
        if euid() != 0 {
            let err = SafeDir::open(&real, 0).unwrap_err();
            assert!(err.contains("uid") || err.contains("writable by group or others"), "{err}");
        }
        assert!(SafeDir::open(Path::new("relative"), euid()).is_err());
    }

    #[test]
    fn link_replaces_a_stale_copy_atomically() {
        let fx = Fixture::new("link");
        let bin = fx.dir("bin");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let canonical = fx.root.join("canon/summonr");
        std::fs::write(bin.join("summonr"), b"stale copy").unwrap();
        let dir = SafeDir::open(&bin, euid()).unwrap();
        assert!(dir.link("summonr", &canonical).unwrap());
        assert_eq!(std::fs::read_link(bin.join("summonr")).unwrap(), canonical);
        assert!(!dir.link("summonr", &canonical).unwrap(), "already linked");
    }

    #[test]
    fn drop_ins_point_units_at_the_canonical_path() {
        let fx = Fixture::new("dropin");
        let unit = fx.file(
            "etc/summonr-peer-core.service",
            b"[Service]\nExecStartPre=/usr/bin/true\nExecStart=/home/u/.local/bin/summonr core\nExecStop=-/home/u/.local/bin/summonr core stop\n",
        );
        let canonical = Path::new("/usr/local/bin/summonr");
        let (dir, file, lines) = unit_drop_in(&unit, canonical).unwrap();
        assert_eq!(dir, fx.root.join("etc/summonr-peer-core.service.d"));
        assert_eq!(file, "zz-summonr-binary.conf");
        assert_eq!(
            lines,
            [
                "[Service]",
                "ExecStart=",
                "ExecStart=/usr/local/bin/summonr core",
                "ExecStop=",
                "ExecStop=-/usr/local/bin/summonr core stop",
            ]
        );
        // Already canonical: nothing to do.
        let good = fx.file("etc/good.service", b"[Service]\nExecStart=/usr/local/bin/summonr core\n");
        assert!(unit_drop_in(&good, canonical).is_none());
        let site = Site {
            kind: "unit",
            source: unit,
            detail: String::new(),
            command: String::new(),
            path: None,
            resolved: None,
            error: None,
            summonr_home: None,
            deleted: false,
        };
        let cmds = drop_in_commands(&site, canonical);
        assert!(cmds[0].starts_with("sudo install -d -m 0755 "), "{cmds:?}");
        assert!(cmds[1].contains("'ExecStart=/usr/local/bin/summonr core'") && cmds[1].contains("| sudo tee "), "{cmds:?}");
        assert_eq!(cmds[2], "sudo systemctl daemon-reload");
    }

    #[test]
    fn wrappers_and_build_output_are_left_alone() {
        let fx = Fixture::new("leave");
        let bin = fx.dir("bin");
        let wrapper = fx.file("bin/summonr", b"#!/bin/sh\nexec /opt/summonr \"$@\"\n");
        assert!(leave_alone(&wrapper, &bin).unwrap().contains("not a binary"));
        let elf = fx.file("bin2/summonr", b"\x7fELF and the rest");
        assert_eq!(leave_alone(&elf, &fx.root.join("bin2")), None);
        fx.file("target/CACHEDIR.TAG", b"Signature: 8a477f597d28d172789f06886806bc55");
        let built = fx.file("target/debug/summonr", b"\x7fELF");
        assert!(leave_alone(&built, &fx.root.join("target/debug")).unwrap().contains("cargo target"));
        let link = fx.root.join("bin3/summonr");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/elsewhere/summonr", &link).unwrap();
        assert_eq!(leave_alone(&link, &fx.root.join("bin3")), None);
    }

    #[test]
    fn shell_quoting_is_exact() {
        assert_eq!(shq("/usr/local/bin/summonr"), "/usr/local/bin/summonr");
        assert_eq!(shq("a b"), "'a b'");
        assert_eq!(shq("it's"), "'it'\\''s'");
        assert_eq!(shq("$(x)"), "'$(x)'");
        assert_eq!(shq(""), "''");
    }

    #[test]
    fn root_command_forwards_override_flags() {
        let op = crate::grammar::parse(&[
            "self-install".into(),
            "--dev".into(),
            "--allow-downgrade".into(),
            "--force-unknown-schema".into(),
        ])
        .unwrap();
        let cmd = root_command(Path::new("/tmp/b"), Path::new("/usr/local/bin"), &"c".repeat(64), &op);
        assert!(cmd.contains(" --dev"), "{cmd}");
        assert!(cmd.contains(" --allow-downgrade"), "{cmd}");
        assert!(cmd.contains(" --force-unknown-schema"), "{cmd}");
    }

    #[test]
    fn install_edge_cases_leave_no_leftovers_and_refuse_tampered_prev_or_non_elf_link() {
        let fx = Fixture::new("install-edge");
        let dir_path = fx.dir("bin");
        std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = SafeDir::open(&dir_path, euid()).unwrap();

        // Read-back mismatch with no prior binary removes the new file and leaves no dotfiles.
        let err = dir.install("summonr", b"x", &"0".repeat(64), false).unwrap_err();
        assert!(err.contains("read back"), "{err}");
        assert!(!dir_path.join("summonr").exists());
        assert!(std::fs::read_dir(&dir_path).unwrap().next().is_none());

        // Single successful install leaves no dotfiles (including .summonr-old-PID).
        let first = b"\x7fELF first".to_vec();
        dir.install("summonr", &first, &doctor::sha256_hex(&first), true).unwrap();
        let second = b"\x7fELF second".to_vec();
        dir.install("summonr", &second, &doctor::sha256_hex(&second), true).unwrap();
        let names: Vec<String> = std::fs::read_dir(&dir_path)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| !n.starts_with('.')), "no dotfiles: {names:?}");

        // Planted summonr.prev-<hash> with different bytes refuses and leaves it untouched.
        let third = b"\x7fELF third".to_vec();
        let prev_name = format!("summonr.prev-{}", &doctor::sha256_hex(&second)[..12]);
        std::fs::write(dir_path.join(&prev_name), b"tampered").unwrap();
        let err = dir.install("summonr", &third, &doctor::sha256_hex(&third), true).unwrap_err();
        assert!(err.contains("not the previous binary"), "{err}");
        assert_eq!(std::fs::read(dir_path.join(&prev_name)).unwrap(), b"tampered");
        assert_eq!(std::fs::read(dir_path.join("summonr")).unwrap(), second);

        // Symlink to a world-readable non-ELF script is refused.
        let dir2_path = fx.dir("bin2");
        std::fs::set_permissions(&dir2_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let script = fx.root.join("script.sh");
        std::fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&script, dir2_path.join("summonr")).unwrap();
        let dir2 = SafeDir::open(&dir2_path, euid()).unwrap();
        let err = dir2.install("summonr", &third, &doctor::sha256_hex(&third), true).unwrap_err();
        assert!(err.contains("not a binary"), "{err}");
    }

    #[test]
    fn check_databases_link_only_notes_unreadable_without_refusing() {
        let fx = Fixture::new("link-only");
        let db = fx.root.join("a/state/summonr.db");
        header_db(&db, 20);
        std::fs::write(format!("{}-wal", db.display()), b"garbage garbage garbage garbage garbage").unwrap();
        let dbs = vec![("witness".to_string(), db)];
        let noted = check_databases(&dbs, 21, "x", Unknown::LinkOnly).unwrap();
        assert!(noted[0]["note"].as_str().unwrap().contains("linking only"), "{noted:?}");
    }
}
