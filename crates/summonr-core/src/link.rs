//! How a client reaches a core: unsigned on the owner's socket (as today), or
//! signed as a familiar, over the local socket or HTTP to a pinned peer.
//! Only this module and `keys` ever touch an agent's private key.

use crate::envelope::{new_nonce, open_reply, seal_request};
use crate::keys::{Keypair, PublicKey};
use crate::rpc::{Client, RpcErr};
use crate::util::{now_ms, Paths};
use serde_json::{json, Value};
use std::sync::Arc;

/// One way to make core calls.
pub trait CoreLink: Send {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr>;
}

impl CoreLink for Client {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
        Client::call(self, method, params)
    }
}

/// Makes a fresh link per use (each MCP worker gets its own).
pub type LinkFactory = Arc<dyn Fn() -> Result<Box<dyn CoreLink>, RpcErr> + Send + Sync>;

/// Sends a signed request frame and returns the core's reply frame.
pub type Sender = Box<dyn FnMut(&Value) -> Result<Value, RpcErr> + Send>;

/// Calls as a familiar: every request signed, every reply verified against
/// the pinned core key and bound to its request's nonce.
pub struct SignedLink {
    key: Arc<Keypair>,
    core: PublicKey,
    send: Sender,
}

impl SignedLink {
    pub fn new(key: Keypair, core: PublicKey, send: Sender) -> SignedLink {
        SignedLink { key: Arc::new(key), core, send }
    }

    pub fn new_shared(key: Arc<Keypair>, core: PublicKey, send: Sender) -> SignedLink {
        SignedLink { key, core, send }
    }
}

impl CoreLink for SignedLink {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
        let nonce = new_nonce();
        let frame = seal_request(&self.key, &self.core.id(), method, &params, now_ms(), &nonce);
        let reply = (self.send)(&frame)?;
        let sealed = json!({"signed": reply.get("signed").cloned().unwrap_or(Value::Null)});
        match open_reply(&sealed, &self.core, &nonce) {
            Ok(outcome) => outcome,
            Err(why) => {
                eprintln!("summonr: rejected a reply: {why}");
                Err(RpcErr::new("not_authenticated", 4, "reply not authenticated"))
            }
        }
    }
}

/// Send a signed frame over this device's core socket.
pub fn socket_send(paths: &Paths, frame: &Value) -> Result<Value, RpcErr> {
    crate::rpc::connect_mcp(paths)?.send_frame(json!({"signed": frame["signed"]}))
}

/// Maximum HTTP response body size accepted from a peer core (8 MiB).
pub const MAX_HTTP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Validate a familiar name as a single safe path segment before joining
/// `config/familiars/<name>.key`.
pub fn validate_familiar_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 128 {
        return Err(format!("invalid familiar name `{name}`: must be 1..=128 bytes"));
    }
    if name == "."
        || name == ".."
        || name.contains("..")
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!(
            "invalid familiar name `{name}`: must be a single safe identifier without path separators or `..`"
        ));
    }
    Ok(())
}

