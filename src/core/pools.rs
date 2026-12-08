//! Spending pools: standing cost budgets across runs, declared by the owner in
//! `config.yaml`. A root run draws from every pool of its kind that matches it;
//! its cost ceiling becomes the least of its own `mana.cost` and each pool's
//! remainder, and it reserves that ceiling until it ends. A pool only ever
//! lowers a ceiling.
//!
//! Shadow costs (for human petition reviews, step retries, and validation
//! failures) are reported on runs, draws, and `pool_list`, and counted in
//! `experiment weigh`, but are never charged against a pool's monetary budget.
use super::*;
use crate::util::PoolKind;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PoolKillArgs {
    pool: String,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct PoolDrawsArgs {
    #[serde(default)]
    pool: Option<String>,
    #[serde(default)]
    cost_center: Option<String>,
    #[serde(default)]
    caller: Option<String>,
    #[serde(default)]
    ritual_hash: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

/// Count petitions and step retries for `summon` inside an open transaction.
pub(super) fn summon_transaction_metrics_tx(
    tx: &rusqlite::Transaction<'_>,
    summon: &str,
) -> rusqlite::Result<(u64, u64)> {
    let petitions: i64 = tx.query_row(
        "SELECT COUNT(*) FROM petitions WHERE summon=?1",
        params![summon],
        |r| r.get(0),
    )?;
    let retries: i64 = tx.query_row(
        "SELECT COUNT(*) FROM events WHERE summon=?1 AND kind='step.retry'",
        params![summon],
        |r| r.get(0),
    )?;
    Ok((petitions.max(0) as u64, retries.max(0) as u64))
}

/// Record the sealed epitaph hash and shadow cost on `summons` and any
/// `pool_draws` rows for `summon`, inside the same transaction that ends it.
pub(super) fn finalize_draw_tx(
    tx: &rusqlite::Transaction<'_>,
    summon: &str,
    epitaph_hash: &str,
    shadow_cost_microusd: u64,
) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE summons SET shadow_cost_microusd=?2 WHERE id=?1",
        params![summon, shadow_cost_microusd as i64],
    )?;
    tx.execute(
        "UPDATE pool_draws SET epitaph_hash=?2, shadow_cost_microusd=?3 WHERE summon=?1",
        params![summon, epitaph_hash, shadow_cost_microusd as i64],
    )?;
    Ok(())
}

impl Core {
    /// Spent (by ended runs) and reserved (by running ones) in `pool` since `since`.
    /// An ended run that made no model request and paid no price spent nothing.
    /// One whose cost is otherwise unknown, or a pruned one, counts at its reservation.
    /// Shadow costs are reported separately and never deducted from a pool's budget.
    fn pool_usage(db: &Connection, pool: &str, since: i64) -> rusqlite::Result<(u64, u64)> {
        db.query_row(
            "SELECT
               COALESCE(SUM(CASE WHEN s.id IS NULL THEN d.reserved
                                 WHEN s.ended IS NULL THEN 0
                                 WHEN s.cost_microusd IS NOT NULL THEN s.cost_microusd
                                 WHEN s.requests = 0 THEN 0
                                 ELSE d.reserved END), 0),
               COALESCE(SUM(CASE WHEN s.id IS NOT NULL AND s.ended IS NULL THEN d.reserved ELSE 0 END), 0)
             FROM pool_draws d LEFT JOIN summons s ON s.id = d.summon
             WHERE d.pool = ?1 AND d.at >= ?2",
            params![pool, since],
            |r| Ok((r.get::<_, i64>(0)?.max(0) as u64, r.get::<_, i64>(1)?.max(0) as u64)),
        )
    }

    fn pool_shadow_cost(db: &Connection, pool: &str, since: i64) -> rusqlite::Result<u64> {
        db.query_row(
            "SELECT COALESCE(SUM(shadow_cost_microusd), 0)
             FROM pool_draws WHERE pool = ?1 AND at >= ?2",
            params![pool, since],
            |r| Ok(r.get::<_, i64>(0)?.max(0) as u64),
        )
    }

