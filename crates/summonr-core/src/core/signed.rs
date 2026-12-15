//! signed requests: verification, the method gate, and separation between
//! familiars. Unsigned requests never reach this module.
use super::*;
use crate::envelope::{self, Refusal};

/// What a signed caller may ask the core to do. Everything else is the
/// owner's, at the terminal.
pub(super) const SIGNED_METHODS: &[&str] = &[
    "rituals", "contract", "rehearse", "invoke", "get", "wait", "events", "cancel", "petitions",
    "petition_explain", "fence_list", "compile", "drill_inline", "drill_draft", "propose_ritual",
    "transmutation_candidates", "cantrip_learn", "cantrip_list", "cantrip_cast", "cantrip_forget",
    "cantrip_stage_cutover", "familiar_arbitrate",
    "pact_list", "pact_show", "pact_call", "pact_call_status", "attune.probe",
];

/// Hard cap on one key's live rows in the `nonces` table, to prevent
/// unbounded SQLite growth. It is per key: a key at its cap is refused
/// (fail closed) without touching any other key's traffic. Only keys the
/// core already knows reach this table, so the total stays bounded too.
pub(super) const MAX_ACTIVE_NONCES: usize = 100_000;

/// How often expired nonces are swept from the table. Between sweeps,
/// expired rows still refuse a replay (they are outside the clock window
/// anyway) and still count toward their key's cap.
const NONCE_SWEEP_MS: i64 = 60_000;

/// Live nonce rows per key, kept in memory so a key at its cap is refused
/// without the database lock and without counting rows. Seeded from one
/// grouped count when the core opens and again after each sweep.
pub(crate) struct NonceCounts {
    per_key: HashMap<String, usize>,
    last_sweep_ms: i64,
}

impl NonceCounts {
    /// Sweep expired rows, then count what is left per key.
    pub(crate) fn load(db: &rusqlite::Connection, now: i64) -> rusqlite::Result<Self> {
        db.execute("DELETE FROM nonces WHERE expires < ?1", params![now])?;
        let mut st = db.prepare("SELECT key_id, COUNT(*) FROM nonces GROUP BY key_id")?;
        let per_key = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .map(|r| r.map(|(k, n)| (k, usize::try_from(n).unwrap_or(usize::MAX))))
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        Ok(Self { per_key, last_sweep_ms: now })
    }

    fn sweep_due(&self, now: i64) -> bool {
        now.saturating_sub(self.last_sweep_ms) >= NONCE_SWEEP_MS || now < self.last_sweep_ms
    }
}

/// Maximum unauthenticated refusal audit/stderr writes allowed per rate-limit window.
pub(super) const REFUSAL_AUDIT_BURST: u32 = 64;
const REFUSAL_AUDIT_WINDOW_MS: i64 = 60_000;

pub(crate) struct RefusalLimiter {
    window_start_ms: i64,
    count: u32,
}

impl RefusalLimiter {
    pub(crate) fn new() -> Self {
        Self {
            window_start_ms: 0,
            count: 0,
        }
    }

    fn allow(&mut self, now: i64) -> bool {
        if now.saturating_sub(self.window_start_ms) >= REFUSAL_AUDIT_WINDOW_MS || self.window_start_ms == 0 {
            self.window_start_ms = now;
            self.count = 1;
            true
        } else if self.count < REFUSAL_AUDIT_BURST {
            self.count += 1;
            true
        } else {
            false
        }
    }
}

/// Sanitize an untrusted claimed key ID before logging to stderr or audit.
/// Strips ANSI escape sequences, control characters, and Unicode BiDi/format
/// controls, then truncates to at most 16 chars.
fn sanitize_claimed_key(claimed: &str) -> String {
    let mut out = String::with_capacity(16);
    let mut chars = claimed.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if c.is_control()
            || matches!(
                c,
                '\u{061C}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
        {
            continue;
        }
        out.push(c);
        if out.chars().count() >= 16 {
            break;
        }
    }
    out
}

/// What a signed caller may say about a run. The model, settings, version
/// and run mode are the owner's; limits and the hash guard can only tighten.
const SIGNED_RUN_FIELDS: &[&str] = &[
    "target",
    "args",
    "expected_hash",
    "idempotency_key",
    "limits",
    "caller",
    "cwd",
    "simulate",
    "cassette_record",
    "cassette_replay",
    "strict",
    "petition_missing",
];

