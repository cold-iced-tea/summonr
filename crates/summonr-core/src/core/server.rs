//! Unix socket server loop and live event subscriptions.

use super::*;
use std::os::fd::RawFd;
use std::sync::atomic::AtomicUsize;

/// The stream remains borrowed throughout the registration, so its descriptor
/// cannot be reused before removal, including on early backlog errors.
struct Subscription<'a> {
    core: &'a Core,
    fd: RawFd,
}

impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        self.core
            .event_subs
            .lock()
            .unwrap()
            .retain(|s| s.fd != self.fd);
    }
}

fn peer_closed(fd: RawFd) -> bool {
    // A read half-close is valid for a subscriber. Only a hangup or socket
    // error terminates the stream, without consuming any client bytes.
    let mut p = libc::pollfd {
        fd,
        events: 0,
        revents: 0,
    };
    // SAFETY: p is a single initialized, writable pollfd for the borrowed stream.
    let n = unsafe { libc::poll(&mut p, 1, 0) };
    n > 0 && p.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

static STOP_SIGNALS: AtomicUsize = AtomicUsize::new(0);

#[cfg(unix)]
extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    STOP_SIGNALS.fetch_add(1, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_stop_signal_handlers() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_stop_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        let _ = libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        let _ = libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    });
}

