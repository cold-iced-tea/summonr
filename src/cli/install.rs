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
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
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
    let (_, status) = git(repo, &["status", "--porcelain=v1", "--untracked-files=normal"]).map_err(refuse)?;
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

/// The state databases this install would serve: the invoking user's, and
/// every `SUMMONR_HOME` a systemd unit that starts summonr sets.
fn known_databases(paths: &Paths, report: &Report) -> Vec<(String, PathBuf)> {
    let mut out = vec![("this user".to_string(), paths.db())];
    for s in report.sites.iter().filter(|s| s.kind == "unit" || s.kind == "user-unit") {
        if let Some(home) = &s.summonr_home {
            let db = home.join("state").join("summonr.db");
            if !out.iter().any(|(_, p)| *p == db) {
                out.push((format!("{} ({})", s.source.display(), s.detail), db));
            }
        }
    }
    out
}

/// Refuse when any database is newer than this binary: installing it would
/// leave a reader older than the database it serves.
pub(crate) fn check_databases(dbs: &[(String, PathBuf)], schema: i64, label: &str) -> Result<Vec<Value>, RpcErr> {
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
            Err(e) => seen.push(json!({"database": db, "for": who, "unreadable": e})),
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

    /// Write `bytes` as `name` (mode 0755): exclusive temporary file, fsync,
    /// atomic rename, fsync the directory, then read it back and compare
    /// hashes. With `keep_prev`, a regular file already at `name` is kept
    /// as `name.prev` (a hard link, so `name` never goes missing).
    pub(crate) fn install(&self, name: &str, bytes: &[u8], sha256: &str, keep_prev: bool) -> Result<(), String> {
        let tmp = format!(".{name}-new-{}", std::process::id());
        self.unlink_if_present(&tmp)?;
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
            return Err(last_err(&format!("cannot create {}", self.path.join(&tmp).display())));
        }
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        let written = file
            .write_all(bytes)
            .map_err(|e| format!("write: {e}"))
            .and_then(|_| if unsafe { libc::fsync(file.as_raw_fd()) } == 0 { Ok(()) } else { Err(last_err("fsync")) })
            .and_then(|_| if unsafe { libc::fchmod(file.as_raw_fd(), 0o755) } == 0 { Ok(()) } else { Err(last_err("fchmod")) });
        drop(file);
        if let Err(e) = written {
            let _ = self.unlink_if_present(&tmp);
            return Err(e);
        }
        if keep_prev {
            if let Some(st) = self.lstat(name)? {
                if st.st_mode & libc::S_IFMT == libc::S_IFREG {
                    let prev_tmp = format!(".{name}-prev-{}", std::process::id());
                    self.unlink_if_present(&prev_tmp)?;
                    let (n, p) = (cstr(name.as_bytes())?, cstr(prev_tmp.as_bytes())?);
                    if unsafe { libc::linkat(self.raw(), n.as_ptr(), self.raw(), p.as_ptr(), 0) } != 0 {
                        let _ = self.unlink_if_present(&tmp);
                        return Err(last_err("cannot keep the previous binary"));
                    }
                    self.rename(&prev_tmp, &format!("{name}.prev"))?;
                }
            }
        }
        if let Err(e) = self.rename(&tmp, name) {
            let _ = self.unlink_if_present(&tmp);
            return Err(e);
        }
        self.sync()?;
        let (back, st) = self.read(name)?;
        let got = doctor::sha256_hex(&back);
        if got != sha256 {
            return Err(format!("installed {} but read back sha256 {got}, expected {sha256}", self.path.join(name).display()));
        }
        if st.st_mode & 0o7777 != 0o755 || st.st_uid != euid() {
            return Err(format!("{} has unexpected mode {:o} or owner {}", self.path.join(name).display(), st.st_mode & 0o7777, st.st_uid));
        }
        Ok(())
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
    if st.st_mode & 0o022 != 0 && !sticky {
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
    let canonical_current = before.canonical_binary().and_then(|b| b.sha256.as_deref()) == Some(hash.as_str());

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

    // 2. Never install a binary older than a database it would serve.
    let databases = check_databases(&known_databases(paths, &before), summonr_core::core::SCHEMA_VERSION, &build_info::label())?;

    let mut steps = Vec::new();
    let mut notes = Vec::new();
    let mut root_commands = Vec::new();
    let would = if op.dry_run { "would " } else { "" };

    // 3. The canonical binary.
    let mut pending_root = false;
    if canonical_current {
        steps.push(format!("{} already holds this binary", canonical.display()));
    } else {
        if !bin_dir.is_dir() {
            return Err(refuse(format!("{} does not exist; create it first (owner-only writable)", bin_dir.display())));
        }
        match SafeDir::open(&bin_dir, euid()) {
            Ok(dir) => {
                if !op.dry_run {
                    dir.install("summonr", &bytes, &hash, true).map_err(|e| RpcErr::new("failed", 11, e))?;
                }
                steps.push(format!("{would}install {} (sha256 {})", canonical.display(), &hash[..12]));
            }
            Err(why) => {
                pending_root = true;
                notes.push(format!("{} is not this user's to write ({why})", bin_dir.display()));
                let staged = bin_dir.join(STAGED);
                root_commands.push(format!("sudo install -m 0755 -o root -g root -T {} {}", shq_path(&exe), shq_path(&staged)));
                root_commands.push(format!("echo {} | sha256sum -c -", shq(&format!("{hash}  {}", staged.display()))));
                let mut cmd = format!("sudo {} self-install --system --sha256 {hash} --bin-dir {}", shq_path(&staged), shq_path(&bin_dir));
                if op.dev {
                    cmd.push_str(" --dev");
                }
                root_commands.push(cmd);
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
                    let owner_root = std::fs::metadata(&parent).is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0);
                    if owner_root {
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
        Some("run the root commands above, then run this same `summonr self-install` again to link the other copies".to_string())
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
        "root_note": "Run as root, in order (the hash check stops a swapped file):",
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
    let databases = check_databases(&known_databases(paths, &report), summonr_core::core::SCHEMA_VERSION, &build_info::label())?;
    let dir = SafeDir::open(&bin_dir, 0).map_err(|e| refuse(format!("unsafe install directory: {e}")))?;
    let mut steps = Vec::new();
    let would = if op.dry_run { "would " } else { "" };
    if !op.dry_run {
        dir.install("summonr", &bytes, &hash, true).map_err(|e| RpcErr::new("failed", 11, e))?;
    }
    steps.push(format!("{would}install {} (sha256 {}, previous kept as summonr.prev)", canonical.display(), &hash[..12]));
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
        "notes": [],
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
        let err = check_databases(&dbs, 21, "0.6.0+abc").unwrap_err();
        assert_eq!(err.exit, 5);
        assert!(err.message.contains("refusing to downgrade") && err.message.contains("schema 22") && err.message.contains("0.6.0+abc"), "{}", err.message);
        let ok = check_databases(&dbs[..1], 21, "x").unwrap();
        assert_eq!(ok[0]["migrates"], true);
    }

    #[test]
    fn install_writes_verifies_and_keeps_the_previous_binary() {
        let fx = Fixture::new("install");
        let dir_path = fx.dir("bin");
        std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = SafeDir::open(&dir_path, euid()).unwrap();
        let old = b"old binary".to_vec();
        dir.install("summonr", &old, &doctor::sha256_hex(&old), true).unwrap();
        let new = b"new binary".to_vec();
        dir.install("summonr", &new, &doctor::sha256_hex(&new), true).unwrap();
        assert_eq!(std::fs::read(dir_path.join("summonr")).unwrap(), new);
        assert_eq!(std::fs::read(dir_path.join("summonr.prev")).unwrap(), old);
        assert_eq!(std::fs::metadata(dir_path.join("summonr")).unwrap().permissions().mode() & 0o7777, 0o755);
        // A wrong expected hash fails after writing and says so.
        let err = dir.install("summonr", b"x", &"0".repeat(64), false).unwrap_err();
        assert!(err.contains("read back"), "{err}");
        // No temporary files are left behind.
        let names: Vec<String> = std::fs::read_dir(&dir_path).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().all(|n| !n.starts_with('.')), "{names:?}");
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
        // The root step demands root ownership.
        if euid() != 0 {
            assert!(SafeDir::open(&real, 0).unwrap_err().contains("uid"));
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
}
