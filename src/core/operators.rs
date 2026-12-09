//! Ed25519-authenticated human/service operators backed by the unified
//! `principals` table.
use super::*;
use crate::core::principal::{key_conflict_in, principal_upsert_in, PrincipalId, PrincipalRow};
use crate::keys::{self, PublicKey};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewOp {
    name: String,
    template: String,
    #[serde(default)]
    parent: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddOp {
    name: String,
    template: String,
    key: String,
    #[serde(default)]
    parent: Option<String>,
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

fn resolve_parent_id(parent: Option<&str>) -> Result<PrincipalId, RpcErr> {
    match parent {
        None | Some("" | "owner" | "root") => Ok(PrincipalId::Owner),
        Some(raw) => {
            if let Some(pid) = PrincipalId::parse(raw) {
                match pid {
                    PrincipalId::Owner | PrincipalId::Operator(_) => Ok(pid),
                    _ => Err(RpcErr::invalid(format!(
                        "parent `{raw}` must be `owner` or an operator"
                    ))),
                }
            } else {
                super::familiars::valid_name(raw)?;
                Ok(PrincipalId::Operator(raw.to_string()))
            }
        }
    }
}

impl Core {
    fn operator_exists(&self, name: &str, key_id: &str) -> Result<bool, RpcErr> {
        let id = format!("operator:{name}");
        self.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM principals WHERE id=?1 OR (?2 != '' AND key_id=?2)",
                params![id, key_id],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n > 0)
            .map_err(sql)
    }

    fn validate_operator_creation(
        &self,
        template_name: &str,
        parent: Option<&str>,
    ) -> Result<(PrincipalId, crate::scope::Scope, crate::scope::LocalScope), RpcErr> {
        let (scope, local_scope) =
            crate::scope::template_bundle(template_name).map_err(RpcErr::invalid)?;
        let parent_id = resolve_parent_id(parent)?;
        let parent_eff = self.effective_principal(&parent_id).map_err(|e| {
            RpcErr::not_found(format!("parent `{parent_id}` is not active: {}", e.message))
        })?;
        parent_eff.scope.contains(&scope).map_err(|e| {
            RpcErr::invalid(format!(
                "template `{template_name}` is wider than parent `{parent_id}`: {e}"
            ))
        })?;
        parent_eff.local_scope.contains(&local_scope).map_err(|e| {
            RpcErr::invalid(format!(
                "template `{template_name}` local scope is wider than parent `{parent_id}`: {e}"
            ))
        })?;
        if let Ok(caller) = principal::require_principal() {
            if !matches!(caller, PrincipalId::Owner) {
                let caller_eff = self.effective_principal(&caller)?;
                caller_eff.scope.contains(&scope).map_err(|e| {
                    RpcErr::new(
                        "not_authorized",
                        4,
                        format!("cannot create operator wider than caller scope: {e}"),
                    )
                })?;
                caller_eff
                    .local_scope
                    .contains(&local_scope)
                    .map_err(|e| {
                        RpcErr::new(
                            "not_authorized",
                            4,
                            format!("cannot create operator wider than caller local scope: {e}"),
                        )
                    })?;
            }
        }
        Ok((parent_id, scope, local_scope))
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
        let NewOp {
            name,
            template,
            parent,
        } = parse(p)?;
        super::familiars::valid_name(&name)?;
        let (parent_id, scope, local_scope) =
            self.validate_operator_creation(&template, parent.as_deref())?;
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
            self.insert_operator(
                &tx,
                &name,
                &template,
                &parent_id,
                scope,
                local_scope,
                &pubkey,
                "operator.new",
            )?;
            std::fs::hard_link(&tmp, &file).map_err(|e| {
                RpcErr::new(
                    "storage_failed",
                    11,
                    format!("cannot place key file {}: {e}", file.display()),
                )
            })?;
            if let Err(e) = tx.commit() {
                let _ = std::fs::remove_file(&file);
                return Err(sql(e));
            }
            Ok(())
        })();
        let _ = std::fs::remove_file(&tmp);
        registered?;
        self.invalidate_principal_cache();
        Ok(json!({
            "name": name,
            "template": template,
            "parent": parent_id.to_string(),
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
        let AddOp {
            name,
            template,
            key,
            parent,
        } = parse(p)?;
        super::familiars::valid_name(&name)?;
        let (parent_id, scope, local_scope) =
            self.validate_operator_creation(&template, parent.as_deref())?;
        let pubkey = PublicKey::parse(&key).map_err(RpcErr::invalid)?;
        if self.operator_exists(&name, &pubkey.id())? {
            return Err(RpcErr::conflict(format!(
                "an operator named `{name}` or with this key already exists"
            )));
        }
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(sql)?;
        self.insert_operator(
            &tx,
            &name,
            &template,
            &parent_id,
            scope,
            local_scope,
            &pubkey,
            "operator.add",
        )?;
        tx.commit().map_err(sql)?;
        drop(db);
        self.invalidate_principal_cache();
        Ok(json!({
            "name": name,
            "template": template,
            "parent": parent_id.to_string(),
            "id": pubkey.id(),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_operator(
        &self,
        tx: &rusqlite::Transaction,
        name: &str,
        template: &str,
        parent: &PrincipalId,
        scope: crate::scope::Scope,
        local_scope: crate::scope::LocalScope,
        pubkey: &PublicKey,
        action: &str,
    ) -> Result<(), RpcErr> {
        let key_id = pubkey.id();
        if let Some(reason) = key_conflict_in(tx, &key_id, None)? {
            return Err(RpcErr::conflict(reason));
        }
        let id = format!("operator:{name}");
        let exists: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM principals WHERE id=?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if exists > 0 {
            return Err(RpcErr::conflict(format!(
                "an operator named `{name}` already exists; names are never reused"
            )));
        }
        principal_upsert_in(
            tx,
            &PrincipalRow {
                id,
                kind: "operator".into(),
                parent: Some(parent.to_string()),
                key: Some(pubkey.text()),
                key_id: Some(key_id.clone()),
                scope,
                local_scope,
                template: Some(template.to_string()),
                charter_name: None,
                custody: None,
                created: now_ms(),
                expires: None,
                revoked: None,
            },
        )?;
        self.audit_mutation(
            tx,
            action,
            name,
            json!({"template": template, "parent": parent.to_string(), "id": key_id}),
        )
    }

    pub(super) fn operator_list(&self) -> Result<Value, RpcErr> {
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare(
                "SELECT id, template, parent, key, key_id, created, revoked, charter_name
                 FROM principals WHERE kind='operator' ORDER BY id",
            )
            .map_err(sql)?;
        let rows: Vec<Value> = st
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let name = id.strip_prefix("operator:").unwrap_or(&id).to_string();
                let template: Option<String> = r.get(1)?;
                let charter: Option<String> = r.get(7)?;
                let label = template
                    .clone()
                    .unwrap_or_else(|| if charter.is_some() { "summoner".into() } else { "custom".into() });
                Ok(json!({
                    "name": name,
                    "template": label,
                    "parent": r.get::<_, Option<String>>(2)?,
                    "key": r.get::<_, Option<String>>(3)?,
                    "id": r.get::<_, Option<String>>(4)?,
                    "created": r.get::<_, i64>(5)?,
                    "revoked": r.get::<_, Option<i64>>(6)?,
                    "charter": charter,
                }))
            })
            .map_err(sql)?
            .collect::<Result<_, _>>()
            .map_err(sql)?;
        Ok(Value::Array(rows))
    }

    pub(super) fn operator_revoke(&self, p: Value) -> Result<Value, RpcErr> {
        let NamedOp { name } = parse(p)?;
        let id = format!("operator:{name}");
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(sql)?;
        let n = tx
            .execute(
                "UPDATE principals SET revoked=?2 WHERE id=?1 AND kind='operator' AND revoked IS NULL",
                params![id, now_ms()],
            )
            .map_err(sql)?;
        if n == 0 {
            return Err(RpcErr::not_found(format!("no active operator `{name}`")));
        }
        self.audit_mutation(&tx, "operator.revoke", &name, json!({"revoked": true}))?;
        tx.commit().map_err(sql)?;
        drop(db);
        self.invalidate_principal_cache();
        Ok(json!({"name": name, "revoked": true}))
    }

    /// Dispatch a signed RPC from an authenticated operator under its effective
    /// principal scope.
    pub(super) fn dispatch_operator(
        self: &Arc<Self>,
        name: &str,
        template: Option<&str>,
        method: &str,
        mut params: Value,
    ) -> Result<Value, RpcErr> {
        let _principal =
            principal::PrincipalGuard::enter(principal::PrincipalId::Operator(name.to_string()));
        let actor = match template {
            Some(t) => format!("operator:{name}({t})"),
            None => format!("operator:{name}"),
        };
        let _guard = super::audit::ActorGuard::enter(actor);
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
        let dir = crate::store::test_support::TempDir::new(&format!("summonr-op-{label}"));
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
    fn templates_enforce_scopes_and_log_denials_to_audit_log() {
        let (_temp, p) = test_paths("templates");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap();

        let author_key = keys::generate();
        let sec_key = keys::generate();
        let auditor_key = keys::generate();

        core.operator_add(json!({"name": "alice", "template": "author", "key": author_key.public().text()})).unwrap();
        core.operator_add(json!({"name": "bob", "template": "security_admin", "key": sec_key.public().text()})).unwrap();
        core.operator_add(json!({"name": "carol", "template": "auditor", "key": auditor_key.public().text()})).unwrap();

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
    fn policy_author_and_agent_runner_templates_are_separated() {
        let (_temp, p) = test_paths("author-vs-runner");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap();

        let pa_key = keys::generate();
        let runner_key = keys::generate();

        core.operator_add(json!({"name": "pa", "template": "policy_author", "key": pa_key.public().text()})).unwrap();
        core.operator_add(json!({"name": "runner", "template": "agent_runner", "key": runner_key.public().text()})).unwrap();

        let rf = dir.join("r.yaml");
        std::fs::write(
            &rf,
            "ritual: r2\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {}, right: {ok: true}}\nreturn:\n  ok: true\n",
        )
        .unwrap();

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
                "template": "admin",
                "key": fam_key.public().text()
            }))
            .unwrap_err();
        assert_eq!(collision.exit, 5);

        core.operator_add(json!({
            "name": "boss",
            "template": "admin",
            "key": admin_key.public().text()
        }))
        .unwrap();
        let pacts = signed_call(&core, &admin_key, "pact_list", json!({"caller": "agent"})).unwrap();
        assert!(pacts.is_array(), "expected pact list array: {pacts}");
    }
}
