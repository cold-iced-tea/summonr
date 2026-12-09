//! Single authorization gate (`Core::authorize`) backed solely by the unified
//! `principals` store and effective-scope algebra.

use super::store::EffectivePrincipal;
use super::*;
use crate::core::audit;
use crate::core::org::OrgMode;
use crate::core::Core;
use crate::ritual::{Grant, Step};
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;

impl Core {
    /// Single authorization gate for every principal and every act, reading
    /// solely from `principals` effective scopes (plus callee pact terms for
    /// `PrincipalId::Pact`).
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
        if let Act::See { subject, petition } = act {
            return self.authorize_see(who, subject, *petition);
        }
        match who {
            PrincipalId::Owner => Ok(()),
            PrincipalId::Agent => self.authorize_agent(act),
            PrincipalId::Familiar(name) => self.authorize_familiar(name, act),
            PrincipalId::Operator(name) => self.authorize_operator(name, act),
            PrincipalId::Pact(name) => self.authorize_pact(name, act),
        }
    }

    /// Single RPC gate shared by `Core::dispatch` and `dispatch_as` arms that
    /// bypass `Core::dispatch`. Records `org.denied` / `rbac.denied` on denial.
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
                let tpl = self.operator_template_by_name(name);
                let actor = match tpl.as_deref() {
                    Some(t) => format!("operator:{name}({t})"),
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
                    let detail = match tpl {
                        Some(t) => serde_json::json!({"template": t, "reason": err.message}),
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

    /// Whether granting effective `atom` on `ritual` would lower an approval
    /// floor or open write targets relative to existing stored grants.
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
        Ok(super::super::grants::atom_lowers_or_opens_prior(
            &self.cfg, atom, eff_prior,
        ))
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

    fn check_effective_op(
        eff: &EffectivePrincipal,
        ritual: &str,
        need: &Grant,
        effect: &str,
    ) -> Result<(), RpcErr> {
        if effect == "pure" {
            return Ok(());
        }
        if !eff.local_scope.allows_op_effect(effect) {
            return Err(deny(format!(
                "`{}` is not authorized for `{effect}` reagent operations (`{}.{}`)",
                eff.row.id, need.reagent, need.action
            )));
        }
        if ritual != "*" && !eff.scope.allows_ritual(ritual) {
            return Err(deny(format!(
                "outside your scope: limited by {}",
                eff.limiting_for_ritual(ritual)
            )));
        }
        let norm = normalize_grant(need);
        if ritual == "*" {
            if eff.scope.allows_grant("*", &norm)
                || eff.scope.grants.iter().any(|g| {
                    g.ritual == "*"
                        && crate::scope::pattern_covers(&g.reagent, &norm.reagent)
                        && crate::scope::pattern_covers(&g.action, &norm.action)
                })
            {
                Ok(())
            } else {
                Err(deny(format!(
                    "outside your scope: limited by {}",
                    eff.limiting_for_grant("*", &norm)
                )))
            }
        } else if eff.scope.allows_grant(ritual, &norm) {
            Ok(())
        } else {
            Err(deny(format!(
                "outside your scope: limited by {}",
                eff.limiting_for_grant(ritual, &norm)
            )))
        }
    }

    fn check_effective_model(
        eff: &EffectivePrincipal,
        ritual: &str,
        model: &str,
    ) -> Result<(), RpcErr> {
        if !eff.local_scope.allows_model() {
            return Err(deny(format!(
                "`{}` is not authorized for model calls (`model.{model}`)",
                eff.row.id
            )));
        }
        let ritual_opt = (!ritual.is_empty() && ritual != "*").then_some(ritual);
        if let Some(r) = ritual_opt {
            if !eff.scope.allows_ritual(r) {
                return Err(deny(format!(
                    "`{}` is not authorized for ritual `{r}`",
                    eff.row.id
                )));
            }
        }
        for action in ["call", model] {
            let need = crate::reagent::need("model", action, &[], &[]);
            let allowed = match ritual_opt {
                Some(r) => eff.scope.allows_grant(r, &need),
                None => {
                    if eff.is_chartered {
                        eff.scope.allows_session_model(&need)
                    } else {
                        eff.scope.allows_grant("*", &need)
                            || eff.scope.grants.iter().any(|g| {
                                g.ritual == "*"
                                    && crate::scope::pattern_covers(&g.reagent, &need.reagent)
                                    && crate::scope::pattern_covers(&g.action, &need.action)
                            })
                    }
                }
            };
            if !allowed {
                return Err(deny(format!(
                    "outside your scope: `{}` lacks model authority for `{model}`",
                    eff.row.id
                )));
            }
        }
        Ok(())
    }

    fn authorize_agent(&self, act: &Act<'_>) -> Result<(), RpcErr> {
        let eff = self.effective_principal(&PrincipalId::Agent)?;
        match act {
            Act::Rpc { method } => {
                if eff.scope.allows_rpc(method) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "`{method}` is not allowed for an unsigned agent"
                    )))
                }
            }
            Act::Run { ritual } => {
                if eff.scope.allows_ritual(ritual) {
                    Ok(())
                } else {
                    Err(deny(format!("unsigned agent may not run `{ritual}`")))
                }
            }
            Act::Op {
                ritual,
                need,
                effect,
            } => Self::check_effective_op(&eff, ritual, need, effect),
            Act::Model { ritual, model } => Self::check_effective_model(&eff, ritual, model),
            Act::Attune { provider } => {
                if eff.local_scope.allows_provider(provider) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "unsigned agent may not attune provider `{provider}`"
                    )))
                }
            }
            Act::ReadPath { .. } => Err(deny("unsigned agent may not read host paths")),
            Act::WritePath { .. } => Err(deny("unsigned agent may not write host paths")),
            Act::Pact { .. } => Err(deny("unsigned agent may not use pacts")),
            Act::Save { .. } => Err(deny("unsigned agent may not save rituals")),
            Act::Grant { .. } | Act::GrantStored { .. } => {
                Err(deny("unsigned agent may not manage grants"))
            }
            Act::See { .. } => unreachable!("Act::See is handled in Core::authorize"),
        }
    }

    fn authorize_familiar(&self, name: &str, act: &Act<'_>) -> Result<(), RpcErr> {
        let who = PrincipalId::Familiar(name.to_string());
        if matches!(act, Act::Rpc { method: "ping" }) {
            return if self.principal_is_live(&who) {
                Ok(())
            } else {
                Err(deny(format!("familiar `{name}` is not active")))
            };
        }
        let eff = self.effective_principal(&who)?;
        match act {
            Act::Rpc { method } => {
                let on_surface =
                    *method == "ping" || super::super::signed::SIGNED_METHODS.contains(method);
                if !on_surface {
                    return Err(deny(format!(
                        "`{method}` belongs to the owner of this core"
                    )));
                }
                // Chartered familiars may leave `scope.rpc` empty in their
                // signed charter (inheriting the familiar channel surface);
                // non-chartered familiars store explicit `FAMILIAR_RPC_METHODS`
                // in `scope.rpc` so `scope set` can narrow them.
                if !eff.is_chartered && !eff.scope.allows_rpc(method) {
                    return Err(deny(format!(
                        "familiar `{name}` is not authorized for `{method}`"
                    )));
                }
                Ok(())
            }
            Act::Run { ritual } | Act::Save { ritual } => {
                if eff.scope.allows_ritual(ritual) {
                    Ok(())
                } else if eff.org_active {
                    Err(deny(format!(
                        "ritual `{ritual}` is outside your scope: limited by {}",
                        eff.limiting_for_ritual(ritual)
                    )))
                } else {
                    Err(deny(format!(
                        "familiar `{name}` is not allowed ritual `{ritual}`"
                    )))
                }
            }
            Act::Pact { name: pact_name } => {
                if eff.local_scope.allows_pact(pact_name) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "familiar `{name}` is not allowed pact `{pact_name}`"
                    )))
                }
            }
            Act::Attune { provider } => {
                if eff.local_scope.allows_provider(provider) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "familiar `{name}` may not attune provider `{provider}`"
                    )))
                }
            }
            Act::Op {
                ritual,
                need,
                effect,
            } => Self::check_effective_op(&eff, ritual, need, effect),
            Act::Model { ritual, model } => Self::check_effective_model(&eff, ritual, model),
            Act::Grant { .. } | Act::GrantStored { .. } => {
                Err(deny(format!("familiar `{name}` may not manage grants")))
            }
            Act::See { .. } => unreachable!("Act::See is handled in Core::authorize"),
            Act::ReadPath { path } => {
                if eff.local_scope.allows_path(&path.to_string_lossy()) {
                    Ok(())
                } else {
                    Err(deny(format!("familiar `{name}` may not read host paths")))
                }
            }
            Act::WritePath { path, .. } => {
                if eff.local_scope.allows_path(&path.to_string_lossy()) {
                    Ok(())
                } else {
                    Err(deny(format!("familiar `{name}` may not write host paths")))
                }
            }
        }
    }

    fn authorize_operator(&self, name: &str, act: &Act<'_>) -> Result<(), RpcErr> {
        let who = PrincipalId::Operator(name.to_string());
        let eff = self.effective_principal(&who)?;
        let tpl_label = eff.row.template.as_deref().unwrap_or("custom");
        match act {
            Act::ReadPath { path } => {
                if eff.local_scope.allows_path(&path.to_string_lossy()) {
                    Ok(())
                } else {
                    Err(deny(format!("operator `{name}` may not read host paths")))
                }
            }
            Act::WritePath { method, path } => {
                let is_wildcard_admin = eff
                    .scope
                    .rpc
                    .iter()
                    .any(|p| crate::scope::pattern_covers(p, "*"));
                let is_non_org_sec_audit = !eff.org_active
                    && *method == "audit_export"
                    && eff.row.template.as_deref() == Some("security_admin");
                if is_wildcard_admin
                    || is_non_org_sec_audit
                    || eff.local_scope.allows_path(&path.to_string_lossy())
                {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "operator `{name}` ({tpl_label}) may not write `{method}` output to host paths"
                    )))
                }
            }
            Act::Rpc { method } => {
                if !eff.org_active && *method == "grant_confirm" {
                    return Err(deny(
                        "confirming ritual grants belongs to the owner of this core",
                    ));
                }
                if !eff.org_active
                    && matches!(
                        *method,
                        "proposal_list" | "proposal_show" | "proposal_accept" | "proposal_reject"
                    )
                {
                    return Err(deny(format!(
                        "`{method}` belongs to the owner of this core"
                    )));
                }
                if eff.scope.allows_rpc(method) {
                    Ok(())
                } else if eff.org_active {
                    Err(deny(format!(
                        "outside your scope: limited by {}",
                        eff.limiting_for_rpc(method)
                    )))
                } else {
                    Err(deny(format!(
                        "operator `{name}` ({tpl_label}) is not authorized for `{method}`"
                    )))
                }
            }
            Act::Run { ritual } => {
                if !(eff.org_active
                    || eff.scope.allows_rpc("invoke")
                    || eff.scope.allows_rpc("rehearse"))
                {
                    return Err(deny(format!(
                        "operator `{name}` ({tpl_label}) is not authorized to run `{ritual}`"
                    )));
                }
                if eff.scope.allows_ritual(ritual) {
                    Ok(())
                } else {
                    Err(deny(format!("ritual `{ritual}` is outside your scope")))
                }
            }
            Act::Save { ritual } => {
                let rpc_ok = if eff.org_active {
                    eff.scope.allows_rpc("inscribe")
                } else {
                    eff.scope.allows_rpc("inscribe")
                        || eff.scope.allows_rpc("reliquary_inscribe")
                        || eff.scope.allows_rpc("reliquary_import")
                        || eff.scope.allows_rpc("session_inscribe")
                };
                if !rpc_ok {
                    return Err(deny(format!(
                        "operator `{name}` ({tpl_label}) is not authorized to save `{ritual}`"
                    )));
                }
                if eff.scope.allows_ritual(ritual) {
                    Ok(())
                } else {
                    Err(deny(format!("ritual `{ritual}` is outside your scope")))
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
                if !eff.scope.allows_ritual(ritual) {
                    return Err(deny(format!("ritual `{ritual}` is outside your scope")));
                }
                for atom in *atoms {
                    let norm = normalize_grant(atom);
                    if !eff.scope.allows_grant(ritual, &norm) {
                        return Err(deny(format!(
                            "outside your scope: operator `{name}` lacks grant authority for `{}.{}` on `{ritual}`",
                            atom.reagent, atom.action
                        )));
                    }
                }
                Ok(())
            }
            Act::GrantStored { ritual, atoms } => {
                if !eff.scope.allows_ritual(ritual) {
                    return Err(deny(format!("ritual `{ritual}` is outside your scope")));
                }
                for atom in *atoms {
                    let norm = normalize_grant(atom);
                    if !eff.scope.allows_grant(ritual, &norm) {
                        return Err(deny(format!(
                            "outside your scope: operator `{name}` lacks grant authority for `{}.{}` on `{ritual}`",
                            atom.reagent, atom.action
                        )));
                    }
                }
                Ok(())
            }
            Act::Op {
                ritual,
                need,
                effect,
            } => Self::check_effective_op(&eff, ritual, need, effect),
            Act::Model { ritual, model } => Self::check_effective_model(&eff, ritual, model),
            Act::Pact { name: pact_name } => {
                if eff.scope.allows_rpc("pact_call") && eff.local_scope.allows_pact(pact_name) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "operator `{name}` ({tpl_label}) is not authorized for pact `{pact_name}`"
                    )))
                }
            }
            Act::Attune { provider } => {
                if eff.scope.allows_rpc("attune.probe")
                    && eff.local_scope.allows_provider(provider)
                {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "operator `{name}` ({tpl_label}) may not attune provider `{provider}`"
                    )))
                }
            }
            Act::See { .. } => unreachable!("Act::See is handled in Core::authorize"),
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
    /// `state == "agreed"` (or `"superseded"` when `allow_superseded` is true),
    /// valid `agreed_by` principal (never `Pact(_)`), unexpired, and key-based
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
            let expected = self.other_key(&terms).map_err(|e| {
                deny(format!("pact `{name}` counterparty key invalid: {}", e.message))
            })?;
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
                    return Err(deny(format!(
                        "pact `{name}` is {state}, not offered or agreed"
                    )));
                }
                if crate::pact::expires_ms(&terms.expires)
                    .map_or(true, |e| super::super::now_ms() > e)
                {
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
            Act::Op {
                ritual,
                need,
                effect,
            } => {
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
                self.authorize(
                    &agreer,
                    &Act::Op {
                        ritual,
                        need,
                        effect,
                    },
                )?;
                if *effect == "pure" {
                    return Ok(());
                }
                if terms.ceilings.per_call.tool_calls == Some(0)
                    || terms.ceilings.total.tool_calls == Some(0)
                {
                    return Err(deny(format!("pact `{name}` does not allow tool calls")));
                }
                let standing = self
                    .grants_for(&terms.ritual.name, &terms.ritual.hash)
                    .map_err(|e| deny(e.message))?;
                let norm = normalize_grant(need);
                if !standing.iter().any(|g| g.covers(&norm)) {
                    return Err(deny(format!(
                        "pact `{name}` lacks standing grant for `{}.{}`",
                        need.reagent, need.action
                    )));
                }
                Ok(())
            }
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
            Act::See { .. } => unreachable!("Act::See is handled in Core::authorize"),
            Act::Save { .. }
            | Act::Grant { .. }
            | Act::GrantStored { .. }
            | Act::Pact { .. }
            | Act::Attune { .. }
            | Act::ReadPath { .. }
            | Act::WritePath { .. } => Err(deny(format!(
                "pact `{name}` is not authorized for this act"
            ))),
        }
    }

    /// Authorize a reagent operation on `step_ritual` against the run's own
    /// `grants`, checking `principal` and (when `Some`) `on_behalf`.
    ///
    /// Shared by `exec.rs::guard_reagent_rbac` and `petitions.rs::apply_held_write`.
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
                let event_text = format!("{}: {op} denied by authority ({reason})", audit.step);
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
