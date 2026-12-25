//! Host path resolution, config loading, OS helpers, and re-exports of pure
//! `summonr_proto::config` and `summonr_proto::util` helpers.

use std::path::PathBuf;

pub(crate) use summonr_proto::config::*;
pub(crate) use summonr_proto::util::*;

/// Per XDG Base Directory Specification, an `XDG_*` value is valid only if it
/// is non-empty and an absolute path; empty or relative values are ignored.
fn xdg_abs_path(raw: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let val = raw?;
    let path = PathBuf::from(val);
    (!path.as_os_str().is_empty() && path.is_absolute()).then_some(path)
}

fn xdg_abs_env(var: &str) -> Option<PathBuf> {
    xdg_abs_path(std::env::var_os(var))
}

fn resolve_paths_from_env(
    summonr_home: Option<std::ffi::OsString>,
    home_env: Option<std::ffi::OsString>,
    xdg_state: Option<std::ffi::OsString>,
    xdg_config: Option<std::ffi::OsString>,
    xdg_runtime: Option<std::ffi::OsString>,
) -> Result<Paths, crate::rpc::RpcErr> {
    if let Some(home) = summonr_home {
        let text = home.to_string_lossy();
        if text.trim().is_empty() {
            return Err(crate::rpc::RpcErr::invalid(
                "SUMMONR_HOME is set but empty; pass a directory path or unset SUMMONR_HOME",
            ));
        }
        let h = PathBuf::from(home);
        // A Unix socket path is limited to about 100 bytes. A deep home
        // keeps its socket in the user's runtime directory instead, under
        // a name derived from the home so two homes never share a core.
        let mut runtime = h.join("run");
        if runtime.join("core.sock").as_os_str().len() > 100 {
            if let Some(r) = xdg_abs_path(xdg_runtime) {
                runtime = r.join(format!(
                    "summonr-{}",
                    short_hash(&sha256_hex(h.to_string_lossy().as_bytes()), 12)
                ));
            }
        }
        let current = h.join("current");
        let has_current = match std::fs::symlink_metadata(&current) {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                return Err(crate::rpc::RpcErr::new(
                    "backend_unavailable",
                    8,
                    format!("cannot inspect {}: {e}", current.display()),
                ));
            }
        };
        let flat_state_meta = std::fs::symlink_metadata(h.join("state")).ok();
        let flat_config_meta = std::fs::symlink_metadata(h.join("config")).ok();
        let has_flat_state = flat_state_meta.is_some();
        let has_flat_config = flat_config_meta.is_some();
        if has_current && (has_flat_state || has_flat_config) {
            return Err(crate::rpc::RpcErr::new(
                "backend_unavailable",
                8,
                format!(
                    "ambiguous home {}: both current/ and flat state/ or config/ exist; refusing to guess layout",
                    h.display()
                ),
            ));
        }
        let (state, config) = if has_current {
            if !current.join("state").is_dir() || !current.join("config").is_dir() {
                return Err(crate::rpc::RpcErr::new(
                    "backend_unavailable",
                    8,
                    format!(
                        "half-migrated home {}: {} must contain both current/state and current/config; refusing to create a fresh DB or key",
                        h.display(),
                        current.display()
                    ),
                ));
            }
            (current.join("state"), current.join("config"))
        } else {
            // Refuse non-directory placeholders (e.g. root-owned 0000 regular files during transition).
            if flat_state_meta.as_ref().is_some_and(|m| !m.is_dir())
                || flat_config_meta.as_ref().is_some_and(|m| !m.is_dir())
            {
                return Err(crate::rpc::RpcErr::new(
                    "backend_unavailable",
                    8,
                    format!(
                        "home {} has a non-directory placeholder at state or config; refusing to open state",
                        h.display()
                    ),
                ));
            }
            (h.join("state"), h.join("config"))
        };
        return Ok(Paths {
            runtime,
            state,
            config,
        });
    }
    let home = xdg_abs_path(home_env).unwrap_or_else(|| PathBuf::from("."));
    let state = xdg_abs_path(xdg_state)
        .unwrap_or_else(|| home.join(".local/state"))
        .join("summonr");
    let config = xdg_abs_path(xdg_config)
        .unwrap_or_else(|| home.join(".config"))
        .join("summonr");
    let runtime = match xdg_abs_path(xdg_runtime) {
        Some(r) => r.join("summonr"),
        None => state.join("run"),
    };
    Ok(Paths {
        runtime,
        state,
        config,
    })
}

/// `SUMMONR_HOME` keeps everything under one directory (used by tests and
/// the demo). Otherwise the XDG locations apply. There is no shared /tmp
/// fallback for the socket.
pub fn resolve_paths() -> Result<Paths, crate::rpc::RpcErr> {
    resolve_paths_from_env(
        std::env::var_os("SUMMONR_HOME"),
        std::env::var_os("HOME"),
        std::env::var_os("XDG_STATE_HOME"),
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("XDG_RUNTIME_DIR"),
    )
}

/// Why a client may miss a core that is running: the core was started in a
/// login session and serves `$XDG_RUNTIME_DIR/summonr/core.sock`, but this
/// process has no `XDG_RUNTIME_DIR` (MCP clients often strip the
/// environment), so it looked under the state directory instead. `None`
/// unless the session socket is there to be named.
pub fn runtime_dir_hint() -> Option<String> {
    let home_set = std::env::var_os("SUMMONR_HOME").is_some();
    let xdg_set = xdg_abs_env("XDG_RUNTIME_DIR").is_some();
    let uid = unsafe { libc::getuid() };
    runtime_dir_hint_for(home_set, xdg_set, &PathBuf::from(format!("/run/user/{uid}")))
}

fn runtime_dir_hint_for(home_set: bool, xdg_set: bool, session: &std::path::Path) -> Option<String> {
    if home_set || xdg_set {
        return None;
    }
    let sock = session.join("summonr").join("core.sock");
    sock.exists().then(|| {
        format!(
            "XDG_RUNTIME_DIR is not set, but a core socket exists at {}; run this command with XDG_RUNTIME_DIR={} (an MCP client may need to be told to pass the variable through)",
            sock.display(),
            session.display()
        )
    })
}

/// `message`, followed by the runtime-directory hint when it applies.
pub fn with_runtime_dir_hint(message: String) -> String {
    match runtime_dir_hint() {
        Some(hint) => format!("{message}; {hint}"),
        None => message,
    }
}

/// Create `path` with mode `0o700` if absent, or tighten an existing directory
/// to `0o700` when group/other bits are set. Returns `Ok(true)` when an
/// existing directory had looser permissions and was tightened. Refuses symlinks.
pub fn ensure_private_dir(path: &std::path::Path) -> Result<bool, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
            Ok(false)
        }
        Err(e) => Err(format!("cannot stat {}: {e}", path.display())),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing to use symlink at {}", path.display()));
            }
            if !meta.is_dir() {
                return Err(format!("{} is not a directory", path.display()));
            }
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("cannot chmod {}: {e}", path.display()))?;
                return Ok(true);
            }
            Ok(false)
        }
    }
}

