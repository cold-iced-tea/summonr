//! Descriptor-relative filesystem access. Never follows symlinks.
use crate::reagent::{self, Authority, Fail, Reagent, ScopeKind, ToolSpec};
use crate::ritual::{closed_obj, nullable, Ty};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::File,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    path::{Component, Path, PathBuf},
    time::Instant,
};
pub struct Files;
const TOOLS: &[ToolSpec] = &[
    ToolSpec::read("file", "walk", "Recursively list bounded, sorted regular-file paths beneath a granted root"),
    ToolSpec::read("file", "read_text", "Read bounded UTF-8 text beneath a granted directory; no symlinks"),
    ToolSpec::read("file", "read_json", "Read and parse bounded UTF-8 JSON beneath a granted directory; no symlinks"),
    ToolSpec::read("file", "stat", "Inspect whether a path beneath a granted directory exists, its kind, size, and SHA-256; no symlinks"),
    ToolSpec::read("file", "list", "List one directory, bounded and sorted; no recursive traversal"),
    ToolSpec::idempotent_write(
        "file",
        "write_text",
        "Write bounded UTF-8 text to a regular file beneath a granted directory; no symlinks",
        &["root", "path"],
    )
    .with_determinism("deterministic")
    .with_segments(&["path"])
    .bindable(),
    ToolSpec::write(
        "file",
        "append_jsonl",
        "Append one canonical JSON line to a regular file beneath a granted directory; no symlinks",
        &["root", "path"],
    )
    .with_determinism("deterministic")
    .with_segments(&["path"])
    .bindable(),
    ToolSpec::write(
        "file",
        "delete",
        "Delete one regular file beneath a granted directory; no symlinks",
        &["root", "path"],
    )
    .with_determinism("deterministic")
    .with_segments(&["path"])
    .bindable(),
];
pub use summonr_proto::util::validate_root;
pub(crate) fn segments(path: &str) -> Result<Vec<&str>, Fail> {
    if path.contains('\0')
        || Path::new(path).is_absolute()
        || path.split('/').any(|x| x == ".." || x == ".")
    {
        return Err(Fail::Denied(
            "path must be relative with no dot components".into(),
        ));
    }
    Ok(path.split('/').filter(|s| !s.is_empty()).collect())
}
pub(crate) fn open_at_optional(parent: &File, name: &str, directory: bool) -> Result<Option<File>, Fail> {
    let cname = CString::new(name).map_err(|_| Fail::Invalid("NUL in path".into()))?;
    let flags = libc::O_RDONLY
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | if directory { libc::O_DIRECTORY } else { 0 };
    let fd = unsafe { libc::openat(parent.as_raw_fd(), cname.as_ptr(), flags) };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        // O_NOFOLLOW reports a symlink as ELOOP, or ENOTDIR when a
        // directory was asked for. Following it could leave the granted
        // directory, so it is an authority refusal.
        let is_symlink = || {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::fstatat(parent.as_raw_fd(), cname.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
            rc == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
        };
        if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) && is_symlink() {
            return Err(Fail::Denied(format!(
                "`{}` is a symlink, and symlinks are never followed",
                cname.to_string_lossy()
            )));
        }
        if err.raw_os_error() == Some(libc::ENOENT)
            || (directory && err.raw_os_error() == Some(libc::ENOTDIR))
        {
            return Ok(None);
        }
        return Err(Fail::Failed(format!(
            "cannot open path component (symlinks forbidden): {err}"
        )));
    }
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}
pub(crate) fn open_at(parent: &File, name: &str, directory: bool) -> Result<File, Fail> {
    open_at_optional(parent, name, directory)?.ok_or_else(|| {
        Fail::Failed(format!("cannot open path component `{name}` (missing or not a directory)"))
    })
}
fn open_root_dir(root: &str) -> Result<File, Fail> {
    validate_root(root).map_err(Fail::Denied)?;
    let mut fd = File::open("/").map_err(|e| Fail::Failed(e.to_string()))?;
    for c in Path::new(root).components() {
        if let Component::Normal(n) = c {
            fd = open_at(
                &fd,
                n.to_str()
                    .ok_or_else(|| Fail::Invalid("non-UTF-8 root".into()))?,
                true,
            )?;
        }
    }
    Ok(fd)
}
pub(crate) fn open_parent_and_leaf<'a>(root: &str, path: &'a str) -> Result<(File, &'a str), Fail> {
    let mut fd = open_root_dir(root)?;
    let parts = segments(path)?;
    let (&leaf, parents) = parts
        .split_last()
        .ok_or_else(|| Fail::Invalid("file operation needs a relative file path".into()))?;
    for part in parents {
        fd = open_at(&fd, part, true)?;
    }
    Ok((fd, leaf))
}

