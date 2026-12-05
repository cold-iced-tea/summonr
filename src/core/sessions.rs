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
    essence: Essence,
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

fn session_principal() -> String {
    let actor = audit::current_actor();
    if let Some((uid, _)) = actor.strip_prefix("local:uid=").and_then(|s| s.split_once(":pid=")) {
        // The owner's CLI opens a fresh connection from a different PID for each command.
        if uid.parse::<u32>() == Ok(unsafe { libc::geteuid() }) {
            return "local:owner".into();
        }
        return format!("local:uid={uid}");
    }
    Core::normalize_actor_id(&actor)
}

fn tighten_limit<T>(
    current: &mut Option<T>, proposed: Option<T>, name: &str,
    amount: impl Fn(&T) -> Result<u64, String>,
) -> Result<(), RpcErr> {
    if let Some(proposed) = proposed {
        let cap = amount(&proposed).map_err(RpcErr::invalid)?;
        if let Some(old) = current {
            if cap > amount(old).map_err(RpcErr::invalid)? {
                return Err(RpcErr::invalid(format!("imbue can only tighten session essence.{name}")));
            }
        }
        *current = Some(proposed);
    }
    Ok(())
}

fn tighten_essence(current: &mut Essence, proposed: Essence) -> Result<(), RpcErr> {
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
        if row.14 != session_principal() {
            return Err(RpcErr::new("not_authorized", 4, "this session belongs to another principal"));
        }
        Ok(SessionRow {
            id: row.0,
            name: row.1,
            model: row.2,
            system_prompt: row.3,
            settings: serde_json::from_str(&row.4).map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?,
            essence: serde_json::from_str(&row.5).map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?,
            bindings: serde_json::from_str(&row.6).map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?,
            turns: serde_json::from_str(&row.7).map_err(|e| RpcErr::new("storage_failed", 11, e.to_string()))?,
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
            "essence": s.essence,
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
        let owner = session_principal();
        let model = p.model;
        let mut settings = BTreeMap::new();
        for (k, v) in p.settings {
            settings.insert(k, parse_setting_val(&v));
        }
        let now = now_ms();
        let settings_s = serde_json::to_string(&settings).unwrap();
        let mut essence = Essence::default();
        tighten_essence(&mut essence, p.essence)?;
        let essence_s = serde_json::to_string(&essence).unwrap();
        self.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO sessions (id, name, model, settings, essence, created, owner, status) VALUES (?1,?2,?3,?4,?5,?6,?7,'open')",
                params![id, p.name, model, settings_s, essence_s, now, owner],
            )
            .map_err(storage_error)?;
        Ok(json!({
            "session": id,
            "owner": owner,
            "name": p.name,
            "model": model,
            "essence": essence,
            "status": "open",
        }))
    }

    pub(super) fn session_list(&self, p: Value) -> Result<Value, RpcErr> {
        let _: requests::Empty = decode(p)?;
        let db = self.db.lock().unwrap();
        let mut q = db
            .prepare("SELECT id, name, model, status, used_requests, used_tokens, created, ended FROM sessions WHERE owner=?1 ORDER BY created DESC LIMIT 100")
            .map_err(storage_error)?;
        let rows = q
            .query_map(params![session_principal()], |r| {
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
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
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
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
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
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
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
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = self.load_session(&p.session)?;
        Self::require_open(&s)?;
        if let Some(m) = p.model {
            if m.trim().is_empty() {
                return Err(RpcErr::invalid("model must not be empty"));
            }
            s.model = Some(m);
        }
        for (k, v) in p.settings {
            if matches!(k.as_str(), "requests" | "tokens" | "time" | "tool_calls" | "items") {
                return Err(RpcErr::invalid(format!(
                    "`{k}` is an essence limit, not a model setting; pass it under `given {k}=...` (`--arg {k}=...`)"
                )));
            }
            s.settings.insert(k, parse_setting_val(&v));
        }
        if let Some(e) = p.essence {
            tighten_essence(&mut s.essence, e)?;
        }
        let settings_s = serde_json::to_string(&s.settings).unwrap();
        let essence_s = serde_json::to_string(&s.essence).unwrap();
        self.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE sessions SET model=?2, settings=?3, essence=?4 WHERE id=?1",
                params![s.id, s.model, settings_s, essence_s],
            )
            .map_err(storage_error)?;
        Ok(json!({"session": s.id, "model": s.model, "settings": s.settings, "essence": s.essence}))
    }

    pub(super) fn session_bid(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::SessionBid = decode(p)?;
        let lock = self.session_lock(&p.session);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = self.load_session(&p.session)?;
        Self::require_open(&s)?;
        let model = s.model.clone().ok_or_else(|| {
            RpcErr::invalid("session has no model; pass `--model` on `summon` or configure `default_model`")
        })?;
        let actor = if s.owner.starts_with("operator:") || self.cfg.rbac.enforce {
            Some(self.actor_context_for(&s.owner))
        } else {
            None
        };
        exec::check_model_authority(self, actor.as_ref(), None, &model, json!({"session":s.id}))
            .map_err(|e| match e {
                reagent::Fail::Denied(message) => RpcErr::new("not_authorized", 4, message),
                other => RpcErr::new("failed", 11, other.message()),
            })?;
        let usage_capped = s.essence.tokens.is_some() || s.essence.cost.is_some();
        if (s.usage_unknown && usage_capped) || (s.cost_unknown && s.essence.cost.is_some()) {
            return Err(RpcErr::new("exhausted", 10, "session token/cost essence cannot be checked after unreported usage"));
        }
        if let Some(max_req) = s.essence.requests {
            if s.used_requests >= max_req {
                return Err(RpcErr::new(
                    "exhausted",
                    10,
                    format!("session request essence exhausted ({}/{})", s.used_requests, max_req),
                ));
            }
        }
        if let Some(max_tok) = s.essence.tokens {
            if s.used_tokens >= max_tok {
                return Err(RpcErr::new(
                    "exhausted",
                    10,
                    format!("session token essence exhausted ({}/{})", s.used_tokens, max_tok),
                ));
            }
        }
        let max_cost_microusd = s
            .essence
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
                        "session cost essence exhausted ({}/{})",
                        crate::util::fmt_cost_microusd(s.used_cost_microusd),
                        crate::util::fmt_cost_microusd(max_cost)
                    ),
                ));
            }
        }
        let timeout = if let Some(ref t) = s.essence.time {
            let ms = crate::util::parse_duration(t).map_err(RpcErr::invalid)?;
            let elapsed = (now_ms() - s.created).max(0) as u64;
            if elapsed >= ms {
                return Err(RpcErr::new("exhausted", 10, "session time essence exhausted"));
            }
            Some(Duration::from_millis(ms - elapsed))
        } else {
            None
        };
        let schema = match p.schema {
            Some(sc) => {
                let expanded = ritual::expand_schema(sc).map_err(RpcErr::invalid)?;
                let inlined = crate::schema::inline_refs(&expanded).map_err(RpcErr::invalid)?;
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
                user_parts.push(format!("User: {u}\nAssistant: {a}"));
            }
        }
        user_parts.push(p.prompt.clone());
        let user = if s.turns.is_empty() {
            p.prompt.clone()
        } else {
            user_parts.join("\n\n")
        };
        let remaining_tokens = s.essence.tokens.map(|m| m.saturating_sub(s.used_tokens));
        if let Some((estimated, remaining)) = exec::estimated_prompt_overrun(&system, &user, remaining_tokens) {
            return Err(RpcErr::new("exhausted", 10, format!(
                "estimated prompt size (~{estimated} tokens) exceeds remaining session token essence ({remaining})"
            )));
        }

        // Failed backend attempts still consume request essence.
        s.used_requests += 1;
        self.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE sessions SET used_requests=?2 WHERE id=?1",
                params![s.id, s.used_requests as i64],
            )
            .map_err(storage_error)?;

        let base_url = self.cfg.backend_url_for(&model);
        let resp = backend::chat(
            &base_url,
            &model,
            backend::ChatReq {
                model: &model,
                system: &system,
                user: &user,
                schema: schema.as_ref(),
                settings: &s.settings,
                timeout,
                max_output_tokens: remaining_tokens,
                provider_output_tokens: self.cfg.provider_output_cap(&model),
                images: &[],
            },
        )
        .map_err(|e| RpcErr::new("backend_failed", 11, e))?;

        // Charge tokens & cost before validating the output so a schema failure
        // never becomes a free retry, and reject post-response overruns.
        let turn_tokens = resp.prompt_tokens.saturating_add(resp.output_tokens);
        let (turn_cost, _) = exec::model_turn_cost(pricing.as_ref(), &resp)
            .map_err(|e| RpcErr::new("failed", 11, e))?;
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
        let cap = backend::model_generation_cap(&self.cfg, &model, &s.settings, remaining_tokens)
            .ok().flatten();
        exec::check_model_response("bid", &model, &s.settings, cap, &resp, usage_capped)
            .map_err(|e| match e {
                reagent::Fail::Invalid(message) => RpcErr::invalid(message),
                other => RpcErr::new("failed", 11, other.message()),
            })?;
        if let Some(max_tok) = s.essence.tokens {
            if s.used_tokens > max_tok {
                return Err(RpcErr::new(
                    "exhausted",
                    10,
                    format!(
                        "session token essence exhausted ({}/{})",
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
                        "session cost essence exceeded ({}/{})",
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
        s.turns.push(json!({
            "turn": turn_idx,
            "prompt": p.prompt,
            "schema": schema,
            "content": resp.content,
            "output": parsed,
            "constrained": resp.constrained,
            "prompt_tokens": resp.prompt_tokens,
            "output_tokens": resp.output_tokens,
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
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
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
        let request: requests::SessionInscribe = decode(request)?;
        let session = self.load_session(&request.session)?;
        if session.turns.is_empty() {
            return Err(RpcErr::invalid(format!(
                "session `{}` has no turns; run `bid` before inscribing",
                session.id
            )));
        }
        let mut steps = Vec::with_capacity(session.turns.len());
        // Each retained bid becomes a fresh model call when the ritual is invoked.
        for (index, turn) in session.turns.iter().enumerate() {
            let step_id = format!("turn_{}", index + 1);
            let prompt = turn["prompt"].as_str().unwrap_or("");
            let mut model_call = json!({"prompt": prompt});
            if !session.bindings.is_empty() && index == 0 {
                model_call["bind"] = json!(session.bindings.keys().collect::<Vec<_>>());
            }
            if !session.system_prompt.is_empty() {
                model_call["instructions"] = json!(session.system_prompt);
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
            "essence": session.essence,
            "steps": steps,
            "return": {"output": format!("${{steps.{final_step}.output}}")},
        }))
        .map_err(|e| RpcErr::invalid(e.to_string()))?;
        ritual::prepare(&mut definition, Path::new("."), &self.resolver()).map_err(RpcErr::invalid)?;
        let effects =
            ritual::validate_with_cfg(&definition, &self.resolver(), &self.cfg, self.cfg.max_depth())
                .map_err(|errs| RpcErr::invalid(errs.join("\n  ")))?;
        let mut saved = self.save_ritual_version(&definition, request.replace, &effects)?;
        saved["session"] = json!(session.id);
        Ok(saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_home::Home;

    #[test]
    fn runner_cannot_inscribe_over_an_owner_ritual() {
        let h = Home::new("");
        h.inscribe_def(json!({
            "ritual":"reviewed","model":"mock/keyword",
            "steps":[{"id":"ask","model":{"prompt":"Owner version"}}]
        }), false);
        let original = h.call("ritual_read", json!({"name":"reviewed"})).unwrap();
        h.call("rbac_actor_bind", json!({"actor_id":"operator:runner","role":"agent_runner"})).unwrap();
        let call = |method, args| h.core.dispatch_operator(
            "runner", operators::OperatorRole::AgentRunner, method, args,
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
        use std::io::{BufRead, BufReader, Read, Write};
        use std::sync::mpsc;
        let backend = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let h = Home::new(&format!("ollama_url: http://{}\n", backend.local_addr().unwrap()));
        let slow = h.call("session_open", json!({
            "model":"ollama/test","essence":{"time":"10s"}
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
            let mut request = BufReader::new(&mut socket);
            let mut content_len = None;
            loop {
                let mut line = String::new();
                assert!(request.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        content_len = Some(value.trim().parse().unwrap());
                    }
                }
            }
            let mut body = vec![0; content_len.expect("the client sends a JSON body")];
            request.read_exact(&mut body).unwrap();
            accepted.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            let response = r#"{"message":{"content":"receipt"},"done":true}"#;
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        });
        let core = h.core.clone();
        let first = std::thread::spawn(move || core.dispatch("session_bid", json!({"session":slow,"prompt":"slow"})));
        accepted_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let core = h.core.clone();
        let (done, done_rx) = mpsc::channel();
        let second = std::thread::spawn(move || {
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
        h.call("rbac_role_create", json!({"name":"limited"})).unwrap();
        h.call("rbac_actor_bind", json!({"actor_id":"operator:runner","role":"limited"})).unwrap();
        let call = |method, args| h.core.dispatch_operator(
            "runner", operators::OperatorRole::AgentRunner, method, args,
        );
        let opened = call("session_open", json!({"model":"mock/keyword"})).unwrap();
        let sid = &opened["session"];
        let bid = || call("session_bid", json!({"session":sid,"prompt":"receipt"}));
        let permit = |pattern| h.call("rbac_permission_grant", json!({
            "role":"limited","resource_type":"reagent","resource_pattern":pattern,"action":"write",
        })).unwrap();
        let err = bid().unwrap_err();
        assert_eq!(err.exit, 4);
        assert!(err.message.contains("model.call"), "{err:?}");
        permit("model.call");
        let err = bid().unwrap_err();
        assert_eq!(err.exit, 4);
        assert!(err.message.contains("model.mock/keyword"), "{err:?}");
        assert_eq!(call("session_get", json!({"session":sid})).unwrap()["used_requests"], 0);
        permit("model.mock/keyword");
        assert_eq!(bid().unwrap()["turn"], 1);
    }

    #[test]
    fn other_principal_cannot_bid_on_session() {
        let h = Home::new("");
        let call = |name, method, args| h.core.dispatch_operator(
            name, operators::OperatorRole::Admin, method, args,
        );
        let opened = call("alice", "session_open", json!({"model":"mock/keyword"})).unwrap();
        let sid = &opened["session"];
        for (method, args) in [
            ("session_bid", json!({"session":sid,"prompt":"receipt"})),
            ("session_imbue", json!({"session":sid,"essence":{"requests":0}})),
            ("session_lethe", json!({"session":sid})),
            ("session_get", json!({"session":sid})),
        ] {
            assert_eq!(call("bob", method, args).unwrap_err().exit, 4);
        }
        assert!(call("bob", "session_list", json!({})).unwrap().as_array().unwrap().is_empty());
        h.call("rbac_actor_bind", json!({"actor_id":"operator:alice","role":"admin"})).unwrap();
        assert_eq!(call("alice", "session_bid", json!({"session":sid,"prompt":"receipt"})).unwrap()["turn"], 1);
    }

    #[test]
    fn imbue_can_only_tighten() {
        let h = Home::new("");
        let opened = h.call("session_open", json!({
            "model":"mock/keyword","essence":{"requests":5,"time":"1m","cost":"$0.05"}
        })).unwrap();
        let sid = &opened["session"];
        let imbue = |essence| h.call("session_imbue", json!({"session":sid,"essence":essence}));
        for ceilings in [
            json!({"requests":6}), json!({"time":"61s"}), json!({"cost":"$0.06"}),
        ] {
            assert_eq!(imbue(ceilings).unwrap_err().exit, 2);
        }
        let tightened = imbue(json!({"requests":4,"time":"59s","cost":"$0.04","tokens":100})).unwrap();
        assert_eq!(tightened["essence"], json!({"requests":4,"time":"59s","cost":"$0.04","tokens":100}));
        assert_eq!(imbue(json!({"requests":3,"tokens":101})).unwrap_err().exit, 2);
        assert_eq!(h.call("session_get", json!({"session":sid})).unwrap()["essence"], tightened["essence"]);
    }

    #[test]
    fn missing_usage_trips_token_limit() {
        use std::io::{Read, Write};
        let backend = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let h = Home::new(&format!("ollama_url: http://{}\n", backend.local_addr().unwrap()));
        let serve = std::thread::spawn(move || {
            let (mut socket, _) = backend.accept().unwrap();
            let mut request = [0; 4096];
            let _ = socket.read(&mut request).unwrap();
            let response = r#"{"message":{"content":"receipt"},"done":true}"#;
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        });
        let opened = h.call("session_open", json!({
            "model":"ollama/test","essence":{"tokens":100,"time":"5s"}
        })).unwrap();
        let sid = &opened["session"];
        let err = h.call("session_bid", json!({"session":sid,"prompt":"receipt"})).unwrap_err();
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
        let h = Home::new("");
        let c = &h.core;

        let opened = c
            .dispatch(
                "session_open",
                json!({"name":"triage","model":"mock/keyword","essence":{"requests":2}}),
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

        // Request essence exhausted on 3rd bid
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
}
