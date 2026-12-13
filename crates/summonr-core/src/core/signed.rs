//! signed requests: verification, the method gate, and separation between
//! familiars. Unsigned requests never reach this module.
use super::*;
use crate::envelope::{self, Refusal};

/// What a signed caller may ask the core to do. Everything else is the
/// owner's, at the terminal.
#[cfg(test)]
pub(super) const SIGNED_METHODS: &[&str] = &[
    "rituals", "contract", "rehearse", "invoke", "get", "wait", "events", "cancel", "petitions",
    "petition_explain", "fence_list", "compile", "drill_inline", "drill_draft", "propose_ritual",
    "transmutation_candidates", "cantrip_learn", "cantrip_list", "cantrip_cast", "cantrip_forget",
    "cantrip_stage_cutover", "familiar_arbitrate",
    "pact_list", "pact_show", "pact_call", "pact_call_status", "attune.probe",
];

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
        let lookup = |id: &str| {
            if let Some(key) = self.owner_by_key(id) {
                *owner.borrow_mut() = Some(key);
                return Some(key);
            }
            if let Some((name, template, key)) = self.operator_by_key(id) {
                *operator.borrow_mut() = Some((name, template, key));
                return Some(key);
            }
            if let Some((name, key)) = self.familiar_by_key(id) {
                *found.borrow_mut() = Some((key.id(), name));
                return Some(key);
            }
            // A core this core witnesses, a pact counterparty, or a pinned peer,
            // signing with its core key. One core may be several; the method decides.
            let w = self.ward_by_key(id);
            let c = self.counterparty_by_key(id);
            let pr = self.peer_by_key(id);
            let key = w
                .as_ref()
                .map(|(_, k)| *k)
                .or_else(|| c.as_ref().map(|(_, k)| *k))
                .or_else(|| pr.as_ref().map(|(_, k)| *k));
            *ward.borrow_mut() = w;
            *party.borrow_mut() = c;
            *peer.borrow_mut() = pr;
            key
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
        self.refused(&outcome, &envelope::claimed_key(frame));
        // Bound to no request: the nonce was not verified, and a copy of a
        // frame that already ran is refused too.
        envelope::seal_refusal(&self.key)
    }

    fn refused(&self, r: &Refusal, claimed: &str) {
        let short: String = claimed.chars().take(16).collect();
        let reason = format!("{} (claimed key {short}…, unverified)", r.reason());
        eprintln!("signed request refused: {reason}");
        *self.last_refusal.lock().unwrap() = Some(reason);
        self.record_audit_as(
            &format!("unverified:{short}"),
            "auth.refused",
            "signed_request",
            "denied",
            json!({"reason": r.reason()}),
        );
    }

    /// The most recent refusal reason; the caller only ever sees a generic one.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn last_refusal(&self) -> Option<String> {
        self.last_refusal.lock().unwrap().clone()
    }

    /// Record a nonce; true if this familiar already used it. Nonces outlive
    /// a restart and expire well after the clock window has closed.
    fn nonce_seen(&self, key: &str, nonce: &str, now: i64) -> bool {
        let db = self.db.lock().unwrap();
        let _ = db.execute("DELETE FROM nonces WHERE expires < ?1", params![now]);
        match db.execute(
            "INSERT OR IGNORE INTO nonces (key_id, nonce, expires) VALUES (?1, ?2, ?3)",
            params![key, nonce, now + 3 * envelope::WINDOW_MS],
        ) {
            Ok(1) => false,
            // Already present, or storage failed: never accept on doubt.
            _ => true,
        }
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
            _ => self.dispatch(method, params),
        }
    }
}
