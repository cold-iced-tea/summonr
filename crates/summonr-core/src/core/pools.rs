//! Spending pools: standing budgets across runs for `cost`, `tokens`,
//! `requests`, and `time`, declared by the owner in `config.yaml`. A root run
//! draws from every pool of its kind that matches it; its ceiling for each
//! declared dimension becomes the least of its own `mana` and each matching
//! pool's remainder, and it reserves those ceilings until it ends. A pool only
//! ever lowers a ceiling.
//!
//! Watermarks (`warn_at`, default `[50, 80]`) record a structured warning in
//! `audit_log` and as a `pool.watermark` event on the run that first crosses
//! each threshold in a window, without altering exhaustion behaviour.
//!
//! Shadow costs (for human petition reviews, step retries, and validation
//! failures) are reported on runs, draws, and `pool_list`, and counted in
//! `experiment weigh`, but are never charged against a pool's monetary budget.
use super::*;
use crate::util::{fmt_cost_microusd, PoolKind};

/// Per-dimension ceilings for a root run (from its own `mana` or lowered by pools).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PoolCaps {
    pub cost_microusd: Option<u64>,
    pub tokens: Option<u64>,
    pub requests: Option<u64>,
    pub time_ms: Option<u64>,
}

#[derive(Default, Clone, Copy, Debug)]
struct PoolUsage {
    spent_cost: u64,
    reserved_cost: u64,
    spent_tokens: u64,
    reserved_tokens: u64,
    spent_requests: u64,
    reserved_requests: u64,
    spent_time_ms: u64,
    reserved_time_ms: u64,
}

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
    // Shadow costs are informational and already saturate in memory.
    // Keep them nonnegative at SQLite precision without losing a receipt.
    let shadow_cost_microusd = i64::try_from(shadow_cost_microusd).unwrap_or(i64::MAX);
    tx.execute(
        "UPDATE summons SET shadow_cost_microusd=?2 WHERE id=?1",
        params![summon, shadow_cost_microusd],
    )?;
    tx.execute(
        "UPDATE pool_draws SET epitaph_hash=?2, shadow_cost_microusd=?3 WHERE summon=?1",
        params![summon, epitaph_hash, shadow_cost_microusd],
    )?;
    Ok(())
}