fn lexical_abs_file(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for c in path.components() {
        match c {
            Component::Normal(n) => out.push(n),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    out
}

/// Collect include targets from `cfg_file` using git's own config reader
/// (`git config --file`), skipping the subprocess when `cfg_file` does not
/// exist or contains no `include` directive at all (RL1 / SH2).
fn config_includes_via_git(
    cfg: Option<&crate::util::Config>,
    cfg_file: &Path,
    deadline: Option<Instant>,
) -> Result<Vec<PathBuf>, Fail> {
    let Ok(bytes) = std::fs::read(cfg_file) else {
        return Ok(Vec::new());
    };
    let lower = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
    if !lower.contains("include") {
        return Ok(Vec::new());
    }
    let default_cfg;
    let effective_cfg = match cfg {
        Some(c) => c,
        None => {
            default_cfg = crate::util::Config::default();
            &default_cfg
        }
    };
    crate::reagents::git_reagent::git_config_includes_via_git(effective_cfg, cfg_file, deadline)
}

/// Resolve a `.git` file's `gitdir: <path>` directly without spawning git (RL1).
fn parse_dot_git_file(repo_path: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(repo_path.join(".git")).ok()?;
    let raw = text.lines().next()?.trim().strip_prefix("gitdir:")?.trim();
    if raw.is_empty() {
        return None;
    }
    let p = Path::new(raw);
    let abs = if p.is_absolute() { p.to_path_buf() } else { repo_path.join(p) };
    Some(std::fs::canonicalize(&abs).unwrap_or_else(|_| lexical_abs_file(&abs)))
}

/// Refuse any `file.*` write targeting a `.git` file/directory, `$HOME/.gitconfig`,
/// `$XDG_CONFIG_HOME/git/**`, any `include.path` / `includeIf.*.path` target
/// reported by git's own reader, or any configured repo's git admin directory.
fn refuse_git_admin_write(
    root: &str,
    path: &str,
    cfg: Option<&crate::util::Config>,
    deadline: Option<Instant>,
) -> Result<(), Fail> {
    let has_git_component = |p: &Path| {
        p.components().any(|c| match c {
            Component::Normal(n) => n.to_string_lossy().eq_ignore_ascii_case(".git"),
            _ => false,
        })
    };
    if has_git_component(Path::new(root)) || has_git_component(Path::new(path)) {
        return Err(Fail::Denied(format!(
            "refusing file write to git admin path `{path}` under `{root}`"
        )));
    }
    let target = std::fs::canonicalize(root)
        .map(|r| r.join(path))
        .unwrap_or_else(|_| Path::new(root).join(path));
    let target_lex = lexical_abs_file(&target);
    let target_canon = std::fs::canonicalize(&target).unwrap_or_else(|_| target_lex.clone());
    let matches_file = |bf: &Path| {
        let bf_l = lexical_abs_file(bf);
        let bf_c = std::fs::canonicalize(bf).unwrap_or_else(|_| bf_l.clone());
        target_lex == bf_l || target_canon == bf_c || target_lex == bf_c || target_canon == bf_l
    };
    let cap = Instant::now() + std::time::Duration::from_secs(15);
    let bounded = Some(deadline.map_or(cap, |d| d.min(cap)));
    let mut blocked_files: Vec<PathBuf> = Vec::new();
    let mut blocked_dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let home_canon = std::fs::canonicalize(&home).unwrap_or(home);
        let gitconfig = home_canon.join(".gitconfig");
        blocked_files.extend(config_includes_via_git(cfg, &gitconfig, bounded)?);
        blocked_files.push(gitconfig);
        let default_xdg = home_canon.join(".config/git");
        blocked_files.extend(config_includes_via_git(cfg, &default_xdg.join("config"), bounded)?);
        blocked_dirs.push(default_xdg);
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
        if !xdg.as_os_str().is_empty() {
            let xdg_canon = std::fs::canonicalize(&xdg).unwrap_or(xdg);
            let xdg_git = xdg_canon.join("git");
            blocked_files.extend(config_includes_via_git(cfg, &xdg_git.join("config"), bounded)?);
            blocked_dirs.push(xdg_git);
        }
    }
    for bf in &blocked_files {
        if matches_file(bf) {
            return Err(Fail::Denied(format!(
                "refusing file write to git config path `{}`",
                target.display()
            )));
        }
    }
    for bd in &blocked_dirs {
        let bd_c = std::fs::canonicalize(bd).unwrap_or_else(|_| lexical_abs_file(bd));
        if target_lex == bd_c || target_lex.starts_with(&bd_c) || target_canon.starts_with(&bd_c) {
            return Err(Fail::Denied(format!(
                "refusing file write inside git config directory `{}`",
                bd.display()
            )));
        }
    }
    if let Some(cfg) = cfg {
        if !cfg.repos.is_empty() {
            for repo in cfg.repos.values() {
                let repo_path = Path::new(&repo.path);
                let dot_git = repo_path.join(".git");
                // Fast path (0 subprocesses): `.git` dir or parseable `.git` file.
                let admin_dir = if dot_git.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    Some(std::fs::canonicalize(&dot_git).unwrap_or_else(|_| lexical_abs_file(&dot_git)))
                } else if dot_git.symlink_metadata().is_ok_and(|m| m.is_file()) {
                    parse_dot_git_file(repo_path)
                } else {
                    None
                };
                if let Some(admin) = admin_dir {
                    if target_lex == admin || target_lex.starts_with(&admin) || target_canon.starts_with(&admin) {
                        return Err(Fail::Denied(format!(
                            "refusing file write inside git admin directory `{}`",
                            admin.display()
                        )));
                    }
                    for inc in config_includes_via_git(Some(cfg), &admin.join("config"), bounded)? {
                        if matches_file(&inc) {
                            return Err(Fail::Denied(format!(
                                "refusing file write to git config include `{}`",
                                inc.display()
                            )));
                        }
                    }
                    // TH1: also scan `<admin>/worktrees/*/config.worktree` for worktree-scoped includes.
                    if let Ok(wt_entries) = std::fs::read_dir(admin.join("worktrees")) {
                        for entry in wt_entries.flatten() {
                            let wt_cfg = entry.path().join("config.worktree");
                            for inc in config_includes_via_git(Some(cfg), &wt_cfg, bounded)? {
                                if matches_file(&inc) {
                                    return Err(Fail::Denied(format!(
                                        "refusing file write to git worktree config include `{}`",
                                        inc.display()
                                    )));
                                }
                            }
                        }
                    }
                    // Also check git's own live origin files when the repo
                    // config uses `includeIf` (handles conditional includes).
                    let cfg_text = std::fs::read_to_string(admin.join("config")).unwrap_or_default();
                    if cfg_text.to_ascii_lowercase().contains("includeif") {
                        for orig in crate::reagents::git_reagent::repo_config_origin_files(cfg, repo_path, bounded) {
                            if matches_file(&orig) {
                                return Err(Fail::Denied(format!(
                                    "refusing file write to git config include `{}`",
                                    orig.display()
                                )));
                            }
                        }
                    }
                    continue;
                }
                // Non-standard layout: resolve via git with bounded deadline.
                let Some(common) = crate::reagents::git_reagent::git_common_dir(cfg, repo_path, bounded) else {
                    return Err(Fail::Denied(format!(
                        "refusing file write: could not verify git admin directory for `{}` within deadline",
                        repo_path.display()
                    )));
                };
                if target_lex == common || target_lex.starts_with(&common) || target_canon.starts_with(&common) {
                    return Err(Fail::Denied(format!(
                        "refusing file write inside git admin directory `{}`",
                        common.display()
                    )));
                }
                for inc in config_includes_via_git(Some(cfg), &common.join("config"), bounded)? {
                    if matches_file(&inc) {
                        return Err(Fail::Denied(format!(
                            "refusing file write to git config include `{}`",
                            inc.display()
                        )));
                    }
                }
                if let Ok(wt_entries) = std::fs::read_dir(common.join("worktrees")) {
                    for entry in wt_entries.flatten() {
                        let wt_cfg = entry.path().join("config.worktree");
                        for inc in config_includes_via_git(Some(cfg), &wt_cfg, bounded)? {
                            if matches_file(&inc) {
                                return Err(Fail::Denied(format!(
                                    "refusing file write to git worktree config include `{}`",
                                    inc.display()
                                )));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
fn open(root: &str, path: &str, directory: bool) -> Result<File, Fail> {
    let mut fd = open_root_dir(root)?;
    let parts = segments(path)?;
    if parts.is_empty() && !directory {
        return Err(Fail::Invalid("read_text needs a file path".into()));
    }
    for (i, part) in parts.iter().enumerate() {
        fd = open_at(&fd, part, directory || i + 1 < parts.len())?;
    }
    Ok(fd)
}
/// Read all of `reader` into memory, refusing to buffer more than `max`
/// bytes. Crossing `max` is an ordinary, catchable `Fail::Failed` (a per-call
/// size bound, not mana); only a passed `deadline` is `Fail::Exhausted`.
pub(crate) fn read_bounded_stream<R: Read>(
    reader: &mut R,
    max: usize,
    deadline: Option<Instant>,
    what: &str,
) -> Result<Vec<u8>, Fail> {
    read_bounded_stream_or(reader, max, deadline, what, |seen| {
        Fail::Failed(format!(
            "{what} is {seen}+ bytes, over max_bytes {max}; no partial text returned"
        ))
    })
}
/// As [`read_bounded_stream`], with the caller choosing the failure for
/// crossing `max` (`over` receives the byte count seen so far).
pub(crate) fn read_bounded_stream_or<R: Read>(
    reader: &mut R,
    max: usize,
    deadline: Option<Instant>,
    what: &str,
    over: impl FnOnce(usize) -> Fail,
) -> Result<Vec<u8>, Fail> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Fail::Exhausted(format!("{what} deadline")));
        }
        let n = reader
            .read(&mut chunk)
            .map_err(|e| Fail::Failed(format!("{what} read failed: {e}")))?;
        if n == 0 {
            break;
        }
        if data.len() + n > max {
            return Err(over(data.len() + n));
        }
        data.extend_from_slice(&chunk[..n]);
    }
    Ok(data)
}
fn ensure_regular(file: &File) -> Result<(), Fail> {
    if !file
        .metadata()
        .map_err(|e| Fail::Failed(e.to_string()))?
        .is_file()
    {
        return Err(Fail::Denied("operation accepts only regular files".into()));
    }
    Ok(())
}
pub(crate) fn read_bounded_bytes(file: &mut File, max: usize, auth: Option<&Authority>) -> Result<Vec<u8>, Fail> {
    ensure_regular(file)?;
    read_bounded_stream(file, max, auth.and_then(|a| a.deadline), "file")
}
/// As [`read_bounded_bytes`], with the caller choosing the failure for
/// crossing `max`.
pub(crate) fn read_bounded_bytes_or(
    file: &mut File,
    max: usize,
    auth: Option<&Authority>,
    over: impl FnOnce(usize) -> Fail,
) -> Result<Vec<u8>, Fail> {
    ensure_regular(file)?;
    read_bounded_stream_or(file, max, auth.and_then(|a| a.deadline), "file", over)
}
/// SHA-256 of everything `reader` yields, hashed in fixed-size chunks with no
/// whole-file buffer and no size cap. Returns the lowercase hex digest (the
/// same as `util::sha256_hex` over the bytes) and the byte count. A passed
/// `deadline` is checked between chunks and is `Fail::Exhausted`.
pub(crate) fn sha256_stream<R: Read>(
    reader: &mut R,
    deadline: Option<Instant>,
    what: &str,
) -> Result<(String, u64), Fail> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 65536];
    let mut total: u64 = 0;
    loop {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Fail::Exhausted(format!("{what} deadline")));
        }
        let n = reader
            .read(&mut chunk)
            .map_err(|e| Fail::Failed(format!("{what} read failed: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&chunk[..n]);
        total += n as u64;
    }
    Ok((crate::util::hex(hasher.finalize().as_slice()), total))
}
fn stat_leaf_raw(parent: &File, leaf: &str) -> Result<Option<libc::stat>, Fail> {
    let cname = CString::new(leaf).map_err(|_| Fail::Invalid("NUL in path".into()))?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            cname.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(Fail::Failed(format!("cannot stat `{leaf}`: {err}")));
    }
    if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
        return Err(Fail::Denied(
            "cannot access symlink (symlinks forbidden)".into(),
        ));
    }
    Ok(Some(st))
}
fn stat_leaf(parent: &File, leaf: &str) -> Result<Option<(String, u64)>, Fail> {
    let Some(st) = stat_leaf_raw(parent, leaf)? else {
        return Ok(None);
    };
    let kind = match st.st_mode & libc::S_IFMT {
        libc::S_IFREG => "file",
        libc::S_IFDIR => "directory",
        _ => "other",
    };
    Ok(Some((kind.to_string(), st.st_size as u64)))
}
/// Inode/metadata identity of a pinned regular file.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
    pub ctime_sec: i64,
    pub ctime_nsec: i64,
}

