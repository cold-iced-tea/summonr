//! Owner presence: OpenSSH `sk-ssh-ed25519@openssh.com` SSHSIG verifier and
//! root-owned `/etc/summonr/presence-policy` loader/writer.
//!
//! Pure verification and policy-file primitives. No hardware access; the CLI
//! invokes `ssh-keygen -Y sign` for touches, and tests generate software
//! security-key signatures directly.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// OpenSSH SSHSIG namespace for Summonr owner presence.
pub const PRESENCE_NAMESPACE: &str = "summonr-presence-v1";
/// Default system path for the root-owned presence policy file.
pub const POLICY_PATH: &str = "/etc/summonr/presence-policy";
/// Only supported FIDO2 OpenSSH key and signature algorithm in v1.
pub const SK_ED25519_TYPE: &str = "sk-ssh-ed25519@openssh.com";
/// Standard user-facing hint when a gated act lacks owner presence.
pub const PRESENCE_HINT: &str =
    "this act needs your presence: touch your key (summonr presence status)";

/// FIDO2 authenticator data flag: user presence (touch) verified.
pub const SSH_SK_USER_PRESENCE_REQD: u8 = 0x01;
/// FIDO2 authenticator data flag: user verification (PIN / biometric) verified.
pub const SSH_SK_USER_VERIFICATION_REQD: u8 = 0x04;

/// Maximum accepted size of `/etc/summonr/presence-policy` on disk (256 KiB).
pub const MAX_POLICY_BYTES: u64 = 256 * 1024;
/// Maximum accepted size of an ASCII-armored SSHSIG input (16 KiB).
pub const MAX_SSHSIG_BYTES: usize = 16 * 1024;
/// Trusted system paths checked for OpenSSH `ssh-keygen` (never untrusted `PATH`).
const TRUSTED_SSH_KEYGEN_PATHS: &[&str] = &[
    "/usr/bin/ssh-keygen",
    "/bin/ssh-keygen",
    "/usr/local/bin/ssh-keygen",
];

/// Resolve `ssh-keygen` from trusted fixed system paths only, verifying it is
/// a regular executable file owned by root and not group- or world-writable.
pub fn resolve_ssh_keygen() -> Result<PathBuf, crate::rpc::RpcErr> {
    use crate::rpc::RpcErr;
    for candidate in TRUSTED_SSH_KEYGEN_PATHS {
        let p = Path::new(candidate);
        let Ok(meta) = std::fs::symlink_metadata(p) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let mode = meta.mode() & 0o777;
        if meta.uid() == 0 && (mode & 0o022 == 0) && (mode & 0o111 != 0) {
            return Ok(p.to_path_buf());
        }
    }
    Err(RpcErr::new(
        "presence_sign_failed",
        11,
        "cannot locate a trusted system `ssh-keygen` binary in /usr/bin, /bin, or /usr/local/bin",
    ))
}

/// Sign `payload` with OpenSSH `ssh-keygen -Y sign -n summonr-presence-v1`.
pub fn sign_with_ssh_keygen(key_path: &Path, payload: &str) -> Result<String, crate::rpc::RpcErr> {
    use crate::rpc::RpcErr;
    use std::io::Write;
    use std::process::{Command, Stdio};

    let key_str = key_path.to_string_lossy();
    if key_str.is_empty() || key_str.starts_with('-') {
        return Err(RpcErr::new(
            "presence_sign_failed",
            2,
            "invalid signing key path for `ssh-keygen -Y sign`",
        ));
    }
    let ssh_keygen = resolve_ssh_keygen()?;

    let mut child = Command::new(&ssh_keygen)
        .args([
            "-Y",
            "sign",
            "-f",
            key_str.as_ref(),
            "-n",
            PRESENCE_NAMESPACE,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            RpcErr::new(
                "presence_sign_failed",
                11,
                format!("cannot run `ssh-keygen -Y sign`: {e}"),
            )
        })?;
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(payload.as_bytes()).map_err(|e| {
            RpcErr::new(
                "presence_sign_failed",
                11,
                format!("failed writing payload to ssh-keygen: {e}"),
            )
        })?;
    }
    let out = child.wait_with_output().map_err(|e| {
        RpcErr::new(
            "presence_sign_failed",
            11,
            format!("failed waiting for ssh-keygen: {e}"),
        )
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(RpcErr::new(
            "presence_sign_failed",
            4,
            format!("`ssh-keygen -Y sign` failed: {}", stderr.trim()),
        ));
    }
    String::from_utf8(out.stdout).map_err(|_| {
        RpcErr::new(
            "presence_sign_failed",
            11,
            "ssh-keygen produced non-UTF-8 signature output",
        )
    })
}

/// Parsed `sk-ssh-ed25519@openssh.com` public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkEd25519PublicKey {
    pub raw_blob: Vec<u8>,
    pub key_bytes: [u8; 32],
    pub application: String,
}

impl SkEd25519PublicKey {
    /// Parse an OpenSSH `.pub` line (`sk-ssh-ed25519@openssh.com <base64> [comment]`).
    pub fn parse_openssh_line(line: &str) -> Result<Self, String> {
        let mut parts = line.split_whitespace();
        let algo = parts
            .next()
            .ok_or_else(|| "empty public key line".to_string())?;
        if algo != SK_ED25519_TYPE {
            return Err(format!(
                "unsupported key type `{algo}`; presence v1 requires `{SK_ED25519_TYPE}` (`ssh-keygen -t ed25519-sk`)"
            ));
        }
        let b64 = parts
            .next()
            .ok_or_else(|| "missing base64 key blob".to_string())?;
        let blob = B64
            .decode(b64)
            .map_err(|e| format!("invalid base64 in public key: {e}"))?;
        Self::parse_blob(&blob)
    }