/// Spent in `pool` since `since`, treating `finishing_summon` (if any) as ended
/// at `now` so watermarks evaluate against its realized usage before `status='ended'`
/// triggers prevent appending events.
fn pool_usage_in(
    db: &Connection,
    pool: &str,
    since: i64,
    finishing: Option<(&str, i64)>,
) -> rusqlite::Result<PoolUsage> {
    let (fin_id, fin_now) = finishing.unwrap_or(("", 0));
    db.query_row(
        "SELECT
           COALESCE(SUM(CASE WHEN s.id IS NULL THEN
                               CASE WHEN e.run IS NOT NULL AND json_extract(e.body, '$.usage.cost_microusd') IS NOT NULL
                                      THEN CAST(json_extract(e.body, '$.usage.cost_microusd') AS INTEGER)
                                    WHEN e.run IS NOT NULL AND json_extract(e.body, '$.usage.requests') = 0
                                      THEN 0
                                    ELSE d.reserved END
                             WHEN s.ended IS NULL AND s.id != ?3 THEN 0
                             WHEN s.cost_microusd IS NOT NULL THEN s.cost_microusd
                             WHEN s.requests = 0 THEN 0
                             ELSE d.reserved END), 0),
           COALESCE(SUM(CASE WHEN s.id IS NOT NULL AND s.ended IS NULL AND s.id != ?3 THEN d.reserved ELSE 0 END), 0),
           COALESCE(SUM(CASE WHEN s.id IS NULL THEN
                               CASE WHEN e.run IS NOT NULL AND json_extract(e.body, '$.usage.tokens') IS NOT NULL
                                      THEN CAST(json_extract(e.body, '$.usage.tokens') AS INTEGER)
                                    ELSE d.reserved_tokens END
                             WHEN s.ended IS NULL AND s.id != ?3 THEN 0
                             ELSE s.tokens END), 0),
           COALESCE(SUM(CASE WHEN s.id IS NOT NULL AND s.ended IS NULL AND s.id != ?3 THEN d.reserved_tokens ELSE 0 END), 0),
           COALESCE(SUM(CASE WHEN s.id IS NULL THEN
                               CASE WHEN e.run IS NOT NULL AND json_extract(e.body, '$.usage.requests') IS NOT NULL
                                      THEN CAST(json_extract(e.body, '$.usage.requests') AS INTEGER)
                                    ELSE d.reserved_requests END
                             WHEN s.ended IS NULL AND s.id != ?3 THEN 0
                             ELSE s.requests END), 0),
           COALESCE(SUM(CASE WHEN s.id IS NOT NULL AND s.ended IS NULL AND s.id != ?3 THEN d.reserved_requests ELSE 0 END), 0),
           COALESCE(SUM(CASE WHEN s.id IS NULL THEN
                               CASE WHEN e.run IS NOT NULL
                                     AND json_extract(e.body, '$.ended') IS NOT NULL
                                     AND json_extract(e.body, '$.started') IS NOT NULL
                                      THEN MAX(0, CAST(json_extract(e.body, '$.ended') AS INTEGER) - CAST(json_extract(e.body, '$.started') AS INTEGER))
                                    ELSE d.reserved_time_ms END
                             WHEN s.ended IS NULL AND s.id != ?3 THEN 0
                             WHEN s.ended IS NOT NULL THEN MAX(0, s.ended - s.started)
                             ELSE MAX(0, ?4 - s.started) END), 0),
           COALESCE(SUM(CASE WHEN s.id IS NOT NULL AND s.ended IS NULL AND s.id != ?3 THEN d.reserved_time_ms ELSE 0 END), 0)
         FROM pool_draws d
         LEFT JOIN summons s ON s.id = d.summon
         LEFT JOIN epitaphs e ON e.run = d.summon
         WHERE d.pool = ?1
           AND (
             (s.id IS NOT NULL AND s.ended IS NULL AND s.id != ?3)
             OR COALESCE(
                  CASE WHEN s.id = ?3 THEN ?4 ELSE s.ended END,
                  CAST(json_extract(e.body, '$.ended') AS INTEGER),
                  d.at
                ) >= ?2
           )",
        params![pool, since, fin_id, fin_now],
        |r| {
            Ok(PoolUsage {
                spent_cost: r.get::<_, i64>(0)?.max(0) as u64,
                reserved_cost: r.get::<_, i64>(1)?.max(0) as u64,
                spent_tokens: r.get::<_, i64>(2)?.max(0) as u64,
                reserved_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                spent_requests: r.get::<_, i64>(4)?.max(0) as u64,
                reserved_requests: r.get::<_, i64>(5)?.max(0) as u64,
                spent_time_ms: r.get::<_, i64>(6)?.max(0) as u64,
                reserved_time_ms: r.get::<_, i64>(7)?.max(0) as u64,
            })
        },
    )
}

fn format_dim_value(dimension: &str, value: u64) -> String {
    match dimension {
        "cost" => fmt_cost_microusd(value),
        "time_ms" => format!("{value}ms"),
        _ => value.to_string(),
    }
}