/// Full read-evidence pin combining SHA-256 content digest and file identity.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PremisePin {
    pub sha256: String,
    pub dev: u64,
    pub ino: u64,
    pub ctime_sec: i64,
    pub ctime_nsec: i64,
}

impl PremisePin {
    pub fn identity(&self) -> FileIdentity {
        FileIdentity {
            dev: self.dev,
            ino: self.ino,
            ctime_sec: self.ctime_sec,
            ctime_nsec: self.ctime_nsec,
        }
    }
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

#[cfg(target_os = "linux")]
const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
#[cfg(target_os = "linux")]
const RESOLVE_NO_SYMLINKS: u64 = 0x04;
#[cfg(target_os = "linux")]
const RESOLVE_BENEATH: u64 = 0x08;

/// Attempt Linux `openat2` beneath `dir` with `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS`.
/// Returns `Err(())` only when `openat2` is unavailable (`ENOSYS` or non-Linux) so callers can fall back cleanly.
fn openat2_beneath(dir: &File, rel: &str, flags: u64) -> Result<Result<File, std::io::Error>, ()> {
    #[cfg(target_os = "linux")]
    {
        let Ok(crel) = CString::new(rel) else {
            return Ok(Err(std::io::Error::from_raw_os_error(libc::EINVAL)));
        };
        let how = OpenHow {
            flags,
            mode: 0,
            resolve: RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS,
        };
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                dir.as_raw_fd(),
                crel.as_ptr(),
                &how as *const OpenHow,
                std::mem::size_of::<OpenHow>(),
            )
        };
        if fd >= 0 {
            return Ok(Ok(unsafe { File::from_raw_fd(fd as i32) }));
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOSYS) {
            return Err(());
        }
        Ok(Err(err))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (dir, rel, flags);
        Err(())
    }
}

fn open_abs_no_symlinks(path: &str, flags: libc::c_int) -> Result<File, Fail> {
    if path.contains('\0') || !Path::new(path).is_absolute() {
        return Err(Fail::Denied("path must be absolute with no NUL bytes".into()));
    }
    let rel = path.trim_start_matches('/');
    if rel.is_empty() || rel.split('/').any(|s| s == "." || s == "..") {
        return Err(Fail::Denied("path must not contain dot components".into()));
    }
    let slash = File::open("/").map_err(|e| Fail::Failed(e.to_string()))?;
    match openat2_beneath(&slash, rel, flags as u64) {
        Ok(Ok(f)) => return Ok(f),
        Ok(Err(err)) => {
            if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::EXDEV)) {
                return Err(Fail::Denied(format!(
                    "cannot open `{path}`: symlinks and magiclinks are forbidden ({err})"
                )));
            }
            return Err(Fail::Failed(format!("cannot open `{path}`: {err}")));
        }
        Err(()) => {}
    }
    // Fallback when openat2 returns ENOSYS (or non-Linux): walk component-by-component with O_NOFOLLOW.
    let p = Path::new(path);
    let parent_str = p
        .parent()
        .and_then(|x| x.to_str())
        .ok_or_else(|| Fail::Invalid("invalid parent path".into()))?;
    let leaf = p
        .file_name()
        .and_then(|x| x.to_str())
        .ok_or_else(|| Fail::Invalid("invalid file name".into()))?;
    let (parent, leaf) = open_parent_and_leaf(parent_str, leaf)?;
    let cname = CString::new(leaf).map_err(|_| Fail::Invalid("NUL in path".into()))?;
    let fd = unsafe { libc::openat(parent.as_raw_fd(), cname.as_ptr(), flags) };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(Fail::Denied(format!(
                "`{leaf}` is a symlink, and symlinks are never followed"
            )));
        }
        return Err(Fail::Failed(format!("cannot open `{path}`: {err}")));
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[allow(clippy::unnecessary_cast)]
fn identity_from_stat(st: &libc::stat) -> FileIdentity {
    FileIdentity {
        dev: st.st_dev as u64,
        ino: st.st_ino as u64,
        ctime_sec: st.st_ctime as i64,
        ctime_nsec: st.st_ctime_nsec as i64,
    }
}

/// Open an `O_PATH | O_CLOEXEC | O_NOFOLLOW` descriptor to pin a regular evidence file on Linux.
/// Returns the open fd and its `(dev, ino, ctime_sec, ctime_nsec)` identity.
pub fn open_path_pin(path: &str) -> Option<(File, FileIdentity)> {
    #[cfg(target_os = "linux")]
    let flags = libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    #[cfg(not(target_os = "linux"))]
    let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let f = open_abs_no_symlinks(path, flags).ok()?;
    let st = fstat_fd(&f, path).ok()?;
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG || st.st_nlink == 0 {
        return None;
    }
    Some((f, identity_from_stat(&st)))
}

/// Verify an in-memory `O_PATH` pin still refers to a live (linked) regular file with unchanged identity.
pub fn verify_opath_pin(fd: &File, expected: &FileIdentity) -> bool {
    let Ok(st) = fstat_fd(fd, "pin") else {
        return false;
    };
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG
        && st.st_nlink > 0
        && identity_from_stat(&st) == *expected
}

/// Premise rechecks are descriptor-relative, bounded even if the file grows.
pub const PREMISE_LIMIT: u64 = 256 * 1024 * 1024;
pub fn premise_snapshot(path: &str, deadline: Option<Instant>) -> Option<PremisePin> {
    let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let f = open_abs_no_symlinks(path, flags).ok()?;
    let st_before = fstat_fd(&f, path).ok()?;
    if (st_before.st_mode & libc::S_IFMT) != libc::S_IFREG || st_before.st_nlink == 0 {
        return None;
    }
    let expected_len = st_before.st_size as u64;
    if expected_len > PREMISE_LIMIT {
        return None;
    }
    let id = identity_from_stat(&st_before);
    let (digest, size) = sha256_stream(&mut (&f).take(PREMISE_LIMIT + 1), deadline, "premise").ok()?;
    let st_after = fstat_fd(&f, path).ok()?;
    if size != expected_len || st_after.st_nlink == 0 || identity_from_stat(&st_after) != id {
        return None;
    }
    Some(PremisePin {
        sha256: digest,
        dev: id.dev,
        ino: id.ino,
        ctime_sec: id.ctime_sec,
        ctime_nsec: id.ctime_nsec,
    })
}

pub fn premise_digest(path: &str, deadline: Option<Instant>) -> Option<String> {
    premise_snapshot(path, deadline).map(|p| p.sha256)
}

struct FlockGuard {
    fd: std::os::fd::RawFd,
}

impl Drop for FlockGuard {
    fn drop(&mut self) {
        unsafe { libc::flock(self.fd, libc::LOCK_UN) };
    }
}

/// Acquire an exclusive `flock` on the open parent directory descriptor with a bounded wait
/// so concurrent non-overlapping writes serialize without deadlocking or hanging indefinitely.
fn lock_dir_exclusive(parent: &File, deadline: Option<Instant>, leaf: &str) -> Result<FlockGuard, Fail> {
    const DEFAULT_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
    let max_wait = Instant::now() + DEFAULT_LOCK_TIMEOUT;
    let limit = match deadline {
        Some(d) if d < max_wait => d,
        _ => max_wait,
    };
    let fd = parent.as_raw_fd();
    let mut backoff_ms = 1u64;
    loop {
        let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(FlockGuard { fd });
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::EWOULDBLOCK) => {
                let now = Instant::now();
                if now >= limit {
                    if deadline.is_some_and(|d| now >= d) {
                        return Err(Fail::Exhausted(format!("file lock deadline for `{leaf}`")));
                    }
                    return Err(Fail::Failed(format!(
                        "timed out acquiring directory lock for `{leaf}`"
                    )));
                }
                let sleep = std::time::Duration::from_millis(backoff_ms).min(limit - now);
                std::thread::sleep(sleep);
                backoff_ms = (backoff_ms * 2).min(20);
            }
            _ => {
                return Err(Fail::Failed(format!(
                    "failed locking parent directory for `{leaf}`: {err}"
                )));
            }
        }
    }
}

/// Digest of the target file before a held write (`"missing"` if absent, or `"sha256:<hex>"`).
pub fn target_digest(args: &Value) -> Result<Option<String>, Fail> {
    let (root, path) = root_and_path(args)?;
    let (parent, leaf) = open_parent_and_leaf(root, path)?;
    digest_of_open_parent(&parent, leaf).map(Some)
}

