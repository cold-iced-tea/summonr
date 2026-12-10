//! Single `principals` store, chain-walk effective scope computation,
//! subtree visibility queries, `scope_show` / `scope_set`, and `owner_key_init`.

use super::*;
use crate::core::org::OrgMode;
use crate::core::Core;
use crate::keys::{self, PublicKey};
use crate::requests::decode_raw;
use crate::scope::{LocalScope, Scope};
use crate::util::{new_id, now_ms};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub(crate) const PRINCIPALS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS principals (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('owner', 'agent', 'operator', 'familiar', 'pact')),
  parent TEXT,
  key TEXT,
  key_id TEXT UNIQUE,
  scope_json TEXT NOT NULL,
  local_scope_json TEXT NOT NULL,
  template TEXT,
  charter_name TEXT,
  custody TEXT,
  created INTEGER NOT NULL,
  expires INTEGER,
  revoked INTEGER
);
CREATE INDEX IF NOT EXISTS idx_principals_parent ON principals(parent);
CREATE INDEX IF NOT EXISTS idx_principals_kind ON principals(kind);
";

#[derive(Clone, Debug)]
pub(crate) struct PrincipalRow {
    pub id: String,
    pub kind: String,
    pub parent: Option<String>,
    pub key: Option<String>,
    pub key_id: Option<String>,
    pub scope: Scope,
    pub local_scope: LocalScope,
    pub template: Option<String>,
    pub charter_name: Option<String>,
    pub custody: Option<String>,
    pub created: i64,
    pub expires: Option<i64>,
    pub revoked: Option<i64>,
}

/// Resolved effective authority for a live principal after walking its chain
/// to `owner` and meeting `scope` and `local_scope` at every hop.
#[derive(Clone, Debug)]
pub(crate) struct EffectivePrincipal {
    pub row: PrincipalRow,
    pub scope: Scope,
    pub local_scope: LocalScope,
    /// Self-first chain of `(short_name, scope)` up to (excluding) `owner` so
    /// scope denials can name the exact limiting ancestor.
    pub chain: Vec<(String, Scope)>,
    /// Earliest non-null `expires` along the chain (cache validity upper bound).
    pub earliest_expires: Option<i64>,
    /// True if this principal itself is backed by a signed org charter.
    pub is_chartered: bool,
    /// True if org mode was `Active` when this entry was computed.
    pub org_active: bool,
}

impl EffectivePrincipal {
    pub(crate) fn limiting_for_rpc(&self, method: &str) -> &str {
        self.chain
            .iter()
            .find(|(_, s)| !s.allows_rpc(method))
            .map(|(n, _)| n.as_str())
            .unwrap_or_else(|| short_principal_name(&self.row.id))
    }

    pub(crate) fn limiting_for_ritual(&self, ritual: &str) -> &str {
        self.chain
            .iter()
            .find(|(_, s)| !s.allows_ritual(ritual))
            .map(|(n, _)| n.as_str())
            .unwrap_or_else(|| short_principal_name(&self.row.id))
    }

    pub(crate) fn limiting_for_grant(&self, ritual: &str, need: &Grant) -> &str {
        self.chain
            .iter()
            .find(|(_, s)| !s.allows_grant(ritual, need))
            .map(|(n, _)| n.as_str())
            .unwrap_or_else(|| short_principal_name(&self.row.id))
    }
}

#[derive(Default)]
pub(crate) struct PrincipalCache {
    last_db_changes: i64,
    epoch: u64,
    entries: HashMap<PrincipalId, EffectivePrincipal>,
}

fn db_total_changes(db: &Connection) -> i64 {
    // SAFETY: `db.handle()` is valid for the duration of the borrowed `&Connection`.
    unsafe { rusqlite::ffi::sqlite3_total_changes64(db.handle()) }
}