/// Tighten an existing file to `0o600` if group/other bits are set. Returns
/// `Ok(true)` when the file existed with looser permissions and was tightened.
/// Refuses symlinks and non-regular files.
pub fn tighten_private_file(path: &std::path::Path) -> Result<bool, String> {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot stat {}: {e}", path.display())),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing to tighten symlink at {}", path.display()));
            }
            if !meta.file_type().is_file() {
                return Err(format!(
                    "refusing to tighten non-regular file at {}",
                    path.display()
                ));
            }
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("cannot chmod {}: {e}", path.display()))?;
                return Ok(true);
            }
            Ok(false)
        }
    }
}

/// Entry returned by [`lookup_passwd`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswdEntry {
    pub uid: u32,
    pub gid: u32,
    pub home: String,
}

/// Look up an OS user in the passwd database via `getpwnam_r`.
/// Returns `Ok(None)` when no user with that name exists, or `Err` on invalid
/// input (e.g. interior NUL) or OS error.
pub fn lookup_passwd(user: &str) -> Result<Option<PasswdEntry>, String> {
    let cname =
        std::ffi::CString::new(user).map_err(|_| format!("invalid OS username `{user}`"))?;
    let mut buf_len = 4096usize;
    loop {
        let mut buf = vec![0u8; buf_len];
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut res: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `getpwnam_r` writes into our owned `pwd` and `buf`.
        let rc = unsafe {
            libc::getpwnam_r(
                cname.as_ptr(),
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut res,
            )
        };
        if rc == libc::ERANGE && buf_len < 1_048_576 {
            buf_len *= 2;
            continue;
        }
        if rc != 0 {
            return Err(format!(
                "getpwnam_r({user}) failed: {}",
                std::io::Error::from_raw_os_error(rc)
            ));
        }
        if res.is_null() {
            return Ok(None);
        }
        // SAFETY: `res` is non-null and points to initialized `pwd` whose
        // strings live inside `buf`.
        let entry = unsafe {
            let pw = &*res;
            let home = if pw.pw_dir.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(pw.pw_dir)
                    .to_string_lossy()
                    .into_owned()
            };
            PasswdEntry {
                uid: pw.pw_uid,
                gid: pw.pw_gid,
                home,
            }
        };
        return Ok(Some(entry));
    }
}

/// Non-blocking exclusive lock on `path` via `flock(LOCK_EX | LOCK_NB)`.
/// Returns `Ok(Some(file))` when acquired, `Ok(None)` when another process
/// holds it, or `Err` on I/O failure.
pub fn try_lock_file(
    path: &std::path::Path,
    create: bool,
) -> std::io::Result<Option<std::fs::File>> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let file = if create {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?
    } else {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?
    };
    // SAFETY: `file.as_raw_fd()` is a live open file descriptor owned by `file`.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(err)
    }
}

/// Maximum size in bytes allowed for `config.yaml` and sibling config/state files (1 MiB).
pub const MAX_CONFIG_BYTES: u64 = 1_048_576;

/// Read a bounded regular file without following symlinks (`O_NOFOLLOW`) or
/// blocking on FIFOs/devices (`O_NONBLOCK`). Returns `Ok(None)` when the file
/// does not exist.
pub fn read_bounded_regular_bytes(
    path: &std::path::Path,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to read symlink: {}", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!(
            "refusing to read non-regular file: {}",
            path.display()
        ));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let fd_meta = file
        .metadata()
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if !fd_meta.is_file() {
        return Err(format!(
            "refusing to read non-regular file: {}",
            path.display()
        ));
    }
    if fd_meta.len() > max_bytes {
        return Err(format!(
            "{} exceeds maximum allowed size ({max_bytes} bytes)",
            path.display()
        ));
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!(
            "{} exceeds maximum allowed size ({max_bytes} bytes)",
            path.display()
        ));
    }
    Ok(Some(buf))
}

/// Read a bounded UTF-8 regular file without following symlinks or blocking on FIFOs.
pub fn read_bounded_regular_string(
    path: &std::path::Path,
    max_bytes: u64,
) -> Result<Option<String>, String> {
    let Some(bytes) = read_bounded_regular_bytes(path, max_bytes)? else {
        return Ok(None);
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|e| format!("{} is not valid UTF-8: {e}", path.display()))
}

/// Open an existing directory with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`,
/// refusing symlinks and non-directories.
#[cfg(unix)]
pub fn open_dir_nofollow(dir: &std::path::Path) -> Result<std::fs::File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|e| format!("cannot inspect {}: {e}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!(
            "refusing to use non-directory or symlink at {}",
            dir.display()
        ));
    }
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|e| format!("cannot open directory {}: {e}", dir.display()))
}

