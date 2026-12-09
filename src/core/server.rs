//! Unix socket server loop and live event subscriptions.

use super::*;

impl Core {
    /// Check the unsigned-socket front gate (peer UID and RBAC/org signed-only
    /// gate) and resolve the request's canonical principal.
    pub(super) fn authorize_unsigned_entry(
        &self,
        peer_uid: Option<u32>,
        method: &str,
        params: &Value,
    ) -> Result<principal::PrincipalId, RpcErr> {
        if !principal::uid_is_core_owner(peer_uid) && method != "ping" {
            self.record_audit(
                "socket.unsigned_refused",
                method,
                "denied",
                json!({"peer_uid": peer_uid, "reason": "peer uid is not the core owner"}),
            );
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!("unsigned `{method}` requires the core owner's uid"),
            ));
        }
        let require_signed = self.cfg.rbac.enforce
            || !matches!(
                self.org_mode(),
                Ok(org::OrgMode::Off | org::OrgMode::Initialized)
            );
        if require_signed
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
                format!("RBAC enforcement is active; `{method}` requires a signed operator request")
            };
            return Err(RpcErr::new("not_authorized", 4, message));
        }
        let who = if params["caller"].as_str() == Some("agent") {
            principal::PrincipalId::Agent
        } else {
            principal::PrincipalId::Owner
        };
        Ok(who)
    }

    /// Handle one unsigned JSON-RPC request arriving on `core.sock` from a peer
    /// with kernel UID `peer_uid`. Exposed for unit tests to inject peer UIDs.
    #[cfg(test)]
    pub(super) fn handle_unsigned_request_as_uid(
        self: &Arc<Self>,
        peer_uid: Option<u32>,
        req: &Value,
    ) -> Result<Value, RpcErr> {
        let method = req["method"].as_str().unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
        let who = self.authorize_unsigned_entry(peer_uid, method, &params)?;
        let _principal = principal::PrincipalGuard::enter(who);
        self.dispatch(method, params)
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
        let (tx, rx) = std::sync::mpsc::channel();
        self.event_subs.lock().unwrap().push(EventSub {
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
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    /// Serve until asked to stop.
    pub fn serve(self: Arc<Self>) -> Result<(), String> {
        let sock = self.paths.socket();
        if std::os::unix::net::UnixStream::connect(&sock).is_ok() {
            return Err(format!("a core is already serving {}", sock.display()));
        }
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock)
            .map_err(|e| format!("cannot bind {}: {e}", sock.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600));
        }
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        // The socket is the only way in. If it is removed or replaced (the
        // home was deleted, the runtime dir cleared, another core bound it),
        // nothing can reach this core again, so it ends.
        let socket_id = |p: &std::path::Path| {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(p).ok().map(|m| (m.dev(), m.ino()))
        };
        let bound = socket_id(&sock);
        let mut checked = std::time::Instant::now();
        let agent_listener = match &self.resolved_agents {
            Some(resolved) => {
                let (listener, path) = agent_socket::bind_agent_socket(resolved)?;
                eprintln!(
                    "summonr core {} serving agent.sock at {} (group {})",
                    env!("CARGO_PKG_VERSION"),
                    path.display(),
                    resolved.group
                );
                Some((listener, path, resolved.clone()))
            }
            None => None,
        };
        let poller = self.clone();
        std::thread::spawn(move || poller.pact_poller());
        eprintln!(
            "summonr core {} serving {}",
            env!("CARGO_PKG_VERSION"),
            sock.display()
        );
        while !self.stop.load(Ordering::SeqCst) {
            let mut accepted = false;
            if let Some((ref alistener, _, ref resolved)) = agent_listener {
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
                        let peer_uid = audit::peer_cred_uid(&stream);
                        while let Ok(Some(req)) = read_frame(&mut stream) {
                            let id = req["id"].clone();
                            if req.get("signed").is_some() {
                                let sealed = core.handle_signed(&req);
                                let reply = json!({"jsonrpc": "2.0", "id": id, "signed": sealed["signed"]});
                                if write_frame(&mut stream, &reply).is_err() {
                                    break;
                                }
                                continue;
                            }
                            let method = req["method"].as_str().unwrap_or("").to_string();
                            let who = match core.authorize_unsigned_entry(peer_uid, &method, &req["params"]) {
                                Ok(who) => who,
                                Err(e) => {
                                    let reply = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": e.message, "data": {"code": e.code, "exit": e.exit, "detail": e.data}}});
                                    if write_frame(&mut stream, &reply).is_err() {
                                        break;
                                    }
                                    continue;
                                }
                            };
                            let _principal = principal::PrincipalGuard::enter(who);
                            if method == "subscribe" {
                                core.serve_subscribe(&mut stream, id, &req["params"]);
                                break;
                            }
                            // `run --wait --cancel-on-drop`: a client killed
                            // mid-wait cancels its summon instead of leaving
                            // it running (and holding a model) unattended.
                            let done = Arc::new(AtomicBool::new(false));
                            let tether = (method == "wait" && req["params"]["cancel_on_drop"] == true)
                                .then(|| req["params"]["summon"].as_str().map(String::from))
                                .flatten()
                                .and_then(|summon| {
                                    let c = core.clone();
                                    watch_for_drop(&stream, done.clone(), move || {
                                        eprintln!("summonr core: the client waiting on {summon} went away; cancelling it");
                                        let _ = c.dispatch("cancel", json!({"summon": summon}));
                                    })
                                    .ok()
                                });
                            let reply = match core.dispatch(&method, req["params"].clone()) {
                                Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                                Err(e) => {
                                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": e.message, "data": {"code": e.code, "exit": e.exit, "detail": e.data}}})
                                }
                            };
                            done.store(true, Ordering::SeqCst);
                            if let Some(t) = tether {
                                let _ = t.join();
                            }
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
                    if let Some((_, ref apath, _)) = agent_listener {
                        let _ = std::fs::remove_file(apath);
                    }
                    return Ok(());
                }
            }
        }
        if let Some((_, ref apath, _)) = agent_listener {
            let _ = std::fs::remove_file(apath);
        }
        let _ = std::fs::remove_file(&sock);
        Ok(())
    }
}
