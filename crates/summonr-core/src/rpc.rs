//! JSON-RPC 2.0 over a private Unix socket with length-prefixed frames.

use crate::util::Paths;
use serde_json::{json, Value};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::time::{Duration, Instant};

pub use crate::ipc_frame::{read_frame, write_frame};

/// A failure with a stable code and the process exit code a CLI should use.
#[derive(Debug, Clone)]
pub struct RpcErr {
    pub code: String,
    pub message: String,
    pub exit: i32,
    pub data: Value,
    /// Original CLI argv index, when a local syntax check can identify a token.
    pub arg_index: Option<usize>,
}

impl RpcErr {
    pub fn new(code: &str, exit: i32, message: impl Into<String>) -> RpcErr {
        RpcErr {
            code: code.into(),
            message: message.into(),
            exit,
            data: Value::Null,
            arg_index: None,
        }
    }
    /// A rejected request value, file, or contract.
    pub fn invalid(m: impl Into<String>) -> RpcErr {
        RpcErr::new("invalid_input", 2, m)
    }
    pub fn syntax(m: impl Into<String>) -> RpcErr {
        RpcErr::new("invalid_syntax", 2, m)
    }
    pub fn at_arg(mut self, index: Option<usize>) -> RpcErr {
        self.arg_index = index;
        self
    }
    pub fn not_found(m: impl Into<String>) -> RpcErr {
        RpcErr::new("not_found", 3, m)
    }
    pub fn conflict(m: impl Into<String>) -> RpcErr {
        RpcErr::new("state_conflict", 5, m)
    }
    pub fn storage(msg: impl Into<String>) -> Self {
        Self::new("storage_failed", 11, msg)
    }
    pub fn with(mut self, data: Value) -> RpcErr {
        self.data = data;
        self
    }
}

impl From<rusqlite::Error> for RpcErr {
    fn from(e: rusqlite::Error) -> Self {
        Self::storage(e.to_string())
    }
}

pub struct Client {
    stream: UnixStream,
    next: u64,
    signer: Option<(std::sync::Arc<crate::keys::Keypair>, crate::keys::PublicKey)>,
    presence_key: Option<std::path::PathBuf>,
}

const MAX_CORE_PUB_BYTES: u64 = 4096;

pub const VERSION_FIX: &str = "install one binary everywhere (`summonr doctor` lists every copy; `summonr self-install` links them to one), then `summonr core restart`";
pub const MCP_AUTOSTART: &str = "SUMMONR_INTERNAL_MCP_AUTOSTART";

/// Warnings about the environment, added to every envelope (and stderr).
static ENV_WARNINGS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn note_warning(warning: String, as_json: bool) {
    if !as_json {
        eprintln!("warning: {warning}");
    }
    ENV_WARNINGS.lock().unwrap().push(warning);
}

pub static JSON_OUTPUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn note_version_warning(warning: String) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| note_warning(warning, JSON_OUTPUT.load(std::sync::atomic::Ordering::Relaxed)));
}

pub fn merged_warnings(own: Option<&Value>) -> Value {
    let mut all = own.and_then(Value::as_array).cloned().unwrap_or_default();
    all.extend(ENV_WARNINGS.lock().unwrap().iter().cloned().map(Value::String));
    Value::Array(all)
}

pub(crate) fn binary_path() -> Option<String> {
    #[cfg(target_os = "linux")]
    let path = std::fs::read_link("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let path = std::env::current_exe();
    path.ok().map(|p| p.to_string_lossy().into_owned())
}

fn open_regular_nofollow(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(file)
}

fn read_bounded_regular_file(path: &std::path::Path, max_bytes: u64) -> std::io::Result<String> {
    use std::io::Read;
    let file = open_regular_nofollow(path)?;
    if file.metadata()?.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} exceeds maximum size ({max_bytes} bytes)", path.display()),
        ));
    }
    let mut buf = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} exceeds maximum size ({max_bytes} bytes)", path.display()),
        ));
    }
    String::from_utf8(buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub(crate) fn open_core_log(paths: &Paths) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = paths.log_path();
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(file)
}

