//! Interactive manual summon sessions: `summon`, `soul`, `bind`, `imbue`,
//! `bid`, `lethe`, and `inscribe` from a live session.
use super::*;
use crate::exec;
use crate::ritual::BindingDecl;
use std::time::Duration;

fn parse_setting_val(s: &str) -> Value {
    if s == "true" {
        json!(true)
    } else if s == "false" {
        json!(false)
    } else if let Ok(n) = s.parse::<i64>() {
        json!(n)
    } else if let Ok(f) = s.parse::<f64>() {
        if f.is_finite() {
            json!(f)
        } else {
            json!(s)
        }
    } else {
        json!(s)
    }
}

#[derive(Clone)]
struct SessionRow {
    id: String,
    name: Option<String>,
    model: Option<String>,
    system_prompt: String,
    settings: BTreeMap<String, Value>,
    mana: Mana,
    bindings: BTreeMap<String, BindingDecl>,
    turns: Vec<Value>,
    used_requests: u64,
    used_tokens: u64,
    used_cost_microusd: u64,
    status: String,
    created: i64,
    ended: Option<i64>,
    owner: String,
    usage_unknown: bool,
    cost_unknown: bool,
}

fn session_principal() -> Result<String, RpcErr> {
    Ok(principal::require_principal()?.to_string())
}

fn tighten_limit<T>(
    current: &mut Option<T>, proposed: Option<T>, name: &str,
    amount: impl Fn(&T) -> Result<u64, String>,
) -> Result<(), RpcErr> {
    if let Some(proposed) = proposed {
        let cap = amount(&proposed).map_err(RpcErr::invalid)?;
        if let Some(old) = current {
            if cap > amount(old).map_err(RpcErr::invalid)? {
                return Err(RpcErr::invalid(format!("imbue can only tighten session mana.{name}")));
            }
        }
        *current = Some(proposed);
    }
    Ok(())
}

fn tighten_mana(current: &mut Mana, proposed: Mana) -> Result<(), RpcErr> {
    for (name, old, new) in [
        ("requests", &mut current.requests, proposed.requests),
        ("tokens", &mut current.tokens, proposed.tokens),
        ("tool_calls", &mut current.tool_calls, proposed.tool_calls),
        ("items", &mut current.items, proposed.items),
    ] {
        tighten_limit(old, new, name, |n| Ok(*n))?;
    }
    tighten_limit(&mut current.time, proposed.time, "time", |s| crate::util::parse_duration(s))?;
    tighten_limit(&mut current.cleanup_time, proposed.cleanup_time, "cleanup_time", |s| crate::util::parse_duration(s))?;
    tighten_limit(&mut current.cost, proposed.cost, "cost", |s| crate::util::parse_cost_microusd(s))
}

impl Core {
    fn session_lock(&self, id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.session_locks.lock().unwrap();
        // Weak entries are live while a request holds or is waiting on the lock.
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(id).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(id.to_owned(), Arc::downgrade(&lock));
        lock
    }