pub fn load_config(paths: &Paths) -> Result<Config, String> {
    let p = paths.config.join("config.yaml");
    let cfg: Config = match read_bounded_regular_string(&p, MAX_CONFIG_BYTES)? {
        None => Config::default(),
        Some(s) if s.trim().is_empty() => Config::default(),
        Some(s) => serde_yaml::from_str(&s).map_err(|e| format!("{}: {e}", p.display()))?,
    };
    cfg.petition_expires(now_ms())
        .map_err(|e| format!("{}: {e}", p.display()))?;
    for (peer, tls) in &cfg.peer_tls {
        if !std::path::Path::new(&tls.ca).is_absolute() {
            return Err(format!("{}: peer_tls.{peer}.ca: `{}` must be an absolute path", p.display(), tls.ca));
        }
    }
    if let Some(auth) = &cfg.mcp_auth {
        if auth.issuer.trim().is_empty() || auth.audience.trim().is_empty() {
            return Err(format!(
                "{}: mcp_auth requires non-empty issuer and audience",
                p.display()
            ));
        }
        if auth.public_key.is_none() && auth.hs256_secret_env.is_none() {
            return Err(format!(
                "{}: mcp_auth requires public_key or hs256_secret_env",
                p.display()
            ));
        }
        if let Some(pk) = &auth.public_key {
            crate::keys::PublicKey::parse(pk)
                .map_err(|e| format!("{}: invalid mcp_auth.public_key: {e}", p.display()))?;
        }
    }
    if let Some(sight) = &cfg.sight {
        if sight.max_bytes.is_some_and(|b| b > DEFAULT_SIGHT_MAX_BYTES)
            || sight
                .max_per_step
                .is_some_and(|n| n > DEFAULT_SIGHT_MAX_PER_STEP)
        {
            return Err(format!(
                "{}: sight limits can only be lowered (max_bytes ≤ {DEFAULT_SIGHT_MAX_BYTES}, max_per_step ≤ {DEFAULT_SIGHT_MAX_PER_STEP})",
                p.display()
            ));
        }
    }
    if let Some(bytes) = cfg.limits.data_bytes {
        if !(MIN_DATA_BYTES..=MAX_DATA_BYTES).contains(&bytes) {
            return Err(format!(
                "{}: limits.data_bytes must be between {MIN_DATA_BYTES} (64 KiB) and {MAX_DATA_BYTES} (16 MiB), got {bytes}",
                p.display()
            ));
        }
    }
    for (name, provider) in &cfg.providers {
        if provider.attunement.is_some() && !matches!(provider.kind.as_str(), "openai" | "ollama") {
            return Err(format!(
                "{}: providers.{name}: attunement applies to openai and ollama providers",
                p.display()
            ));
        }
        if provider.context.keys().any(|k| k.trim().is_empty()) {
            return Err(format!(
                "{}: providers.{name}.context: model names must not be empty",
                p.display()
            ));
        }
        if provider.kind == "command" {
            if provider.max_output_tokens.is_some() {
                return Err(format!(
                    "{}: providers.{name}: max_output_tokens requires an HTTP model provider",
                    p.display()
                ));
            }
            if !provider.context.is_empty() {
                return Err(format!(
                    "{}: providers.{name}: context requires an HTTP model provider",
                    p.display()
                ));
            }
            crate::command_backend::validate(name, provider, &cfg)
                .map_err(|e| format!("{}: providers.{name}: {e}", p.display()))?;
        } else if provider.url.trim().is_empty() {
            return Err(format!(
                "{}: providers.{name}: `url` is required for kind `{}`",
                p.display(),
                provider.kind
            ));
        }
    }
    for model_id in &cfg.resident {
        let (provider, model) = crate::backend::split_model(model_id)
            .map_err(|e| format!("{}: resident: {e}", p.display()))?;
        if provider.trim().is_empty() || model.trim().is_empty() || model_id != model_id.trim() {
            return Err(format!(
                "{}: resident: model `{model_id}` must be written backend/model without surrounding whitespace",
                p.display()
            ));
        }
        let known_provider = matches!(provider, "ollama" | "openai" | "anthropic" | "mock")
            || cfg.providers.contains_key(provider);
        if !known_provider {
            return Err(format!(
                "{}: resident: unknown provider `{provider}` in `{model_id}`; use ollama/, openai/, anthropic/, mock/, or a provider configured in `providers:`",
                p.display()
            ));
        }
    }
    for (name, mcp) in &cfg.mcp_reagents {
        let has_cmd = !mcp.command.is_empty();
        let has_url = mcp.url.as_deref().is_some_and(|u| !u.trim().is_empty());
        if has_cmd == has_url {
            return Err(format!(
                "{}: mcp_reagents.{name}: specify either `command` (stdio) or `url` (remote HTTP), not both",
                p.display()
            ));
        }
        if let Some(raw_url) = &mcp.url {
            let parsed = url::Url::parse(raw_url).map_err(|e| {
                format!("{}: mcp_reagents.{name}: invalid `url`: {e}", p.display())
            })?;
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(format!(
                    "{}: mcp_reagents.{name}: `url` must not contain credentials (use `token_command`)",
                    p.display()
                ));
            }
            let is_loopback = matches!(
                parsed.host_str(),
                Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
            );
            if parsed.scheme() != "https" && !(parsed.scheme() == "http" && is_loopback) {
                return Err(format!(
                    "{}: mcp_reagents.{name}: `url` must use https:// (or loopback http:// for local tests)",
                    p.display()
                ));
            }
            if mcp.cwd.is_some() {
                return Err(format!(
                    "{}: mcp_reagents.{name}: `cwd` applies only to stdio `command` servers",
                    p.display()
                ));
            }
            for (header, value) in &mcp.headers {
                if let Err(why) = check_static_mcp_header(header, value) {
                    return Err(format!(
                        "{}: mcp_reagents.{name}.headers.{header}: {why}",
                        p.display()
                    ));
                }
            }
        } else if !mcp.token_command.is_empty()
            || !mcp.token_env.is_empty()
            || mcp.token_ttl_secs.is_some()
            || !mcp.headers.is_empty()
        {
            return Err(format!(
                "{}: mcp_reagents.{name}: `token_command`/`token_env`/`token_ttl_secs`/`headers` apply only to remote `url` servers",
                p.display()
            ));
        }
        if let Some(ttl) = mcp.token_ttl_secs {
            if ttl == 0 || ttl > 3600 {
                return Err(format!(
                    "{}: mcp_reagents.{name}: `token_ttl_secs` must be between 1 and 3600",
                    p.display()
                ));
            }
        }
        for (tname, tool) in &mcp.tools {
            if let Some(targets) = &tool.targets {
                validate_tool_targets(
                    &format!("{}: mcp_reagents.{name}.tools.{tname}.targets", p.display()),
                    &tool.effect,
                    targets,
                    None,
                )?;
            }
        }
    }
    for (name, wasm) in &cfg.wasm_reagents {
        for (tname, tool) in &wasm.tools {
            if let Some(targets) = &tool.targets {
                validate_tool_targets(
                    &format!("{}: wasm_reagents.{name}.tools.{tname}.targets", p.display()),
                    &tool.effect,
                    targets,
                    None,
                )?;
            }
        }
    }
    for (name, cmd) in &cfg.commands {
        if let Some(targets) = &cmd.targets {
            let mut declared: std::collections::BTreeSet<String> =
                cmd.params.keys().cloned().collect();
            if let Some(s) = &cmd.stdin {
                declared.insert(s.clone());
            }
            for arg in &cmd.args {
                let mut rest = arg.as_str();
                while let Some(start) = rest.find("${") {
                    let after = &rest[start + 2..];
                    if let Some(end) = after.find('}') {
                        declared.insert(after[..end].to_string());
                        rest = &after[end + 1..];
                    } else {
                        break;
                    }
                }
            }
            validate_tool_targets(
                &format!("{}: commands.{name}.targets", p.display()),
                &cmd.effect,
                targets,
                Some((name.as_str(), &declared)),
            )?;
        }
    }
    if let Some(colab) = &cfg.colab {
        match cfg.mcp_reagents.get(&colab.mcp) {
            Some(m) if m.url.as_deref().is_some_and(|u| !u.trim().is_empty()) => {
                if m.tools.contains_key("get_runtime") {
                    return Err(format!(
                        "{}: mcp_reagents.{}.tools must not expose `get_runtime` (colab keeps connectionInfo.token internal)",
                        p.display(),
                        colab.mcp
                    ));
                }
            }
            Some(_) => {
                return Err(format!(
                    "{}: colab.mcp `{}` must be a remote HTTP MCP reagent (`url:`)",
                    p.display(),
                    colab.mcp
                ));
            }
            None => {
                return Err(format!(
                    "{}: colab.mcp `{}` is not declared under `mcp_reagents`",
                    p.display(),
                    colab.mcp
                ));
            }
        }
        for (field, val) in [
            ("upload_root", &colab.upload_root),
            ("download_root", &colab.download_root),
        ] {
            let path = std::path::Path::new(val);
            if val.is_empty() || val.contains('\0') || !path.is_absolute() {
                return Err(format!(
                    "{}: colab.{field} must be an absolute path",
                    p.display()
                ));
            }
        }
    }
    for (key, cost) in &cfg.costs {
        parse_cost_microusd(cost).map_err(|e| format!("{}: costs.{key}: {e}", p.display()))?;
        match key.strip_prefix("cmd:") {
            Some(name) if !cfg.commands.contains_key(name) => {
                return Err(format!(
                    "{}: costs.{key}: no command `{name}` under `commands:`",
                    p.display()
                ));
            }
            Some(_) => {}
            None => match key.split_once('.') {
                Some((reagent, tool)) if !reagent.is_empty() && !tool.is_empty() => {}
                _ => {
                    return Err(format!(
                        "{}: costs.{key}: name an operation (`reagent.tool`) or a command (`cmd:NAME`)",
                        p.display()
                    ))
                }
            },
        }
    }
    cfg.shadow_costs
        .validate()
        .map_err(|e| format!("{}: {e}", p.display()))?;
    cfg.run_time_ms().map_err(|e| format!("{}: {e}", p.display()))?;
    for (name, pool) in &cfg.pools {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "{}: pools.{name}: a pool name uses letters, digits, `-` or `_`",
                p.display()
            ));
        }
        if !pool.has_any_budget() {
            return Err(format!(
                "{}: pools.{name}: declare at least one of `cost`, `tokens`, `requests`, or `time`",
                p.display()
            ));
        }
        let cost = pool.budget_microusd()
            .map_err(|e| format!("{}: pools.{name}.cost: {e}", p.display()))?;
        let time = pool.time_ms()
            .map_err(|e| format!("{}: pools.{name}.time: {e}", p.display()))?;
        let window = pool.window_ms()
            .map_err(|e| format!("{}: pools.{name}.every: {e}", p.display()))?;
        // Reservations, watermark budgets and window arithmetic all use
        // signed SQLite integers. Reject unrepresentable values at admission.
        for (field, value) in [
            ("cost", cost),
            ("tokens", pool.tokens),
            ("requests", pool.requests),
            ("time", time),
            ("every", Some(window)),
        ] {
            if value.is_some_and(|v| i64::try_from(v).is_err()) {
                return Err(format!(
                    "{}: pools.{name}.{field} exceeds the signed 64-bit storage range",
                    p.display()
                ));
            }
        }
        pool.expires_ms()
            .map_err(|e| format!("{}: pools.{name}.expires: {e}", p.display()))?;
        let mut seen_warn = std::collections::HashSet::new();
        for &pct in &pool.warn_at {
            if pct == 0 || pct > 100 {
                return Err(format!(
                    "{}: pools.{name}.warn_at: threshold `{pct}` must be between 1 and 100",
                    p.display()
                ));
            }
            if !seen_warn.insert(pct) {
                return Err(format!(
                    "{}: pools.{name}.warn_at: duplicate threshold `{pct}`",
                    p.display()
                ));
            }
        }
        if pool.owner.as_deref().is_some_and(|s| s.trim().is_empty()) {
            return Err(format!("{}: pools.{name}.owner: must not be empty", p.display()));
        }
        if pool
            .cost_center
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            return Err(format!(
                "{}: pools.{name}.cost_center: must not be empty",
                p.display()
            ));
        }
        if pool
            .familiars
            .iter()
            .chain(&pool.rituals)
            .any(|x| x.trim().is_empty())
        {
            return Err(format!(
                "{}: pools.{name}: empty familiar or ritual name",
                p.display()
            ));
        }
    }
    for (name, cmd) in &cfg.commands {
        let mut seen: std::collections::BTreeSet<&str> =
            cmd.env.iter().flatten().map(String::as_str).collect();
        for var in &cmd.env_optional {
            if var.is_empty() || var.contains(['=', '\0']) {
                return Err(format!(
                    "{}: commands.{name}: invalid `env_optional` name `{var}`; list variable names, not NAME=value",
                    p.display()
                ));
            }
            if crate::git_reagent::is_sensitive_env(var, Some(&cfg)) {
                return Err(format!(
                    "{}: commands.{name}: `env_optional` lists `{var}`, a credential Summonr never passes to commands",
                    p.display()
                ));
            }
            if !seen.insert(var) {
                return Err(format!(
                    "{}: commands.{name}: `{var}` is listed twice across `env` and `env_optional`",
                    p.display()
                ));
            }
        }
        if let Some(ms) = cmd.timeout_ms {
            if ms == 0 {
                return Err(format!(
                    "{}: commands.{name}: `timeout_ms` must be positive",
                    p.display()
                ));
            }
            if ms > MAX_CMD_TIMEOUT_MS {
                return Err(format!(
                    "{}: commands.{name}: `timeout_ms` ({ms}) exceeds maximum of {MAX_CMD_TIMEOUT_MS} ms (4 hours)",
                    p.display()
                ));
            }
        }
    }
    for (name, repo) in &cfg.repos {
        if let Some(ref root) = repo.worktree_root {
            let rp = std::path::Path::new(root);
            if root.contains('\0')
                || !rp.is_absolute()
                || !std::fs::metadata(rp).is_ok_and(|m| m.is_dir())
            {
                return Err(format!(
                    "{}: repos.{name}.worktree_root: `{root}` must be an existing absolute directory",
                    p.display()
                ));
            }
        }
        for entry in &repo.disposable {
            let trimmed = entry.trim().trim_end_matches('/');
            if trimmed.is_empty()
                || trimmed.starts_with('/')
                || trimmed.contains('\0')
                || std::path::Path::new(trimmed)
                    .components()
                    .any(|c| {
                        matches!(
                            c,
                            std::path::Component::ParentDir | std::path::Component::RootDir
                        )
                    })
            {
                return Err(format!(
                    "{}: repos.{name}.disposable: `{entry}` must be a non-empty relative path without `..`",
                    p.display()
                ));
            }
        }
    }
    crate::backend::register_config(&cfg);
    Ok(cfg)
}

