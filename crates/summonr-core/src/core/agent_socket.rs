//! Linux `SO_PEERCRED`-authenticated agent socket (`agent.sock`).
//!
//! A shell-capable agent running as a separate OS user connects to `agent.sock`
//! (mode `0660`, group-owned by `agents.group` inside a `0750` directory kept
//! separate from `core.sock`'s `0700` runtime dir). On every connection the
//! kernel reports the peer UID via `SO_PEERCRED`; the core maps that UID to its
//! configured familiar and enforces familiar-only authority in the request path.
use super::*;
use crate::util::AgentsConfig;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};

/// Seam for OS user/group/uid lookups so tests can exercise every path without
/// `sudo` or creating real OS accounts.
pub(super) trait OsLookup {
    fn owner_uid(&self) -> u32;
    fn group_gid(&self, name: &str) -> Option<u32>;
    fn user_uid(&self, name: &str) -> Option<u32>;
}

pub(super) struct RealOs;

#[cfg(unix)]
impl OsLookup for RealOs {
    fn owner_uid(&self) -> u32 {
        // SAFETY: `geteuid` is always safe and thread-safe.
        unsafe { libc::geteuid() }
    }

    fn group_gid(&self, name: &str) -> Option<u32> {
        let cname = CString::new(name).ok()?;
        let mut buf = vec![0u8; 4096];
        let mut grp = std::mem::MaybeUninit::<libc::group>::uninit();
        let mut res: *mut libc::group = std::ptr::null_mut();
        // SAFETY: `getgrnam_r` writes into our owned `grp` and `buf`.
        let rc = unsafe {
            libc::getgrnam_r(
                cname.as_ptr(),
                grp.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut res,
            )
        };
        if rc == 0 && !res.is_null() {
            // SAFETY: `res` is non-null and points to initialized `grp`.
            Some(unsafe { (*res).gr_gid })
        } else {
            None
        }
    }

    fn user_uid(&self, name: &str) -> Option<u32> {
        crate::util::lookup_passwd(name).ok().flatten().map(|e| e.uid)
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedAgents {
    pub gid: u32,
    pub group: String,
    pub dir: PathBuf,
    /// Kernel peer UID -> (OS user name, familiar name).
    pub by_uid: HashMap<u32, (String, String)>,
}

impl ResolvedAgents {
    pub(super) fn socket_path(&self) -> PathBuf {
        self.dir.join("agent.sock")
    }

    pub(super) fn resolve(
        cfg: &AgentsConfig,
        paths: &Paths,
        db: &rusqlite::Connection,
        os: &dyn OsLookup,
    ) -> Result<Self, String> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (cfg, paths, db, os);
            return Err(
                "agents socket (`agent.sock`) requires Linux SO_PEERCRED and is not supported on this OS"
                    .into(),
            );
        }
        #[cfg(target_os = "linux")]
        {
            if cfg.group.trim().is_empty() {
                return Err("agents.group must name an existing OS group".into());
            }
            let gid = os.group_gid(&cfg.group).ok_or_else(|| {
                format!(
                    "agents.group `{}` is not an existing OS group (create it with `sudo groupadd {}`)",
                    cfg.group, cfg.group
                )
            })?;
            if cfg.users.is_empty() {
                return Err("agents.users must map at least one OS user to a familiar".into());
            }
            let owner_uid = os.owner_uid();
            let now = now_ms();
            let mut by_uid = HashMap::new();
            for (user, binding) in &cfg.users {
                let uid = os.user_uid(user).ok_or_else(|| {
                    format!("agents.users.{user}: unknown OS user `{user}`")
                })?;
                if uid == owner_uid {
                    return Err(format!(
                        "agents.users.{user}: cannot map the owner's own uid ({uid}) to agent.sock"
                    ));
                }
                let fam = binding.familiar.trim();
                let fam_id = format!("familiar:{fam}");
                let exists: Option<String> = db
                    .query_row(
                        "SELECT id FROM principals WHERE id=?1 AND kind='familiar' AND revoked IS NULL AND (expires IS NULL OR expires > ?2)",
                        params![fam_id, now],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| e.to_string())?;
                if exists.is_none() {
                    return Err(format!(
                        "agents.users.{user}: familiar `{fam}` does not exist (create it with `summonr familiar new {fam}`)"
                    ));
                }
                if let Some((prev_user, _)) = by_uid.insert(uid, (user.clone(), fam.to_string())) {
                    return Err(format!(
                        "agents.users.{user}: uid {uid} is already mapped by `{prev_user}`"
                    ));
                }
            }
            Ok(Self {
                gid,
                group: cfg.group.clone(),
                dir: paths.agent_socket_dir(cfg),
                by_uid,
            })
        }
    }
}

