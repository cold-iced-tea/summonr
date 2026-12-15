//! A directory held open by handle, so a path is resolved once and every
//! later file operation in it happens relative to that handle.
//!
//! Checking a host path and then re-resolving it on each write lets anyone
//! who can rename a parent directory swap in a symlink between the check and
//! the write. A [`PinnedDir`] is opened one component at a time from `/`
//! with `O_NOFOLLOW`, so it is the directory that was at the (canonical,
//! symlink-free) path when it was opened; later operations use `openat`,
//! `renameat`, `linkat` and `unlinkat` on its handle with single-component
//! names, and never look the path up again.

use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// What an entry in a pinned directory is, without following a symlink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug)]
pub struct PinnedDir {
    fd: OwnedFd,
    path: PathBuf,
}

/// Directories on the way down only need to be searched, not read.
#[cfg(target_os = "linux")]
const TRAVERSE: libc::c_int = libc::O_PATH;
#[cfg(not(target_os = "linux"))]
const TRAVERSE: libc::c_int = libc::O_RDONLY;

fn cstr(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL"))
}

/// A name inside one directory: one normal path component, never `.`, `..`
/// or anything with a `/`.
fn entry_name(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a single file name: {}", name.to_string_lossy()),
        ));
    }
    cstr(name)
}

fn cvt(rc: libc::c_int) -> io::Result<libc::c_int> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

fn fstat_kind(fd: libc::c_int) -> io::Result<EntryKind> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is open and `st` is a valid out-pointer.
    cvt(unsafe { libc::fstat(fd, st.as_mut_ptr()) })?;
    // SAFETY: fstat succeeded, so `st` is initialized.
    Ok(kind_of(unsafe { st.assume_init() }.st_mode))
}

fn kind_of(mode: libc::mode_t) -> EntryKind {
    match mode & libc::S_IFMT {
        libc::S_IFREG => EntryKind::File,
        libc::S_IFDIR => EntryKind::Dir,
        libc::S_IFLNK => EntryKind::Symlink,
        _ => EntryKind::Other,
    }
}

