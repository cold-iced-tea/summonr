//! Built-in TLS server configuration and stream wrapper (via `rustls`) for
//! `summonr listen` and `summonr mcp http`.
use base64::Engine;
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
};
use rustls::{ClientConfig, RootCertStore, ServerConfig, ServerConnection, StreamOwned};
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

/// Maximum byte size accepted for a TLS certificate PEM file (1 MiB).
const MAX_TLS_CERT_BYTES: u64 = 1024 * 1024;
/// Maximum byte size accepted for a TLS private key PEM file (256 KiB).
const MAX_TLS_KEY_BYTES: u64 = 256 * 1024;

fn zeroize_slice(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned, mutable reference to a `u8`.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

struct ZeroizingBytes(Vec<u8>);

impl ZeroizingBytes {
    fn into_vec(mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        zeroize_slice(&mut self.0);
    }
}

struct ZeroizingString(String);

impl ZeroizingString {
    fn clear_zeroized(&mut self) {
        // SAFETY: zeroing all bytes of a String and immediately clearing its length
        // leaves a valid empty UTF-8 String.
        unsafe {
            zeroize_slice(self.0.as_bytes_mut());
        }
        self.0.clear();
    }
}

impl Drop for ZeroizingString {
    fn drop(&mut self) {
        self.clear_zeroized();
    }
}

pub enum NetStream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ServerConnection, TcpStream>>),
}

impl NetStream {
    pub fn wrap(stream: TcpStream, tls: Option<&Arc<ServerConfig>>) -> io::Result<Self> {
        match tls {
            Some(cfg) => {
                let conn = ServerConnection::new(cfg.clone())
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
                Ok(Self::Tls(Box::new(StreamOwned::new(conn, stream))))
            }
            None => Ok(Self::Plain(stream)),
        }
    }

    pub fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.set_read_timeout(dur),
            Self::Tls(s) => s.sock.set_read_timeout(dur),
        }
    }

    pub fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.set_write_timeout(dur),
            Self::Tls(s) => s.sock.set_write_timeout(dur),
        }
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        match self {
            Self::Plain(s) => s.peer_addr(),
            Self::Tls(s) => s.sock.peer_addr(),
        }
    }
}

impl Read for NetStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for NetStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

fn read_bounded_pem(
    path: &str,
    max_bytes: u64,
    require_private_perms: bool,
    kind: &str,
) -> Result<ZeroizingString, String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("cannot open {kind} {path}: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat {kind} {path}: {e}"))?;
    if !meta.file_type().is_file() {
        return Err(format!("{kind} {path} must be a regular file"));
    }
    #[cfg(unix)]
    if require_private_perms {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "{kind} {path} has unsafe permissions {mode:04o}; expected owner-only (e.g. 0600)"
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = require_private_perms;

    if meta.len() > max_bytes {
        return Err(format!(
            "{kind} {path} exceeds maximum allowed size of {max_bytes} bytes"
        ));
    }
    let mut raw = ZeroizingBytes(Vec::new());
    file.take(max_bytes + 1)
        .read_to_end(&mut raw.0)
        .map_err(|e| format!("cannot read {kind} {path}: {e}"))?;
    if raw.0.len() as u64 > max_bytes {
        return Err(format!(
            "{kind} {path} exceeds maximum allowed size of {max_bytes} bytes"
        ));
    }
    let owned = std::mem::take(&mut raw.0);
    match String::from_utf8(owned) {
        Ok(s) => Ok(ZeroizingString(s)),
        Err(e) => {
            let mut bytes = e.into_bytes();
            zeroize_slice(&mut bytes);
            Err(format!("{kind} {path} is not valid UTF-8 PEM"))
        }
    }
}

fn pem_blocks(pem: &str) -> Result<Vec<(String, ZeroizingBytes)>, String> {
    let mut blocks = Vec::new();
    let mut current_label: Option<String> = None;
    let mut b64 = ZeroizingString(String::new());
    for line in pem.lines() {
        let t = line.trim();
        if let Some(rest) = t
            .strip_prefix("-----BEGIN ")
            .and_then(|s| s.strip_suffix("-----"))
        {
            if current_label.is_some() {
                return Err("nested or unterminated PEM BEGIN header".into());
            }
            if rest.is_empty() {
                return Err("empty PEM BEGIN label".into());
            }
            current_label = Some(rest.to_string());
            b64.clear_zeroized();
        } else if let Some(end_label) = t
            .strip_prefix("-----END ")
            .and_then(|s| s.strip_suffix("-----"))
        {
            let Some(label) = current_label.take() else {
                return Err(format!(
                    "orphan PEM END header `{end_label}` without matching BEGIN"
                ));
            };
            if end_label != label {
                return Err(format!("mismatched PEM end label `{end_label}`"));
            }
            if b64.0.is_empty() {
                return Err(format!("empty PEM block `{label}`"));
            }
            let der = base64::engine::general_purpose::STANDARD
                .decode(b64.0.as_bytes())
                .map_err(|e| format!("invalid base64 in PEM block `{label}`: {e}"))?;
            blocks.push((label, ZeroizingBytes(der)));
            b64.clear_zeroized();
        } else if t.starts_with("-----BEGIN ") || t.starts_with("-----END ") {
            return Err("malformed PEM boundary line".into());
        } else if current_label.is_some() {
            b64.0.push_str(t);
        }
    }
    if current_label.is_some() {
        return Err("unterminated PEM block".into());
    }
    Ok(blocks)
}

