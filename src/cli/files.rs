//! Bounded, fail-closed reads of CLI input files.
//!
//! A leaf module: it depends on no other CLI module, so command modules can
//! read input files without importing the output layer.
use summonr_core::rpc::RpcErr;

/// Hard byte cap for CLI input files (JSON/YAML definitions, foil/fault/candidate inputs).
pub(crate) const MAX_CLI_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Read a regular file into a UTF-8 string with a hard byte cap, refusing
/// symlinks (`O_NOFOLLOW`) and non-regular files (FIFOs, sockets, devices,
/// directories) fail-closed without blocking in `open()` (`O_NONBLOCK` +
/// `fstat` `is_file()`).
pub(crate) fn read_regular_file_to_string(path: &str, max_bytes: usize) -> Result<String, RpcErr> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                RpcErr::not_found(format!("cannot read `{path}`: {e}"))
            } else if e.raw_os_error() == Some(libc::ELOOP) {
                RpcErr::invalid(format!(
                    "`{path}` must be a regular file (refusing symlink)"
                ))
            } else {
                RpcErr::invalid(format!("cannot read `{path}`: {e}"))
            }
        })?;
    let meta = file
        .metadata()
        .map_err(|e| RpcErr::invalid(format!("cannot stat `{path}`: {e}")))?;
    if !meta.is_file() {
        return Err(RpcErr::invalid(format!(
            "`{path}` must be a regular file (refusing FIFO/device/directory)"
        )));
    }
    if meta.len() > max_bytes as u64 {
        return Err(RpcErr::invalid(format!(
            "`{path}` exceeds maximum allowed size of {max_bytes} bytes"
        )));
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| RpcErr::invalid(format!("cannot read `{path}`: {e}")))?;
    if buf.len() > max_bytes {
        return Err(RpcErr::invalid(format!(
            "`{path}` exceeds maximum allowed size of {max_bytes} bytes"
        )));
    }
    String::from_utf8(buf)
        .map_err(|e| RpcErr::invalid(format!("`{path}` is not valid UTF-8: {e}")))
}