    fn is_pool_killed(db: &Connection, pool: &str) -> rusqlite::Result<bool> {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pool_kills WHERE pool = ?1)",
            params![pool],
            |r| r.get(0),
        )
    }

    /// Check whether a new run of `kind` (`Production` for ordinary runs,
    /// `Exploration` for `experiment sweep`) may draw from matching pools.
    ///
    /// - Sweeps (`Exploration`) refuse if any `production` pool matches `(ritual, caller)`.
    /// - Any matching pool of `kind` that has been killed or has expired stops new draws.
    pub(crate) fn check_pools_admissible(
        &self,
        ritual: &str,
        caller: &str,
        kind: PoolKind,
    ) -> Result<(), RpcErr> {
        let familiar = caller.strip_prefix("familiar:");
        let now = crate::util::now_ms();
        let db = self.db.lock().unwrap();
        for (name, pool) in &self.cfg.pools {
            if !pool.applies(ritual, familiar) {
                continue;
            }
            if kind == PoolKind::Exploration && pool.kind == PoolKind::Production {
                return Err(RpcErr::conflict(format!(
                    "experiment sweep of `{ritual}` matches production pool `{name}`; sweeps may only draw from `exploration` pools"
                )));
            }
            if pool.kind != kind {
                continue;
            }
            if Self::is_pool_killed(&db, name)
                .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?
            {
                return Err(RpcErr::conflict(format!(
                    "spending pool `{name}` has been killed; no new draws are permitted"
                )));
            }
            if let Some(exp_ms) = pool.expires_ms().ok().flatten() {
                if now > exp_ms {
                    return Err(RpcErr::new(
                        "exhausted",
                        10,
                        format!(
                            "spending pool `{name}` expired on {}; no new draws are permitted",
                            pool.expires.as_deref().unwrap_or("")
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Draws a new root production run from the pools that match it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn draw_pools(
        &self,
        summon: &str,
        ritual: &str,
        caller: &str,
        own_cap: Option<u64>,
    ) -> (Option<u64>, Vec<Value>) {
        self.draw_pools_with_kind(summon, ritual, "", caller, own_cap, PoolKind::Production)
    }

    /// Draws a new root run of `kind` from matching pools of that kind.
    /// Returns the run's cost ceiling (`None` when no pool applies) and what was
    /// drawn, for its start event.
    pub(crate) fn draw_pools_with_kind(
        &self,
        summon: &str,
        ritual: &str,
        ritual_hash: &str,
        caller: &str,
        own_cap: Option<u64>,
        kind: PoolKind,
    ) -> (Option<u64>, Vec<Value>) {
        let familiar = caller.strip_prefix("familiar:");
        let matching: Vec<_> = self
            .cfg
            .pools
            .iter()
            .filter(|(_, pool)| pool.kind == kind && pool.applies(ritual, familiar))
            .collect();
        if matching.is_empty() {
            return (None, Vec::new());
        }
        let now = crate::util::now_ms();
        // One lock for reading every pool and recording the draws, so two runs
        // starting together can't both reserve the same remainder.
        let db = self.db.lock().unwrap();
        let mut ceiling = own_cap;
        let mut seen = Vec::new();
        for (name, pool) in &matching {
            // Validated at config load.
            let budget = pool.budget_microusd().unwrap_or(0);
            let window = pool.window_ms().unwrap_or(0) as i64;
            let killed = Self::is_pool_killed(&db, name).unwrap_or(true);
            let expired = pool.expires_ms().ok().flatten().is_some_and(|e| now > e);
            let remaining = if killed || expired {
                0
            } else {
                let (spent, reserved) = match Self::pool_usage(&db, name, now - window) {
                    Ok(usage) => usage,
                    Err(e) => {
                        self.persisted(Err(e));
                        (budget, 0)
                    }
                };
                budget.saturating_sub(spent.saturating_add(reserved))
            };
            ceiling = Some(ceiling.map_or(remaining, |c| c.min(remaining)));
            seen.push((name.as_str(), *pool, budget, remaining));
        }
        let reserve = ceiling.unwrap_or(0);
        let mut draws = Vec::new();
        for (name, pool, budget, remaining) in seen {
            self.persisted(db.execute(
                "INSERT OR REPLACE INTO pool_draws
                 (summon, pool, reserved, at, cost_center, owner, ritual, ritual_hash, caller, shadow_cost_microusd)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0)",
                params![
                    summon,
                    name,
                    reserve as i64,
                    now,
                    pool.cost_center.as_deref(),
                    pool.owner.as_deref(),
                    ritual,
                    ritual_hash,
                    caller,
                ],
            ));
            draws.push(json!({
                "pool": name,
                "kind": pool.kind.as_str(),
                "owner": pool.owner,
                "cost_center": pool.cost_center,
                "budget_microusd": budget,
                "remaining_microusd": remaining,
                "reserved_microusd": reserve,
            }));
        }
        (ceiling, draws)
    }

    pub(crate) fn pool_list(&self) -> Result<Value, RpcErr> {
        let now = crate::util::now_ms();
        let db = self.db.lock().unwrap();
        let mut out = Vec::new();
        for (name, pool) in &self.cfg.pools {
            let budget = pool.budget_microusd().unwrap_or(0);
            let window = pool.window_ms().unwrap_or(0);
            let since = now - window as i64;
            let (spent, reserved) = Self::pool_usage(&db, name, since)
                .map_err(|e| RpcErr::new("storage", 1, e.to_string()))?;
            let shadow_cost = Self::pool_shadow_cost(&db, name, since)
                .map_err(|e| RpcErr::new("storage", 1, e.to_string()))?;
            let killed = Self::is_pool_killed(&db, name)
                .map_err(|e| RpcErr::new("storage", 1, e.to_string()))?;
            let expired = pool.expires_ms().ok().flatten().is_some_and(|e| now > e);
            let remaining = if killed || expired {
                0
            } else {
                budget.saturating_sub(spent.saturating_add(reserved))
            };
            out.push(json!({
                "name": name,
                "kind": pool.kind.as_str(),
                "owner": pool.owner,
                "cost_center": pool.cost_center,
                "budget_microusd": budget,
                "every": pool.every,
                "window_ms": window,
                "expires": pool.expires,
                "expired": expired,
                "killed": killed,
                "familiars": pool.familiars,
                "rituals": pool.rituals,
                "spent_microusd": spent,
                "reserved_microusd": reserved,
                "remaining_microusd": remaining,
                "shadow_cost_microusd": shadow_cost,
            }));
        }
        Ok(Value::Array(out))
    }

    /// Owner-gated kill switch: stops any new draws against `pool` immediately.
    pub(crate) fn pool_kill(&self, p: Value) -> Result<Value, RpcErr> {
        let PoolKillArgs { pool } =
            serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))?;
        if !self.cfg.pools.contains_key(&pool) {
            return Err(RpcErr::not_found(format!("no spending pool `{pool}` in config.yaml")));
        }
        let now = crate::util::now_ms();
        let actor = audit::current_actor();
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction()
            .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
        tx.execute(
            "INSERT INTO pool_kills (pool, killed_at, killed_by) VALUES (?1, ?2, ?3)
             ON CONFLICT(pool) DO UPDATE SET killed_at=excluded.killed_at, killed_by=excluded.killed_by",
            params![pool, now, actor],
        )
        .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
        self.audit_mutation(&tx, "pool.kill", &pool, json!({"killed": true}))?;
        tx.commit()
            .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
        Ok(json!({"pool": pool, "killed": true, "killed_at": now, "killed_by": actor}))
    }

    /// Cadastral draw ledger: list recorded `pool_draws` with realized cost,
    /// shadow cost, cost center, owner, ritual hash, caller, and epitaph hash.
    pub(crate) fn pool_draws(&self, p: Value) -> Result<Value, RpcErr> {
        let args: PoolDrawsArgs =
            serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))?;
        let limit = args.limit.unwrap_or(100).clamp(1, 1000);
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare(
                "SELECT d.summon, d.pool, d.reserved, d.at, d.cost_center, d.owner,
                        d.ritual, d.ritual_hash, d.caller, d.epitaph_hash,
                        d.shadow_cost_microusd, s.cost_microusd, s.outcome
                 FROM pool_draws d LEFT JOIN summons s ON s.id = d.summon
                 WHERE (?1 IS NULL OR d.pool = ?1)
                   AND (?2 IS NULL OR d.cost_center = ?2)
                   AND (?3 IS NULL OR d.caller = ?3)
                   AND (?4 IS NULL OR d.ritual_hash = ?4)
                 ORDER BY d.at DESC, d.rowid DESC LIMIT ?5",
            )
            .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
        let rows: Vec<Value> = st
            .query_map(
                params![
                    args.pool,
                    args.cost_center,
                    args.caller,
                    args.ritual_hash,
                    limit
                ],
                |r| {
                    Ok(json!({
                        "summon": r.get::<_, String>(0)?,
                        "pool": r.get::<_, String>(1)?,
                        "reserved_microusd": r.get::<_, i64>(2)?.max(0) as u64,
                        "at": r.get::<_, i64>(3)?,
                        "cost_center": r.get::<_, Option<String>>(4)?,
                        "owner": r.get::<_, Option<String>>(5)?,
                        "ritual": r.get::<_, Option<String>>(6)?,
                        "ritual_hash": r.get::<_, Option<String>>(7)?,
                        "caller": r.get::<_, Option<String>>(8)?,
                        "epitaph_hash": r.get::<_, Option<String>>(9)?,
                        "shadow_cost_microusd": r.get::<_, i64>(10)?.max(0) as u64,
                        "cost_microusd": r.get::<_, Option<i64>>(11)?.map(|v| v.max(0) as u64),
                        "outcome": r.get::<_, Option<String>>(12)?,
                    }))
                },
            )
            .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
        Ok(Value::Array(rows))
    }

    /// Count petitions and step retries for a finished summon (read-only helper).
    pub(super) fn summon_transaction_metrics(&self, summon: &str) -> Result<(u64, u64), RpcErr> {
        let db = self.db.lock().unwrap();
        let petitions: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM petitions WHERE summon=?1",
                params![summon],
                |r| r.get(0),
            )
            .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
        let retries: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM events WHERE summon=?1 AND kind='step.retry'",
                params![summon],
                |r| r.get(0),
            )
            .map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?;
        Ok((petitions.max(0) as u64, retries.max(0) as u64))
    }
}