/// Validate a peer core base URL and construct its `/summonr/v1/signed` endpoint.
pub fn validate_peer_endpoint(url: &str) -> Result<String, RpcErr> {
    let trimmed = url.trim();
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| RpcErr::invalid(format!("invalid peer URL `{trimmed}`: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(RpcErr::invalid(format!(
            "peer URL `{trimmed}` must use http or https scheme"
        )));
    }
    if parsed.host_str().is_none() {
        return Err(RpcErr::invalid(format!("peer URL `{trimmed}` has no host")));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(RpcErr::invalid(
            "peer URL must not contain embedded userinfo credentials",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(RpcErr::invalid(
            "peer URL must not contain query parameters or fragments",
        ));
    }
    let base = trimmed.trim_end_matches('/');
    Ok(format!("{base}/summonr/v1/signed"))
}

/// How to reach one pinned peer core's `listen` endpoint.
#[derive(Clone)]
pub struct PeerRoute {
    peer: String,
    endpoint: String,
    /// Set when `peer_tls` names this peer: its certificate instead of the public roots.
    tls: Option<Arc<rustls::ClientConfig>>,
}

impl PeerRoute {
    pub fn new(cfg: &crate::util::Config, peer: &str, url: &str) -> Result<PeerRoute, RpcErr> {
        let endpoint = validate_peer_endpoint(url)?;
        let tls = match cfg.peer_tls.get(peer) {
            Some(_) if !endpoint.starts_with("https://") => {
                return Err(RpcErr::invalid(format!(
                    "peer_tls.{peer} is set, but peer `{peer}` is pinned at `{url}`; use an https:// URL or remove the setting"
                )));
            }
            Some(t) => Some(
                crate::tls::load_client_config(&t.ca)
                    .map_err(|e| RpcErr::invalid(format!("peer_tls.{peer}.ca: {e}")))?,
            ),
            None => None,
        };
        Ok(PeerRoute { peer: peer.to_string(), endpoint, tls })
    }

    /// POST a signed frame and return the peer's reply frame.
    pub fn send(&self, frame: &Value) -> Result<Value, RpcErr> {
        use std::io::Read;
        let endpoint = &self.endpoint;
        let unavailable = |e: String| RpcErr::new("backend_unavailable", 8, format!("cannot reach {endpoint}: {e}"));
        let mut agent = ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(330))
            .try_proxy_from_env(false)
            .redirects(0);
        if let Some(tls) = &self.tls {
            agent = agent.tls_config(Arc::clone(tls));
        }
        let resp = agent
            .build()
            .post(endpoint)
            .set("Content-Type", "application/json")
            .send_string(&frame.to_string());
        let mut buf = Vec::new();
        match resp {
            Ok(r) => {
                r.into_reader()
                    .take((MAX_HTTP_RESPONSE_BYTES + 1) as u64)
                    .read_to_end(&mut buf)
                    .map_err(|e| unavailable(e.to_string()))?;
                if buf.len() > MAX_HTTP_RESPONSE_BYTES {
                    return Err(unavailable(format!(
                        "response body exceeds {MAX_HTTP_RESPONSE_BYTES} byte cap"
                    )));
                }
            }
            Err(ureq::Error::Status(code, _)) => return Err(unavailable(format!("HTTP {code}"))),
            Err(e) => {
                let mut why = e.to_string();
                if self.tls.is_none() && why.contains("UnknownIssuer") {
                    why.push_str(&format!(
                        "; for a self-signed or private certificate, name it in config.yaml under peer_tls.{}.ca",
                        self.peer
                    ));
                }
                return Err(unavailable(why));
            }
        }
        serde_json::from_slice(&buf).map_err(|e| unavailable(format!("not JSON: {e}")))
    }
}

enum ResolvedTarget {
    LocalSocket(Paths),
    PeerHttp(PeerRoute),
}

fn resolve_signed_target(
    paths: &Paths,
    name: &str,
    peer: Option<&str>,
) -> Result<(Arc<Keypair>, PublicKey, ResolvedTarget), String> {
    validate_familiar_name(name)?;
    let key_file = paths.config.join("familiars").join(format!("{name}.key"));
    let key = Arc::new(crate::keys::load(&key_file)?);
    // Pins come from this device's own core, over the owner's socket.
    let mut owner = crate::rpc::connect_mcp(paths).map_err(|e| e.message)?;
    match peer {
        None => {
            let me = owner.call("identity", json!({})).map_err(|e| e.message)?;
            let core = PublicKey::parse(me["key"].as_str().unwrap_or(""))?;
            Ok((key, core, ResolvedTarget::LocalSocket(paths.clone())))
        }
        Some(peer) => {
            let peers = owner.call("peer_list", json!({})).map_err(|e| e.message)?;
            let pinned = peers
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["name"] == peer)
                .ok_or_else(|| format!("no pinned peer `{peer}`; add it with `summonr peer add {peer} url URL key K`"))?;
            let core = PublicKey::parse(pinned["key"].as_str().unwrap_or(""))?;
            let url = pinned["url"].as_str().unwrap_or("").to_string();
            let route = PeerRoute::new(&crate::util::load_config(paths)?, peer, &url).map_err(|e| e.message)?;
            Ok((key, core, ResolvedTarget::PeerHttp(route)))
        }
    }
}