/// Evaluate watermarks for every pool `summon` drew from, inside the finishing
/// transaction *before* `status='ended'` is written so the `pool.watermark`
/// event is recorded on the crossing run and sealed into its epitaph.
pub(super) fn check_watermarks_tx(
    tx: &rusqlite::Transaction<'_>,
    key: &crate::keys::Keypair,
    cfg: &Config,
    summon: &str,
    actor: &str,
    now: i64,
) -> rusqlite::Result<()> {
    let pools: Vec<String> = {
        let mut st = tx.prepare("SELECT pool FROM pool_draws WHERE summon = ?1 ORDER BY pool")?;
        let rows = st.query_map(params![summon], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for pool_name in pools {
        let Some(pool) = cfg.pools.get(&pool_name) else {
            continue;
        };
        if pool.warn_at.is_empty() {
            continue;
        }
        let window = pool.window_ms().unwrap_or(0) as i64;
        let since = now - window;
        let usage = pool_usage_in(tx, &pool_name, since, Some((summon, now)))?;
        let mut thresholds = pool.warn_at.clone();
        thresholds.sort_unstable();
        thresholds.dedup();

        let dims: [(&str, Option<u64>, u64); 4] = [
            ("cost", pool.budget_microusd().ok().flatten(), usage.spent_cost),
            ("tokens", pool.tokens, usage.spent_tokens),
            ("requests", pool.requests, usage.spent_requests),
            ("time_ms", pool.time_ms().ok().flatten(), usage.spent_time_ms),
        ];

        for (dim, budget_opt, used) in dims {
            let Some(budget) = budget_opt.filter(|&b| b > 0) else {
                continue;
            };
            for pct in &thresholds {
                if (used as u128).saturating_mul(100) < (budget as u128).saturating_mul(*pct as u128)
                {
                    continue;
                }
                let already: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pool_watermarks WHERE pool=?1 AND dimension=?2 AND threshold=?3 AND at >= ?4)",
                    params![pool_name, dim, *pct as i64, since],
                    |r| r.get(0),
                )?;
                if already {
                    continue;
                }
                tx.execute(
                    "INSERT OR REPLACE INTO pool_watermarks (pool, dimension, threshold, at, summon, used, budget)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        pool_name,
                        dim,
                        *pct as i64,
                        now,
                        summon,
                        used,
                        budget
                    ],
                )?;
                let data = json!({
                    "pool": pool_name,
                    "dimension": dim,
                    "threshold_pct": pct,
                    "used": used,
                    "budget": budget,
                    "summon": summon,
                    "every": pool.every,
                });
                let text = format!(
                    "pool `{pool_name}` crossed {pct}% of {dim} budget ({} / {} over {})",
                    format_dim_value(dim, used),
                    format_dim_value(dim, budget),
                    pool.every,
                );
                tx.execute(
                    "INSERT INTO events (summon, seq, ts, kind, text, data)
                     VALUES (?1, (SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE summon = ?1), ?2, 'pool.watermark', ?3, ?4)",
                    params![summon, now, text, data.to_string()],
                )?;
                audit::append_audit_tx(tx, key, actor, "pool.watermark", &pool_name, "warn", &data)?;
            }
        }
    }
    Ok(())
}

impl Core {
    fn pool_usage(db: &Connection, pool: &str, since: i64) -> rusqlite::Result<PoolUsage> {
        pool_usage_in(db, pool, since, None)
    }

    fn pool_shadow_cost(db: &Connection, pool: &str, since: i64) -> rusqlite::Result<u64> {
        db.query_row(
            "SELECT COALESCE(SUM(shadow_cost_microusd), 0)
             FROM pool_draws WHERE pool = ?1 AND at >= ?2",
            params![pool, since],
            |r| Ok(r.get::<_, i64>(0)?.max(0) as u64),
        )
    }

    fn pool_watermarks_in_window(
        db: &Connection,
        pool: &str,
        since: i64,
    ) -> rusqlite::Result<Vec<Value>> {
        let mut st = db.prepare(
            "SELECT dimension, threshold, at, summon, used, budget
             FROM pool_watermarks
             WHERE pool = ?1 AND at >= ?2
             ORDER BY dimension, threshold, at",
        )?;
        let rows = st.query_map(params![pool, since], |r| {
            Ok(json!({
                "dimension": r.get::<_, String>(0)?,
                "threshold_pct": r.get::<_, i64>(1)?,
                "at": r.get::<_, i64>(2)?,
                "summon": r.get::<_, String>(3)?,
                "used": r.get::<_, i64>(4)?.max(0) as u64,
                "budget": r.get::<_, i64>(5)?.max(0) as u64,
            }))
        })?;
        rows.collect()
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
            if Self::is_pool_killed(&db, name)? {
                return Err(RpcErr::conflict(format!(
                    "spending pool `{name}` has been killed; no new draws are permitted"
                )));
            }
            if let Some(exp_ms) = pool.expires_ms().map_err(|e| {
                RpcErr::invalid(format!("spending pool `{name}` has malformed expires: {e}"))
            })? {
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
            pool.budget_microusd().map_err(|e| {
                RpcErr::invalid(format!("spending pool `{name}` has malformed budget: {e}"))
            })?;
            pool.time_ms().map_err(|e| {
                RpcErr::invalid(format!("spending pool `{name}` has malformed time: {e}"))
            })?;
            pool.window_ms().map_err(|e| {
                RpcErr::invalid(format!("spending pool `{name}` has malformed every/window: {e}"))
            })?;
        }
        Ok(())
    }

