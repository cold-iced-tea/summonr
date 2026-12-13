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
    key: Keypair,
    core: PublicKey,
    send: Sender,
}

impl SignedLink {
    pub fn new(key: Keypair, core: PublicKey, send: Sender) -> SignedLink {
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

/// POST a signed frame to a peer core's `listen` endpoint.
pub fn http_send(url: &str, frame: &Value) -> Result<Value, RpcErr> {
    let endpoint = format!("{url}/summonr/v1/signed");
    let unavailable = |e: String| RpcErr::new("backend_unavailable", 8, format!("cannot reach {endpoint}: {e}"));
    let resp = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(330))
        .build()
        .post(&endpoint)
        .set("Content-Type", "application/json")
        .send_string(&frame.to_string());
    let body = match resp {
        Ok(r) => r.into_string().map_err(|e| unavailable(e.to_string()))?,
        Err(ureq::Error::Status(code, _)) => return Err(unavailable(format!("HTTP {code}"))),
        Err(e) => return Err(unavailable(e.to_string())),
    };
    serde_json::from_str(&body).map_err(|e| unavailable(format!("not JSON: {e}")))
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
    let key_file = paths.config.join("familiars").join(format!("{name}.key"));
    let key = crate::keys::load(&key_file)?;
    // Pins come from this device's own core, over the owner's socket.
    let mut owner = crate::rpc::connect_mcp(paths).map_err(|e| e.message)?;
    match peer {
        None => {
            let me = owner.call("identity", json!({})).map_err(|e| e.message)?;
            let core = PublicKey::parse(me["key"].as_str().unwrap_or(""))?;
            let paths = paths.clone();
            Ok(Box::new(SignedLink::new(key, core, Box::new(move |f: &Value| socket_send(&paths, f)))))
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
            Ok(Box::new(SignedLink::new(key, core, Box::new(move |f: &Value| http_send(&url, f)))))
        }
    }
}

/// Auto-discover an `agent.sock` when `core.sock` is not readable/present.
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
        .find(|p| p.exists() && std::os::unix::net::UnixStream::connect(p).is_ok())
}

/// Resolve the effective `agent.sock` path from explicit `--socket`,
/// `SUMMONR_SOCKET` environment variable, or auto-discovery when `core.sock`
/// is not reachable.
pub fn resolve_agent_socket(
    paths: &Paths,
    peer: Option<&str>,
    socket: Option<&std::path::Path>,
) -> Result<Option<std::path::PathBuf>, String> {
    if let Some(p) = socket {
        if peer.is_some() {
            return Err("`--socket` cannot be combined with `--via`".into());
        }
        return Ok(Some(p.to_path_buf()));
    }
    if peer.is_none() {
        if let Some(env_sock) = std::env::var_os("SUMMONR_SOCKET") {
            let s = env_sock.to_string_lossy();
            if !s.trim().is_empty() {
                return Ok(Some(std::path::PathBuf::from(env_sock)));
            }
        }
        if std::os::unix::net::UnixStream::connect(paths.socket()).is_err() {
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
/// fails at startup rather than on the first tool call.
pub fn factory(paths: &Paths, name: Option<&str>, peer: Option<&str>) -> Result<LinkFactory, String> {
    if name.is_some() {
        let mut link = link_for(paths, name, peer)?;
        if peer.is_some() {
            if let Ok(status) = link.call("ping", json!({})) {
                crate::rpc::report_core_version(&status);
            }
        }
    }
    let (paths, name, peer) = (paths.clone(), name.map(String::from), peer.map(String::from));
    Ok(Arc::new(move || {
        link_for(&paths, name.as_deref(), peer.as_deref()).map_err(|e| RpcErr::new("backend_unavailable", 8, e))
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
}
