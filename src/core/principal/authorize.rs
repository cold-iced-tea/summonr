//! Single authorization gate (`Core::authorize`) and per-principal adapters.

use super::*;
use crate::core::audit;
use crate::core::operators::OperatorRole;
use crate::core::org::{OrgMode, OrgPerm};
use crate::core::rbac::{PermissionAction, RbacDecision};
use crate::core::Core;
use crate::ritual::{Grant, Step};
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;

impl Core {
    /// Single authorization gate for every principal and every act, implemented
    /// over today's stores through per-principal adapters (Phase 1).
    pub(crate) fn authorize(&self, who: &PrincipalId, act: &Act<'_>) -> Result<(), RpcErr> {
        #[cfg(test)]
        {
            AUTHORIZE_CALLS.with(|c| c.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
            if let Act::Grant { atoms, .. } = act {
                CAPTURED_GRANT_ATOMS.with(|c| c.borrow_mut().push(atoms.to_vec()));
            }
        }
        if let Act::Run { ritual } = act {
            if !matches!(who, PrincipalId::Owner) && super::super::is_path(ritual) {
                return Err(deny(format!(
                    "ritual file target `{ritual}` requires the owner"
                )));
            }
        }
        if let Act::Op {
            ritual,
            need,
            effect,
        } = act
        {
            return self.authorize_op(who, ritual, need, effect);
        }
        if let Act::GrantStored { ritual, atoms } = act {
            return self.authorize_grant_stored(who, ritual, atoms);
        }
        if let Act::See { subject, petition } = act {
            return self.authorize_see(who, subject, *petition);
        }
        match who {
            PrincipalId::Owner => Self::authorize_owner(act),
            PrincipalId::Agent => Self::authorize_agent(act),
            PrincipalId::Familiar(name) => self.authorize_familiar(name, act),
            PrincipalId::Operator(name) => self.authorize_operator(name, act),
            PrincipalId::Pact(name) => self.authorize_pact(name, act),
        }
    }

    /// Single RPC gate shared by `Core::dispatch` and `dispatch_as` arms that
    /// bypass `Core::dispatch`. Records `org.denied` / `rbac.denied` with the
    /// exact principal-derived actor and detail shape the pre-gate paths wrote.
    pub(crate) fn authorize_rpc(&self, who: &PrincipalId, method: &str) -> Result<(), RpcErr> {
        let Err(err) = self.authorize(who, &Act::Rpc { method }) else {
            return Ok(());
        };
        let org_active = !matches!(
            self.org_mode(),
            Ok(OrgMode::Off | OrgMode::Initialized)
        );
        match who {
            PrincipalId::Operator(name) => {
                let role_str = self
                    .operator_role_by_name(name)
                    .map(|r| r.as_str().to_string());
                let actor = match role_str.as_deref() {
                    Some(r) => format!("operator:{name}({r})"),
                    None => {
                        let cur = audit::current_actor();
                        if cur.starts_with(&format!("operator:{name}")) {
                            cur
                        } else {
                            format!("operator:{name}")
                        }
                    }
                };
                if org_active {
                    self.record_audit_as(
                        &actor,
                        "org.denied",
                        method,
                        "denied",
                        serde_json::json!({"reason": err.message}),
                    );
                } else {
                    let detail = match role_str {
                        Some(r) => serde_json::json!({"role": r, "reason": err.message}),
                        None => serde_json::json!({"reason": err.message}),
                    };
                    self.record_audit_as(&actor, "rbac.denied", method, "denied", detail);
                }
            }
            PrincipalId::Familiar(name) if org_active => {
                let actor = format!("familiar:{name}");
                self.record_audit_as(
                    &actor,
                    "org.denied",
                    method,
                    "denied",
                    serde_json::json!({"reason": err.message}),
                );
            }
            _ => {}
        }
        Err(err)
    }

    pub(super) fn org_active(&self) -> Result<bool, RpcErr> {
        match self.org_mode() {
            Ok(OrgMode::Active) => Ok(true),
            Ok(OrgMode::Off | OrgMode::Initialized) => Ok(false),
            Err(e) => Err(deny(format!("org state unavailable: {e}"))),
        }
    }

    pub(in crate::core) fn operator_role_by_name(&self, name: &str) -> Option<OperatorRole> {
        let role_s: String = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT role FROM operators WHERE name=?1 AND revoked IS NULL",
                params![name],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()?;
        OperatorRole::parse(&role_s).ok()
    }

    /// Whether granting effective `atom` (after the handler's `hold` and
    /// `open_targets` defaulting in `grants.rs:442-455`) on `ritual` would
    /// lower an approval floor or open write targets relative to existing
    /// stored grants on `ritual`.
    fn atom_lowers_or_opens(&self, ritual: &str, atom: &Grant) -> Result<bool, RpcErr> {
        let prior_rows: Vec<Grant> = {
            let db = self.db.lock().unwrap();
            let mut st = db
                .prepare("SELECT grant_json FROM grants WHERE ritual=?1")
                .map_err(|e| deny(format!("cannot read grants: {e}")))?;
            let rows = st
                .query_map(params![ritual], |r| r.get::<_, String>(0))
                .map_err(|e| deny(format!("cannot read grants: {e}")))?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(|e| deny(format!("cannot read grants: {e}")))?;
                if let Ok(parsed) = serde_json::from_str::<Grant>(&raw) {
                    if parsed.same_scope(atom) {
                        out.push(parsed);
                    }
                }
            }
            out
        };
        let refs: Vec<&Grant> = prior_rows.iter().collect();
        let eff_prior = super::super::grants::effective_prior_for(&refs);
        Ok(super::super::grants::atom_lowers_or_opens_prior(&self.cfg, atom, eff_prior))
    }