fn startup_refusal(paths: &Paths, offset: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut log = open_regular_nofollow(&paths.log_path()).ok()?;
    log.seek(SeekFrom::Start(offset)).ok()?;
    let mut text = String::new();
    log.take(8192).read_to_string(&mut text).ok()?;
    // Only trust lines that begin with the core's own prefix so embedded
    // substrings in untrusted stderr cannot spoof a startup refusal, while
    // preserving multi-line recovery hints emitted by the core itself.
    let mut start = None;
    let mut pos = 0usize;
    for line in text.split_inclusive('\n') {
        if line.starts_with("summonr core: ") {
            start = Some(pos + "summonr core: ".len());
        }
        pos += line.len();
    }
    let msg = text[start?..].trim_end();
    (!msg.is_empty()).then(|| msg.to_string())
}

pub(crate) fn core_version_info() -> Value {
    serde_json::json!({"version": env!("CARGO_PKG_VERSION"), "binary_path": binary_path()})
}

pub(crate) fn version_warning(status: &Value) -> Option<String> {
    let version = status["version"].as_str()?;
    (version != env!("CARGO_PKG_VERSION")).then(|| format!(
        "version mismatch: client {} ({}), core {version} ({}); {VERSION_FIX}",
        env!("CARGO_PKG_VERSION"),
        binary_path().as_deref().unwrap_or("unknown"),
        status["binary_path"].as_str().unwrap_or("unknown"),
    ))
}

pub fn report_core_version(status: &Value) {
    if let Some(warning) = version_warning(status) {
        note_version_warning(warning);
    }
}

fn core_lock_held(paths: &Paths) -> bool {
    matches!(
        crate::util::try_lock_file(&paths.lock_path(), false),
        Ok(None)
    )
}

/// Connect to the core, validating `config.yaml` once before autostart so
/// config errors report `invalid_config` (exit 2) immediately, and waiting
/// under one 5 s deadline when another core is already starting.
pub fn connect_core(paths: &Paths) -> Result<Client, RpcErr> {
    connect_core_inner(paths, false)
}

pub fn connect_mcp(paths: &Paths) -> Result<Client, RpcErr> {
    connect_core_inner(paths, true)
}

fn connect_core_inner(paths: &Paths, mcp: bool) -> Result<Client, RpcErr> {
    let client = if let Some(client) = Client::try_connect(paths) {
        client
    } else {
        crate::util::load_config(paths).map_err(|e| RpcErr::new("invalid_config", 2, e))?;
        connect_cold_with_timeout(paths, Duration::from_secs(5), mcp)?
    };
    Client::check_core_version(paths);
    client.with_signer_from_env(paths)
}

pub fn connect_cold(paths: &Paths) -> Result<Client, RpcErr> {
    connect_cold_with_timeout(paths, Duration::from_secs(5), false)
}

