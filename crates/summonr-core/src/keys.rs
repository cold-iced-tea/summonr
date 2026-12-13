//! Host filesystem wrappers around `summonr_authority::keys`:
//! atomic `0o600` key-file creation (`save_new`) and permission-checked loading (`load`).

use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub(crate) use summonr_authority::keys::*;

/// Hard byte cap for a private key file (64 KiB).
const MAX_KEY_FILE_BYTES: usize = 64 * 1024;

fn zeroize_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned, mutable reference to a `u8`.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

struct ZeroizingVec(Vec<u8>);

impl Drop for ZeroizingVec {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.0);
    }
}

struct ZeroizingString(String);

impl Drop for ZeroizingString {
    fn drop(&mut self) {
        // SAFETY: zeroing all bytes leaves valid UTF-8 (all NULs) before drop.
        zeroize_bytes(unsafe { self.0.as_bytes_mut() });
    }
}

fn validate_key_metadata(
    path: &Path,
    is_file: bool,
    mode: u32,
    uid: u32,
    expected_uid: u32,
    len: u64,
) -> Result<(), String> {
    if !is_file {
        return Err(format!("key file {} must be a regular file", path.display()));
    }
    if uid != expected_uid {
        return Err(format!(
            "key file {} is owned by uid {uid}, expected {expected_uid}",
            path.display()
        ));
    }
    if mode & 0o077 != 0 {
        return Err(format!(
            "key file {} is readable by other users; run `chmod 600 {}`",
            path.display(),
            path.display()
        ));
    }
    if len > MAX_KEY_FILE_BYTES as u64 {
        return Err(format!(
            "key file {} exceeds maximum size of {} bytes",
            path.display(),
            MAX_KEY_FILE_BYTES
        ));
    }
    Ok(())
}

/// Write a new key file (PKCS#8 PEM, mode 0600). Never overwrites.
/// Encrypts the file if `SUMMONR_KEY_PASSPHRASE` is set and non-empty.
pub fn save_new(path: &Path, k: &Keypair) -> Result<(), String> {
    let pass = std::env::var("SUMMONR_KEY_PASSPHRASE")
        .ok()
        .filter(|s| !s.is_empty())
        .map(ZeroizingString);
    save_new_with_passphrase(path, k, pass.as_ref().map(|z| z.0.as_str()))
}

fn publish_staged_key<F, C>(
    path: &Path,
    staged: &Path,
    written: std::io::Result<()>,
    publish_fn: F,
    cleanup_fn: C,
) -> Result<(), String>
where
    F: FnOnce(&Path, &Path) -> std::io::Result<()>,
    C: FnOnce(&Path) -> std::io::Result<()>,
{
    let published = written.and_then(|_| publish_fn(staged, path));
    let cleanup_res = cleanup_fn(staged);
    match published {
        Ok(()) => {
            // Once hard_link succeeds, the key is atomically published at `path`.
            // Do not report Err if cleaning up the temporary staged link fails.
            let _ = cleanup_res;
            Ok(())
        }
        Err(e) => {
            let _ = cleanup_res;
            Err(format!("cannot write key file {}: {e}", path.display()))
        }
    }
}

pub fn save_new_with_passphrase(
    path: &Path,
    k: &Keypair,
    passphrase: Option<&str>,
) -> Result<(), String> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    crate::util::ensure_private_dir(dir)?;
    let pem = ZeroizingString(k.to_pkcs8_pem()?);
    let body = ZeroizingString(match passphrase {
        Some(p) => encrypt_pem(pem.0.as_bytes(), p),
        None => pem.0.clone(),
    });
    let staged = dir.join(crate::util::new_id(".summonr-key"));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&staged)
        .map_err(|e| format!("cannot stage key file {}: {e}", path.display()))?;
    let written = f.write_all(body.0.as_bytes()).and_then(|_| f.sync_all());
    drop(f);
    // A same-directory hard link publishes the complete file atomically and
    // fails if a concurrent creator already published the destination.
    publish_staged_key(
        path,
        &staged,
        written,
        |src, dst| std::fs::hard_link(src, dst),
        |p| std::fs::remove_file(p),
    )?;
    if let Ok(d) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Read a key file, refusing symlinks, non-regular files, foreign owners,