/// The link for `summonr mcp` and other clients: unsigned without a name;
/// otherwise signed with `config/familiars/NAME.key`, to this device's core
/// or to the pinned `peer`.
pub fn link_for(paths: &Paths, name: Option<&str>, peer: Option<&str>) -> Result<Box<dyn CoreLink>, String> {
    if peer.is_none() && !paths.socket().exists() && !paths.db().exists() {
        return Err("no core is running and no state database exists".into());
    }
    let Some(name) = name else {
        if peer.is_some() {
            return Err("a peer needs a familiar: give `as NAME` too".into());
        }
        return crate::rpc::connect_mcp(paths)
            .map(|c| Box::new(c) as Box<dyn CoreLink>)
            .map_err(|e| e.message);
    };
    let (key, core, target) = resolve_signed_target(paths, name, peer)?;
    let send: Sender = match target {
        ResolvedTarget::LocalSocket(p) => Box::new(move |f: &Value| socket_send(&p, f)),
        ResolvedTarget::PeerHttp(route) => Box::new(move |f: &Value| route.send(f)),
    };
    Ok(Box::new(SignedLink::new_shared(key, core, send)))
}

/// Verify that an existing Unix socket path is not a symlink, is a real socket,
/// is not world-writable, and is owned by the current user, root, or a private
/// group-only (`0o007 == 0`) agent directory.
pub fn verify_agent_socket_metadata(path: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("cannot inspect socket {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlinked agent socket {}", path.display()));
    }
    if !meta.file_type().is_socket() {
        return Err(format!("refusing non-socket path {}", path.display()));
    }
    let mode = meta.mode() & 0o777;
    if mode & 0o002 != 0 {
        return Err(format!(
            "refusing world-writable agent socket {} (mode {:04o})",
            path.display(),
            mode
        ));
    }
    let euid = crate::core::principal::core_owner_uid();
    let uid = meta.uid();
    if uid != euid && uid != 0 && (mode & 0o007 != 0) {
        return Err(format!(
            "refusing agent socket {} owned by uid {uid} with world-accessible mode {:04o}",
            path.display(),
            mode
        ));
    }
    if let Some(parent) = path.parent() {
        if let Ok(pmeta) = std::fs::symlink_metadata(parent) {
            if pmeta.file_type().is_symlink() {
                return Err(format!(
                    "refusing agent socket {} inside symlinked directory {}",
                    path.display(),
                    parent.display()
                ));
            }
            let pmode = pmeta.mode() & 0o7777;
            if (pmode & 0o002 != 0) && (pmode & 0o1000 == 0) {
                return Err(format!(
                    "refusing agent socket {} inside world-writable directory {}",
                    path.display(),
                    parent.display()
                ));
            }
        }
    }
    Ok(())
}

fn is_existing_socket(path: &std::path::Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.file_type().is_socket())
        .unwrap_or(false)
}

/// Auto-discover an `agent.sock` when `core.sock` is not readable/present,
/// validating socket ownership/mode via metadata without a racy connect-drop probe.
pub fn discover_agent_socket(paths: &Paths) -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = paths.home() {
        candidates.push(home.join("agents").join("agent.sock"));
    }
    if let Some(parent) = paths.runtime.parent() {
        candidates.push(parent.join("summonr-agents").join("agent.sock"));
    }
    candidates.push(std::path::PathBuf::from("/run/summonr-agents/agent.sock"));
    candidates
        .into_iter()
        .find(|p| verify_agent_socket_metadata(p).is_ok())
}