    fn load_session(&self, id: &str) -> Result<SessionRow, RpcErr> {
        let db = self.db.lock().unwrap();
        let row = db
            .query_row(
                "SELECT id, name, model, system_prompt, settings, essence, bindings, turns,
                        used_requests, used_tokens, status, created, ended, used_cost_microusd,
                        owner, usage_unknown, cost_unknown FROM sessions WHERE id=?1",
                params![id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, i64>(8)?,
                        r.get::<_, i64>(9)?,
                        r.get::<_, String>(10)?,
                        r.get::<_, i64>(11)?,
                        r.get::<_, Option<i64>>(12)?,
                        r.get::<_, i64>(13)?,
                        r.get::<_, String>(14)?,
                        r.get::<_, bool>(15)?,
                        r.get::<_, bool>(16)?,
                    ))
                },
            )
            .optional()
            .map_err(storage_error)?
            .ok_or_else(|| RpcErr::not_found(format!("no live summon session `{id}`")))?;
        let caller = session_principal()?;
        let row_owner = if row.14 == "local:owner" {
            "owner"
        } else {
            row.14.as_str()
        };
        if row_owner != caller {
            return Err(RpcErr::new("not_authorized", 4, "this session belongs to another principal"));
        }
        Ok(SessionRow {
            id: row.0,
            name: row.1,
            model: row.2,
            system_prompt: row.3,
            settings: serde_json::from_str(&row.4).map_err(|e| RpcErr::storage(e.to_string()))?,
            mana: serde_json::from_str(&row.5).map_err(|e| RpcErr::storage(e.to_string()))?,
            bindings: serde_json::from_str(&row.6).map_err(|e| RpcErr::storage(e.to_string()))?,
            turns: serde_json::from_str(&row.7).map_err(|e| RpcErr::storage(e.to_string()))?,
            used_requests: row.8.max(0) as u64,
            used_tokens: row.9.max(0) as u64,
            used_cost_microusd: row.13.max(0) as u64,
            status: row.10,
            created: row.11,
            ended: row.12,
            owner: row.14,
            usage_unknown: row.15,
            cost_unknown: row.16,
        })
    }

    fn require_open(s: &SessionRow) -> Result<(), RpcErr> {
        if s.status != "open" {
            return Err(RpcErr::conflict(format!(
                "session `{}` is already closed",
                s.id
            )));
        }
        Ok(())
    }

    fn session_json(s: &SessionRow) -> Value {
        json!({
            "session": s.id,
            "owner": s.owner,
            "name": s.name,
            "model": s.model,
            "system_prompt": s.system_prompt,
            "settings": s.settings,
            "mana": s.mana,
            "bindings": s.bindings.keys().collect::<Vec<_>>(),
            "turn_count": s.turns.len(),
            "turns": s.turns,
            "used_requests": s.used_requests,
            "used_tokens": s.used_tokens,
            "used_cost_microusd": s.used_cost_microusd,
            "usage_unknown": s.usage_unknown,
            "cost_unknown": s.cost_unknown,
            "status": s.status,
            "created": s.created,
            "ended": s.ended,
        })
    }

    pub(super) fn session_open(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::SessionOpen = decode(p)?;
        let id = new_id("m");
        let owner = session_principal()?;
        let model = p.model;
        let mut settings = BTreeMap::new();
        for (k, v) in p.settings {
            settings.insert(k, parse_setting_val(&v));
        }
        let now = now_ms();
        let settings_s = serde_json::to_string(&settings).unwrap();
        let mut mana = Mana::default();
        tighten_mana(&mut mana, p.mana)?;
        let mana_s = serde_json::to_string(&mana).unwrap();
        self.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO sessions (id, name, model, settings, essence, created, owner, status) VALUES (?1,?2,?3,?4,?5,?6,?7,'open')",
                params![id, p.name, model, settings_s, mana_s, now, owner],
            )
            .map_err(storage_error)?;
        Ok(json!({
            "session": id,
            "owner": owner,
            "name": p.name,
            "model": model,
            "mana": mana,
            "status": "open",
        }))
    }

    pub(super) fn session_list(&self, p: Value) -> Result<Value, RpcErr> {
        let _: requests::Empty = decode(p)?;
        let caller = session_principal()?;
        let db = self.db.lock().unwrap();
        let (sql, bind): (&str, Vec<String>) = if caller == "owner" {
            (
                "SELECT id, name, model, status, used_requests, used_tokens, created, ended FROM sessions WHERE owner IN ('owner', 'local:owner') ORDER BY created DESC LIMIT 100",
                Vec::new(),
            )
        } else {
            (
                "SELECT id, name, model, status, used_requests, used_tokens, created, ended FROM sessions WHERE owner=?1 ORDER BY created DESC LIMIT 100",
                vec![caller],
            )
        };
        let mut q = db.prepare(sql).map_err(storage_error)?;
        let rows = q
            .query_map(rusqlite::params_from_iter(bind), |r| {
                Ok(json!({
                    "session": r.get::<_, String>(0)?,
                    "name": r.get::<_, Option<String>>(1)?,
                    "model": r.get::<_, Option<String>>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "used_requests": r.get::<_, i64>(4)?,
                    "used_tokens": r.get::<_, i64>(5)?,
                    "created": r.get::<_, i64>(6)?,
                    "ended": r.get::<_, Option<i64>>(7)?,
                }))
            })
            .map_err(storage_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_error)?;
        Ok(Value::Array(rows))
    }

    pub(super) fn session_get(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::SessionId = decode(p)?;
        let s = self.load_session(&p.session)?;
        Ok(Self::session_json(&s))
    }

    pub(super) fn session_close(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::SessionId = decode(p)?;
        let lock = self.session_lock(&p.session);
        let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let s = self.load_session(&p.session)?;
        Self::require_open(&s)?;
        let ended = now_ms();
        self.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE sessions SET status='closed', ended=?2 WHERE id=?1",
                params![s.id, ended],
            )
            .map_err(storage_error)?;
        Ok(json!({"session": s.id, "status": "closed", "ended": ended}))
    }

    pub(super) fn session_soul(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::SessionSoul = decode(p)?;
        let lock = self.session_lock(&p.session);
        let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let s = self.load_session(&p.session)?;
        Self::require_open(&s)?;
        self.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE sessions SET system_prompt=?2 WHERE id=?1",
                params![s.id, p.text],
            )
            .map_err(storage_error)?;
        Ok(json!({"session": s.id, "system_prompt": p.text}))
    }

    pub(super) fn session_bind(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::SessionBind = decode(p)?;
        let lock = self.session_lock(&p.session);
        let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut s = self.load_session(&p.session)?;
        Self::require_open(&s)?;
        let hash = sha256_hex(p.text.as_bytes());
        let doc = p.document.unwrap_or_else(|| format!("inline:{}", p.name));
        s.bindings.insert(
            p.name.clone(),
            BindingDecl {
                document: Some(doc.clone()),
                hash: Some(hash.clone()),
                content: Some(p.text),
            },
        );
        let raw = serde_json::to_string(&s.bindings).unwrap();
        self.db
            .lock()
            .unwrap()
            .execute("UPDATE sessions SET bindings=?2 WHERE id=?1", params![s.id, raw])
            .map_err(storage_error)?;
        Ok(json!({"session": s.id, "binding": p.name, "document": doc, "hash": hash}))
    }

    pub(super) fn session_imbue(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::SessionImbue = decode(p)?;
        let lock = self.session_lock(&p.session);
        let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut s = self.load_session(&p.session)?;
        Self::require_open(&s)?;
        if let Some(m) = p.model {
            if m.trim().is_empty() {
                return Err(RpcErr::invalid("model must not be empty"));
            }
            s.model = Some(m);
        }
        for (k, v) in p.settings {
            if matches!(k.as_str(), "requests" | "tokens" | "cost" | "time" | "tool_calls" | "items") {
                return Err(RpcErr::invalid(format!(
                    "`{k}` is a mana limit, not a model setting; pass it under `given {k}=...` (`--arg {k}=...`)"
                )));
            }
            s.settings.insert(k, parse_setting_val(&v));
        }
        if let Some(e) = p.mana {
            tighten_mana(&mut s.mana, e)?;
        }
        let settings_s = serde_json::to_string(&s.settings).unwrap();
        let mana_s = serde_json::to_string(&s.mana).unwrap();
        self.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE sessions SET model=?2, settings=?3, essence=?4 WHERE id=?1",
                params![s.id, s.model, settings_s, mana_s],
            )
            .map_err(storage_error)?;
        Ok(json!({"session": s.id, "model": s.model, "settings": s.settings, "mana": s.mana}))
    }

    pub(super) fn session_bid(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::SessionBid = decode(p)?;
        let lock = self.session_lock(&p.session);
        let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut s = self.load_session(&p.session)?;
        Self::require_open(&s)?;
        let model = s.model.clone().ok_or_else(|| {
            RpcErr::invalid("session has no model; pass `--model` on `summon`")
        })?;
        let who = principal::require_principal()?;
        backend::split_model(&model).map_err(|e| RpcErr::new("failed", 11, e))?;
        if let Err(err) = self.authorize(
            &who,
            &principal::Act::Model {
                ritual: "",
                model: &model,
            },
        ) {
            let action = match self.org_mode() {
                Ok(super::org::OrgMode::Off | super::org::OrgMode::Initialized) => {
                    "rbac.reagent_denied"
                }
                _ => "org.denied",
            };
            self.record_audit_as(
                &who.to_string(),
                action,
                &format!("model:{model}"),
                "denied",
                json!({"model": model, "context": {"session": s.id}, "reason": err.message}),
            );
            return Err(RpcErr::new(
                &err.code,
                err.exit,
                format!("not permitted to invoke `model.{model}`: {}", err.message),
            ));
        }
        let usage_capped = s.mana.tokens.is_some() || s.mana.cost.is_some();
        if (s.usage_unknown && usage_capped) || (s.cost_unknown && s.mana.cost.is_some()) {
            return Err(RpcErr::new("exhausted", 10, "session token/cost mana cannot be checked after unreported usage"));
        }
        if let Some(max_req) = s.mana.requests {
            if s.used_requests >= max_req {
                return Err(RpcErr::new(
                    "exhausted",
                    10,
                    format!("session request mana exhausted ({}/{})", s.used_requests, max_req),
                ));
            }
        }
        if let Some(max_tok) = s.mana.tokens {
            if s.used_tokens >= max_tok {
                return Err(RpcErr::new(
                    "exhausted",
                    10,
                    format!("session token mana exhausted ({}/{})", s.used_tokens, max_tok),
                ));
            }
        }
        let max_cost_microusd = s
            .mana
            .cost
            .as_deref()
            .map(crate::util::parse_cost_microusd)
            .transpose()
            .map_err(RpcErr::invalid)?;
        let pricing = self.cfg.price_for(&model);
        if let Some(max_cost) = max_cost_microusd {
            if pricing.is_none() {
                return Err(RpcErr::new(
                    "failed",
                    11,
                    format!("model `{model}` has no entry in config.yaml `pricing:` and this session has a cost limit"),
                ));
            }
            if s.used_cost_microusd >= max_cost {
                return Err(RpcErr::new(
                    "exhausted",
                    10,
                    format!(
                        "session cost mana exhausted ({}/{})",
                        crate::util::fmt_cost_microusd(s.used_cost_microusd),
                        crate::util::fmt_cost_microusd(max_cost)
                    ),
                ));
            }
        }
        let timeout = if let Some(ref t) = s.mana.time {
            let ms = crate::util::parse_duration(t).map_err(RpcErr::invalid)?;
            let elapsed = (now_ms() - s.created).max(0) as u64;
            if elapsed >= ms {
                return Err(RpcErr::new("exhausted", 10, "session time mana exhausted"));
            }
            Some(Duration::from_millis(ms - elapsed))
        } else {
            None
        };
        let pool_ritual = format!("session:{}", s.id);
        let pool_caller = who.to_string();
        self.check_pools_admissible(&pool_ritual, &pool_caller, crate::util::PoolKind::Production)?;
        let own_caps = super::pools::PoolCaps {
            cost_microusd: max_cost_microusd.map(|m| m.saturating_sub(s.used_cost_microusd)),
            tokens: s.mana.tokens.map(|m| m.saturating_sub(s.used_tokens)),
            requests: s.mana.requests.map(|m| m.saturating_sub(s.used_requests)),
            time_ms: timeout.map(|d| d.as_millis() as u64),
        };
        let draw_id = format!("session:{}:turn:{}", s.id, s.used_requests + 1);
        let (pool_caps, _pool_draws) = self.draw_pools_caps(
            &draw_id,
            &pool_ritual,
            "",
            &pool_caller,
            own_caps,
            crate::util::PoolKind::Production,
        );
        if pool_caps.cost_microusd.is_some() && pricing.is_none() {
            self.release_pool_draws(&draw_id);
            return Err(RpcErr::new(
                "failed",
                11,
                format!("model `{model}` has no entry in config.yaml `pricing:` and a matching spending pool has a cost limit"),
            ));
        }
        if pool_caps.requests == Some(0) {
            self.release_pool_draws(&draw_id);
            return Err(RpcErr::new(
                "exhausted",
                10,
                "spending pool request budget exhausted",
            ));
        }
        if pool_caps.tokens == Some(0) {
            self.release_pool_draws(&draw_id);
            return Err(RpcErr::new(
                "exhausted",
                10,
                "spending pool token budget exhausted",
            ));
        }
        if pool_caps.cost_microusd == Some(0) {
            self.release_pool_draws(&draw_id);
            return Err(RpcErr::new(
                "exhausted",
                10,
                "spending pool cost budget exhausted",
            ));
        }
        if pool_caps.time_ms == Some(0) {
            self.release_pool_draws(&draw_id);
            return Err(RpcErr::new(
                "exhausted",
                10,
                "spending pool time budget exhausted",
            ));
        }
        let effective_timeout = match (timeout, pool_caps.time_ms) {
            (Some(a), Some(b)) => Some(a.min(Duration::from_millis(b))),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(Duration::from_millis(b)),
            (None, None) => None,
        };
        let effective_usage_capped =
            usage_capped || pool_caps.tokens.is_some() || pool_caps.cost_microusd.is_some();

        let schema = match p.schema {
            Some(sc) => {
                let expanded = match ritual::expand_schema(sc) {
                    Ok(v) => v,
                    Err(e) => {
                        self.release_pool_draws(&draw_id);
                        return Err(RpcErr::invalid(e));
                    }
                };
                let inlined = match crate::schema::inline_refs(&expanded) {
                    Ok(v) => v,
                    Err(e) => {
                        self.release_pool_draws(&draw_id);
                        return Err(RpcErr::invalid(e));
                    }
                };
                Some(inlined)
            }
            None => None,
        };
        let mut system_parts = Vec::new();
        if !s.system_prompt.trim().is_empty() {
            system_parts.push(s.system_prompt.clone());
        }
        for (name, b) in &s.bindings {
            if let Some(content) = &b.content {
                system_parts.push(format!("[binding {name}]\n{content}"));
            }
        }
        let system = system_parts.join("\n\n");
        let mut user_parts = Vec::new();
        for t in &s.turns {
            if let (Some(u), Some(a)) = (t["prompt"].as_str(), t["content"].as_str()) {
                let mut block = format!("User: {u}\nAssistant: {a}");
                if let Some(m) = t["meter"].as_str() {
                    block.push('\n');
                    block.push_str(m);
                }
                user_parts.push(block);
            }
        }
        user_parts.push(p.prompt.clone());
        let user = if s.turns.is_empty() {
            p.prompt.clone()
        } else {
            user_parts.join("\n\n")
        };
        let remaining_tokens = match (
            s.mana.tokens.map(|m| m.saturating_sub(s.used_tokens)),
            pool_caps.tokens,
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let Some((estimated, remaining)) = exec::estimated_prompt_overrun(&system, &user, remaining_tokens) {
            self.release_pool_draws(&draw_id);
            return Err(RpcErr::new("exhausted", 10, format!(
                "estimated prompt size (~{estimated} tokens) exceeds remaining session/pool token budget ({remaining})"
            )));
        }

        let cap = backend::model_generation_cap(&self.cfg, &model, &s.settings, remaining_tokens)
            .ok()
            .flatten();
        let schema_mode = backend::split_model(&model)
            .ok()
            .and_then(|(p, m)| backend::attunement_for(p, m))
            .and_then(|l| l.schema);
        let context_budget = match backend::check_context_window(
            &self.cfg,
            &model,
            &s.settings,
            &system,
            &user,
            schema.as_ref(),
            schema_mode,
            0,
            cap,
            false,
            effective_timeout,
        ) {
            Ok(b) => b,
            Err(over) => {
                self.release_pool_draws(&draw_id);
                return Err(RpcErr::new("context_window_exceeded", 11, over.message));
            }
        };

        // Failed backend attempts still consume request mana.
        s.used_requests += 1;
        self.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE sessions SET used_requests=?2 WHERE id=?1",
                params![s.id, s.used_requests as i64],
            )
            .map_err(storage_error)?;

        let turn_started = now_ms();
        let base_url = self.cfg.backend_url_for(&model);
        let resp = match backend::chat(
            &base_url,
            &model,
            backend::ChatReq {
                model: &model,
                system: &system,
                user: &user,
                schema: schema.as_ref(),
                schema_order: None,
                settings: &s.settings,
                timeout: effective_timeout,
                max_output_tokens: remaining_tokens,
                provider_output_tokens: self.cfg.provider_output_cap(&model),
                context_window: context_budget.map(|b| b.window.tokens),
                images: &[],
                resident: self.cfg.is_resident(&model),
            },
        ) {
            Ok(r) => r,
            Err(e) => {
                let turn_elapsed_ms = now_ms().saturating_sub(turn_started).max(0) as u64;
                self.settle_session_pool_draw(&draw_id, 0, 0, 1, turn_elapsed_ms);
                return Err(RpcErr::new("backend_failed", 11, e));
            }
        };

        // Charge tokens & cost before validating the output so a schema failure
        // never becomes a free retry, and reject post-response overruns.
        let turn_elapsed_ms = now_ms().saturating_sub(turn_started).max(0) as u64;
        let turn_tokens = resp.prompt_tokens.saturating_add(resp.output_tokens);
        let (turn_cost, _) = exec::model_turn_cost(pricing.as_ref(), &resp)
            .map_err(|e| RpcErr::new("failed", 11, e))?;
        let pool_charge_cost = turn_cost.unwrap_or_else(|| pool_caps.cost_microusd.unwrap_or(0));
        let pool_charge_tokens = if resp.token_confidence == "unknown" {
            pool_caps.tokens.unwrap_or(turn_tokens)
        } else {
            turn_tokens
        };
        self.settle_session_pool_draw(
            &draw_id,
            pool_charge_cost,
            pool_charge_tokens,
            1,
            turn_elapsed_ms,
        );
        s.usage_unknown |= resp.token_confidence == "unknown";
        s.cost_unknown |= turn_cost.is_none();
        s.used_tokens = s.used_tokens.saturating_add(turn_tokens);
        s.used_cost_microusd = s.used_cost_microusd.saturating_add(turn_cost.unwrap_or(0));
        self.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE sessions SET used_tokens=?2, used_cost_microusd=?3, usage_unknown=?4, cost_unknown=?5 WHERE id=?1",
                params![s.id, s.used_tokens as i64, s.used_cost_microusd as i64, s.usage_unknown, s.cost_unknown],
            )
            .map_err(storage_error)?;
        exec::check_model_response("bid", &model, &s.settings, cap, &resp, effective_usage_capped)
            .map_err(|e| match e {
                reagent::Fail::Invalid(message) => RpcErr::invalid(message),
                other => RpcErr::new("failed", 11, other.message()),
            })?;
        if let Some(pool_tok_cap) = pool_caps.tokens {
            if turn_tokens > pool_tok_cap {
                return Err(RpcErr::new(
                    "exhausted",
                    10,
                    format!(
                        "spending pool token budget exhausted ({turn_tokens}/{pool_tok_cap})"
                    ),
                ));
            }
        }
        if let Some(pool_cost_cap) = pool_caps.cost_microusd {
            if turn_cost.unwrap_or(0) > pool_cost_cap {
                return Err(RpcErr::new(
                    "exhausted",
                    10,
                    format!(
                        "spending pool cost budget exceeded ({}/{})",
                        crate::util::fmt_cost_microusd(turn_cost.unwrap_or(0)),
                        crate::util::fmt_cost_microusd(pool_cost_cap)
                    ),
                ));
            }
        }
        if let Some(max_tok) = s.mana.tokens {
            if s.used_tokens > max_tok {
                return Err(RpcErr::new(
                    "exhausted",
                    10,
                    format!(
                        "session token mana exhausted ({}/{})",
                        s.used_tokens, max_tok
                    ),
                ));
            }
        }
        if let Some(max_cost) = max_cost_microusd {
            if s.used_cost_microusd > max_cost {
                return Err(RpcErr::new(
                    "exhausted",
                    10,
                    format!(
                        "session cost mana exceeded ({}/{})",
                        crate::util::fmt_cost_microusd(s.used_cost_microusd),
                        crate::util::fmt_cost_microusd(max_cost)
                    ),
                ));
            }
        }

        let parsed: Value = if schema.is_some() {
            let v: Value = serde_json::from_str(&resp.content)
                .map_err(|e| RpcErr::invalid(format!("model output was not valid JSON: {e}")))?;
            if let Some(ref sc) = schema {
                crate::schema::check(sc, &v, "output").map_err(RpcErr::invalid)?;
            }
            v
        } else {
            Value::String(resp.content.clone())
        };
        let turn_idx = s.turns.len() + 1;
        let elapsed_ms = now_ms().saturating_sub(s.created).max(0) as u64;
        let meter = format_mana_meter(
            turn_idx,
            s.used_requests,
            s.used_tokens,
            s.used_cost_microusd,
            elapsed_ms,
            &s.mana,
        );
        s.turns.push(json!({
            "turn": turn_idx,
            "prompt": p.prompt,
            "schema": schema,
            "content": resp.content,
            "output": parsed,
            "constrained": resp.constrained,
            "prompt_tokens": resp.prompt_tokens,
            "output_tokens": resp.output_tokens,
            "meter": meter,
        }));
        let turns_s = serde_json::to_string(&s.turns).unwrap();
        self.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE sessions SET turns=?2, used_tokens=?3 WHERE id=?1",
                params![s.id, turns_s, s.used_tokens as i64],
            )
            .map_err(storage_error)?;

        Ok(json!({
            "session": s.id,
            "turn": turn_idx,
            "output": parsed,
            "constrained": resp.constrained,
            "meter": meter,
            "usage": {
                "prompt_tokens": resp.prompt_tokens,
                "output_tokens": resp.output_tokens,
                "total_tokens": turn_tokens,
            },
            "used_requests": s.used_requests,
            "used_tokens": s.used_tokens,
            "used_cost_microusd": s.used_cost_microusd,
        }))
    }

    pub(super) fn session_lethe(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::SessionLethe = decode(p)?;
        let lock = self.session_lock(&p.session);
        let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut s = self.load_session(&p.session)?;
        Self::require_open(&s)?;
        let total = s.turns.len();
        let keep = p.keep.unwrap_or(0).min(total);
        let forgotten = total - keep;
        if keep == 0 {
            s.turns.clear();
        } else {
            s.turns = s.turns.split_off(total - keep);
        }
        let turns_s = serde_json::to_string(&s.turns).unwrap();
        self.db
            .lock()
            .unwrap()
            .execute("UPDATE sessions SET turns=?2 WHERE id=?1", params![s.id, turns_s])
            .map_err(storage_error)?;
        Ok(json!({
            "session": s.id,
            "forgotten": forgotten,
            "remaining_turns": s.turns.len(),
        }))
    }

    pub(super) fn session_inscribe(&self, request: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let request: requests::SessionInscribe = decode(request)?;
        let session = self.load_session(&request.session)?;
        Self::require_open(&session)?;
        if session.turns.is_empty() {
            return Err(RpcErr::invalid(format!(
                "session `{}` has no turns; run `bid` before inscribing",
                session.id
            )));
        }
        let escape_template_literal = |raw: &str| raw.replace("${", "$${");
        let escaped_instructions = if session.system_prompt.is_empty() {
            None
        } else {
            Some(escape_template_literal(&session.system_prompt))
        };
        let mut steps = Vec::with_capacity(session.turns.len());
        // Each retained bid becomes a fresh model call when the ritual is invoked.
        for (index, turn) in session.turns.iter().enumerate() {
            let step_id = format!("turn_{}", index + 1);
            let prompt = escape_template_literal(turn["prompt"].as_str().unwrap_or(""));
            let mut model_call = json!({"prompt": prompt});
            if !session.bindings.is_empty() && index == 0 {
                model_call["bind"] = json!(session.bindings.keys().collect::<Vec<_>>());
            }
            if let Some(ref instructions) = escaped_instructions {
                model_call["instructions"] = json!(instructions);
            }
            if turn["schema"].is_object() {
                model_call["schema"] = turn["schema"].clone();
            }
            steps.push(json!({"id": step_id, "model": model_call}));
        }
        let final_step = format!("turn_{}", steps.len());
        let mut definition: Ritual = serde_json::from_value(json!({
            "language_version": 1,
            "ritual": request.ritual,
            "description": format!("Inscribed from live summon session {}", session.id),
            "bindings": session.bindings,
            "model": session.model,
            "settings": session.settings,
            "mana": session.mana,
            "steps": steps,
            "return": {"output": format!("${{steps.{final_step}.output}}")},
        }))
        .map_err(|e| RpcErr::invalid(e.to_string()))?;
        ritual::prepare_with_reader(&mut definition, &self.resolver(), &|rel| {
            Err(format!(
                "session_inscribe does not allow relative file references (`{rel}`)"
            ))
        })
        .map_err(RpcErr::invalid)?;
        let effects =
            ritual::validate_ritual(&definition, &self.resolver(), Some(&self.cfg), self.cfg.max_depth())
                .map_err(|errs| RpcErr::invalid(errs.join("\n  ")))?
                .effects;
        self.save_ritual_as(
            &who,
            inscribe::SaveSource::Session {
                def: &definition,
                replace: request.replace,
                effects: &effects,
                session_id: &session.id,
            },
        )
    }
}