#[cfg(test)]
pub(crate) use summonr_test_support::{write_executable, write_executable_mode};

#[cfg(test)]
mod pricing_tests {
    use super::*;

    #[test]
    fn parse_and_format_costs() {
        assert_eq!(parse_cost_microusd("$0.25").unwrap(), 250_000);
        assert_eq!(parse_cost_microusd("0.25").unwrap(), 250_000);
        assert_eq!(parse_cost_microusd("25c").unwrap(), 250_000);
        assert_eq!(parse_cost_microusd("$1.000001").unwrap(), 1_000_001);
        assert_eq!(parse_cost_microusd("0").unwrap(), 0);
        assert!(parse_cost_microusd("-1").is_err());
        assert!(parse_cost_microusd("").is_err());
        assert!(parse_cost_microusd("$0.1234567").is_err());
        assert_eq!(fmt_cost_microusd(250_000), "$0.25");
        assert_eq!(fmt_cost_microusd(4_200), "$0.0042");
        assert_eq!(fmt_cost_microusd(1_500_000), "$1.50");
    }

    #[test]
    fn price_for_precedence_and_integer_math() {
        let mut cfg = Config::default();
        cfg.pricing.insert(
            "openai/*".into(),
            PricingConfig {
                input_per_mtok_usd: 1.0,
                output_per_mtok_usd: 2.0,
                cached_input_per_mtok_usd: None,
            },
        );
        cfg.pricing.insert(
            "openai/gpt-4.1-mini".into(),
            PricingConfig {
                input_per_mtok_usd: 0.40,
                output_per_mtok_usd: 1.60,
                cached_input_per_mtok_usd: None,
            },
        );
        let exact = cfg.price_for("openai/gpt-4.1-mini").unwrap();
        assert_eq!(exact.input_per_mtok_usd, 0.40);
        // 1_000 input ($0.0004 = 400 µ$) + 500 output ($0.0008 = 800 µ$) = 1_200 µ$
        assert_eq!(exact.cost_microusd(1_000, 500).unwrap(), 1_200);
        let wild = cfg.price_for("openai/gpt-4.1").unwrap();
        assert_eq!(wild.input_per_mtok_usd, 1.0);
        assert_eq!(cfg.price_for("mock/keyword").unwrap().input_per_mtok_usd, 0.0);
        assert!(cfg.price_for("anthropic/claude-sonnet-4").is_none());

        let cached = PricingConfig {
            input_per_mtok_usd: 1.0,
            output_per_mtok_usd: 2.0,
            cached_input_per_mtok_usd: Some(0.1),
        };
        assert_eq!(cached.cost_microusd_with_cache(1_000, 800, 500).unwrap(), 1_280);
        assert_eq!(cached.cost_microusd_with_cache(1_000, 5_000, 0).unwrap(), 100);

        let shadow = ShadowCostConfig {
            petition_review_usd: Some(0.50),
            retry_usd: Some(0.05),
            validation_failure_usd: Some(0.25),
        };
        assert_eq!(shadow.cost_microusd(2, 3, 1), 1_400_000);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_dir_hint_names_the_session_socket_only_when_it_explains_the_miss() {
        let session = std::env::temp_dir().join(new_id("summonr-session"));
        std::fs::create_dir_all(session.join("summonr")).unwrap();
        // No socket in the session directory: nothing is known, so no hint.
        assert_eq!(runtime_dir_hint_for(false, false, &session), None);
        std::fs::write(session.join("summonr").join("core.sock"), b"").unwrap();
        let hint = runtime_dir_hint_for(false, false, &session).unwrap();
        assert!(hint.contains("XDG_RUNTIME_DIR is not set"), "{hint}");
        assert!(hint.contains(&session.join("summonr").join("core.sock").display().to_string()), "{hint}");
        assert!(hint.contains(&format!("XDG_RUNTIME_DIR={}", session.display())), "{hint}");
        // The variable is set, or SUMMONR_HOME decides the paths: not the cause.
        assert_eq!(runtime_dir_hint_for(false, true, &session), None);
        assert_eq!(runtime_dir_hint_for(true, false, &session), None);
        std::fs::remove_dir_all(&session).unwrap();
    }

    #[test]
    fn static_mcp_headers_refuse_credentials_and_line_breaks() {
        assert!(check_static_mcp_header("x-goog-user-project", "summonr-colab").is_ok());
        for bad in [
            "Authorization",
            "cookie",
            "x-api-key",
            "x-goog-api-key",
            "X-Auth-Token",
            "client-secret",
            "bad header",
            "",
        ] {
            assert!(
                check_static_mcp_header(bad, "v").is_err(),
                "{bad} should be refused"
            );
        }
        assert!(check_static_mcp_header("x-goog-user-project", "a\r\nInjected: 1").is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("10m").unwrap(), 600_000);
        assert_eq!(parse_duration("500ms").unwrap(), 500);
        assert!(parse_duration("10").is_err());
        assert!(parse_duration("5 parsecs").is_err());
        assert!(parse_duration("18446744073709551615h").is_err());
    }

    #[test]
    fn formats_durations_for_humans() {
        assert_eq!(fmt_duration_ms(0), "0s");
        assert_eq!(fmt_duration_ms(500), "500ms");
        assert_eq!(fmt_duration_ms(45_000), "45s");
        assert_eq!(fmt_duration_ms(90_000), "1m 30s");
        assert_eq!(fmt_duration_ms(9_000_000), "2h 30m");
        assert_eq!(fmt_duration_ms(36_000_000), "10h");
        assert_eq!(fmt_duration_ms(3_661_000), "1h 1m 1s");
        assert_eq!(new_id("s").len(), 34);
    }

    fn load_yaml(yaml: &str) -> Result<Config, String> {
        let dir = std::env::temp_dir().join(new_id("summonr-cfg"));
        let paths = Paths {
            runtime: dir.join("run"),
            state: dir.join("state"),
            config: dir.join("config"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(paths.config.join("config.yaml"), yaml).unwrap();
        let r = load_config(&paths);
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    #[test]
    fn command_env_optional_is_checked_at_load() {
        let base = "commands:\n  c:\n    program: 'true'\n    cwd: /tmp\n";
        let cfg = load_yaml(&format!("{base}    env: [A]\n    env_optional: [B]\n")).unwrap();
        assert_eq!(cfg.commands["c"].env_optional, vec!["B".to_string()]);
        // Required stays the default: an existing config is unchanged.
        let cfg = load_yaml(&format!("{base}    env: [A]\n")).unwrap();
        assert!(cfg.commands["c"].env_optional.is_empty());
        // (d) sensitive names are refused, whether built in or configured.
        for name in ["SUMMONR_KEY_PASSPHRASE", "OPENAI_API_KEY", "GIT_CONFIG_KEY_0"] {
            let e = load_yaml(&format!("{base}    env_optional: [{name}]\n")).unwrap_err();
            assert!(e.contains("commands.c") && e.contains(name), "{name}: {e}");
        }
        let e = load_yaml(&format!(
            "http_auth:\n  svc: {{origin: 'https://x.example', header: Authorization, token_env: SVC_TOKEN}}\n{base}    env_optional: [SVC_TOKEN]\n"
        ))
        .unwrap_err();
        assert!(e.contains("SVC_TOKEN"), "{e}");
        for bad in ["'A=B'", "''"] {
            let e = load_yaml(&format!("{base}    env_optional: [{bad}]\n")).unwrap_err();
            assert!(e.contains("env_optional"), "{bad}: {e}");
        }
        // A name may not be both required and optional, nor repeated.
        let e = load_yaml(&format!("{base}    env: [A]\n    env_optional: [A]\n")).unwrap_err();
        assert!(e.contains("`A`"), "{e}");
        let e = load_yaml(&format!("{base}    env_optional: [B, B]\n")).unwrap_err();
        assert!(e.contains("`B`"), "{e}");
    }

    #[test]
    fn resident_config_validates_and_defaults_empty() {
        let empty = load_yaml("").unwrap();
        assert!(empty.resident.is_empty());
        assert!(!empty.is_resident("ollama/m"));

        let ok = load_yaml(
            "providers:\n  gpu:\n    kind: ollama\n    url: http://127.0.0.1:11434\nresident: [ollama/qwen3:8b, gpu/llama3]\n",
        )
        .unwrap();
        assert_eq!(ok.resident, vec!["ollama/qwen3:8b", "gpu/llama3"]);
        assert!(ok.is_resident("ollama/qwen3:8b"));
        assert!(ok.is_resident("gpu/llama3"));
        assert!(!ok.is_resident("ollama/other"));

        for bad in ["qwen3:8b", "/m", "ollama/", " ollama/m", "ollama/ "] {
            let err = load_yaml(&format!("resident: [\"{bad}\"]\n")).unwrap_err();
            assert!(err.contains("resident"), "{bad}: {err}");
        }

        let err = load_yaml("resident: [mystery/m]\n").unwrap_err();
        assert!(
            err.contains("resident") && err.contains("unknown provider `mystery`"),
            "{err}"
        );
    }

    #[test]
    fn config_lowers_limits() {
        assert_eq!(
            Config::default().sight_limits(),
            (DEFAULT_SIGHT_MAX_BYTES, DEFAULT_SIGHT_MAX_PER_STEP)
        );
        let cfg = load_yaml("sight: {max_bytes: 4194304, max_per_step: 4}\n").unwrap();
        assert_eq!(cfg.sight_limits(), (4_194_304, 4));
        let cfg = load_yaml("sight: {max_per_step: 2}\n").unwrap();
        assert_eq!(cfg.sight_limits(), (DEFAULT_SIGHT_MAX_BYTES, 2));
    }

    #[test]
    fn config_run_time_defaults_and_is_checked_at_load() {
        assert_eq!(Config::default().run_time_ms(), Ok(DEFAULT_RUN_TIME_MS));
        assert_eq!(load_yaml("limits: {run_time: 2m}\n").unwrap().run_time_ms(), Ok(120_000));
        for bad in ["0s", "soon"] {
            let err = load_yaml(&format!("limits: {{run_time: {bad}}}\n")).unwrap_err();
            assert!(err.contains("limits.run_time"), "{bad}: {err}");
        }
    }

    #[test]
    fn config_data_bytes_bounds() {
        assert_eq!(Config::default().data_bytes(), DEFAULT_DATA_BYTES);
        assert_eq!(
            load_yaml("limits: {data_bytes: 65536}\n")
                .unwrap()
                .data_bytes(),
            MIN_DATA_BYTES
        );
        assert_eq!(
            load_yaml("limits: {data_bytes: 16777216}\n")
                .unwrap()
                .data_bytes(),
            MAX_DATA_BYTES
        );
        assert_eq!(
            load_yaml("limits: {data_bytes: 4194304}\n")
                .unwrap()
                .data_bytes(),
            4_194_304
        );
        for bad in [
            "limits: {data_bytes: 65535}\n",
            "limits: {data_bytes: 16777217}\n",
            "limits: {data_bytes: 0}\n",
        ] {
            let err = load_yaml(bad).unwrap_err();
            assert!(err.contains("limits.data_bytes"), "{bad}: {err}");
        }
        // Unknown fields under limits are refused.
        assert!(load_yaml("limits: {unknown: 1}\n").is_err());
    }

    #[test]
    fn config_cannot_raise_limits() {
        for yaml in ["sight: {max_bytes: 10485761}\n", "sight: {max_per_step: 9}\n"] {
            let e = load_yaml(yaml).unwrap_err();
            assert!(e.contains("sight limits can only be lowered"), "{e}");
        }
        load_yaml("sight: {max_bytes: 10485760, max_per_step: 8}\n").unwrap();
    }

    #[test]
    fn provider_output_cap_must_be_a_positive_integer() {
        let provider = "providers:\n  cap-config: {url: 'http://localhost:9'";
        for value in ["0", "-1", "1.5", "1.0", "'1024'", "true", "null", "[]"] {
            let yaml = format!("{provider}, max_output_tokens: {value}}}");
            let error = load_yaml(&yaml).unwrap_err();
            assert!(error.contains("max_output_tokens"), "{value}: {error}");
        }
        assert!(load_yaml(&format!("{provider}, max_output_token: 1}}")).is_err());
        load_yaml(&format!("{provider}, max_output_tokens: 1}}")).unwrap();
        load_yaml(&format!("{provider}}}")).unwrap();
    }

    #[test]
    fn attunement_parses_provider_and_model_levels() {
        let cfg = load_yaml(
            r#"
providers:
  attunement-levels:
    kind: ollama
    url: http://localhost:9
    attunement:
      schema: prompt
      seed: honored
      models:
        qwen: {seed: ignored}
        org/other: {schema: none}
"#,
        )
        .unwrap();
        let provider = &cfg.providers["attunement-levels"];
        assert_eq!(
            provider.resolved_attunement("qwen"),
            Some(AttunementLevel {
                schema: Some(SchemaMode::Prompt),
                seed: Some(SeedMode::Ignored),
                context: None
            }),
        );
        assert_eq!(
            provider.resolved_attunement("other"),
            Some(AttunementLevel {
                schema: Some(SchemaMode::Prompt),
                seed: Some(SeedMode::Honored),
                context: None
            }),
        );
        assert_eq!(
            provider.resolved_attunement("org/other"),
            Some(AttunementLevel {
                schema: Some(SchemaMode::None),
                seed: Some(SeedMode::Honored),
                context: None
            }),
        );
    }

    #[test]
    fn provider_context_window_parses_and_validates() {
        let cfg = load_yaml(
            r#"
providers:
  anth:
    kind: anthropic
    url: 'http://localhost:9'
    context:
      claude-sonnet: 200000
      "*": 100000
  local:
    kind: ollama
    url: 'http://localhost:11434'
    attunement:
      context: 8192
      models:
        qwen: {context: 32768}
"#,
        )
        .unwrap();
        assert_eq!(
            cfg.configured_context_window("anth/claude-sonnet"),
            Some((200_000, "provider_config"))
        );
        assert_eq!(
            cfg.configured_context_window("anth/other"),
            Some((100_000, "provider_config"))
        );
        assert_eq!(
            cfg.configured_context_window("local/qwen"),
            Some((32_768, "attunement"))
        );
        assert_eq!(
            cfg.configured_context_window("local/other"),
            Some((8_192, "attunement"))
        );

        // Zero or empty model name or command provider context is rejected.
        assert!(load_yaml("providers:\n  p: {url: 'http://localhost:9', context: {m: 0}}").is_err());
        assert!(
            load_yaml("providers:\n  p: {url: 'http://localhost:9', context: {'': 4096}}").is_err()
        );
        assert!(load_yaml(
            "providers:\n  p: {kind: command, program: /bin/true, context: {m: 4096}}"
        )
        .is_err());
    }

    #[test]
    fn config_rejects_unknown_duplicate_or_read_targets() {
        // Unknown parameter in commands.<name>.targets -> refused.
        let err = load_yaml(
            r#"
commands:
  deploy:
    program: /bin/echo
    args: ["${service}"]
    cwd: /tmp
    effect: write
    targets: [nonexistent]
"#,
        )
        .unwrap_err();
        assert!(err.contains("not a declared parameter"), "{err}");

        // Declared parameter in commands.<name>.targets -> accepted.
        load_yaml(
            r#"
commands:
  deploy:
    program: /bin/echo
    args: ["${service}", "${note}"]
    cwd: /tmp
    effect: write
    targets: [service]
"#,
        )
        .unwrap();

        // Duplicate target or non-empty target on read command/MCP/Wasm -> refused.
        assert!(load_yaml(
            "commands:\n  c: {program: /bin/echo, args: ['${a}'], cwd: /tmp, effect: write, targets: [a, a]}\n"
        )
        .is_err());
        assert!(load_yaml(
            "commands:\n  c: {program: /bin/echo, args: ['${a}'], cwd: /tmp, effect: read, targets: [a]}\n"
        )
        .is_err());
        assert!(load_yaml(
            "mcp_reagents:\n  m: {command: ['true'], tools: {t: {effect: write, targets: [x, x]}}}\n"
        )
        .is_err());
        assert!(load_yaml(
            "mcp_reagents:\n  m: {command: ['true'], tools: {t: {effect: read, targets: [x]}}}\n"
        )
        .is_err());
        assert!(load_yaml("wasm_reagents:\n  w: {module: /tmp/a.wasm, sha256: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', tools: {t: {effect: pure, targets: [x]}}}\n").is_err());
    }

    #[test]
    fn attunement_rejects_unknown_key() {
        for profile in ["{schema_mode: x}", "{models: {qwen: {schema_mode: x}}}"] {
            let error = load_yaml(&format!(
                "providers:\n  test-provider: {{url: 'http://localhost:9', attunement: {profile}}}",
            ))
            .unwrap_err();
            assert!(
                error.contains("unknown field") && error.contains("schema_mode"),
                "{error}"
            );
        }
    }

    #[test]
    fn attunement_rejects_unknown_value() {
        for (profile, value) in [
            ("{schema: strict}", "strict"),
            ("{seed: maybe}", "maybe"),
            ("{models: {qwen: {schema: strict}}}", "strict"),
        ] {
            let error = load_yaml(&format!(
                "providers:\n  test-provider: {{url: 'http://localhost:9', attunement: {profile}}}",
            ))
            .unwrap_err();
            assert!(
                error.contains("unknown variant") && error.contains(value),
                "{error}"
            );
        }
    }

    #[test]
    fn attunement_only_on_openai_and_ollama() {
        for kind in ["anthropic", "command"] {
            let error = load_yaml(&format!(
                "providers:\n  test-provider: {{kind: {kind}, url: 'http://localhost:9', attunement: {{}}}}",
            ))
            .unwrap_err();
            assert!(
                error.contains("attunement applies to openai and ollama providers"),
                "{error}"
            );
        }
        load_yaml("providers:\n  attunement-default-kind: {url: 'http://localhost:9', attunement: {schema: enforced}}").unwrap();
    }

    #[test]
    fn no_attunement_is_undeclared() {
        let cfg =
            load_yaml("providers:\n  attunement-absent: {url: 'http://localhost:9'}").unwrap();
        assert_eq!(
            cfg.providers["attunement-absent"].resolved_attunement("qwen"),
            None
        );
        assert!(!cfg.providers.contains_key("openai"));
    }

    #[test]
    fn attunement_modes_are_ordered_by_capability() {
        assert!(SchemaMode::None < SchemaMode::Prompt);
        assert!(SchemaMode::Prompt < SchemaMode::Enforced);
        assert!(SeedMode::Ignored < SeedMode::Honored);
    }

    #[test]
    fn lookup_passwd_resolves_root_and_handles_missing_and_nul() {
        let root = lookup_passwd("root").unwrap().expect("root user should exist");
        assert_eq!(root.uid, 0);
        assert!(!root.home.is_empty());
        assert_eq!(lookup_passwd("summonr-no-such-user-9f8e7d6c").unwrap(), None);
        assert!(lookup_passwd("bad\0user").is_err());
    }

    #[test]
    fn cmd_timeout_ms_config_allows_up_to_four_hours_and_rejects_out_of_range() {
        let dir = crate::store::test_support::TempDir::new("summonr-cmd-timeout-cfg");
        std::fs::create_dir_all(dir.join("config")).unwrap();
        let paths = Paths {
            runtime: dir.join("run"),
            state: dir.join("state"),
            config: dir.join("config"),
        };

        // Valid at exact 4-hour maximum (14_400_000 ms).
        let ok_yaml = format!(
            "commands:\n  worker:\n    program: true\n    cwd: {}\n    timeout_ms: 14400000\n",
            dir.display()
        );
        std::fs::write(paths.config.join("config.yaml"), &ok_yaml).unwrap();
        let cfg = load_config(&paths).unwrap();
        assert_eq!(cfg.commands["worker"].timeout_ms, Some(14_400_000));

        // Above maximum -> invalid config naming 14400000.
        let over_yaml = format!(
            "commands:\n  worker:\n    program: true\n    cwd: {}\n    timeout_ms: 14400001\n",
            dir.display()
        );
        std::fs::write(paths.config.join("config.yaml"), &over_yaml).unwrap();
        let err = load_config(&paths).unwrap_err();
        assert!(err.contains("14400000"), "{err}");

        // Zero -> invalid config.
        let zero_yaml = format!(
            "commands:\n  worker:\n    program: true\n    cwd: {}\n    timeout_ms: 0\n",
            dir.display()
        );
        std::fs::write(paths.config.join("config.yaml"), &zero_yaml).unwrap();
        let err0 = load_config(&paths).unwrap_err();
        assert!(err0.contains("positive"), "{err0}");
    }

    #[test]
    fn repo_worktree_root_config_requires_existing_absolute_directory() {
        let dir = crate::store::test_support::TempDir::new("summonr-wt-root-cfg");
        let main_dir = dir.join("main");
        let wt_root = dir.join("shared-worktrees");
        std::fs::create_dir_all(&main_dir).unwrap();
        std::fs::create_dir_all(&wt_root).unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        let paths = Paths {
            runtime: dir.join("run"),
            state: dir.join("state"),
            config: dir.join("config"),
        };

        std::fs::write(
            paths.config.join("config.yaml"),
            format!(
                "repos:\n  demo:\n    path: {}\n    worktree_root: relative/dir\n",
                main_dir.display()
            ),
        )
        .unwrap();
        assert!(load_config(&paths)
            .unwrap_err()
            .contains("existing absolute directory"));

        std::fs::write(
            paths.config.join("config.yaml"),
            format!(
                "repos:\n  demo:\n    path: {}\n    worktree_root: /nonexistent/summonr-wt-root\n",
                main_dir.display()
            ),
        )
        .unwrap();
        assert!(load_config(&paths)
            .unwrap_err()
            .contains("existing absolute directory"));

        std::fs::write(
            paths.config.join("config.yaml"),
            format!(
                "repos:\n  demo:\n    path: {}\n    worktree_root: {}\n",
                main_dir.display(),
                wt_root.display()
            ),
        )
        .unwrap();
        assert_eq!(
            load_config(&paths).unwrap().repos["demo"]
                .worktree_root
                .as_deref(),
            Some(wt_root.to_str().unwrap())
        );
    }

    /// Diogenes R42 (`summonr-wave3-diogenes-0021`):
    /// `load_config` must refuse FIFOs immediately (zero hang), refuse symlinks,
    /// and reject oversized `config.yaml` files exceeding `MAX_CONFIG_BYTES`.
    #[cfg(unix)]
    #[test]
    fn diogenes_r42_0021_load_config_refuses_fifo_symlink_and_oversized() {
        let dir = crate::store::test_support::TempDir::new("summonr-cfg-fifo");
        let paths = Paths {
            config: dir.join("config"),
            state: dir.join("state"),
            runtime: dir.join("run"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let cfg_path = paths.config.join("config.yaml");

        // 1. Named FIFO at config.yaml must fail immediately without blocking.
        let cpath = std::ffi::CString::new(cfg_path.to_str().unwrap()).unwrap();
        let rc = unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());
        let err = load_config(&paths).unwrap_err();
        assert!(err.contains("non-regular"), "{err}");
        std::fs::remove_file(&cfg_path).unwrap();

        // 2. Symlink at config.yaml must be refused.
        let target = dir.join("real.yaml");
        std::fs::write(&target, "style: flag\n").unwrap();
        std::os::unix::fs::symlink(&target, &cfg_path).unwrap();
        let err = load_config(&paths).unwrap_err();
        assert!(err.contains("symlink"), "{err}");
        std::fs::remove_file(&cfg_path).unwrap();

        // 3. Oversized config.yaml (> 1 MiB) must be rejected.
        let big = format!("# {}\n", "a".repeat((MAX_CONFIG_BYTES as usize) + 64));
        std::fs::write(&cfg_path, big).unwrap();
        let err = load_config(&paths).unwrap_err();
        assert!(err.contains("exceeds maximum allowed size"), "{err}");
    }

    #[test]
    fn resolve_paths_ignores_empty_and_relative_xdg_vars() {
        let home = std::ffi::OsString::from("/work/alice");
        // Empty XDG_* values must fall back to absolute $HOME defaults, never relative ./summonr.
        let empty = resolve_paths_from_env(
            None,
            Some(home.clone()),
            Some("".into()),
            Some("".into()),
            Some("".into()),
        )
        .unwrap();
        assert_eq!(empty.state, PathBuf::from("/work/alice/.local/state/summonr"));
        assert_eq!(empty.config, PathBuf::from("/work/alice/.config/summonr"));
        assert_eq!(
            empty.runtime,
            PathBuf::from("/work/alice/.local/state/summonr/run")
        );

        // Relative XDG_* values must also be ignored per XDG Base Directory Specification.
        let relative = resolve_paths_from_env(
            None,
            Some(home.clone()),
            Some("rel/state".into()),
            Some("./rel/config".into()),
            Some("rel/run".into()),
        )
        .unwrap();
        assert_eq!(
            relative.state,
            PathBuf::from("/work/alice/.local/state/summonr")
        );
        assert_eq!(
            relative.config,
            PathBuf::from("/work/alice/.config/summonr")
        );
        assert_eq!(
            relative.runtime,
            PathBuf::from("/work/alice/.local/state/summonr/run")
        );

        // Valid absolute XDG_* values are honored.
        let valid = resolve_paths_from_env(
            None,
            Some(home),
            Some("/var/lib/alice-state".into()),
            Some("/etc/alice-config".into()),
            Some("/run/user/1000".into()),
        )
        .unwrap();
        assert_eq!(valid.state, PathBuf::from("/var/lib/alice-state/summonr"));
        assert_eq!(valid.config, PathBuf::from("/etc/alice-config/summonr"));
        assert_eq!(valid.runtime, PathBuf::from("/run/user/1000/summonr"));
    }

    #[cfg(unix)]
    #[test]
    fn private_helpers_and_lock_file_refuse_symlinks() {
        let dir = crate::store::test_support::TempDir::new("summonr-priv-sym");
        let real_dir = dir.join("real_dir");
        std::fs::create_dir_all(&real_dir).unwrap();
        let dir_link = dir.join("dir_link");
        std::os::unix::fs::symlink(&real_dir, &dir_link).unwrap();
        let err = ensure_private_dir(&dir_link).unwrap_err();
        assert!(err.contains("symlink"), "expected symlink error, got: {err}");

        let real_file = dir.join("real_file");
        std::fs::write(&real_file, "secret").unwrap();
        let file_link = dir.join("file_link");
        std::os::unix::fs::symlink(&real_file, &file_link).unwrap();
        let err = tighten_private_file(&file_link).unwrap_err();
        assert!(err.contains("symlink"), "expected symlink error, got: {err}");

        assert!(
            try_lock_file(&file_link, true).is_err(),
            "try_lock_file(create=true) must refuse symlink via O_NOFOLLOW"
        );
        assert!(
            try_lock_file(&file_link, false).is_err(),
            "try_lock_file(create=false) must refuse symlink via O_NOFOLLOW"
        );
    }
}