    /// Parse the binary OpenSSH key blob for `sk-ssh-ed25519@openssh.com`.
    pub fn parse_blob(blob: &[u8]) -> Result<Self, String> {
        let mut cur = blob;
        let algo = read_ssh_str(&mut cur, "public key type")?;
        if algo != SK_ED25519_TYPE {
            return Err(format!(
                "unsupported key blob type `{algo}`; expected `{SK_ED25519_TYPE}`"
            ));
        }
        let key_slice = read_ssh_bytes(&mut cur, "ed25519 public key")?;
        let key_bytes: [u8; 32] = key_slice
            .try_into()
            .map_err(|_| format!("ed25519 public key must be 32 bytes, got {}", key_slice.len()))?;
        let application = read_ssh_str(&mut cur, "sk application")?.to_string();
        if !cur.is_empty() {
            return Err(format!(
                "trailing {} bytes in sk-ssh-ed25519 public key blob",
                cur.len()
            ));
        }
        // Validate the curve point up front.
        VerifyingKey::from_bytes(&key_bytes)
            .map_err(|e| format!("invalid ed25519 public key point: {e}"))?;
        Ok(Self {
            raw_blob: blob.to_vec(),
            key_bytes,
            application,
        })
    }

    /// Deterministic short identifier derived from the full key blob (covers key + application).
    pub fn id(&self) -> String {
        let digest = Sha256::digest(&self.raw_blob);
        format!("sk-ed25519:{}", crate::util::hex(&digest[..8]))
    }

    /// Canonical OpenSSH `.pub` line (without comment).
    pub fn canonical_line(&self) -> String {
        format!("{SK_ED25519_TYPE} {}", B64.encode(&self.raw_blob))
    }
}

/// One enrolled key entry inside `/etc/summonr/presence-policy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrolledKey {
    pub id: String,
    pub public_key: String,
    pub application: String,
    #[serde(default)]
    pub verify_required: bool,
    #[serde(default = "default_true")]
    pub counter_supported: bool,
    #[serde(default)]
    pub label: Option<String>,
}

fn default_true() -> bool {
    true
}

impl EnrolledKey {
    pub fn from_pubkey(
        pk: &SkEd25519PublicKey,
        verify_required: bool,
        counter_supported: bool,
        label: Option<String>,
    ) -> Self {
        Self {
            id: pk.id(),
            public_key: pk.canonical_line(),
            application: pk.application.clone(),
            verify_required,
            counter_supported,
            label,
        }
    }

    pub fn parsed(&self) -> Result<SkEd25519PublicKey, String> {
        let pk = SkEd25519PublicKey::parse_openssh_line(&self.public_key)?;
        if pk.id() != self.id {
            return Err(format!(
                "policy key id `{}` does not match public key blob `{}`",
                self.id,
                pk.id()
            ));
        }
        if pk.application != self.application {
            return Err(format!(
                "policy key `{}` application `{}` does not match key blob `{}`",
                self.id, self.application, pk.application
            ));
        }
        Ok(pk)
    }
}

/// Root-owned policy file stored at `/etc/summonr/presence-policy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresencePolicy {
    pub version: u32,
    pub core_ids: Vec<String>,
    pub keys: Vec<EnrolledKey>,
}

impl PresencePolicy {
    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!(
                "unsupported presence policy version {}; expected 1",
                self.version
            ));
        }
        if self.core_ids.is_empty() || self.core_ids.iter().any(|c| c.trim().is_empty()) {
            return Err("presence policy must list at least one non-empty core_id".into());
        }
        let mut seen = std::collections::HashSet::new();
        for key in &self.keys {
            key.parsed()?;
            if !seen.insert(key.id.as_str()) {
                return Err(format!("duplicate key id `{}` in presence policy", key.id));
            }
        }
        Ok(())
    }

    pub fn governs_core(&self, core_id: &str) -> bool {
        self.core_ids.iter().any(|c| c == core_id)
    }
}

/// Where the core loads the presence policy from.
///
/// Production code always uses `PolicySource::system()` (`/etc/summonr/presence-policy`,
/// root-owned). There is intentionally no environment variable or config override:
/// only `#[cfg(test)]` code may construct an alternate source.
#[derive(Debug, Clone)]
pub struct PolicySource {
    path: PathBuf,
    require_root_owner: bool,
}