fn plaintext_refusal_message(addr: &str) -> String {
    format!(
        "refusing to listen without TLS on non-loopback address `{addr}`; configure `tls: {{cert, key}}` in config.yaml, or bind to a loopback address (such as 127.0.0.1)"
    )
}

/// Refuse unencrypted binds on non-loopback addresses when TLS is not configured.
///
/// Checks literal socket addresses and any DNS-resolved addresses before binding.
/// Unresolvable/malformed addresses are left to `TcpListener::bind` to report,
/// and callers must also invoke [`require_tls_for_listener`] immediately after
/// binding to prevent DNS-change races.
pub fn require_tls_for_bind_addr(addr: &str, has_tls: bool) -> Result<(), String> {
    if has_tls {
        return Ok(());
    }
    if let Ok(sa) = addr.parse::<SocketAddr>() {
        if sa.ip().is_loopback() {
            return Ok(());
        }
        return Err(plaintext_refusal_message(addr));
    }
    if let Ok(addrs) = addr.to_socket_addrs() {
        let resolved: Vec<SocketAddr> = addrs.collect();
        if !resolved.is_empty() && !resolved.iter().all(|sa| sa.ip().is_loopback()) {
            return Err(plaintext_refusal_message(addr));
        }
    }
    Ok(())
}

/// Post-bind check ensuring an unencrypted listener actually bound a loopback address.
pub fn require_tls_for_listener(
    listener: &TcpListener,
    addr: &str,
    has_tls: bool,
) -> Result<(), String> {
    if has_tls {
        return Ok(());
    }
    match listener.local_addr() {
        Ok(sa) if sa.ip().is_loopback() => Ok(()),
        _ => Err(plaintext_refusal_message(addr)),
    }
}

/// A client that trusts the one certificate in a PEM file and nothing else.
/// The file must hold that certificate alone: a second one would widen what a
/// peer's name accepts without the setting saying so. Names, dates and
/// signatures are checked as for any other certificate.
pub fn load_client_config(ca_path: &str) -> Result<Arc<ClientConfig>, String> {
    let pem = read_bounded_pem(ca_path, MAX_TLS_CERT_BYTES, false, "peer certificate")?;
    let blocks = pem_blocks(&pem.0)?;
    let count = blocks.len();
    let mut blocks = blocks.into_iter();
    let der = match (blocks.next(), count) {
        (Some((label, der)), 1) if label == "CERTIFICATE" => CertificateDer::from(der.into_vec()),
        (Some((label, _)), 1) => {
            return Err(format!("{ca_path} must hold one CERTIFICATE, but holds a `{label}` block"))
        }
        _ => return Err(format!("{ca_path} must hold exactly one certificate and nothing else, but holds {count} PEM blocks")),
    };
    let mut roots = RootCertStore::empty();
    roots.add(der).map_err(|e| format!("invalid certificate in {ca_path}: {e}"))?;
    Ok(Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth()))
}