pub(crate) fn fstat_fd(f: &File, leaf: &str) -> Result<libc::stat, Fail> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(f.as_raw_fd(), &mut st) } < 0 {
        return Err(Fail::Failed(format!(
            "cannot stat `{leaf}`: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(st)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InodePin {
    dev: libc::dev_t,
    ino: libc::ino_t,
    size: libc::off_t,
    mtime_sec: libc::time_t,
    mtime_nsec: libc::c_long,
}

impl InodePin {
    fn from_stat(st: &libc::stat) -> Self {
        Self {
            dev: st.st_dev,
            ino: st.st_ino,
            size: st.st_size,
            mtime_sec: st.st_mtime,
            mtime_nsec: st.st_mtime_nsec,
        }
    }
}

enum VerifiedTarget {
    Missing,
    Existing { file: File, pin: InodePin },
}

fn check_regular_single_link(f: &File, leaf: &str) -> Result<libc::stat, Fail> {
    let st = fstat_fd(f, leaf)?;
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(Fail::Denied(format!(
            "cannot write to `{leaf}`: target is not a regular file"
        )));
    }
    if st.st_nlink > 1 {
        return Err(Fail::Denied(format!(
            "cannot write to `{leaf}`: hard links are forbidden"
        )));
    }
    Ok(st)
}

fn digest_of_open_parent(parent: &File, leaf: &str) -> Result<String, Fail> {
    match stat_leaf(parent, leaf)? {
        None => Ok("missing".into()),
        Some((kind, _)) if kind != "file" => Err(Fail::Denied(format!(
            "target `{leaf}` is a {kind}, not a regular file"
        ))),
        Some(_) => {
            let mut f = open_at(parent, leaf, false)?;
            check_regular_single_link(&f, leaf)?;
            let (hex, _) = sha256_stream(&mut f, None, "file")?;
            Ok(format!("sha256:{hex}"))
        }
    }
}

fn verify_expected_digest_in(
    parent: &File,
    leaf: &str,
    path: &str,
    expected: Option<&str>,
) -> Result<VerifiedTarget, Fail> {
    match stat_leaf_raw(parent, leaf)? {
        None => {
            if let Some(exp) = expected {
                reagent::verify_digest(
                    exp,
                    Ok(Some("missing".into())),
                    format!("file `{path}` changed since held"),
                )?;
            }
            Ok(VerifiedTarget::Missing)
        }
        Some(st) => {
            if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                let kind = if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
                    "directory"
                } else {
                    "other"
                };
                return Err(Fail::Denied(format!(
                    "cannot write to `{leaf}`: target is a {kind}"
                )));
            }
            let mut f = open_at(parent, leaf, false)?;
            let before = check_regular_single_link(&f, leaf)?;
            let pin = InodePin::from_stat(&before);
            if let Some(exp) = expected {
                let (hex, _) = sha256_stream(&mut f, None, "file")?;
                let after = check_regular_single_link(&f, leaf)?;
                if InodePin::from_stat(&after) != pin {
                    return Err(Fail::Stale {
                        current: None,
                        message: format!("file `{path}` changed during digest check"),
                    });
                }
                reagent::verify_digest(
                    exp,
                    Ok(Some(format!("sha256:{hex}"))),
                    format!("file `{path}` changed since held"),
                )?;
            }
            Ok(VerifiedTarget::Existing { file: f, pin })
        }
    }
}

fn verify_pinned_target(
    parent: &File,
    leaf: &str,
    path: &str,
    target: &VerifiedTarget,
) -> Result<(), Fail> {
    match target {
        VerifiedTarget::Missing => {
            if stat_leaf_raw(parent, leaf)?.is_some() {
                return Err(Fail::Stale {
                    current: None,
                    message: format!("file `{path}` was created concurrently"),
                });
            }
            Ok(())
        }
        VerifiedTarget::Existing { file, pin } => {
            let cur_leaf = stat_leaf_raw(parent, leaf)?.ok_or_else(|| Fail::Stale {
                current: None,
                message: format!("file `{path}` was removed concurrently"),
            })?;
            if (cur_leaf.st_mode & libc::S_IFMT) != libc::S_IFREG {
                return Err(Fail::Denied(format!(
                    "cannot write to `{leaf}`: target is not a regular file"
                )));
            }
            if cur_leaf.st_nlink > 1 {
                return Err(Fail::Denied(format!(
                    "cannot write to `{leaf}`: hard links are forbidden"
                )));
            }
            if InodePin::from_stat(&cur_leaf) != *pin {
                return Err(Fail::Stale {
                    current: None,
                    message: format!("file `{path}` changed concurrently"),
                });
            }
            let cur_fd = check_regular_single_link(file, leaf)?;
            if InodePin::from_stat(&cur_fd) != *pin {
                return Err(Fail::Stale {
                    current: None,
                    message: format!("file `{path}` changed concurrently"),
                });
            }
            Ok(())
        }
    }
}

fn open_write_leaf(
    parent: &File,
    leaf: &str,
    path: &str,
    append: bool,
    target: Option<&VerifiedTarget>,
) -> Result<File, Fail> {
    if let Some((kind, _)) = stat_leaf(parent, leaf)? {
        if kind != "file" {
            return Err(Fail::Denied(format!(
                "cannot write to `{leaf}`: target is a {kind}"
            )));
        }
    }
    let cname = CString::new(leaf).map_err(|_| Fail::Invalid("NUL in path".into()))?;
    // Never pass O_TRUNC to openat: the kernel would truncate a hard-linked
    // target before userspace can verify st_nlink == 1 via fstat.
    let mut flags = libc::O_WRONLY
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | if append { libc::O_APPEND } else { 0 };
    match target {
        Some(VerifiedTarget::Missing) => flags |= libc::O_CREAT | libc::O_EXCL,
        Some(VerifiedTarget::Existing { .. }) => {}
        None => flags |= libc::O_CREAT,
    }
    let fd = unsafe { libc::openat(parent.as_raw_fd(), cname.as_ptr(), flags, 0o600) };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        if matches!(target, Some(VerifiedTarget::Missing))
            && err.raw_os_error() == Some(libc::EEXIST)
        {
            return Err(Fail::Stale {
                current: None,
                message: format!("file `{path}` was created concurrently"),
            });
        }
        if matches!(target, Some(VerifiedTarget::Existing { .. }))
            && err.raw_os_error() == Some(libc::ENOENT)
        {
            return Err(Fail::Stale {
                current: None,
                message: format!("file `{path}` was removed concurrently"),
            });
        }
        return Err(Fail::Failed(format!(
            "cannot open `{leaf}` for writing (symlinks forbidden): {err}"
        )));
    }
    let f = unsafe { File::from_raw_fd(fd) };
    let st = check_regular_single_link(&f, leaf)?;
    if let Some(VerifiedTarget::Existing { pin, .. }) = target {
        if InodePin::from_stat(&st) != *pin {
            return Err(Fail::Stale {
                current: None,
                message: format!("file `{path}` changed concurrently"),
            });
        }
    }
    if !append {
        f.set_len(0)
            .map_err(|e| Fail::Failed(format!("cannot truncate `{leaf}`: {e}")))?;
    }
    Ok(f)
}

fn write_text_atomic(
    parent: &File,
    leaf: &str,
    path: &str,
    text: &[u8],
    target: &VerifiedTarget,
) -> Result<(), Fail> {
    let tmp_name = format!(".summonr-tmp-{}", crate::util::new_id("w"));
    let ctmp = CString::new(tmp_name.as_str()).map_err(|_| Fail::Invalid("NUL in path".into()))?;
    let cleaf = CString::new(leaf).map_err(|_| Fail::Invalid("NUL in path".into()))?;
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    let fd = unsafe { libc::openat(parent.as_raw_fd(), ctmp.as_ptr(), flags, 0o600) };
    if fd < 0 {
        return Err(Fail::Failed(format!(
            "cannot create temporary file for `{leaf}`: {}",
            std::io::Error::last_os_error()
        )));
    }
    let mut tmp = unsafe { File::from_raw_fd(fd) };
    if let Err(e) = tmp.write_all(text).and_then(|_| tmp.sync_all()) {
        drop(tmp);
        unsafe { libc::unlinkat(parent.as_raw_fd(), ctmp.as_ptr(), 0) };
        return Err(Fail::Failed(format!("failed writing `{leaf}`: {e}")));
    }
    drop(tmp);
    if let Err(e) = verify_pinned_target(parent, leaf, path, target) {
        unsafe { libc::unlinkat(parent.as_raw_fd(), ctmp.as_ptr(), 0) };
        return Err(e);
    }
    let rc = match target {
        VerifiedTarget::Missing => {
            #[cfg(target_os = "linux")]
            {
                let r = unsafe {
                    libc::syscall(
                        libc::SYS_renameat2,
                        parent.as_raw_fd(),
                        ctmp.as_ptr(),
                        parent.as_raw_fd(),
                        cleaf.as_ptr(),
                        libc::RENAME_NOREPLACE,
                    )
                };
                if r < 0 {
                    let err = std::io::Error::last_os_error();
                    if matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
                        unsafe {
                            libc::renameat(
                                parent.as_raw_fd(),
                                ctmp.as_ptr(),
                                parent.as_raw_fd(),
                                cleaf.as_ptr(),
                            )
                        }
                    } else {
                        -1
                    }
                } else {
                    0
                }
            }
            #[cfg(not(target_os = "linux"))]
            unsafe {
                libc::renameat(
                    parent.as_raw_fd(),
                    ctmp.as_ptr(),
                    parent.as_raw_fd(),
                    cleaf.as_ptr(),
                )
            }
        }
        VerifiedTarget::Existing { .. } => unsafe {
            libc::renameat(
                parent.as_raw_fd(),
                ctmp.as_ptr(),
                parent.as_raw_fd(),
                cleaf.as_ptr(),
            )
        },
    };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::unlinkat(parent.as_raw_fd(), ctmp.as_ptr(), 0) };
        if matches!(target, VerifiedTarget::Missing) && err.raw_os_error() == Some(libc::EEXIST) {
            return Err(Fail::Stale {
                current: None,
                message: format!("file `{path}` was created concurrently"),
            });
        }
        return Err(Fail::Failed(format!("failed replacing `{leaf}`: {err}")));
    }
    Ok(())
}
fn root_and_path(args: &Value) -> Result<(&str, &str), Fail> {
    let text = |key: &str| {
        args[key]
            .as_str()
            .ok_or_else(|| Fail::Invalid(format!("file tools need a string argument `{key}`")))
    };
    Ok((text("root")?, text("path")?))
}
fn operation_path<'a>(name: &str, args: &'a Value) -> Result<(&'a str, &'a str), Fail> {
    if name == "walk" && (args.get("path").is_none() || args["path"] == ".") {
        let root = args["root"].as_str().ok_or_else(|| Fail::Invalid("missing root".into()))?;
        Ok((root, ""))
    } else {
        root_and_path(args)
    }
}

