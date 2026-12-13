//! Ed25519-authenticated human/service operators backed by the unified
//! `principals` table.
use super::*;
use crate::core::principal::{
    key_conflict_in, principal_exists, principal_upsert_in, LocalPrincipalSpec, PrincipalId,
    PrincipalRow,
};
use crate::keys::PublicKey;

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
                return Err(RpcErr::storage(e));
            }
        }
        let NewOp {
            name,
            template,
            parent,
        } = requests::decode_raw(p)?;
        super::familiars::valid_name(&name)?;
        let (parent_id, scope, local_scope) =
            self.validate_operator_creation(&template, parent.as_deref())?;
        let dir = self.paths.config.join("operators");
        let file_display = dir.join(format!("{name}.key"));
        let parent_str = parent_id.to_string();
        let (pubkey, file) = self.create_local_principal_with_key(
            LocalPrincipalSpec {
                kind: "operator",
                name: &name,
                key_dir: dir,
                parent: parent_str.clone(),
                scope,
                local_scope,
                template: Some(template.clone()),
                custody: None,
                audit_action: "operator.new",
                exists_err: format!(
                    "an operator named `{name}` already exists; names are never reused"
                ),
                key_file_exists_err: format!(
                    "{} already exists on disk; remove or move it first",
                    file_display.display()
                ),
            },
            |pk| json!({"template": template, "parent": parent_str, "id": pk.id()}),
        )?;
        Ok(json!({
            "name": name,
            "template": template,
            "parent": parent_str,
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
                return Err(RpcErr::storage(e));
            }
        }
        let AddOp {
            name,
            template,
            key,
            parent,
        } = requests::decode_raw(p)?;
        super::familiars::valid_name(&name)?;
        let (parent_id, scope, local_scope) =
            self.validate_operator_creation(&template, parent.as_deref())?;
        let pubkey = PublicKey::parse(&key).map_err(RpcErr::invalid)?;
        let key_id = pubkey.id();
        let id = format!("operator:{name}");
        let parent_str = parent_id.to_string();
        self.db.tx(|tx| {
            if principal_exists(tx, &id)? {
                return Err(RpcErr::conflict(format!(
                    "an operator named `{name}` already exists; names are never reused"
                )));
            }
            if let Some(reason) = key_conflict_in(tx, &key_id, None)? {
                return Err(RpcErr::conflict(reason));
            }
            principal_upsert_in(
                tx,
                &PrincipalRow {
                    id,
                    kind: "operator".into(),
                    parent: Some(parent_str.clone()),
                    key: Some(pubkey.text()),
                    key_id: Some(key_id.clone()),
                    scope,
                    local_scope,
                    template: Some(template.clone()),
                    charter_name: None,
                    custody: None,
                    created: now_ms(),
                    expires: None,
                    revoked: None,
                },
            )?;
            self.audit_mutation(
                tx,
                "operator.add",
                &name,
                json!({"template": template, "parent": parent_str, "id": key_id}),
            )
        })?;
        self.invalidate_principal_cache();
        Ok(json!({
            "name": name,
            "template": template,
            "parent": parent_str,
            "id": key_id,
        }))
    }

    pub(super) fn operator_list(&self) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let see_all = self.can_see_all(&who);
        let rows: Vec<(String, Value)> = {
            let db = self.db.lock().unwrap();
            let mut st = db.prepare(
                "SELECT id, template, parent, key, key_id, created, revoked, charter_name
                 FROM principals WHERE kind='operator' ORDER BY id",
            )?;
            let mapped = st.query_map([], |r| {
                let id: String = r.get(0)?;
                let name = id.strip_prefix("operator:").unwrap_or(&id).to_string();
                let template: Option<String> = r.get(1)?;
                let charter: Option<String> = r.get(7)?;
                let label = template
                    .clone()
                    .unwrap_or_else(|| if charter.is_some() { "summoner".into() } else { "custom".into() });
                Ok((
                    id,
                    json!({
                        "name": name,
                        "template": label,
                        "parent": r.get::<_, Option<String>>(2)?,
                        "key": r.get::<_, Option<String>>(3)?,
                        "id": r.get::<_, Option<String>>(4)?,
                        "created": r.get::<_, i64>(5)?,
                        "revoked": r.get::<_, Option<i64>>(6)?,
                        "charter": charter,
                    }),
                ))
            })?;
            mapped.collect::<Result<_, _>>()?
        };
        let filtered: Vec<Value> = rows
            .into_iter()
            .filter(|(id, _)| {
                see_all
                    || PrincipalId::parse(id)
                        .is_some_and(|pid| self.visible_to(&who, &pid))
            })
            .map(|(_, row)| row)
            .collect();
        Ok(Value::Array(filtered))
    }

    pub(super) fn operator_revoke(&self, p: Value) -> Result<Value, RpcErr> {
        let requests::Named { name } = requests::decode_raw(p)?;
        self.revoke_principal("operator", &name, "operator.revoke", |_| {
            RpcErr::not_found(format!("no active operator `{name}`"))
        })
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
    use crate::keys;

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
