//! familiars service: owner-managed identities (agents and other devices'
//! agents) and pinned peer cores, backed by the unified `principals` table.
//! Private keys only ever live in key files.
use super::*;
use crate::core::principal::{
    key_conflict_in, principal_row_in, principal_upsert_in, PrincipalId, PrincipalRow,
};
use crate::keys::{self, PublicKey};
use crate::scope::{familiar_scope, LocalScope, Scope};

/// What a familiar hears when it names a ritual (or touchstone, `kind`) it
/// may not use. It is the same whether the ritual is saved but not allowed
/// or not saved at all, so a familiar cannot learn which rituals exist, but
/// it says what would make the name usable. The owner gets the precise answer.
pub(super) fn not_for_familiar(caller: &str, kind: &str, name: &str) -> RpcErr {
    let familiar = caller.strip_prefix("familiar:").unwrap_or(caller);
    RpcErr::not_found(format!(
        "no {kind} `{name}` that familiar `{familiar}` may use: it isn't saved, or `{familiar}` isn't allowed to call it (the owner allows it with `summonr familiar allow {familiar} {name}`)"
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddKey {
    name: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterGrant {
    grant: keys::FamiliarGrant,
    #[serde(default)]
    root_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Allow {
    name: String,
    #[serde(default)]
    rituals: Vec<String>,
    /// Pacts the familiar may call under.
    #[serde(default)]
    pacts: Vec<String>,
    /// Providers the familiar may probe.
    #[serde(default)]
    providers: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddPeer {
    name: String,
    url: String,
    key: String,
}

fn parse<T: serde::de::DeserializeOwned>(p: Value) -> Result<T, RpcErr> {
    serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))
}

/// Names become file names, so they are kept to a small, safe alphabet.
pub(crate) fn valid_name(name: &str) -> Result<(), RpcErr> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(RpcErr::invalid(format!(
            "`{name}` is not a valid name: use 1-32 lowercase letters, digits or hyphens, starting with a letter or digit"
        )))
    }
}

fn sql(e: rusqlite::Error) -> RpcErr {
    RpcErr::new("storage_failed", 11, e.to_string())
}

/// Render a familiar's combined legacy-style allow list (`rituals`, `pact:P`,
/// `attune:X`) from its `Scope` and `LocalScope`.
fn combined_allow_list(scope: &Scope, local: &LocalScope) -> Vec<String> {
    let mut entries: Vec<String> = scope.rituals.clone();
    for p in &local.pacts {
        entries.push(format!("pact:{p}"));
    }
    for pr in &local.providers {
        entries.push(format!("attune:{pr}"));
    }
    entries.sort();
    entries.dedup();
    entries
}

impl Core {
    fn familiar_exists(&self, name: &str, key_id: &str) -> Result<bool, RpcErr> {
        let id = format!("familiar:{name}");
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

    fn insert_familiar(
        &self,
        tx: &rusqlite::Transaction,
        name: &str,
        custody: &str,
        key: &PublicKey,
        action: &str,
    ) -> Result<(), RpcErr> {
        if let Some(reason) = key_conflict_in(tx, &key.id(), None)? {
            return Err(RpcErr::conflict(reason));
        }
        let id = format!("familiar:{name}");
        let exists: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM principals WHERE id=?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if exists > 0 {
            return Err(RpcErr::conflict(format!(
                "a familiar named `{name}` already exists; names are never reused"
            )));
        }
        let (scope, local_scope) = familiar_scope(Vec::new(), Vec::new(), Vec::new());
        principal_upsert_in(
            tx,
            &PrincipalRow {
                id,
                kind: "familiar".into(),
                parent: Some("owner".into()),
                key: Some(key.text()),
                key_id: Some(key.id()),
                scope,
                local_scope,
                template: None,
                charter_name: None,
                custody: Some(custody.to_string()),
                created: now_ms(),
                expires: None,
                revoked: None,
            },
        )?;
        self.audit_mutation(tx, action, name, json!({"id": key.id(), "kind": custody}))
    }

    pub(super) fn familiar_new(&self, request: Value) -> Result<Value, RpcErr> {
        let Named { name } = parse(request)?;
        valid_name(&name)?;
        let familiar_dir = self.paths.config.join("familiars");
        let key_file = familiar_dir.join(format!("{name}.key"));
        if self.familiar_exists(&name, "")? {
            return Err(RpcErr::conflict(format!(
                "a familiar named `{name}` already exists; names are never reused"
            )));
        }
        if key_file.exists() {
            return Err(RpcErr::conflict(format!(
                "{} exists but is not registered as a familiar; move it away (or delete it if you are sure it is unused), then try again",
                key_file.display()
            )));
        }
        let signing_key = keys::generate();
        let staged_key = familiar_dir.join(format!(".{name}.key.{}", new_id("tmp")));
        keys::save_new(&staged_key, &signing_key)
            .map_err(|e| RpcErr::new("storage_failed", 11, e))?;
        let public = signing_key.public();
        let registered = (|| {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(sql)?;
            self.insert_familiar(&tx, &name, "local", &public, "familiar.new")?;
            std::fs::hard_link(&staged_key, &key_file).map_err(|e| {
                RpcErr::new(
                    "storage_failed",
                    11,
                    format!("cannot place key file {}: {e}", key_file.display()),
                )
            })?;
            if let Err(e) = tx.commit() {
                let _ = std::fs::remove_file(&key_file);
                return Err(sql(e));
            }
            Ok(())
        })();
        let _ = std::fs::remove_file(&staged_key);
        registered?;
        self.invalidate_principal_cache();
        Ok(json!({
            "name": name,
            "key": public.text(),
            "id": public.id(),
            "key_file": key_file,
        }))
    }

    pub(super) fn familiar_add(&self, p: Value) -> Result<Value, RpcErr> {
        let AddKey { name, key } = parse(p)?;
        valid_name(&name)?;
        let key = PublicKey::parse(&key).map_err(RpcErr::invalid)?;
        if self.familiar_exists(&name, &key.id())? {
            return Err(RpcErr::conflict(format!(
                "a familiar named `{name}` or with this key already exists; names and keys are never reused"
            )));
        }
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(sql)?;
        self.insert_familiar(&tx, &name, "remote", &key, "familiar.add")?;
        tx.commit().map_err(sql)?;
        drop(db);
        self.invalidate_principal_cache();
        Ok(json!({"name": name, "id": key.id()}))
    }

    /// Register a remote familiar from an offline-root-signed [`keys::FamiliarGrant`].
    pub(crate) fn familiar_register_grant(&self, params: Value) -> Result<Value, RpcErr> {
        let RegisterGrant { grant, root_key } = parse(params)?;
        let pinned_path = self.paths.config.join("root.pub");
        let pinned_pub = if pinned_path.exists() {
            let text = std::fs::read_to_string(&pinned_path)
                .map_err(|e| RpcErr::invalid(format!("cannot read root.pub: {e}")))?;
            Some(PublicKey::parse(&text).map_err(RpcErr::invalid)?)
        } else {
            None
        };
        let root_pub = match (pinned_pub, root_key) {
            (Some(pinned), Some(supplied)) => {
                let supplied_pub = PublicKey::parse(&supplied).map_err(RpcErr::invalid)?;
                if supplied_pub.id() != pinned.id() {
                    return Err(RpcErr::new(
                        "not_authenticated",
                        4,
                        "supplied root_key does not match pinned config/root.pub",
                    ));
                }
                pinned
            }
            (Some(pinned), None) => pinned,
            (None, _) => {
                return Err(RpcErr::new(
                    "not_authenticated",
                    4,
                    "no pinned config/root.pub; pin the offline root public key before registering root-signed grants",
                ));
            }
        };
        let familiar_pub = grant
            .verify(&root_pub, now_ms())
            .map_err(|e| RpcErr::new("not_authenticated", 4, e))?;
        valid_name(&grant.name)?;
        if self.familiar_exists(&grant.name, &familiar_pub.id())? {
            return Err(RpcErr::conflict(format!(
                "a familiar named `{}` or with this key already exists; names and keys are never reused",
                grant.name
            )));
        }
        let mut pacts: Vec<String> = Vec::new();
        for pact in &grant.pacts {
            let row = self.pact_row(pact).map_err(|_| {
                RpcErr::not_found(format!("no pact `{pact}`; nothing was registered"))
            })?;
            if row.side != "caller" {
                return Err(RpcErr::invalid(format!(
                    "this core is the callee of `{pact}`; familiars call only under pacts where this core is the caller"
                )));
            }
            if !pacts.contains(&row.name) {
                pacts.push(row.name);
            }
        }
        let mut rituals: Vec<String> = Vec::new();
        for r in &grant.rituals {
            if self.load_ritual(r, None)?.is_none() {
                return Err(RpcErr::not_found(format!(
                    "no ritual `{r}` in the grimoire; nothing was registered"
                )));
            }
            if !rituals.contains(r) {
                rituals.push(r.clone());
            }
        }
        rituals.sort();
        pacts.sort();
        let (scope, local_scope) = familiar_scope(rituals, pacts, Vec::new());
        let allowed_view = combined_allow_list(&scope, &local_scope);
        {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(sql)?;
            let id = format!("familiar:{}", grant.name);
            let exists: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM principals WHERE id=?1 OR key_id=?2",
                    params![id, familiar_pub.id()],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            if exists > 0 {
                return Err(RpcErr::conflict(format!(
                    "a familiar named `{}` or with this key already exists; names and keys are never reused",
                    grant.name
                )));
            }
            if let Some(reason) = key_conflict_in(&tx, &familiar_pub.id(), None)? {
                return Err(RpcErr::conflict(reason));
            }
            principal_upsert_in(
                &tx,
                &PrincipalRow {
                    id,
                    kind: "familiar".into(),
                    parent: Some("owner".into()),
                    key: Some(familiar_pub.text()),
                    key_id: Some(familiar_pub.id()),
                    scope,
                    local_scope,
                    template: None,
                    charter_name: None,
                    custody: Some("remote".into()),
                    created: now_ms(),
                    expires: grant.expires_at_ms,
                    revoked: None,
                },
            )?;
            self.audit_mutation(
                &tx,
                "familiar.register_grant",
                &grant.name,
                json!({
                    "id": familiar_pub.id(),
                    "root_key_id": grant.root_key_id,
                    "allowed": allowed_view,
                    "expires_at": grant.expires_at_ms,
                }),
            )?;
            tx.commit().map_err(sql)?;
        }
        self.invalidate_principal_cache();
        Ok(json!({
            "name": grant.name,
            "kind": "remote",
            "key": familiar_pub.text(),
            "key_id": familiar_pub.id(),
            "root_key_id": grant.root_key_id,
            "allowed": allowed_view,
        }))
    }

    pub(super) fn familiar_list(&self) -> Result<Value, RpcErr> {
        let db = self.db.lock().unwrap();
        let mut q = db
            .prepare(
                "SELECT id, custody, key, key_id, created, revoked, scope_json, local_scope_json, parent
                 FROM principals WHERE kind='familiar' ORDER BY created, id",
            )
            .map_err(sql)?;
        let rows = q
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let name = id.strip_prefix("familiar:").unwrap_or(&id).to_string();
                let custody: String = r.get::<_, Option<String>>(1)?.unwrap_or_else(|| "local".into());
                let scope: Scope = serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default();
                let local: LocalScope =
                    serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default();
                let allowed_view = combined_allow_list(&scope, &local);
                Ok(json!({
                    "name": name,
                    "kind": custody,
                    "parent": r.get::<_, Option<String>>(8)?,
                    "key": r.get::<_, Option<String>>(2)?,
                    "id": r.get::<_, Option<String>>(3)?,
                    "created": r.get::<_, i64>(4)?,
                    "revoked": r.get::<_, Option<i64>>(5)?,
                    "allowed": allowed_view,
                    "scope": scope,
                    "local_scope": local,
                }))
            })
            .map_err(sql)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map(Value::Array)
            .map_err(sql)
    }

    fn no_familiar_err_in(db: &Connection, name: &str) -> RpcErr {
        let names: Vec<String> = db
            .prepare("SELECT id FROM principals WHERE kind='familiar' AND revoked IS NULL ORDER BY id")
            .and_then(|mut st| {
                let rows = st.query_map([], |r| {
                    let id: String = r.get(0)?;
                    Ok(id.strip_prefix("familiar:").unwrap_or(&id).to_string())
                })?;
                rows.collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_default();
        if let Some(near) = crate::util::did_you_mean(name, names.iter().map(String::as_str)) {
            return RpcErr::not_found(format!(
                "no active familiar `{name}`; did you mean `{near}`?"
            ));
        }
        RpcErr::not_found(format!(
            "no active familiar `{name}`; run `summonr familiar list` to list them"
        ))
    }

    pub(super) fn familiar_allow(&self, p: Value, allow: bool) -> Result<Value, RpcErr> {
        let Allow {
            name,
            rituals,
            pacts,
            providers,
        } = parse(p)?;
        let mut resolved_pacts: Vec<String> = Vec::new();
        for pact in &pacts {
            if allow {
                let row = self
                    .pact_row(pact)
                    .map_err(|_| RpcErr::not_found(format!("no pact `{pact}`; nothing was allowed")))?;
                if row.side != "caller" {
                    return Err(RpcErr::invalid(format!(
                        "this core is the callee of `{pact}`; familiars call only under pacts where this core is the caller"
                    )));
                }
                resolved_pacts.push(row.name);
            } else {
                resolved_pacts.push(pact.clone());
                if let Ok(row) = self.pact_row(pact) {
                    if !resolved_pacts.contains(&row.name) {
                        resolved_pacts.push(row.name);
                    }
                }
            }
        }
        if allow {
            for r in &rituals {
                if self.load_ritual(r, None)?.is_none() {
                    return Err(self.no_ritual_err(r, "; nothing was allowed"));
                }
            }
            for provider in &providers {
                self.require_attune_provider(provider)?;
            }
        }
        let pid = PrincipalId::Familiar(name.clone());
        let id = pid.to_string();
        let caller = principal::require_principal().ok();

        // Load row & validate signed-charter protection and parent containment before mutating.
        let existing = {
            let db = self.db.lock().unwrap();
            match principal_row_in(&db, &id)? {
                Some(row) if row.revoked.is_none() => row,
                _ => return Err(Self::no_familiar_err_in(&db, &name)),
            }
        };

        if existing.charter_name.is_some() && !rituals.is_empty() {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!(
                    "familiar `{name}` is backed by a signed charter; signed ritual scope changes only through `org admit`"
                ),
            ));
        }

        if (!resolved_pacts.is_empty() || !providers.is_empty())
            && caller.as_ref().is_some_and(|c| !matches!(c, PrincipalId::Owner))
        {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "local scope fields (`pacts`, `providers`) may only be modified by the owner",
            ));
        }

        let mut new_scope = existing.scope.clone();
        let mut new_local = existing.local_scope.clone();
        if allow {
            new_scope.rituals.extend(rituals);
            new_local.pacts.extend(resolved_pacts);
            new_local.providers.extend(providers);
        } else {
            new_scope.rituals.retain(|r| !rituals.contains(r));
            new_local.pacts.retain(|p| !resolved_pacts.contains(p));
            new_local.providers.retain(|pr| !providers.contains(pr));
        }
        new_scope.rituals.sort();
        new_scope.rituals.dedup();
        new_local.pacts.sort();
        new_local.pacts.dedup();
        new_local.providers.sort();
        new_local.providers.dedup();

        // Check containment against parent's current effective scope on allow.
        if allow {
            let parent_id = existing
                .parent
                .as_deref()
                .and_then(PrincipalId::parse)
                .unwrap_or(PrincipalId::Owner);
            let parent_eff = self.effective_principal(&parent_id)?;
            if existing.charter_name.is_none() {
                parent_eff.scope.contains(&new_scope).map_err(|e| {
                    RpcErr::invalid(format!("scope wider than parent `{parent_id}`: {e}"))
                })?;
            }
            parent_eff.local_scope.contains(&new_local).map_err(|e| {
                RpcErr::invalid(format!("local scope wider than parent `{parent_id}`: {e}"))
            })?;
        }

        let allowed_view = combined_allow_list(&new_scope, &new_local);
        {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(sql)?;
            let mut row = match principal_row_in(&tx, &id)? {
                Some(r) if r.revoked.is_none() => r,
                _ => return Err(Self::no_familiar_err_in(&tx, &name)),
            };
            row.scope = new_scope;
            row.local_scope = new_local;
            principal_upsert_in(&tx, &row)?;
            self.audit_mutation(
                &tx,
                if allow {
                    "familiar.allow"
                } else {
                    "familiar.disallow"
                },
                &name,
                json!({"allowed": allowed_view}),
            )?;
            tx.commit().map_err(sql)?;
        }
        self.invalidate_principal_cache();
        Ok(json!({"name": name, "allowed": allowed_view}))
    }

    pub(super) fn familiar_revoke(&self, p: Value) -> Result<Value, RpcErr> {
        let Named { name } = parse(p)?;
        let id = format!("familiar:{name}");
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(sql)?;
        let n = tx
            .execute(
                "UPDATE principals SET revoked=?2 WHERE id=?1 AND kind='familiar' AND revoked IS NULL",
                params![id, now_ms()],
            )
            .map_err(sql)?;
        if n == 0 {
            return Err(Self::no_familiar_err_in(&tx, &name));
        }
        self.audit_mutation(&tx, "familiar.revoke", &name, json!({"revoked": true}))?;
        tx.commit().map_err(sql)?;
        drop(db);
        self.invalidate_principal_cache();
        Ok(json!({"name": name, "revoked": true}))
    }

    pub(super) fn peer_add(&self, p: Value) -> Result<Value, RpcErr> {
        let AddPeer { name, url, key } = parse(p)?;
        valid_name(&name)?;
        if !(url.starts_with("http://") || url.starts_with("https://")) || url::Url::parse(&url).is_err() {
            return Err(RpcErr::invalid(format!("`{url}` is not an http:// or https:// URL")));
        }
        let url = url.trim_end_matches('/').to_string();
        let key = PublicKey::parse(&key).map_err(RpcErr::invalid)?;
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(sql)?;
        let n = tx
            .execute(
                "INSERT OR IGNORE INTO peers (name, url, key, key_id, created) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![name, url, key.text(), key.id(), now_ms()],
            )
            .map_err(sql)?;
        if n == 0 {
            return Err(RpcErr::conflict(format!("a peer named `{name}` already exists; remove it first")));
        }
        self.audit_mutation(&tx, "peer.add", &name, json!({"url": url, "id": key.id()}))?;
        tx.commit().map_err(sql)?;
        Ok(json!({"name": name, "url": url, "id": key.id()}))
    }

    pub(super) fn peer_list(&self) -> Result<Value, RpcErr> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT name, url, key, key_id, created FROM peers ORDER BY name").map_err(sql)?;
        let rows = q
            .query_map([], |r| {
                Ok(json!({"name": r.get::<_, String>(0)?, "url": r.get::<_, String>(1)?, "key": r.get::<_, String>(2)?,
                          "id": r.get::<_, String>(3)?, "created": r.get::<_, i64>(4)?}))
            })
            .map_err(sql)?;
        rows.collect::<Result<Vec<_>, _>>().map(Value::Array).map_err(sql)
    }

    pub(super) fn peer_remove(&self, p: Value) -> Result<Value, RpcErr> {
        let Named { name } = parse(p)?;
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(sql)?;
        let n = tx.execute("DELETE FROM peers WHERE name=?1", params![name]).map_err(sql)?;
        if n == 0 {
            return Err(RpcErr::not_found(format!("no peer `{name}`")));
        }
        self.audit_mutation(&tx, "peer.remove", &name, json!({"removed": true}))?;
        tx.commit().map_err(sql)?;
        Ok(json!({"name": name, "removed": true}))
    }
}