impl PinnedDir {
    /// Open the directory at `canonical`, an absolute path with no `.`, `..`
    /// or symlink in it (as `std::fs::canonicalize` returns). Each component
    /// is opened relative to the last with `O_NOFOLLOW`, so if any of them is
    /// (or has become) a symlink, this fails rather than following it.
    pub fn open(canonical: &Path) -> io::Result<Self> {
        let mut components = canonical.components();
        if components.next() != Some(Component::RootDir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not an absolute path: {}", canonical.display()),
            ));
        }
        let names: Vec<&OsStr> = components
            .map(|c| match c {
                Component::Normal(n) => Ok(n),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("not a canonical path: {}", canonical.display()),
                )),
            })
            .collect::<io::Result<_>>()?;
        let root = c"/";
        let last = names.len();
        let first_flags = if last == 0 { libc::O_RDONLY } else { TRAVERSE };
        // SAFETY: a valid C string; the result is checked.
        let fd = cvt(unsafe { libc::open(root.as_ptr(), first_flags | libc::O_DIRECTORY | libc::O_CLOEXEC) })?;
        // SAFETY: `fd` was just opened and is owned here.
        let mut cur = unsafe { OwnedFd::from_raw_fd(fd) };
        for (i, name) in names.into_iter().enumerate() {
            let c = entry_name(name)?;
            let mode = if i + 1 == last { libc::O_RDONLY } else { TRAVERSE };
            // SAFETY: `cur` is an open directory and `c` a valid C string.
            let fd = cvt(unsafe {
                libc::openat(
                    cur.as_raw_fd(),
                    c.as_ptr(),
                    mode | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            })
            .map_err(|e| {
                io::Error::new(e.kind(), format!("{}: {e}", canonical.display()))
            })?;
            // SAFETY: `fd` was just opened and is owned here.
            let next = unsafe { OwnedFd::from_raw_fd(fd) };
            if fstat_kind(next.as_raw_fd())? != EntryKind::Dir {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{}: a path component is not a directory", canonical.display()),
                ));
            }
            cur = next;
        }
        Ok(PinnedDir {
            fd: cur,
            path: canonical.to_path_buf(),
        })
    }

    /// Canonicalize `dir` once and pin the result.
    pub fn open_canonicalized(dir: &Path) -> io::Result<Self> {
        Self::open(&std::fs::canonicalize(dir)?)
    }

    /// Pin the parent directory of `path` and return it with the file name.
    pub fn parent_of(path: &Path) -> io::Result<(Self, OsString)> {
        let name = path.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, format!("{}: missing file name", path.display()))
        })?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        Ok((Self::open_canonicalized(parent)?, name.to_os_string()))
    }

    /// The canonical path this directory had when it was pinned. For
    /// messages and authorization only: never re-resolve it to write.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `name` inside this directory, as a path, for messages.
    pub fn display_path(&self, name: &OsStr) -> PathBuf {
        self.path.join(name)
    }

    /// What `name` is, without following a symlink; `None` if it is absent.
    pub fn entry_kind(&self, name: &OsStr) -> io::Result<Option<EntryKind>> {
        let c = entry_name(name)?;
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: an open directory, a valid C string and out-pointer.
        let rc = unsafe { libc::fstatat(self.fd.as_raw_fd(), c.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
        if rc < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::NotFound { Ok(None) } else { Err(e) };
        }
        // SAFETY: fstatat succeeded.
        Ok(Some(kind_of(unsafe { st.assume_init() }.st_mode)))
    }

    /// Create `name` for writing; it must not exist (`O_EXCL`), and a
    /// symlink in its place is never followed.
    pub fn create_new(&self, name: &OsStr, mode: libc::mode_t) -> io::Result<File> {
        let c = entry_name(name)?;
        // SAFETY: an open directory and a valid C string; the result is checked.
        let fd = cvt(unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                libc::c_uint::from(mode),
            )
        })?;
        // SAFETY: `fd` was just opened and is owned by the File.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    /// Open `name` for reading without following a symlink and without
    /// blocking on a FIFO. The caller checks the file's type on the handle.
    pub fn open_read(&self, name: &OsStr) -> io::Result<File> {
        let c = entry_name(name)?;
        // SAFETY: an open directory and a valid C string; the result is checked.
        let fd = cvt(unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                c.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        })?;
        // SAFETY: `fd` was just opened and is owned by the File.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    /// Rename `from` over `to`, both in this directory.
    pub fn rename(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        let (f, t) = (entry_name(from)?, entry_name(to)?);
        let fd = self.fd.as_raw_fd();
        // SAFETY: an open directory and valid C strings.
        cvt(unsafe { libc::renameat(fd, f.as_ptr(), fd, t.as_ptr()) }).map(drop)
    }

    /// Hard-link `from` as `to`, both in this directory; fails if `to` exists.
    pub fn hard_link(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        let (f, t) = (entry_name(from)?, entry_name(to)?);
        let fd = self.fd.as_raw_fd();
        // SAFETY: an open directory and valid C strings; flags 0 never follows.
        cvt(unsafe { libc::linkat(fd, f.as_ptr(), fd, t.as_ptr(), 0) }).map(drop)
    }

    /// Remove the file `name` from this directory.
    pub fn unlink(&self, name: &OsStr) -> io::Result<()> {
        let c = entry_name(name)?;
        // SAFETY: an open directory and a valid C string.
        cvt(unsafe { libc::unlinkat(self.fd.as_raw_fd(), c.as_ptr(), 0) }).map(drop)
    }

    /// Flush this directory's entries to disk.
    pub fn sync(&self) -> io::Result<()> {
        // SAFETY: an open directory handle.
        cvt(unsafe { libc::fsync(self.fd.as_raw_fd()) }).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn a_pinned_dir_keeps_writing_where_it_was_opened_after_a_symlink_swap() {
        let t = summonr_test_support::TempDir::new("pinned-dir");
        let base = std::fs::canonicalize(&*t).unwrap();
        let (work, victim) = (base.join("work"), base.join("victim"));
        std::fs::create_dir_all(work.join("out")).unwrap();
        std::fs::create_dir_all(&victim).unwrap();
        let dir = PinnedDir::open(&work.join("out")).unwrap();

        // Swap a parent for a symlink after the directory was pinned.
        std::fs::rename(&work, base.join("work-moved")).unwrap();
        std::os::unix::fs::symlink(&victim, &work).unwrap();
        std::fs::create_dir_all(victim.join("out")).unwrap();

        let mut f = dir.create_new(OsStr::new("a.txt"), 0o600).unwrap();
        f.write_all(b"pinned").unwrap();
        drop(f);
        dir.rename(OsStr::new("a.txt"), OsStr::new("b.txt")).unwrap();
        assert!(!victim.join("out/b.txt").exists(), "the write followed the swapped-in symlink");
        let mut s = String::new();
        dir.open_read(OsStr::new("b.txt")).unwrap().read_to_string(&mut s).unwrap();
        assert_eq!(s, "pinned");
        assert_eq!(std::fs::read_to_string(base.join("work-moved/out/b.txt")).unwrap(), "pinned");

        // Pinning the path again now refuses the symlinked component.
        assert!(PinnedDir::open(&work.join("out")).is_err());
    }

    #[test]
    fn names_are_single_components_and_symlinks_are_not_followed() {
        let t = summonr_test_support::TempDir::new("pinned-dir");
        let base = std::fs::canonicalize(&*t).unwrap();
        let dir = PinnedDir::open(&base).unwrap();
        for bad in ["", ".", "..", "a/b", "/etc"] {
            assert!(dir.create_new(OsStr::new(bad), 0o600).is_err(), "{bad:?}");
        }
        std::fs::write(base.join("target"), "keep").unwrap();
        std::os::unix::fs::symlink(base.join("target"), base.join("link")).unwrap();
        assert_eq!(dir.entry_kind(OsStr::new("link")).unwrap(), Some(EntryKind::Symlink));
        assert!(dir.open_read(OsStr::new("link")).is_err());
        assert!(dir.create_new(OsStr::new("link"), 0o600).is_err());
        assert_eq!(dir.entry_kind(OsStr::new("missing")).unwrap(), None);
        assert!(PinnedDir::open(Path::new("relative")).is_err());
        assert!(PinnedDir::open(&base.join("link")).is_err());
    }
}