impl Core {
    /// Check the unsigned-socket front gate (peer UID, RBAC/org signed-only
    /// gate, and `caller`) and resolve the request's canonical principal.
    fn authorize_unsigned_entry(
        &self,
        peer_is_owner: bool,
        method: &str,
        params: &Value,
    ) -> Result<principal::PrincipalId, RpcErr> {
        if !peer_is_owner {
            if method == "ping" {
                return Ok(principal::PrincipalId::Agent);
            }
            self.record_audit(
                "socket.unsigned_refused",
                method,
                "denied",
                json!({"reason": "peer uid is not the core owner"}),
            );
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!("unsigned `{method}` requires the core owner's uid"),
            ));
        }
        let key_channel = self.cfg.core.owner_channel == crate::util::OwnerChannel::Key;
        let org_active = !matches!(
            self.org_mode(),
            Ok(org::OrgMode::Off | org::OrgMode::Initialized)
        );
        let require_signed = key_channel || org_active;
        // `owner_key_init` is permitted on the unsigned owner socket ONLY while
        // no owner key is registered yet (Settled #1).
        let bootstrap_owner_key = method == "owner_key_init"
            && !org_active
            && !self.owner_has_key().unwrap_or(true);
        if require_signed
            && !bootstrap_owner_key
            && !matches!(
                method,
                "ping" | "identity" | "chain_verify" | "audit_verify"
            )
        {
            self.record_audit(
                "rbac.unsigned_refused",
                method,
                "denied",
                json!({"reason": "signed requests are required"}),
            );
            let message = if method == "propose_ritual" {
                proposals::REVIEW_UNAVAILABLE.to_string()
            } else {
                format!("signed owner/operator channel is active; `{method}` requires a signed request")
            };
            return Err(RpcErr::new("not_authorized", 4, message));
        }
        let who = match params.get("caller") {
            None | Some(Value::Null) => principal::PrincipalId::Owner,
            Some(Value::String(s)) if s.is_empty() => principal::PrincipalId::Owner,
            Some(Value::String(s)) if s == "agent" => principal::PrincipalId::Agent,
            Some(other) => {
                self.record_audit(
                    "socket.unsigned_refused",
                    method,
                    "denied",
                    json!({"caller": other, "reason": "unsigned caller cannot claim non-owner/agent identity"}),
                );
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    "unsigned requests may only omit caller or declare `agent`",
                ));
            }
        };
        Ok(who)
    }

    /// Handle one unsigned JSON-RPC request arriving on `core.sock`.
    /// Checks peer UID, the RBAC/org signed-only gate, and `caller`, binds
    /// `PrincipalGuard`, and dispatches (or hands `subscribe` to `stream`).
    /// Returns `None` when `subscribe` consumed the connection stream.
    pub(super) fn handle_unsigned_request(
        self: &Arc<Self>,
        peer_is_owner: bool,
        req: &Value,
        stream: Option<&mut std::os::unix::net::UnixStream>,
    ) -> Option<Result<Value, RpcErr>> {
        let method = req["method"].as_str().unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
        let who = match self.authorize_unsigned_entry(peer_is_owner, method, &params) {
            Ok(who) => who,
            Err(e) => return Some(Err(e)),
        };
        let _principal = principal::PrincipalGuard::enter(who.clone());
        if method == "subscribe" {
            if let Err(e) = self.authorize_rpc(&who, method) {
                return Some(Err(e));
            }
            if let Some(stream) = stream {
                self.serve_subscribe(stream, req["id"].clone(), &params);
                return None;
            }
            return Some(Ok(json!({"subscribed": true})));
        }
        // `run --wait --cancel-on-drop`: a client killed mid-wait cancels its
        // summon instead of leaving it running (and holding a model) unattended.
        let done = Arc::new(AtomicBool::new(false));
        let tether = stream
            .filter(|_| method == "wait" && params["cancel_on_drop"] == true)
            .and_then(|s| {
                params["summon"].as_str().map(String::from).and_then(|summon| {
                    let c = self.clone();
                    let tether_principal = who.clone();
                    let tether_actor = audit::current_actor();
                    watch_for_drop(s, done.clone(), move || {
                        let _actor = audit::ActorGuard::enter(tether_actor);
                        let _principal = principal::PrincipalGuard::enter(tether_principal);
                        eprintln!("summonr core: the client waiting on {summon} went away; cancelling it");
                        let _ = c.dispatch("cancel", json!({"summon": summon}));
                    })
                    .ok()
                })
            });
        let result = self.dispatch(method, params);
        done.store(true, Ordering::SeqCst);
        if let Some(t) = tether {
            let _ = t.join();
        }
        Some(result)
    }

    /// Stream stored backlog and live emitted events to a subscribed socket client.
    pub(super) fn serve_subscribe(&self, stream: &mut std::os::unix::net::UnixStream, id: Value, params: &Value) {
        if let Err(e) = self.storage_health() {
            let _ = write_frame(
                stream,
                &json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": e.message, "data": {"code": e.code, "exit": e.exit, "detail": e.data}}}),
            );
            return;
        }
        let summon = match params["summon"].as_str() {
            Some(raw) => match self.resolve_summon_id(raw, None) {
                Ok(resolved) => Some(resolved),
                Err(e) if e.code == "not_found" => Some(raw.to_string()),
                Err(e) => {
                    let _ = write_frame(
                        stream,
                        &json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": e.message, "data": {"code": e.code, "exit": e.exit, "detail": e.data}}}),
                    );
                    return;
                }
            },
            None => None,
        };
        let after = params["after"].as_i64().unwrap_or(0);
        let slim = params["slim"].as_bool().unwrap_or(false);
        let (tx, rx) = std::sync::mpsc::sync_channel(EVENT_SUB_QUEUE);
        let registration = Subscription {
            core: self,
            fd: stream.as_raw_fd(),
        };
        self.event_subs.lock().unwrap().push(EventSub {
            fd: registration.fd,
            summon: summon.clone(),
            slim,
            tx,
        });
        if write_frame(
            stream,
            &json!({"jsonrpc": "2.0", "id": id, "result": {"subscribed": true, "after": after}}),
        )
        .is_err()
        {
            return;
        }
        let mut last_by_summon: HashMap<String, i64> = HashMap::new();
        let backlog: Vec<Value> = {
            let db = self.db.lock().unwrap();
            let sql = if summon.is_some() {
                "SELECT summon, seq, ts, kind, text, data FROM events WHERE summon=?1 AND seq>?2 ORDER BY seq LIMIT 5000"
            } else {
                "SELECT summon, seq, ts, kind, text, data FROM events WHERE (?1 = '' OR summon=?1) AND seq>?2 ORDER BY ts, seq LIMIT 5000"
            };
            let filter = summon.as_deref().unwrap_or("");
            db.prepare(sql)
                .and_then(|mut st| {
                    let rows = st.query_map(params![filter, after], |r| {
                        let mut v = json!({
                            "summon": r.get::<_, String>(0)?,
                            "seq": r.get::<_, i64>(1)?,
                            "ts": r.get::<_, i64>(2)?,
                            "kind": r.get::<_, String>(3)?,
                            "text": r.get::<_, String>(4)?,
                        });
                        if !slim {
                            v["data"] = parse_json(Some(r.get::<_, String>(5)?))?;
                        }
                        Ok(v)
                    })?;
                    Ok(rows.filter_map(Result::ok).collect())
                })
                .unwrap_or_default()
        };
        for ev in backlog {
            if let (Some(sid), Some(seq)) = (ev["summon"].as_str(), ev["seq"].as_i64()) {
                last_by_summon.insert(sid.to_string(), seq);
            }
            if write_frame(stream, &json!({"jsonrpc": "2.0", "method": "event", "params": ev})).is_err() {
                return;
            }
        }
        while !self.stop.load(Ordering::SeqCst) {
            match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(ev) => {
                    if let (Some(sid), Some(seq)) = (ev["summon"].as_str(), ev["seq"].as_i64()) {
                        if last_by_summon.get(sid).is_some_and(|&prev| seq <= prev) {
                            continue;
                        }
                        last_by_summon.insert(sid.to_string(), seq);
                    }
                    if write_frame(stream, &json!({"jsonrpc": "2.0", "method": "event", "params": ev})).is_err() {
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if peer_closed(registration.fd) {
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    /// Serve until asked to stop.
    pub fn serve(self: Arc<Self>) -> Result<(), String> {
        let sock = self.paths.socket();
        let socket_id = |p: &std::path::Path| {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(p).ok().map(|m| (m.dev(), m.ino()))
        };
        let unlink_if_same_socket = |p: &std::path::Path, expected: Option<(u64, u64)>| {
            if expected.is_some() && socket_id(p) == expected {
                let _ = std::fs::remove_file(p);
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, PermissionsExt};
            if let Some(parent) = sock.parent() {
                let pmeta = std::fs::symlink_metadata(parent)
                    .map_err(|e| format!("cannot inspect {}: {e}", parent.display()))?;
                if pmeta.file_type().is_symlink() || !pmeta.file_type().is_dir() {
                    return Err(format!(
                        "refusing to bind socket inside non-directory or symlink {}",
                        parent.display()
                    ));
                }
                // Keep runtime directory 0700 so core.sock cannot be accessed
                // between bind() and chmod(0600).
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("cannot chmod {}: {e}", parent.display()))?;
            }
            match std::fs::symlink_metadata(&sock) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
                        return Err(format!(
                            "refusing to remove non-socket at {}",
                            sock.display()
                        ));
                    }
                    if std::os::unix::net::UnixStream::connect(&sock).is_ok() {
                        return Err(format!("a core is already serving {}", sock.display()));
                    }
                    std::fs::remove_file(&sock)
                        .map_err(|e| format!("cannot remove stale {}: {e}", sock.display()))?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot inspect {}: {e}", sock.display())),
            }
        }
        let listener = UnixListener::bind(&sock)
            .map_err(|e| format!("cannot bind {}: {e}", sock.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) =
                std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))
            {
                let _ = std::fs::remove_file(&sock);
                return Err(format!("cannot chmod {}: {e}", sock.display()));
            }
        }
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        // The socket is the only way in. If it is removed or replaced (the
        // home was deleted, the runtime dir cleared, another core bound it),
        // nothing can reach this core again, so it ends.
        let bound = socket_id(&sock);
        let mut checked = std::time::Instant::now();
        let agent_listener = match &self.resolved_agents {
            Some(resolved) => {
                let (listener, path) = agent_socket::bind_agent_socket(resolved)?;
                let agent_bound = socket_id(&path);
                eprintln!(
                    "summonr core {} serving agent.sock at {} (group {})",
                    env!("CARGO_PKG_VERSION"),
                    path.display(),
                    resolved.group
                );
                Some((listener, path, agent_bound, resolved.clone()))
            }
            None => None,
        };
        let poller = self.clone();
        std::thread::spawn(move || poller.pact_poller());
        #[cfg(unix)]
        install_stop_signal_handlers();
        let sig_base = STOP_SIGNALS.load(Ordering::SeqCst);
        eprintln!(
            "summonr core {} serving {}",
            env!("CARGO_PKG_VERSION"),
            sock.display()
        );
        let mut stopped_by_signal = false;
        while !self.stop.load(Ordering::SeqCst) {
            if STOP_SIGNALS.load(Ordering::SeqCst) > sig_base {
                stopped_by_signal = true;
                break;
            }
            let mut accepted = false;
            if let Some((ref alistener, _, _, ref resolved)) = agent_listener {
                match alistener.accept() {
                    Ok((stream, _)) => {
                        accepted = true;
                        let core = self.clone();
                        let resolved = resolved.clone();
                        std::thread::spawn(move || core.serve_agent_connection(resolved, stream));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => eprintln!("agent.sock accept failed: {e}"),
                }
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let core = self.clone();
                    stream.set_nonblocking(false).ok();
                    std::thread::spawn(move || {
                        let _actor = audit::ActorGuard::enter(audit::peer_cred_actor(&stream));
                        let peer_is_owner = principal::peer_is_core_owner(&stream);
                        while let Ok(Some(req)) = read_frame(&mut stream) {
                            let id = req["id"].clone();
                            if req.get("signed").is_some() {
                                let transport_ok = req.as_object().is_some_and(|m| {
                                    m.keys().all(|k| matches!(k.as_str(), "signed" | "jsonrpc" | "id"))
                                });
                                let envelope_frame = if transport_ok {
                                    json!({"signed": req["signed"]})
                                } else {
                                    req.clone()
                                };
                                let sealed = core.handle_signed(&envelope_frame);
                                let reply = json!({"jsonrpc": "2.0", "id": id, "signed": sealed["signed"]});
                                if write_frame(&mut stream, &reply).is_err() {
                                    break;
                                }
                                continue;
                            }
                            let Some(outcome) = core.handle_unsigned_request(peer_is_owner, &req, Some(&mut stream)) else {
                                break;
                            };
                            let reply = match outcome {
                                Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                                Err(e) => {
                                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": e.message, "data": {"code": e.code, "exit": e.exit, "detail": e.data}}})
                                }
                            };
                            if write_frame(&mut stream, &reply).is_err() {
                                break;
                            }
                        }
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if !accepted {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
                Err(e) => eprintln!("accept failed: {e}"),
            }
            if checked.elapsed() >= Duration::from_secs(1) {
                checked = std::time::Instant::now();
                if socket_id(&sock) != bound {
                    eprintln!("summonr core: {} was removed or replaced; stopping", sock.display());
                    self.stop.store(true, Ordering::SeqCst);
                    self.pin_table.clear();
                    if let Some((_, ref apath, agent_bound, _)) = agent_listener {
                        unlink_if_same_socket(apath, agent_bound);
                    }
                    return Ok(());
                }
            }
        }
        drop(listener);
        if let Some((alistener, ref apath, agent_bound, _)) = agent_listener {
            drop(alistener);
            unlink_if_same_socket(apath, agent_bound);
        }
        unlink_if_same_socket(&sock, bound);
        if stopped_by_signal {
            self.drain_active_on_signal(&STOP_SIGNALS, sig_base);
        }
        self.stop.store(true, Ordering::SeqCst);
        self.pin_table.clear();
        Ok(())
    }

    fn drain_active_on_signal(&self, signals: &AtomicUsize, sig_base: usize) {
        let initial = self.active.lock().unwrap().len();
        if initial == 0 {
            eprintln!("summonr core: received stop signal with circle empty; stopping cleanly");
            return;
        }
        eprintln!(
            "summonr core: received stop signal; waiting for {initial} active summon(s) to finish (send again to cancel)"
        );
        let mut cancelled = false;
        loop {
            let remaining = self.active.lock().unwrap().len();
            if remaining == 0 {
                eprintln!("summonr core: active summons drained; stopping cleanly");
                break;
            }
            if !cancelled && signals.load(Ordering::SeqCst) >= sig_base + 2 {
                eprintln!(
                    "summonr core: received second stop signal; cancelling {remaining} active summon(s)"
                );
                for flag in self.active.lock().unwrap().values() {
                    flag.store(true, Ordering::SeqCst);
                }
                cancelled = true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(test)]
mod signal_tests {
    use super::*;

    #[test]
    fn drain_active_on_signal_waits_for_active_summon_and_cancels_on_second_signal() {
        let dir = crate::store::test_support::TempDir::new("summonr-sigterm-drain");
        let paths = Paths {
            config: dir.join("config"),
            state: dir.join("state"),
            runtime: dir.join("run"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::create_dir_all(&paths.runtime).unwrap();
        let core = Core::open(paths).unwrap();

        let cancel_flag = Arc::new(AtomicBool::new(false));
        core.active
            .lock()
            .unwrap()
            .insert("s-drain1".to_string(), cancel_flag.clone());
        let signals = Arc::new(AtomicUsize::new(1));

        let c = core.clone();
        let flag_watcher = cancel_flag.clone();
        let sig_sender = signals.clone();
        let finisher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            assert!(
                !flag_watcher.load(Ordering::SeqCst),
                "first stop signal must let active summon finish without cancelling"
            );
            // Simulate second stop signal triggering cancellation.
            sig_sender.store(2, Ordering::SeqCst);
            for _ in 0..40 {
                if flag_watcher.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                flag_watcher.load(Ordering::SeqCst),
                "second stop signal must set active summon cancel flag"
            );
            c.active.lock().unwrap().remove("s-drain1");
        });

        core.drain_active_on_signal(&signals, 0);
        finisher.join().unwrap();
    }

    /// Bandit Bob R10 #6 (`summonr-wave3-bb-r10-0006`):
    /// `Core::serve` refuses to unlink non-socket files/symlinks at `core.sock`,
    /// and on takeover never unlinks a replacement core's `agent.sock` with a
    /// different `(dev, ino)`.
    #[test]
    fn bb_r10_0006_serve_refuses_non_socket_and_preserves_replaced_agent_sock() {
        let dir = crate::store::test_support::TempDir::new("s-sv");
        let paths = Paths {
            config: dir.join("config"),
            state: dir.join("state"),
            runtime: dir.join("run"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::create_dir_all(&paths.runtime).unwrap();

        // 1. Regular file at `core.sock` must be refused and left intact.
        let core_sock = paths.socket();
        std::fs::write(&core_sock, "do-not-delete").unwrap();
        let core = Core::open(paths.clone()).unwrap();
        let err = core.serve().unwrap_err();
        assert!(err.contains("non-socket"), "{err}");
        assert_eq!(std::fs::read_to_string(&core_sock).unwrap(), "do-not-delete");

        // 2. Symlink at `core.sock` must be refused and left intact.
        std::fs::remove_file(&core_sock).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "intact").unwrap();
        std::os::unix::fs::symlink(&victim, &core_sock).unwrap();
        let core2 = Core::open(paths.clone()).unwrap();
        let err = core2.serve().unwrap_err();
        assert!(err.contains("non-socket"), "{err}");
        assert!(std::fs::symlink_metadata(&core_sock).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "intact");
        std::fs::remove_file(&core_sock).unwrap();

        // 3. Replacement core takeover: replacing both `core.sock` and `agent.sock`
        //    with new sockets causes the old `Core::serve` to stop WITHOUT deleting
        //    the replacement `agent.sock`.
        let agents_dir = dir.join("agents");
        let gid = unsafe { libc::getegid() };
        let resolved = agent_socket::ResolvedAgents {
            gid,
            group: "self".into(),
            dir: agents_dir.clone(),
            by_uid: std::collections::HashMap::new(),
        };
        let mut core3 = Core::open(paths.clone()).unwrap();
        Arc::get_mut(&mut core3).unwrap().resolved_agents = Some(Arc::new(resolved.clone()));
        let agent_sock = resolved.socket_path();

        let serve_core = core3.clone();
        let handle = std::thread::spawn(move || serve_core.serve());

        // Wait for both sockets to be bound by core3.
        for _ in 0..80 {
            if core_sock.exists() && agent_sock.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(core_sock.exists() && agent_sock.exists());

        // Simulate a replacement core binding fresh inodes at `core.sock` and `agent.sock`.
        std::fs::remove_file(&agent_sock).unwrap();
        let _new_agent_listener = UnixListener::bind(&agent_sock).unwrap();
        let new_agent_ino = {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(&agent_sock).unwrap().ino()
        };
        std::fs::remove_file(&core_sock).unwrap();
        let _new_core_listener = UnixListener::bind(&core_sock).unwrap();

        // Wait for old core3 to notice takeover (~1s poll) and exit cleanly.
        handle.join().unwrap().unwrap();

        // Replacement `agent.sock` must still exist with the replacement's inode!
        let remaining_ino = {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(&agent_sock)
                .expect("replacement agent.sock must NOT be unlinked by superseded core")
                .ino()
        };
        assert_eq!(remaining_ino, new_agent_ino);
    }
}