pub fn load_server_config(cert_path: &str, key_path: &str) -> Result<Arc<ServerConfig>, String> {
    let cert_pem = read_bounded_pem(cert_path, MAX_TLS_CERT_BYTES, false, "TLS certificate")?;
    let key_pem = read_bounded_pem(key_path, MAX_TLS_KEY_BYTES, true, "TLS private key")?;
    let certs: Vec<CertificateDer<'static>> = pem_blocks(&cert_pem.0)?
        .into_iter()
        .filter(|(label, _)| label == "CERTIFICATE")
        .map(|(_, der)| CertificateDer::from(der.into_vec()))
        .collect();
    if certs.is_empty() {
        return Err(format!("no CERTIFICATE block found in {cert_path}"));
    }
    let mut keys: Vec<PrivateKeyDer<'static>> = Vec::new();
    for (label, der) in pem_blocks(&key_pem.0)? {
        match label.as_str() {
            "PRIVATE KEY" => keys.push(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                der.into_vec(),
            ))),
            "RSA PRIVATE KEY" => keys.push(PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(
                der.into_vec(),
            ))),
            "EC PRIVATE KEY" => keys.push(PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(
                der.into_vec(),
            ))),
            _ => {}
        }
    }
    if keys.is_empty() {
        return Err(format!("no private key block found in {key_path}"));
    }
    if keys.len() > 1 {
        return Err(format!(
            "ambiguous TLS private key file {key_path}: found {} private key blocks",
            keys.len()
        ));
    }
    let key = keys.pop().expect("keys has len 1");
    let cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("invalid TLS certificate/key: {e}"))?;
    Ok(Arc::new(cfg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pem_parser_extracts_blocks_and_rejects_unterminated() {
        let sample = "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n";
        let blocks = pem_blocks(sample).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].0, "CERTIFICATE");
        assert_eq!(blocks[0].1 .0, vec![1, 2, 3]);
        assert!(pem_blocks("-----BEGIN PRIVATE KEY-----\nAQID\n").is_err());
    }

    #[test]
    fn pem_parser_rejects_nested_begin_and_orphan_end_and_malformed_headers() {
        let nested = "-----BEGIN CERTIFICATE-----\nAQID\n-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n";
        assert!(pem_blocks(nested).is_err());

        let orphan_end = "-----END CERTIFICATE-----\n";
        assert!(pem_blocks(orphan_end).is_err());

        let malformed = "-----BEGIN CERTIFICATE\nAQID\n-----END CERTIFICATE-----\n";
        assert!(pem_blocks(malformed).is_err());

        let empty = "-----BEGIN PRIVATE KEY-----\n-----END PRIVATE KEY-----\n";
        assert!(pem_blocks(empty).is_err());
    }

    #[test]
    fn load_server_config_rejects_oversized_and_multi_key_and_unsafe_perms() {
        let dir = std::env::temp_dir().join(format!(
            "summonr-tls-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cert_path = dir.join("cert.pem");
        let key_path = dir.join("key.pem");
        std::fs::write(
            &cert_path,
            "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        std::fs::write(
            &key_path,
            "-----BEGIN PRIVATE KEY-----\nAQID\n-----END PRIVATE KEY-----\n\
             -----BEGIN PRIVATE KEY-----\nBAUG\n-----END PRIVATE KEY-----\n",
        )
        .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // World-readable private key (0644) must be rejected.
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let err = load_server_config(
                cert_path.to_str().unwrap(),
                key_path.to_str().unwrap(),
            )
            .unwrap_err();
            assert!(
                err.contains("unsafe permissions"),
                "expected unsafe permissions error, got: {err}"
            );

            // Tighten to 0600 -> multi-key PEM must be rejected.
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
            let err = load_server_config(
                cert_path.to_str().unwrap(),
                key_path.to_str().unwrap(),
            )
            .unwrap_err();
            assert!(
                err.contains("ambiguous TLS private key"),
                "expected ambiguous multi-key error, got: {err}"
            );

            // Symlinked key path must be rejected via O_NOFOLLOW.
            let sym_key = dir.join("key-link.pem");
            std::os::unix::fs::symlink(&key_path, &sym_key).unwrap();
            let err = load_server_config(
                cert_path.to_str().unwrap(),
                sym_key.to_str().unwrap(),
            )
            .unwrap_err();
            assert!(
                err.contains("cannot open"),
                "expected symlink open rejection, got: {err}"
            );

            // FIFO named pipe must be rejected immediately without blocking.
            let fifo_path = dir.join("key.fifo");
            let c_fifo = std::ffi::CString::new(fifo_path.to_str().unwrap()).unwrap();
            let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed");
            let err = load_server_config(
                cert_path.to_str().unwrap(),
                fifo_path.to_str().unwrap(),
            )
            .unwrap_err();
            assert!(
                err.contains("regular file"),
                "expected regular file rejection for FIFO, got: {err}"
            );
        }

        // Oversized cert file must be rejected.
        let big_cert = dir.join("big-cert.pem");
        std::fs::write(&big_cert, vec![b'A'; (MAX_TLS_CERT_BYTES as usize) + 1]).unwrap();
        let err = load_server_config(big_cert.to_str().unwrap(), key_path.to_str().unwrap())
            .unwrap_err();
        assert!(
            err.contains("exceeds maximum allowed size"),
            "expected size cap error, got: {err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn require_tls_allows_loopback_and_refuses_non_loopback_without_tls() {
        for ok in ["127.0.0.1:7744", "127.0.0.2:7744", "[::1]:7744", "localhost:7744"] {
            assert!(
                require_tls_for_bind_addr(ok, false).is_ok(),
                "loopback address {ok} should be allowed without TLS"
            );
        }
        for bad in [
            "0.0.0.0:7744",
            "[::]:7744",
            "192.0.2.10:7745",
            "[::ffff:127.0.0.1]:7744",
        ] {
            let err = require_tls_for_bind_addr(bad, false).unwrap_err();
            assert!(
                err.contains("tls: {cert, key}"),
                "refusal for {bad} must name tls config option: {err}"
            );
            assert!(
                require_tls_for_bind_addr(bad, true).is_ok(),
                "address {bad} must be allowed when TLS is configured"
            );
        }

        let loopback_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(require_tls_for_listener(&loopback_listener, "127.0.0.1:0", false).is_ok());
        let wildcard_listener = TcpListener::bind("0.0.0.0:0").unwrap();
        let err = require_tls_for_listener(&wildcard_listener, "0.0.0.0:0", false).unwrap_err();
        assert!(err.contains("tls: {cert, key}"), "{err}");
        assert!(require_tls_for_listener(&wildcard_listener, "0.0.0.0:0", true).is_ok());
    }
}