    /// Collect the names of the pinned ritual and every ritual reachable in
    /// its call tree (bounded by `max_depth` and cycle-safe).
    fn pinned_call_tree(&self, root_name: &str, root_hash: &str) -> Vec<String> {
        let mut names = vec![root_name.to_string()];
        let mut visited = HashSet::from([(root_name.to_string(), root_hash.to_string())]);
        let root_def = {
            let db = self.db.lock().unwrap();
            db.query_row(
                "SELECT def FROM rituals WHERE name=?1 AND hash=?2",
                params![root_name, root_hash],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|raw| crate::ritual::decode_stored(&raw).ok())
        };
        if let Some(def) = root_def {
            let max_depth = self.cfg.max_depth();
            self.collect_call_tree_steps(&def.steps, 0, max_depth, &mut visited, &mut names);
            self.collect_call_tree_steps(&def.finally, 0, max_depth, &mut visited, &mut names);
        }
        names
    }

    /// Every child ritual name reachable in `def`'s call tree, recursively,
    /// reading each child from the saved definitions at its pinned version
    /// (bounded by `max_depth` and cycle-safe).
    pub(crate) fn call_tree(&self, def: &crate::ritual::Ritual) -> Vec<String> {
        let mut names = Vec::new();
        let mut visited = HashSet::new();
        let max_depth = self.cfg.max_depth();
        self.collect_call_tree_steps(&def.steps, 0, max_depth, &mut visited, &mut names);
        self.collect_call_tree_steps(&def.finally, 0, max_depth, &mut visited, &mut names);
        names
    }

    fn collect_call_tree_steps(
        &self,
        steps: &[Step],
        depth: u32,
        max_depth: u32,
        visited: &mut HashSet<(String, String)>,
        names: &mut Vec<String>,
    ) {
        for s in steps {
            if let Some(child_name) = &s.ritual {
                if !names.iter().any(|n| n == child_name) {
                    names.push(child_name.clone());
                }
                if depth < max_depth {
                    if let Ok(Some((_, child_hash, child_def))) =
                        self.load_ritual(child_name, s.version)
                    {
                        if visited.insert((child_name.clone(), child_hash)) {
                            self.collect_call_tree_steps(
                                &child_def.steps,
                                depth + 1,
                                max_depth,
                                visited,
                                names,
                            );
                            self.collect_call_tree_steps(
                                &child_def.finally,
                                depth + 1,
                                max_depth,
                                visited,
                                names,
                            );
                        }
                    }
                }
            }
            for sub in [&s.steps, &s.then, &s.otherwise, &s.fallback]
                .into_iter()
                .flatten()
            {
                self.collect_call_tree_steps(sub, depth, max_depth, visited, names);
            }
        }
    }

    fn authorize_org_model(
        &self,
        principal: &str,
        ritual: &str,
        model: &str,
    ) -> Result<(), RpcErr> {
        let ritual_opt = (!ritual.is_empty() && ritual != "*").then_some(ritual);
        if let Some(r) = ritual_opt {
            self.org_allows(principal, OrgPerm::Ritual(r))
                .map_err(deny)?;
        }
        for action in ["call", model] {
            let need = crate::reagent::need("model", action, &[], &[]);
            let perm = match ritual_opt {
                Some(r) => OrgPerm::Grant {
                    ritual: r,
                    need: &need,
                },
                None => OrgPerm::SessionModel(&need),
            };
            self.org_allows(principal, perm).map_err(deny)?;
        }
        Ok(())
    }

    fn authorize_owner(_act: &Act<'_>) -> Result<(), RpcErr> {
        Ok(())
    }