fn lchown_group(path: &std::path::Path, gid: u32) -> Result<(), String> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("invalid path {}", path.display()))?;
    // SAFETY: `lchown` with uid = -1 changes only the group ownership and does not follow symlinks.
    let rc = unsafe { libc::lchown(cpath.as_ptr(), u32::MAX, gid) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!(
            "cannot set group {gid} on {}: {err} (is your user a member of the group?)",
            path.display()
        ));
    }
    Ok(())
}

fn fchown_group(file: &std::fs::File, path: &std::path::Path, gid: u32) -> Result<(), String> {
    // SAFETY: `fchown` operates on an open directory fd without following symlinks.
    let rc = unsafe { libc::fchown(file.as_raw_fd(), u32::MAX, gid) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!(
            "cannot set group {gid} on {}: {err} (is your user a member of the group?)",
            path.display()
        ));
    }
    Ok(())
}

fn fchmod_mode(file: &std::fs::File, path: &std::path::Path, mode: libc::mode_t) -> Result<(), String> {
    // SAFETY: `fchmod` operates on an open directory fd without following symlinks.
    let rc = unsafe { libc::fchmod(file.as_raw_fd(), mode) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("cannot chmod {}: {err}", path.display()));
    }
    Ok(())
}

/// Create the `0750` group-owned agent socket directory and bind `agent.sock`
/// with mode `0660` and group `resolved.gid`.
pub(super) fn bind_agent_socket(resolved: &ResolvedAgents) -> Result<(UnixListener, PathBuf), String> {
    match std::fs::symlink_metadata(&resolved.dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!(
                    "refusing to use non-directory or symlink at {}",
                    resolved.dir.display()
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&resolved.dir)
                .map_err(|e| format!("cannot create {}: {e}", resolved.dir.display()))?;
        }
        Err(e) => {
            return Err(format!("cannot inspect {}: {e}", resolved.dir.display()));
        }
    }

    // Pin the directory fd (O_DIRECTORY | O_NOFOLLOW) and keep it 0700 while
    // binding, chowning, and chmodding agent.sock so no other user can observe
    // or race the socket under a permissive default umask.
    let dir_fd = crate::util::open_dir_nofollow(&resolved.dir)?;
    fchmod_mode(&dir_fd, &resolved.dir, 0o700)?;
    fchown_group(&dir_fd, &resolved.dir, resolved.gid)?;

    let sock = resolved.socket_path();
    match std::fs::symlink_metadata(&sock) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
                return Err(format!(
                    "refusing to remove non-socket at {}",
                    sock.display()
                ));
            }
            if UnixStream::connect(&sock).is_ok() {
                return Err(format!(
                    "an agent socket is already active at {}",
                    sock.display()
                ));
            }
            std::fs::remove_file(&sock)
                .map_err(|e| format!("cannot remove stale {}: {e}", sock.display()))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot inspect {}: {e}", sock.display())),
    }

    let listener = UnixListener::bind(&sock)
        .map_err(|e| format!("cannot bind {}: {e}", sock.display()))?;
    let bound_meta = std::fs::symlink_metadata(&sock)
        .map_err(|e| format!("cannot inspect bound {}: {e}", sock.display()))?;
    if bound_meta.file_type().is_symlink() || !bound_meta.file_type().is_socket() {
        return Err(format!("bound path {} is not a socket", sock.display()));
    }
    if let Err(e) = lchown_group(&sock, resolved.gid) {
        let _ = std::fs::remove_file(&sock);
        return Err(e);
    }
    if let Err(e) = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o660)) {
        let _ = std::fs::remove_file(&sock);
        return Err(format!("cannot chmod {}: {e}", sock.display()));
    }
    fchmod_mode(&dir_fd, &resolved.dir, 0o750)?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok((listener, sock))
}