    /// Draws a new root production run from the pools that match it (cost-only helper for tests).
    #[cfg(test)]
    pub(crate) fn draw_pools(
        &self,
        summon: &str,
        ritual: &str,
        caller: &str,
        own_cap: Option<u64>,
    ) -> (Option<u64>, Vec<Value>) {
        let (caps, draws) = self.draw_pools_caps(
            summon,
            ritual,
            "",
            caller,
            PoolCaps {
                cost_microusd: own_cap,
                ..Default::default()
            },
            PoolKind::Production,
        );
        (caps.cost_microusd, draws)
    }

    /// Draws a new root run of `kind` from matching pools of that kind across
    /// all configured dimensions (`cost`, `tokens`, `requests`, `time`).
    /// Returns the lowered ceilings (`None` for any dimension not bounded by any
    /// matching pool) and what was drawn, for the run's `summon.start` event.
    pub(crate) fn draw_pools_caps(
        &self,
        summon: &str,
        ritual: &str,
        ritual_hash: &str,
        caller: &str,
        own_caps: PoolCaps,
        kind: PoolKind,
    ) -> (PoolCaps, Vec<Value>) {
        let familiar = caller.strip_prefix("familiar:");
        let matching: Vec<_> = self
            .cfg
            .pools
            .iter()
            .filter(|(_, pool)| pool.kind == kind && pool.applies(ritual, familiar))
            .collect();
        if matching.is_empty() {
            return (PoolCaps::default(), Vec::new());
        }
        let now = crate::util::now_ms();
        // One lock for reading every pool and recording the draws, so two runs
        // starting together can't both reserve the same remainder.
        let db = self.db.lock().unwrap();
        let mut out_caps = PoolCaps::default();
        let mut seen = Vec::new();
        for (name, pool) in &matching {
            let (window, malformed_window) = match pool.window_ms() {
                Ok(w) => (w as i64, false),
                Err(_) => (0, true),
            };
            let killed = Self::is_pool_killed(&db, name).unwrap_or(true);
            let expired = malformed_window
                || match pool.expires_ms() {
                    Ok(Some(e)) => now > e,
                    Ok(None) => false,
                    Err(_) => true,
                };
            let usage = if killed || expired {
                PoolUsage::default()
            } else {
                match Self::pool_usage(&db, name, now - window) {
                    Ok(u) => u,
                    Err(e) => {
                        self.persisted(Err(e));
                        PoolUsage {
                            spent_cost: u64::MAX / 2,
                            spent_tokens: u64::MAX / 2,
                            spent_requests: u64::MAX / 2,
                            spent_time_ms: u64::MAX / 2,
                            ..Default::default()
                        }
                    }
                }
            };

            let cost_budget = match pool.budget_microusd() {
                Ok(v) => v,
                Err(_) => Some(0),
            };
            let rem_cost = cost_budget.map(|b| {
                if killed || expired {
                    0
                } else {
                    b.saturating_sub(usage.spent_cost.saturating_add(usage.reserved_cost))
                }
            });
            if let Some(rem) = rem_cost {
                let c = own_caps.cost_microusd.map_or(rem, |own| own.min(rem));
                out_caps.cost_microusd = Some(out_caps.cost_microusd.map_or(c, |cur| cur.min(c)));
            }

            let rem_tokens = pool.tokens.map(|b| {
                if killed || expired {
                    0
                } else {
                    b.saturating_sub(usage.spent_tokens.saturating_add(usage.reserved_tokens))
                }
            });
            if let Some(rem) = rem_tokens {
                let c = own_caps.tokens.map_or(rem, |own| own.min(rem));
                out_caps.tokens = Some(out_caps.tokens.map_or(c, |cur| cur.min(c)));
            }

            let rem_requests = pool.requests.map(|b| {
                if killed || expired {
                    0
                } else {
                    b.saturating_sub(usage.spent_requests.saturating_add(usage.reserved_requests))
                }
            });
            if let Some(rem) = rem_requests {
                let c = own_caps.requests.map_or(rem, |own| own.min(rem));
                out_caps.requests = Some(out_caps.requests.map_or(c, |cur| cur.min(c)));
            }

            let time_budget = match pool.time_ms() {
                Ok(v) => v,
                Err(_) => Some(0),
            };
            let rem_time = time_budget.map(|b| {
                if killed || expired {
                    0
                } else {
                    b.saturating_sub(usage.spent_time_ms.saturating_add(usage.reserved_time_ms))
                }
            });
            if let Some(rem) = rem_time {
                let c = own_caps.time_ms.map_or(rem, |own| own.min(rem));
                out_caps.time_ms = Some(out_caps.time_ms.map_or(c, |cur| cur.min(c)));
            }

            seen.push((
                name.as_str(),
                *pool,
                cost_budget,
                rem_cost,
                pool.tokens,
                rem_tokens,
                pool.requests,
                rem_requests,
                time_budget,
                rem_time,
            ));
        }

        let mut draws = Vec::new();
        for (
            name,
            pool,
            cost_budget,
            rem_cost,
            tokens_budget,
            rem_tokens,
            requests_budget,
            rem_requests,
            time_budget,
            rem_time,
        ) in seen
        {
            let res_cost = if cost_budget.is_some() {
                out_caps.cost_microusd.unwrap_or(0)
            } else {
                0
            };
            let res_tokens = if tokens_budget.is_some() {
                out_caps.tokens.unwrap_or(0)
            } else {
                0
            };
            let res_requests = if requests_budget.is_some() {
                out_caps.requests.unwrap_or(0)
            } else {
                0
            };
            let res_time = if time_budget.is_some() {
                out_caps.time_ms.unwrap_or(0)
            } else {
                0
            };
            self.persisted(db.execute(
                "INSERT OR REPLACE INTO pool_draws
                 (summon, pool, reserved, at, cost_center, owner, ritual, ritual_hash, caller,
                  shadow_cost_microusd, reserved_tokens, reserved_requests, reserved_time_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?11, ?12)",
                params![
                    summon,
                    name,
                    res_cost,
                    now,
                    pool.cost_center.as_deref(),
                    pool.owner.as_deref(),
                    ritual,
                    ritual_hash,
                    caller,
                    res_tokens,
                    res_requests,
                    res_time,
                ],
            ));
            let mut entry = json!({
                "pool": name,
                "kind": pool.kind.as_str(),
                "owner": pool.owner,
                "cost_center": pool.cost_center,
            });
            if let (Some(b), Some(rem)) = (cost_budget, rem_cost) {
                entry["budget_microusd"] = json!(b);
                entry["remaining_microusd"] = json!(rem);
                entry["reserved_microusd"] = json!(res_cost);
            }
            if let (Some(b), Some(rem)) = (tokens_budget, rem_tokens) {
                entry["tokens_budget"] = json!(b);
                entry["tokens_remaining"] = json!(rem);
                entry["tokens_reserved"] = json!(res_tokens);
            }
            if let (Some(b), Some(rem)) = (requests_budget, rem_requests) {
                entry["requests_budget"] = json!(b);
                entry["requests_remaining"] = json!(rem);
                entry["requests_reserved"] = json!(res_requests);
            }
            if let (Some(b), Some(rem)) = (time_budget, rem_time) {
                entry["time_ms_budget"] = json!(b);
                entry["time_ms_remaining"] = json!(rem);
                entry["time_ms_reserved"] = json!(res_time);
            }
            draws.push(entry);
        }
        let draws_empty = draws.is_empty();
        let _ = draws_empty;
        (out_caps, draws)
    }