impl PolicySource {
    pub fn system() -> Self {
        Self {
            path: PathBuf::from(POLICY_PATH),
            require_root_owner: true,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(path: PathBuf, require_root_owner: bool) -> Self {
        Self {
            path,
            require_root_owner,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Result of inspecting the presence policy file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyLoad {
    Absent,
    Valid(PresencePolicy),
    Invalid(String),
}

/// Load and validate the presence policy file, checking parent directory,
/// ownership, permissions, and size via a single non-following file descriptor
/// (`O_NOFOLLOW | O_NONBLOCK` + `fstat`) to eliminate stat-then-read TOCTOU.
pub fn load_policy(source: &PolicySource) -> PolicyLoad {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let path = &source.path;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let pmeta = match std::fs::symlink_metadata(parent) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return PolicyLoad::Absent,
            Err(e) => {
                return PolicyLoad::Invalid(format!(
                    "cannot stat presence policy directory `{}`: {e}",
                    parent.display()
                ));
            }
        };
        if pmeta.file_type().is_symlink() || !pmeta.file_type().is_dir() {
            return PolicyLoad::Invalid(format!(
                "presence policy directory `{}` must be a real directory, not a symlink",
                parent.display()
            ));
        }
        if source.require_root_owner && pmeta.uid() != 0 {
            return PolicyLoad::Invalid(format!(
                "presence policy directory `{}` must be owned by root (uid 0), found uid {}",
                parent.display(),
                pmeta.uid()
            ));
        }
        let pmode = pmeta.mode() & 0o777;
        if pmode & 0o022 != 0 {
            return PolicyLoad::Invalid(format!(
                "presence policy directory `{}` must not be group- or world-writable (mode {:04o})",
                parent.display(),
                pmode
            ));
        }
    }

    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return PolicyLoad::Absent,
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return PolicyLoad::Invalid(format!(
                "presence policy `{}` must be a regular file, not a symlink",
                path.display()
            ));
        }
        Err(e) => {
            return PolicyLoad::Invalid(format!(
                "cannot open presence policy `{}`: {e}",
                path.display()
            ));
        }
    };
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(e) => {
            return PolicyLoad::Invalid(format!(
                "cannot stat presence policy `{}`: {e}",
                path.display()
            ));
        }
    };
    if !meta.file_type().is_file() {
        return PolicyLoad::Invalid(format!(
            "presence policy `{}` must be a regular file, not a symlink or special file",
            path.display()
        ));
    }
    if source.require_root_owner && meta.uid() != 0 {
        return PolicyLoad::Invalid(format!(
            "presence policy `{}` must be owned by root (uid 0), found uid {}",
            path.display(),
            meta.uid()
        ));
    }
    let mode = meta.mode() & 0o777;
    if mode & 0o022 != 0 {
        return PolicyLoad::Invalid(format!(
            "presence policy `{}` must not be group- or world-writable (mode {:04o})",
            path.display(),
            mode
        ));
    }
    if meta.len() > MAX_POLICY_BYTES {
        return PolicyLoad::Invalid(format!(
            "presence policy `{}` exceeds maximum size ({} > {} bytes)",
            path.display(),
            meta.len(),
            MAX_POLICY_BYTES
        ));
    }
    let mut buf = Vec::new();
    if let Err(e) = file.take(MAX_POLICY_BYTES + 1).read_to_end(&mut buf) {
        return PolicyLoad::Invalid(format!(
            "cannot read presence policy `{}`: {e}",
            path.display()
        ));
    }
    if buf.len() as u64 > MAX_POLICY_BYTES {
        return PolicyLoad::Invalid(format!(
            "presence policy `{}` exceeds maximum size ({} bytes)",
            path.display(),
            MAX_POLICY_BYTES
        ));
    }
    let raw = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => {
            return PolicyLoad::Invalid(format!(
                "presence policy `{}` is not valid UTF-8: {e}",
                path.display()
            ));
        }
    };
    let policy: PresencePolicy = match serde_json::from_str(&raw) {
        Ok(p) => p,
        Err(e) => {
            return PolicyLoad::Invalid(format!(
                "presence policy `{}` is invalid JSON: {e}",
                path.display()
            ));
        }
    };
    if let Err(e) = policy.validate() {
        return PolicyLoad::Invalid(format!(
            "presence policy `{}` failed validation: {e}",
            path.display()
        ));
    }
    PolicyLoad::Valid(policy)
}

/// Atomically write `policy` to `path` with mode `0644` using an exclusive,
/// non-following temp file (`O_CREAT | O_EXCL | O_NOFOLLOW | O_NONBLOCK`)
/// and `sync_all()` before rename.
pub fn write_policy_atomic(path: &Path, policy: &PresencePolicy) -> Result<(), String> {
    use rand_core::RngCore;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    policy.validate()?;
    let parent = path
        .parent()
        .ok_or_else(|| format!("policy path `{}` has no parent directory", path.display()))?;
    if !parent.as_os_str().is_empty() {
        match std::fs::symlink_metadata(parent) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(format!(
                        "policy parent `{}` must be a real directory, not a symlink",
                        parent.display()
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create `{}`: {e}", parent.display()))?;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755));
            }
            Err(e) => return Err(format!("cannot stat `{}`: {e}", parent.display())),
        }
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to overwrite symlink policy path `{}`",
                path.display()
            ));
        }
    }
    let bytes = serde_json::to_string_pretty(policy)
        .map_err(|e| format!("cannot serialize presence policy: {e}"))?;
    let payload = format!("{bytes}\n");
    if payload.len() as u64 > MAX_POLICY_BYTES {
        return Err(format!(
            "serialized presence policy exceeds maximum size ({} > {} bytes)",
            payload.len(),
            MAX_POLICY_BYTES
        ));
    }

    let mut rand_bytes = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut rand_bytes);
    let tmp = parent.join(format!(
        ".presence-policy.tmp.{}.{}",
        std::process::id(),
        crate::util::hex(&rand_bytes)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&tmp)
        .map_err(|e| format!("cannot create `{}`: {e}", tmp.display()))?;
    // Ensure mode is 0o644 even under restrictive umasks, without loosening group/other write.
    if let Err(e) = file.set_permissions(std::fs::Permissions::from_mode(0o644)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot chmod `{}`: {e}", tmp.display()));
    }
    if let Err(e) = file.write_all(payload.as_bytes()).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write `{}`: {e}", tmp.display()));
    }
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot install `{}`: {e}", path.display())
    })?;
    Ok(())
}

