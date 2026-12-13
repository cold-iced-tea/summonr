use super::*;

/// One call at a time picks its number on the caller side.
static CALLING: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallArgs {
    pact: String,
    #[serde(default)]
    args: Map<String, Value>,
    #[serde(default)]
    idempotency_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallRef {
    pact: String,
    call: i64,
    #[serde(default)]
    wait_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Limit {
    pact: String,
    limits: crate::ritual::Mana,
}

fn lower_u(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

fn cleanup_time_ms(m: &ritual::Mana) -> Result<Option<u64>, String> {
    m.cleanup_time
        .as_deref()
        .map(crate::util::parse_duration)
        .transpose()
}

/// The stricter of two sets of limits, field by field.
fn stricter(a: &ritual::Mana, b: &ritual::Mana) -> Result<ritual::Mana, String> {
    let time = lower_u(a.time_ms()?, b.time_ms()?).map(|ms| format!("{ms}ms"));
    let cost = lower_u(a.cost_microusd()?, b.cost_microusd()?).map(crate::util::fmt_cost_microusd);
    let cleanup_time = lower_u(cleanup_time_ms(a)?, cleanup_time_ms(b)?).map(|ms| format!("{ms}ms"));
    Ok(ritual::Mana {
        tool_calls: lower_u(a.tool_calls, b.tool_calls),
        items: lower_u(a.items, b.items),
        requests: lower_u(a.requests, b.requests),
        tokens: lower_u(a.tokens, b.tokens),
        time,
        cost,
        cleanup_time,
    })
}

fn local_limits(raw: Option<String>) -> Result<ritual::Mana, String> {
    let limits: ritual::Mana = raw.as_deref().map(serde_json::from_str).transpose()
        .map_err(|e| e.to_string())?.unwrap_or_default();
    limits.time_ms()?;
    limits.cost_microusd()?;
    cleanup_time_ms(&limits)?;
    Ok(limits)
}

fn limited_totals(total: &pact::Totals) -> bool {
    total.requests.is_some()
        || total.tokens.is_some()
        || total.tool_calls.is_some()
        || total.cost.is_some()
}

fn remaining_mana(
    total: &pact::Totals,
    (_, requests, tokens, tool_calls, cost_microusd): (u64, u64, u64, u64, u64),
) -> ritual::Mana {
    let cost = total
        .cost_microusd()
        .ok()
        .flatten()
        .map(|limit| crate::util::fmt_cost_microusd(limit.saturating_sub(cost_microusd)));
    ritual::Mana {
        requests: total.requests.map(|limit| limit.saturating_sub(requests)),
        tokens: total.tokens.map(|limit| limit.saturating_sub(tokens)),
        tool_calls: total.tool_calls.map(|limit| limit.saturating_sub(tool_calls)),
        cost,
        ..ritual::Mana::default()
    }
}

#[derive(Default, Deserialize)]
struct PactUsage {
    requests: Option<u64>,
    tokens: Option<u64>,
    tool_calls: Option<u64>,
    cost_microusd: Option<u64>,
}

fn read_usage(raw: Option<String>) -> Result<PactUsage, RpcErr> {
    // Older delivered refusals stored JSON null for usage.
    raw.as_deref().map(serde_json::from_str::<Option<PactUsage>>).transpose()
        .map(|usage| usage.flatten().unwrap_or_default())
        .map_err(|e| RpcErr::storage(format!("invalid stored pact usage: {e}")))
}

/// Usage counted so far under a pact, from recorded calls.
pub(super) fn used(conn: &rusqlite::Connection, pact: &str) -> Result<(u64, u64, u64, u64, u64), RpcErr> {
    let mut q = conn.prepare("SELECT usage FROM pact_calls WHERE pact=?1")?;
    let rows = q.query_map(params![pact], |r| r.get::<_, Option<String>>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let (mut calls, mut requests, mut tokens, mut tool_calls, mut cost_microusd) = (0u64, 0u64, 0u64, 0u64, 0u64);
    for u in rows {
        calls = calls.saturating_add(1);
        let u = read_usage(u)?;
        requests = requests.saturating_add(u.requests.unwrap_or(0));
        tokens = tokens.saturating_add(u.tokens.unwrap_or(0));
        tool_calls = tool_calls.saturating_add(u.tool_calls.unwrap_or(0));
        cost_microusd = cost_microusd.saturating_add(u.cost_microusd.unwrap_or(0));
    }
    Ok((calls, requests, tokens, tool_calls, cost_microusd))
}

/// Why another call would exceed the pact's totals, if it would.
fn over_totals(t: &Terms, (calls, requests, tokens, tool_calls, cost_microusd): (u64, u64, u64, u64, u64)) -> Option<String> {
    let total = &t.ceilings.total;
    if total.calls.is_some_and(|c| calls >= c) {
        return Some(format!("the pact's ceiling of {} calls is reached", total.calls.unwrap()));
    }
    if total.requests.is_some_and(|c| requests >= c) {
        return Some(format!("the pact's ceiling of {} model requests is reached", total.requests.unwrap()));
    }
    if total.tokens.is_some_and(|c| tokens >= c) {
        return Some(format!("the pact's ceiling of {} tokens is reached", total.tokens.unwrap()));
    }
    if total.tool_calls.is_some_and(|c| tool_calls >= c) {
        return Some(format!("the pact's ceiling of {} tool calls is reached", total.tool_calls.unwrap()));
    }
    if let Ok(Some(limit)) = total.cost_microusd() {
        if cost_microusd >= limit {
            return Some(format!(
                "the pact's ceiling of {} total cost is reached",
                crate::util::fmt_cost_microusd(limit)
            ));
        }
    }
    None
}

fn expired(t: &Terms) -> bool {
    pact::expires_ms(&t.expires).map(|e| now_ms() > e).unwrap_or(true)
}

impl Core {
    /// Make a call under a pact this core is the caller of, as `caller`
    /// (empty for the owner, or `familiar:NAME`).
    pub(in crate::core) fn pact_call_as(self: &Arc<Self>, caller: &str, p: Value) -> Result<Value, RpcErr> {
        let CallArgs { pact, args, idempotency_key } = parse(p)?;
        let row = self.pact_row(&pact)?;
        if row.side != "caller" {
            return Err(RpcErr::invalid(format!("this core is the callee of `{}`; only the caller makes calls", row.name)));
        }
        if row.state != "agreed" {
            return Err(RpcErr::conflict(format!("pact `{}` is {}, not agreed", row.name, row.state)));
        }
        let t = terms_of(&self.db.lock().unwrap(), &row.id)?;
        if expired(&t) {
            return Err(RpcErr::conflict(format!("pact `{}` expired on {}", row.name, t.expires)));
        }
        for k in args.keys() {
            if t.fixed.contains_key(k) {
                return Err(RpcErr::invalid(format!("input `{k}` is fixed by the pact; a call cannot change it")));
            }
            if !t.inputs.contains(k) {
                return Err(RpcErr::invalid(format!("input `{k}` is not one this pact lets a call give (it allows {:?})", t.inputs)));
            }
        }
        let caller_principal = super::principal::require_principal()?;
        let asked_by = if !caller.is_empty() {
            caller.to_string()
        } else if matches!(caller_principal, super::principal::PrincipalId::Owner) {
            String::new()
        } else {
            caller_principal.to_string()
        };
        let _one = CALLING.lock().unwrap();
        if let Some(key) = &idempotency_key {
            let prior: Option<i64> = self
                .db
                .lock()
                .unwrap()
                .query_row("SELECT call FROM pact_calls WHERE pact=?1 AND asked_by=?2 AND idem=?3", params![row.id, asked_by, key], |r| r.get(0))
                .optional()?;
            if let Some(call) = prior {
                return Ok(json!({"pact": row.name, "call": call, "reused": true}));
            }
        }
        let call = {
            let db = self.db.lock().unwrap();
            if let Some(why) = over_totals(&t, used(&db, &row.id)?) {
                return Err(RpcErr::new("exhausted", 10, why));
            }
            let call: i64 = db.query_row("SELECT COALESCE(MAX(call), 0) + 1 FROM pact_calls WHERE pact=?1", params![row.id], |r| r.get(0))?;
            let deadline = now_ms().saturating_add(crate::util::parse_duration(&t.ceilings.deadline).unwrap_or(0).min(i64::MAX as u64) as i64);
            db.execute(
                "INSERT INTO pact_calls (pact, call, state, asked_by, deadline, idem) VALUES (?1, ?2, 'sent', ?3, ?4, ?5)",
                params![row.id, call, asked_by, deadline, idempotency_key],
            )?;
            call
        };
        let data = json!({"inputs": args, "idempotency_key": idempotency_key, "asked_by": asked_by});
        match self.caller_append(&row, Kind::Call, Some(call), data) {
            Ok(_) => Ok(json!({"pact": row.name, "call": call, "state": "sent"})),
            Err(e) if e.exit == 8 => Ok(json!({"pact": row.name, "call": call, "state": "queued", "note": e.message})),
            Err(e) => {
                self.db.lock().unwrap().execute("DELETE FROM pact_calls WHERE pact=?1 AND call=?2", params![row.id, call])?;
                Err(e)
            }
        }
    }

    /// A call's state and its entries; visibility is scoped via `Act::See`.
    pub(in crate::core) fn pact_call_status(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let who = super::principal::require_principal()?;
        let CallRef { pact, call, wait_ms } = parse(p)?;
        let row = self.pact_row(&pact)?;
        let deadline = Instant::now() + Duration::from_millis(wait_ms.unwrap_or(0).min(300_000));
        loop {
            if row.side == "caller" && wait_ms.is_some() {
                let _ = self.sync_pact(&row);
            }
            let status: Option<(String, Option<String>, Option<String>)> = self
                .db
                .lock()
                .unwrap()
                .query_row("SELECT state, asked_by, run FROM pact_calls WHERE pact=?1 AND call=?2", params![row.id, call], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let Some((state, asked_by, run)) = status.filter(|(_, by, _)| {
                if self.can_see_all(&who) {
                    true
                } else if row.side == "callee" {
                    self.principal_visible_to(&who, row.agreed_by.as_deref(), false)
                } else {
                    self.principal_visible_to(&who, by.as_deref(), true)
                }
            }) else {
                return Err(RpcErr::not_found(format!("no call {call} under `{}`", row.name)));
            };
            let final_state = matches!(state.as_str(), "accepted" | "rejected" | "closed");
            if final_state || Instant::now() >= deadline {
                let entries: Vec<Value> = thread_of(&self.db.lock().unwrap(), &row.id)?
                    .into_iter()
                    .filter(|(e, _)| e.call == Some(call))
                    .map(|(e, _)| json!({"n": e.n, "kind": e.kind, "by": e.by, "at": e.at, "data": e.data}))
                    .collect();
                return Ok(json!({"pact": row.name, "call": call, "state": state, "asked_by": asked_by, "run": run, "entries": entries}));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Tighten this side's per-call limits for a pact it is the callee of.
    pub(in crate::core) fn pact_limit(&self, p: Value) -> Result<Value, RpcErr> {
        let who = super::principal::require_principal()?;
        let Limit { pact, limits } = parse(p)?;
        let row = self.pact_row_visible(&who, &pact, true)?;
        if row.side != "callee" {
            return Err(RpcErr::invalid("only the callee sets local limits; the caller's limits are the pact's"));
        }
        self.db.tx(|tx| {
            let t = terms_of(tx, &row.id)?;
            let per = &t.ceilings.per_call;
            let existing_raw: Option<String> = tx.query_row(
                "SELECT local_limits FROM pacts WHERE id=?1",
                params![row.id],
                |r| r.get(0),
            )?;
            let existing = local_limits(existing_raw).map_err(RpcErr::storage)?;
            let new_time = limits.time_ms().map_err(RpcErr::invalid)?;
            let new_cost = limits.cost_microusd().map_err(RpcErr::invalid)?;
            let new_cleanup = cleanup_time_ms(&limits).map_err(RpcErr::invalid)?;
            let looser = |mine: Option<u64>, theirs: Option<u64>| matches!((mine, theirs), (Some(m), Some(p)) if m > p);
            if looser(limits.tool_calls, per.tool_calls)
                || looser(limits.items, per.items)
                || looser(limits.requests, per.requests)
                || looser(limits.tokens, per.tokens)
                || looser(new_time, per.time_ms().map_err(RpcErr::invalid)?)
                || looser(new_cost, per.cost_microusd().map_err(RpcErr::invalid)?)
                || looser(new_cleanup, cleanup_time_ms(per).map_err(RpcErr::invalid)?)
            {
                return Err(RpcErr::invalid("local limits may only tighten the pact's per-call ceilings; loosening needs a revised pact"));
            }
            let loosens_existing = |mine: Option<u64>, prev: Option<u64>| match (mine, prev) {
                (_, None) => false,
                (None, Some(_)) => true,
                (Some(m), Some(p)) => m > p,
            };
            if loosens_existing(limits.tool_calls, existing.tool_calls)
                || loosens_existing(limits.items, existing.items)
                || loosens_existing(limits.requests, existing.requests)
                || loosens_existing(limits.tokens, existing.tokens)
                || loosens_existing(new_time, existing.time_ms().map_err(RpcErr::storage)?)
                || loosens_existing(new_cost, existing.cost_microusd().map_err(RpcErr::storage)?)
                || loosens_existing(new_cleanup, cleanup_time_ms(&existing).map_err(RpcErr::storage)?)
            {
                return Err(RpcErr::invalid("local limits may only tighten existing local limits; clearing or loosening is refused"));
            }
            tx.execute("UPDATE pacts SET local_limits=?2 WHERE id=?1", params![row.id, serde_json::to_string(&limits).unwrap()])?;
            self.audit_mutation(tx, "pact.limit", &row.id, json!({"limits":limits}))?;
            Ok(())
        })?;
        Ok(json!({"pact": row.name, "limits": limits}))
    }

    /// Sign a delivery for `call` and record the call's new state.
    pub(in crate::core) fn deliver(self: &Arc<Self>, pact: &str, call: i64, data: Value) -> Result<(), RpcErr> {
        let usage = data.get("usage").map(Value::to_string);
        let closed = data["outcome"] != "returned" && data["held"].as_array().is_none_or(std::vec::Vec::is_empty);
        let s = self.db.tx(|tx| {
            let s = append_own(tx, &self.key, pact, Kind::Deliver, Some(call), data)?;
            tx.execute(
                "UPDATE pact_calls SET state=?3, usage=COALESCE(?4,usage) WHERE pact=?1 AND call=?2",
                params![pact, call, if closed { "closed" } else { "delivered" }, usage],
            )?;
            Ok(s)
        })?;
        self.push_to_peers_async(pact, s);
        Ok(())
    }

    /// The callee starts the pinned ritual for a call it has just stored.
    pub(super) fn start_call(self: &Arc<Self>, pact: &str, e: &Entry) -> Result<(), RpcErr> {
        let call = e.call.ok_or_else(|| RpcErr::invalid("a call entry needs a call number"))?;
        let row = self.pact_row(pact)?;
        let Some((t, limits, agreed_by)) = self.db.tx(|tx| {
            let t = terms_of(tx, pact)?;
            let (state, raw_limits, agreed_by) = tx.query_row(
                "SELECT state, local_limits, agreed_by FROM pacts WHERE id=?1",
                [pact],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)),
            )?;
            let so_far = used(tx, pact)?;
            let in_flight = limited_totals(&t.ceilings.total)
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pact_calls WHERE pact=?1 AND state='running')",
                    [pact],
                    |r| r.get::<_, bool>(0),
                )?;
            let deadline = now_ms().saturating_add(
                crate::util::parse_duration(&t.ceilings.deadline)
                    .map_err(RpcErr::invalid)?
                    .min(i64::MAX as u64) as i64,
            );
            let limits = if state != "agreed" {
                Err(format!("the pact is {state}, not agreed"))
            } else if expired(&t) {
                Err(format!("the pact expired on {}", t.expires))
            } else if in_flight {
                Err("another in-flight call is using the pact's shared resource budget".into())
            } else if let Some(why) = over_totals(&t, so_far) {
                Err(why)
            } else if let Some(k) = e.data["inputs"]
                .as_object()
                .into_iter()
                .flat_map(|inputs| inputs.keys())
                .find(|k| !t.inputs.contains(k))
            {
                Err(format!("input `{k}` is not one this pact lets a call give"))
            } else {
                local_limits(raw_limits)
                    .map_err(|e| format!("invalid local limits: {e}"))
                    .and_then(|local| {
                        let per_call = stricter(&t.ceilings.per_call, &local)?;
                        stricter(&per_call, &remaining_mana(&t.ceilings.total, so_far))
                    })
            };
            // Keep the budget reserved until the signed delivery commits. If
            // the run is interrupted, the reserved shares cover unknown usage.
            let reservation = limits
                .as_ref()
                .ok()
                .filter(|_| limited_totals(&t.ceilings.total))
                .map(|limits| {
                    json!({
                        "requests": limits.requests.filter(|_| t.ceilings.total.requests.is_some()),
                        "tokens": limits.tokens.filter(|_| t.ceilings.total.tokens.is_some()),
                        "tool_calls": limits.tool_calls.filter(|_| t.ceilings.total.tool_calls.is_some()),
                        "cost_microusd": limits.cost_microusd().ok().flatten().filter(|_| t.ceilings.total.cost.is_some()),
                    })
                    .to_string()
                });
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO pact_calls (pact, call, state, asked_by, deadline, usage) VALUES (?1, ?2, 'running', ?3, ?4, ?5)",
                params![pact, call, e.data["asked_by"].as_str(), deadline, reservation],
            )?;
            Ok((inserted > 0).then_some((t, limits, agreed_by)))
        })? else {
            return Ok(());
        };
        let limits = match limits {
            Ok(limits) => limits,
            Err(why) => return self.deliver(pact, call, json!({"outcome":"refused","error":why})),
        };
        let agreer = match agreed_by.as_deref().and_then(super::principal::PrincipalId::parse) {
            Some(p) if !matches!(p, super::principal::PrincipalId::Pact(_)) => p,
            _ => {
                return self.deliver(
                    pact,
                    call,
                    json!({"outcome": "refused", "error": "the pact has no valid recorded agreer", "usage": {}}),
                );
            }
        };
        let version: Option<u32> = self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT version FROM rituals WHERE name=?1 AND hash=?2", params![t.ritual.name, t.ritual.hash], |r| r.get(0))
            .optional()?;
        let Some(version) = version else {
            return self.deliver(pact, call, json!({"outcome": "refused", "error": "the pinned ritual version is no longer saved here", "usage": {}}));
        };
        let mut args = t.fixed.clone();
        args.extend(e.data["inputs"].as_object().cloned().unwrap_or_default());
        let spec = Spec {
            target: t.ritual.name.clone(),
            version: Some(version),
            args,
            caller: format!("pact:{}", row.name),
            expected_hash: Some(t.ritual.hash.clone()),
            limits,
            cwd: "/".into(),
            // Ties the run to this call before it starts, so a hold inside it
            // can find its pact; also makes a repeated call entry start nothing new.
            idempotency_key: Some(format!("pact:{pact}:{call}")),
            ..Spec::default()
        };
        let caller_key = match self.other_key(&t) {
            Ok(k) => k,
            Err(err) => {
                return self.deliver(
                    pact,
                    call,
                    json!({"outcome":"refused","error":err.message,"usage":{}}),
                );
            }
        };
        let _principal = super::principal::PrincipalGuard::enter(
            super::principal::PrincipalId::Pact(row.name.clone()),
        );
        let _counterparty_key = super::principal::CounterpartyKeyGuard::enter(caller_key);
        match self.invoke_spec(spec, None, Some(agreer)) {
            Ok(out) => {
                self.db
                    .lock()
                    .unwrap()
                    .execute("UPDATE pact_calls SET run=?3 WHERE pact=?1 AND call=?2", params![pact, call, out["summon"].as_str()])?;
                Ok(())
            }
            Err(err) => self.deliver(pact, call, json!({"outcome":"refused","error":err.message,"usage":{}})),
        }
    }
}

// --------------------------------------------------------------------- holds

/// What a petition filed under a pact call carries.
#[derive(Clone, Debug)]
pub(crate) struct PactTag {
    pub pact: String,
    pub call: i64,
    pub expires: i64,
}

/// Who must decide a pact petition.
#[derive(Clone, Debug)]
pub(crate) struct PactPart {
    pub pact: String,
    pub call: i64,
    pub needs_callee: bool,
    pub needs_caller: bool,
}

impl Core {
    /// For a step of a run started under a pact call: the call's tag, and
    /// (for the pinned ritual's own steps) the caller hold's condition.
    pub(crate) fn pact_hold_for(&self, run: &str, depth: u32, step: &str) -> Option<(PactTag, Option<Value>)> {
        let db = self.db.lock().unwrap();
        let mut root = run.to_string();
        for _ in 0..64 {
            let parent: Option<String> = db.query_row("SELECT parent FROM summons WHERE id=?1", params![root], |r| r.get(0)).optional().ok().flatten()?;
            match parent {
                Some(p) => root = p,
                None => break,
            }
        }
        let key: String = db
            .query_row("SELECT key FROM invocations WHERE summon=?1 AND caller LIKE 'pact:%' AND key LIKE 'pact:%'", params![root], |r| r.get(0))
            .optional()
            .ok()
            .flatten()?;
        let mut parts = key.splitn(3, ':').skip(1);
        let (pact, call) = (parts.next()?.to_string(), parts.next()?.parse::<i64>().ok()?);
        let expires: i64 = db.query_row("SELECT deadline FROM pact_calls WHERE pact=?1 AND call=?2", params![pact, call], |r| r.get(0)).ok()?;
        let terms = terms_of(&db, &pact).ok()?;
        let when = if depth == 0 { terms.held_by_caller.iter().find(|h| h.step == step).map(|h| h.when.clone()) } else { None };
        Some((PactTag { pact, call, expires }, when))
    }

    pub(crate) fn pact_part(&self, petition: &str) -> Result<Option<PactPart>, RpcErr> {
        #[allow(clippy::type_complexity)]
        let row: Option<(Option<String>, Option<i64>, bool, bool)> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT pact, pact_call, needs_callee, needs_caller FROM petitions WHERE id=?1",
                params![petition],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        Ok(match row {
            Some((Some(pact), Some(call), needs_callee, needs_caller)) => {
                Some(PactPart { pact, call, needs_callee, needs_caller })
            }
            _ => None,
        })
    }

    /// Callee: the caller's signed decision on a held action.
    pub(super) fn apply_caller_decision(self: &Arc<Self>, pact: &str, e: &Entry) -> Result<(), RpcErr> {
        self.expire_due(now_ms());
        let id = e.data["petition"].as_str().unwrap_or("").to_string();
        let permit = e.data["permit"].as_bool().unwrap_or(false);
        let part = self.pact_part(&id)?;
        let ours = part.as_ref().is_some_and(|p| p.pact == pact && Some(p.call) == e.call && p.needs_caller);
        let status: Option<String> = self.db.lock().unwrap().query_row("SELECT status FROM petitions WHERE id=?1", params![id], |r| r.get(0)).optional()?;
        if !ours || status.as_deref() != Some("pending") {
            // Too late (expired or already decided) or not this pact's: the
            // decision stays on the thread, and nothing is done.
            return Ok(());
        }
        let decide = requests::Decide {
            permit, unbound: e.data["unbound"] == true, all: false, ids: vec![id], ritual: None, through: None, correction: None,
        };
        self.petition_decide_as(decide, true).map(|_| ())
    }

    /// Caller: sign the owner's decision on a callee's held action and send it.
    pub(in crate::core) fn relay_decision(self: &Arc<Self>, pet: &Petition, permit: bool, unbound: bool) -> Result<Value, RpcErr> {
        let pact = pet.arguments["pact"].as_str().unwrap_or("").to_string();
        let call = pet.arguments["call"].as_i64();
        let row = self.pact_row(&pact)?;
        let n = self
            .db
            .lock()
            .unwrap()
            .execute("UPDATE petitions SET status='executing' WHERE id=?1 AND status='pending'", params![pet.id])?;
        if n != 1 {
            return Err(RpcErr::conflict("petition already claimed; nothing was decided"));
        }
        let data = json!({"petition": pet.arguments["petition"], "permit": permit, "decided_by": "owner", "unbound": unbound});
        let sent = match self.caller_append(&row, Kind::Decide, call, data) {
            Ok(s) => json!({"sent": s.hash}),
            Err(e) if e.exit == 8 => json!({"queued": e.message}),
            Err(e) => {
                self.db.lock().unwrap().execute("UPDATE petitions SET status='pending' WHERE id=?1", params![pet.id])?;
                return Err(e);
            }
        };
        let status = if permit { "applied" } else { "denied" };
        self.db
            .lock()
            .unwrap()
            .execute("UPDATE petitions SET status=?2, decided=?3, result=?4 WHERE id=?1", params![pet.id, status, now_ms(), sent.to_string()])?;
        self.pin_table.remove(&pet.id);
        Ok(json!({"id": pet.id, "status": status, "operation": pet.operation, "arguments": pet.arguments, "result": sent}))
    }

    /// Callee: once a pact petition is final, sign a settle entry for it.
    pub(in crate::core) fn settle_if_pact(&self, petition: &str) -> Result<(), RpcErr> {
        let Some(part) = self.pact_part(petition)? else { return Ok(()) };
        let (status, result): (String, Option<String>) = self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT status, result FROM petitions WHERE id=?1", params![petition], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if matches!(status.as_str(), "pending" | "executing") {
            return Ok(());
        }
        self.db.tx(|tx| {
            let delivered: i64 = tx.query_row(
                "SELECT COUNT(*) FROM pact_entries WHERE pact=?1 AND json_extract(bytes, '$.kind')='deliver' AND json_extract(bytes, '$.call')=?2",
                params![part.pact, part.call],
                |r| r.get(0),
            )?;
            if delivered == 0 {
                return Ok(());
            }
            let already: i64 = tx.query_row(
                "SELECT COUNT(*) FROM pact_entries WHERE pact=?1 AND json_extract(bytes, '$.kind')='settle' AND json_extract(bytes, '$.call')=?2 AND json_extract(bytes, '$.data.petition')=?3",
                params![part.pact, part.call, petition],
                |r| r.get(0),
            )?;
            if already > 0 {
                return Ok(());
            }
            let data = json!({"petition": petition, "state": status, "result_fp": sha256_hex(result.unwrap_or_default().as_bytes())});
            append_own(tx, &self.key, &part.pact, Kind::Settle, Some(part.call), data)?;
            let open: i64 = tx.query_row(
                "SELECT COUNT(*) FROM petitions WHERE pact=?1 AND pact_call=?2 AND status IN ('pending','executing')",
                params![part.pact, part.call],
                |r| r.get(0),
            )?;
            if open == 0 {
                let unapplied: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM petitions WHERE pact=?1 AND pact_call=?2 AND status != 'applied'",
                    params![part.pact, part.call],
                    |r| r.get(0),
                )?;
                let returned: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM pact_entries WHERE pact=?1 AND json_extract(bytes, '$.kind')='deliver' AND json_extract(bytes, '$.call')=?2 AND json_extract(bytes, '$.data.outcome')='returned'",
                    params![part.pact, part.call],
                    |r| r.get(0),
                )?;
                let next_state = if unapplied == 0 && returned > 0 { "settled" } else { "closed" };
                tx.execute(
                    "UPDATE pact_calls SET state=?3 WHERE pact=?1 AND call=?2 AND state='delivered'",
                    params![part.pact, part.call, next_state],
                )?;
            }
            Ok(())
        })
    }

    /// Callee: any pending pact petition past its call deadline expires; nothing is performed.
    pub(crate) fn expire_due(&self, now: i64) {
        let due: Vec<String> = {
            let db = self.db.lock().unwrap();
            let Ok(mut q) = db.prepare(
                "SELECT id FROM petitions WHERE pact IS NOT NULL AND status='pending' AND expires IS NOT NULL AND expires < ?1",
            ) else {
                return;
            };
            let Ok(rows) = q.query_map(params![now], |r| r.get(0)) else { return };
            rows.filter_map(Result::ok).collect()
        };
        for id in due {
            let n = self.db.lock().unwrap().execute(
                "UPDATE petitions SET status='expired', decided=?2, result=?3 WHERE id=?1 AND status='pending'",
                params![id, now, json!({"error": "the pact's deadline passed before the caller decided; nothing was done"}).to_string()],
            );
            if n == Ok(1) {
                self.pin_table.remove(&id);
                if let Err(e) = self.settle_if_pact(&id) {
                    eprintln!("pact: cannot settle expired petition {id}: {}", e.message);
                }
            }
        }
    }

    /// Find admissions interrupted between reserving the budget and recording a
    /// delivery. The invocation key is durable before the run thread starts.
    pub(crate) fn recover_pact_admissions(self: &Arc<Self>) -> Result<(), RpcErr> {
        let pending = {
            let db = self.db.lock().unwrap();
            let mut q = db.prepare(
                "SELECT c.pact, c.call, COALESCE(c.run,i.summon) FROM pact_calls c
                 JOIN pacts p ON p.id=c.pact
                 LEFT JOIN invocations i ON i.caller='pact:' || p.name AND i.key='pact:' || c.pact || ':' || c.call
                 WHERE p.side='callee' AND c.state='running'"
            )?;
            let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (pact, call, run) in pending {
            if let Some(run) = run {
                self.deliver_run(&pact, call, &run)?;
            } else {
                self.deliver(&pact, call, json!({
                    "outcome":"refused", "error":"the core stopped before starting the pact call", "usage":{}
                }))?;
            }
        }
        Ok(())
    }

    /// Callee: a run started for a call has ended; deliver it.
    pub(crate) fn on_run_end(self: &Arc<Self>, run: &str) {
        let call: Option<(String, i64)> =
            self.db.lock().unwrap().query_row("SELECT pact, call FROM pact_calls WHERE run=?1", params![run], |r| Ok((r.get(0)?, r.get(1)?))).optional().ok().flatten();
        // A run can end before its call row learns the run id; the
        // idempotency key ties them in that case.
        let call = call.or_else(|| {
            let key: String = self.db.lock().unwrap().query_row("SELECT key FROM invocations WHERE summon=?1 AND key LIKE 'pact:%'", params![run], |r| r.get(0)).ok()?;
            let mut parts = key.splitn(3, ':').skip(1);
            Some((parts.next()?.to_string(), parts.next()?.parse().ok()?))
        });
        let Some((pact, call)) = call else { return };
        if let Err(e) = self.deliver_run(&pact, call, run) {
            eprintln!("pact: cannot deliver call {call} of {pact}: {}", e.message);
        }
    }

    pub(super) fn deliver_run(self: &Arc<Self>, pact: &str, call: i64, run: &str) -> Result<(), RpcErr> {
        let delivered: i64 = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM pact_entries WHERE pact=?1 AND by=?2 AND json_extract(bytes, '$.kind')='deliver' AND json_extract(bytes, '$.call')=?3",
                params![pact, self.key.public().id(), call],
                |r| r.get(0),
            )?;
        if delivered > 0 {
            return Ok(());
        }
        #[allow(clippy::type_complexity)]
        let (outcome, result, error, requests, tokens, tool_calls, cost_microusd): (Option<String>, Option<String>, Option<String>, u64, u64, Option<u64>, Option<u64>) = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT outcome, result, error, requests, tokens, tool_calls, cost_microusd FROM summons WHERE id=?1",
                params![run],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )?;
        let epitaph: Option<(String, String, String)> =
            self.db.lock().unwrap().query_row("SELECT link, body, sig FROM epitaphs WHERE run=?1", params![run], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        let held: Vec<Value> = {
            let db = self.db.lock().unwrap();
            let mut q = db.prepare(
                "SELECT id, step, operation, arguments, needs_callee, needs_caller, digest, unbound FROM petitions WHERE pact=?1 AND pact_call=?2 ORDER BY created",
            )?;
            let rows = q.query_map(params![pact, call], |r| {
                let digest: Option<String> = r.get(6)?;
                Ok(json!({"petition": r.get::<_, String>(0)?, "step": r.get::<_, String>(1)?, "operation": r.get::<_, String>(2)?,
                    "arguments": serde_json::from_str::<Value>(&r.get::<_, String>(3)?).unwrap_or_default(),
                    "needs_callee": r.get::<_, bool>(4)?, "needs_caller": r.get::<_, bool>(5)?,
                    "digest": digest, "unbound": digest.is_none(), "requires_unbound": digest.is_none() && !r.get::<_, bool>(7)?}))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let reserved = if tool_calls.is_none() {
            let raw = self.db.lock().unwrap().query_row(
                "SELECT usage FROM pact_calls WHERE pact=?1 AND call=?2",
                params![pact, call],
                |row| row.get::<_, Option<String>>(0),
            )?;
            read_usage(raw)?
        } else {
            PactUsage::default()
        };
        let usage = json!({
            "requests": requests.max(reserved.requests.unwrap_or(0)),
            "tokens": tokens.max(reserved.tokens.unwrap_or(0)),
            "tool_calls": tool_calls.or(reserved.tool_calls).unwrap_or(0),
            "cost_microusd": cost_microusd.unwrap_or(0).max(reserved.cost_microusd.unwrap_or(0)),
        });
        let outcome = match outcome.as_deref() {
            Some("returned") => "returned",
            // Delivered as it was signed. An abstained run has no data to
            // deliver, so nothing reaches the caller's acceptance checks.
            Some("abstained") => "abstained",
            Some("exhausted") => "exhausted",
            _ => "failed",
        };
        let parse = |t: Option<String>| t.and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
        let result = if outcome == "abstained" { Value::Null } else { parse(result) };
        self.deliver(pact, call, json!({
            "outcome": outcome, "result": result, "error": parse(error), "run": run, "usage": usage, "held": held,
            "epitaph": epitaph.map(|(link, body, sig)| json!({"link": link, "body": body, "sig": sig})),
        }))?;
        // Holds decided or expired while the run was still going settle now.
        let ids: Vec<String> = held.iter().filter_map(|h| h["petition"].as_str().map(str::to_string)).collect();
        for id in ids {
            self.settle_if_pact(&id)?;
        }
        Ok(())
    }

    /// Caller: a delivery arrived. Record usage, and raise a local petition
    /// for every held action this side must decide.
    pub(super) fn on_delivered(self: &Arc<Self>, pact: &str, e: &Entry) -> Result<(), RpcErr> {
        let call = e.call.unwrap_or(0);
        let row = self.pact_row(pact)?;
        if row.side != "caller" {
            return Ok(());
        }
        let held = e.data["held"].as_array().cloned().unwrap_or_default();
        let closed = e.data["outcome"] != "returned" && held.is_empty();
        let state = if closed {
            "closed"
        } else if held.iter().any(|h| h["needs_caller"] == true) {
            "awaiting_decision"
        } else if held.is_empty() {
            "settled"
        } else {
            "delivered"
        };
        let db = self.db.lock().unwrap();
        db.execute("UPDATE pact_calls SET state=?3, usage=?4 WHERE pact=?1 AND call=?2", params![pact, call, state, e.data["usage"].to_string()])?;
        for h in held.iter().filter(|h| h["needs_caller"] == true) {
            let args = json!({"pact": pact, "call": call, "petition": h["petition"], "step": h["step"], "operation": h["operation"], "arguments": h["arguments"],
                "digest":h["digest"], "unbound":h["unbound"], "requires_unbound":h["requires_unbound"]});
            db.execute(
                "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, selection, because, status, created)
                 VALUES (?1, ?2, ?3, ?4, 'pact.decide', 'write', ?5, '[]', ?6, 'pending', ?7)",
                params![new_id("p"), format!("pact:{pact}:{call}"), row.name, h["step"].as_str().unwrap_or(""), args.to_string(),
                    json!({"pact": row.name, "call": call, "result": e.data["result"]}).to_string(), now_ms()],
            )?;
        }
        drop(db);
        if state == "settled" {
            self.maybe_accept(pact, call)?;
        }
        Ok(())
    }

    /// Caller: a held action settled on the callee.
    pub(super) fn on_settled(self: &Arc<Self>, pact: &str, e: &Entry) -> Result<(), RpcErr> {
        let row = self.pact_row(pact)?;
        if row.side != "caller" {
            return Ok(());
        }
        let theirs = e.data["petition"].as_str().unwrap_or("");
        let state = e.data["state"].as_str().unwrap_or("");
        let db = self.db.lock().unwrap();
        if !state.is_empty() {
            let settled_ids: Vec<String> = db
                .prepare("SELECT id FROM petitions WHERE operation='pact.decide' AND status='pending' AND json_extract(arguments, '$.petition')=?1 AND json_extract(arguments, '$.pact')=?2")
                .and_then(|mut st| {
                    st.query_map(params![theirs, pact], |r| r.get(0))?
                        .collect::<rusqlite::Result<Vec<String>>>()
                })
                .unwrap_or_default();
            db.execute(
                "UPDATE petitions SET status=?3, decided=?4 WHERE operation='pact.decide' AND status='pending' AND json_extract(arguments, '$.petition')=?1 AND json_extract(arguments, '$.pact')=?2",
                params![theirs, pact, state, now_ms()],
            )?;
            for sid in settled_ids {
                self.pin_table.remove(&sid);
            }
        }
        // Settled once every held action in the delivery has a settle entry.
        let call = e.call.unwrap_or(0);
        let thread = thread_of(&db, pact)?;
        let held = thread.iter().find(|(x, _)| x.kind == Kind::Deliver && x.call == Some(call)).map(|(x, _)| x.data["held"].as_array().map(std::vec::Vec::len).unwrap_or(0)).unwrap_or(0);
        let settled = thread.iter().filter(|(x, _)| x.kind == Kind::Settle && x.call == Some(call)).count();
        if settled >= held {
            let returned = thread.iter().any(|(x, _)| x.kind == Kind::Deliver && x.call == Some(call) && x.data["outcome"] == "returned");
            let all_applied = thread
                .iter()
                .filter(|(x, _)| x.kind == Kind::Settle && x.call == Some(call))
                .all(|(x, _)| x.data["state"] == "applied");
            let next = if returned && all_applied { "settled" } else { "closed" };
            db.execute("UPDATE pact_calls SET state=?3 WHERE pact=?1 AND call=?2 AND state IN ('delivered','awaiting_decision')", params![pact, call, next])?;
            drop(db);
            if returned && all_applied {
                self.maybe_accept(pact, call)?;
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ polling

/// The next wait between polls: back to 15 s after a change, doubling to at
/// most 5 min while nothing changes.
pub(crate) fn next_poll_ms(current: u64, changed: bool) -> u64 {
    if changed {
        15_000
    } else {
        (current * 2).clamp(15_000, 300_000)
    }
}

impl Core {
    /// While serving: sync caller-side pacts with open calls or waiting
    /// entries, and expire caller holds that are past their deadline.
    pub(in crate::core) fn pact_poller(self: Arc<Self>) {
        let mut wait = 15_000u64;
        while !self.stop.load(Ordering::SeqCst) {
            let until = Instant::now() + Duration::from_millis(wait);
            while Instant::now() < until && !self.stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(200));
            }
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            self.expire_due(now_ms());
            let count = |db: &rusqlite::Connection| db.query_row("SELECT COUNT(*) FROM pact_entries", [], |r| r.get::<_, i64>(0)).unwrap_or(0);
            let busy: i64 = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM pact_outbox) + (SELECT COUNT(*) FROM pacts p WHERE p.side='caller' AND (p.state='offered'
                       OR EXISTS (SELECT 1 FROM pact_calls c WHERE c.pact=p.id AND c.state NOT IN ('accepted','rejected','closed'))))",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if busy == 0 {
                wait = next_poll_ms(wait, false);
                continue;
            }
            let before = count(&self.db.lock().unwrap());
            let _ = self.pact_poll();
            let after = count(&self.db.lock().unwrap());
            wait = next_poll_ms(wait, after != before);
        }
    }
}

// --------------------------------------------------------------- acceptance

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecideDelivery {
    pact: String,
    call: i64,
    #[serde(default)]
    reason: Option<String>,
}

fn short(text: &str) -> String {
    if text.chars().count() > 500 { format!("{}…", text.chars().take(500).collect::<String>()) } else { text.to_string() }
}

impl Core {
    /// The pact's checks on a delivered result: the ritual's return schema,
    /// then the acceptance ritual. Never fails; a problem is a "no".
    pub(crate) fn acceptance_checks(self: &Arc<Self>, t: &Terms, schema: Option<&Value>, result: &Value) -> Value {
        let mut out = json!({"accept": true, "reason": "no checks are set", "schema": null, "ritual": null});
        if t.checks.schema {
            let checked = match schema {
                Some(s) => crate::ritual::check_schema(s, result, "result"),
                None => Err("the ritual declares no return schema to check against".into()),
            };
            match checked {
                Ok(()) => {
                    out["schema"] = json!({"ok": true});
                    out["reason"] = json!("the result matches the ritual's return schema");
                }
                Err(e) => {
                    out["schema"] = json!({"ok": false, "error": short(&e)});
                    out["accept"] = json!(false);
                    out["reason"] = json!(format!("the result does not match the ritual's return schema: {}", short(&e)));
                    return out;
                }
            }
        }
        if t.checks.ritual.is_some() {
            let (accept, reason) = match self.run_acceptance(t, result) {
                Ok(v) => v,
                Err(e) => (false, format!("the acceptance ritual could not judge this delivery: {}", short(&e))),
            };
            out["ritual"] = json!({"accept": accept, "reason": reason});
            out["accept"] = json!(accept);
            out["reason"] = json!(reason);
        }
        out
    }

    /// Run the caller's acceptance ritual from the source in the terms.
    pub(in crate::core) fn run_acceptance(self: &Arc<Self>, t: &Terms, result: &Value) -> Result<(bool, String), String> {
        let principal = super::principal::require_principal().map_err(|e| e.message)?;
        let r = t.checks.ritual.as_ref().ok_or("no acceptance ritual")?;
        let def = crate::ritual::parse_file(&r.source)?;
        if crate::ritual::content_hash(&def) != r.hash {
            return Err("its source does not match the pinned hash".into());
        }
        if !result.is_object() {
            return Err("the delivered result is not an object".into());
        }
        let def = self.prepare_inline(def, &self.resolver()).map_err(|e| e.message)?.def;
        let caller = match &principal {
            super::principal::PrincipalId::Owner => String::new(),
            other => other.to_string(),
        };
        let spec = Spec {
            target: def.ritual.clone(),
            args: Map::from_iter([("delivery".into(), result.clone())]),
            caller,
            expected_hash: Some(r.hash.clone()),
            ..Spec::default()
        };
        let started = self
            .invoke_spec(spec, Some(def), None)
            .map_err(|e| e.message)?;
        let done = self.wait(json!({"summon": started["summon"], "timeout_ms": 120_000})).map_err(|e| e.message)?;
        if done["outcome"] != "returned" {
            return Err(format!("it ended {}: {}", done["outcome"], done["error"]));
        }
        let accept = done["result"]["accept"].as_bool().ok_or("it did not return a boolean `accept`")?;
        let reason = done["result"]["reason"].as_str().unwrap_or("").to_string();
        Ok((accept, short(&reason)))
    }

    /// Caller: a delivery is settled; judge it, or ask the owner to.
    pub(in crate::core) fn maybe_accept(self: &Arc<Self>, pact: &str, call: i64) -> Result<(), RpcErr> {
        let row = self.pact_row(pact)?;
        let (t, thread) = {
            let db = self.db.lock().unwrap();
            (terms_of(&db, pact)?, thread_of(&db, pact)?)
        };
        if thread.iter().any(|(e, _)| e.call == Some(call) && matches!(e.kind, Kind::Accept | Kind::Reject)) {
            return Ok(());
        }
        let asked: i64 = self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM petitions WHERE operation='pact.accept' AND summon=?1", params![format!("pact:{pact}:{call}")], |r| r.get(0))?;
        if asked > 0 {
            return Ok(());
        }
        let Some((delivery, _)) = thread.iter().find(|(e, _)| e.kind == Kind::Deliver && e.call == Some(call)) else { return Ok(()) };
        let schema = thread.iter().find_map(|(e, _)| e.data["rehearsal"]["output_schema"].as_object().map(|o| Value::Object(o.clone())));
        let result = delivery.data["result"].clone();
        let asked_by: Option<String> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT asked_by FROM pact_calls WHERE pact=?1 AND call=?2",
                params![pact, call],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let caller_principal = match asked_by.as_deref() {
            Some("" | "owner") => super::principal::PrincipalId::Owner,
            Some(raw) => super::principal::PrincipalId::parse(raw)
                .ok_or_else(|| RpcErr::new("not_authorized", 4, format!("unparseable call principal `{raw}`")))?,
            None => return Err(RpcErr::new("not_authorized", 4, "pact call has no recorded principal")),
        };
        let _principal = super::principal::PrincipalGuard::enter(caller_principal);
        let checks = self.acceptance_checks(&t, schema.as_ref(), &result);
        match t.accept {
            pact::AcceptMode::Checks => {
                let accept = checks["accept"] == true;
                let data = json!({"decided_by": "checks", "reason": checks["reason"], "checks": checks});
                let kind = if accept { Kind::Accept } else { Kind::Reject };
                let state = if accept { "accepted" } else { "rejected" };
                match self.caller_append(&row, kind, Some(call), data) {
                    Ok(_) => {
                        self.db.lock().unwrap().execute("UPDATE pact_calls SET state=?3 WHERE pact=?1 AND call=?2", params![pact, call, state])?;
                        Ok(())
                    }
                    Err(e) if e.exit == 8 => Ok(()),
                    Err(e) => Err(e),
                }
            }
            pact::AcceptMode::Owner => {
                self.db
                    .lock()
                    .unwrap()
                    .execute(
                        "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, selection, because, status, created)
                         VALUES (?1, ?2, ?3, 'accept', 'pact.accept', 'write', ?4, '[]', ?5, 'pending', ?6)",
                        params![new_id("p"), format!("pact:{pact}:{call}"), row.name, json!({"pact": pact, "call": call}).to_string(),
                            json!({"pact": row.name, "call": call, "result": result, "checks": checks}).to_string(), now_ms()],
                    )?;
                Ok(())
            }
        }
    }

    /// Owner: accept or reject a delivered call (`pact accept` / `pact reject`).
    pub(in crate::core) fn pact_decide_delivery(self: &Arc<Self>, p: Value, accept: bool) -> Result<Value, RpcErr> {
        let DecideDelivery { pact, call, reason } = parse(p)?;
        let row = self.pact_row(&pact)?;
        let pet = self
            .petitions(&requests::Petitions::default())?
            .into_iter()
            .find(|x| x.operation == "pact.accept" && x.summon == format!("pact:{}:{call}", row.id))
            .ok_or_else(|| RpcErr::conflict(format!("call {call} under `{}` is not waiting for acceptance", row.name)))?;
        self.decide_delivery(&pet, accept, reason)
    }

    /// Sign the owner's acceptance or rejection of a delivery and send it.
    pub(in crate::core) fn decide_delivery(self: &Arc<Self>, pet: &Petition, accept: bool, reason: Option<String>) -> Result<Value, RpcErr> {
        let pact = pet.arguments["pact"].as_str().unwrap_or("").to_string();
        let call = pet.arguments["call"].as_i64().unwrap_or(0);
        let row = self.pact_row(&pact)?;
        let n = self.db.lock().unwrap().execute("UPDATE petitions SET status='executing' WHERE id=?1 AND status='pending'", params![pet.id])?;
        if n != 1 {
            return Err(RpcErr::conflict("this delivery was already decided"));
        }
        let reason = reason.unwrap_or_else(|| if accept { "accepted by the owner".into() } else { "rejected by the owner".into() });
        let data = json!({"decided_by": "owner", "reason": reason, "checks": pet.because["checks"]});
        let sent = match self.caller_append(&row, if accept { Kind::Accept } else { Kind::Reject }, Some(call), data) {
            Ok(s) => json!({"sent": s.hash}),
            Err(e) if e.exit == 8 => json!({"queued": e.message}),
            Err(e) => {
                self.db.lock().unwrap().execute("UPDATE petitions SET status='pending' WHERE id=?1", params![pet.id])?;
                return Err(e);
            }
        };
        let (status, state) = if accept { ("applied", "accepted") } else { ("denied", "rejected") };
        let db = self.db.lock().unwrap();
        db.execute("UPDATE petitions SET status=?2, decided=?3, result=?4 WHERE id=?1", params![pet.id, status, now_ms(), sent.to_string()])?;
        self.pin_table.remove(&pet.id);
        db.execute("UPDATE pact_calls SET state=?3 WHERE pact=?1 AND call=?2", params![pact, call, state])?;
        Ok(json!({"id": pet.id, "pact": row.name, "call": call, "status": status, "state": state, "result": sent}))
    }
}