    fn authorize_agent(act: &Act<'_>) -> Result<(), RpcErr> {
        match act {
            Act::Rpc { method } => {
                if AGENT_METHODS.contains(method) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "`{method}` is not allowed for an unsigned agent"
                    )))
                }
            }
            Act::ReadPath { .. } => Err(deny("unsigned agent may not read host paths")),
            Act::WritePath { .. } => Err(deny("unsigned agent may not write host paths")),
            Act::Pact { .. } => Err(deny("unsigned agent may not use pacts")),
            Act::Save { .. } => Err(deny("unsigned agent may not save rituals")),
            Act::Grant { .. } => Err(deny("unsigned agent may not manage grants")),
            Act::GrantStored { .. } => unreachable!("Act::GrantStored is handled in Core::authorize"),
            Act::Op { .. } => unreachable!("Act::Op is handled in Core::authorize"),
            Act::See { .. } => unreachable!("Act::See is handled in Core::authorize"),
            Act::Run { .. } | Act::Model { .. } | Act::Attune { .. } => Ok(()),
        }
    }

    fn authorize_familiar(&self, name: &str, act: &Act<'_>) -> Result<(), RpcErr> {
        let Some(allowed) = self.familiar_allowed_by_name(name) else {
            return Err(deny(format!("familiar `{name}` is not active")));
        };
        if matches!(act, Act::Rpc { method: "ping" }) {
            return Ok(());
        }
        let org_active = self.org_active()?;
        let principal = format!("familiar:{name}");
        if org_active {
            self.org_chain_live(&principal).map_err(deny)?;
        }
        match act {
            Act::Rpc { method } => {
                if *method == "ping" || super::super::signed::SIGNED_METHODS.contains(method) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "`{method}` belongs to the owner of this core"
                    )))
                }
            }
            Act::Run { ritual } | Act::Save { ritual } => {
                if org_active {
                    self.org_allows(&principal, OrgPerm::Ritual(ritual))
                        .map_err(|reason| deny(format!("ritual `{ritual}` is {reason}")))
                } else if !ritual.contains('*')
                    && allowed
                        .iter()
                        .filter(|a| !a.starts_with("pact:") && !a.starts_with("attune:"))
                        .any(|pat| crate::scope::pattern_covers(pat, ritual))
                {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "familiar `{name}` is not allowed ritual `{ritual}`"
                    )))
                }
            }
            Act::Pact { name: pact_name } => {
                if !pact_name.contains('*')
                    && allowed
                        .iter()
                        .filter_map(|a| a.strip_prefix("pact:"))
                        .any(|pat| crate::scope::pattern_covers(pat, pact_name))
                {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "familiar `{name}` is not allowed pact `{pact_name}`"
                    )))
                }
            }
            Act::Attune { provider } => {
                if !provider.contains('*')
                    && allowed
                        .iter()
                        .filter_map(|a| a.strip_prefix("attune:"))
                        .any(|pat| crate::scope::pattern_covers(pat, provider))
                {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "familiar `{name}` may not attune provider `{provider}`"
                    )))
                }
            }
            Act::Op { .. } => unreachable!("Act::Op is handled in Core::authorize"),
            Act::Model { ritual, model } => {
                if org_active {
                    self.authorize_org_model(&principal, ritual, model)
                } else {
                    Ok(())
                }
            }
            Act::Grant { .. } => Err(deny(format!("familiar `{name}` may not manage grants"))),
            Act::GrantStored { .. } => unreachable!("Act::GrantStored is handled in Core::authorize"),
            Act::See { .. } => unreachable!("Act::See is handled in Core::authorize"),
            Act::ReadPath { .. } => {
                Err(deny(format!("familiar `{name}` may not read host paths")))
            }
            Act::WritePath { .. } => {
                Err(deny(format!("familiar `{name}` may not write host paths")))
            }
        }
    }

    fn authorize_operator(&self, name: &str, act: &Act<'_>) -> Result<(), RpcErr> {
        let Some(role) = self.operator_role_by_name(name) else {
            return Err(deny(format!("operator `{name}` is not active")));
        };
        let org_active = self.org_active()?;
        let principal = format!("operator:{name}");
        if org_active {
            self.org_chain_live(&principal).map_err(deny)?;
        }
        match act {
            Act::ReadPath { .. } => {
                Err(deny(format!("operator `{name}` may not read host paths")))
            }
            Act::WritePath { method, .. } => {
                if org_active {
                    let chain = {
                        let db = self.db.lock().unwrap();
                        Self::org_chain_live_in(&db, &principal).map_err(deny)?
                    };
                    let is_org_admin = chain.iter().all(|c| {
                        c.scope
                            .rpc
                            .iter()
                            .any(|p| crate::scope::pattern_covers(p, "*"))
                    });
                    if is_org_admin {
                        Ok(())
                    } else {
                        Err(deny(format!(
                            "operator `{name}` may not write `{method}` output to host paths"
                        )))
                    }
                } else {
                    let allowed = match *method {
                        "audit_export" => matches!(
                            role,
                            OperatorRole::Admin | OperatorRole::SecurityAdmin
                        ),
                        _ => matches!(role, OperatorRole::Admin),
                    };
                    if allowed {
                        Ok(())
                    } else {
                        Err(deny(format!(
                            "operator `{name}` with role `{}` may not write `{method}` output to host paths",
                            role.as_str()
                        )))
                    }
                }
            }
            Act::Rpc { method } => {
                if !org_active && *method == "grant_confirm" {
                    return Err(deny(
                        "confirming ritual grants belongs to the owner of this core",
                    ));
                }
                if !org_active
                    && matches!(
                        *method,
                        "proposal_list" | "proposal_show" | "proposal_accept" | "proposal_reject"
                    )
                {
                    return Err(deny(format!(
                        "`{method}` belongs to the owner of this core"
                    )));
                }
                if org_active {
                    if role != OperatorRole::Summoner && !role.allows(method) {
                        return Err(deny(format!(
                            "operator `{name}` with role `{}` is not authorized for `{method}`",
                            role.as_str()
                        )));
                    }
                    self.org_allows(&principal, OrgPerm::Rpc(method))
                        .map_err(deny)
                } else if role.allows(method) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "operator `{name}` with role `{}` is not authorized for `{method}`",
                        role.as_str()
                    )))
                }
            }
            Act::Run { ritual } => {
                if org_active {
                    self.org_allows(&principal, OrgPerm::Ritual(ritual))
                        .map_err(|reason| deny(format!("ritual `{ritual}` is {reason}")))
                } else if role.allows("invoke") || role.allows("rehearse") {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "operator `{name}` with role `{}` is not authorized to run `{ritual}`",
                        role.as_str()
                    )))
                }
            }
            Act::Save { ritual } => {
                if org_active {
                    self.org_allows(&principal, OrgPerm::Rpc("inscribe"))
                        .map_err(deny)?;
                    self.org_allows(&principal, OrgPerm::Ritual(ritual))
                        .map_err(deny)
                } else if role.allows("inscribe")
                    || role.allows("reliquary_inscribe")
                    || role.allows("reliquary_import")
                    || role.allows("session_inscribe")
                {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "operator `{name}` with role `{}` is not authorized to save `{ritual}`",
                        role.as_str()
                    )))
                }
            }
            Act::Grant { ritual, atoms } => {
                for atom in *atoms {
                    if self.atom_lowers_or_opens(ritual, atom)? {
                        return Err(deny(
                            "lowering an approval floor or opening write targets requires the owner",
                        ));
                    }
                }
                if org_active {
                    self.org_allows(&principal, OrgPerm::Ritual(ritual))
                        .map_err(deny)?;
                    for atom in *atoms {
                        let norm = normalize_grant(atom);
                        self.org_allows(
                            &principal,
                            OrgPerm::Grant {
                                ritual,
                                need: &norm,
                            },
                        )
                        .map_err(deny)?;
                    }
                }
                Ok(())
            }
            Act::GrantStored { .. } => unreachable!("Act::GrantStored is handled in Core::authorize"),
            Act::Op { .. } => unreachable!("Act::Op is handled in Core::authorize"),
            Act::See { .. } => unreachable!("Act::See is handled in Core::authorize"),
            Act::Model { ritual, model } => {
                if org_active {
                    self.authorize_org_model(&principal, ritual, model)
                } else {
                    let ctx = self.actor_context_for(&principal);
                    let r = (!ritual.is_empty()).then_some(*ritual);
                    self.authorize_model(Some(&ctx), r, model)
                        .map_err(|(_, reason)| deny(reason))
                }
            }
            Act::Pact { name: pact_name } => {
                if org_active {
                    self.org_allows(&principal, OrgPerm::Rpc("pact_call"))
                        .map_err(deny)
                } else if role.allows("pact_call") {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "operator `{name}` with role `{}` is not authorized for pact `{pact_name}`",
                        role.as_str()
                    )))
                }
            }
            Act::Attune { provider } => {
                if org_active {
                    self.org_allows(&principal, OrgPerm::Rpc("attune.probe"))
                        .map_err(deny)
                } else if role.allows("attune.probe") {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "operator `{name}` with role `{}` may not attune provider `{provider}`",
                        role.as_str()
                    )))
                }
            }
        }
    }

    /// Whether `key` is a party (caller, callee, or witness) to `terms` on this core.
    fn key_is_party_to_terms(&self, key: &PublicKey, terms: &crate::pact::Terms) -> bool {
        let me = self.key.public().id();
        let kid = key.id();
        let key_id = |text: &str| PublicKey::parse(text).ok().map(|k| k.id());
        let caller_id = key_id(&terms.caller);
        let callee_id = key_id(&terms.callee);
        let is_witness = |id: &str| {
            terms
                .witnesses
                .iter()
                .any(|w| key_id(w).as_deref() == Some(id))
        };
        (caller_id.as_deref() == Some(kid.as_str()) && callee_id.as_deref() == Some(me.as_str()))
            || (callee_id.as_deref() == Some(kid.as_str())
                && caller_id.as_deref() == Some(me.as_str()))
            || (is_witness(&kid)
                && (caller_id.as_deref() == Some(me.as_str())
                    || callee_id.as_deref() == Some(me.as_str())))
            || (is_witness(&me)
                && (caller_id.as_deref() == Some(kid.as_str())
                    || callee_id.as_deref() == Some(kid.as_str())))
    }

    /// Full callee-side pact liveness check: callee row by exact name,
    /// `state == "agreed"` (or `"superseded"` when `allow_superseded` is true
    /// for already-open calls finishing `Act::Op` / `Act::Model`), valid
    /// `agreed_by` principal (never `Pact(_)`), unexpired, and key-based
    /// verification against `other_key(terms)` when a counterparty connection
    /// key is present.
    fn live_callee_pact(
        &self,
        name: &str,
        allow_superseded: bool,
    ) -> Result<(crate::pact::Terms, PrincipalId), RpcErr> {
        let row: Option<(String, String, Option<String>)> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT id, state, agreed_by FROM pacts WHERE name=?1 AND side='callee'",
                params![name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| deny(format!("cannot read pact `{name}`: {e}")))?;
        let Some((id, state, agreed_by_raw)) = row else {
            return Err(deny(format!("callee pact `{name}` is not active")));
        };
        let state_ok = state == "agreed" || (allow_superseded && state == "superseded");
        if !state_ok {
            return Err(deny(format!("pact `{name}` is {state}, not agreed")));
        }
        let agreer = match agreed_by_raw.as_deref() {
            Some(raw) => PrincipalId::parse(raw)
                .ok_or_else(|| deny(format!("pact `{name}` has unparseable agreer `{raw}`")))?,
            None => return Err(deny(format!("pact `{name}` has no recorded agreer"))),
        };
        if matches!(agreer, PrincipalId::Pact(_)) {
            return Err(deny(format!(
                "pact `{name}` cannot be agreed by a pact principal"
            )));
        }
        let terms = {
            let db = self.db.lock().unwrap();
            super::super::pacts::terms_of(&db, &id)
                .map_err(|_| deny(format!("pact `{name}` terms are unavailable")))?
        };
        if let Some(conn_key) = current_counterparty_key() {
            let expected = self
                .other_key(&terms)
                .map_err(|e| deny(format!("pact `{name}` counterparty key invalid: {}", e.message)))?;
            if conn_key.id() != expected.id() {
                return Err(deny(format!(
                    "connection key does not match pact `{name}` counterparty key"
                )));
            }
        }
        if crate::pact::expires_ms(&terms.expires).map_or(true, |e| super::super::now_ms() > e) {
            return Err(deny(format!("pact `{name}` has expired")));
        }
        Ok((terms, agreer))
    }

    /// Check that `agreer` currently has authority over the pinned ritual (and
    /// its pinned call tree) and the pinned hash's standing grants (Settled #3).
    pub(in crate::core) fn authorize_pact_agreer(
        &self,
        agreer: &PrincipalId,
        t: &crate::pact::Terms,
    ) -> Result<(), RpcErr> {
        for ritual in self.pinned_call_tree(&t.ritual.name, &t.ritual.hash) {
            self.authorize(agreer, &Act::Run { ritual: &ritual })?;
        }
        let grants = self
            .grants_for(&t.ritual.name, &t.ritual.hash)
            .map_err(|e| deny(e.message))?;
        self.authorize(
            agreer,
            &Act::GrantStored {
                ritual: &t.ritual.name,
                atoms: &grants,
            },
        )?;
        Ok(())
    }

    /// Authorize a pact principal (`pact:NAME`).
    ///
    /// - `Act::Rpc` for `pact_offer` / `pact_offers` requires an admitted
    ///   counterparty connection key (no pact row, agreed state, or expiry).
    /// - `Act::Rpc` for `pact_post` / `pact_sync` requires an admitted
    ///   counterparty connection key that is a party (caller, callee, or
    ///   witness) to the named pact (any side or state; handlers keep their
    ///   own state checks).
    /// - `Act::Rpc` for `pact_rehearse` requires an admitted counterparty party
    ///   key on a callee-side offered or agreed unexpired pact.
    /// - `Run`, `Op`, and `Model` require a live, agreed, unexpired callee-side
    ///   pact row (key-verified against `other_key` when a connection key is
    ///   present), AND are met with the agreer's CURRENT authority (Settled #3).
    fn authorize_pact(&self, name: &str, act: &Act<'_>) -> Result<(), RpcErr> {
        match act {
            Act::Rpc {
                method: "pact_offer" | "pact_offers",
            } => {
                let Some(conn_key) = current_counterparty_key() else {
                    return Err(deny("counterparty request has no authenticated key"));
                };
                if self.counterparty_by_key(&conn_key.id()).is_none() {
                    return Err(deny("counterparty key is not admitted"));
                }
                Ok(())
            }
            Act::Rpc {
                method: "pact_post" | "pact_sync",
            } => {
                let Some(conn_key) = current_counterparty_key() else {
                    return Err(deny("counterparty request has no authenticated key"));
                };
                if self.counterparty_by_key(&conn_key.id()).is_none() {
                    return Err(deny("counterparty key is not admitted"));
                }
                let id: Option<String> = self
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT id FROM pacts WHERE name=?1",
                        params![name],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| deny(format!("cannot read pact `{name}`: {e}")))?;
                let Some(id) = id else {
                    return Err(RpcErr::not_found(format!("no pact `{name}`")));
                };
                let terms = {
                    let db = self.db.lock().unwrap();
                    super::super::pacts::terms_of(&db, &id)
                        .map_err(|_| RpcErr::not_found(format!("no pact `{name}`")))?
                };
                if !self.key_is_party_to_terms(&conn_key, &terms) {
                    return Err(RpcErr::not_found(format!("no pact `{name}`")));
                }
                Ok(())
            }
            Act::Rpc {
                method: "pact_rehearse",
            } => {
                let Some(conn_key) = current_counterparty_key() else {
                    return Err(deny("counterparty request has no authenticated key"));
                };
                if self.counterparty_by_key(&conn_key.id()).is_none() {
                    return Err(deny("counterparty key is not admitted"));
                }
                let row: Option<(String, String)> = self
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT id, state FROM pacts WHERE name=?1 AND side='callee'",
                        params![name],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(|e| deny(format!("cannot read pact `{name}`: {e}")))?;
                let Some((id, state)) = row else {
                    return Err(RpcErr::not_found(format!("no pact `{name}`")));
                };
                let terms = {
                    let db = self.db.lock().unwrap();
                    super::super::pacts::terms_of(&db, &id)
                        .map_err(|_| RpcErr::not_found(format!("no pact `{name}`")))?
                };
                if !self.key_is_party_to_terms(&conn_key, &terms) {
                    return Err(RpcErr::not_found(format!("no pact `{name}`")));
                }
                if !matches!(state.as_str(), "offered" | "agreed") {
                    return Err(deny(format!("pact `{name}` is {state}, not offered or agreed")));
                }
                if crate::pact::expires_ms(&terms.expires).map_or(true, |e| super::super::now_ms() > e) {
                    return Err(deny(format!("pact `{name}` has expired")));
                }
                Ok(())
            }
            Act::Rpc { method } => Err(deny(format!(
                "pact `{name}` is not authorized for rpc `{method}`"
            ))),
            Act::Run { ritual } => {
                let (terms, agreer) = self.live_callee_pact(name, false)?;
                let call_tree = self.pinned_call_tree(&terms.ritual.name, &terms.ritual.hash);
                let in_tree = !ritual.contains('*')
                    && call_tree
                        .iter()
                        .any(|r| crate::scope::pattern_covers(r, ritual));
                if !in_tree {
                    return Err(deny(format!(
                        "pact `{name}` pins `{}`, not `{ritual}`",
                        terms.ritual.name
                    )));
                }
                self.authorize(&agreer, &Act::Run { ritual })
            }
            Act::Op { .. } => unreachable!("Act::Op is handled in Core::authorize"),
            Act::Model { ritual, model } => {
                let (terms, agreer) = self.live_callee_pact(name, true)?;
                let call_tree = self.pinned_call_tree(&terms.ritual.name, &terms.ritual.hash);
                let in_tree = !ritual.contains('*')
                    && call_tree
                        .iter()
                        .any(|r| crate::scope::pattern_covers(r, ritual));
                if !in_tree {
                    return Err(deny(format!(
                        "pact `{name}` pins `{}` (call tree does not include `{ritual}`)",
                        terms.ritual.name
                    )));
                }
                if terms.ceilings.per_call.requests == Some(0)
                    || terms.ceilings.total.requests == Some(0)
                {
                    return Err(deny(format!(
                        "pact `{name}` does not allow model requests"
                    )));
                }
                self.authorize(&agreer, &Act::Model { ritual, model })
            }
            Act::GrantStored { .. } => unreachable!("Act::GrantStored is handled in Core::authorize"),
            Act::See { .. } => unreachable!("Act::See is handled in Core::authorize"),
            Act::Save { .. }
            | Act::Grant { .. }
            | Act::Pact { .. }
            | Act::Attune { .. }
            | Act::ReadPath { .. }
            | Act::WritePath { .. } => Err(deny(format!(
                "pact `{name}` is not authorized for this act"
            ))),
        }
    }

    /// Single `Act::Op` decision implementation used by `Core::authorize`.
    /// When an `OpCheckCacheGuard` is active (inside a single
    /// `authorize_op_grants` call), reuses the hoisted `OpCheck` for
    /// `(who, ritual, effect == "pure")` so `pinned_call_tree`, org chains,
    /// and RBAC contexts are not recomputed per grant.
    fn authorize_op(
        &self,
        who: &PrincipalId,
        ritual: &str,
        need: &Grant,
        effect: &str,
    ) -> Result<(), RpcErr> {
        let is_pure = effect == "pure";
        let cached: Option<Result<Rc<OpCheck>, RpcErr>> = OP_CHECK_CACHE.with(|c| {
            c.borrow()
                .as_ref()
                .and_then(|map| map.get(&(who.clone(), ritual.to_string(), is_pure)).cloned())
        });
        let check = match cached {
            Some(res) => res?,
            None => {
                let computed = self.prepare_op_check(who, ritual, effect).map(Rc::new);
                OP_CHECK_CACHE.with(|c| {
                    if let Some(map) = c.borrow_mut().as_mut() {
                        map.insert((who.clone(), ritual.to_string(), is_pure), computed.clone());
                    }
                });
                computed?
            }
        };
        self.check_op_grant(&check, ritual, need, effect)
    }

    fn prepare_op_check(
        &self,
        who: &PrincipalId,
        ritual: &str,
        effect: &str,
    ) -> Result<OpCheck, RpcErr> {
        match who {
            PrincipalId::Owner | PrincipalId::Agent => Ok(OpCheck::AllowAll),
            PrincipalId::Familiar(name) => {
                if self.familiar_allowed_by_name(name).is_none() {
                    return Err(deny(format!("familiar `{name}` is not active")));
                }
                if self.org_active()? {
                    let principal = format!("familiar:{name}");
                    let chain = {
                        let db = self.db.lock().unwrap();
                        Self::org_chain_live_in(&db, &principal).map_err(deny)?
                    };
                    if effect == "pure" {
                        return Ok(OpCheck::AllowAll);
                    }
                    if ritual != "*" {
                        Self::org_scope_allows(&chain, OrgPerm::Ritual(ritual)).map_err(deny)?;
                    }
                    Ok(OpCheck::OrgChain(chain))
                } else {
                    Ok(OpCheck::AllowAll)
                }
            }
            PrincipalId::Operator(name) => {
                if self.operator_role_by_name(name).is_none() {
                    return Err(deny(format!("operator `{name}` is not active")));
                }
                let principal = format!("operator:{name}");
                if self.org_active()? {
                    let chain = {
                        let db = self.db.lock().unwrap();
                        Self::org_chain_live_in(&db, &principal).map_err(deny)?
                    };
                    if effect == "pure" {
                        return Ok(OpCheck::AllowAll);
                    }
                    if ritual != "*" {
                        Self::org_scope_allows(&chain, OrgPerm::Ritual(ritual)).map_err(deny)?;
                    }
                    Ok(OpCheck::OrgChain(chain))
                } else if effect == "pure" {
                    Ok(OpCheck::AllowAll)
                } else {
                    Ok(OpCheck::Rbac(self.actor_context_for(&principal)))
                }
            }
            PrincipalId::Pact(name) => {
                let (terms, agreer) = self.live_callee_pact(name, true)?;
                let call_tree = self.pinned_call_tree(&terms.ritual.name, &terms.ritual.hash);
                let in_tree = !ritual.contains('*')
                    && call_tree
                        .iter()
                        .any(|r| crate::scope::pattern_covers(r, ritual));
                if !in_tree {
                    return Err(deny(format!(
                        "pact `{name}` pins `{}` (call tree does not include `{ritual}`)",
                        terms.ritual.name
                    )));
                }
                let agreer_check = self.prepare_op_check(&agreer, ritual, effect)?;
                if effect == "pure" {
                    return Ok(OpCheck::AllowAll);
                }
                if terms.ceilings.per_call.tool_calls == Some(0)
                    || terms.ceilings.total.tool_calls == Some(0)
                {
                    return Err(deny(format!("pact `{name}` does not allow tool calls")));
                }
                let standing = self
                    .grants_for(&terms.ritual.name, &terms.ritual.hash)
                    .map_err(|e| deny(e.message))?;
                Ok(OpCheck::PactGrants {
                    name: name.clone(),
                    standing,
                    agreer: Box::new(agreer_check),
                })
            }
        }
    }

    fn check_op_grant(
        &self,
        check: &OpCheck,
        ritual: &str,
        need: &Grant,
        effect: &str,
    ) -> Result<(), RpcErr> {
        if effect == "pure" {
            return Ok(());
        }
        match check {
            OpCheck::AllowAll => Ok(()),
            OpCheck::OrgChain(chain) => {
                let norm = normalize_grant(need);
                Self::org_scope_allows(
                    chain,
                    OrgPerm::Grant {
                        ritual,
                        need: &norm,
                    },
                )
                .map_err(deny)
            }
            OpCheck::Rbac(ctx) => {
                let action = if effect == "read" {
                    PermissionAction::Read
                } else {
                    PermissionAction::Write
                };
                let op = format!("{}.{}", need.reagent, need.action);
                match self.authorize_reagent(Some(ctx), &op, action) {
                    RbacDecision::Allow { .. } => Ok(()),
                    RbacDecision::Deny { reason } => Err(deny(reason)),
                }
            }
            OpCheck::PactGrants {
                name,
                standing,
                agreer,
            } => {
                let norm = normalize_grant(need);
                if !standing.iter().any(|g| g.covers(&norm)) {
                    return Err(deny(format!(
                        "pact `{name}` lacks standing grant for `{}.{}`",
                        need.reagent, need.action
                    )));
                }
                self.check_op_grant(agreer, ritual, need, effect)
            }
        }
    }

    /// Authorize a reagent operation on `step_ritual` against the run's own
    /// `grants`, checking `principal` and (when `Some`) `on_behalf`.
    ///
    /// Shared by `exec.rs::guard_reagent_rbac` and `petitions.rs::apply_held_write`.
    /// Per-operation invariants (principal liveness, live org charter chain,
    /// RBAC actor context, callee pact terms / pinned call tree / standing
    /// grants) are hoisted once per principal instead of recomputed per grant.
    /// In Active org mode, charter coverage is checked against the run's own
    /// `grants` for `step_ritual` (no standing-grant lookup on latest version).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn authorize_op_grants<'p>(
        &self,
        principal: &'p PrincipalId,
        on_behalf: Option<&'p PrincipalId>,
        step_ritual: &str,
        op: &str,
        reagent: &str,
        op_action: &str,
        effect: &str,
        grants: &[Grant],
        audit: &OpAuditCtx<'_>,
    ) -> Result<Vec<Grant>, (&'p PrincipalId, String)> {
        let record_denial = |denied: &'p PrincipalId, reason: String| -> (&'p PrincipalId, String) {
            let actor = denied.to_string();
            let audit_action = match self.org_mode() {
                Ok(OrgMode::Active) | Err(_) => "org.denied",
                Ok(OrgMode::Off | OrgMode::Initialized) => "rbac.reagent_denied",
            };
            let mut detail = serde_json::json!({
                "summon": audit.summon,
                "ritual": audit.ritual,
                "step": audit.step,
                "effect": effect,
                "reason": reason,
            });
            if let Some(pid) = audit.petition {
                detail["petition"] = serde_json::json!(pid);
            }
            if audit.emit_event {
                let event_text = format!("{}: {op} denied by RBAC ({reason})", audit.step);
                self.record_audit_and_event(
                    audit.summon,
                    &actor,
                    audit_action,
                    op,
                    "denied",
                    detail,
                    "rbac.denied",
                    &event_text,
                    serde_json::json!({
                        "step": audit.step,
                        "operation": op,
                        "actor": actor,
                        "reason": reason,
                    }),
                );
            } else {
                self.record_audit_as(&actor, audit_action, op, "denied", detail);
            }
            (denied, reason)
        };

        let _op_cache = OpCheckCacheGuard::enter();

        if effect == "pure" {
            let need = crate::reagent::need(reagent, op_action, &[], &[]);
            let act = Act::Op {
                ritual: step_ritual,
                need: &need,
                effect,
            };
            if let Err((denied, err)) = self.authorize_run_act(principal, on_behalf, &act) {
                return Err(record_denial(denied, err.message));
            }
            return Ok(grants.to_vec());
        }

        let check_both = |need: &Grant, eff: &str| -> Result<(), (&'p PrincipalId, String)> {
            let act = Act::Op {
                ritual: step_ritual,
                need,
                effect: eff,
            };
            self.authorize_run_act(principal, on_behalf, &act)
                .map_err(|(denied, err)| (denied, err.message))
        };

        let matching: Vec<&Grant> = grants
            .iter()
            .filter(|g| g.reagent == reagent && g.action == op_action)
            .collect();
        if !matching.is_empty() {
            let mut any_ok = false;
            let mut last_denied = None;
            for g in matching {
                match check_both(g, effect) {
                    Ok(()) => any_ok = true,
                    Err(e) => last_denied = Some(e),
                }
            }
            if !any_ok {
                let (denied, reason) = last_denied.unwrap();
                return Err(record_denial(denied, reason));
            }
        } else {
            let need = crate::reagent::need(reagent, op_action, &[], &[]);
            if let Err((denied, reason)) = check_both(&need, effect) {
                return Err(record_denial(denied, reason));
            }
        }

        let allowed: Vec<Grant> = grants
            .iter()
            .filter(|g| {
                let g_effect = crate::reagent::tool_meta(Some(&self.cfg), &g.reagent, &g.action)
                    .map(|t| t.effect)
                    .unwrap_or("write");
                check_both(g, g_effect).is_ok()
            })
            .cloned()
            .collect();
        Ok(allowed)
    }
    /// Single `Act::GrantStored` decision implementation used by
    /// `Core::authorize` for operations on already-stored grant rows
    /// (`grant_confirm`, `grant_list`, `revoke`, `ritual_remove`).
    /// When a `StoredGrantCacheGuard` is active, reuses the hoisted
    /// `StoredGrantCheck` (liveness, org mode, live org charter chain) so
    /// `grant_list` does not perform O(rows) DB lookups, while intentionally
    /// skipping grant-creation floor-lowering checks (`atom_lowers_or_opens`).
    fn authorize_grant_stored(
        &self,
        who: &PrincipalId,
        ritual: &str,
        atoms: &[Grant],
    ) -> Result<(), RpcErr> {
        let cached: Option<Result<Rc<StoredGrantCheck>, RpcErr>> = STORED_GRANT_CACHE.with(|c| {
            c.borrow()
                .as_ref()
                .and_then(|map| map.get(who).cloned())
        });
        let check = match cached {
            Some(res) => res?,
            None => {
                let computed = self.prepare_stored_grant_check(who).map(Rc::new);
                STORED_GRANT_CACHE.with(|c| {
                    if let Some(map) = c.borrow_mut().as_mut() {
                        map.insert(who.clone(), computed.clone());
                    }
                });
                computed?
            }
        };
        match check.as_ref() {
            StoredGrantCheck::AllowAll => Ok(()),
            StoredGrantCheck::OrgChain(chain) => {
                Self::org_scope_allows(chain, OrgPerm::Ritual(ritual)).map_err(deny)?;
                for atom in atoms {
                    let norm = normalize_grant(atom);
                    Self::org_scope_allows(
                        chain,
                        OrgPerm::Grant {
                            ritual,
                            need: &norm,
                        },
                    )
                    .map_err(deny)?;
                }
                Ok(())
            }
        }
    }

    fn prepare_stored_grant_check(
        &self,
        who: &PrincipalId,
    ) -> Result<StoredGrantCheck, RpcErr> {
        match who {
            PrincipalId::Owner => Ok(StoredGrantCheck::AllowAll),
            PrincipalId::Agent => Err(deny("unsigned agent may not manage grants")),
            PrincipalId::Familiar(name) => {
                if self.familiar_allowed_by_name(name).is_none() {
                    return Err(deny(format!("familiar `{name}` is not active")));
                }
                Err(deny(format!("familiar `{name}` may not manage grants")))
            }
            PrincipalId::Pact(name) => Err(deny(format!(
                "pact `{name}` is not authorized for this act"
            ))),
            PrincipalId::Operator(name) => {
                if self.operator_role_by_name(name).is_none() {
                    return Err(deny(format!("operator `{name}` is not active")));
                }
                if self.org_active()? {
                    let principal = format!("operator:{name}");
                    let chain = {
                        let db = self.db.lock().unwrap();
                        Self::org_chain_live_in(&db, &principal).map_err(deny)?
                    };
                    Ok(StoredGrantCheck::OrgChain(chain))
                } else {
                    Ok(StoredGrantCheck::AllowAll)
                }
            }
        }
    }

    /// Authorize `who` to run `def` and every child ritual in its call tree.
    pub(crate) fn authorize_run_tree(
        &self,
        who: &PrincipalId,
        def: &crate::ritual::Ritual,
    ) -> Result<(), RpcErr> {
        self.authorize(who, &Act::Run { ritual: &def.ritual })?;
        for child in self.call_tree(def) {
            self.authorize(who, &Act::Run { ritual: &child })?;
        }
        Ok(())
    }
}

pub(super) enum StoredGrantCheck {
    AllowAll,
    OrgChain(Vec<crate::charter::Charter>),
}


pub(super) enum OpCheck {
    AllowAll,
    OrgChain(Vec<crate::charter::Charter>),
    Rbac(super::super::rbac::ActorContext),
    PactGrants {
        name: String,
        standing: Vec<Grant>,
        agreer: Box<OpCheck>,
    },
}
