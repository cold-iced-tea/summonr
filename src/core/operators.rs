//! Operator RBAC: Ed25519-authenticated human/service operators with explicit
//! roles (`author`, `security_admin`, `reviewer`, `auditor`, `admin`) and
//! separation-of-duties enforcement.
use super::*;
use crate::keys::{self, PublicKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OperatorRole {
    Author,
    PolicyAuthor,
    AgentRunner,
    SecurityAdmin,
    Reviewer,
    Auditor,
    Admin,
    Summoner,
}

impl OperatorRole {
    pub(crate) fn parse(s: &str) -> Result<Self, RpcErr> {
        match s {
            "author" => Ok(Self::Author),
            "policy_author" => Ok(Self::PolicyAuthor),
            "agent_runner" => Ok(Self::AgentRunner),
            "security_admin" => Ok(Self::SecurityAdmin),
            "reviewer" => Ok(Self::Reviewer),
            "auditor" => Ok(Self::Auditor),
            "admin" => Ok(Self::Admin),
            "summoner" => Ok(Self::Summoner),
            other => Err(RpcErr::invalid(format!(
                "unknown operator role `{other}`; use admin, policy_author, agent_runner, security_admin, reviewer, auditor, or author"
            ))),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Author => "author",
            Self::PolicyAuthor => "policy_author",
            Self::AgentRunner => "agent_runner",
            Self::SecurityAdmin => "security_admin",
            Self::Reviewer => "reviewer",
            Self::Auditor => "auditor",
            Self::Admin => "admin",
            Self::Summoner => "summoner",
        }
    }

    pub(crate) fn is_read_only(method: &str) -> bool {
        matches!(
            method,
            "ping"
                | "identity"
                | "rituals"
                | "ritual_read"
                | "contract"
                | "tools"
                | "get"
                | "wait"
                | "events"
                | "list"
                | "petitions"
                | "fence_list"
                | "familiar_list"
                | "peer_list"
                | "pool_list"
                | "pool_draws"
                | "operator_list"
                | "org_tree"
                | "rbac_list"
                | "pact_list"
                | "pact_show"
                | "pact_history"
                | "pact_call_status"
                | "reliquary_list"
                | "reliquary_show"
                | "rite_list"
                | "rite_show"
                | "rite_events"
                | "epitaph_get"
                | "epitaph_export"
                | "epitaph_prove"
                | "chain_head"
                | "chain_verify"
                | "audit_list"
                | "audit_verify"
                | "audit_export"
                | "witness_list"
                | "witness_compare"
                | "job_status"
                | "job_item"
                | "session_list"
                | "session_get"
        )
    }

    /// Explicit role-to-RPC allowlist. Any method not listed for a role is refused.
    pub(crate) fn allows(self, method: &str) -> bool {
        let read_only = Self::is_read_only(method);
        match self {
            Self::Admin => true,
            Self::Auditor => read_only || method == "grant_list",
            Self::PolicyAuthor => {
                read_only
                    || matches!(
                        method,
                        "inscribe"
                            | "compile"
                            | "rehearse"
                            | "drill"
                            | "drill_inline"
                            | "drill_draft"
                            | "assay"
                            | "assay_compare"
                            | "glean"
                            | "experiment_sweep"
                            | "experiment_judge"
                            | "experiment_weigh"
                            | "reliquary_publish"
                            | "reliquary_retract"
                            | "reliquary_export"
                            | "rite_rehearse"
                    )
            }
            Self::AgentRunner => {
                read_only
                    || matches!(
                        method,
                        "invoke"
                            | "cancel"
                            | "revive"
                            | "recast"
                            | "rite_start"
                            | "rite_advance"
                            | "session_open"
                            | "session_close"
                            | "session_soul"
                            | "session_bind"
                            | "session_imbue"
                            | "session_bid"
                            | "session_lethe"
                            | "job_create"
                            | "job_work"
                            | "job_retry"
                    )
            }
            Self::Author => {
                read_only
                    || matches!(
                        method,
                        "inscribe"
                            | "compile"
                            | "rehearse"
                            | "invoke"
                            | "cancel"
                            | "revive"
                            | "recast"
                            | "drill"
                            | "drill_inline"
                            | "drill_draft"
                            | "assay"
                            | "assay_compare"
                            | "glean"
                            | "experiment_sweep"
                            | "experiment_judge"
                            | "experiment_weigh"
                            | "reliquary_publish"
                            | "reliquary_retract"
                            | "reliquary_export"
                            | "rite_rehearse"
                            | "rite_start"
                            | "rite_advance"
                            | "session_open"
                            | "session_close"
                            | "session_soul"
                            | "session_bind"
                            | "session_imbue"
                            | "session_bid"
                            | "session_lethe"
                            | "session_inscribe"
                            | "job_create"
                            | "job_work"
                            | "job_retry"
                    )
            }
            Self::SecurityAdmin => {
                read_only
                    || matches!(
                        method,
                        "grant"
                            | "grant_list"
                            | "revoke"
                            | "ritual_remove"
                            | "familiar_new"
                            | "familiar_add"
                            | "familiar_register_grant"
                            | "familiar_allow"
                            | "familiar_disallow"
                            | "familiar_revoke"
                            | "peer_add"
                            | "peer_remove"
                            | "operator_new"
                            | "operator_add"
                            | "operator_revoke"
                            | "rbac_role_create"
                            | "rbac_permission_grant"
                            | "rbac_permission_revoke"
                            | "rbac_actor_bind"
                            | "rbac_actor_unbind"
                            | "pact_admit"
                            | "pact_unadmit"
                            | "pact_limit"
                            | "reliquary_add_peer"
                            | "reliquary_remove_peer"
                            | "reliquary_inscribe"
                            | "reliquary_import"
                            | "witness_accept"
                            | "witness_drop"
                            | "witness_to"
                            | "witness_tsa"
                            | "fence_resolve"
                            | "audit_prune"
                    )
            }
            Self::Reviewer => {
                read_only
                    || matches!(
                        method,
                        "petition_decide"
                            | "pact_agree"
                            | "pact_decline"
                            | "pact_accept"
                            | "pact_reject"
                            | "pact_end"
                            | "rite_falsify"
                            | "rite_assert"
                    )
            }
            Self::Summoner => false,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewOp {
    name: String,
    role: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddOp {
    name: String,
    role: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NamedOp {
    name: String,
}

fn parse<T: serde::de::DeserializeOwned>(p: Value) -> Result<T, RpcErr> {
    serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))
}

fn sql(e: rusqlite::Error) -> RpcErr {
    RpcErr::new("storage_failed", 11, e.to_string())
}

impl Core {
    fn operator_exists(&self, name: &str, key_id: &str) -> Result<bool, RpcErr> {
        self.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM operators WHERE name=?1 OR key_id=?2",
                params![name, key_id],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n > 0)
            .map_err(sql)
    }

    pub(super) fn operator_new(&self, p: Value) -> Result<Value, RpcErr> {
        match self.org_mode() {
            Ok(super::org::OrgMode::Off) => {}
            Ok(super::org::OrgMode::Initialized | super::org::OrgMode::Active) => {
                return Err(RpcErr::invalid(
                    "operator new is disabled in org mode; summoners generate keys on their own device and are admitted via a charter",
                ));
            }
            Err(e) => {
                return Err(RpcErr::new("storage_failed", 11, e));
            }
        }
        let NewOp { name, role } = parse(p)?;
        super::familiars::valid_name(&name)?;
        let role = OperatorRole::parse(&role)?;
        let dir = self.paths.config.join("operators");
        let file = dir.join(format!("{name}.key"));
        if self.operator_exists(&name, "")? {
            return Err(RpcErr::conflict(format!(
                "an operator named `{name}` already exists; names are never reused"
            )));
        }
        if file.exists() {
            return Err(RpcErr::conflict(format!(
                "{} already exists on disk; remove or move it first",
                file.display()
            )));
        }
        let k = keys::generate();
        let pubkey = k.public();
        let tmp = dir.join(format!(".{name}.key.{}", new_id("tmp")));
        keys::save_new(&tmp, &k).map_err(|e| RpcErr::new("storage_failed", 11, e))?;
        let registered = (|| {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(sql)?;
            self.insert_operator(&tx, &name, role, &pubkey, "operator.new")?;
            std::fs::hard_link(&tmp, &file).map_err(|e| {
                RpcErr::new("storage_failed", 11, format!("cannot place key file {}: {e}", file.display()))
            })?;
            if let Err(e) = tx.commit() {
                let _ = std::fs::remove_file(&file);
                return Err(sql(e));
            }
            Ok(())
        })();
        let _ = std::fs::remove_file(&tmp);
        registered?;
        Ok(json!({
            "name": name,
            "role": role.as_str(),
            "key": pubkey.text(),
            "id": pubkey.id(),
            "key_file": file,
        }))
    }

    pub(super) fn operator_add(&self, p: Value) -> Result<Value, RpcErr> {
        match self.org_mode() {
            Ok(super::org::OrgMode::Off) => {}
            Ok(super::org::OrgMode::Initialized | super::org::OrgMode::Active) => {
                return Err(RpcErr::invalid(
                    "operator add is disabled in org mode; summoners are admitted via a signed charter",
                ));
            }
            Err(e) => {
                return Err(RpcErr::new("storage_failed", 11, e));
            }
        }
        let AddOp { name, role, key } = parse(p)?;
        super::familiars::valid_name(&name)?;
        let role = OperatorRole::parse(&role)?;
        let pubkey = PublicKey::parse(&key).map_err(RpcErr::invalid)?;
        if self.operator_exists(&name, &pubkey.id())? {
            return Err(RpcErr::conflict(format!(
                "an operator named `{name}` or with this key already exists"
            )));
        }
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(sql)?;
        self.insert_operator(&tx, &name, role, &pubkey, "operator.add")?;
        tx.commit().map_err(sql)?;
        Ok(json!({"name": name, "role": role.as_str(), "id": pubkey.id()}))
    }

    fn insert_operator(
        &self, tx: &rusqlite::Transaction, name: &str, role: OperatorRole,
        pubkey: &PublicKey, action: &str,
    ) -> Result<(), RpcErr> {
        let key_id = pubkey.id();
        let fam_key: i64 = tx
            .query_row("SELECT COUNT(*) FROM familiars WHERE key_id=?1", params![key_id], |r| r.get(0))
            .map_err(sql)?;
        if fam_key > 0 {
            return Err(RpcErr::conflict(
                "that key is already registered as a familiar; one key cannot be both a familiar and an operator",
            ));
        }
        let ward: i64 = tx
            .query_row("SELECT COUNT(*) FROM wards WHERE key_id=?1", params![key_id], |r| r.get(0))
            .map_err(sql)?;
        if ward > 0 {
            return Err(RpcErr::conflict(
                "that key is a ward here; one key cannot be both a ward and an operator",
            ));
        }
        let counterparty: i64 = tx
            .query_row("SELECT COUNT(*) FROM counterparties WHERE key_id=?1", params![key_id], |r| r.get(0))
            .map_err(sql)?;
        if counterparty > 0 {
            return Err(RpcErr::conflict(
                "that key is a pact counterparty here; one key cannot be both a counterparty and an operator",
            ));
        }
        tx.execute(
            "INSERT INTO operators (name, role, key, key_id, created) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![name, role.as_str(), pubkey.text(), pubkey.id(), now_ms()],
        ).map_err(sql)?;
        Self::rbac_sync_operator_role(tx, name, role.as_str())?;
        self.audit_mutation(tx, action, name,
            json!({"role": role.as_str(), "id": pubkey.id()}),
        )
    }

    pub(super) fn operator_list(&self) -> Result<Value, RpcErr> {
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare("SELECT name, role, key, key_id, created, revoked FROM operators ORDER BY name")
            .map_err(sql)?;
        let rows: Vec<Value> = st
            .query_map([], |r| {
                Ok(json!({
                    "name": r.get::<_, String>(0)?,
                    "role": r.get::<_, String>(1)?,
                    "key": r.get::<_, String>(2)?,
                    "id": r.get::<_, String>(3)?,
                    "created": r.get::<_, i64>(4)?,
                    "revoked": r.get::<_, Option<i64>>(5)?,
                }))
            })
            .map_err(sql)?
            .collect::<Result<_, _>>()
            .map_err(sql)?;
        Ok(Value::Array(rows))
    }

    pub(super) fn operator_revoke(&self, p: Value) -> Result<Value, RpcErr> {
        let NamedOp { name } = parse(p)?;
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(sql)?;
        let n = tx
            .execute(
                "UPDATE operators SET revoked=?2 WHERE name=?1 AND revoked IS NULL",
                params![name, now_ms()],
            )
            .map_err(sql)?;
        if n == 0 {
            return Err(RpcErr::not_found(format!("no active operator `{name}`")));
        }
        Self::rbac_revoke_operator_roles(&tx, &name)?;
        self.audit_mutation(&tx, "operator.revoke", &name, json!({"revoked": true}))?;
        tx.commit().map_err(sql)?;
        Ok(json!({"name": name, "revoked": true}))
    }

    pub(super) fn operator_by_key(&self, key_id: &str) -> Option<(String, OperatorRole, PublicKey)> {
        let row: Option<(String, String, String)> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT name, role, key FROM operators WHERE key_id=?1 AND revoked IS NULL",
                params![key_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (name, role_s, key_s) = row?;
        let role = OperatorRole::parse(&role_s).ok()?;
        let pk = PublicKey::parse(&key_s).ok()?;
        Some((name, role, pk))
    }

    /// Dispatch a signed RPC from an authenticated operator under their role's allowlist
    /// (or under their effective org charter scope when org mode is active).
    pub(super) fn dispatch_operator(
        self: &Arc<Self>,
        name: &str,
        role: OperatorRole,
        method: &str,
        mut params: Value,
    ) -> Result<Value, RpcErr> {
        let _principal =
            principal::PrincipalGuard::enter(principal::PrincipalId::Operator(name.to_string()));
        let actor = format!("operator:{name}({})", role.as_str());
        let _guard = super::audit::ActorGuard::enter(actor.clone());
        // Never trust client-supplied caller claims on any operator RPC: stamp
        // the authenticated operator on run methods and strip it elsewhere.
        if let Some(m) = params.as_object_mut() {
            if matches!(method, "invoke" | "rehearse") {
                m.insert("caller".into(), json!(format!("operator:{name}")));
            } else {
                m.remove("caller");
            }
        }
        self.dispatch(method, params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::{new_nonce, open_reply, seal_request};

    fn test_paths(label: &str) -> (crate::store::test_support::TempDir, Paths) {
        let dir = crate::store::test_support::TempDir::new(&format!("summonr-rbac-{label}"));
        let p = Paths {
            config: dir.join("config"),
            state: dir.join("state"),
            runtime: dir.join("run"),
        };
        std::fs::create_dir_all(&p.config).unwrap();
        std::fs::create_dir_all(&p.state).unwrap();
        std::fs::create_dir_all(&p.runtime).unwrap();
        (dir, p)
    }

    fn signed_call(core: &Arc<Core>, key: &keys::Keypair, method: &str, params: Value) -> Result<Value, RpcErr> {
        let nonce = new_nonce();
        let frame = seal_request(key, &core.key.public().id(), method, &params, now_ms(), &nonce);
        let reply = core.handle_signed(&frame);
        open_reply(&reply, &core.key.public(), &nonce).unwrap()
    }

    #[test]
    fn rbac_enforces_roles_and_logs_denials_to_audit_log() {
        let (_temp, p) = test_paths("roles");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap();

        let author_key = keys::generate();
        let sec_key = keys::generate();
        let auditor_key = keys::generate();

        core.operator_add(json!({"name": "alice", "role": "author", "key": author_key.public().text()})).unwrap();
        core.operator_add(json!({"name": "bob", "role": "security_admin", "key": sec_key.public().text()})).unwrap();
        core.operator_add(json!({"name": "carol", "role": "auditor", "key": auditor_key.public().text()})).unwrap();

        // Host-file `inscribe` is owner-only (N15); author is refused it and
        // also cannot grant authority.
        let rf = dir.join("r.yaml");
        std::fs::write(
            &rf,
            "ritual: r1\nmana: {requests: 0, time: 1m}\nrequires:\n  - reagent: mail\n    action: locate\nsteps:\n  - id: s\n    operation: mail.locate\n    arguments: {message: \"m1\"}\nreturn:\n  ok: true\n",
        )
        .unwrap();
        let err_read = signed_call(&core, &author_key, "inscribe", json!({"path": rf.to_str().unwrap()})).unwrap_err();
        assert_eq!(err_read.code, "not_authorized");
        {
            let _owner = crate::core::principal::PrincipalGuard::enter(
                crate::core::principal::PrincipalId::Owner,
            );
            core.inscribe(json!({"path": rf.to_str().unwrap()})).unwrap();
        }
        let err = signed_call(
            &core,
            &author_key,
            "grant",
            json!({"ritual": "r1", "scopes": [{"reagent": "mail", "select": ["locate"]}]}),
        )
        .unwrap_err();
        assert_eq!(err.code, "not_authorized");

        // Security admin CAN grant, but CANNOT inscribe.
        signed_call(
            &core,
            &sec_key,
            "grant",
            json!({"ritual": "r1", "scopes": [{"reagent": "mail", "select": ["locate"]}]}),
        )
        .unwrap();
        let err2 = signed_call(&core, &sec_key, "inscribe", json!({"path": rf.to_str().unwrap()})).unwrap_err();
        assert_eq!(err2.code, "not_authorized");

        // Auditor can read and verify audit_log, but cannot mutate anything.
        let av = signed_call(&core, &auditor_key, "audit_verify", json!({})).unwrap();
        assert_eq!(av["ok"], true);
        let list = signed_call(&core, &auditor_key, "audit_list", json!({})).unwrap();
        assert!(
            list.as_array()
                .unwrap()
                .iter()
                .any(|e| e["action"] == "rbac.denied" && e["actor"] == "operator:alice(author)"),
            "expected rbac.denied in audit_log: {list}"
        );
        let err3 = signed_call(&core, &auditor_key, "revoke", json!({"ritual": "r1", "scopes": []})).unwrap_err();
        assert_eq!(err3.code, "not_authorized");

        drop(core);
    }

    #[test]
    fn policy_author_and_agent_runner_roles_are_separated() {
        let (_temp, p) = test_paths("author-vs-runner");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap();

        let pa_key = keys::generate();
        let runner_key = keys::generate();

        core.operator_add(json!({"name": "pa", "role": "policy_author", "key": pa_key.public().text()})).unwrap();
        core.operator_add(json!({"name": "runner", "role": "agent_runner", "key": runner_key.public().text()})).unwrap();

        let rf = dir.join("r.yaml");
        std::fs::write(
            &rf,
            "ritual: r2\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {}, right: {ok: true}}\nreturn:\n  ok: true\n",
        )
        .unwrap();

        // Host-file `inscribe` is owner-only (N15); policy_author CANNOT read
        // host paths or invoke.
        let e_read = signed_call(&core, &pa_key, "inscribe", json!({"path": rf.to_str().unwrap()})).unwrap_err();
        assert_eq!(e_read.code, "not_authorized");
        {
            let _owner = crate::core::principal::PrincipalGuard::enter(
                crate::core::principal::PrincipalId::Owner,
            );
            core.inscribe(json!({"path": rf.to_str().unwrap()})).unwrap();
        }
        let e1 = signed_call(&core, &pa_key, "invoke", json!({"target": "r2", "args": {}})).unwrap_err();
        assert_eq!(e1.code, "not_authorized");

        // agent_runner CANNOT inscribe or grant, but CAN invoke.
        let e2 = signed_call(&core, &runner_key, "inscribe", json!({"path": rf.to_str().unwrap()})).unwrap_err();
        assert_eq!(e2.code, "not_authorized");
        let e3 = signed_call(&core, &runner_key, "grant", json!({"ritual": "r2", "scopes": []})).unwrap_err();
        assert_eq!(e3.code, "not_authorized");
        let inv = signed_call(&core, &runner_key, "invoke", json!({"target": "r2", "args": {}})).unwrap();
        assert!(inv["summon"].is_string(), "expected summon id in {inv}");

        drop(core);
    }

    #[test]
    fn operator_add_refuses_familiar_key_and_strips_spoofed_caller_on_non_invoke_rpcs() {
        let (_temp, p) = test_paths("key-collision-and-caller");
        let core = Core::open(p).unwrap();

        let fam_key = keys::generate();
        let admin_key = keys::generate();
        {
            let _owner = crate::core::principal::PrincipalGuard::enter(
                crate::core::principal::PrincipalId::Owner,
            );
            core.dispatch(
                "familiar_add",
                json!({"name": "scout", "key": fam_key.public().text()}),
            )
            .unwrap();
        }
        let collision = core
            .operator_add(json!({
                "name": "shadow",
                "role": "admin",
                "key": fam_key.public().text()
            }))
            .unwrap_err();
        assert_eq!(collision.exit, 5);

        core.operator_add(json!({
            "name": "boss",
            "role": "admin",
            "key": admin_key.public().text()
        }))
        .unwrap();
        // Passing spoofed `caller: "agent"` on pact_list must be stripped and succeed as admin.
        let pacts = signed_call(&core, &admin_key, "pact_list", json!({"caller": "agent"})).unwrap();
        assert!(pacts.is_array(), "expected pact list array: {pacts}");
    }
}
