//! Signed org-tree storage, arrival verification, and lifecycle RPCs
//! (`org_init`, `org_admit`, `org_activate`, `org_tree`).
use super::*;
use crate::charter::{Charter, Custody, Kind};
use crate::keys::PublicKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OrgMode {
    Off,
    Initialized,
    Active,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrgInit {
    root_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrgAdmit {
    charter: Charter,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrgActivate {}

fn decode_charter(payload: &str, sig: &str) -> Result<Charter, RpcErr> {
    let mut val: Value = serde_json::from_str(payload)
        .map_err(|e| RpcErr::storage(format!("corrupt charter payload: {e}")))?;
    let obj = val
        .as_object_mut()
        .ok_or_else(|| RpcErr::storage("corrupt charter payload: not an object"))?;
    obj.insert("sig".into(), Value::String(sig.to_string()));
    serde_json::from_value(val)
        .map_err(|e| RpcErr::storage(format!("corrupt charter record: {e}")))
}

fn kind_str(kind: Kind) -> &'static str {
    match kind {
        Kind::Summoner => "summoner",
        Kind::Familiar => "familiar",
    }
}

struct CharterRow {
    seq: u64,
    kind: String,
    payload: String,
    sig: String,
    hash: String,
}

fn latest_charter_row(db: &Connection, name: &str) -> Result<Option<CharterRow>, RpcErr> {
    Ok(db
        .query_row(
            "SELECT seq, kind, payload, sig, hash FROM charters
             WHERE name=?1 ORDER BY seq DESC LIMIT 1",
            params![name],
            |r| {
                Ok(CharterRow {
                    seq: r.get(0)?,
                    kind: r.get(1)?,
                    payload: r.get(2)?,
                    sig: r.get(3)?,
                    hash: r.get(4)?,
                })
            },
        )
        .optional()?)
}

fn charter_allows_admin_rpc(c: &Charter) -> bool {
    c.scope
        .rpc
        .iter()
        .any(|p| crate::scope::pattern_covers(p, "*"))
}

fn has_admin_summoner(
    db: &Connection,
    now: i64,
    override_charter: Option<&Charter>,
) -> Result<bool, RpcErr> {
    let mut st = db.prepare("SELECT DISTINCT name FROM charters WHERE kind='summoner' ORDER BY name")?;
    let mut names: Vec<String> = st
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    if let Some(oc) = override_charter {
        if oc.kind == Kind::Summoner && !names.iter().any(|n| n == &oc.name) {
            names.push(oc.name.clone());
        }
    }
    'outer: for name in names {
        let mut seen = HashSet::new();
        let mut cur = name;
        loop {
            if !seen.insert(cur.clone()) {
                continue 'outer;
            }
            let op_id = format!("operator:{cur}");
            let revoked: bool = db
                .query_row(
                    "SELECT revoked IS NOT NULL FROM principals WHERE id=?1",
                    params![op_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(true);
            if revoked {
                continue 'outer;
            }
            let c = if let Some(oc) = override_charter.filter(|oc| oc.name == cur) {
                oc.clone()
            } else {
                let Some(row) = latest_charter_row(db, &cur)? else {
                    continue 'outer;
                };
                decode_charter(&row.payload, &row.sig)?
            };
            if c.kind != Kind::Summoner {
                continue 'outer;
            }
            if let Some(exp) = c.expires {
                if exp <= now {
                    continue 'outer;
                }
            }
            if !charter_allows_admin_rpc(&c) {
                continue 'outer;
            }
            if c.parent == "root" {
                return Ok(true);
            }
            cur = c.parent;
        }
    }
    Ok(false)
}

impl Core {
    /// Fallible org-mode state check. Returns `Err` on any database error or
    /// unexpected status value so every guard fails closed.
    pub(crate) fn org_mode(&self) -> Result<OrgMode, String> {
        Self::org_mode_in(&self.db.lock().unwrap())
    }

    pub(super) fn org_mode_in(db: &Connection) -> Result<OrgMode, String> {
        let row: Option<String> = db
            .query_row("SELECT status FROM org_state WHERE id=1", [], |r| r.get(0))
            .optional()
            .map_err(|e| format!("cannot read org_state: {e}"))?;
        match row.as_deref() {
            None => Ok(OrgMode::Off),
            Some("pending") => Ok(OrgMode::Initialized),
            Some("active") => Ok(OrgMode::Active),
            Some(other) => Err(format!("unknown org_state status `{other}`")),
        }
    }

    pub(super) fn org_init(&self, p: Value) -> Result<Value, RpcErr> {
        const MAX_ROOT_PUB_BYTES: u64 = 4096;
        let OrgInit { root_key } = requests::decode_raw(p)?;
        let root_pub = PublicKey::parse(&root_key).map_err(RpcErr::invalid)?;

        let pinned_path = self.paths.config.join("root.pub");
        let pinned_text =
            crate::util::read_bounded_regular_string(&pinned_path, MAX_ROOT_PUB_BYTES)
                .map_err(|e| RpcErr::invalid(format!("cannot read root.pub: {e}")))?;
        let pin_exists = if let Some(text) = pinned_text {
            let existing = PublicKey::parse(&text).map_err(RpcErr::invalid)?;
            if existing.id() != root_pub.id() {
                return Err(RpcErr::conflict(
                    "config/root.pub is already pinned to a different root key",
                ));
            }
            true
        } else {
            false
        };

        let mut created_pin = false;
        let commit = self.db.tx(|tx| {
            let already: i64 = tx.query_row("SELECT COUNT(*) FROM org_state WHERE id=1", [], |r| {
                r.get(0)
            })?;
            if already > 0 {
                return Err(RpcErr::conflict("organization mode is already initialized"));
            }

            tx.execute(
                "INSERT INTO org_state (id, root_key, status, created) VALUES (1, ?1, 'pending', ?2)",
                params![root_pub.text(), now_ms()],
            )?;
            // Bind the org root key onto the `owner` principal row so owner-only
            // acts are reachable via signed owner frames (Settled #1).
            if let Some(mut owner_row) = super::principal::principal_row_in(tx, "owner")? {
                if let Some(ref existing_kid) = owner_row.key_id {
                    if existing_kid != &root_pub.id() {
                        return Err(RpcErr::conflict(
                            "owner principal is already bound to a different key",
                        ));
                    }
                } else {
                    if let Some(reason) =
                        super::principal::key_conflict_in(tx, &root_pub.id(), Some("owner"))?
                    {
                        return Err(RpcErr::conflict(reason));
                    }
                    owner_row.key = Some(root_pub.text());
                    owner_row.key_id = Some(root_pub.id());
                    super::principal::principal_upsert_in(tx, &owner_row)?;
                }
            }
            self.audit_mutation(
                tx,
                "org.init",
                &root_pub.id(),
                json!({"status": "pending", "root_id": root_pub.id()}),
            )?;

            if !pin_exists {
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&pinned_path)
                    .map_err(|e| RpcErr::storage(format!("cannot create root.pub: {e}")))?;
                created_pin = true;
                writeln!(file, "{}", root_pub.text())
                    .and_then(|()| file.sync_all())
                    .map_err(|e| RpcErr::storage(format!("cannot write root.pub: {e}")))?;
            }
            Ok(())
        });
        if commit.is_err() && created_pin {
            let _ = std::fs::remove_file(&pinned_path);
        }
        commit?;
        self.invalidate_principal_cache();
        Ok(json!({"status": "pending", "root_id": root_pub.id()}))
    }

    pub(super) fn org_admit(&self, p: Value) -> Result<Value, RpcErr> {
        let OrgAdmit { charter } = requests::decode_raw(p)?;
        super::familiars::valid_name(&charter.name)?;
        if charter.name == "root" {
            return Err(RpcErr::invalid("`root` is reserved and cannot be chartered"));
        }
        if charter.seq == 0 {
            return Err(RpcErr::invalid("charter seq must be at least 1"));
        }
        let principal_pub = PublicKey::parse(&charter.key).map_err(RpcErr::invalid)?;

        let hash = self.db.tx(|tx| {
            let root_key_text: String = tx
                .query_row("SELECT root_key FROM org_state WHERE id=1", [], |r| {
                    r.get(0)
                })
                .optional()?
                .ok_or_else(|| {
                    RpcErr::invalid("organization mode is not initialized; run `org init` first")
                })?;
            let root_pub = PublicKey::parse(&root_key_text).map_err(RpcErr::invalid)?;

            // Arrival check 1: `org` equals the pinned root id.
            if charter.org != root_pub.id() {
                return Err(RpcErr::invalid(format!(
                    "charter org `{}` does not match pinned root id `{}`",
                    charter.org,
                    root_pub.id()
                )));
            }

            // Arrival check 2: `seq` is strictly greater than the newest stored seq for that name.
            let prev = latest_charter_row(tx, &charter.name)?;
            if let Some(ref prev_row) = prev {
                if charter.seq <= prev_row.seq {
                    return Err(RpcErr::conflict(format!(
                        "charter seq {} for `{}` is not greater than current seq {}",
                        charter.seq, charter.name, prev_row.seq
                    )));
                }
                if prev_row.kind != kind_str(charter.kind) {
                    return Err(RpcErr::conflict(format!(
                        "`{}` is already chartered as `{}` and cannot change kind",
                        charter.name, prev_row.kind
                    )));
                }
            }

            // Arrival check 3: signer is the root when parent == "root", otherwise parent's newest charter key; signature verifies.
            let parent_entry: Option<(Charter, String)> = if charter.parent == "root" {
                if charter.kind == Kind::Familiar {
                    return Err(RpcErr::invalid(
                        "a familiar's parent must be a summoner, not `root`",
                    ));
                }
                None
            } else {
                let Some(p_row) = latest_charter_row(tx, &charter.parent)? else {
                    return Err(RpcErr::not_found(format!(
                        "parent `{}` has no admitted charter",
                        charter.parent
                    )));
                };
                let parent_charter = decode_charter(&p_row.payload, &p_row.sig)?;
                if parent_charter.kind != Kind::Summoner {
                    return Err(RpcErr::invalid(format!(
                        "parent `{}` is a familiar and cannot issue charters",
                        charter.parent
                    )));
                }
                Some((parent_charter, p_row.hash))
            };

            let signer_pub = match &parent_entry {
                None => root_pub,
                Some((pc, _)) => PublicKey::parse(&pc.key).map_err(RpcErr::invalid)?,
            };
            charter
                .verify_signature(&signer_pub)
                .map_err(|e| RpcErr::new("not_authenticated", 4, e))?;

            // Arrival check 4: `parent_charter` equals the parent's newest charter hash (null for top-level).
            match &parent_entry {
                None => {
                    if charter.parent_charter.is_some() {
                        return Err(RpcErr::invalid(
                            "top-level charter must have parent_charter = null",
                        ));
                    }
                }
                Some((_, expected_hash)) => {
                    if charter.parent_charter.as_deref() != Some(expected_hash.as_str()) {
                        return Err(RpcErr::invalid(
                            "charter parent_charter does not match parent's current charter hash",
                        ));
                    }
                }
            }

            // Arrival check 5: parent's scope contains child's scope (root implies everything).
            if let Some((pc, _)) = &parent_entry {
                pc.scope.contains(&charter.scope).map_err(RpcErr::invalid)?;
            }

            // Arrival check 6: `custody != hosted` when `kind == summoner`.
            if charter.kind == Kind::Summoner && charter.custody == Custody::Hosted {
                return Err(RpcErr::invalid(
                    "hosted custody is allowed for familiars only",
                ));
            }

            // Arrival check 7: `expires` is absent or in the future.
            let now = now_ms();
            if let Some(exp) = charter.expires {
                if exp <= now {
                    return Err(RpcErr::invalid("charter has expired"));
                }
            }

            // Prevent admin lockout: if an admin summoner exists, a new charter
            // must not leave the org with zero unexpired summoners whose full chain
            // allows `rpc "*"`.
            if has_admin_summoner(tx, now, None)? && !has_admin_summoner(tx, now, Some(&charter))? {
                return Err(RpcErr::conflict(format!(
                    "cannot admit charter for `{}`: would leave no unexpired summoner with full-chain rpc `*` (admin) capability",
                    charter.name
                )));
            }

            let payload = String::from_utf8(charter.canonical_payload())
                .map_err(|e| RpcErr::storage(e.to_string()))?;
            let hash = charter.hash();
            let is_first_charter = prev.is_none();

            // Upsert principal + insert charter in one transaction.
            match charter.kind {
                Kind::Summoner => {
                    let op_id = format!("operator:{}", charter.name);
                    let fam_id = format!("familiar:{}", charter.name);
                    if super::principal::principal_row_in(tx, &fam_id)?.is_some() {
                        return Err(RpcErr::conflict(format!(
                            "`{}` is already registered as a familiar",
                            charter.name
                        )));
                    }
                    if let Some(reason) =
                        super::principal::key_conflict_in(tx, &principal_pub.id(), Some(&op_id))?
                    {
                        return Err(RpcErr::conflict(reason));
                    }
                    let existing = super::principal::principal_row_in(tx, &op_id)?;
                    if let Some(ref ex) = existing {
                        if is_first_charter && ex.key_id.as_deref() != Some(principal_pub.id().as_str()) {
                            return Err(RpcErr::conflict(format!(
                                "operator `{}` already exists with a different key",
                                charter.name
                            )));
                        }
                    }
                    let parent_id = if charter.parent == "root" {
                        "owner".to_string()
                    } else {
                        format!("operator:{}", charter.parent)
                    };
                    let charter_pacts = if charter.scope.allows_rpc("pact_call") {
                        vec!["*".into()]
                    } else {
                        Vec::new()
                    };
                    let charter_providers = if charter.scope.allows_rpc("attune.probe") {
                        vec!["*".into()]
                    } else {
                        Vec::new()
                    };
                    // Preserve narrowed local `pacts`, `providers`, `paths`, and `op_effect`
                    // across re-chartering, intersecting with the new charter's RPC permissions
                    // so re-chartering can never silently escalate narrowed scopes to wildcard.
                    let local_scope = if let Some(ref ex) = existing {
                        crate::scope::LocalScope {
                            pacts: if charter_pacts.is_empty() {
                                Vec::new()
                            } else {
                                ex.local_scope.pacts.clone()
                            },
                            providers: if charter_providers.is_empty() {
                                Vec::new()
                            } else {
                                ex.local_scope.providers.clone()
                            },
                            paths: ex.local_scope.paths.clone(),
                            op_effect: ex.local_scope.op_effect.clone(),
                        }
                    } else {
                        crate::scope::LocalScope {
                            pacts: charter_pacts,
                            providers: charter_providers,
                            paths: Vec::new(),
                            op_effect: None,
                        }
                    };
                    let created = existing.as_ref().map(|ex| ex.created).unwrap_or(now);
                    let revoked = existing.as_ref().and_then(|ex| ex.revoked);
                    super::principal::principal_upsert_in(
                        tx,
                        &super::principal::PrincipalRow {
                            id: op_id,
                            kind: "operator".into(),
                            parent: Some(parent_id),
                            key: Some(principal_pub.text()),
                            key_id: Some(principal_pub.id()),
                            scope: charter.scope.clone(),
                            local_scope,
                            template: None,
                            charter_name: Some(charter.name.clone()),
                            custody: None,
                            created,
                            expires: charter.expires,
                            revoked,
                        },
                    )?;
                }
                Kind::Familiar => {
                    let op_id = format!("operator:{}", charter.name);
                    let fam_id = format!("familiar:{}", charter.name);
                    if super::principal::principal_row_in(tx, &op_id)?.is_some() {
                        return Err(RpcErr::conflict(format!(
                            "`{}` is already registered as an operator",
                            charter.name
                        )));
                    }
                    if let Some(reason) =
                        super::principal::key_conflict_in(tx, &principal_pub.id(), Some(&fam_id))?
                    {
                        return Err(RpcErr::conflict(reason));
                    }
                    let fam_kind = if charter.custody == Custody::Hosted {
                        "local"
                    } else {
                        "remote"
                    };
                    let existing = super::principal::principal_row_in(tx, &fam_id)?;
                    if let Some(ref ex) = existing {
                        if is_first_charter && ex.key_id.as_deref() != Some(principal_pub.id().as_str()) {
                            return Err(RpcErr::conflict(format!(
                                "familiar `{}` already exists with a different key",
                                charter.name
                            )));
                        }
                    }
                    // Preserve local `pacts`, `providers`, `paths` across re-chartering (Settled #5 / N6).
                    let local_scope = existing
                        .as_ref()
                        .map(|ex| ex.local_scope.clone())
                        .unwrap_or_default();
                    let created = existing.as_ref().map(|ex| ex.created).unwrap_or(now);
                    let revoked = existing.as_ref().and_then(|ex| ex.revoked);
                    super::principal::principal_upsert_in(
                        tx,
                        &super::principal::PrincipalRow {
                            id: fam_id,
                            kind: "familiar".into(),
                            parent: Some(format!("operator:{}", charter.parent)),
                            key: Some(principal_pub.text()),
                            key_id: Some(principal_pub.id()),
                            scope: charter.scope.clone(),
                            local_scope,
                            template: None,
                            charter_name: Some(charter.name.clone()),
                            custody: Some(fam_kind.to_string()),
                            created,
                            expires: charter.expires,
                            revoked,
                        },
                    )?;
                }
            }

            tx.execute(
                "INSERT INTO charters (name, seq, kind, payload, sig, hash, admitted)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    charter.name,
                    charter.seq,
                    kind_str(charter.kind),
                    payload,
                    charter.sig,
                    hash,
                    now
                ],
            )?;
            self.audit_mutation(
                tx,
                "org.admit",
                &charter.name,
                json!({
                    "name": charter.name,
                    "seq": charter.seq,
                    "hash": hash,
                    "signer": charter.signer,
                }),
            )?;
            Ok(hash)
        })?;
        self.invalidate_principal_cache();
        Ok(json!({
            "name": charter.name,
            "seq": charter.seq,
            "hash": hash,
        }))
    }

    pub(super) fn org_activate(&self, p: Value) -> Result<Value, RpcErr> {
        let OrgActivate {} = requests::decode_raw(p)?;
        let activated = self.db.tx(|tx| {
            let status: String = tx
                .query_row("SELECT status FROM org_state WHERE id=1", [], |r| r.get(0))
                .optional()?
                .ok_or_else(|| {
                    RpcErr::invalid("organization mode is not initialized; run `org init` first")
                })?;
            if status == "active" {
                return Ok(false);
            }

            let summoner_count: i64 = tx.query_row(
                "SELECT COUNT(DISTINCT name) FROM charters WHERE kind='summoner'",
                [],
                |r| r.get(0),
            )?;
            if summoner_count == 0 {
                return Err(RpcErr::invalid(
                    "cannot activate org mode without at least one chartered summoner",
                ));
            }

            let mut missing = Vec::new();
            {
                let mut st = tx.prepare(
                    "SELECT id FROM principals
                     WHERE kind IN ('operator', 'familiar') AND revoked IS NULL AND charter_name IS NULL
                     ORDER BY id",
                )?;
                for row in st.query_map([], |r| r.get::<_, String>(0))? {
                    missing.push(row?);
                }
            }
            if !missing.is_empty() {
                return Err(RpcErr::invalid(format!(
                    "cannot activate org mode; unchartered principals: {}",
                    missing.join(", ")
                )));
            }

            if !has_admin_summoner(tx, now_ms(), None)? {
                return Err(RpcErr::conflict(
                    "cannot activate org mode: at least one admitted, unexpired summoner whose full chain allows rpc `*` (admin) is required",
                ));
            }

            tx.execute("UPDATE org_state SET status='active' WHERE id=1", [])?;
            self.audit_mutation(tx, "org.activate", "org", json!({"status": "active"}))?;
            Ok(true)
        })?;
        if activated {
            self.invalidate_principal_cache();
        }
        Ok(json!({"status": "active"}))
    }

    pub(super) fn org_tree(&self) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let see_all = self.can_see_all(&who);
        let (root_key, status, rows): (String, String, Vec<(String, String, String)>) = {
            let db = self.db.lock().unwrap();
            let (root_key, status): (String, String) = db
                .query_row(
                    "SELECT root_key, status FROM org_state WHERE id=1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| {
                    RpcErr::invalid("organization mode is not initialized; run `org init` first")
                })?;

            let mut st = db.prepare(
                "SELECT c.payload, c.sig, c.hash
                 FROM charters c
                 JOIN (SELECT name, MAX(seq) AS max_seq FROM charters GROUP BY name) latest
                   ON c.name = latest.name AND c.seq = latest.max_seq
                 ORDER BY c.name",
            )?;
            let rows: Vec<(String, String, String)> = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?;
            (root_key, status, rows)
        };
        let root_pub = PublicKey::parse(&root_key).map_err(RpcErr::invalid)?;

        let mut nodes = Vec::with_capacity(rows.len());
        for (payload, sig, hash) in rows {
            let c = decode_charter(&payload, &sig)?;
            if !see_all {
                let pid = match c.kind {
                    Kind::Summoner => principal::PrincipalId::Operator(c.name.clone()),
                    Kind::Familiar => principal::PrincipalId::Familiar(c.name.clone()),
                };
                if !self.visible_to(&who, &pid) {
                    continue;
                }
            }
            nodes.push(json!({
                "name": c.name,
                "kind": c.kind,
                "parent": c.parent,
                "custody": c.custody,
                "scope": c.scope,
                "seq": c.seq,
                "hash": hash,
            }));
        }
        Ok(json!({
            "root": root_pub.text(),
            "root_id": root_pub.id(),
            "status": status,
            "nodes": nodes,
        }))
    }
}