    /// Remove provisional `pool_draws` rows when a pre-flight check aborts a
    /// live session turn before any backend call is issued.
    pub(crate) fn release_pool_draws(&self, summon: &str) {
        let db = self.db.lock().unwrap();
        self.persisted(db.execute("DELETE FROM pool_draws WHERE summon = ?1", params![summon]));
    }

    /// Settle a live session turn's `pool_draws` rows from provisional caps to
    /// realized per-turn usage (cost, tokens, requests, elapsed time).
    pub(crate) fn settle_session_pool_draw(
        &self,
        summon: &str,
        cost_microusd: u64,
        tokens: u64,
        requests: u64,
        time_ms: u64,
    ) {
        let db = self.db.lock().unwrap();
        self.persisted(db.execute(
            "UPDATE pool_draws
             SET reserved = ?2, reserved_tokens = ?3, reserved_requests = ?4, reserved_time_ms = ?5
             WHERE summon = ?1",
            params![
                summon,
                i64::try_from(cost_microusd).unwrap_or(i64::MAX),
                i64::try_from(tokens).unwrap_or(i64::MAX),
                i64::try_from(requests).unwrap_or(i64::MAX),
                i64::try_from(time_ms).unwrap_or(i64::MAX),
            ],
        ));
    }

    pub fn pool_list(&self) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let see_all = self.can_see_all(&who);
        let vis = self.sql_visibility(&who, false);
        let now = crate::util::now_ms();
        let db = self.db.lock().unwrap();
        let mut out = Vec::new();
        for (name, pool) in &self.cfg.pools {
            if !see_all {
                let owned_by_who = pool
                    .owner
                    .as_deref()
                    .and_then(principal::PrincipalId::parse)
                    .is_some_and(|owner_pid| match &vis {
                        principal::SqlVisibility::All => true,
                        principal::SqlVisibility::None => false,
                        principal::SqlVisibility::Principals { ids, .. } => {
                            let canon = owner_pid.to_string();
                            ids.iter().any(|id| id == &canon)
                        }
                    });
                if !owned_by_who {
                    continue;
                }
            }
            let window = pool.window_ms().map_err(|e| {
                RpcErr::invalid(format!("spending pool `{name}` has malformed every/window: {e}"))
            })?;
            let since = now - window as i64;
            let usage = Self::pool_usage(&db, name, since)
                .map_err(|e| RpcErr::new("storage", 1, e.to_string()))?;
            let shadow_cost = Self::pool_shadow_cost(&db, name, since)
                .map_err(|e| RpcErr::new("storage", 1, e.to_string()))?;
            let watermarks = if see_all {
                Self::pool_watermarks_in_window(&db, name, since)
                    .map_err(|e| RpcErr::new("storage", 1, e.to_string()))?
            } else {
                let (vis_clause, vis_params) = vis.summon_sql_clause("s.", 3);
                let sql = format!(
                    "SELECT w.dimension, w.threshold, w.at, w.summon, w.used, w.budget
                     FROM pool_watermarks w
                     LEFT JOIN summons s ON s.id = w.summon
                     WHERE w.pool = ?1 AND w.at >= ?2 AND ({vis_clause})
                     ORDER BY w.dimension, w.threshold"
                );
                let mut st = db.prepare(&sql).map_err(|e| RpcErr::new("storage", 1, e.to_string()))?;
                let mut bind: Vec<rusqlite::types::Value> = Vec::with_capacity(2 + vis_params.len());
                bind.push(rusqlite::types::Value::Text(name.clone()));
                bind.push(rusqlite::types::Value::Integer(since));
                bind.extend(vis_params.into_iter().map(rusqlite::types::Value::Text));
                let rows = st
                    .query_map(rusqlite::params_from_iter(bind), |r| {
                        Ok(json!({
                            "dimension": r.get::<_, String>(0)?,
                            "threshold": r.get::<_, i64>(1)?,
                            "at": r.get::<_, i64>(2)?,
                            "summon": r.get::<_, String>(3)?,
                            "used": r.get::<_, i64>(4)?.max(0) as u64,
                            "budget": r.get::<_, i64>(5)?.max(0) as u64,
                        }))
                    })
                    .map_err(|e| RpcErr::new("storage", 1, e.to_string()))?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(|e| RpcErr::new("storage", 1, e.to_string()))?;
                rows
            };
            let killed = Self::is_pool_killed(&db, name)
                .map_err(|e| RpcErr::new("storage", 1, e.to_string()))?;
            let expired = pool
                .expires_ms()
                .map_err(|e| {
                    RpcErr::invalid(format!("spending pool `{name}` has malformed expires: {e}"))
                })?
                .is_some_and(|e| now > e);

            let cost_budget = pool.budget_microusd().map_err(|e| {
                RpcErr::invalid(format!("spending pool `{name}` has malformed budget: {e}"))
            })?;
            let cost_remaining = cost_budget.map(|b| {
                if killed || expired {
                    0
                } else {
                    b.saturating_sub(usage.spent_cost.saturating_add(usage.reserved_cost))
                }
            });

            let mut obj = json!({
                "name": name,
                "kind": pool.kind.as_str(),
                "owner": pool.owner,
                "cost_center": pool.cost_center,
                "every": pool.every,
                "window_ms": window,
                "warn_at": pool.warn_at,
                "watermarks": watermarks,
                "expires": pool.expires,
                "expired": expired,
                "killed": killed,
                "familiars": pool.familiars,
                "rituals": pool.rituals,
                "shadow_cost_microusd": shadow_cost,
            });
            if let (Some(b), Some(rem)) = (cost_budget, cost_remaining) {
                obj["budget_microusd"] = json!(b);
                obj["spent_microusd"] = json!(usage.spent_cost);
                obj["reserved_microusd"] = json!(usage.reserved_cost);
                obj["remaining_microusd"] = json!(rem);
            }
            if let Some(b) = pool.tokens {
                let rem = if killed || expired {
                    0
                } else {
                    b.saturating_sub(usage.spent_tokens.saturating_add(usage.reserved_tokens))
                };
                obj["tokens"] = json!({
                    "budget": b,
                    "spent": usage.spent_tokens,
                    "reserved": usage.reserved_tokens,
                    "remaining": rem,
                });
            }
            if let Some(b) = pool.requests {
                let rem = if killed || expired {
                    0
                } else {
                    b.saturating_sub(usage.spent_requests.saturating_add(usage.reserved_requests))
                };
                obj["requests"] = json!({
                    "budget": b,
                    "spent": usage.spent_requests,
                    "reserved": usage.reserved_requests,
                    "remaining": rem,
                });
            }
            if let Some(b) = pool.time_ms().map_err(|e| {
                RpcErr::invalid(format!("spending pool `{name}` has malformed time: {e}"))
            })? {
                let rem = if killed || expired {
                    0
                } else {
                    b.saturating_sub(usage.spent_time_ms.saturating_add(usage.reserved_time_ms))
                };
                obj["time_ms"] = json!({
                    "budget": b,
                    "spent": usage.spent_time_ms,
                    "reserved": usage.reserved_time_ms,
                    "remaining": rem,
                });
            }
            out.push(obj);
        }
        Ok(Value::Array(out))
    }

    /// Owner-gated kill switch: stops any new draws against `pool` immediately.
    pub fn pool_kill(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        if who != principal::PrincipalId::Owner {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "pool_kill belongs to the owner of this core",
            ));
        }
        let PoolKillArgs { pool } =
            serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))?;
        if !self.cfg.pools.contains_key(&pool) {
            return Err(RpcErr::not_found(format!(
                "no spending pool `{pool}` in config.yaml"
            )));
        }
        let now = crate::util::now_ms();
        let actor = audit::current_actor();
        self.db.tx(|tx| {
            tx.execute(
                "INSERT INTO pool_kills (pool, killed_at, killed_by) VALUES (?1, ?2, ?3)
                 ON CONFLICT(pool) DO UPDATE SET killed_at=excluded.killed_at, killed_by=excluded.killed_by",
                params![pool, now, actor],
            )?;
            self.audit_mutation(tx, "pool.kill", &pool, json!({"killed": true}))?;
            Ok(())
        })?;
        Ok(json!({"pool": pool, "killed": true, "killed_at": now, "killed_by": actor}))
    }

    /// Cadastral draw ledger: list recorded `pool_draws` with realized cost,
    /// shadow cost, cost center, owner, ritual hash, caller, and epitaph hash.
    pub fn pool_draws(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let args: PoolDrawsArgs =
            serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))?;
        let limit = args.limit.unwrap_or(100).clamp(1, 1000);
        let vis = self.sql_visibility(&who, false);
        let (summon_vis_clause, summon_vis_params) = vis.summon_sql_clause("s.", 6);
        let (caller_vis_clause, caller_vis_params) =
            vis.principal_column_clause("d.caller", 6 + summon_vis_params.len());
        let db = self.db.lock().unwrap();
        let sql = format!(
            "SELECT d.summon, d.pool, d.reserved, d.at, d.cost_center, d.owner,
                    d.ritual, d.ritual_hash, d.caller, d.epitaph_hash,
                    d.shadow_cost_microusd,
                    COALESCE(s.cost_microusd, CAST(json_extract(e.body, '$.usage.cost_microusd') AS INTEGER)),
                    COALESCE(s.outcome, CAST(json_extract(e.body, '$.outcome') AS TEXT)),
                    d.reserved_tokens, d.reserved_requests, d.reserved_time_ms,
                    COALESCE(s.tokens, CAST(json_extract(e.body, '$.usage.tokens') AS INTEGER)),
                    COALESCE(s.requests, CAST(json_extract(e.body, '$.usage.requests') AS INTEGER))
             FROM pool_draws d
             LEFT JOIN summons s ON s.id = d.summon
             LEFT JOIN epitaphs e ON e.run = d.summon
             WHERE (?1 IS NULL OR d.pool = ?1)
               AND (?2 IS NULL OR d.cost_center = ?2)
               AND (?3 IS NULL OR d.caller = ?3)
               AND (?4 IS NULL OR d.ritual_hash = ?4)
               AND ((s.id IS NOT NULL AND ({summon_vis_clause}))
                    OR (s.id IS NULL AND ({caller_vis_clause})))
             ORDER BY d.at DESC, d.rowid DESC LIMIT ?5"
        );
        let mut st = db.prepare(&sql)?;
        let mut bind: Vec<rusqlite::types::Value> =
            Vec::with_capacity(5 + summon_vis_params.len() + caller_vis_params.len());
        bind.push(args.pool.map_or(rusqlite::types::Value::Null, rusqlite::types::Value::Text));
        bind.push(args.cost_center.map_or(rusqlite::types::Value::Null, rusqlite::types::Value::Text));
        bind.push(args.caller.map_or(rusqlite::types::Value::Null, rusqlite::types::Value::Text));
        bind.push(args.ritual_hash.map_or(rusqlite::types::Value::Null, rusqlite::types::Value::Text));
        bind.push(rusqlite::types::Value::Integer(limit));
        bind.extend(summon_vis_params.into_iter().map(rusqlite::types::Value::Text));
        bind.extend(caller_vis_params.into_iter().map(rusqlite::types::Value::Text));
        let rows: Vec<Value> = st
            .query_map(
                rusqlite::params_from_iter(bind),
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
                        "reserved_tokens": r.get::<_, i64>(13)?.max(0) as u64,
                        "reserved_requests": r.get::<_, i64>(14)?.max(0) as u64,
                        "reserved_time_ms": r.get::<_, i64>(15)?.max(0) as u64,
                        "tokens": r.get::<_, Option<i64>>(16)?.map(|v| v.max(0) as u64),
                        "requests": r.get::<_, Option<i64>>(17)?.map(|v| v.max(0) as u64),
                    }))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Value::Array(rows))
    }

    /// Count petitions and step retries for a finished summon (read-only helper).
    pub(super) fn summon_transaction_metrics(&self, summon: &str) -> Result<(u64, u64), RpcErr> {
        let db = self.db.lock().unwrap();
        let petitions: i64 = db.query_row(
            "SELECT COUNT(*) FROM petitions WHERE summon=?1",
            params![summon],
            |r| r.get(0),
        )?;
        let retries: i64 = db.query_row(
            "SELECT COUNT(*) FROM events WHERE summon=?1 AND kind='step.retry'",
            params![summon],
            |r| r.get(0),
        )?;
        Ok((petitions.max(0) as u64, retries.max(0) as u64))
    }
}