impl Core {
    /// Handle one JSON-RPC request arriving on `agent.sock` for kernel peer `uid`.
    /// Exposed for unit tests to inject peer UIDs without `sudo`.
    #[doc(hidden)]
    pub fn handle_agent_request_as_uid(
        self: &Arc<Self>,
        resolved: &ResolvedAgents,
        uid: u32,
        req: &Value,
    ) -> Result<Value, RpcErr> {
        let Some((os_user, familiar)) = resolved.by_uid.get(&uid) else {
            self.record_audit_as(
                &format!("agent:uid={uid}"),
                "agent_socket.refused",
                "agent.sock",
                "denied",
                json!({"uid": uid, "reason": "unmapped_uid"}),
            );
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "OS user is not mapped in agents.users",
            ));
        };
        let actor = format!("agent:{os_user}/{familiar}");
        let fam_principal = principal::PrincipalId::Familiar(familiar.clone());
        if !self.principal_is_live(&fam_principal) {
            self.record_audit_as(
                &actor,
                "agent_socket.refused",
                "agent.sock",
                "denied",
                json!({"uid": uid, "user": os_user, "familiar": familiar, "reason": "familiar_unavailable"}),
            );
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!("familiar `{familiar}` is revoked or missing"),
            ));
        }
        let _guard = audit::ActorGuard::enter(actor.clone());
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Familiar(familiar.clone()));
        if req.get("signed").is_some() {
            self.record_audit_as(
                &actor,
                "agent_socket.refused",
                "signed_request",
                "denied",
                json!({"uid": uid, "user": os_user, "familiar": familiar, "reason": "signed_frame_not_allowed_on_agent_socket"}),
            );
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "agent.sock authenticates by OS user; signed frames are not accepted",
            ));
        }
        let method = req["method"].as_str().unwrap_or("");
        if method == "agent_whoami" {
            let mut who = crate::rpc::core_version_info();
            who["familiar"] = json!(familiar);
            who["user"] = json!(os_user);
            return Ok(who);
        }
        let principal = principal::PrincipalId::Familiar(familiar.clone());
        if let Err(err) = self.authorize_rpc(&principal, method) {
            self.record_audit_as(
                &actor,
                "agent_socket.refused",
                method,
                "denied",
                json!({"uid": uid, "user": os_user, "familiar": familiar, "method": method, "reason": &err.message}),
            );
            return Err(err);
        }
        let mut params = req.get("params").cloned().unwrap_or_else(|| json!({}));
        if let Some(obj) = params.as_object_mut() {
            // Never trust client-supplied caller claims; familiar identity comes from the kernel UID.
            obj.remove("caller");
        }
        let caller = format!("familiar:{familiar}");
        self.dispatch_as(&caller, method, params)
    }

    pub(super) fn serve_agent_connection(
        self: Arc<Self>,
        resolved: Arc<ResolvedAgents>,
        mut stream: UnixStream,
    ) {
        let Some(uid) = audit::peer_cred_uid(&stream) else {
            self.record_audit_as(
                "agent:unknown",
                "agent_socket.refused",
                "agent.sock",
                "denied",
                json!({"reason": "peer_cred_unavailable"}),
            );
            return;
        };
        if !resolved.by_uid.contains_key(&uid) {
            // Refuse unmapped UIDs before reading any request from the socket.
            self.record_audit_as(
                &format!("agent:uid={uid}"),
                "agent_socket.refused",
                "agent.sock",
                "denied",
                json!({"uid": uid, "reason": "unmapped_uid"}),
            );
            return;
        }
        stream.set_nonblocking(false).ok();
        while let Ok(Some(req)) = read_frame(&mut stream) {
            let id = req["id"].clone();
            let reply = match self.handle_agent_request_as_uid(&resolved, uid, &req) {
                Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
                Err(e) => {
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": e.message, "data": {"code": e.code, "exit": e.exit, "detail": e.data}}})
                }
            };
            if write_frame(&mut stream, &reply).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_home::Home;
    use crate::util::AgentUserConfig;

    struct FakeOs {
        owner: u32,
        groups: HashMap<String, u32>,
        users: HashMap<String, u32>,
    }

    impl OsLookup for FakeOs {
        fn owner_uid(&self) -> u32 {
            self.owner
        }
        fn group_gid(&self, name: &str) -> Option<u32> {
            self.groups.get(name).copied()
        }
        fn user_uid(&self, name: &str) -> Option<u32> {
            self.users.get(name).copied()
        }
    }

    fn fake_os() -> FakeOs {
        FakeOs {
            owner: 1000,
            groups: HashMap::from([("summonr-agents".into(), 2000)]),
            users: HashMap::from([
                ("owner".into(), 1000),
                ("summonr-agent".into(), 1001),
                ("other-agent".into(), 1002),
            ]),
        }
    }

    fn setup_home() -> (Home, ResolvedAgents) {
        let h = Home::new("");
        h.inscribe_def(
            json!({
                "ritual": "allowed-ritual",
                "steps": [{"id": "a", "operation": "data.trim", "arguments": {"text": " ok "}}],
                "return": {"v": "${steps.a.output}"}
            }),
            false,
        );
        h.inscribe_def(
            json!({
                "ritual": "secret-ritual",
                "steps": [{"id": "a", "operation": "data.trim", "arguments": {"text": " secret "}}],
                "return": {"v": "${steps.a.output}"}
            }),
            false,
        );
        h.call("familiar_new", json!({"name": "builder"})).unwrap();
        h.call(
            "familiar_allow",
            json!({"name": "builder", "rituals": ["allowed-ritual"]}),
        )
        .unwrap();
        let cfg = AgentsConfig {
            group: "summonr-agents".into(),
            users: std::collections::BTreeMap::from([(
                "summonr-agent".into(),
                AgentUserConfig {
                    familiar: "builder".into(),
                },
            )]),
            dir: None,
            possession_env: vec![],
        };
        let db = h.core.db.lock().unwrap();
        let resolved = ResolvedAgents::resolve(&cfg, &h.core.paths, &db, &fake_os()).unwrap();
        drop(db);
        (h, resolved)
    }

    #[test]
    fn mapped_uid_runs_allowed_ritual_and_refuses_disallowed_ritual() {
        let (h, resolved) = setup_home();
        let who = h
            .core
            .handle_agent_request_as_uid(&resolved, 1001, &json!({"method": "agent_whoami"}))
            .unwrap();
        assert_eq!(who["familiar"], "builder");
        assert_eq!(who["user"], "summonr-agent");
        assert_eq!(who["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(who["binary_path"], json!(crate::rpc::binary_path()));

        let visible = h
            .core
            .handle_agent_request_as_uid(&resolved, 1001, &json!({"method": "rituals", "params": {}}))
            .unwrap();
        let names: Vec<&str> = visible
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["ritual"].as_str())
            .collect();
        assert_eq!(names, vec!["allowed-ritual"]);

        // Allowed ritual runs
        let started = h
            .core
            .handle_agent_request_as_uid(
                &resolved,
                1001,
                &json!({"method": "invoke", "params": {"target": "allowed-ritual"}}),
            )
            .unwrap();
        let sid = started["summon"].as_str().unwrap().to_string();
        let waited = h
            .core
            .handle_agent_request_as_uid(
                &resolved,
                1001,
                &json!({"method": "wait", "params": {"summon": sid}}),
            )
            .unwrap();
        assert_eq!(waited["outcome"], "returned");
        assert_eq!(waited["result"]["v"], "ok");

        // Disallowed ritual is hidden/refused (exit 3 not_found to prevent ritual enumeration)
        let denied = h
            .core
            .handle_agent_request_as_uid(
                &resolved,
                1001,
                &json!({"method": "invoke", "params": {"target": "secret-ritual"}}),
            )
            .unwrap_err();
        assert_eq!(denied.exit, 3, "{denied:?}");
    }

    #[test]
    fn agent_socket_admits_sealed_draft_drills_by_name() {
        let (h, resolved) = setup_home();
        assert!(signed::SIGNED_METHODS.contains(&"drill_draft"));
        let draft = |child: &str| {
            json!({"ritual": "draft", "steps": [{"id": "c", "ritual": child}],
                   "return": {"v": "${steps.c.output.v}"}})
            .to_string()
        };
        let cases = json!({"drill": "d", "ritual": "draft",
            "cases": [{"id": "c1", "inputs": {}, "expect": {"outcome": "returned", "result": {"v": "ok"}}}]});
        let call = |child: &str| {
            h.core.handle_agent_request_as_uid(
                &resolved,
                1001,
                &json!({"method": "drill_draft", "params": {"definition": draft(child), "cases": cases}}),
            )
        };
        let ok = call("allowed-ritual").unwrap();
        assert_eq!(ok["passed"], 1, "{ok}");
        let denied = call("secret-ritual").unwrap_err();
        assert!(!denied.message.contains(" secret "), "{denied:?}");
        assert_eq!(denied.exit, 2, "{denied:?}");
    }

    #[test]
    fn familiar_gets_one_actionable_answer_for_unallowed_and_missing_rituals() {
        let (h, resolved) = setup_home();
        let expected = |name: &str| {
            format!(
                "no ritual `{name}` that familiar `builder` may use: it isn't saved, or `builder` isn't allowed to call it (the owner allows it with `summonr familiar allow builder {name}`)"
            )
        };
        let ask = |method: &str, params: Value| {
            h.core
                .handle_agent_request_as_uid(&resolved, 1001, &json!({"method": method, "params": params}))
                .unwrap_err()
        };
        for name in ["secret-ritual", "ghost-ritual"] {
            for (method, params) in [
                ("contract", json!({"name": name})),
                ("invoke", json!({"target": name})),
                ("rehearse", json!({"target": name})),
                ("drill_inline", json!({"ritual": name, "cases": {"ritual": name, "cases": []}})),
            ] {
                let e = ask(method, params);
                assert_eq!(e.exit, 3, "{method} {name}: {e:?}");
                assert_eq!(e.message, expected(name), "{method} {name}");
            }
            // A child step naming the ritual, in an inline compile or proposal.
            let definition = json!({
                "ritual": "wrapper",
                "steps": [{"id": "c", "ritual": name}],
                "return": {"v": "${steps.c.output}"}
            });
            let e = ask("compile", json!({"definition": definition}));
            assert_eq!(e.message, expected(name), "compile {name}");
            let yaml = format!("ritual: wrapper\nsteps:\n  - id: c\n    ritual: {name}\nreturn:\n  v: ${{steps.c.output}}\n");
            let e = ask("propose_ritual", json!({"definition": yaml}));
            assert_eq!(e.message, expected(name), "propose_ritual {name}");
        }
        // A drill naming a touchstone answers the same way for the touchstone.
        for t in ["secret-ritual", "ghost-ritual"] {
            let e = ask(
                "drill_inline",
                json!({"ritual": "allowed-ritual", "cases": {"drill": "t", "ritual": "allowed-ritual", "touchstone": t, "cases": [{"id": "c", "expect": {}}]}}),
            );
            assert_eq!(e.message, expected(t).replacen("no ritual", "no touchstone", 1));
        }

        // The owner keeps the precise answer.
        let owner = h.call("contract", json!({"name": "ghost-ritual"})).unwrap_err();
        assert_eq!(owner.message, "no ritual `ghost-ritual` in the grimoire");
        let owner = h.call("invoke", json!({"target": "ghost-ritual", "cwd": "/"})).unwrap_err();
        assert!(owner.message.starts_with("no ritual `ghost-ritual` in the grimoire"), "{owner:?}");
        assert!(h.call("contract", json!({"name": "secret-ritual"})).is_ok());
    }

    #[test]
    fn unmapped_uid_is_refused_and_audited() {
        let (h, resolved) = setup_home();
        let err = h
            .core
            .handle_agent_request_as_uid(&resolved, 9999, &json!({"method": "rituals", "params": {}}))
            .unwrap_err();
        assert_eq!(err.exit, 4, "{err:?}");
        let (actor, action, outcome): (String, String, String) = h
            .core
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT actor, action, outcome FROM audit_log WHERE action='agent_socket.refused' ORDER BY seq DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(actor, "agent:uid=9999");
        assert_eq!(action, "agent_socket.refused");
        assert_eq!(outcome, "denied");
    }

    #[test]
    fn owner_methods_over_agent_sock_are_refused_exit_4_and_audited() {
        let (h, resolved) = setup_home();
        for method in [
            "subscribe",
            "grant",
            "petition_decide",
            "proposal_accept",
            "familiar_new",
            "familiar_allow",
            "inscribe",
            "exhume",
            "assay",
        ] {
            let err = h
                .core
                .handle_agent_request_as_uid(&resolved, 1001, &json!({"method": method, "params": {}}))
                .unwrap_err();
            assert_eq!(err.exit, 4, "{method}: {err:?}");
            let (actor, target): (String, String) = h
                .core
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT actor, target FROM audit_log WHERE action='agent_socket.refused' ORDER BY seq DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(actor, "agent:summonr-agent/builder");
            assert_eq!(target, method);
        }
    }

    /// A familiar cannot correct its own answers: `petition emend` is a
    /// petition decision, and agent.sock refuses every petition decision.
    #[test]
    fn an_emend_over_agent_sock_is_refused_and_audited() {
        let (h, resolved) = setup_home();
        let params = json!({"permit": false, "ids": ["p-1"], "correction": {"category": "dining"}});
        let err = h
            .core
            .handle_agent_request_as_uid(&resolved, 1001, &json!({"method": "petition_decide", "params": params}))
            .unwrap_err();
        assert_eq!(err.exit, 4, "{err:?}");
        let refused: i64 = h.core.db.lock().unwrap()
            .query_row("SELECT COUNT(*) FROM audit_log WHERE action='agent_socket.refused' AND target='petition_decide'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(refused, 1);
        let emended: i64 = h.core.db.lock().unwrap()
            .query_row("SELECT COUNT(*) FROM audit_log WHERE action='petition.emended'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(emended, 0);
    }

    #[test]
    fn spoofed_caller_and_signed_frame_cannot_escalate_authority() {
        let (h, resolved) = setup_home();
        // Spoofed caller="" (owner) trying to run disallowed ritual still runs as familiar:builder and is refused.
        let err = h
            .core
            .handle_agent_request_as_uid(
                &resolved,
                1001,
                &json!({"method": "invoke", "params": {"target": "secret-ritual", "caller": ""}}),
            )
            .unwrap_err();
        assert_eq!(err.exit, 3, "{err:?}");

        // Signed frame on agent.sock is refused and audited.
        let err2 = h
            .core
            .handle_agent_request_as_uid(&resolved, 1001, &json!({"signed": {"fake": true}}))
            .unwrap_err();
        assert_eq!(err2.exit, 4, "{err2:?}");

        // Allowed ritual with spoofed caller="owner" still attributes summon to familiar:builder.
        let started = h
            .core
            .handle_agent_request_as_uid(
                &resolved,
                1001,
                &json!({"method": "invoke", "params": {"target": "allowed-ritual", "caller": "owner"}}),
            )
            .unwrap();
        let sid = started["summon"].as_str().unwrap();
        assert_eq!(
            h.core.summon_principal_of(sid),
            Some(principal::PrincipalId::Familiar("builder".into()))
        );
    }

    #[test]
    fn config_validation_rejects_bad_group_user_owner_uid_missing_familiar_and_unknown_fields() {
        let h = Home::new("");
        h.call("familiar_new", json!({"name": "builder"})).unwrap();
        let os = fake_os();
        let db = h.core.db.lock().unwrap();

        // Unknown group
        let bad_group = AgentsConfig {
            group: "no-such-group".into(),
            users: std::collections::BTreeMap::from([(
                "summonr-agent".into(),
                AgentUserConfig { familiar: "builder".into() },
            )]),
            dir: None,
            possession_env: vec![],
        };
        assert!(ResolvedAgents::resolve(&bad_group, &h.core.paths, &db, &os)
            .unwrap_err()
            .contains("no-such-group"));

        // Unknown OS user
        let bad_user = AgentsConfig {
            group: "summonr-agents".into(),
            users: std::collections::BTreeMap::from([(
                "ghost".into(),
                AgentUserConfig { familiar: "builder".into() },
            )]),
            dir: None,
            possession_env: vec![],
        };
        assert!(ResolvedAgents::resolve(&bad_user, &h.core.paths, &db, &os)
            .unwrap_err()
            .contains("unknown OS user"));

        // Owner's own UID listed
        let owner_listed = AgentsConfig {
            group: "summonr-agents".into(),
            users: std::collections::BTreeMap::from([(
                "owner".into(),
                AgentUserConfig { familiar: "builder".into() },
            )]),
            dir: None,
            possession_env: vec![],
        };
        assert!(ResolvedAgents::resolve(&owner_listed, &h.core.paths, &db, &os)
            .unwrap_err()
            .contains("owner's own uid"));

        // Missing familiar
        let missing_fam = AgentsConfig {
            group: "summonr-agents".into(),
            users: std::collections::BTreeMap::from([(
                "summonr-agent".into(),
                AgentUserConfig { familiar: "nonexistent".into() },
            )]),
            dir: None,
            possession_env: vec![],
        };
        assert!(ResolvedAgents::resolve(&missing_fam, &h.core.paths, &db, &os)
            .unwrap_err()
            .contains("does not exist"));

        // Unknown field rejected by deny_unknown_fields
        let bad_yaml = "agents:\n  group: summonr-agents\n  extra: 1\n  users: {}\n";
        assert!(serde_yaml::from_str::<crate::util::Config>(bad_yaml).is_err());
    }

    #[test]
    fn core_sock_behavior_unchanged_when_agent_sock_is_configured() {
        let (h, resolved) = setup_home();
        // Owner on core.sock can still see and invoke both rituals and run owner methods.
        let all = h.call("rituals", json!({})).unwrap();
        let names: Vec<&str> = all
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["ritual"].as_str())
            .collect();
        assert!(names.contains(&"allowed-ritual") && names.contains(&"secret-ritual"));
        let started = h.call("invoke", json!({"target": "secret-ritual"})).unwrap();
        let waited = h.call("wait", json!({"summon": started["summon"]})).unwrap();
        assert_eq!(waited["outcome"], "returned");
        assert_eq!(waited["result"]["v"], "secret");

        // Meanwhile, the mapped agent UID on agent.sock is still restricted to `allowed-ritual`.
        let denied = h
            .core
            .handle_agent_request_as_uid(
                &resolved,
                1001,
                &json!({"method": "invoke", "params": {"target": "secret-ritual"}}),
            )
            .unwrap_err();
        assert_eq!(denied.exit, 3);
    }

    /// Bandit Bob R10 #3 (`summonr-wave3-bb-r10-0003`):
    /// `bind_agent_socket` must refuse symlinks at `agents.dir`, refuse to
    /// unlink regular files or symlinks at `agent.sock`, and bind cleanly with
    /// `0750` dir / `0660` socket permissions.
    #[test]
    fn bb_r10_0003_bind_agent_socket_rejects_symlinks_and_non_sockets() {
        let dir = crate::store::test_support::TempDir::new("s-as");
        let gid = unsafe { libc::getegid() };

        // 1. Symlink at `resolved.dir` is refused without touching target.
        let real_target = dir.join("real-target");
        std::fs::create_dir_all(&real_target).unwrap();
        let link_dir = dir.join("link-agents");
        std::os::unix::fs::symlink(&real_target, &link_dir).unwrap();
        let res_link_dir = ResolvedAgents {
            gid,
            group: "self".into(),
            dir: link_dir.clone(),
            by_uid: std::collections::HashMap::new(),
        };
        let err = bind_agent_socket(&res_link_dir).unwrap_err();
        assert!(err.contains("refusing"), "{err}");

        // 2. Regular file at `agent.sock` is refused and NOT unlinked.
        let agents_dir = dir.join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let sock_path = agents_dir.join("agent.sock");
        std::fs::write(&sock_path, "precious").unwrap();
        let res_reg = ResolvedAgents {
            gid,
            group: "self".into(),
            dir: agents_dir.clone(),
            by_uid: std::collections::HashMap::new(),
        };
        let err = bind_agent_socket(&res_reg).unwrap_err();
        assert!(err.contains("non-socket"), "{err}");
        assert_eq!(std::fs::read_to_string(&sock_path).unwrap(), "precious");

        // 3. Symlink at `agent.sock` is refused and neither symlink nor target is unlinked.
        std::fs::remove_file(&sock_path).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep-me").unwrap();
        std::os::unix::fs::symlink(&victim, &sock_path).unwrap();
        let err = bind_agent_socket(&res_reg).unwrap_err();
        assert!(err.contains("non-socket"), "{err}");
        assert!(std::fs::symlink_metadata(&sock_path).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep-me");

        // 4. Clean bind produces 0750 directory and 0660 socket.
        std::fs::remove_file(&sock_path).unwrap();
        let (_listener, bound_path) = bind_agent_socket(&res_reg).unwrap();
        assert_eq!(bound_path, sock_path);
        let dir_mode = std::fs::symlink_metadata(&agents_dir).unwrap().permissions().mode() & 0o777;
        let sock_mode = std::fs::symlink_metadata(&sock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o750);
        assert_eq!(sock_mode, 0o660);
    }
}