struct Walk<'a> {
    suffix: &'a str,
    limit: usize,
    visited: usize,
    truncated: bool,
    paths: std::collections::BinaryHeap<String>,
}

impl Walk<'_> {
    fn visit(&mut self, dir: &File, prefix: &str, depth: u64, auth: &Authority) -> Result<(), Fail> {
        if depth == 0 {
            return Ok(());
        }
        let io_error = |e: std::io::Error| Fail::Failed(e.to_string());
        let entries = std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd())).map_err(io_error)?;
        for entry in entries {
            live(auth)?;
            self.visited += 1;
            if self.visited > 100_000 {
                return Err(Fail::Exhausted("walk exceeds 100000 inspected entries".into()));
            }
            let entry = entry.map_err(io_error)?;
            let kind = entry.file_type().map_err(io_error)?;
            let name = entry.file_name().into_string()
                .map_err(|_| Fail::Invalid("directory contains non-UTF-8 names".into()))?;
            let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            if kind.is_dir() && depth > 1 {
                self.visit(&open_at(dir, &name, true)?, &path, depth - 1, auth)?;
            } else if kind.is_file() && name.ends_with(self.suffix) {
                self.paths.push(path);
                if self.paths.len() > self.limit {
                    self.paths.pop();
                    self.truncated = true;
                }
            }
        }
        Ok(())
    }
}

