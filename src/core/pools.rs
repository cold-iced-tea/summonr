//! Spending pools: standing cost budgets across runs, declared by the owner in
//! `config.yaml`. A root run draws from every pool that matches it; its cost
//! ceiling becomes the least of its own `mana.cost` and each pool's remainder,
//! and it reserves that ceiling until it ends. A pool only ever lowers a ceiling.
use super::*;

impl Core {
    /// Spent (by ended runs) and reserved (by running ones) in `pool` since `since`.
    /// An ended run that made no model request and paid no price spent nothing.
    /// One whose cost is otherwise unknown, or a pruned one, counts at its reservation.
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

    /// Draws a new root run from the pools that match it. Returns the run's cost
    /// ceiling (`None` when no pool applies) and what was drawn, for its start event.
    pub(crate) fn draw_pools(
        &self,
        summon: &str,
        ritual: &str,
        caller: &str,
        own_cap: Option<u64>,
    ) -> (Option<u64>, Vec<Value>) {
        let familiar = caller.strip_prefix("familiar:");
        let matching: Vec<_> = self
            .cfg
            .pools
            .iter()
            .filter(|(_, pool)| pool.applies(ritual, familiar))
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
            let (spent, reserved) = match Self::pool_usage(&db, name, now - window) {
                Ok(usage) => usage,
                Err(e) => {
                    self.persisted(Err(e));
                    (budget, 0)
                }
            };
            let remaining = budget.saturating_sub(spent.saturating_add(reserved));
            ceiling = Some(ceiling.map_or(remaining, |c| c.min(remaining)));
            seen.push((name.as_str(), budget, remaining));
        }
        let reserve = ceiling.unwrap_or(0);
        let mut draws = Vec::new();
        for (name, budget, remaining) in seen {
            self.persisted(db.execute(
                "INSERT OR REPLACE INTO pool_draws (summon, pool, reserved, at) VALUES (?1, ?2, ?3, ?4)",
                params![summon, name, reserve as i64, now],
            ));
            draws.push(json!({
                "pool": name,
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
            let (spent, reserved) = Self::pool_usage(&db, name, now - window as i64)
                .map_err(|e| RpcErr::new("storage", 1, e.to_string()))?;
            out.push(json!({
                "name": name,
                "budget_microusd": budget,
                "every": pool.every,
                "window_ms": window,
                "familiars": pool.familiars,
                "rituals": pool.rituals,
                "spent_microusd": spent,
                "reserved_microusd": reserved,
                "remaining_microusd": budget.saturating_sub(spent.saturating_add(reserved)),
            }));
        }
        Ok(Value::Array(out))
    }
}