fn decode_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PrincipalRow> {
    let scope_raw: String = r.get(5)?;
    let local_raw: String = r.get(6)?;
    let scope: Scope = serde_json::from_str(&scope_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let local_scope: LocalScope = serde_json::from_str(&local_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(PrincipalRow {
        id: r.get(0)?,
        kind: r.get(1)?,
        parent: r.get(2)?,
        key: r.get(3)?,
        key_id: r.get(4)?,
        scope,
        local_scope,
        template: r.get(7)?,
        charter_name: r.get(8)?,
        custody: r.get(9)?,
        created: r.get(10)?,
        expires: r.get(11)?,
        revoked: r.get(12)?,
    })
}

pub(crate) fn principal_exists(db: &Connection, id: &str) -> Result<bool, RpcErr> {
    let n: i64 = db.query_row(
        "SELECT COUNT(*) FROM principals WHERE id=?1",
        params![id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

pub(crate) struct LocalPrincipalSpec<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    pub key_dir: PathBuf,
    pub parent: String,
    pub scope: Scope,
    pub local_scope: LocalScope,
    pub template: Option<String>,
    pub custody: Option<String>,
    pub audit_action: &'a str,
    pub exists_err: String,
    pub key_file_exists_err: String,
}

pub(crate) fn principal_row_in(
    db: &Connection,
    id: &str,
) -> Result<Option<PrincipalRow>, RpcErr> {
    Ok(db
        .query_row(
            "SELECT id, kind, parent, key, key_id, scope_json, local_scope_json,
                    template, charter_name, custody, created, expires, revoked
             FROM principals WHERE id=?1",
            params![id],
            decode_row,
        )
        .optional()?)
}

pub(crate) fn principal_upsert_in(tx: &Transaction<'_>, row: &PrincipalRow) -> Result<(), RpcErr> {
    let scope_json = serde_json::to_string(&row.scope)
        .map_err(|e| RpcErr::storage(e.to_string()))?;
    let local_scope_json = serde_json::to_string(&row.local_scope)
        .map_err(|e| RpcErr::storage(e.to_string()))?;
    tx.execute(
        "INSERT INTO principals (
            id, kind, parent, key, key_id, scope_json, local_scope_json,
            template, charter_name, custody, created, expires, revoked
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(id) DO UPDATE SET
            kind = excluded.kind,
            parent = excluded.parent,
            key = excluded.key,
            key_id = excluded.key_id,
            scope_json = excluded.scope_json,
            local_scope_json = excluded.local_scope_json,
            template = excluded.template,
            charter_name = excluded.charter_name,
            custody = excluded.custody,
            expires = excluded.expires,
            revoked = excluded.revoked",
        params![
            row.id,
            row.kind,
            row.parent,
            row.key,
            row.key_id,
            scope_json,
            local_scope_json,
            row.template,
            row.charter_name,
            row.custody,
            row.created,
            row.expires,
            row.revoked,
        ],
    )?;
    Ok(())
}

/// Check if `key_id` is already used by any principal (other than `exclude_id`),
/// ward, or counterparty. Returns a human-readable conflict description.
pub(crate) fn key_conflict_in(
    db: &Connection,
    key_id: &str,
    exclude_principal_id: Option<&str>,
) -> Result<Option<&'static str>, RpcErr> {
    let other_principal: Option<String> = match exclude_principal_id {
        Some(ex) => db
            .query_row(
                "SELECT kind FROM principals WHERE key_id=?1 AND id!=?2 LIMIT 1",
                params![key_id, ex],
                |r| r.get(0),
            )
            .optional()?,
        None => db
            .query_row(
                "SELECT kind FROM principals WHERE key_id=?1 LIMIT 1",
                params![key_id],
                |r| r.get(0),
            )
            .optional()?,
    };
    if let Some(kind) = other_principal {
        return Ok(Some(match kind.as_str() {
            "owner" => "that key is already registered as the owner key",
            "operator" => "that key is already registered as an operator",
            "familiar" => "that key is already registered as a familiar",
            _ => "that key is already registered to another principal",
        }));
    }
    let ward: i64 = db.query_row(
        "SELECT COUNT(*) FROM wards WHERE key_id=?1",
        params![key_id],
        |r| r.get(0),
    )?;
    if ward > 0 {
        return Ok(Some(
            "that key is a ward here; one key cannot be both a ward and a principal",
        ));
    }
    let cp: i64 = db.query_row(
        "SELECT COUNT(*) FROM counterparties WHERE key_id=?1",
        params![key_id],
        |r| r.get(0),
    )?;
    if cp > 0 {
        return Ok(Some(
            "that key is a pact counterparty here; one key cannot be both a counterparty and a principal",
        ));
    }
    Ok(None)
}

fn short_principal_name(id: &str) -> &str {
    id.strip_prefix("operator:")
        .or_else(|| id.strip_prefix("familiar:"))
        .or_else(|| id.strip_prefix("pact:"))
        .unwrap_or(id)
}

fn inactive_msg(who: &PrincipalId) -> String {
    match who {
        PrincipalId::Owner => "owner is not active".into(),
        PrincipalId::Agent => "agent is not active".into(),
        PrincipalId::Operator(n) => format!("operator `{n}` is not active"),
        PrincipalId::Familiar(n) => format!("familiar `{n}` is not active"),
        PrincipalId::Pact(n) => format!("callee pact `{n}` is not active"),
    }
}

/// Walk `who`'s ancestor chain to `owner` inside `db`, verifying liveness and
/// expiry at every hop and meeting `scope` and `local_scope`.
pub(crate) fn effective_principal_in(
    db: &Connection,
    who: &PrincipalId,
    now: i64,
    org_active: bool,
) -> Result<EffectivePrincipal, RpcErr> {
    let target_id = who.to_string();
    let Some(self_row) = principal_row_in(db, &target_id)? else {
        return Err(deny(inactive_msg(who)));
    };
    let mut cur = self_row.clone();
    let mut eff_scope = Scope::all();
    let mut eff_local = LocalScope::all();
    let mut chain: Vec<(String, Scope)> = Vec::new();
    let mut earliest_expires: Option<i64> = None;
    let mut seen: HashSet<String> = HashSet::new();

    for hop in 0..64 {
        if !seen.insert(cur.id.clone()) {
            return Err(deny(format!(
                "cycle detected in principal chain at `{}`",
                cur.id
            )));
        }
        if cur.revoked.is_some() {
            if hop == 0 {
                return Err(deny(inactive_msg(who)));
            }
            return Err(deny(format!(
                "outside your scope: limited by {}",
                short_principal_name(&cur.id)
            )));
        }
        if let Some(exp) = cur.expires {
            if exp <= now {
                if hop == 0 {
                    return Err(deny(format!(
                        "{} has expired (limited by {})",
                        inactive_msg(who),
                        short_principal_name(&cur.id)
                    )));
                }
                return Err(deny(format!(
                    "outside your scope: limited by {} (charter expired)",
                    short_principal_name(&cur.id)
                )));
            }
            earliest_expires = Some(match earliest_expires {
                Some(prev) => prev.min(exp),
                None => exp,
            });
        }
        if org_active
            && matches!(cur.kind.as_str(), "operator" | "familiar")
            && cur.charter_name.is_none()
        {
            return Err(deny(format!(
                "outside your scope: limited by {} (not chartered)",
                short_principal_name(&cur.id)
            )));
        }
        eff_scope = eff_scope.meet(&cur.scope);
        eff_local = eff_local.meet(&cur.local_scope);
        if cur.id != "owner" {
            chain.push((short_principal_name(&cur.id).to_string(), cur.scope.clone()));
        }

        if cur.id == "owner" {
            let is_chartered = self_row.charter_name.is_some();
            return Ok(EffectivePrincipal {
                row: self_row,
                scope: eff_scope,
                local_scope: eff_local,
                chain,
                earliest_expires,
                is_chartered,
                org_active,
            });
        }
        let Some(ref parent_id) = cur.parent else {
            return Err(deny(format!(
                "outside your scope: `{}` has no parent principal",
                cur.id
            )));
        };
        let Some(parent_row) = principal_row_in(db, parent_id)? else {
            return Err(deny(format!(
                "outside your scope: limited by {}",
                short_principal_name(parent_id)
            )));
        };
        cur = parent_row;
    }
    Err(deny("principal chain exceeded maximum depth"))
}

/// Collect `root` and every descendant principal reachable via `principals.parent`
/// (and live callee/agreed `pacts.agreed_by` for pacts that may not have a live
/// principal row yet, e.g. ended/historical pacts owned by the subtree).
pub(crate) fn effective_subtree_in(db: &Connection, root: &PrincipalId) -> HashSet<PrincipalId> {
    let mut visible: HashSet<PrincipalId> = HashSet::from([root.clone()]);
    let edges: Vec<(String, String)> = db
        .prepare("SELECT id, parent FROM principals WHERE parent IS NOT NULL")
        .and_then(|mut st| {
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default();
    let mut changed = true;
    while changed {
        changed = false;
        for (child_raw, parent_raw) in &edges {
            if let (Some(child), Some(parent)) =
                (PrincipalId::parse(child_raw), PrincipalId::parse(parent_raw))
            {
                if visible.contains(&parent) && visible.insert(child) {
                    changed = true;
                }
            }
        }
    }
    // Also include historical/ended pacts agreed by anyone in the subtree.
    let pact_edges: Vec<(String, String)> = db
        .prepare("SELECT name, agreed_by FROM pacts WHERE agreed_by IS NOT NULL")
        .and_then(|mut st| {
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default();
    for (pact_name, agreed_by) in pact_edges {
        if let Some(agreer) = PrincipalId::parse(&agreed_by) {
            if visible.contains(&agreer) {
                visible.insert(PrincipalId::Pact(pact_name));
            }
        }
    }
    visible
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeShowReq {
    principal: String,
    #[serde(default)]
    effective: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeSetReq {
    principal: String,
    #[serde(default)]
    scope: Option<Scope>,
    #[serde(default)]
    local_scope: Option<LocalScope>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerKeyInitReq {
    key: String,
}

impl Core {
    /// Bump the principal cache epoch and drop cached effective scopes.
    pub(crate) fn invalidate_principal_cache(&self) {
        let mut cache = self.principal_cache.lock().unwrap();
        cache.epoch = cache.epoch.wrapping_add(1);
        cache.entries.clear();
    }

    /// Return the live, chain-met `EffectivePrincipal` for `who`, backed by
    /// `self.principal_cache` (auto-invalidated on any SQLite write or expiry).
    pub(crate) fn effective_principal(
        &self,
        who: &PrincipalId,
    ) -> Result<EffectivePrincipal, RpcErr> {
        let now = now_ms();
        let db = self.db.lock().unwrap();
        let changes = db_total_changes(&db);
        {
            let mut cache = self.principal_cache.lock().unwrap();
            if cache.last_db_changes != changes {
                cache.entries.clear();
                cache.last_db_changes = changes;
            } else if let Some(hit) = cache.entries.get(who) {
                if hit.earliest_expires.is_none_or(|exp| now < exp) {
                    return Ok(hit.clone());
                }
            }
        }
        let org_active = match Self::org_mode_in(&db) {
            Ok(OrgMode::Active) => true,
            Ok(OrgMode::Off | OrgMode::Initialized) => false,
            Err(e) => return Err(deny(format!("org state unavailable: {e}"))),
        };
        let eff = effective_principal_in(&db, who, now, org_active)?;
        let mut cache = self.principal_cache.lock().unwrap();
        if cache.last_db_changes == changes {
            cache.entries.insert(who.clone(), eff.clone());
        }
        Ok(eff)
    }

    pub(crate) fn principal_row(&self, who: &PrincipalId) -> Result<Option<PrincipalRow>, RpcErr> {
        let db = self.db.lock().unwrap();
        principal_row_in(&db, &who.to_string())
    }

    pub(crate) fn principal_is_live(&self, who: &PrincipalId) -> bool {
        let now = now_ms();
        let db = self.db.lock().unwrap();
        let Ok(Some(row)) = principal_row_in(&db, &who.to_string()) else {
            return false;
        };
        row.revoked.is_none() && row.expires.is_none_or(|e| now < e)
    }

    pub(crate) fn owner_has_key(&self) -> Result<bool, RpcErr> {
        let db = self.db.lock().unwrap();
        let has: bool = db
            .query_row(
                "SELECT key_id IS NOT NULL FROM principals WHERE id='owner'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false);
        Ok(has)
    }

    pub(crate) fn owner_by_key(&self, key_id: &str) -> Option<PublicKey> {
        let now = now_ms();
        let key_s: String = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT key FROM principals
                 WHERE id='owner' AND key_id=?1 AND revoked IS NULL
                   AND (expires IS NULL OR expires > ?2)",
                params![key_id, now],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()?;
        PublicKey::parse(&key_s).ok()
    }

    pub(crate) fn operator_by_key(
        &self,
        key_id: &str,
    ) -> Option<(String, Option<String>, PublicKey)> {
        let now = now_ms();
        let row: Option<(String, Option<String>, String)> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT id, template, key FROM principals
                 WHERE kind='operator' AND key_id=?1 AND revoked IS NULL
                   AND (expires IS NULL OR expires > ?2)",
                params![key_id, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (id, template, key_s) = row?;
        let name = id.strip_prefix("operator:")?.to_string();
        let pk = PublicKey::parse(&key_s).ok()?;
        Some((name, template, pk))
    }

    pub(crate) fn familiar_by_key(&self, key_id: &str) -> Option<(String, PublicKey)> {
        let now = now_ms();
        let row: Option<(String, String)> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT id, key FROM principals
                 WHERE kind='familiar' AND key_id=?1 AND revoked IS NULL
                   AND (expires IS NULL OR expires > ?2)",
                params![key_id, now],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (id, key_s) = row?;
        let name = id.strip_prefix("familiar:")?.to_string();
        let pk = PublicKey::parse(&key_s).ok()?;
        Some((name, pk))
    }

    pub(crate) fn operator_template_by_name(&self, name: &str) -> Option<String> {
        let id = format!("operator:{name}");
        self.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT template FROM principals WHERE id=?1 AND kind='operator'",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten()
    }

    /// RPC `scope_show`: inspect a principal's stored or effective scope.
    pub(crate) fn scope_show(&self, p: Value) -> Result<Value, RpcErr> {
        let req: ScopeShowReq = decode_raw(p)?;
        let pid = PrincipalId::parse(&req.principal).ok_or_else(|| {
            RpcErr::invalid(format!(
                "invalid principal `{}`; use owner, agent, operator:NAME, familiar:NAME, or pact:NAME",
                req.principal
            ))
        })?;
        let who = require_principal()?;
        if !self.visible_to(&who, &pid) {
            return Err(RpcErr::not_found(format!("no principal `{pid}`")));
        }
        let Some(row) = self.principal_row(&pid)? else {
            return Err(RpcErr::not_found(format!("no principal `{pid}`")));
        };
        if req.effective {
            let eff = self.effective_principal(&pid)?;
            Ok(json!({
                "principal": row.id,
                "kind": row.kind,
                "parent": row.parent,
                "template": row.template,
                "charter": row.charter_name,
                "effective": true,
                "scope": eff.scope,
                "local_scope": eff.local_scope,
                "expires": eff.earliest_expires,
                "revoked": row.revoked,
            }))
        } else {
            Ok(json!({
                "principal": row.id,
                "kind": row.kind,
                "parent": row.parent,
                "template": row.template,
                "charter": row.charter_name,
                "effective": false,
                "scope": row.scope,
                "local_scope": row.local_scope,
                "expires": row.expires,
                "revoked": row.revoked,
            }))
        }
    }

    /// True if a `scope_set` request would widen the target's scope or local
    /// scope (used by `presence.rs` `RpcGate::Conditional`).
    pub(crate) fn scope_set_is_widening(&self, params: &Value) -> bool {
        let Ok(req) = serde_json::from_value::<ScopeSetReq>(params.clone()) else {
            return true;
        };
        let Some(pid) = PrincipalId::parse(&req.principal) else {
            return true;
        };
        let Ok(Some(row)) = self.principal_row(&pid) else {
            return true;
        };
        if let Some(ref new_scope) = req.scope {
            if row.scope.contains(new_scope).is_err() {
                return true;
            }
        }
        if let Some(ref new_local) = req.local_scope {
            if row.local_scope.contains(new_local).is_err() {
                return true;
            }
        }
        false
    }

    /// RPC `scope_set`: update a principal's scope and/or local scope.
    ///
    /// Rules (Settled #5 & Threats):
    /// - Target `owner` cannot be edited.
    /// - Target must exist and be active (not revoked).
    /// - If target is chartered (`charter_name.is_some()`), modifying signed
    ///   fields (`scope`: `rituals`, `grants`, `rpc`) is REFUSED; those change
    ///   only through a new signed charter (`org admit`).
    /// - Local fields (`local_scope`: `pacts`, `providers`, `paths`, `op_effect`)
    ///   may only be modified by `owner`.
    /// - Resulting `scope` and `local_scope` must be contained within the
    ///   parent's current effective scope and local scope (and the caller's
    ///   own effective scope if caller is not `owner`).
    pub(crate) fn scope_set(&self, p: Value) -> Result<Value, RpcErr> {
        let req: ScopeSetReq = decode_raw(p)?;
        if req.scope.is_none() && req.local_scope.is_none() {
            return Err(RpcErr::invalid(
                "scope_set requires `scope`, `local_scope`, or both",
            ));
        }
        let pid = PrincipalId::parse(&req.principal).ok_or_else(|| {
            RpcErr::invalid(format!("invalid principal `{}`", req.principal))
        })?;
        if matches!(pid, PrincipalId::Owner | PrincipalId::Pact(_)) {
            return Err(RpcErr::invalid(format!(
                "cannot modify scope of `{pid}` directly"
            )));
        }
        let caller = require_principal()?;
        let row = self
            .principal_row(&pid)?
            .ok_or_else(|| RpcErr::not_found(format!("no principal `{pid}`")))?;
        if row.revoked.is_some() {
            return Err(RpcErr::conflict(format!("principal `{pid}` is revoked")));
        }

        // Signed charter protection (Settled #5).
        if row.charter_name.is_some() {
            if let Some(ref requested_scope) = req.scope {
                if requested_scope != &row.scope {
                    return Err(deny(format!(
                        "principal `{pid}` is backed by a signed charter; signed fields (`rituals`, `grants`, `rpc`) change only through `org admit`"
                    )));
                }
            }
        }

        // Local fields (`pacts`, `providers`, `paths`, `op_effect`) are owner-only in v1 (Settled #5).
        if let Some(ref requested_local) = req.local_scope {
            if requested_local != &row.local_scope && !matches!(caller, PrincipalId::Owner) {
                return Err(deny(
                    "local scope fields (`pacts`, `providers`, `paths`) may only be modified by the owner",
                ));
            }
        }

        let new_scope = req.scope.unwrap_or_else(|| row.scope.clone());
        let new_local = req.local_scope.unwrap_or_else(|| row.local_scope.clone());

        // Check containment against parent's current effective scope.
        let parent_id = row
            .parent
            .as_deref()
            .and_then(PrincipalId::parse)
            .unwrap_or(PrincipalId::Owner);
        let parent_eff = self.effective_principal(&parent_id)?;
        parent_eff
            .scope
            .contains(&new_scope)
            .map_err(|e| RpcErr::invalid(format!("scope wider than parent `{parent_id}`: {e}")))?;
        parent_eff.local_scope.contains(&new_local).map_err(|e| {
            RpcErr::invalid(format!("local scope wider than parent `{parent_id}`: {e}"))
        })?;

        // A non-owner caller cannot grant scope wider than its own effective scope.
        if !matches!(caller, PrincipalId::Owner) {
            let caller_eff = self.effective_principal(&caller)?;
            caller_eff
                .scope
                .contains(&new_scope)
                .map_err(|e| deny(format!("cannot grant scope wider than your own: {e}")))?;
        }

        let mut updated = row;
        updated.scope = new_scope.clone();
        updated.local_scope = new_local.clone();

        self.db.tx(|tx| {
            principal_upsert_in(tx, &updated)?;
            self.audit_mutation(
                tx,
                "scope.set",
                &updated.id,
                json!({"scope": updated.scope, "local_scope": updated.local_scope}),
            )?;
            Ok(())
        })?;
        self.invalidate_principal_cache();
        Ok(json!({
            "principal": updated.id,
            "scope": updated.scope,
            "local_scope": updated.local_scope,
        }))
    }

    /// RPC `owner_key_init`: bind a public key to the `owner` principal for
    /// `core.owner_channel: key` deployments (Settled #1).
    pub(crate) fn owner_key_init(&self, p: Value) -> Result<Value, RpcErr> {
        let req: OwnerKeyInitReq = decode_raw(p)?;
        let pk = PublicKey::parse(&req.key).map_err(RpcErr::invalid)?;
        self.db.tx(|tx| {
            let Some(mut owner_row) = principal_row_in(tx, "owner")? else {
                return Err(RpcErr::storage("owner principal row missing"));
            };
            if owner_row.key_id.is_some() {
                return Err(RpcErr::conflict(
                    "owner key is already initialized; refusing to overwrite",
                ));
            }
            if let Some(reason) = key_conflict_in(tx, &pk.id(), Some("owner"))? {
                return Err(RpcErr::conflict(reason));
            }
            owner_row.key = Some(pk.text());
            owner_row.key_id = Some(pk.id());
            principal_upsert_in(tx, &owner_row)?;
            self.audit_mutation(tx, "owner.key_init", "owner", json!({"id": pk.id()}))?;
            Ok(())
        })?;
        self.invalidate_principal_cache();
        Ok(json!({
            "principal": "owner",
            "key": pk.text(),
            "id": pk.id(),
        }))
    }

    /// Generate a fresh Ed25519 keypair, stage it at `0o600` as `.{name}.key.{tmp}`,
    /// atomically register the principal + audit row alongside `hard_link` to
    /// `{key_dir}/{name}.key` (cleaning up on failure), and invalidate the
    /// principal cache.
    pub(crate) fn create_local_principal_with_key(
        &self,
        spec: LocalPrincipalSpec<'_>,
        audit_detail: impl FnOnce(&PublicKey) -> Value,
    ) -> Result<(PublicKey, PathBuf), RpcErr> {
        let LocalPrincipalSpec {
            kind,
            name,
            key_dir,
            parent,
            scope,
            local_scope,
            template,
            custody,
            audit_action,
            exists_err,
            key_file_exists_err,
        } = spec;
        let id = format!("{kind}:{name}");
        let key_file = key_dir.join(format!("{name}.key"));
        {
            let db = self.db.lock().unwrap();
            if principal_exists(&db, &id)? {
                return Err(RpcErr::conflict(exists_err));
            }
        }
        if key_file.exists() {
            return Err(RpcErr::conflict(key_file_exists_err));
        }
        let signing_key = keys::generate();
        let staged_key = key_dir.join(format!(".{name}.key.{}", new_id("tmp")));
        keys::save_new(&staged_key, &signing_key).map_err(RpcErr::storage)?;
        let public = signing_key.public();
        let detail = audit_detail(&public);
        let mut linked = false;
        let registered = self.db.tx(|tx| {
            if let Some(reason) = key_conflict_in(tx, &public.id(), None)? {
                return Err(RpcErr::conflict(reason));
            }
            if principal_exists(tx, &id)? {
                return Err(RpcErr::conflict(exists_err));
            }
            principal_upsert_in(
                tx,
                &PrincipalRow {
                    id,
                    kind: kind.into(),
                    parent: Some(parent),
                    key: Some(public.text()),
                    key_id: Some(public.id()),
                    scope,
                    local_scope,
                    template,
                    charter_name: None,
                    custody,
                    created: now_ms(),
                    expires: None,
                    revoked: None,
                },
            )?;
            self.audit_mutation(tx, audit_action, name, detail)?;
            std::fs::hard_link(&staged_key, &key_file).map_err(|e| {
                RpcErr::storage(format!("cannot place key file {}: {e}", key_file.display()))
            })?;
            linked = true;
            Ok(())
        });
        if registered.is_err() && linked {
            let _ = std::fs::remove_file(&key_file);
        }
        let _ = std::fs::remove_file(&staged_key);
        registered?;
        self.invalidate_principal_cache();
        Ok((public, key_file))
    }

    /// Revoke an active principal of `kind` named `name`, record `audit_action`,
    /// and invalidate the principal cache. If no active row matches, `not_found`
    /// builds the caller-specific error using the active transaction connection.
    pub(crate) fn revoke_principal(
        &self,
        kind: &str,
        name: &str,
        audit_action: &str,
        not_found: impl FnOnce(&Connection) -> RpcErr,
    ) -> Result<Value, RpcErr> {
        let id = format!("{kind}:{name}");
        self.db.tx(|tx| {
            let n = tx.execute(
                "UPDATE principals SET revoked=?2 WHERE id=?1 AND kind=?3 AND revoked IS NULL",
                params![id, now_ms(), kind],
            )?;
            if n == 0 {
                return Err(not_found(tx));
            }
            self.audit_mutation(tx, audit_action, name, json!({"revoked": true}))?;
            Ok(())
        })?;
        self.invalidate_principal_cache();
        Ok(json!({"name": name, "revoked": true}))
    }
}
