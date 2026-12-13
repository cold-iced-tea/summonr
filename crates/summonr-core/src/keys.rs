//! Host filesystem wrappers around `summonr_authority::keys`:
//! atomic `0o600` key-file creation (`save_new`) and permission-checked loading (`load`).

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub(crate) use summonr_authority::keys::*;

/// Write a new key file (PKCS#8 PEM, mode 0600). Never overwrites.
/// Encrypts the file if `SUMMONR_KEY_PASSPHRASE` is set and non-empty.
pub fn save_new(path: &Path, k: &Keypair) -> Result<(), String> {
    let pass = std::env::var("SUMMONR_KEY_PASSPHRASE")
        .ok()
        .filter(|s| !s.is_empty());
    save_new_with_passphrase(path, k, pass.as_deref())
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
    let pem = k.to_pkcs8_pem()?;
    let body = match passphrase {
        Some(p) => encrypt_pem(pem.as_bytes(), p),
        None => pem,
    };
    let staged = dir.join(crate::util::new_id(".summonr-key"));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)
        .map_err(|e| format!("cannot stage key file {}: {e}", path.display()))?;
    let written = f.write_all(body.as_bytes()).and_then(|_| f.sync_all());
    drop(f);
    // A same-directory hard link publishes the complete file atomically and
    // fails if a concurrent creator already published the destination.
    let published = written.and_then(|_| std::fs::hard_link(&staged, path));
    let removed = std::fs::remove_file(&staged);
    published
        .and(removed)
        .and_then(|_| std::fs::File::open(dir)?.sync_all())
        .map_err(|e| format!("cannot write key file {}: {e}", path.display()))
}

/// Read a key file, refusing one that others can read.
pub fn load(path: &Path) -> Result<Keypair, String> {
    let pass = std::env::var("SUMMONR_KEY_PASSPHRASE")
        .ok()
        .filter(|s| !s.is_empty());
    load_with_passphrase(path, pass.as_deref())
}

pub fn load_with_passphrase(path: &Path, passphrase: Option<&str>) -> Result<Keypair, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("cannot read key file {}: {e}", path.display()))?;
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "key file {} is readable by other users; run `chmod 600 {}`",
            path.display(),
            path.display()
        ));
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read key file {}: {e}", path.display()))?;
    let pem = if raw.trim_start().starts_with(ENC_PREFIX_V2)
        || raw.trim_start().starts_with(ENC_PREFIX)
    {
        let p = passphrase.ok_or_else(|| {
            format!(
                "key file {} is encrypted; set SUMMONR_KEY_PASSPHRASE",
                path.display()
            )
        })?;
        decrypt_pem(&raw, p)?
    } else {
        raw
    };
    Keypair::from_pkcs8_pem(&pem)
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
}