fn live(auth: &Authority) -> Result<(), Fail> {
    if auth.deadline.is_some_and(|d| Instant::now() >= d) {
        Err(Fail::Exhausted("file read deadline".into()))
    } else {
        Ok(())
    }
}
impl Reagent for Files {
    fn name(&self) -> &'static str {
        "file"
    }
    fn tools(&self) -> &'static [ToolSpec] {
        TOOLS
    }
    fn scope_kind(&self) -> ScopeKind {
        ScopeKind::DirectoryRoot
    }
    fn target_digest(
        &self,
        _: Option<&str>,
        _: Option<&crate::util::Config>,
        tool: &str,
        args: &Value,
        _: Option<Instant>,
    ) -> Result<Option<String>, Fail> {
        if matches!(tool, "write_text" | "append_jsonl" | "delete") {
            target_digest(args)
        } else {
            Ok(None)
        }
    }
    fn output_type(
        &self,
        tool: &str,
        args: Option<&BTreeMap<String, Value>>,
        _: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        Some(match tool {
            "read_text" => closed_obj([
                ("root", Ty::Str),
                ("path", Ty::Str),
                ("text", Ty::Str),
                ("bytes", Ty::Int),
                ("sha256", Ty::Str),
            ]),
            "read_json" => {
                let val_ty = args
                    .and_then(|m| m.get("schema"))
                    .map(Ty::from_schema)
                    .unwrap_or(Ty::Any);
                closed_obj([
                    ("root", Ty::Str),
                    ("path", Ty::Str),
                    ("value", val_ty),
                    ("bytes", Ty::Int),
                    ("sha256", Ty::Str),
                ])
            }
            "stat" => closed_obj([
                ("root", Ty::Str),
                ("path", Ty::Str),
                ("exists", Ty::Bool),
                ("kind", nullable(Ty::Str)),
                ("bytes", nullable(Ty::Int)),
                ("sha256", nullable(Ty::Str)),
            ]),
            "walk" => closed_obj([
                ("root", Ty::Str),
                ("path", Ty::Str),
                ("paths", Ty::List(Box::new(Ty::Str))),
                ("truncated", Ty::Bool),
            ]),
            "list" => closed_obj([
                ("root", Ty::Str),
                ("path", Ty::Str),
                (
                    "entries",
                    Ty::List(Box::new(closed_obj([
                        ("name", Ty::Str),
                        ("kind", Ty::Str),
                    ]))),
                ),
            ]),
            "write_text" => closed_obj([
                ("root", Ty::Str),
                ("path", Ty::Str),
                ("bytes", Ty::Int),
                ("sha256", Ty::Str),
                ("held", nullable(Ty::Bool)),
                ("petition", nullable(Ty::Str)),
            ]),
            "append_jsonl" => closed_obj([
                ("root", Ty::Str),
                ("path", Ty::Str),
                ("bytes_appended", Ty::Int),
                ("record_sha256", Ty::Str),
                ("sha256", Ty::Str),
                ("held", nullable(Ty::Bool)),
                ("petition", nullable(Ty::Str)),
            ]),
            "delete" => closed_obj([
                ("root", Ty::Str),
                ("path", Ty::Str),
                ("deleted", Ty::Bool),
                ("held", nullable(Ty::Bool)),
                ("petition", nullable(Ty::Str)),
            ]),
            _ => return None,
        })
    }
    fn schema(&self, name: &str) -> Option<Value> {
        let mut props = vec![
            ("root", json!({"type":"string","minLength":1,"maxLength":4096})),
            ("path", json!({"type":"string","maxLength":4096})),
        ];
        let mut required = vec!["root", "path"];
        match name {
            "read_text" => props.push(("max_bytes", json!({"type":"integer","minimum":1,"maximum":1048576}))),
            "read_json" => {
                props.push(("max_bytes", json!({"type":"integer","minimum":1,"maximum":1048576})));
                props.push(("schema", json!({"type":"object"})));
            }
            "stat" | "delete" => {}
            "walk" => {
                required.pop();
                props.push(("max_entries", json!({"type":"integer","minimum":1,"maximum":10000})));
                props.push(("max_depth", json!({"type":"integer","minimum":0,"maximum":32})));
                props.push(("ext", json!({"type":"string","maxLength":255})));
            }
            "list" => props.push(("max_entries", json!({"type":"integer","minimum":1,"maximum":10000}))),
            "write_text" => {
                props.push(("text", json!({"type":"string","maxLength":1048576})));
                required.push("text");
            }
            "append_jsonl" => {
                props.push(("record", json!({})));
                required.push("record");
            }
            _ => return None,
        }
        Some(reagent::object_schema(&props, &required))
    }
    fn authorize(
        &self,
        _: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<(), Fail> {
        let (root, path) = operation_path(name, args)?;
        validate_root(root).map_err(Fail::Denied)?;
        reagent::require_explicit_scope(auth, "file", name, "root", root, "file")?;
        // Path syntax only; `open` checks it again and refuses symlinks
        // component by component while it walks.
        let parts = segments(path)?;
        if parts.is_empty() && name != "walk" && name != "list" && name != "stat" {
            return Err(Fail::Invalid(format!("file.{name} needs a relative file path")));
        }
        Ok(())
    }
    fn call(
        &self,
        mail_root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail> {
        self.authorize(mail_root, name, args, auth)?;
        let (root, path) = operation_path(name, args)?;
        live(auth)?;
        match name {
            "walk" => {
                let mut walk = Walk {
                    suffix: args["ext"].as_str().unwrap_or(""),
                    limit: args["max_entries"].as_u64().unwrap_or(1000).min(10_000) as usize,
                    paths: Default::default(),
                    truncated: false,
                    visited: 0,
                };
                let depth = args["max_depth"].as_u64().unwrap_or(8).min(32);
                let prefix = segments(path)?.join("/");
                walk.visit(&open(root, path, true)?, &prefix, depth, auth)?;
                Ok(json!({"root":root,"path":path,"paths":walk.paths.into_sorted_vec(),"truncated":walk.truncated}))
            }
            "read_text" | "read_json" => {
                let mut file = open(root, path, false)?;
                let max = args["max_bytes"].as_u64().unwrap_or(1048576) as usize;
                let data = read_bounded_bytes(&mut file, max, Some(auth))?;
                let hash = crate::util::sha256_hex(&data);
                let bytes = data.len();
                let text = String::from_utf8(data)
                    .map_err(|_| Fail::Invalid("file is not valid UTF-8".into()))?;
                if name == "read_json" {
                    let value: Value = serde_json::from_str(&text)
                        .map_err(|e| Fail::Invalid(format!("invalid JSON in `{path}`: {e}")))?;
                    if let Some(schema) = args.get("schema") {
                        crate::schema::check(schema, &value, "parsed")
                            .map_err(Fail::Invalid)?;
                    }
                    Ok(json!({"root":root,"path":path,"value":value,"bytes":bytes,"sha256":hash}))
                } else {
                    Ok(json!({"root":root,"path":path,"text":text,"bytes":bytes,"sha256":hash}))
                }
            }
            "stat" => {
                let parts = segments(path)?;
                if parts.is_empty() {
                    let _ = open_root_dir(root)?;
                    return Ok(json!({"root":root,"path":path,"exists":true,"kind":"directory","bytes":null,"sha256":null}));
                }
                let (parent, leaf) = open_parent_and_leaf(root, path)?;
                match stat_leaf(&parent, leaf)? {
                    None => Ok(json!({"root":root,"path":path,"exists":false,"kind":null,"bytes":null,"sha256":null})),
                    Some((kind, _)) if kind == "file" => {
                        let mut f = open_at(&parent, leaf, false)?;
                        ensure_regular(&f)?;
                        // Streamed, so any size hashes; `bytes` is the count
                        // actually hashed, so it always matches `sha256`.
                        let (hash, size) = sha256_stream(&mut f, auth.deadline, "file")?;
                        Ok(json!({"root":root,"path":path,"exists":true,"kind":"file","bytes":size,"sha256":hash}))
                    }
                    Some((kind, _)) => Ok(json!({"root":root,"path":path,"exists":true,"kind":kind,"bytes":null,"sha256":null})),
                }
            }
            "write_text" => {
                let text = args["text"]
                    .as_str()
                    .ok_or_else(|| Fail::Invalid("write_text needs a string `text`".into()))?;
                if text.len() > 1048576 {
                    return Err(Fail::Invalid("write_text exceeds 1 MiB".into()));
                }
                refuse_git_admin_write(root, path, auth.config, auth.deadline)?;
                let (parent, leaf) = open_parent_and_leaf(root, path)?;
                let _dir_lock = lock_dir_exclusive(&parent, auth.deadline, leaf)?;
                let target = verify_expected_digest_in(&parent, leaf, path, auth.expected_digest)?;
                write_text_atomic(&parent, leaf, path, text.as_bytes(), &target)?;
                let hash = crate::util::sha256_hex(text.as_bytes());
                Ok(json!({
                    "root": root,
                    "path": path,
                    "bytes": text.len(),
                    "sha256": hash,
                    "held": null,
                    "petition": null
                }))
            }
            "append_jsonl" => {
                let line = format!("{}\n", crate::util::canonical_json(&args["record"]));
                if line.len() > 1048576 {
                    return Err(Fail::Invalid("append_jsonl record exceeds 1 MiB".into()));
                }
                refuse_git_admin_write(root, path, auth.config, auth.deadline)?;
                let rec_hash = crate::util::sha256_hex(line.trim_end_matches('\n').as_bytes());
                let (parent, leaf) = open_parent_and_leaf(root, path)?;
                let _dir_lock = lock_dir_exclusive(&parent, auth.deadline, leaf)?;
                let target = verify_expected_digest_in(&parent, leaf, path, auth.expected_digest)?;
                let mut f = open_write_leaf(&parent, leaf, path, true, Some(&target))?;
                f.write_all(line.as_bytes())
                    .and_then(|_| f.sync_all())
                    .map_err(|e| Fail::Failed(format!("failed appending to `{path}`: {e}")))?;
                drop(f);
                drop(_dir_lock);
                let mut rf = open_at(&parent, leaf, false)?;
                ensure_regular(&rf)?;
                // Streamed: the append already happened, so the post-write
                // digest must not fail just because the file is large.
                let (file_hash, _) = sha256_stream(&mut rf, auth.deadline, "file")?;
                Ok(json!({
                    "root": root,
                    "path": path,
                    "bytes_appended": line.len(),
                    "record_sha256": rec_hash,
                    "sha256": file_hash,
                    "held": null,
                    "petition": null
                }))
            }
            "delete" => {
                refuse_git_admin_write(root, path, auth.config, auth.deadline)?;
                let (parent, leaf) = open_parent_and_leaf(root, path)?;
                let _dir_lock = lock_dir_exclusive(&parent, auth.deadline, leaf)?;
                let target = verify_expected_digest_in(&parent, leaf, path, auth.expected_digest)?;
                if matches!(target, VerifiedTarget::Missing) {
                    return Err(Fail::Failed(format!(
                        "cannot delete `{path}`: no such file"
                    )));
                }
                verify_pinned_target(&parent, leaf, path, &target)?;
                let cname = CString::new(leaf).map_err(|_| Fail::Invalid("NUL in path".into()))?;
                if unsafe { libc::unlinkat(parent.as_raw_fd(), cname.as_ptr(), 0) } != 0 {
                    return Err(Fail::Failed(format!(
                        "failed deleting `{path}`: {}",
                        std::io::Error::last_os_error()
                    )));
                }
                Ok(json!({
                    "root": root,
                    "path": path,
                    "deleted": true,
                    "held": null,
                    "petition": null
                }))
            }
            _ => {
                let file = open(root, path, true)?;
                let max = args["max_entries"].as_u64().unwrap_or(1000) as usize;
                let mut entries = Vec::new();
                // /proc names the already-open directory, so renames cannot redirect traversal.
                for entry in std::fs::read_dir(format!("/proc/self/fd/{}", file.as_raw_fd()))
                    .map_err(|e| Fail::Failed(e.to_string()))?
                {
                    live(auth)?;
                    let e = entry.map_err(|e| Fail::Failed(e.to_string()))?;
                    if entries.len() == max {
                        return Err(Fail::Exhausted(
                            "directory exceeds max_entries; no partial listing returned".into(),
                        ));
                    }
                    let ty = e.file_type().map_err(|e| Fail::Failed(e.to_string()))?;
                    let name = e
                        .file_name()
                        .into_string()
                        .map_err(|_| Fail::Invalid("directory contains non-UTF-8 names".into()))?;
                    entries.push(json!({"name":name,"kind":if ty.is_symlink(){"symlink"}else if ty.is_dir(){"directory"}else if ty.is_file(){"file"}else{"other"}}));
                }
                entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                Ok(json!({"root":root,"path":path,"entries":entries}))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashSet, sync::Mutex};
    #[test]
    fn directory_authority_and_descriptor_walk_fail_closed() {
        let root = summonr_test_support::TempDir::new("summonr-files");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.txt"), "é🙂").unwrap();
        std::os::unix::fs::symlink("sub/a.txt", root.join("link")).unwrap();
        std::os::unix::fs::symlink("sub", root.join("dir-link")).unwrap();
        let path = root.to_str().unwrap();
        let selected = Mutex::new(HashSet::new());
        let grants = vec![
            reagent::need("file", "read_text", &[("root", path)], &[]),
            reagent::need("file", "walk", &[("root", path)], &[]),
            reagent::need("file", "list", &[("root", path)], &[]),
        ];
        let auth = Authority {
            grants: &grants,
            selected: &selected,
            deadline: None,
            on_item: None,
            expected_digest: None,
            config: None, summon_id: None, floor: None };
        let run = |name: &str, args: Value| reagent::call(None, "file", name, &args, &auth);
        std::fs::write(root.join("b.rs"), "").unwrap();
        let walk = |options: Value| {
            let mut args = json!({"root":path});
            args.as_object_mut().unwrap().extend(options.as_object().unwrap().clone());
            run("walk", args)
        };
        assert_eq!(walk(json!({})).unwrap()["paths"], json!(["b.rs","sub/a.txt"]));
        assert_eq!(walk(json!({"max_depth":1})).unwrap()["paths"], json!(["b.rs"]));
        assert_eq!(walk(json!({"ext":".txt"})).unwrap()["paths"], json!(["sub/a.txt"]));
        let partial = walk(json!({"max_entries":1})).unwrap();
        assert_eq!(partial["paths"], json!(["b.rs"]));
        assert_eq!(partial["truncated"], true);
        let link = walk(json!({"path":"dir-link"}));
        assert!(link.is_err(), "{link:?}");
        let result = run("read_text", json!({"root":path,"path":"sub/a.txt"})).unwrap();
        assert_eq!(result["text"], "é🙂");
        assert_eq!(result["bytes"], 6);
        assert_eq!(result["sha256"], crate::util::sha256_hex("é🙂".as_bytes()));
        for p in ["../a", "/etc/passwd", "link", "dir-link/a.txt", "sub"] {
            assert!(
                run("read_text", json!({"root":path,"path":p})).is_err(),
                "{p}"
            );
        }
        assert!(run("read_text", json!({"root":"/","path":"etc/passwd"})).is_err());
        assert!(matches!(
            run(
                "read_text",
                json!({"root":path,"path":"sub/a.txt","max_bytes":1})
            ),
            Err(Fail::Failed(_))
        ));
        assert!(matches!(
            run("list", json!({"root":path,"path":"","max_entries":1})),
            Err(Fail::Exhausted(_))
        ));
        let listing = run("list", json!({"root":path,"path":"sub"})).unwrap();
        assert_eq!(listing["entries"][0]["name"], "a.txt");
        std::fs::write(root.join("bad"), [255]).unwrap();
        assert!(run("read_text", json!({"root":path,"path":"bad"})).is_err());
        let broad = vec![reagent::need("file", "read_text", &[], &[])];
        let denied = Authority {
            grants: &broad,
            ..auth
        };
        assert!(matches!(
            reagent::call(
                None,
                "file",
                "read_text",
                &json!({"root":path,"path":"sub/a.txt"}),
                &denied
            ),
            Err(Fail::Denied(_))
        ));
        // Test stat, write_text, read_json, append_jsonl, and symlink defense on writes
        let grants_all = vec![
            reagent::need("file", "read_text", &[("root", path)], &[]),
            reagent::need("file", "read_json", &[("root", path)], &[]),
            reagent::need("file", "stat", &[("root", path)], &[]),
            reagent::need("file", "list", &[("root", path)], &[]),
            reagent::need("file", "write_text", &[("root", path)], &[]),
            reagent::need("file", "append_jsonl", &[("root", path)], &[]),
            reagent::need("file", "delete", &[("root", path)], &[]),
        ];
        let auth_all = Authority {
            grants: &grants_all,
            ..auth
        };
        let call_all = |name: &str, args: Value| reagent::call(None, "file", name, &args, &auth_all);
        let st_missing = call_all("stat", json!({"root":path,"path":"sub/new.json"})).unwrap();
        assert_eq!(st_missing["exists"], false);
        assert_eq!(
            target_digest(&json!({"root":path,"path":"sub/new.json"})).unwrap(),
            Some("missing".into())
        );
        let written = call_all(
            "write_text",
            json!({"root":path,"path":"sub/new.json","text":"{\"count\":42}"}),
        )
        .unwrap();
        assert_eq!(written["bytes"], 12);
        let parsed = call_all(
            "read_json",
            json!({"root":path,"path":"sub/new.json","schema":{"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}}}),
        )
        .unwrap();
        assert_eq!(parsed["value"]["count"], 42);
        // Writing through a symlink or into a symlinked directory is refused
        assert!(call_all("write_text", json!({"root":path,"path":"link","text":"nope"})).is_err());
        assert!(call_all("write_text", json!({"root":path,"path":"dir-link/x.txt","text":"nope"})).is_err());
        assert!(call_all("stat", json!({"root":path,"path":"link"})).is_err());
        // Writing to a hard-linked file is refused
        let outside_dir = summonr_test_support::TempDir::new("summonr-hl");
        let outside = outside_dir.join("target.txt");
        std::fs::write(&outside, "secret").unwrap();
        std::fs::hard_link(&outside, root.join("sub/hardlink.txt")).unwrap();
        assert!(matches!(
            call_all("write_text", json!({"root":path,"path":"sub/hardlink.txt","text":"nope"})),
            Err(Fail::Denied(_))
        ));
        assert!(matches!(
            call_all("append_jsonl", json!({"root":path,"path":"sub/hardlink.txt","record":{"x":1}})),
            Err(Fail::Denied(_))
        ));
        // Append JSONL lines deterministically
        call_all("append_jsonl", json!({"root":path,"path":"sub/log.jsonl","record":{"b":2,"a":1}})).unwrap();
        call_all("append_jsonl", json!({"root":path,"path":"sub/log.jsonl","record":{"b":4,"a":3}})).unwrap();
        let log_txt = call_all("read_text", json!({"root":path,"path":"sub/log.jsonl"})).unwrap();
        assert_eq!(log_txt["text"], "{\"a\":1,\"b\":2}\n{\"a\":3,\"b\":4}\n");
        // Delete regular file, refuse directory or missing target
        let del = call_all("delete", json!({"root":path,"path":"sub/new.json"})).unwrap();
        assert_eq!(del["deleted"], true);
        assert!(!root.join("sub/new.json").exists());
        assert!(call_all("delete", json!({"root":path,"path":"sub"})).is_err());
        assert!(call_all("delete", json!({"root":path,"path":"sub/new.json"})).is_err());
    }

    fn large_file_fixture(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn stat_streams_files_over_one_mib() {
        use sha2::{Digest, Sha256};
        let root = summonr_test_support::TempDir::new("summonr-stat-big");
        let path = root.to_str().unwrap();
        let big = large_file_fixture(3 * 1048576 / 2 + 7);
        std::fs::write(root.join("big.bin"), &big).unwrap();
        let small = b"hello, small file".to_vec();
        std::fs::write(root.join("small.txt"), &small).unwrap();
        let grants = vec![reagent::need("file", "stat", &[("root", path)], &[])];
        let selected = Mutex::new(HashSet::new());
        let auth = Authority {
            grants: &grants,
            selected: &selected,
            deadline: Some(Instant::now() + std::time::Duration::from_secs(60)),
            on_item: None,
            expected_digest: None,
            config: None, summon_id: None, floor: None };
        let stat = |p: &str| reagent::call(None, "file", "stat", &json!({"root":path,"path":p}), &auth);

        let st = stat("big.bin").unwrap();
        assert_eq!(st["exists"], true);
        assert_eq!(st["kind"], "file");
        assert_eq!(st["bytes"], big.len() as u64);
        assert_eq!(st["sha256"], crate::util::hex(Sha256::digest(&big).as_slice()));
        assert_eq!(st.as_object().unwrap().len(), 6, "output shape unchanged: {st}");

        // Small files keep the exact digest they had before streaming.
        let st = stat("small.txt").unwrap();
        assert_eq!(st["bytes"], small.len() as u64);
        assert_eq!(st["sha256"], crate::util::sha256_hex(&small));

        // The held-write target digest agrees with stat for a >1 MiB file.
        assert_eq!(
            target_digest(&json!({"root":path,"path":"big.bin"})).unwrap(),
            Some(format!("sha256:{}", stat("big.bin").unwrap()["sha256"].as_str().unwrap()))
        );

        // A spent deadline is still mana exhaustion.
        let spent = Authority { deadline: Some(Instant::now()), ..auth };
        assert!(matches!(
            reagent::call(None, "file", "stat", &json!({"root":path,"path":"big.bin"}), &spent),
            Err(Fail::Exhausted(_))
        ));
    }

    #[test]
    fn read_text_over_max_bytes_is_a_catchable_failure() {
        let root = summonr_test_support::TempDir::new("summonr-read-cap");
        let path = root.to_str().unwrap();
        std::fs::write(root.join("a.txt"), "0123456789abcdef").unwrap();
        let grants = vec![
            reagent::need("file", "read_text", &[("root", path)], &[]),
            reagent::need("file", "read_json", &[("root", path)], &[]),
        ];
        let selected = Mutex::new(HashSet::new());
        let auth = Authority {
            grants: &grants,
            selected: &selected,
            deadline: None,
            on_item: None,
            expected_digest: None,
            config: None, summon_id: None, floor: None };
        for op in ["read_text", "read_json"] {
            let err = reagent::call(None, "file", op, &json!({"root":path,"path":"a.txt","max_bytes":4}), &auth)
                .unwrap_err();
            let Fail::Failed(msg) = &err else { panic!("{op}: expected Failed, got {err:?}") };
            assert!(msg.contains("over max_bytes 4"), "{msg}");
            assert_eq!(err.outcome(), summonr_proto::outcome::Outcome::Failed);
            assert!(!err.message().contains("mana"), "{}", err.message());
        }
        // A deadline already passed stays Exhausted.
        let spent = Authority { deadline: Some(Instant::now()), ..auth };
        assert!(matches!(
            reagent::call(None, "file", "read_text", &json!({"root":path,"path":"a.txt","max_bytes":4}), &spent),
            Err(Fail::Exhausted(_))
        ));
    }

    #[test]
    fn append_jsonl_to_file_over_one_mib_reports_streamed_digest() {
        let root = summonr_test_support::TempDir::new("summonr-append-big");
        let path = root.to_str().unwrap();
        let mut body = "x".repeat(1048576 + 10);
        body.push('\n');
        std::fs::write(root.join("log.jsonl"), &body).unwrap();
        let grants = vec![reagent::need("file", "append_jsonl", &[("root", path)], &[])];
        let selected = Mutex::new(HashSet::new());
        let auth = Authority {
            grants: &grants,
            selected: &selected,
            deadline: None,
            on_item: None,
            expected_digest: None,
            config: None, summon_id: None, floor: None };
        let out = reagent::call(None, "file", "append_jsonl", &json!({"root":path,"path":"log.jsonl","record":{"a":1}}), &auth)
            .unwrap();
        let all = std::fs::read(root.join("log.jsonl")).unwrap();
        assert_eq!(out["sha256"], crate::util::sha256_hex(&all));
    }

    #[test]
    fn opath_pin_and_premise_snapshot_detect_aba_and_symlink() {
        let root = summonr_test_support::TempDir::new("summonr-aba-unit");
        let file_path = root.join("evidence.txt");
        std::fs::write(&file_path, "allow = true\n").unwrap();
        let path_str = file_path.to_str().unwrap();

        let (pin_fd, pin_id) = open_path_pin(path_str).expect("open_path_pin");
        let snap1 = premise_snapshot(path_str, None).expect("premise_snapshot");
        assert_eq!(snap1.identity(), pin_id);
        assert!(verify_opath_pin(&pin_fd, &pin_id));

        // ABA unlink + recreate with identical bytes on a new inode.
        std::fs::remove_file(&file_path).unwrap();
        std::fs::write(&file_path, "allow = true\n").unwrap();
        // O_PATH pin now has st_nlink == 0 -> must fail verification.
        assert!(!verify_opath_pin(&pin_fd, &pin_id));
        // Re-resolved snapshot has same sha256 but different inode/ctime identity.
        let snap2 = premise_snapshot(path_str, None).expect("premise_snapshot after recreate");
        assert_eq!(snap2.sha256, snap1.sha256);
        assert_ne!(snap2.identity(), pin_id);

        // Symlink swap at path must be refused by openat2 / O_NOFOLLOW.
        let outside = root.join("other.txt");
        std::fs::write(&outside, "allow = true\n").unwrap();
        std::fs::remove_file(&file_path).unwrap();
        std::os::unix::fs::symlink(&outside, &file_path).unwrap();
        assert!(premise_snapshot(path_str, None).is_none());
        assert!(open_path_pin(path_str).is_none());
    }

    #[test]
    fn concurrent_non_overlapping_writes_succeed_with_dir_flock() {
        let root = summonr_test_support::TempDir::new("summonr-flock-concurrent");
        let path = root.to_str().unwrap().to_string();
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let grants = vec![reagent::need("file", "write_text", &[("root", &path)], &[])];
                    let selected = Mutex::new(HashSet::new());
                    let auth = Authority {
                        grants: &grants,
                        selected: &selected,
                        deadline: None,
                        on_item: None,
                        expected_digest: Some("missing"),
                        config: None,
                        summon_id: None,
                        floor: None,
                    };
                    reagent::call(
                        None,
                        "file",
                        "write_text",
                        &json!({"root": path, "path": format!("file-{i}.txt"), "text": format!("payload-{i}")}),
                        &auth,
                    )
                    .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        for i in 0..4 {
            assert_eq!(
                std::fs::read_to_string(root.join(format!("file-{i}.txt"))).unwrap(),
                format!("payload-{i}")
            );
        }
    }

    #[test]
    fn open_write_leaf_does_not_truncate_hard_linked_file() {
        let root = summonr_test_support::TempDir::new("summonr-hardlink-trunc");
        let outside = root.join("outside.txt");
        let inside_dir = root.join("granted");
        std::fs::create_dir_all(&inside_dir).unwrap();
        std::fs::write(&outside, "precious-data").unwrap();
        let linked = inside_dir.join("alias.txt");
        std::fs::hard_link(&outside, &linked).unwrap();

        let (parent, leaf) =
            open_parent_and_leaf(inside_dir.to_str().unwrap(), "alias.txt").unwrap();
        let err = open_write_leaf(&parent, leaf, "alias.txt", false, None).unwrap_err();
        assert!(
            matches!(err, Fail::Denied(ref m) if m.contains("hard links")),
            "expected Denied for hard link, got {err:?}"
        );
        // Content must remain completely intact (not truncated to 0 bytes).
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "precious-data");
    }

    #[test]
    fn write_text_atomic_and_delete_reject_concurrent_swap_after_digest_check() {
        let root = summonr_test_support::TempDir::new("summonr-toctou-pin");
        let target_path = root.join("note.txt");
        std::fs::write(&target_path, "v1").unwrap();
        let (parent, leaf) = open_parent_and_leaf(root.to_str().unwrap(), "note.txt").unwrap();
        let digest = format!("sha256:{}", crate::util::sha256_hex(b"v1"));

        // Pin target at v1, then swap the leaf with a new inode before write_text_atomic.
        let pinned = verify_expected_digest_in(&parent, leaf, "note.txt", Some(&digest)).unwrap();
        std::fs::remove_file(&target_path).unwrap();
        std::fs::write(&target_path, "v2-concurrent").unwrap();

        let err = write_text_atomic(&parent, leaf, "note.txt", b"v3", &pinned).unwrap_err();
        assert!(
            matches!(err, Fail::Stale { .. }),
            "expected Stale on concurrent inode swap, got {err:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&target_path).unwrap(),
            "v2-concurrent"
        );

        // Pin target at v2-concurrent, then swap with a symlink before delete verification.
        let digest2 = format!("sha256:{}", crate::util::sha256_hex(b"v2-concurrent"));
        let pinned2 =
            verify_expected_digest_in(&parent, leaf, "note.txt", Some(&digest2)).unwrap();
        std::fs::remove_file(&target_path).unwrap();
        std::os::unix::fs::symlink("elsewhere", &target_path).unwrap();
        let err2 = verify_pinned_target(&parent, leaf, "note.txt", &pinned2).unwrap_err();
        assert!(
            matches!(err2, Fail::Denied(_)),
            "expected Denied on concurrent symlink swap, got {err2:?}"
        );

        // Pin a missing target, then concurrently create it; write_text_atomic must refuse.
        let (parent2, leaf2) =
            open_parent_and_leaf(root.to_str().unwrap(), "fresh.txt").unwrap();
        let missing_pin =
            verify_expected_digest_in(&parent2, leaf2, "fresh.txt", Some("missing")).unwrap();
        std::fs::write(root.join("fresh.txt"), "raced").unwrap();
        let err3 =
            write_text_atomic(&parent2, leaf2, "fresh.txt", b"mine", &missing_pin).unwrap_err();
        assert!(
            matches!(err3, Fail::Stale { .. }),
            "expected Stale when missing target is concurrently created, got {err3:?}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("fresh.txt")).unwrap(),
            "raced"
        );
    }

    #[test]
    fn r8_tl2_mi_home_gitconfig_write_refused() {
        // Kills MI: `refuse_git_admin_write` must refuse writes targeting `$HOME/.gitconfig`
        // (tested directly without touching disk).
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return;
        };
        let home_str = home.to_string_lossy();
        let err = refuse_git_admin_write(&home_str, ".gitconfig", None, None)
            .expect_err("MI: writing $HOME/.gitconfig must be refused");
        assert!(
            matches!(err, Fail::Denied(_)),
            "MI: expected Denied for $HOME/.gitconfig, got {err:?}"
        );
    }

    #[test]
    fn r8_tl2_ml_file_reagent_honors_deadline() {
        // Kills ML: `refuse_git_admin_write` must bound its git include probe by `deadline`.
        use std::os::unix::fs::PermissionsExt;
        let dir = summonr_test_support::TempDir::new("summonr-ml");
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(
            repo.join(".git/config"),
            "[core]\n\tbare = false\n[include]\n\tpath = extra.cfg\n",
        )
        .unwrap();
        let slow_git = dir.join("slow-git.sh");
        std::fs::write(&slow_git, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&slow_git, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut cfg = crate::util::Config {
            git: Some(slow_git.to_string_lossy().into_owned()),
            ..Default::default()
        };
        cfg.repos.insert(
            "app".into(),
            summonr_proto::config::RepoConfig {
                path: repo.to_string_lossy().into_owned(),
                trunk: "master".into(),
                remote: "origin".into(),
                worktree_root: None,
                test: None,
                test_env: Default::default(),
                disposable: Vec::new(),
            },
        );
        let expired = Some(Instant::now() - std::time::Duration::from_secs(1));
        let err = refuse_git_admin_write(repo.to_str().unwrap(), "README.md", Some(&cfg), expired)
            .expect_err("ML: expired deadline must fail closed");
        assert!(
            matches!(err, Fail::Exhausted(_)),
            "ML: expected Exhausted, got {err:?}"
        );
    }
}