/// The longest a signed caller may block on `wait`, as over MCP.
const MAX_SIGNED_WAIT_MS: u64 = 300_000;

/// Agents, named or anonymous, may not change user-only inputs or record,
/// replay or simulate.
pub(crate) fn is_agent(caller: &str) -> bool {
    caller == "agent" || caller.starts_with("familiar:") || caller.starts_with("pact:")
}

impl Core {
    /// Verify a signed frame, act as its familiar, and sign the reply.
    pub fn handle_signed(self: &Arc<Self>, frame: &Value) -> Value {
        let _clear_principal = principal::PrincipalGuard::clear();
        let audience = self.key.public().id();
        let now = now_ms();
        // One lookup: the familiar the signature was checked against is the
        // one that acts, even if it is revoked a moment later.
        let owner: std::cell::RefCell<Option<crate::keys::PublicKey>> = std::cell::RefCell::new(None);
        let found: std::cell::RefCell<Option<(String, String)>> = std::cell::RefCell::new(None);
        let operator: std::cell::RefCell<Option<(String, Option<String>, crate::keys::PublicKey)>> =
            std::cell::RefCell::new(None);
        let ward: std::cell::RefCell<Option<(String, crate::keys::PublicKey)>> = std::cell::RefCell::new(None);
        let party: std::cell::RefCell<Option<(String, crate::keys::PublicKey)>> = std::cell::RefCell::new(None);
        let peer: std::cell::RefCell<Option<(String, crate::keys::PublicKey)>> = std::cell::RefCell::new(None);
        let role_conflict = std::cell::Cell::new(false);
        let lookup = |id: &str| {
            let own = self.owner_by_key(id);
            let op = self.operator_by_key(id);
            let fam = self.familiar_by_key(id);
            // A core this core witnesses, a pact counterparty, or a pinned peer,
            // signing with its core key. One core may be several; the method decides.
            let w = self.ward_by_key(id);
            let c = self.counterparty_by_key(id);
            let pr = self.peer_by_key(id);
            let peer_key = w
                .as_ref()
                .map(|(_, k)| *k)
                .or_else(|| c.as_ref().map(|(_, k)| *k))
                .or_else(|| pr.as_ref().map(|(_, k)| *k));
            let role_classes = usize::from(own.is_some())
                + usize::from(op.is_some())
                + usize::from(fam.is_some())
                + usize::from(peer_key.is_some());
            if role_classes > 1 {
                role_conflict.set(true);
                return None;
            }
            if let Some(key) = own {
                *owner.borrow_mut() = Some(key);
                return Some(key);
            }
            if let Some((name, template, key)) = op {
                *operator.borrow_mut() = Some((name, template, key));
                return Some(key);
            }
            if let Some((name, key)) = fam {
                *found.borrow_mut() = Some((key.id(), name));
                return Some(key);
            }
            *ward.borrow_mut() = w;
            *party.borrow_mut() = c;
            *peer.borrow_mut() = pr;
            peer_key
        };
        let mut seen = |key: &str, nonce: &str, _ts: i64| self.nonce_seen(key, nonce, now);
        let outcome = match envelope::open_request(frame, &lookup, &audience, now, &mut seen) {
            Ok(opened) => {
                if owner.into_inner().is_some_and(|k| k.id() == opened.key) {
                    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
                    let _actor = audit::ActorGuard::enter("owner".to_string());
                    let result = self.dispatch(&opened.method, opened.params);
                    return envelope::seal_reply(&self.key, &opened.nonce, &result);
                }
                if let Some((name, template, _)) = operator.into_inner().filter(|(_, _, k)| k.id() == opened.key) {
                    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Operator(name.clone()));
                    let result = self.dispatch_operator(&name, template.as_deref(), &opened.method, opened.params);
                    return envelope::seal_reply(&self.key, &opened.nonce, &result);
                }
                let party = party.into_inner().filter(|(_, k)| k.id() == opened.key);
                let ward = ward.into_inner().filter(|(_, k)| k.id() == opened.key);
                let peer = peer.into_inner().filter(|(_, k)| k.id() == opened.key);
                if matches!(opened.method.as_str(), "reliquary_catalog" | "reliquary_fetch")
                    && (peer.is_some() || party.is_some())
                {
                    let result = self.dispatch_reliquary_peer(&opened.method, opened.params);
                    return envelope::seal_reply(&self.key, &opened.nonce, &result);
                }
                if let Some((name, key)) = party.filter(|_| opened.method.starts_with("pact_") || ward.is_none()) {
                    let result = self.dispatch_counterparty(&name, &key, &opened.method, opened.params);
                    return envelope::seal_reply(&self.key, &opened.nonce, &result);
                }
                if let Some((name, key)) = ward {
                    let result = self.dispatch_ward(&name, &key, &opened.method, opened.params);
                    return envelope::seal_reply(&self.key, &opened.nonce, &result);
                }
                let Some((key_id, name)) = found.into_inner().filter(|(k, _)| *k == opened.key) else {
                    // Unreachable unless the lookup and the signature disagree; refuse.
                    self.refused(&Refusal::UnknownKey, &opened.key);
                    let generic = RpcErr::new("not_authenticated", 4, "request not authenticated");
                    return envelope::seal_reply(&self.key, &opened.nonce, &Err(generic));
                };
                debug_assert_eq!(key_id, opened.key);
                let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Familiar(name.clone()));
                let caller = format!("familiar:{name}");
                let _actor = audit::ActorGuard::enter(caller.clone());
                let result = self.dispatch_as(&caller, &opened.method, opened.params);
                return envelope::seal_reply(&self.key, &opened.nonce, &result);
            }
            Err(refusal) => refusal,
        };
        if role_conflict.get() {
            self.refused_detail("conflicting key roles", &envelope::claimed_key(frame));
        } else {
            self.refused(&outcome, &envelope::claimed_key(frame));
        }
        // Bound to no request: the nonce was not verified, and a copy of a
        // frame that already ran is refused too.
        envelope::seal_refusal(&self.key)
    }

    fn refused(&self, r: &Refusal, claimed: &str) {
        self.refused_detail(&r.reason(), claimed);
    }

    fn refused_detail(&self, why: &str, claimed: &str) {
        let short = sanitize_claimed_key(claimed);
        let reason = format!("{why} (claimed key {short}…, unverified)");
        *self.last_refusal.lock().unwrap() = Some(reason.clone());
        let allowed = self.refusal_limiter.lock().unwrap().allow(now_ms());
        if allowed {
            eprintln!("signed request refused: {reason}");
            self.record_audit_as(
                &format!("unverified:{short}"),
                "auth.refused",
                "signed_request",
                "denied",
                json!({"reason": why}),
            );
        }
    }

    /// The most recent refusal reason; the caller only ever sees a generic one.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn last_refusal(&self) -> Option<String> {
        self.last_refusal.lock().unwrap().clone()
    }

    /// Record a nonce; true if this familiar already used it. Nonces outlive
    /// a restart and expire well after the clock window has closed.
    fn nonce_seen(&self, key: &str, nonce: &str, now: i64) -> bool {
        self.nonce_seen_with_cap(key, nonce, now, MAX_ACTIVE_NONCES)
    }

    pub(super) fn nonce_seen_with_cap(
        &self,
        key: &str,
        nonce: &str,
        now: i64,
        max_nonces: usize,
    ) -> bool {
        // Lock order: nonce counts, then the database.
        let mut counts = self.nonce_counts.lock().unwrap();
        let at_cap = |c: &NonceCounts| c.per_key.get(key).copied().unwrap_or(0) >= max_nonces;
        // A key at its cap is refused here, without the database lock,
        // unless a sweep is due that may free some of its rows.
        if at_cap(&counts) && !counts.sweep_due(now) {
            return true;
        }
        let db = self.db.lock().unwrap();
        if counts.sweep_due(now) {
            match NonceCounts::load(&db, now) {
                Ok(fresh) => *counts = fresh,
                // A failed sweep keeps the old counts, which only overcount.
                Err(_) => counts.last_sweep_ms = now,
            }
        }
        if at_cap(&counts) {
            return true;
        }
        let expires = now.saturating_add(envelope::WINDOW_MS.saturating_mul(3));
        match db.execute(
            "INSERT OR IGNORE INTO nonces (key_id, nonce, expires) VALUES (?1, ?2, ?3)",
            params![key, nonce, expires],
        ) {
            Ok(1) => {
                *counts.per_key.entry(key.to_string()).or_insert(0) += 1;
                false
            }
            // Already present, or storage failed: never accept on doubt.
            _ => true,
        }
    }

    /// Recount live nonces per key from the table (tests that write rows
    /// directly use this to stand for a core restart).
    #[cfg(test)]
    pub(crate) fn reload_nonce_counts(&self, now: i64) {
        let db = self.db.lock().unwrap();
        *self.nonce_counts.lock().unwrap() = NonceCounts::load(&db, now).unwrap();
    }

    pub(super) fn dispatch_as(self: &Arc<Self>, caller: &str, method: &str, mut params: Value) -> Result<Value, RpcErr> {
        let _principal = match caller.strip_prefix("familiar:").filter(|n| !n.is_empty()) {
            Some(n) => principal::PrincipalGuard::enter(principal::PrincipalId::Familiar(n.to_string())),
            None => principal::PrincipalGuard::clear(),
        };
        if method == "ping" {
            let who = principal::require_principal()?;
            self.authorize_rpc(&who, method)?;
            let _: requests::Empty = decode(params)?;
            return Ok(crate::rpc::core_version_info());
        }
        if !params.is_object() {
            return Err(RpcErr::invalid("params must be an object"));
        }
        let who = principal::require_principal()?;
        if !SIGNED_METHODS.contains(&method) {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!("method `{method}` is not available to signed familiars"),
            ));
        }
        let org_active = match self.org_mode() {
            Ok(super::org::OrgMode::Active) => true,
            Ok(super::org::OrgMode::Off | super::org::OrgMode::Initialized) => false,
            Err(e) => {
                let reason = format!("org state unavailable: {e}");
                self.record_audit_as(caller, "org.denied", method, "denied", json!({"reason": reason}));
                return Err(RpcErr::new("not_authorized", 4, reason));
            }
        };
        // Authorize ritual access through `Core::authorize`; in non-org mode
        // not allowed and not saved answer alike (see `not_for_familiar`).
        let authorize_ritual = |name: &str, m: &str| -> Result<(), RpcErr> {
            match self.authorize(&who, &principal::Act::Run { ritual: name }) {
                Ok(()) => {
                    if !org_active && self.load_ritual(name, None)?.is_none() {
                        Err(super::familiars::not_for_familiar(caller, "ritual", name))
                    } else {
                        Ok(())
                    }
                }
                Err(e) => {
                    if org_active {
                        let (audit_target, detail) = if self.effective_principal(&who).is_err() {
                            (m, json!({"ritual": name, "reason": &e.message}))
                        } else {
                            (name, json!({"method": m, "reason": &e.message}))
                        };
                        self.record_audit_as(
                            caller,
                            "org.denied",
                            audit_target,
                            "denied",
                            detail,
                        );
                        Err(e)
                    } else {
                        Err(super::familiars::not_for_familiar(caller, "ritual", name))
                    }
                }
            }
        };
        match method {
            "rituals" => {
                let all = self.dispatch("rituals", params)?;
                let visible: Vec<Value> = all
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| {
                        r["ritual"].as_str().is_some_and(|n| {
                            self.authorize(&who, &principal::Act::Run { ritual: n }).is_ok()
                        })
                    })
                    .cloned()
                    .collect();
                Ok(Value::Array(visible))
            }
            "contract" => {
                let name = params["name"].as_str().unwrap_or("").to_string();
                authorize_ritual(&name, method)?;
                self.dispatch(method, params)
            }
            "compile" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                self.compile_as(params, Some(caller))
            }
            "propose_ritual" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                self.propose_ritual_as(params, Some(caller))
            }
            "transmutation_candidates" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                self.transmutation_candidates_as(params, Some(caller))
            }
            "cantrip_learn" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                self.cantrip_learn_as(params, Some(caller))
            }
            "cantrip_list" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                self.cantrip_list_as(params, Some(caller))
            }
            "cantrip_cast" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                self.cantrip_cast_as(params, Some(caller))
            }
            "cantrip_forget" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                self.cantrip_forget_as(params, Some(caller))
            }
            "cantrip_stage_cutover" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                self.cantrip_stage_cutover(params, Some(caller))
            }
            "petition_explain" => {
                self.authorize_rpc(&who, method)?;
                self.dispatch("petition_explain", params)
            }
            "familiar_arbitrate" => {
                self.authorize_rpc(&who, method)?;
                self.dispatch("familiar_arbitrate", params)
            }
            "fence_list" => self.dispatch("fence_list", params),
            "drill_inline" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                let name = params["ritual"].as_str().unwrap_or("").to_string();
                authorize_ritual(&name, method)?;
                self.drill_inline_as(params, Some(caller))
            }
            // A draft is the caller's own text, not a saved ritual it must be
            // allowed; the rituals the draft calls are checked against
            // `Core::authorize`, and the drill is sealed (see `drill_draft_as`).
            "drill_draft" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                self.drill_draft_as(params, Some(caller))
            }
            "rehearse" | "invoke" => {
                let target = params["target"].as_str().unwrap_or("").to_string();
                Self::check_path_target(&target, caller)?;
                authorize_ritual(&target, method)?;
                if let Some((field, _)) = params
                    .as_object()
                    .into_iter()
                    .flatten()
                    .find(|(k, v)| !SIGNED_RUN_FIELDS.contains(&k.as_str()) && !v.is_null())
                {
                    return Err(RpcErr::new(
                        "not_authorized",
                        4,
                        format!("`{field}` is chosen by the owner of this core, not by a calling agent"),
                    ));
                }
                // Paths are refused above, so the caller's directory is irrelevant.
                params["cwd"] = json!("/");
                // The familiar is who the signature says, whatever params claim.
                params["caller"] = json!(caller);
                self.dispatch(method, params)
            }
            "get" | "wait" | "events" | "cancel" => {
                if method == "wait" && params["timeout_ms"].as_u64().is_some_and(|t| t > MAX_SIGNED_WAIT_MS) {
                    return Err(RpcErr::invalid(format!("a signed wait is at most {MAX_SIGNED_WAIT_MS} ms; wait again")));
                }
                let raw = params["summon"].as_str().unwrap_or("").to_string();
                let id = self.resolve_summon_id_visible(&raw, &who)?;
                params["summon"] = json!(id);
                self.dispatch(method, params)
            }
            "petitions" => {
                params["status"] = json!("pending");
                self.dispatch("petitions", params)
            }
            "attune.probe" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                let p: super::attune::AttuneProbe = decode(params)?;
                let (provider, _) = backend::split_model(&p.model).map_err(RpcErr::invalid)?;
                self.authorize(&who, &principal::Act::Attune { provider })?;
                self.attune_probe_model(&p.model, Some(caller))
            }
            "pact_list" => {
                let all = self.dispatch("pact_list", json!({}))?;
                let visible: Vec<Value> = all
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| {
                        r["name"].as_str().is_some_and(|n| {
                            self.authorize(&who, &principal::Act::Pact { name: n }).is_ok()
                        })
                    })
                    .cloned()
                    .collect();
                Ok(Value::Array(visible))
            }
            "pact_show" | "pact_call" | "pact_call_status" => {
                self.authorize_rpc(&who, method)?;
                self.storage_health()?;
                // Who is calling is what the signature says, never a param.
                if let Some(m) = params.as_object_mut() {
                    m.remove("caller");
                }
                let which = params["pact"].as_str().unwrap_or("").to_string();
                let missing = || RpcErr::not_found(format!("no pact `{which}`"));
                let row = self.pact_row(&which).map_err(|_| missing())?;
                if self
                    .authorize(&who, &principal::Act::Pact { name: &row.name })
                    .is_err()
                {
                    return Err(missing());
                }
                match method {
                    "pact_call" => self.pact_call_as(caller, params),
                    "pact_call_status" => self.pact_call_status(params),
                    _ => {
                        let mut shown = self.pact_show(params)?;
                        // A familiar sees only the calls it made.
                        let mine: Vec<Value> = shown["calls"].as_array().into_iter().flatten().filter(|c| c["asked_by"] == caller).cloned().collect();
                        shown["calls"] = json!(mine);
                        Ok(shown)
                    }
                }
            }
            _ => Err(RpcErr::new(
                "not_authorized",
                4,
                format!("method `{method}` is not available to signed familiars"),
            )),
        }
    }
}