/// Resolve the effective `agent.sock` path from explicit `--socket`,
/// `SUMMONR_SOCKET` environment variable, or auto-discovery when `core.sock`
/// is not present. Validates owner UID and permissions on any existing socket
/// without opening a racy connect-drop probe.
pub fn resolve_agent_socket(
    paths: &Paths,
    peer: Option<&str>,
    socket: Option<&std::path::Path>,
) -> Result<Option<std::path::PathBuf>, String> {
    if let Some(p) = socket {
        if peer.is_some() {
            return Err("`--socket` cannot be combined with `--via`".into());
        }
        if std::fs::symlink_metadata(p).is_ok() {
            verify_agent_socket_metadata(p)?;
        }
        return Ok(Some(p.to_path_buf()));
    }
    if peer.is_none() {
        if let Some(env_sock) = std::env::var_os("SUMMONR_SOCKET") {
            let s = env_sock.to_string_lossy();
            if !s.trim().is_empty() {
                let p = std::path::PathBuf::from(env_sock);
                if std::fs::symlink_metadata(&p).is_ok() {
                    verify_agent_socket_metadata(&p)?;
                }
                return Ok(Some(p));
            }
        }
        if !is_existing_socket(&paths.socket()) {
            return Ok(discover_agent_socket(paths));
        }
    }
    Ok(None)
}

/// The error for an `agent.sock` nobody asked for: it was tried only because
/// `core.sock` did not answer, so say that first. The agent socket drops an
/// unmapped OS user without a reply, which alone reads as "lost the core".
fn discovered_agent_socket_failure(
    paths: &Paths,
    agent_sock: &std::path::Path,
    cause: &str,
    hint: Option<String>,
) -> String {
    let mut message = format!(
        "no core answers on {}; the agent socket {} was tried instead and refused ({cause}): it serves only OS users mapped in `agents.users`",
        paths.socket().display(),
        agent_sock.display()
    );
    if let Some(hint) = hint {
        message.push_str("; ");
        message.push_str(&hint);
    }
    message
}

/// Like `factory`, with support for connecting to an owner's `agent.sock` via
/// `--socket PATH`, `SUMMONR_SOCKET`, or auto-discovery when `core.sock` is not readable.
/// Returns `(factory, Some((os_user, familiar)))` when using `agent.sock`.
pub fn factory_with_socket(
    paths: &Paths,
    name: Option<&str>,
    peer: Option<&str>,
    socket: Option<&std::path::Path>,
) -> Result<(LinkFactory, Option<(String, String)>), String> {
    let resolved_sock = resolve_agent_socket(paths, peer, socket)?;
    if let Some(sock_path) = resolved_sock {
        // Named by the caller, or found because `core.sock` did not answer?
        let discovered = socket.is_none()
            && std::env::var_os("SUMMONR_SOCKET").is_none_or(|s| s.to_string_lossy().trim().is_empty());
        let explain = |e: RpcErr| {
            if discovered {
                discovered_agent_socket_failure(paths, &sock_path, &e.message, crate::util::runtime_dir_hint())
            } else {
                e.message
            }
        };
        let mut client = Client::connect_socket(&sock_path).map_err(explain)?;
        let who = client.call("agent_whoami", json!({})).map_err(explain)?;
        crate::rpc::report_core_version(&who);
        let fam = who["familiar"]
            .as_str()
            .ok_or_else(|| "agent.sock did not return a familiar identity".to_string())?
            .to_string();
        let user = who["user"].as_str().unwrap_or("").to_string();
        if let Some(expected) = name {
            if expected != fam {
                return Err(format!(
                    "familiar mismatch: `--name {expected}` does not match agent.sock familiar `{fam}` (OS user `{user}`)"
                ));
            }
        }
        let sock_clone = sock_path.clone();
        let factory: LinkFactory = Arc::new(move || {
            Client::connect_socket(&sock_clone).map(|c| Box::new(c) as Box<dyn CoreLink>)
        });
        return Ok((factory, Some((user, fam))));
    }
    factory(paths, name, peer).map(|f| (f, None))
}