/// Parsed fields of an OpenSSH SSHSIG over `sk-ssh-ed25519@openssh.com`.
#[derive(Debug, Clone)]
pub struct ParsedSshSig {
    pub public_key: SkEd25519PublicKey,
    pub namespace: String,
    pub reserved: Vec<u8>,
    pub hash_algorithm: String,
    pub signature: [u8; 64],
    pub flags: u8,
    pub counter: u32,
}

/// Verified presence signature metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPresence {
    pub key_id: String,
    pub flags: u8,
    pub counter: u32,
}

/// Parse an ASCII-armored OpenSSH SSHSIG (`-----BEGIN SSH SIGNATURE-----`).
pub fn parse_sshsig(armored: &str) -> Result<ParsedSshSig, String> {
    if armored.len() > MAX_SSHSIG_BYTES {
        return Err(format!(
            "SSHSIG input exceeds maximum size ({} > {} bytes)",
            armored.len(),
            MAX_SSHSIG_BYTES
        ));
    }
    let mut in_body = false;
    let mut b64 = String::new();
    let mut found_end = false;
    for line in armored.lines() {
        let trimmed = line.trim();
        if !in_body && !found_end {
            if trimmed.is_empty() {
                continue;
            }
            if trimmed == "-----BEGIN SSH SIGNATURE-----" {
                in_body = true;
                continue;
            }
            return Err("invalid SSHSIG armor: unexpected text before BEGIN SSH SIGNATURE".into());
        }
        if found_end {
            if !trimmed.is_empty() {
                return Err("invalid SSHSIG armor: unexpected text after END SSH SIGNATURE".into());
            }
            continue;
        }
        if trimmed == "-----BEGIN SSH SIGNATURE-----" {
            return Err("invalid SSHSIG armor: duplicate BEGIN SSH SIGNATURE marker".into());
        }
        if trimmed == "-----END SSH SIGNATURE-----" {
            in_body = false;
            found_end = true;
            continue;
        }
        if !trimmed.is_empty() {
            b64.push_str(trimmed);
        }
    }
    if in_body || !found_end {
        return Err("invalid SSHSIG armor: missing BEGIN/END SSH SIGNATURE markers".into());
    }
    let raw = B64
        .decode(&b64)
        .map_err(|e| format!("invalid base64 in SSHSIG: {e}"))?;

    if raw.len() < 6 || &raw[..6] != b"SSHSIG" {
        return Err("invalid SSHSIG magic preamble".into());
    }
    let mut cur = &raw[6..];
    let version = read_u32(&mut cur, "SSHSIG version")?;
    if version != 1 {
        return Err(format!("unsupported SSHSIG version {version}; expected 1"));
    }
    let pk_blob = read_ssh_bytes(&mut cur, "SSHSIG publickey")?;
    let public_key = SkEd25519PublicKey::parse_blob(pk_blob)?;
    let namespace = read_ssh_str(&mut cur, "SSHSIG namespace")?.to_string();
    let reserved = read_ssh_bytes(&mut cur, "SSHSIG reserved")?.to_vec();
    if !reserved.is_empty() {
        return Err(format!(
            "unsupported non-empty SSHSIG reserved field ({} bytes)",
            reserved.len()
        ));
    }
    let hash_algorithm = read_ssh_str(&mut cur, "SSHSIG hash_algorithm")?.to_string();
    if !matches!(hash_algorithm.as_str(), "sha512" | "sha256") {
        return Err(format!(
            "unsupported SSHSIG hash algorithm `{hash_algorithm}`; expected sha512 or sha256"
        ));
    }
    let sig_blob = read_ssh_bytes(&mut cur, "SSHSIG signature")?;
    if !cur.is_empty() {
        return Err(format!("trailing {} bytes in SSHSIG", cur.len()));
    }

    let mut scur = sig_blob;
    let sig_algo = read_ssh_str(&mut scur, "signature algorithm")?;
    if sig_algo != SK_ED25519_TYPE {
        return Err(format!(
            "unsupported signature algorithm `{sig_algo}`; expected `{SK_ED25519_TYPE}`"
        ));
    }
    let sig_bytes = read_ssh_bytes(&mut scur, "ed25519 signature")?;
    let signature: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| format!("ed25519 signature must be 64 bytes, got {}", sig_bytes.len()))?;
    let flags = read_u8(&mut scur, "sk flags")?;
    let counter = read_u32(&mut scur, "sk counter")?;
    if !scur.is_empty() {
        return Err(format!(
            "trailing {} bytes in sk-ssh-ed25519 signature blob",
            scur.len()
        ));
    }

    Ok(ParsedSshSig {
        public_key,
        namespace,
        reserved,
        hash_algorithm,
        signature,
        flags,
        counter,
    })
}