fn fmt_meter_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        if n.is_multiple_of(1_000_000) {
            format!("{}M", n / 1_000_000)
        } else {
            format!("{:.1}M", n as f64 / 1_000_000.0)
        }
    } else if n >= 1_000 {
        if n.is_multiple_of(1_000) {
            format!("{}k", n / 1_000)
        } else {
            format!("{:.1}k", n as f64 / 1_000.0)
        }
    } else {
        n.to_string()
    }
}

fn fmt_meter_cost(microusd: u64) -> String {
    format!("${:.2}", microusd as f64 / 1_000_000.0)
}

fn fmt_meter_duration(ms: u64) -> String {
    if ms >= 60_000 {
        format!("{} min", ms / 60_000)
    } else {
        format!("{} s", ms / 1_000)
    }
}

/// One-line mana meter appended after each live-session turn (Freehand,
/// arXiv:2612.02442). Pure formatting with no advice; shows ceilings only where
/// the session declared them.
pub(crate) fn format_mana_meter(
    turn: usize,
    used_requests: u64,
    used_tokens: u64,
    used_cost_microusd: u64,
    elapsed_ms: u64,
    mana: &Mana,
) -> String {
    let req_part = match mana.requests {
        Some(limit) => format!("requests {used_requests}/{limit}"),
        None => format!("requests {used_requests}"),
    };
    let tok_part = match mana.tokens {
        Some(limit) => format!(
            "tokens {}/{}",
            fmt_meter_tokens(used_tokens),
            fmt_meter_tokens(limit)
        ),
        None => format!("tokens {}", fmt_meter_tokens(used_tokens)),
    };
    let cost_part = match mana
        .cost
        .as_deref()
        .and_then(|c| crate::util::parse_cost_microusd(c).ok())
    {
        Some(limit) => format!(
            "cost {}/{}",
            fmt_meter_cost(used_cost_microusd),
            fmt_meter_cost(limit)
        ),
        None => format!("cost {}", fmt_meter_cost(used_cost_microusd)),
    };
    let time_part = match mana
        .time
        .as_deref()
        .and_then(|t| crate::util::parse_duration(t).ok())
    {
        Some(limit_ms) => format!(
            "{}/{}",
            fmt_meter_duration(elapsed_ms),
            fmt_meter_duration(limit_ms)
        ),
        None => fmt_meter_duration(elapsed_ms),
    };
    format!("[summonr] turn {turn} | {req_part} | {tok_part} | {cost_part} | {time_part}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_home::{read_http_request_body, Home};

    #[test]
    fn runner_cannot_inscribe_over_an_owner_ritual() {
        let h = Home::new("");
        h.inscribe_def(json!({
            "ritual":"reviewed","model":"mock/keyword",
            "steps":[{"id":"ask","model":{"prompt":"Owner version"}}]
        }), false);
        let original = h.call("ritual_read", json!({"name":"reviewed"})).unwrap();
        h.call(
            "operator_add",
            json!({"name": "runner", "template": "agent_runner", "key": crate::keys::generate().public().text()}),
        ).unwrap();
        let call = |method, args| h.core.dispatch_operator(
            "runner", Some("agent_runner"), method, args,
        );
        let open = call("session_open", json!({"model":"mock/keyword"})).unwrap();
        let sid = &open["session"];
        call("session_bid", json!({"session":sid,"prompt":"Alternative draft"})).unwrap();
        for (name, replace) in [("reviewed", true), ("reviewed", false), ("new-name", false)] {
            let err = call("session_inscribe", json!({"session":sid,"ritual":name,"replace":replace})).unwrap_err();
            assert_eq!((err.code.as_str(), err.exit), ("not_authorized", 4));
        }
        let saved = h.call("ritual_read", json!({"name":"reviewed"})).unwrap();
        assert_eq!(saved["version"], 1);
        assert_eq!(saved["hash"], original["hash"]);
    }

    #[test]
    fn bid_waiting_for_one_backend_does_not_block_another_session() {
        use std::hash::{DefaultHasher, Hash, Hasher};
        use std::io::Write;
        use std::sync::mpsc;
        let backend = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let h = Home::new(&format!("ollama_url: http://{}\n", backend.local_addr().unwrap()));
        let slow = h.call("session_open", json!({
            "model":"ollama/test","mana":{"time":"10s"}
        })).unwrap()["session"].as_str().unwrap().to_string();
        // Exercise two IDs that shared a stripe in the old implementation.
        let stripe = |id: &str| {
            let mut hash = DefaultHasher::new();
            id.hash(&mut hash);
            hash.finish() % 64
        };
        let fast = (0..).map(|n| format!("m-fixture-{n}"))
            .find(|id| stripe(id) == stripe(&slow)).unwrap();
        let opened = h.call("session_open", json!({"model":"mock/keyword"})).unwrap();
        h.core.db.lock().unwrap().execute(
            "UPDATE sessions SET id=?1 WHERE id=?2", params![fast, opened["session"].as_str().unwrap()],
        ).unwrap();
        let (accepted, accepted_rx) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let serve = std::thread::spawn(move || {
            let (mut socket, _) = backend.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            read_http_request_body(&socket).unwrap();
            accepted.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            let response = r#"{"message":{"content":"receipt"},"done":true}"#;
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        });
        let core = h.core.clone();
        let first = std::thread::spawn(move || {
            let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
            core.dispatch("session_bid", json!({"session":slow,"prompt":"slow"}))
        });
        accepted_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let core = h.core.clone();
        let (done, done_rx) = mpsc::channel();
        let second = std::thread::spawn(move || {
            let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
            let result = core.dispatch("session_bid", json!({"session":fast,"prompt":"fast"}));
            let _ = done.send(result);
        });
        let fast_result = done_rx.recv_timeout(Duration::from_secs(1));
        release.send(()).unwrap();
        serve.join().unwrap();
        first.join().unwrap().unwrap();
        second.join().unwrap();
        assert_eq!(fast_result.expect("independent bid should finish before the first backend replies").unwrap()["turn"], 1);
    }

    #[test]
    fn session_bid_checks_reagent_and_model_grant() {
        let h = Home::new("");
        h.call(
            "operator_add",
            json!({"name": "runner", "template": "agent_runner", "key": crate::keys::generate().public().text()}),
        ).unwrap();
        let mut runner_scope = crate::scope::template("agent_runner").unwrap();
        runner_scope.grants.clear();
        h.call("scope_set", json!({"principal": "operator:runner", "scope": runner_scope})).unwrap();
        let call = |method, args| h.core.dispatch_operator(
            "runner", Some("agent_runner"), method, args,
        );
        let opened = call("session_open", json!({"model":"mock/keyword"})).unwrap();
        let sid = &opened["session"];
        let bid = || call("session_bid", json!({"session":sid,"prompt":"receipt"}));
        let permit = |action: &str| {
            let mut s = h.core.principal_row(&principal::PrincipalId::Operator("runner".into())).unwrap().unwrap().scope;
            s.grants.push(crate::scope::GrantPattern {
                ritual: "*".into(),
                reagent: "model".into(),
                action: action.into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
            });
            h.call("scope_set", json!({"principal": "operator:runner", "scope": s})).unwrap();
        };
        let err = bid().unwrap_err();
        assert_eq!(err.exit, 4);
        permit("call");
        let err = bid().unwrap_err();
        assert_eq!(err.exit, 4);
        assert_eq!(call("session_get", json!({"session":sid})).unwrap()["used_requests"], 0);
        permit("mock/keyword");
        assert_eq!(bid().unwrap()["turn"], 1);
    }

    #[test]
    fn other_principal_cannot_bid_on_session() {
        let h = Home::new("");
        for name in ["alice", "bob"] {
            h.call(
                "operator_add",
                json!({"name": name, "template": "admin", "key": crate::keys::generate().public().text()}),
            ).unwrap();
        }
        let call = |name, method, args| h.core.dispatch_operator(
            name, Some("admin"), method, args,
        );
        let opened = call("alice", "session_open", json!({"model":"mock/keyword"})).unwrap();
        let sid = &opened["session"];
        for (method, args) in [
            ("session_bid", json!({"session":sid,"prompt":"receipt"})),
            ("session_imbue", json!({"session":sid,"mana":{"requests":0}})),
            ("session_lethe", json!({"session":sid})),
            ("session_get", json!({"session":sid})),
        ] {
            assert_eq!(call("bob", method, args).unwrap_err().exit, 4);
        }
        assert!(call("bob", "session_list", json!({})).unwrap().as_array().unwrap().is_empty());
        assert_eq!(call("alice", "session_bid", json!({"session":sid,"prompt":"receipt"})).unwrap()["turn"], 1);
    }

    #[test]
    fn new_session_requests_refuse_the_old_mana_key() {
        let h = Home::new("");
        let old = h.call("session_open", json!({"model":"mock/keyword","essence":{"requests":2}})).unwrap_err();
        assert_eq!(old.exit, 2);
        assert!(old.message.contains("Send `mana` instead of `essence`"), "{old:?}");
    }

    #[test]
    fn imbue_can_only_tighten() {
        let h = Home::new("");
        let opened = h.call("session_open", json!({
            "model":"mock/keyword","mana":{"requests":5,"time":"1m","cost":"$0.05"}
        })).unwrap();
        let sid = &opened["session"];
        let imbue = |mana| h.call("session_imbue", json!({"session":sid,"mana":mana}));
        for ceilings in [
            json!({"requests":6}), json!({"time":"61s"}), json!({"cost":"$0.06"}),
        ] {
            assert_eq!(imbue(ceilings).unwrap_err().exit, 2);
        }
        let tightened = imbue(json!({"requests":4,"time":"59s","cost":"$0.04","tokens":100})).unwrap();
        assert_eq!(tightened["mana"], json!({"requests":4,"time":"59s","cost":"$0.04","tokens":100}));
        assert_eq!(imbue(json!({"requests":3,"tokens":101})).unwrap_err().exit, 2);
        assert_eq!(h.call("session_get", json!({"session":sid})).unwrap()["mana"], tightened["mana"]);
    }

    #[test]
    fn missing_usage_trips_token_limit() {
        use std::io::Write;
        let backend = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let h = Home::new(&format!("ollama_url: http://{}\n", backend.local_addr().unwrap()));
        let serve = std::thread::spawn(move || {
            let (mut socket, _) = backend.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let body = read_http_request_body(&socket).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            let messages = request["messages"].as_array().unwrap();
            assert_eq!(messages.last().unwrap()["content"], "receipt ".repeat(1024));
            let response = r#"{"message":{"content":"receipt"},"done":true}"#;
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        });
        let opened = h.call("session_open", json!({
            "model":"ollama/test","mana":{"tokens":10000,"time":"5s"}
        })).unwrap();
        let sid = &opened["session"];
        // The prompt exceeds the old fixture’s 4 KiB read buffer.
        let err = h.call("session_bid", json!({"session":sid,"prompt":"receipt ".repeat(1024)})).unwrap_err();
        serve.join().unwrap();
        assert_eq!(err.code, "failed");
        assert!(err.message.contains("did not report token usage"), "{err:?}");
        let state = h.call("session_get", json!({"session":sid})).unwrap();
        assert_eq!(state["turn_count"], 0);
        assert_eq!(state["used_requests"], 1);
        assert_eq!(state["usage_unknown"], true);
        assert_eq!(h.call("session_bid", json!({"session":sid,"prompt":"retry"})).unwrap_err().code, "exhausted");
    }

    #[test]
    fn a_saved_ritual_runs_the_bids_its_session_kept() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let h = Home::new("");
        let c = &h.core;

        let opened = c
            .dispatch(
                "session_open",
                json!({"name":"triage","model":"mock/keyword","mana":{"requests":2}}),
            )
            .unwrap();
        let sid = opened["session"].as_str().unwrap().to_string();
        assert_eq!(opened["status"], "open");

        c.dispatch(
            "session_soul",
            json!({"session": sid, "text": "You classify messages."}),
        )
        .unwrap();
        let bound = c
            .dispatch(
                "session_bind",
                json!({"session": sid, "name": "policy", "text": "Receipts go to Receipts."}),
            )
            .unwrap();
        assert_eq!(bound["binding"], "policy");
        c.dispatch(
            "session_imbue",
            json!({"session": sid, "settings": {"temperature": "0.1"}}),
        )
        .unwrap();

        let t1 = c
            .dispatch(
                "session_bid",
                json!({
                    "session": sid,
                    "prompt": "Here is your receipt for coffee.",
                    "schema": {"type": "object", "required": ["folder"], "properties": {"folder": "string"}}
                }),
            )
            .unwrap();
        assert_eq!(t1["turn"], 1);
        assert_eq!(t1["used_requests"], 1);
        assert!(t1["output"]["folder"].is_string(), "{t1}");

        let t2 = c
            .dispatch(
                "session_bid",
                json!({"session": sid, "prompt": "Follow-up note"}),
            )
            .unwrap();
        assert_eq!(t2["turn"], 2);
        assert_eq!(t2["used_requests"], 2);

        // Request mana exhausted on 3rd bid
        let err = c
            .dispatch("session_bid", json!({"session": sid, "prompt": "Too many"}))
            .unwrap_err();
        assert_eq!(err.code, "exhausted");

        // Lethe keeps last 1 turn
        let lethe = c
            .dispatch("session_lethe", json!({"session": sid, "keep": 1}))
            .unwrap();
        assert_eq!(lethe["forgotten"], 1);
        assert_eq!(lethe["remaining_turns"], 1);

        // Inscribe live session as a saved ritual and run it
        let ins = c
            .dispatch(
                "session_inscribe",
                json!({"session": sid, "ritual": "from-live"}),
            )
            .unwrap();
        assert_eq!(ins["ritual"], "from-live");
        assert_eq!(ins["version"], 1);

        let saved = c.dispatch("ritual_read", json!({"name": "from-live", "version": 1})).unwrap();
        let steps = saved["definition"]["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0]["model"]["prompt"], "Follow-up note");
        assert_eq!(steps[0]["model"]["instructions"], "You classify messages.");
        assert_eq!(steps[0]["model"]["bind"], json!(["policy"]));

        let run_id = c
            .dispatch("invoke", json!({"target": "from-live"}))
            .unwrap()["summon"]
            .as_str()
            .unwrap()
            .to_string();
        let done = c
            .dispatch("wait", json!({"summon": run_id, "timeout_ms": 5000}))
            .unwrap();
        assert_eq!(done["outcome"], "returned", "{done}");

        c.dispatch("session_close", json!({"session": sid})).unwrap();
        let closed_err = c
            .dispatch("session_lethe", json!({"session": sid}))
            .unwrap_err();
        assert_eq!(closed_err.code, "state_conflict");
    }

    #[test]
    fn mana_meter_formats_with_and_without_ceilings_and_records_in_turns() {
        let all_caps = Mana {
            requests: Some(50),
            tokens: Some(200_000),
            cost: Some("$1.00".into()),
            time: Some("30m".into()),
            ..Default::default()
        };
        assert_eq!(
            format_mana_meter(7, 7, 12_400, 30_000, 180_000, &all_caps),
            "[summonr] turn 7 | requests 7/50 | tokens 12.4k/200k | cost $0.03/$1.00 | 3 min/30 min"
        );

        let no_caps = Mana::default();
        assert_eq!(
            format_mana_meter(1, 1, 450, 0, 12_000, &no_caps),
            "[summonr] turn 1 | requests 1 | tokens 450 | cost $0.00 | 12 s"
        );

        let partial = Mana {
            requests: Some(10),
            tokens: None,
            cost: Some("$0.50".into()),
            time: None,
            ..Default::default()
        };
        assert_eq!(
            format_mana_meter(2, 2, 1_500, 10_000, 90_000, &partial),
            "[summonr] turn 2 | requests 2/10 | tokens 1.5k | cost $0.01/$0.50 | 1 min"
        );

        // Live session bid records the meter line in turn evidence and returns it.
        let h = Home::new("");
        let opened = h
            .call(
                "session_open",
                json!({"model": "mock/keyword", "mana": {"requests": 5, "tokens": 5000}}),
            )
            .unwrap();
        let sid = opened["session"].as_str().unwrap().to_string();
        let bid = h
            .call("session_bid", json!({"session": sid, "prompt": "hello"}))
            .unwrap();
        let meter = bid["meter"].as_str().unwrap();
        assert!(meter.starts_with("[summonr] turn 1 | requests 1/5 | tokens "), "{meter}");
        assert!(meter.contains("/5k | cost "), "{meter}");

        let shown = h.call("session_get", json!({"session": sid})).unwrap();
        assert_eq!(shown["turns"][0]["meter"], meter);
    }

    #[test]
    fn session_imbue_guards_cost_and_bid_omits_default_model_hint() {
        let h = Home::new("");
        let opened = h.call("session_open", json!({})).unwrap();
        let sid = opened["session"].as_str().unwrap().to_string();

        let imbue_err = h
            .call(
                "session_imbue",
                json!({"session": sid, "settings": {"cost": "$1.00"}}),
            )
            .unwrap_err();
        assert!(imbue_err.message.contains("mana limit"), "{imbue_err:?}");

        let bid_err = h
            .call("session_bid", json!({"session": sid, "prompt": "hi"}))
            .unwrap_err();
        assert!(!bid_err.message.contains("default_model"), "{bid_err:?}");
    }
}