/// A factory over `link_for`, checked once up front so a bad name or key file
/// fails at startup rather than on the first tool call, and reusing the
/// resolved key + pinned core key across worker calls.
pub fn factory(paths: &Paths, name: Option<&str>, peer: Option<&str>) -> Result<LinkFactory, String> {
    if let Some(name) = name {
        if peer.is_none() && !paths.socket().exists() && !paths.db().exists() {
            return Err("no core is running and no state database exists".into());
        }
        let (key, core, target) = resolve_signed_target(paths, name, peer)?;
        if let ResolvedTarget::PeerHttp(ref route) = target {
            let ping = route.clone();
            let mut link = SignedLink::new_shared(
                Arc::clone(&key),
                core,
                Box::new(move |f: &Value| ping.send(f)),
            );
            if let Ok(status) = link.call("ping", json!({})) {
                crate::rpc::report_core_version(&status);
            }
        }
        let target = Arc::new(target);
        return Ok(Arc::new(move || {
            let key = Arc::clone(&key);
            let send: Sender = match target.as_ref() {
                ResolvedTarget::LocalSocket(p) => {
                    let p = p.clone();
                    Box::new(move |f: &Value| socket_send(&p, f))
                }
                ResolvedTarget::PeerHttp(route) => {
                    let route = route.clone();
                    Box::new(move |f: &Value| route.send(f))
                }
            };
            Ok(Box::new(SignedLink::new_shared(key, core, send)))
        }));
    }
    let (paths, peer) = (paths.clone(), peer.map(String::from));
    Ok(Arc::new(move || {
        link_for(&paths, None, peer.as_deref()).map_err(|e| RpcErr::new("backend_unavailable", 8, e))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovered_agent_socket_failure_names_the_missing_core_socket_first() {
        let p = Paths { runtime: "/s/run".into(), state: "/s/state".into(), config: "/s/config".into() };
        let sock = std::path::Path::new("/run/summonr-agents/agent.sock");
        let plain = discovered_agent_socket_failure(&p, sock, "lost the core: Connection reset by peer (os error 104)", None);
        assert!(plain.starts_with("no core answers on /s/run/core.sock; the agent socket /run/summonr-agents/agent.sock was tried instead"), "{plain}");
        assert!(plain.contains("Connection reset by peer"), "{plain}");
        assert!(plain.contains("agents.users"), "{plain}");
        let hinted = discovered_agent_socket_failure(&p, sock, "x", Some("XDG_RUNTIME_DIR is not set".into()));
        assert!(hinted.ends_with("; XDG_RUNTIME_DIR is not set"), "{hinted}");
    }
    use base64::Engine;
    use crate::core::Core;
    use crate::util::{new_id, Paths};
    use serde_json::json;
    use std::time::Duration;

    /// A core serving a temporary home on its socket, with `total-receipt`
    /// inscribed and familiar `alpha` allowed to call it.
    fn serving() -> (Paths, Arc<Core>) {
        let root = std::env::temp_dir().join(new_id("summonr-link"));
        let p = Paths { runtime: root.join("run"), state: root.join("state"), config: root.join("config") };
        let core = Core::open(p.clone()).unwrap();
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let ritual = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join("tests/fixtures/rituals/total-receipt.yaml");
        core.dispatch("inscribe", json!({"path": ritual.to_str().unwrap()})).unwrap();
        core.dispatch("familiar_new", json!({"name": "alpha"})).unwrap();
        core.dispatch("familiar_allow", json!({"name": "alpha", "rituals": ["total-receipt"]})).unwrap();
        let serving = core.clone();
        std::thread::spawn(move || serving.serve());
        for _ in 0..200 {
            if std::os::unix::net::UnixStream::connect(p.socket()).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        (p, core)
    }

    fn done(p: &Paths, core: &Core) {
        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn signed_link_round_trip_over_socket() {
        let (p, core) = serving();
        let mut link = link_for(&p, Some("alpha"), None).unwrap();
        let listed = link.call("rituals", json!({})).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
        let started = link
            .call("invoke", json!({"target": "total-receipt", "args": {"text": "{\"amounts_minor\":[100,25]}"}}))
            .unwrap();
        let id = started["summon"].as_str().unwrap();
        assert_eq!(
            core.summon_principal_of(id),
            Some(crate::core::principal::PrincipalId::Familiar("alpha".into()))
        );
        let ended = link.call("wait", json!({"summon": id, "timeout_ms": 10000})).unwrap();
        assert_eq!(ended["result"]["total_minor"], 125, "{ended}");
        // Errors come back signed too, and intact.
        let e = link.call("grant", json!({})).unwrap_err();
        assert_eq!(e.code, "not_authorized");
        done(&p, &core);
    }

    #[test]
    fn tampered_reply_rejected() {
        let (p, core) = serving();
        let key = crate::keys::load(&p.config.join("familiars/alpha.key")).unwrap();
        let paths = p.clone();
        let mut link = SignedLink::new(
            key,
            core.key.public(),
            Box::new(move |frame: &Value| {
                let mut reply = socket_send(&paths, frame)?;
                let b64 = base64::engine::general_purpose::STANDARD;
                let mut bytes = b64.decode(reply["signed"]["payload"].as_str().unwrap()).unwrap();
                let last = bytes.len() - 2;
                bytes[last] ^= 1;
                reply["signed"]["payload"] = json!(b64.encode(bytes));
                Ok(reply)
            }),
        );
        let e = link.call("rituals", json!({})).unwrap_err();
        assert_eq!((e.code.as_str(), e.message.as_str()), ("not_authenticated", "reply not authenticated"));
        done(&p, &core);
    }

    #[test]
    fn reply_from_other_core_rejected() {
        let (p, core) = serving();
        let key = crate::keys::load(&p.config.join("familiars/alpha.key")).unwrap();
        let paths = p.clone();
        // Pinned to a key that is not this core's.
        let mut link = SignedLink::new(key, crate::keys::generate().public(), Box::new(move |f: &Value| socket_send(&paths, f)));
        let e = link.call("rituals", json!({})).unwrap_err();
        assert_eq!(e.code, "not_authenticated");
        done(&p, &core);
    }

    #[test]
    fn missing_key_file_is_clear_error() {
        let (p, core) = serving();
        let e = link_for(&p, Some("nobody"), None).err().unwrap();
        assert!(e.contains("familiars/nobody.key"), "{e}");
        let e = link_for(&p, Some("alpha"), Some("nowhere")).err().unwrap();
        assert!(e.contains("nowhere"), "{e}");
        done(&p, &core);
    }

    #[test]
    fn unsigned_link_is_todays_client() {
        let (p, core) = serving();
        let mut link = link_for(&p, None, None).unwrap();
        assert!(link.call("identity", json!({})).is_ok(), "the owner's socket is unchanged");
        done(&p, &core);
    }

    #[test]
    fn mcp_uses_summonr_socket_env() {
        let root = std::env::temp_dir().join(new_id("summonr-mcp-env"));
        let p = Paths {
            runtime: root.join("run"),
            state: root.join("state"),
            config: root.join("config"),
        };
        let sock = "/run/summonr-agents/agent.sock";
        // SAFETY: test-local env var cleaned up immediately after assertion.
        unsafe { std::env::set_var("SUMMONR_SOCKET", sock) };
        let got = resolve_agent_socket(&p, None, None).unwrap();
        unsafe { std::env::remove_var("SUMMONR_SOCKET") };
        assert_eq!(got, Some(std::path::PathBuf::from(sock)));
    }

    #[test]
    fn r21_0004_link_for_rejects_traversal_http_send_validates_url_and_socket_checks_mode() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        // 1. Familiar name path traversal rejected.
        for bad in ["../../outside", "../x", "a/b", "a\\b", "..", ".", "", "bad\nname"] {
            assert!(
                validate_familiar_name(bad).is_err(),
                "expected traversal/invalid familiar name `{bad}` to be rejected"
            );
        }
        let (p, core) = serving();
        let err = link_for(&p, Some("../../outside"), None).err().unwrap();
        assert!(err.contains("invalid familiar name"), "{err}");
        done(&p, &core);

        // 2. http_send URL validation: rejects non-http/https, query, fragment, userinfo; strips trailing slash.
        assert_eq!(
            validate_peer_endpoint("https://peer.example:8443/").unwrap(),
            "https://peer.example:8443/summonr/v1/signed"
        );
        for bad_url in [
            "file:///etc/passwd",
            "ftp://peer.example",
            "http://peer.example?x=1",
            "http://peer.example#frag",
            "http://user:pass@peer.example",
            "not-a-url",
        ] {
            assert!(
                validate_peer_endpoint(bad_url).is_err(),
                "expected invalid peer URL `{bad_url}` to be rejected"
            );
            assert!(
                PeerRoute::new(&Default::default(), "p", bad_url).is_err(),
                "expected http_send to reject `{bad_url}`"
            );
        }

        // 3. http_send enforces MAX_HTTP_RESPONSE_BYTES cap on oversized responses.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 512];
                while let Ok(n) = std::io::Read::read(&mut stream, &mut tmp) {
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&tmp[..n]);
                    if let Some(hdr_end) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        if req_buf[hdr_end + 4..].contains(&b'}') {
                            break;
                        }
                    }
                }
                let total = MAX_HTTP_RESPONSE_BYTES + 4096;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(header.as_bytes());
                let chunk = vec![b' '; 64 * 1024];
                let mut sent = 0;
                while sent < total {
                    let n = (total - sent).min(chunk.len());
                    if stream.write_all(&chunk[..n]).is_err() {
                        break;
                    }
                    sent += n;
                }
                let _ = stream.flush();
            }
        });
        let cap_err = PeerRoute::new(&Default::default(), "p", &format!("http://{addr}")).unwrap().send(&json!({"signed": null})).unwrap_err();
        assert!(
            cap_err.message.contains("exceeds"),
            "expected oversized HTTP response cap error: {cap_err:?}"
        );
        let _ = server.join();

        // 4. resolve_agent_socket / verify_agent_socket_metadata rejects symlink, non-socket, and world-writable socket.
        let root = std::env::temp_dir().join(new_id("summonr-r21-0004"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sock_path = root.join("agent.sock");
        let _unix = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o660)).unwrap();
        assert!(verify_agent_socket_metadata(&sock_path).is_ok());

        // World-writable socket must be refused.
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o666)).unwrap();
        let ww_err = verify_agent_socket_metadata(&sock_path).unwrap_err();
        assert!(ww_err.contains("world-writable"), "{ww_err}");

        // Symlinked socket must be refused.
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o660)).unwrap();
        let sym_path = root.join("link.sock");
        std::os::unix::fs::symlink(&sock_path, &sym_path).unwrap();
        let sym_err = verify_agent_socket_metadata(&sym_path).unwrap_err();
        assert!(sym_err.contains("symlink"), "{sym_err}");

        // Regular file must be refused.
        let reg_path = root.join("regular.sock");
        std::fs::write(&reg_path, b"not a socket").unwrap();
        let reg_err = verify_agent_socket_metadata(&reg_path).unwrap_err();
        assert!(reg_err.contains("non-socket"), "{reg_err}");

        let _ = std::fs::remove_dir_all(&root);
    }
}