/// Build the OpenSSH `PROTOCOL.sshsig` message-to-sign blob.
fn sshsig_blob_to_sign(
    namespace: &str,
    reserved: &[u8],
    hash_algorithm: &str,
    message: &[u8],
) -> Result<Vec<u8>, String> {
    let msg_hash: Vec<u8> = match hash_algorithm {
        "sha512" => Sha512::digest(message).to_vec(),
        "sha256" => Sha256::digest(message).to_vec(),
        other => return Err(format!("unsupported SSHSIG hash algorithm `{other}`")),
    };
    let mut out = Vec::new();
    out.extend_from_slice(b"SSHSIG");
    write_ssh_bytes(&mut out, namespace.as_bytes());
    write_ssh_bytes(&mut out, reserved);
    write_ssh_bytes(&mut out, hash_algorithm.as_bytes());
    write_ssh_bytes(&mut out, &msg_hash);
    Ok(out)
}

/// Build the 69-byte OpenSSH `PROTOCOL.u2f` Ed25519 payload signed by the SK key:
/// `SHA256(application) || flags || be32(counter) || SHA256(blob_to_sign)`.
fn sk_signed_payload(application: &str, flags: u8, counter: u32, blob_to_sign: &[u8]) -> [u8; 69] {
    let mut out = [0u8; 69];
    out[0..32].copy_from_slice(&Sha256::digest(application.as_bytes()));
    out[32] = flags;
    out[33..37].copy_from_slice(&counter.to_be_bytes());
    out[37..69].copy_from_slice(&Sha256::digest(blob_to_sign));
    out
}

/// Verify an SSHSIG against a single enrolled key (signature, namespace,
/// application, UP flag, and UV flag when `key.verify_required`).
pub fn verify_with_key(
    armored: &str,
    message: &[u8],
    expected_namespace: &str,
    key: &EnrolledKey,
) -> Result<VerifiedPresence, String> {
    let parsed = parse_sshsig(armored)?;
    if !parsed.reserved.is_empty() {
        return Err("SSHSIG reserved field must be empty".into());
    }
    if parsed.namespace != expected_namespace {
        return Err(format!(
            "wrong SSHSIG namespace `{}`; expected `{expected_namespace}`",
            parsed.namespace
        ));
    }
    let expected_pk = key.parsed()?;
    if parsed.public_key.key_bytes != expected_pk.key_bytes {
        return Err("signature public key does not match enrolled key".into());
    }
    if parsed.public_key.application != key.application {
        return Err(format!(
            "signature application `{}` does not match enrolled application `{}`",
            parsed.public_key.application, key.application
        ));
    }
    if parsed.flags & SSH_SK_USER_PRESENCE_REQD == 0 {
        return Err("signature lacks required user-presence (UP) flag".into());
    }
    if key.verify_required && (parsed.flags & SSH_SK_USER_VERIFICATION_REQD == 0) {
        return Err(format!(
            "key `{}` requires user-verification (UV) flag, which is not set",
            key.id
        ));
    }

    let blob = sshsig_blob_to_sign(
        &parsed.namespace,
        &parsed.reserved,
        &parsed.hash_algorithm,
        message,
    )?;
    let sk_payload = sk_signed_payload(&key.application, parsed.flags, parsed.counter, &blob);
    let vk = VerifyingKey::from_bytes(&expected_pk.key_bytes)
        .map_err(|e| format!("invalid verifying key: {e}"))?;
    let sig = Signature::from_bytes(&parsed.signature);
    vk.verify_strict(&sk_payload, &sig)
        .map_err(|_| "ed25519-sk signature verification failed".to_string())?;

    Ok(VerifiedPresence {
        key_id: key.id.clone(),
        flags: parsed.flags,
        counter: parsed.counter,
    })
}

/// Verify an SSHSIG against any matching enrolled key in `policy`.
pub fn verify_against_policy(
    armored: &str,
    message: &[u8],
    expected_namespace: &str,
    policy: &PresencePolicy,
) -> Result<(VerifiedPresence, EnrolledKey), String> {
    let parsed = parse_sshsig(armored)?;
    let key_id = parsed.public_key.id();
    let enrolled = policy
        .keys
        .iter()
        .find(|k| k.id == key_id)
        .ok_or_else(|| format!("signing key `{key_id}` is not enrolled in presence policy"))?;
    let verified = verify_with_key(armored, message, expected_namespace, enrolled)?;
    Ok((verified, enrolled.clone()))
}

/// Check the FIDO2 signature counter against the previously recorded counter.
///
/// - When `counter_supported` is `true`, counters must be strictly increasing,
///   and a counter of 0 on first use is refused.
/// - When `counter_supported` is `false`, a non-increasing 0 or 1 counter is
///   permitted (some authenticators do not implement monotonic counters), while
///   still refusing backwards jumps from counters > 1.
pub fn check_counter(
    counter: u32,
    last_counter: Option<u32>,
    counter_supported: bool,
) -> Result<(), String> {
    if counter_supported {
        if let Some(prev) = last_counter {
            if counter <= prev {
                return Err(format!(
                    "non-increasing signature counter ({counter} <= {prev}); possible replay or cloned key"
                ));
            }
        } else if counter == 0 {
            return Err(
                "signature counter is 0 on a key enrolled with counter support; re-enrol with counter-unsupported if this key has no counter"
                    .into(),
            );
        }
    } else if let Some(prev) = last_counter {
        if prev > 1 && counter < prev {
            return Err(format!(
                "out-of-order signature counter ({counter} < {prev})"
            ));
        }
    }
    Ok(())
}