pub fn connect_cold_with_timeout(
    paths: &Paths,
    timeout: Duration,
    mcp: bool,
) -> Result<Client, RpcErr> {
    let sock = paths.socket();
    let deadline = Instant::now() + timeout;
    let _ = crate::util::ensure_private_dir(&paths.state);
    // `core.lock` is acquired by the spawned `summonr core` child only after
    // exec, so a separate `core.start.lock` serializes cold-start callers
    // during the spawn window without blocking the child from taking `core.lock`.
    let start_lock = paths.start_lock_path();
    let mut start_guard = None;
    while Instant::now() < deadline {
        if let Some(client) = Client::try_connect(paths) {
            return Ok(client);
        }
        if start_guard.is_none() {
            match crate::util::try_lock_file(&start_lock, true) {
                Ok(Some(g)) => start_guard = Some(g),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    let h = paths
                        .home()
                        .unwrap_or_else(|| paths.state.clone());
                    return Err(RpcErr::new(
                        "backend_unavailable",
                        8,
                        format!(
                            "home {} is root-owned (transition in progress) or not writable ({e}); rerun upgrade-summonr.sh",
                            h.display()
                        ),
                    ));
                }
                Ok(None) | Err(_) => {}
            }
        }
        if start_guard.is_some() && !core_lock_held(paths) {
            if mcp {
                crate::core::check_mcp_start_version(paths, env!("CARGO_PKG_VERSION"))?;
            }
            return Client::spawn_and_connect(paths, deadline, mcp);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(client) = Client::try_connect(paths) {
        return Ok(client);
    }
    Err(RpcErr::new(
        "backend_unavailable",
        8,
        crate::util::with_runtime_dir_hint(format!(
            "the core did not answer on {}; see {}",
            sock.display(),
            paths.log_path().display()
        )),
    ))
}

impl Client {
    pub fn check_core_version(paths: &Paths) {
        let Some(mut probe) = Self::try_connect(paths) else { return };
        let timeout = Some(Duration::from_secs(2));
        if probe.stream.set_read_timeout(timeout).is_err()
            || probe.stream.set_write_timeout(timeout).is_err()
        {
            return;
        }
        match probe.call("ping", serde_json::json!({})) {
            Ok(status) => report_core_version(&status),
            Err(error) => report_core_version(&error.data),
        }
    }

    /// Attach the summoner signer named by `SUMMONR_SIGNER`, pinned to
    /// `config/core.pub`, so every `call()` is sent in a signed envelope.
    pub fn with_signer_from_env(mut self, paths: &Paths) -> Result<Client, RpcErr> {
        let Some(key_path) = std::env::var("SUMMONR_SIGNER")
            .ok()
            .filter(|s| !s.is_empty())
        else {
            return Ok(self);
        };
        let key = crate::keys::load(std::path::Path::new(&key_path)).map_err(|e| {
            RpcErr::new(
                "not_authenticated",
                4,
                format!("cannot load SUMMONR_SIGNER `{key_path}`: {e}"),
            )
        })?;
        let pub_path = paths.config.join("core.pub");
        let pub_text = read_bounded_regular_file(&pub_path, MAX_CORE_PUB_BYTES).map_err(|e| {
            RpcErr::new(
                "not_authenticated",
                4,
                format!("cannot read {}: {e}", pub_path.display()),
            )
        })?;
        let core_pub = crate::keys::PublicKey::parse(&pub_text).map_err(|e| {
            RpcErr::new(
                "not_authenticated",
                4,
                format!("invalid {}: {e}", pub_path.display()),
            )
        })?;
        self.signer = Some((std::sync::Arc::new(key), core_pub));
        Ok(self)
    }

    /// Connect directly to an explicit Unix socket path (for example `agent.sock`)
    /// without starting a core or loading local owner keys.
    pub fn connect_socket(path: &std::path::Path) -> Result<Client, RpcErr> {
        let stream = UnixStream::connect(path).map_err(|e| {
            RpcErr::new(
                "core_unavailable",
                8,
                format!("cannot connect to socket {}: {e}", path.display()),
            )
        })?;
        stream
            .set_read_timeout(Some(Duration::from_secs(330)))
            .map_err(|e| {
                RpcErr::new(
                    "core_unavailable",
                    8,
                    format!("cannot configure socket {}: {e}", path.display()),
                )
            })?;
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| {
                RpcErr::new(
                    "core_unavailable",
                    8,
                    format!("cannot configure socket {}: {e}", path.display()),
                )
            })?;
        Ok(Client {
            stream,
            next: 1,
            signer: None,
            presence_key: None,
        })
    }

    /// Observe without restarting a core the user deliberately stopped.
    pub fn connect_existing(paths: &Paths) -> Result<Client, RpcErr> {
        let stream = UnixStream::connect(paths.socket()).map_err(|e| {
            RpcErr::new(
                "core_unavailable",
                8,
                format!("core is not running or cannot be reached: {e}"),
            )
        })?;
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(|e| {
                RpcErr::new(
                    "core_unavailable",
                    8,
                    format!("core is not running or cannot be reached: {e}"),
                )
            })?;
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .map_err(|e| {
                RpcErr::new(
                    "core_unavailable",
                    8,
                    format!("core is not running or cannot be reached: {e}"),
                )
            })?;
        Client {
            stream,
            next: 1,
            signer: None,
            presence_key: None,
        }
        .with_signer_from_env(paths)
    }

    fn build_tether_client(&self, summon: &str) -> Result<Client, RpcErr> {
        let unreachable = |e: String| {
            RpcErr::new("core_unavailable", 8, format!("cannot tether {summon}: {e}"))
        };
        let addr = self
            .stream
            .peer_addr()
            .map_err(|e| unreachable(e.to_string()))?;
        let path = addr
            .as_pathname()
            .ok_or_else(|| unreachable("the core socket has no path".into()))?;
        let stream = UnixStream::connect(path).map_err(|e| unreachable(e.to_string()))?;
        Ok(Client {
            stream,
            next: 1,
            signer: self.signer.clone(),
            presence_key: self.presence_key.clone(),
        })
    }

    /// Connect to the core, starting it if no socket answers.
    /// Tie `summon` to this process: a second connection waits on it with
    /// `cancel_on_drop`, so if this process ends before the summon does (it
    /// was killed, interrupted, or stopped waiting), the core cancels it.
    pub fn tether(&self, summon: &str) -> Result<(), RpcErr> {
        let mut held = self.build_tether_client(summon)?;
        let id = summon.to_string();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), RpcErr>>(1);
        std::thread::spawn(move || {
            let res = held.call(
                "wait",
                serde_json::json!({"summon": id, "cancel_on_drop": true}),
            );
            if let Err(e) = res {
                let _ = tx.try_send(Err(e.clone()));
                note_warning(
                    format!("tether for {id} failed ({}): {}", e.code, e.message),
                    JSON_OUTPUT.load(std::sync::atomic::Ordering::Relaxed),
                );
            }
        });
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(Err(e)) => Err(e),
            _ => Ok(()),
        }
    }

    /// Connect to an already-serving core socket without spawning a new one.
    pub fn try_connect(paths: &Paths) -> Option<Client> {
        UnixStream::connect(paths.socket())
            .ok()
            .map(|stream| Client {
                stream,
                next: 1,
                signer: None,
                presence_key: None,
            })
    }

    pub fn connect(paths: &Paths) -> Result<Client, RpcErr> {
        let client = match Self::try_connect(paths) {
            Some(c) => c,
            None => Self::spawn_and_connect(paths, Instant::now() + Duration::from_secs(5), false)?,
        };
        Self::check_core_version(paths);
        client.with_signer_from_env(paths)
    }

    /// Guard environment variable preventing recursive core autostart.
    pub(crate) const AUTOSTART_DEPTH_ENV: &str = "SUMMONR_AUTOSTART_DEPTH";

    /// Spawn `summonr core` and wait for its socket until `deadline`.
    pub(crate) fn spawn_and_connect(paths: &Paths, deadline: Instant, mcp: bool) -> Result<Client, RpcErr> {
        if cfg!(test) {
            return Err(RpcErr::new(
                "backend_unavailable",
                8,
                "refusing to autostart core from a test binary",
            ));
        }
        if std::env::var_os(Self::AUTOSTART_DEPTH_ENV).is_some() {
            return Err(RpcErr::new(
                "backend_unavailable",
                8,
                "refusing recursive core autostart (SUMMONR_AUTOSTART_DEPTH is already set)",
            ));
        }
        let sock = paths.socket();
        // On Linux execute the running image even if an installer has replaced
        // the file at its original path.
        #[cfg(target_os = "linux")]
        let exe = std::path::PathBuf::from("/proc/self/exe");
        #[cfg(not(target_os = "linux"))]
        let exe = std::env::current_exe().map_err(|e| {
            RpcErr::new(
                "backend_unavailable",
                8,
                format!("cannot find own binary: {e}"),
            )
        })?;
        let _ = crate::util::ensure_private_dir(&paths.state);
        let log = open_core_log(paths).map_err(|e| {
            RpcErr::new("backend_unavailable", 8, format!("cannot open core log: {e}"))
        })?;
        let log_start = log.metadata().map(|meta| meta.len()).ok();
        let mut command = std::process::Command::new(exe);
        // An auto-spawned core is detached from any caller's systemd session;
        // never let it inherit systemd supervision variables from a shell/CI env.
        command
            .env_remove("INVOCATION_ID")
            .env_remove("NOTIFY_SOCKET")
            .env(Self::AUTOSTART_DEPTH_ENV, "1");
        if mcp {
            command.env(MCP_AUTOSTART, "1");
        } else {
            command.env_remove(MCP_AUTOSTART);
        }
        let mut child = command.arg("core")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(log)
            .process_group(0)
            .spawn()
            .map_err(|e| {
                RpcErr::new(
                    "backend_unavailable",
                    8,
                    format!("cannot start the core: {e}"),
                )
            })?;
        while Instant::now() < deadline {
            if let Some(client) = Self::try_connect(paths) {
                return Ok(client);
            }
            if matches!(child.try_wait(), Ok(Some(_))) {
                if let Some(client) = Self::try_connect(paths) {
                    return Ok(client);
                }
                if let Some(message) = log_start.and_then(|offset| startup_refusal(paths, offset)) {
                    return Err(RpcErr::new("backend_unavailable", 8, crate::util::with_runtime_dir_hint(message)));
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        if let Some(client) = Self::try_connect(paths) {
            return Ok(client);
        }
        Err(RpcErr::new(
            "backend_unavailable",
            8,
            crate::util::with_runtime_dir_hint(format!(
                "the core did not answer on {}; see {}",
                sock.display(),
                paths.log_path().display()
            )),
        ))
    }

    /// Send a whole frame (such as a signed envelope) and return the raw reply
    /// frame, uninterpreted.
    pub fn send_frame(&mut self, mut frame: Value) -> Result<Value, RpcErr> {
        frame["jsonrpc"] = json!("2.0");
        frame["id"] = json!(self.next);
        self.next += 1;
        let lost = |e: std::io::Error| RpcErr::new("backend_unavailable", 8, format!("lost the core: {e}"));
        write_frame(&mut self.stream, &frame).map_err(lost)?;
        read_frame(&mut self.stream)
            .map_err(lost)?
            .ok_or_else(|| RpcErr::new("backend_unavailable", 8, "the core closed the connection"))
    }

    /// Configure a hardware-backed OpenSSH key path used to sign presence
    /// challenges when a gated RPC requests owner presence.
    pub fn set_presence_key(&mut self, key: Option<std::path::PathBuf>) {
        self.presence_key = key;
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
        match self.call_raw(method, params.clone()) {
            Ok(v) => Ok(v),
            Err(e)
                if e.data["presence_required"] == true
                    && self.presence_key.is_some()
                    && method != "presence_challenge" =>
            {
                let key_path = self.presence_key.clone().unwrap();
                let ch = self.call_raw(
                    "presence_challenge",
                    json!({"method": method, "params": params}),
                )?;
                let summary = ch["summary"].as_str().unwrap_or(method);
                eprintln!(
                    "presence required — {} — touch your key...",
                    summonr_proto::util::sanitize_terminal_strict(summary)
                );
                let payload = ch["payload"].as_str().ok_or_else(|| {
                    RpcErr::invalid("presence_challenge reply missing `payload`")
                })?;
                let sig = crate::presence::sign_with_ssh_keygen(&key_path, payload)?;
                let mut signed = params;
                if let Some(obj) = signed.as_object_mut() {
                    obj.insert(
                        "_presence".into(),
                        json!({"nonce": ch["nonce"], "signature": sig}),
                    );
                }
                self.call_raw(method, signed)
            }
            Err(e) => Err(e),
        }
    }

    fn call_raw(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
        if let Some((ref key, core_pub)) = self.signer {
            let nonce = crate::envelope::new_nonce();
            let frame = crate::envelope::seal_request(
                key,
                &core_pub.id(),
                method,
                &params,
                crate::util::now_ms(),
                &nonce,
            );
            let reply = self.send_frame(json!({"signed": frame["signed"]}))?;
            let sealed = json!({"signed": reply.get("signed").cloned().unwrap_or(Value::Null)});
            return match crate::envelope::open_reply(&sealed, &core_pub, &nonce) {
                Ok(outcome) => outcome,
                Err(why) => Err(RpcErr::new(
                    "not_authenticated",
                    4,
                    format!("reply not authenticated: {why}"),
                )),
            };
        }
        let id = self.next;
        self.next += 1;
        let lost = |e: std::io::Error| {
            RpcErr::new("backend_unavailable", 8, format!("lost the core: {e}"))
        };
        write_frame(
            &mut self.stream,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )
        .map_err(lost)?;
        let reply = read_frame(&mut self.stream).map_err(lost)?.ok_or_else(|| {
            RpcErr::new("backend_unavailable", 8, "the core closed the connection")
        })?;
        if let Some(e) = reply.get("error") {
            return Err(RpcErr {
                code: e["data"]["code"].as_str().unwrap_or("error").to_string(),
                message: e["message"].as_str().unwrap_or("unknown error").to_string(),
                exit: e["data"]["exit"].as_i64().unwrap_or(1) as i32,
                data: e["data"]["detail"].clone(),
                arg_index: None,
            });
        }
        Ok(reply["result"].clone())
    }

    /// Open a dedicated streaming subscription for live emitted events.
    /// Dropping the returned receiver closes the subscription.
    #[cfg(test)]
    pub fn subscribe(
        paths: &Paths,
        summon: Option<&str>,
        after: i64,
        slim: bool,
    ) -> Result<std::sync::mpsc::Receiver<Value>, RpcErr> {
        let mut client = Client::connect_existing(paths)?;
        // Clear read timeout so idle streams wait without disconnecting.
        client.stream.set_read_timeout(None).ok();
        client.call(
            "subscribe",
            json!({"summon": summon, "after": after, "slim": slim}),
        )?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some(frame)) = read_frame(&mut client.stream) {
                if frame["method"] == "event" && tx.send(frame["params"].clone()).is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn bb_r16_0006_tether_preserves_signer_and_presence_and_hardens_log_pubkey_io() {
        let root = std::env::temp_dir().join(crate::util::new_id("summonr-rpc-r16"));
        let paths = Paths {
            runtime: root.join("run"),
            state: root.join("state"),
            config: root.join("config"),
        };
        std::fs::create_dir_all(&paths.runtime).unwrap();
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::create_dir_all(&paths.config).unwrap();

        // 1. open_core_log and startup_refusal reject symlinked core.log.
        let target = root.join("victim.log");
        std::fs::write(&target, "summonr core: spoofed\n").unwrap();
        std::os::unix::fs::symlink(&target, paths.state.join("core.log")).unwrap();
        assert!(open_core_log(&paths).is_err(), "open_core_log must reject symlink");
        assert!(startup_refusal(&paths, 0).is_none(), "startup_refusal must reject symlink");

        // 2. startup_refusal ignores embedded `summonr core: ` substrings on untrusted lines.
        std::fs::remove_file(paths.state.join("core.log")).unwrap();
        std::fs::write(
            paths.state.join("core.log"),
            "ritual stderr: summonr core: spoofed error\n",
        )
        .unwrap();
        assert!(
            startup_refusal(&paths, 0).is_none(),
            "embedded substring must not spoof startup_refusal"
        );
        std::fs::write(
            paths.state.join("core.log"),
            "ritual stderr: summonr core: spoofed\nsummonr core: real startup refusal\n",
        )
        .unwrap();
        assert_eq!(
            startup_refusal(&paths, 0).as_deref(),
            Some("real startup refusal")
        );

        // 3. read_bounded_regular_file rejects symlinks and oversized core.pub.
        let real_pub = root.join("real.pub");
        std::fs::write(&real_pub, "ed25519:AAAA").unwrap();
        let sym_pub = paths.config.join("core.pub");
        std::os::unix::fs::symlink(&real_pub, &sym_pub).unwrap();
        assert!(read_bounded_regular_file(&sym_pub, MAX_CORE_PUB_BYTES).is_err());
        std::fs::remove_file(&sym_pub).unwrap();
        std::fs::write(&sym_pub, "x".repeat((MAX_CORE_PUB_BYTES + 10) as usize)).unwrap();
        assert!(read_bounded_regular_file(&sym_pub, MAX_CORE_PUB_BYTES).is_err());

        // 4. Client::build_tether_client preserves signer and presence_key.
        let sock_path = paths.runtime.join("test.sock");
        let _listener = UnixListener::bind(&sock_path).unwrap();
        let stream = UnixStream::connect(&sock_path).unwrap();
        let kp = crate::keys::generate();
        let core_pub = crate::keys::generate().public();
        let presence = root.join("id_ed25519_sk");
        let client = Client {
            stream,
            next: 1,
            signer: Some((std::sync::Arc::new(kp), core_pub)),
            presence_key: Some(presence.clone()),
        };
        let tether_client = client.build_tether_client("s-test").unwrap();
        assert!(tether_client.signer.is_some(), "tether must preserve signer");
        assert_eq!(
            tether_client.signer.as_ref().unwrap().1.id(),
            core_pub.id()
        );
        assert_eq!(tether_client.presence_key.as_ref(), Some(&presence));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r9_autostart_recursion_guard() {
        // Recursion guard: a failing/missing socket path inside a test binary
        // must never spawn a second core process.
        let root = std::env::temp_dir().join(format!(
            "summonr-r9-autostart-{}",
            std::process::id()
        ));
        let paths = Paths {
            config: root.join("config"),
            state: root.join("state"),
            runtime: root.join("run"),
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let err = Client::spawn_and_connect(&paths, deadline, false)
            .err()
            .expect("autostart from test binary must be refused");
        assert_eq!(err.code, "backend_unavailable");
        assert!(
            err.message.contains("test binary") || err.message.contains("SUMMONR_AUTOSTART_DEPTH"),
            "unexpected autostart refusal: {}",
            err.message
        );
        assert!(
            !paths.state.join("core.log").exists(),
            "refused autostart must not even open core.log or spawn a child"
        );
    }
}
