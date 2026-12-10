//! Cantrips: owner-promoted, tightly bounded standing fixes that a named
//! familiar can apply autonomously within a rolling rate limit and mana cap.
//!
//! Every cantrip is pinned to an exact `(ritual, version, hash)` and a single
//! named familiar. Promoting a cantrip is owner-only and presence-gated.

use super::*;
use crate::ritual::Mana;

const MAX_CANTRIP_USES: u64 = 1_000;
const MIN_WINDOW_MS: u64 = 60_000; // 1m
const MAX_WINDOW_MS: u64 = 30 * 24 * 60 * 60 * 1_000; // 30d

fn default_cantrip_mana() -> Mana {
    Mana {
        requests: Some(0),
        tool_calls: Some(8),
        time: Some("30s".into()),
        ..Default::default()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PromoteReq {
    name: String,
    ritual: String,
    familiar: String,
    #[serde(default = "default_max_uses")]
    max_uses: u64,
    #[serde(default = "default_every")]
    every: String,
    #[serde(default)]
    max_mana: Option<Mana>,
    #[serde(default)]
    from_petition: Option<String>,
}

fn default_max_uses() -> u64 {
    3
}

fn default_every() -> String {
    "24h".into()
}

fn valid_cantrip_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl requests::Validate for PromoteReq {
    fn validate(&self) -> Result<(), String> {
        if !valid_cantrip_name(&self.name) {
            return Err("cantrip name must be 1..=64 ASCII alphanumeric, `-`, or `_` chars".into());
        }
        if self.ritual.trim().is_empty() || self.ritual.len() > 128 {
            return Err("ritual name must be nonempty and at most 128 bytes".into());
        }
        if self.familiar.trim().is_empty() || self.familiar.len() > 128 {
            return Err("familiar name must be nonempty and at most 128 bytes".into());
        }
        if self.max_uses == 0 || self.max_uses > MAX_CANTRIP_USES {
            return Err(format!("max_uses must be between 1 and {MAX_CANTRIP_USES}"));
        }
        let window_ms = crate::util::parse_duration(&self.every)
            .map_err(|e| format!("every: {e}"))?;
        if !(MIN_WINDOW_MS..=MAX_WINDOW_MS).contains(&window_ms) {
            return Err("every window must be between 1m and 30d".into());
        }
        if let Some(m) = &self.max_mana {
            m.time_ms()?;
            m.cost_microusd()?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameReq {
    name: String,
}

impl requests::Validate for NameReq {
    fn validate(&self) -> Result<(), String> {
        if !valid_cantrip_name(&self.name) {
            return Err("cantrip name must be 1..=64 ASCII alphanumeric, `-`, or `_` chars".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CastReq {
    name: String,
    #[serde(default)]
    args: Map<String, Value>,
    #[serde(default)]
    idempotency_key: Option<String>,
}

impl requests::Validate for CastReq {
    fn validate(&self) -> Result<(), String> {
        if !valid_cantrip_name(&self.name) {
            return Err("cantrip name must be 1..=64 ASCII alphanumeric, `-`, or `_` chars".into());
        }
        if let Some(k) = &self.idempotency_key {
            if k.is_empty() || k.len() > 200 {
                return Err("idempotency_key must be 1..=200 bytes".into());
            }
        }
        Ok(())
    }
}

struct CantripRow {
    name: String,
    ritual: String,
    ritual_version: u32,
    ritual_hash: String,
    familiar: String,
    max_uses: u64,
    window_ms: u64,
    max_mana: Mana,
    promoted_from_petition: Option<String>,
    created: i64,
    revoked: Option<i64>,
}

fn load_cantrip_in(tx: &Connection, name: &str) -> Result<Option<CantripRow>, RpcErr> {
    tx.query_row(
        "SELECT name, ritual, ritual_version, ritual_hash, familiar, max_uses, window_ms,
                max_mana_json, promoted_from_petition, created, revoked
         FROM cantrips WHERE name=?1",
        [name],
        |r| {
            let mana_raw: String = r.get(7)?;
            let max_mana: Mana = serde_json::from_str(&mana_raw).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    7,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            Ok(CantripRow {
                name: r.get(0)?,
                ritual: r.get(1)?,
                ritual_version: r.get(2)?,
                ritual_hash: r.get(3)?,
                familiar: r.get(4)?,
                max_uses: r.get::<_, i64>(5)?.max(0) as u64,
                window_ms: r.get::<_, i64>(6)?.max(0) as u64,
                max_mana,
                promoted_from_petition: r.get(8)?,
                created: r.get(9)?,
                revoked: r.get(10)?,
            })
        },
    )
    .optional()
    .map_err(storage_error)
}

fn window_uses_in(tx: &Connection, cantrip: &str, since_ms: i64) -> Result<u64, RpcErr> {
    let n: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM cantrip_uses WHERE cantrip=?1 AND used_at > ?2",
            params![cantrip, since_ms],
            |r| r.get(0),
        )
        .map_err(storage_error)?;
    Ok(n.max(0) as u64)
}

impl Core {
    /// Promote an existing saved ritual to a bounded standing cantrip for a
    /// named familiar. Owner-only and presence-gated.
    pub(super) fn cantrip_promote(&self, params: Value) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let req: PromoteReq = decode(params)?;
        let who = principal::require_principal()?;
        if who != principal::PrincipalId::Owner {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "promoting a standing cantrip requires the owner",
            ));
        }
        self.authorize(&who, &principal::Act::Save { ritual: &req.ritual })?;

        let window_ms = crate::util::parse_duration(&req.every).map_err(RpcErr::invalid)?;
        let max_mana = req.max_mana.unwrap_or_else(default_cantrip_mana);
        let max_mana_json = serde_json::to_string(&max_mana)
            .map_err(|e| RpcErr::storage(format!("serialize cantrip mana: {e}")))?;

        self.db.tx_immediate(|tx| {
            let Some((version, hash, _)) = Store::ritual_in(tx, &req.ritual, None)? else {
                return Err(RpcErr::not_found(format!(
                    "no ritual `{}` in the grimoire",
                    req.ritual
                )));
            };
            // Verify familiar exists and is not revoked.
            let fam_pid = format!("familiar:{}", req.familiar);
            let fam_revoked: Option<Option<i64>> = tx
                .query_row(
                    "SELECT revoked FROM principals WHERE id=?1 AND kind='familiar'",
                    [&fam_pid],
                    |r| r.get(0),
                )
                .optional()
                .map_err(storage_error)?;
            match fam_revoked {
                None => {
                    return Err(RpcErr::not_found(format!(
                        "no familiar `{}`",
                        req.familiar
                    )));
                }
                Some(Some(_)) => {
                    return Err(RpcErr::conflict(format!(
                        "familiar `{}` is revoked",
                        req.familiar
                    )));
                }
                Some(None) => {}
            }
            if let Some(pid) = &req.from_petition {
                let row: Option<(String, String)> = tx
                    .query_row(
                        "SELECT ritual, status FROM petitions WHERE id=?1",
                        [pid],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(storage_error)?;
                match row {
                    None => {
                        return Err(RpcErr::not_found(format!("no petition `{pid}`")));
                    }
                    Some((p_ritual, p_status)) => {
                        if p_ritual != req.ritual {
                            return Err(RpcErr::conflict(format!(
                                "petition `{pid}` belongs to ritual `{p_ritual}`, not `{}`",
                                req.ritual
                            )));
                        }
                        if p_status != "permitted" {
                            return Err(RpcErr::conflict(format!(
                                "petition `{pid}` has status `{p_status}`; only permitted petitions can be promoted"
                            )));
                        }
                    }
                }
            }

            if let Some(existing) = load_cantrip_in(tx, &req.name)? {
                if existing.revoked.is_none() {
                    return Err(RpcErr::conflict(format!(
                        "cantrip `{}` already exists; revoke it first before re-promoting",
                        req.name
                    )));
                }
            }

            let now = now_ms();
            tx.execute(
                "INSERT OR REPLACE INTO cantrips
                    (name, ritual, ritual_version, ritual_hash, familiar, max_uses, window_ms,
                     max_mana_json, promoted_from_petition, created, revoked)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL)",
                params![
                    req.name,
                    req.ritual,
                    version,
                    hash,
                    req.familiar,
                    req.max_uses as i64,
                    window_ms as i64,
                    max_mana_json,
                    req.from_petition,
                    now,
                ],
            )?;
            let out = json!({
                "name": req.name,
                "ritual": req.ritual,
                "version": version,
                "hash": hash,
                "familiar": req.familiar,
                "max_uses": req.max_uses,
                "window_ms": window_ms,
                "max_mana": max_mana,
                "promoted_from_petition": req.from_petition,
                "created": now,
                "active": true,
            });
            self.audit_mutation(tx, "cantrip.promote", &req.name, out.clone())?;
            Ok(out)
        })
    }

    pub(super) fn cantrip_revoke(&self, params: Value) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let NameReq { name } = decode(params)?;
        let who = principal::require_principal()?;
        if who != principal::PrincipalId::Owner {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "revoking a cantrip requires the owner",
            ));
        }
        self.db.tx_immediate(|tx| {
            let Some(row) = load_cantrip_in(tx, &name)? else {
                return Err(RpcErr::not_found(format!("no cantrip `{name}`")));
            };
            let revoked_at = row.revoked.unwrap_or_else(now_ms);
            if row.revoked.is_none() {
                tx.execute(
                    "UPDATE cantrips SET revoked=?2 WHERE name=?1",
                    params![name, revoked_at],
                )?;
                self.audit_mutation(
                    tx,
                    "cantrip.revoke",
                    &name,
                    json!({"name": name, "ritual": row.ritual, "familiar": row.familiar, "revoked": revoked_at}),
                )?;
            }
            Ok(json!({
                "name": name,
                "ritual": row.ritual,
                "familiar": row.familiar,
                "revoked": revoked_at,
                "active": false,
            }))
        })
    }

    pub(super) fn cantrip_list_as(
        &self,
        params: Value,
        familiar: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let _: requests::Empty = decode(params)?;
        let now = now_ms();
        let fam_filter = familiar.and_then(|c| c.strip_prefix("familiar:").or(Some(c)));
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare(
                "SELECT name, ritual, ritual_version, ritual_hash, familiar, max_uses, window_ms,
                        max_mana_json, promoted_from_petition, created, revoked
                 FROM cantrips
                 ORDER BY name",
            )
            .map_err(storage_error)?;
        let rows = st
            .query_map([], |r| {
                let mana_raw: String = r.get(7)?;
                let max_mana: Mana = serde_json::from_str(&mana_raw).unwrap_or_default();
                Ok(CantripRow {
                    name: r.get(0)?,
                    ritual: r.get(1)?,
                    ritual_version: r.get(2)?,
                    ritual_hash: r.get(3)?,
                    familiar: r.get(4)?,
                    max_uses: r.get::<_, i64>(5)?.max(0) as u64,
                    window_ms: r.get::<_, i64>(6)?.max(0) as u64,
                    max_mana,
                    promoted_from_petition: r.get(8)?,
                    created: r.get(9)?,
                    revoked: r.get(10)?,
                })
            })
            .map_err(storage_error)?;
        let mut out = Vec::new();
        for row in rows {
            let c = row.map_err(storage_error)?;
            if let Some(f) = fam_filter {
                if c.familiar != f || c.revoked.is_some() {
                    continue;
                }
            }
            let used = window_uses_in(&db, &c.name, now.saturating_sub(c.window_ms as i64))?;
            let remaining = c.max_uses.saturating_sub(used);
            out.push(json!({
                "name": c.name,
                "ritual": c.ritual,
                "version": c.ritual_version,
                "hash": c.ritual_hash,
                "familiar": c.familiar,
                "max_uses": c.max_uses,
                "used_in_window": used,
                "remaining_uses": remaining,
                "window_ms": c.window_ms,
                "max_mana": c.max_mana,
                "promoted_from_petition": c.promoted_from_petition,
                "created": c.created,
                "revoked": c.revoked,
                "active": c.revoked.is_none(),
            }));
        }
        Ok(Value::Array(out))
    }

    pub(super) fn cantrip_cast_as(
        self: &Arc<Self>,
        params: Value,
        familiar: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let CastReq {
            name,
            args,
            idempotency_key,
        } = decode(params)?;
        let who = principal::require_principal()?;
        let caller_fam = familiar.and_then(|c| c.strip_prefix("familiar:").or(Some(c)));

        let (cantrip, use_row_id, used_after) = self.db.tx_immediate(|tx| {
            let Some(c) = load_cantrip_in(tx, &name)? else {
                if let Some(fam) = familiar {
                    return Err(super::familiars::not_for_familiar(fam, "cantrip", &name));
                }
                return Err(RpcErr::not_found(format!("no cantrip `{name}`")));
            };
            if c.revoked.is_some() {
                if let Some(fam) = familiar {
                    return Err(super::familiars::not_for_familiar(fam, "cantrip", &name));
                }
                return Err(RpcErr::conflict(format!("cantrip `{name}` has been revoked")));
            }
            if let Some(f) = caller_fam {
                if c.familiar != f {
                    return Err(super::familiars::not_for_familiar(
                        familiar.unwrap_or(f),
                        "cantrip",
                        &name,
                    ));
                }
            }
            // Verify pinned ritual version and hash still exist unchanged.
            let Some((_, saved_hash, _)) = Store::ritual_in(tx, &c.ritual, Some(c.ritual_version))?
            else {
                return Err(RpcErr::conflict(format!(
                    "cantrip `{name}` pins `{}` v{}, which is no longer saved",
                    c.ritual, c.ritual_version
                )));
            };
            if saved_hash != c.ritual_hash {
                return Err(RpcErr::conflict(format!(
                    "cantrip `{name}` pinned hash no longer matches `{}` v{}",
                    c.ritual, c.ritual_version
                )));
            }
            let now = now_ms();
            let used = window_uses_in(tx, &name, now.saturating_sub(c.window_ms as i64))?;
            if used >= c.max_uses {
                return Err(RpcErr::conflict(format!(
                    "cantrip `{name}` exhausted its rolling budget ({used}/{} uses in window)",
                    c.max_uses
                )));
            }
            tx.execute(
                "INSERT INTO cantrip_uses (cantrip, summon, familiar, used_at) VALUES (?1, '', ?2, ?3)",
                params![name, c.familiar, now],
            )?;
            let row_id = tx.last_insert_rowid();
            Ok((c, row_id, used + 1))
        })?;

        // Authorize `Act::Run` for the pinned ritual through `Core::authorize`.
        if let Err(e) = self.authorize(&who, &principal::Act::Run { ritual: &cantrip.ritual }) {
            let _ = self
                .db
                .lock()
                .unwrap()
                .execute("DELETE FROM cantrip_uses WHERE id=?1", [use_row_id]);
            if let Some(fam) = familiar {
                return Err(super::familiars::not_for_familiar(
                    fam,
                    "ritual",
                    &cantrip.ritual,
                ));
            }
            return Err(e);
        }

        let mut inv_req = json!({
            "target": cantrip.ritual,
            "version": cantrip.ritual_version,
            "expected_hash": cantrip.ritual_hash,
            "args": args,
            "limits": cantrip.max_mana,
        });
        if let Some(fam) = familiar {
            inv_req["caller"] = json!(fam);
        }
        if let Some(ik) = idempotency_key {
            inv_req["idempotency_key"] = json!(ik);
        }

        let started = match self.invoke(inv_req) {
            Ok(v) => v,
            Err(e) => {
                // Roll back the reserved usage slot if invocation failed to start.
                let _ = self
                    .db
                    .lock()
                    .unwrap()
                    .execute("DELETE FROM cantrip_uses WHERE id=?1", [use_row_id]);
                return Err(e);
            }
        };

        let summon_id = started["summon"].as_str().unwrap_or("").to_string();
        let remaining = cantrip.max_uses.saturating_sub(used_after);
        self.db.tx(|tx| {
            tx.execute(
                "UPDATE cantrip_uses SET summon=?2 WHERE id=?1",
                params![use_row_id, summon_id],
            )?;
            self.audit_mutation(
                tx,
                "cantrip.cast",
                &cantrip.name,
                json!({
                    "cantrip": cantrip.name,
                    "summon": summon_id,
                    "ritual": cantrip.ritual,
                    "version": cantrip.ritual_version,
                    "hash": cantrip.ritual_hash,
                    "familiar": cantrip.familiar,
                    "used_in_window": used_after,
                    "max_uses": cantrip.max_uses,
                }),
            )
        })?;

        Ok(json!({
            "cantrip": cantrip.name,
            "summon": summon_id,
            "ritual": cantrip.ritual,
            "version": cantrip.ritual_version,
            "hash": cantrip.ritual_hash,
            "used_in_window": used_after,
            "remaining_uses": remaining,
            "max_uses": cantrip.max_uses,
            "warnings": started["warnings"],
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_home::Home;
    use super::*;

    fn inscribe_yaml(home: &Home, filename: &str, yaml: &str) {
        let p = home.root.join(filename);
        std::fs::write(&p, yaml).unwrap();
        home.inscribe(&p, false);
    }

    #[test]
    fn cantrip_promote_cast_rate_limit_and_revoke_lifecycle() {
        let home = Home::new("");
        inscribe_yaml(
            &home,
            "fix-line.yaml",
            r#"
ritual: fix-line
inputs: {text: string}
mana: {requests: 0, tool_calls: 4}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.text}"}
return:
  out: "${steps.t.output}"
"#,
        );
        home.call("familiar_new", json!({"name": "fixer"})).unwrap();
        home.call(
            "familiar_allow",
            json!({"name": "fixer", "rituals": ["fix-line"]}),
        )
        .unwrap();
        let fixer_key =
            crate::keys::load(&home.core.paths.config.join("familiars/fixer.key")).unwrap();

        home.call("familiar_new", json!({"name": "other"})).unwrap();
        let other_key =
            crate::keys::load(&home.core.paths.config.join("familiars/other.key")).unwrap();

        // Owner promotes a cantrip with max_uses: 2 per 1h.
        let promoted = home
            .call(
                "cantrip_promote",
                json!({
                    "name": "trim-fix",
                    "ritual": "fix-line",
                    "familiar": "fixer",
                    "max_uses": 2,
                    "every": "1h",
                }),
            )
            .unwrap();
        assert_eq!(promoted["active"], true);
        assert_eq!(promoted["version"], 1);

        // Fixer sees its cantrip; other familiar sees nothing and cannot cast it.
        let fixer_list = home
            .signed_call(&fixer_key, "cantrip_list", json!({}))
            .unwrap();
        assert_eq!(fixer_list.as_array().unwrap().len(), 1);
        assert_eq!(fixer_list[0]["remaining_uses"], 2);

        let other_list = home
            .signed_call(&other_key, "cantrip_list", json!({}))
            .unwrap();
        assert_eq!(other_list, json!([]));
        let denied = home
            .signed_call(&other_key, "cantrip_cast", json!({"name": "trim-fix"}))
            .unwrap_err();
        assert_eq!(denied.code, "not_found");

        // Fixer casts twice (within ceiling) and succeeds.
        for i in 1..=2 {
            let cast = home
                .signed_call(
                    &fixer_key,
                    "cantrip_cast",
                    json!({"name": "trim-fix", "args": {"text": "  ok  "}}),
                )
                .unwrap();
            assert_eq!(cast["used_in_window"], i);
            assert_eq!(cast["remaining_uses"], 2 - i);
            let done = home
                .signed_call(
                    &fixer_key,
                    "wait",
                    json!({"summon": cast["summon"], "timeout_ms": 10_000}),
                )
                .unwrap();
            assert_eq!(done["outcome"], "returned");
            assert_eq!(done["result"]["out"], "ok");
        }

        // Third cast within the rolling window is refused (exit 5).
        let exhausted = home
            .signed_call(
                &fixer_key,
                "cantrip_cast",
                json!({"name": "trim-fix", "args": {"text": "  again  "}}),
            )
            .unwrap_err();
        assert_eq!(exhausted.code, "state_conflict");
        assert_eq!(exhausted.exit, 5);

        // Revoking stops future casts and hides it from familiar list.
        let revoked = home
            .call("cantrip_revoke", json!({"name": "trim-fix"}))
            .unwrap();
        assert_eq!(revoked["active"], false);
        assert_eq!(
            home.signed_call(&fixer_key, "cantrip_list", json!({}))
                .unwrap(),
            json!([])
        );
        assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
    }
}