fn read_u8(cur: &mut &[u8], what: &str) -> Result<u8, String> {
    if cur.is_empty() {
        return Err(format!("unexpected EOF reading {what}"));
    }
    let b = cur[0];
    *cur = &cur[1..];
    Ok(b)
}

fn read_u32(cur: &mut &[u8], what: &str) -> Result<u32, String> {
    if cur.len() < 4 {
        return Err(format!("unexpected EOF reading {what}"));
    }
    let n = u32::from_be_bytes([cur[0], cur[1], cur[2], cur[3]]);
    *cur = &cur[4..];
    Ok(n)
}

fn read_ssh_bytes<'a>(cur: &mut &'a [u8], what: &str) -> Result<&'a [u8], String> {
    let len = read_u32(cur, what)? as usize;
    if cur.len() < len {
        return Err(format!(
            "unexpected EOF reading {what} (need {len} bytes, have {})",
            cur.len()
        ));
    }
    let (head, tail) = cur.split_at(len);
    *cur = tail;
    Ok(head)
}

fn read_ssh_str<'a>(cur: &mut &'a [u8], what: &str) -> Result<&'a str, String> {
    let bytes = read_ssh_bytes(cur, what)?;
    std::str::from_utf8(bytes).map_err(|_| format!("{what} is not valid UTF-8"))
}

fn write_u32(out: &mut Vec<u8>, n: u32) {
    out.extend_from_slice(&n.to_be_bytes());
}

fn write_ssh_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    write_u32(out, bytes.len() as u32);
    out.extend_from_slice(bytes);
}

#[cfg(test)]
pub(crate) mod test_vectors {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    /// Construct a software `sk-ssh-ed25519@openssh.com` keypair for tests.
    pub(crate) struct TestSkKey {
        pub signing_key: SigningKey,
        pub pubkey: SkEd25519PublicKey,
    }

    impl TestSkKey {
        pub(crate) fn from_seed(seed: [u8; 32], application: &str) -> Self {
            let signing_key = SigningKey::from_bytes(&seed);
            let pk_bytes = signing_key.verifying_key().to_bytes();
            let mut blob = Vec::new();
            write_ssh_bytes(&mut blob, SK_ED25519_TYPE.as_bytes());
            write_ssh_bytes(&mut blob, &pk_bytes);
            write_ssh_bytes(&mut blob, application.as_bytes());
            let pubkey = SkEd25519PublicKey::parse_blob(&blob).unwrap();
            Self {
                signing_key,
                pubkey,
            }
        }

        pub(crate) fn enrolled(&self, verify_required: bool, counter_supported: bool) -> EnrolledKey {
            EnrolledKey::from_pubkey(&self.pubkey, verify_required, counter_supported, Some("test".into()))
        }

        /// Emit a valid OpenSSH SSHSIG armored signature with arbitrary flags and counter.
        pub(crate) fn sign(
            &self,
            namespace: &str,
            message: &[u8],
            flags: u8,
            counter: u32,
        ) -> String {
            self.sign_with_hash(namespace, "sha512", message, flags, counter)
        }