/// oversized files, or files that others can read.
pub fn load(path: &Path) -> Result<Keypair, String> {
    let pass = std::env::var("SUMMONR_KEY_PASSPHRASE")
        .ok()
        .filter(|s| !s.is_empty())
        .map(ZeroizingString);
    load_with_passphrase(path, pass.as_ref().map(|z| z.0.as_str()))
}

pub fn load_with_passphrase(path: &Path, passphrase: Option<&str>) -> Result<Keypair, String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                format!("cannot read key file {}: refusing symlink", path.display())
            } else {
                format!("cannot read key file {}: {e}", path.display())
            }
        })?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat key file {}: {e}", path.display()))?;
    let euid = crate::core::principal::core_owner_uid();
    validate_key_metadata(
        path,
        meta.is_file(),
        meta.permissions().mode(),
        meta.uid(),
        euid,
        meta.len(),
    )?;
    let mut buf = ZeroizingVec(Vec::with_capacity(
        (meta.len() as usize).min(MAX_KEY_FILE_BYTES),
    ));
    file.take((MAX_KEY_FILE_BYTES as u64).saturating_add(1))
        .read_to_end(&mut buf.0)
        .map_err(|e| format!("cannot read key file {}: {e}", path.display()))?;
    if buf.0.len() > MAX_KEY_FILE_BYTES {
        return Err(format!(
            "key file {} exceeds maximum size of {} bytes",
            path.display(),
            MAX_KEY_FILE_BYTES
        ));
    }
    let raw_bytes = std::mem::take(&mut buf.0);
    let raw = match String::from_utf8(raw_bytes) {
        Ok(s) => ZeroizingString(s),
        Err(e) => {
            let mut bad = e.into_bytes();
            zeroize_bytes(&mut bad);
            return Err(format!("cannot read key file {}: invalid UTF-8", path.display()));
        }
    };
    let pem = if raw.0.trim_start().starts_with(ENC_PREFIX_V2)
        || raw.0.trim_start().starts_with(ENC_PREFIX)
    {
        let p = passphrase.ok_or_else(|| {
            format!(
                "key file {} is encrypted; set SUMMONR_KEY_PASSPHRASE",
                path.display()
            )
        })?;
        ZeroizingString(decrypt_pem(&raw.0, p)?)
    } else {
        raw
    };
    Keypair::from_pkcs8_pem(&pem.0)
        .map_err(|_| format!("{} is not an Ed25519 PKCS#8 key", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_support::TempDir;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_short_key_write_never_publishes_a_partial_file() {
        const KEY_PATH: &str = "SUMMONR_TEST_SHORT_KEY_PATH";
        if let Some(path) = std::env::var_os(KEY_PATH) {
            // Limit only the subprocess. Ignore the signal so write returns an error.
            unsafe {
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                assert_eq!(
                    libc::setrlimit(
                        libc::RLIMIT_FSIZE,
                        &libc::rlimit {
                            rlim_cur: 8,
                            rlim_max: 8,
                        },
                    ),
                    0
                );
            }
            assert!(save_new_with_passphrase(Path::new(&path), &generate(), None).is_err());
            return;
        }
        let temp = crate::store::test_support::TempDir::new("summonr-short-key");
        let path = temp.join("identity.key");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "keys::tests::a_short_key_write_never_publishes_a_partial_file",
            ])
            .env(KEY_PATH, &path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(!path.exists(), "a failed write published an incomplete key");
        assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 0);
    }

    #[test]
    fn save_refuses_overwrite_and_is_0600() {
        let dir = TempDir::new("summonr-keys");
        let path = dir.join("k.key");
        save_new(&path, &generate()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let before = std::fs::read(&path).unwrap();
        assert!(save_new(&path, &generate()).is_err());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "an existing key is never overwritten"
        );
        let loaded = load(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().is_empty());
        let _ = loaded;
    }

    #[test]
    fn load_round_trips_the_same_identity() {
        let dir = TempDir::new("summonr-keys");
        let path = dir.join("k.key");
        let k = generate();
        save_new(&path, &k).unwrap();
        assert_eq!(load(&path).unwrap().public(), k.public());
    }

    #[test]
    fn load_refuses_group_readable() {
        let dir = TempDir::new("summonr-keys");
        let path = dir.join("k.key");
        save_new(&path, &generate()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let err = load(&path).err().unwrap();
        assert!(err.contains("chmod 600"), "{err}");
    }

    #[test]
    fn encrypted_key_file_round_trips_and_rejects_wrong_or_missing_passphrase() {
        let dir = TempDir::new("summonr-keys");
        let p = dir.join("enc.key");
        let k = generate();
        save_new_with_passphrase(&p, &k, Some("correct horse battery staple")).unwrap();
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.starts_with(ENC_PREFIX_V2));
        assert!(load_with_passphrase(&p, None).is_err());
        assert!(load_with_passphrase(&p, Some("wrong")).is_err());
        let loaded = load_with_passphrase(&p, Some("correct horse battery staple")).unwrap();
        assert_eq!(loaded.public(), k.public());
    }

    #[test]
    fn r25_0001_load_refuses_symlink() {
        let dir = TempDir::new("summonr-r25-0001-sym");
        let real = dir.join("real.key");
        let link = dir.join("link.key");
        save_new(&real, &generate()).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = load_with_passphrase(&link, None).unwrap_err();
        assert!(err.contains("symlink"), "{err}");
    }

    #[test]
    fn r25_0001_load_refuses_mode_0600_fifo_without_blocking() {
        let dir = TempDir::new("summonr-r25-0001-fifo");
        let fifo = dir.join("fifo.key");
        let cpath = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        let rc = unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed");
        std::fs::set_permissions(&fifo, std::fs::Permissions::from_mode(0o600)).unwrap();
        let err = load_with_passphrase(&fifo, None).unwrap_err();
        assert!(err.contains("regular file"), "{err}");
    }

    #[test]
    fn r25_0001_load_refuses_oversized_key_file() {
        let dir = TempDir::new("summonr-r25-0001-big");
        let path = dir.join("big.key");
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        f.write_all(&vec![b'A'; MAX_KEY_FILE_BYTES + 1]).unwrap();
        drop(f);
        let err = load_with_passphrase(&path, None).unwrap_err();
        assert!(err.contains("exceeds maximum size"), "{err}");
    }

    #[test]
    fn r25_0001_validate_metadata_refuses_foreign_uid() {
        let err = validate_key_metadata(Path::new("k.key"), true, 0o600, 1001, 1000, 128).unwrap_err();
        assert!(err.contains("owned by uid"), "{err}");
        let err = validate_key_metadata(Path::new("k.key"), false, 0o600, 1000, 1000, 128).unwrap_err();
        assert!(err.contains("regular file"), "{err}");
        assert!(validate_key_metadata(Path::new("k.key"), true, 0o600, 1000, 1000, 128).is_ok());
    }

    #[test]
    fn r25_0001_publish_succeeds_even_if_staged_cleanup_fails() {
        let res = publish_staged_key(
            Path::new("identity.key"),
            Path::new(".summonr-key-tmp"),
            Ok(()),
            |_staged, _dst| Ok(()),
            |_staged| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "cleanup failed")),
        );
        assert!(res.is_ok(), "successful hard_link publish must not return Err: {res:?}");
    }
}