        pub(crate) fn sign_with_hash(
            &self,
            namespace: &str,
            hash_algo: &str,
            message: &[u8],
            flags: u8,
            counter: u32,
        ) -> String {
            let blob_to_sign = sshsig_blob_to_sign(namespace, &[], hash_algo, message).unwrap();
            let sk_payload =
                sk_signed_payload(&self.pubkey.application, flags, counter, &blob_to_sign);
            let raw_sig = self.signing_key.sign(&sk_payload).to_bytes();

            let mut sig_blob = Vec::new();
            write_ssh_bytes(&mut sig_blob, SK_ED25519_TYPE.as_bytes());
            write_ssh_bytes(&mut sig_blob, &raw_sig);
            sig_blob.push(flags);
            write_u32(&mut sig_blob, counter);

            let mut frame = Vec::new();
            frame.extend_from_slice(b"SSHSIG");
            write_u32(&mut frame, 1);
            write_ssh_bytes(&mut frame, &self.pubkey.raw_blob);
            write_ssh_bytes(&mut frame, namespace.as_bytes());
            write_ssh_bytes(&mut frame, &[]);
            write_ssh_bytes(&mut frame, hash_algo.as_bytes());
            write_ssh_bytes(&mut frame, &sig_blob);

            let b64 = B64.encode(&frame);
            let mut armored = String::from("-----BEGIN SSH SIGNATURE-----\n");
            for chunk in b64.as_bytes().chunks(70) {
                armored.push_str(std::str::from_utf8(chunk).unwrap());
                armored.push('\n');
            }
            armored.push_str("-----END SSH SIGNATURE-----\n");
            armored
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_vectors::TestSkKey;
    use super::*;

    #[test]
    fn verifies_valid_sha512_and_sha256_sk_signatures() {
        let key = TestSkKey::from_seed([7u8; 32], "ssh:summonr");
        let enrolled = key.enrolled(false, true);
        let msg = b"{\"act\":\"grant\",\"nonce\":\"abc\"}";

        let sig512 = key.sign(PRESENCE_NAMESPACE, msg, SSH_SK_USER_PRESENCE_REQD, 1);
        let v = verify_with_key(&sig512, msg, PRESENCE_NAMESPACE, &enrolled).unwrap();
        assert_eq!(v.key_id, enrolled.id);
        assert_eq!(v.counter, 1);
        assert_eq!(v.flags, SSH_SK_USER_PRESENCE_REQD);

        let sig256 = key.sign_with_hash(
            PRESENCE_NAMESPACE,
            "sha256",
            msg,
            SSH_SK_USER_PRESENCE_REQD | SSH_SK_USER_VERIFICATION_REQD,
            2,
        );
        let v2 = verify_with_key(&sig256, msg, PRESENCE_NAMESPACE, &enrolled).unwrap();
        assert_eq!(v2.counter, 2);
    }

    #[test]
    fn rejects_missing_up_uv_wrong_namespace_application_or_payload() {
        let key = TestSkKey::from_seed([9u8; 32], "ssh:summonr");
        let enrolled_up = key.enrolled(false, true);
        let enrolled_uv = key.enrolled(true, true);
        let msg = b"canonical-manifest";

        // Missing UP flag (0x00) must be refused.
        let no_up = key.sign(PRESENCE_NAMESPACE, msg, 0x00, 1);
        assert!(
            verify_with_key(&no_up, msg, PRESENCE_NAMESPACE, &enrolled_up)
                .unwrap_err()
                .contains("user-presence")
        );

        // Missing UV flag when verify_required is true must be refused.
        let only_up = key.sign(PRESENCE_NAMESPACE, msg, SSH_SK_USER_PRESENCE_REQD, 1);
        assert!(
            verify_with_key(&only_up, msg, PRESENCE_NAMESPACE, &enrolled_uv)
                .unwrap_err()
                .contains("user-verification")
        );
        // With UV set, it passes.
        let with_uv = key.sign(
            PRESENCE_NAMESPACE,
            msg,
            SSH_SK_USER_PRESENCE_REQD | SSH_SK_USER_VERIFICATION_REQD,
            1,
        );
        verify_with_key(&with_uv, msg, PRESENCE_NAMESPACE, &enrolled_uv).unwrap();

        // Wrong namespace must be refused.
        let wrong_ns = key.sign("other-namespace", msg, SSH_SK_USER_PRESENCE_REQD, 1);
        assert!(
            verify_with_key(&wrong_ns, msg, PRESENCE_NAMESPACE, &enrolled_up)
                .unwrap_err()
                .contains("namespace")
        );

        // Tampered message must be refused.
        assert!(
            verify_with_key(&only_up, b"tampered-manifest", PRESENCE_NAMESPACE, &enrolled_up)
                .is_err()
        );

        // Different application string must be refused.
        let other_app = TestSkKey::from_seed([9u8; 32], "ssh:other");
        let other_sig = other_app.sign(PRESENCE_NAMESPACE, msg, SSH_SK_USER_PRESENCE_REQD, 1);
        assert!(
            verify_with_key(&other_sig, msg, PRESENCE_NAMESPACE, &enrolled_up)
                .unwrap_err()
                .contains("application")
        );
    }

    #[test]
    fn rejects_non_ed25519_sk_public_keys() {
        assert!(
            SkEd25519PublicKey::parse_openssh_line("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI test")
                .unwrap_err()
                .contains("sk-ssh-ed25519@openssh.com")
        );
        assert!(
            SkEd25519PublicKey::parse_openssh_line("sk-ecdsa-sha2-nistp256@openssh.com AAAA test")
                .unwrap_err()
                .contains("sk-ssh-ed25519@openssh.com")
        );
    }

    #[test]
    fn counter_monotonicity_and_unsupported_policy() {
        // Counter-supported key: 0 on first use refused, 1 -> 2 passes, 2 -> 2 and 2 -> 1 refused.
        assert!(check_counter(0, None, true).is_err());
        assert!(check_counter(1, None, true).is_ok());
        assert!(check_counter(2, Some(1), true).is_ok());
        assert!(check_counter(2, Some(2), true).is_err());
        assert!(check_counter(1, Some(2), true).is_err());

        // Counter-unsupported key: 0 and 1 non-increasing allowed.
        assert!(check_counter(0, None, false).is_ok());
        assert!(check_counter(0, Some(0), false).is_ok());
        assert!(check_counter(1, Some(1), false).is_ok());
        // Still refuses backwards jump from > 1.
        assert!(check_counter(2, Some(5), false).is_err());
    }

    #[test]
    fn policy_file_rejects_non_root_group_writable_and_symlinks() {
        let dir = crate::store::test_support::TempDir::new("summonr-presence-policy");
        let path = dir.join("presence-policy");
        let key = TestSkKey::from_seed([3u8; 32], "ssh:");
        let policy = PresencePolicy {
            version: 1,
            core_ids: vec!["core-1".into()],
            keys: vec![key.enrolled(false, true)],
        };
        write_policy_atomic(&path, &policy).unwrap();

        // When require_root_owner is true and test runs as non-root, must refuse.
        if unsafe { libc::geteuid() } != 0 {
            match load_policy(&PolicySource::for_test(path.clone(), true)) {
                PolicyLoad::Invalid(msg) => assert!(msg.contains("root"), "{msg}"),
                other => panic!("expected Invalid(root), got {other:?}"),
            }
        }

        // With require_root_owner=false and mode 0644, loads cleanly.
        assert_eq!(
            load_policy(&PolicySource::for_test(path.clone(), false)),
            PolicyLoad::Valid(policy.clone())
        );

        // Group-writable (0664) must be refused.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o664)).unwrap();
        match load_policy(&PolicySource::for_test(path.clone(), false)) {
            PolicyLoad::Invalid(msg) => assert!(msg.contains("group- or world-writable"), "{msg}"),
            other => panic!("expected Invalid(writable), got {other:?}"),
        }

        // World-writable (0646) must be refused.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o646)).unwrap();
        match load_policy(&PolicySource::for_test(path.clone(), false)) {
            PolicyLoad::Invalid(msg) => assert!(msg.contains("group- or world-writable"), "{msg}"),
            other => panic!("expected Invalid(writable), got {other:?}"),
        }

        // Symlink must be refused.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let link = dir.join("policy-link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        match load_policy(&PolicySource::for_test(link, false)) {
            PolicyLoad::Invalid(msg) => assert!(msg.contains("symlink"), "{msg}"),
            other => panic!("expected Invalid(symlink), got {other:?}"),
        }
    }

    #[test]
    fn bb_r17_0001_presence_hardening() {
        // 1. Oversized SSHSIG rejected before decode.
        let huge = format!(
            "-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n",
            "A".repeat(MAX_SSHSIG_BYTES + 128)
        );
        assert!(parse_sshsig(&huge).unwrap_err().contains("maximum size"));

        // 2. Leading or trailing unauthenticated prose rejected.
        let key = TestSkKey::from_seed([11u8; 32], "ssh:summonr");
        let valid = key.sign(PRESENCE_NAMESPACE, b"msg", SSH_SK_USER_PRESENCE_REQD, 1);
        let with_lead = format!("unauthenticated header\n{valid}");
        assert!(parse_sshsig(&with_lead)
            .unwrap_err()
            .contains("before BEGIN"));
        let with_trail = format!("{valid}\nunauthenticated trailer\n");
        assert!(parse_sshsig(&with_trail)
            .unwrap_err()
            .contains("after END"));

        // 3. Non-empty reserved field rejected in parse_sshsig and verify_with_key.
        let msg = b"msg";
        let blob_to_sign = sshsig_blob_to_sign(PRESENCE_NAMESPACE, b"nonempty", "sha512", msg).unwrap();
        let sk_payload = sk_signed_payload(
            &key.pubkey.application,
            SSH_SK_USER_PRESENCE_REQD,
            1,
            &blob_to_sign,
        );
        let raw_sig = ed25519_dalek::Signer::sign(&key.signing_key, &sk_payload).to_bytes();
        let mut sig_blob = Vec::new();
        write_ssh_bytes(&mut sig_blob, SK_ED25519_TYPE.as_bytes());
        write_ssh_bytes(&mut sig_blob, &raw_sig);
        sig_blob.push(SSH_SK_USER_PRESENCE_REQD);
        write_u32(&mut sig_blob, 1);
        let mut frame = Vec::new();
        frame.extend_from_slice(b"SSHSIG");
        write_u32(&mut frame, 1);
        write_ssh_bytes(&mut frame, &key.pubkey.raw_blob);
        write_ssh_bytes(&mut frame, PRESENCE_NAMESPACE.as_bytes());
        write_ssh_bytes(&mut frame, b"nonempty");
        write_ssh_bytes(&mut frame, b"sha512");
        write_ssh_bytes(&mut frame, &sig_blob);
        let armored_reserved = format!(
            "-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n",
            B64.encode(&frame)
        );
        assert!(parse_sshsig(&armored_reserved)
            .unwrap_err()
            .contains("reserved"));
        assert!(verify_with_key(
            &armored_reserved,
            msg,
            PRESENCE_NAMESPACE,
            &key.enrolled(false, true),
        )
        .is_err());

        // 4. write_policy_atomic refuses symlink destination and symlink parent; load_policy rejects oversized file.
        let dir = crate::store::test_support::TempDir::new("summonr-bb-r17-0001");
        let policy = PresencePolicy {
            version: 1,
            core_ids: vec!["core-1".into()],
            keys: vec![key.enrolled(false, true)],
        };
        let real_file = dir.join("real");
        let link_dest = dir.join("link-dest");
        std::os::unix::fs::symlink(&real_file, &link_dest).unwrap();
        assert!(write_policy_atomic(&link_dest, &policy)
            .unwrap_err()
            .contains("symlink"));

        let oversized = dir.join("oversized-policy");
        std::fs::write(&oversized, vec![b' '; (MAX_POLICY_BYTES + 16) as usize]).unwrap();
        std::fs::set_permissions(&oversized, std::fs::Permissions::from_mode(0o644)).unwrap();
        match load_policy(&PolicySource::for_test(oversized, false)) {
            PolicyLoad::Invalid(msg) => assert!(msg.contains("maximum size"), "{msg}"),
            other => panic!("expected Invalid(maximum size), got {other:?}"),
        }

        // 5. sign_with_ssh_keygen rejects option-like key paths.
        assert!(sign_with_ssh_keygen(Path::new("-oProxyCommand=evil"), "payload").is_err());
    }
}
