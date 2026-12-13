//! Canonical principal identifiers, chain-walk effective scope resolution,
//! and pure authorization/visibility decision algebra.
//!
//! Pure code with no I/O, no SQLite, and no process/OS state.

use crate::scope::{pattern_covers, LocalScope, Scope, FAMILIAR_RPC_METHODS};
use std::collections::HashSet;
use std::fmt;
use std::path::Path;
use summonr_ritual::ritual::{has_directory_roots, normalize_grant_path, Floor, Grant};

/// Canonical identity of an actor acting on the core.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PrincipalId {
    Owner,
    Agent,
    Operator(String),
    Familiar(String),
    Pact(String),
}

impl PrincipalId {
    /// Parse a canonical principal string (`owner`, `agent`, `operator:NAME`,
    /// `familiar:NAME`, or `pact:NAME`). Returns `None` for non-canonical or
    /// empty-name strings such as `local:uid=1000:pid=5` or `familiar:`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "owner" => Some(Self::Owner),
            "agent" => Some(Self::Agent),
            _ => {
                if let Some(name) = s.strip_prefix("operator:") {
                    (!name.is_empty()).then(|| Self::Operator(name.to_string()))
                } else if let Some(name) = s.strip_prefix("familiar:") {
                    (!name.is_empty()).then(|| Self::Familiar(name.to_string()))
                } else if let Some(name) = s.strip_prefix("pact:") {
                    (!name.is_empty()).then(|| Self::Pact(name.to_string()))
                } else {
                    None
                }
            }
        }
    }
}

impl fmt::Display for PrincipalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owner => f.write_str("owner"),
            Self::Agent => f.write_str("agent"),
            Self::Operator(name) => write!(f, "operator:{name}"),
            Self::Familiar(name) => write!(f, "familiar:{name}"),
            Self::Pact(name) => write!(f, "pact:{name}"),
        }
    }
}

/// Pure authority decision error (mapped to `RpcErr` exit 4 / exit 3 by the core).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthErr {
    Denied(String),
    NotFound(String),
}

impl AuthErr {
    pub fn denied(msg: impl Into<String>) -> Self {
        Self::Denied(msg.into())
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::NotFound(msg.into())
    }
}

impl fmt::Display for AuthErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied(msg) | Self::NotFound(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for AuthErr {}

/// Stored principal row mirrored from the core's `principals` table.
#[derive(Clone, Debug)]
pub struct PrincipalRow {
    pub id: String,
    pub kind: String,
    pub parent: Option<String>,
    pub key: Option<String>,
    pub key_id: Option<String>,
    pub scope: Scope,
    pub local_scope: LocalScope,
    pub template: Option<String>,
    pub charter_name: Option<String>,
    pub custody: Option<String>,
    pub created: i64,
    pub expires: Option<i64>,
    pub revoked: Option<i64>,
}

/// Resolved effective authority for a live principal after walking its chain
/// to `owner` and meeting `scope` and `local_scope` at every hop.
#[derive(Clone, Debug)]
pub struct EffectivePrincipal {
    pub row: PrincipalRow,
    pub scope: Scope,
    pub local_scope: LocalScope,
    /// Self-first chain of `(short_name, scope)` up to (excluding) `owner` so
    /// scope denials can name the exact limiting ancestor.
    pub chain: Vec<(String, Scope)>,
    /// Earliest non-null `expires` along the chain (cache validity upper bound).
    pub earliest_expires: Option<i64>,
    /// True if this principal itself is backed by a signed org charter.
    pub is_chartered: bool,
    /// True if org mode was `Active` when this entry was computed.
    pub org_active: bool,
}

impl EffectivePrincipal {
    pub fn limiting_for_rpc(&self, method: &str) -> &str {
        self.chain
            .iter()
            .find(|(_, s)| !s.allows_rpc(method))
            .map(|(n, _)| n.as_str())
            .unwrap_or_else(|| short_principal_name(&self.row.id))
    }

    pub fn limiting_for_ritual(&self, ritual: &str) -> &str {
        self.chain
            .iter()
            .find(|(_, s)| !s.allows_ritual(ritual))
            .map(|(n, _)| n.as_str())
            .unwrap_or_else(|| short_principal_name(&self.row.id))
    }

    pub fn limiting_for_grant(&self, ritual: &str, need: &Grant) -> &str {
        self.chain
            .iter()
            .find(|(_, s)| !s.allows_grant(ritual, need))
            .map(|(n, _)| n.as_str())
            .unwrap_or_else(|| short_principal_name(&self.row.id))
    }
}

/// Every authorization-checked action the core can perform on behalf of a principal.
#[derive(Clone, Copy, Debug)]
pub enum Act<'a> {
    Rpc { method: &'a str },
    Run { ritual: &'a str },
    Save { ritual: &'a str },
    Grant { ritual: &'a str, atoms: &'a [Grant] },
    /// Operations on already-stored grant rows (`grant_confirm`, `grant_list`,
    /// `revoke`, `ritual_remove`): decided inside `Core::authorize` without
    /// grant-creation floor-lowering semantics (`floor_lowered_or_opened`).
    GrantStored { ritual: &'a str, atoms: &'a [Grant] },
    Op { ritual: &'a str, need: &'a Grant, effect: &'a str },
    Model { ritual: &'a str, model: &'a str },
    Pact { name: &'a str },
    Attune { provider: &'a str },
    ReadPath { path: &'a Path },
    /// Core writes an export directly to a host filesystem path (`audit_export`,
    /// `dataset_export`, `reliquary_export`, `pact_export`).
    WritePath { method: &'a str, path: &'a Path },
    /// Whether `who` may see a row belonging to `subject` (summon, epitaph,
    /// fence, audit entry, or petition). When `petition` is true, principals
    /// with `petition_decide` in scope also see petitions they may decide.
    See { subject: &'a PrincipalId, petition: bool },
}

/// Prepared visibility classification for a principal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisibilityCheck {
    SeeAll,
    Subset {
        principals: HashSet<PrincipalId>,
        all_petitions: bool,
    },
}

/// Strip the kind prefix (`operator:`, `familiar:`, `pact:`) for concise denial
/// attribution.
pub fn short_principal_name(id: &str) -> &str {
    id.strip_prefix("operator:")
        .or_else(|| id.strip_prefix("familiar:"))
        .or_else(|| id.strip_prefix("pact:"))
        .unwrap_or(id)
}

/// Normalize an audit actor string such as `operator:alice(agent_runner)`
/// into its canonical actor id `operator:alice`.
pub fn normalize_actor_id(raw: &str) -> String {
    if raw.starts_with("operator:") {
        if let Some(idx) = raw.find('(') {
            return raw[..idx].to_string();
        }
    }
    raw.to_string()
}

/// Canonical inactive-principal denial message.
pub fn inactive_msg(who: &PrincipalId) -> String {
    match who {
        PrincipalId::Owner => "owner is not active".into(),
        PrincipalId::Agent => "agent is not active".into(),
        PrincipalId::Operator(n) => format!("operator `{n}` is not active"),
        PrincipalId::Familiar(n) => format!("familiar `{n}` is not active"),
        PrincipalId::Pact(n) => format!("callee pact `{n}` is not active"),
    }
}

/// Normalize path-valued scope keys (`root`, `under`) on directory-rooted
/// reagents (`file`, `sight`) before coverage comparison (hunt #8).
pub fn normalize_grant(need: &Grant) -> Grant {
    let mut norm = need.clone();
    if has_directory_roots(&norm.reagent) {
        for map in [&mut norm.on, &mut norm.into] {
            for key in ["root", "under"] {
                if let Some(val) = map.get_mut(key) {
                    *val = normalize_grant_path(val);
                }
            }
        }
    }
    norm
}

/// Effective prior `(strictest_floor, all_open_targets)` across same-scope
/// stored grant rows for a ritual.
pub fn effective_prior_for(same_scope_rows: &[&Grant]) -> Option<(Floor, bool)> {
    if same_scope_rows.is_empty() {
        return None;
    }
    let max_hold = same_scope_rows
        .iter()
        .map(|r| r.hold)
        .max()
        .unwrap_or(Floor::Never);
    let all_open = same_scope_rows.iter().all(|r| r.open_targets);
    Some((max_hold, all_open))
}

/// Single shared rule for whether granting `atom` lowers an approval floor or
/// opens write targets relative to `eff_prior`.
pub fn floor_lowered_or_opened(
    is_write: bool,
    atom: &Grant,
    eff_prior: Option<(Floor, bool)>,
) -> bool {
    let lowers_floor = match eff_prior {
        Some((eff_hold, _)) => eff_hold > atom.hold,
        None => is_write && atom.hold < Floor::Always,
    };
    let opens_targets = atom.open_targets && !eff_prior.is_some_and(|(_, eff_open)| eff_open);
    lowers_floor || opens_targets
}

/// Pure ancestor-chain walk to `owner`, verifying cycle-freedom, liveness,
/// expiry, and org charter status at every hop and meeting `scope` and
/// `local_scope`.
pub fn resolve_effective_principal(
    who: &PrincipalId,
    now_ms: i64,
    org_active: bool,
    lookup: &mut dyn FnMut(&str) -> Result<Option<PrincipalRow>, AuthErr>,
) -> Result<EffectivePrincipal, AuthErr> {
    let target_id = who.to_string();
    let Some(self_row) = lookup(&target_id)? else {
        return Err(AuthErr::denied(inactive_msg(who)));
    };
    let mut cur = self_row.clone();
    let mut eff_scope = Scope::all();
    let mut eff_local = LocalScope::all();
    let mut chain: Vec<(String, Scope)> = Vec::new();
    let mut earliest_expires: Option<i64> = None;
    let mut seen: HashSet<String> = HashSet::new();

    for hop in 0..64 {
        if !seen.insert(cur.id.clone()) {
            return Err(AuthErr::denied(format!(
                "cycle detected in principal chain at `{}`",
                cur.id
            )));
        }
        if cur.revoked.is_some() {
            if hop == 0 {
                return Err(AuthErr::denied(inactive_msg(who)));
            }
            return Err(AuthErr::denied(format!(
                "outside your scope: limited by {}",
                short_principal_name(&cur.id)
            )));
        }
        if let Some(exp) = cur.expires {
            if exp <= now_ms {
                if hop == 0 {
                    return Err(AuthErr::denied(format!(
                        "{} has expired (limited by {})",
                        inactive_msg(who),
                        short_principal_name(&cur.id)
                    )));
                }
                return Err(AuthErr::denied(format!(
                    "outside your scope: limited by {} (charter expired)",
                    short_principal_name(&cur.id)
                )));
            }
            earliest_expires = Some(match earliest_expires {
                Some(prev) => prev.min(exp),
                None => exp,
            });
        }
        if org_active
            && matches!(cur.kind.as_str(), "operator" | "familiar")
            && cur.charter_name.is_none()
        {
            return Err(AuthErr::denied(format!(
                "outside your scope: limited by {} (not chartered)",
                short_principal_name(&cur.id)
            )));
        }
        eff_scope = eff_scope.meet(&cur.scope);
        eff_local = eff_local.meet(&cur.local_scope);
        if cur.id != "owner" {
            chain.push((short_principal_name(&cur.id).to_string(), cur.scope.clone()));
        }

        if cur.id == "owner" {
            let is_chartered = self_row.charter_name.is_some();
            return Ok(EffectivePrincipal {
                row: self_row,
                scope: eff_scope,
                local_scope: eff_local,
                chain,
                earliest_expires,
                is_chartered,
                org_active,
            });
        }
        let Some(ref parent_id) = cur.parent else {
            return Err(AuthErr::denied(format!(
                "outside your scope: `{}` has no parent principal",
                cur.id
            )));
        };
        let Some(parent_row) = lookup(parent_id)? else {
            return Err(AuthErr::denied(format!(
                "outside your scope: limited by {}",
                short_principal_name(parent_id)
            )));
        };
        cur = parent_row;
    }
    Err(AuthErr::denied("principal chain exceeded maximum depth"))
}

/// Pure reagent operation check against an `EffectivePrincipal`.
pub fn op_allowed(
    eff: &EffectivePrincipal,
    ritual: &str,
    need: &Grant,
    effect: &str,
) -> Result<(), AuthErr> {
    if effect == "pure" {
        return Ok(());
    }
    if !eff.local_scope.allows_op_effect(effect) {
        return Err(AuthErr::denied(format!(
            "`{}` is not authorized for `{effect}` reagent operations (`{}.{}`)",
            eff.row.id, need.reagent, need.action
        )));
    }
    if ritual != "*" && !eff.scope.allows_ritual(ritual) {
        return Err(AuthErr::denied(format!(
            "outside your scope: limited by {}",
            eff.limiting_for_ritual(ritual)
        )));
    }
    let norm = normalize_grant(need);
    if ritual == "*" {
        if eff.scope.allows_grant("*", &norm)
            || eff.scope.grants.iter().any(|g| {
                g.ritual == "*"
                    && pattern_covers(&g.reagent, &norm.reagent)
                    && pattern_covers(&g.action, &norm.action)
            })
        {
            Ok(())
        } else {
            Err(AuthErr::denied(format!(
                "outside your scope: limited by {}",
                eff.limiting_for_grant("*", &norm)
            )))
        }
    } else if eff.scope.allows_grant(ritual, &norm) {
        Ok(())
    } else {
        Err(AuthErr::denied(format!(
            "outside your scope: limited by {}",
            eff.limiting_for_grant(ritual, &norm)
        )))
    }
}

/// Pure model call check against an `EffectivePrincipal`.
pub fn model_allowed(
    eff: &EffectivePrincipal,
    ritual: &str,
    model: &str,
) -> Result<(), AuthErr> {
    if !eff.local_scope.allows_model() {
        return Err(AuthErr::denied(format!(
            "`{}` is not authorized for model calls (`model.{model}`)",
            eff.row.id
        )));
    }
    let ritual_opt = (!ritual.is_empty() && ritual != "*").then_some(ritual);
    if let Some(r) = ritual_opt {
        if !eff.scope.allows_ritual(r) {
            return Err(AuthErr::denied(format!(
                "`{}` is not authorized for ritual `{r}`",
                eff.row.id
            )));
        }
    }
    for action in ["call", model] {
        let need = Grant {
            reagent: "model".into(),
            action: action.into(),
            ..Default::default()
        };
        let permitted = match ritual_opt {
            Some(r) => eff.scope.allows_grant(r, &need),
            None => {
                if eff.is_chartered {
                    eff.scope.allows_session_model(&need)
                } else {
                    eff.scope.allows_grant("*", &need)
                        || eff.scope.grants.iter().any(|g| {
                            g.ritual == "*"
                                && pattern_covers(&g.reagent, &need.reagent)
                                && pattern_covers(&g.action, &need.action)
                        })
                }
            }
        };
        if !permitted {
            return Err(AuthErr::denied(format!(
                "outside your scope: `{}` lacks model authority for `{model}`",
                eff.row.id
            )));
        }
    }
    Ok(())
}

/// Pure check that `eff` covers `ritual` and every normalized grant atom in `atoms`.
pub fn grant_atoms_covered(
    eff: &EffectivePrincipal,
    operator_name: &str,
    ritual: &str,
    atoms: &[Grant],
) -> Result<(), AuthErr> {
    if !eff.scope.allows_ritual(ritual) {
        return Err(AuthErr::denied(format!(
            "ritual `{ritual}` is outside your scope"
        )));
    }
    for atom in atoms {
        let norm = normalize_grant(atom);
        if !eff.scope.allows_grant(ritual, &norm) {
            return Err(AuthErr::denied(format!(
                "outside your scope: operator `{operator_name}` lacks grant authority for `{}.{}` on `{ritual}`",
                atom.reagent, atom.action
            )));
        }
    }
    Ok(())
}

/// Pure authorization decision for the unsigned `agent` principal.
pub fn authorize_agent(eff: &EffectivePrincipal, act: &Act<'_>) -> Result<(), AuthErr> {
    match act {
        Act::Rpc { method } => {
            if eff.scope.allows_rpc(method) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "`{method}` is not allowed for an unsigned agent"
                )))
            }
        }
        Act::Run { ritual } => {
            if eff.scope.allows_ritual(ritual) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "unsigned agent may not run `{ritual}`"
                )))
            }
        }
        Act::Op {
            ritual,
            need,
            effect,
        } => op_allowed(eff, ritual, need, effect),
        Act::Model { ritual, model } => model_allowed(eff, ritual, model),
        Act::Attune { provider } => {
            if eff.local_scope.allows_provider(provider) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "unsigned agent may not attune provider `{provider}`"
                )))
            }
        }
        Act::ReadPath { .. } => Err(AuthErr::denied("unsigned agent may not read host paths")),
        Act::WritePath { .. } => Err(AuthErr::denied("unsigned agent may not write host paths")),
        Act::Pact { .. } => Err(AuthErr::denied("unsigned agent may not use pacts")),
        Act::Save { .. } => Err(AuthErr::denied("unsigned agent may not save rituals")),
        Act::Grant { .. } | Act::GrantStored { .. } => {
            Err(AuthErr::denied("unsigned agent may not manage grants"))
        }
        Act::See { .. } => unreachable!("Act::See is handled by authorize_see"),
    }
}

/// Pure authorization decision for a `familiar:NAME` principal (after resolving
/// its `EffectivePrincipal`).
pub fn authorize_familiar(
    name: &str,
    eff: &EffectivePrincipal,
    act: &Act<'_>,
) -> Result<(), AuthErr> {
    match act {
        Act::Rpc { method } => {
            let on_surface = FAMILIAR_RPC_METHODS.contains(method);
            if !on_surface {
                return Err(AuthErr::denied(format!(
                    "`{method}` belongs to the owner of this core"
                )));
            }
            // Chartered familiars may leave `scope.rpc` empty in their
            // signed charter (inheriting the familiar channel surface);
            // non-chartered familiars store explicit `FAMILIAR_RPC_METHODS`
            // in `scope.rpc` so `scope set` can narrow them.
            if !eff.is_chartered && !eff.scope.allows_rpc(method) {
                return Err(AuthErr::denied(format!(
                    "familiar `{name}` is not authorized for `{method}`"
                )));
            }
            Ok(())
        }
        Act::Run { ritual } | Act::Save { ritual } => {
            if eff.scope.allows_ritual(ritual) {
                Ok(())
            } else if eff.org_active {
                Err(AuthErr::denied(format!(
                    "ritual `{ritual}` is outside your scope: limited by {}",
                    eff.limiting_for_ritual(ritual)
                )))
            } else {
                Err(AuthErr::denied(format!(
                    "familiar `{name}` is not allowed ritual `{ritual}`"
                )))
            }
        }
        Act::Pact { name: pact_name } => {
            if eff.local_scope.allows_pact(pact_name) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "familiar `{name}` is not allowed pact `{pact_name}`"
                )))
            }
        }
        Act::Attune { provider } => {
            if eff.local_scope.allows_provider(provider) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "familiar `{name}` may not attune provider `{provider}`"
                )))
            }
        }
        Act::Op {
            ritual,
            need,
            effect,
        } => op_allowed(eff, ritual, need, effect),
        Act::Model { ritual, model } => model_allowed(eff, ritual, model),
        Act::Grant { .. } | Act::GrantStored { .. } => {
            Err(AuthErr::denied(format!("familiar `{name}` may not manage grants")))
        }
        Act::See { .. } => unreachable!("Act::See is handled by authorize_see"),
        Act::ReadPath { path } => {
            if eff.local_scope.allows_path(&path.to_string_lossy()) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!("familiar `{name}` may not read host paths")))
            }
        }
        Act::WritePath { path, .. } => {
            if eff.local_scope.allows_path(&path.to_string_lossy()) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!("familiar `{name}` may not write host paths")))
            }
        }
    }
}

/// Pure authorization decision for an `operator:NAME` principal.
/// `lowers_or_opens` is queried only for `Act::Grant` atoms to check whether
/// creating a grant would lower an approval floor or open write targets.
pub fn authorize_operator(
    name: &str,
    eff: &EffectivePrincipal,
    act: &Act<'_>,
    lowers_or_opens: &mut dyn FnMut(&str, &Grant) -> Result<bool, AuthErr>,
) -> Result<(), AuthErr> {
    let tpl_label = eff.row.template.as_deref().unwrap_or("custom");
    match act {
        Act::ReadPath { path } => {
            if eff.local_scope.allows_path(&path.to_string_lossy()) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!("operator `{name}` may not read host paths")))
            }
        }
        Act::WritePath { method, path } => {
            let is_wildcard_admin = eff.scope.rpc.iter().any(|p| pattern_covers(p, "*"));
            let is_non_org_sec_audit = !eff.org_active
                && *method == "audit_export"
                && eff.row.template.as_deref() == Some("security_admin");
            if is_wildcard_admin
                || is_non_org_sec_audit
                || eff.local_scope.allows_path(&path.to_string_lossy())
            {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "operator `{name}` ({tpl_label}) may not write `{method}` output to host paths"
                )))
            }
        }
        Act::Rpc { method } => {
            if !eff.org_active && *method == "grant_confirm" {
                return Err(AuthErr::denied(
                    "confirming ritual grants belongs to the owner of this core",
                ));
            }
            if matches!(
                *method,
                "possession_start" | "possession_end" | "possession_list" | "pool_kill"
            ) {
                return Err(AuthErr::denied(format!(
                    "`{method}` belongs to the owner of this core"
                )));
            }
            if !eff.org_active
                && matches!(
                    *method,
                    "proposal_list" | "proposal_show" | "proposal_accept" | "proposal_reject"
                )
            {
                return Err(AuthErr::denied(format!(
                    "`{method}` belongs to the owner of this core"
                )));
            }
            if eff.scope.allows_rpc(method) {
                Ok(())
            } else if eff.org_active {
                Err(AuthErr::denied(format!(
                    "outside your scope: limited by {}",
                    eff.limiting_for_rpc(method)
                )))
            } else {
                Err(AuthErr::denied(format!(
                    "operator `{name}` ({tpl_label}) is not authorized for `{method}`"
                )))
            }
        }
        Act::Run { ritual } => {
            if !(eff.org_active
                || eff.scope.allows_rpc("invoke")
                || eff.scope.allows_rpc("rehearse"))
            {
                return Err(AuthErr::denied(format!(
                    "operator `{name}` ({tpl_label}) is not authorized to run `{ritual}`"
                )));
            }
            if eff.scope.allows_ritual(ritual) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "ritual `{ritual}` is outside your scope"
                )))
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
                return Err(AuthErr::denied(format!(
                    "operator `{name}` ({tpl_label}) is not authorized to save `{ritual}`"
                )));
            }
            if eff.scope.allows_ritual(ritual) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "ritual `{ritual}` is outside your scope"
                )))
            }
        }
        Act::Grant { ritual, atoms } => {
            for atom in *atoms {
                if lowers_or_opens(ritual, atom)? {
                    return Err(AuthErr::denied(
                        "lowering an approval floor or opening write targets requires the owner",
                    ));
                }
            }
            grant_atoms_covered(eff, name, ritual, atoms)
        }
        Act::GrantStored { ritual, atoms } => grant_atoms_covered(eff, name, ritual, atoms),
        Act::Op {
            ritual,
            need,
            effect,
        } => op_allowed(eff, ritual, need, effect),
        Act::Model { ritual, model } => model_allowed(eff, ritual, model),
        Act::Pact { name: pact_name } => {
            if eff.scope.allows_rpc("pact_call") && eff.local_scope.allows_pact(pact_name) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "operator `{name}` ({tpl_label}) is not authorized for pact `{pact_name}`"
                )))
            }
        }
        Act::Attune { provider } => {
            if eff.scope.allows_rpc("attune.probe") && eff.local_scope.allows_provider(provider) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "operator `{name}` ({tpl_label}) may not attune provider `{provider}`"
                )))
            }
        }
        Act::See { .. } => unreachable!("Act::See is handled by authorize_see"),
    }
}

/// True when an operator's effective scope includes any `audit_*` RPC,
/// granting read visibility across all principals.
pub fn operator_has_audit_rpc(scope: &Scope) -> bool {
    ["audit_list", "audit_verify", "audit_export", "audit_prune"]
        .iter()
        .any(|m| scope.allows_rpc(m))
}

/// Pure fixed-point reachability for a principal's visible subtree:
/// `root` plus every descendant reachable via `(child_id, parent_id)` edges
/// plus every pact in `(pact_name, agreed_by)` whose agreer is in the subtree.
pub fn compute_subtree(
    root: &PrincipalId,
    principal_edges: &[(String, String)],
    pact_edges: &[(String, String)],
) -> HashSet<PrincipalId> {
    let mut visible: HashSet<PrincipalId> = HashSet::from([root.clone()]);
    let mut changed = true;
    while changed {
        changed = false;
        for (child_raw, parent_raw) in principal_edges {
            if let (Some(child), Some(parent)) =
                (PrincipalId::parse(child_raw), PrincipalId::parse(parent_raw))
            {
                if visible.contains(&parent) && visible.insert(child) {
                    changed = true;
                }
            }
        }
    }
    for (pact_name, agreed_by) in pact_edges {
        if let Some(agreer) = PrincipalId::parse(agreed_by) {
            if visible.contains(&agreer) {
                visible.insert(PrincipalId::Pact(pact_name.clone()));
            }
        }
    }
    visible
}

/// Pure row-visibility check (`Act::See`) given `who`'s pre-computed
/// [`VisibilityCheck`].
pub fn authorize_see(
    who: &PrincipalId,
    subject: &PrincipalId,
    petition: bool,
    check: &VisibilityCheck,
) -> Result<(), AuthErr> {
    match check {
        VisibilityCheck::SeeAll => Ok(()),
        VisibilityCheck::Subset {
            principals,
            all_petitions,
        } => {
            if (petition && *all_petitions) || principals.contains(subject) {
                Ok(())
            } else {
                Err(AuthErr::denied(format!(
                    "`{who}` may not view rows belonging to `{subject}`"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::{agent_scope, familiar_scope, template_bundle, GrantPattern};
    use std::collections::{BTreeMap, HashMap};

    fn owner_row() -> PrincipalRow {
        PrincipalRow {
            id: "owner".into(),
            kind: "owner".into(),
            parent: None,
            key: None,
            key_id: None,
            scope: Scope::all(),
            local_scope: LocalScope::all(),
            template: None,
            charter_name: None,
            custody: None,
            created: 0,
            expires: None,
            revoked: None,
        }
    }

    fn row(
        id: &str,
        kind: &str,
        parent: Option<&str>,
        scope: Scope,
        local_scope: LocalScope,
    ) -> PrincipalRow {
        PrincipalRow {
            id: id.into(),
            kind: kind.into(),
            parent: parent.map(String::from),
            key: None,
            key_id: None,
            scope,
            local_scope,
            template: None,
            charter_name: None,
            custody: None,
            created: 0,
            expires: None,
            revoked: None,
        }
    }

    fn resolve_from(
        rows: &HashMap<String, PrincipalRow>,
        who: &PrincipalId,
        now_ms: i64,
        org_active: bool,
    ) -> Result<EffectivePrincipal, AuthErr> {
        resolve_effective_principal(who, now_ms, org_active, &mut |id| Ok(rows.get(id).cloned()))
    }

    #[test]
    fn principal_id_parse_and_display() {
        for (raw, expected) in [
            ("owner", PrincipalId::Owner),
            ("agent", PrincipalId::Agent),
            ("operator:alice", PrincipalId::Operator("alice".into())),
            ("familiar:bot", PrincipalId::Familiar("bot".into())),
            ("pact:deploy", PrincipalId::Pact("deploy".into())),
        ] {
            let parsed = PrincipalId::parse(raw).unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(parsed.to_string(), raw);
        }
        assert_eq!(PrincipalId::parse("operator:"), None);
        assert_eq!(PrincipalId::parse("familiar:"), None);
        assert_eq!(PrincipalId::parse("pact:"), None);
        assert_eq!(PrincipalId::parse("local:uid=1000"), None);
        assert_eq!(normalize_actor_id("operator:alice(agent_runner)"), "operator:alice");
        assert_eq!(normalize_actor_id("familiar:bot"), "familiar:bot");
        assert_eq!(short_principal_name("operator:alice"), "alice");
        assert_eq!(short_principal_name("familiar:bot"), "bot");
        assert_eq!(short_principal_name("pact:deploy"), "deploy");
        assert_eq!(short_principal_name("owner"), "owner");
    }

    #[test]
    fn resolve_chain_meets_scopes_and_tracks_earliest_expiry() {
        let mut rows = HashMap::new();
        rows.insert("owner".into(), owner_row());
        let mut lead = row(
            "operator:lead",
            "operator",
            Some("owner"),
            Scope {
                rituals: vec!["repo-*".into()],
                grants: vec![GrantPattern {
                    ritual: "repo-*".into(),
                    reagent: "file".into(),
                    action: "*".into(),
                    on: BTreeMap::from([("under".into(), "/work".into())]),
                    into: BTreeMap::new(),
                }],
                rpc: vec!["invoke".into(), "get".into()],
            },
            LocalScope {
                pacts: vec!["team-*".into()],
                providers: vec!["*".into()],
                paths: vec!["/work".into()],
                op_effect: Some("read".into()),
            },
        );
        lead.charter_name = Some("lead".into());
        lead.expires = Some(5_000);
        rows.insert(lead.id.clone(), lead);

        let mut bot = row(
            "familiar:bot",
            "familiar",
            Some("operator:lead"),
            Scope {
                rituals: vec!["repo-status".into(), "other".into()],
                grants: vec![GrantPattern::all()],
                rpc: vec!["invoke".into()],
            },
            LocalScope {
                pacts: vec!["team-a".into()],
                providers: vec!["ollama".into()],
                paths: vec!["/work/sub".into()],
                op_effect: None,
            },
        );
        bot.charter_name = Some("bot".into());
        bot.expires = Some(9_000);
        rows.insert(bot.id.clone(), bot);

        let eff = resolve_from(&rows, &PrincipalId::Familiar("bot".into()), 1_000, true).unwrap();
        assert_eq!(eff.scope.rituals, vec!["repo-status"]);
        assert_eq!(eff.scope.rpc, vec!["invoke"]);
        assert_eq!(eff.local_scope.pacts, vec!["team-a"]);
        assert_eq!(eff.local_scope.op_effect.as_deref(), Some("read"));
        assert_eq!(eff.earliest_expires, Some(5_000));
        assert!(eff.is_chartered);
        assert!(eff.org_active);
        assert_eq!(eff.limiting_for_ritual("other"), "lead");
        assert_eq!(eff.limiting_for_rpc("get"), "bot");
    }

    #[test]
    fn resolve_chain_rejects_cycle_revoked_expired_and_unchartered() {
        // Cycle
        let mut cyc = HashMap::new();
        cyc.insert(
            "operator:a".into(),
            row("operator:a", "operator", Some("operator:b"), Scope::all(), LocalScope::all()),
        );
        cyc.insert(
            "operator:b".into(),
            row("operator:b", "operator", Some("operator:a"), Scope::all(), LocalScope::all()),
        );
        let err = resolve_from(&cyc, &PrincipalId::Operator("a".into()), 1_000, false).unwrap_err();
        assert!(err.to_string().contains("cycle detected"), "{err}");

        // Revoked self vs revoked ancestor
        let mut rows = HashMap::new();
        rows.insert("owner".into(), owner_row());
        let mut parent = row("operator:p", "operator", Some("owner"), Scope::all(), LocalScope::all());
        parent.revoked = Some(500);
        rows.insert(parent.id.clone(), parent);
        rows.insert(
            "familiar:c".into(),
            row("familiar:c", "familiar", Some("operator:p"), Scope::all(), LocalScope::all()),
        );
        let err_self = resolve_from(&rows, &PrincipalId::Operator("p".into()), 1_000, false).unwrap_err();
        assert_eq!(err_self, AuthErr::Denied("operator `p` is not active".into()));
        let err_anc = resolve_from(&rows, &PrincipalId::Familiar("c".into()), 1_000, false).unwrap_err();
        assert_eq!(err_anc, AuthErr::Denied("outside your scope: limited by p".into()));

        // Expired self vs expired ancestor
        rows.get_mut("operator:p").unwrap().revoked = None;
        rows.get_mut("operator:p").unwrap().expires = Some(1_000);
        let err_exp_self =
            resolve_from(&rows, &PrincipalId::Operator("p".into()), 1_000, false).unwrap_err();
        assert_eq!(
            err_exp_self,
            AuthErr::Denied("operator `p` is not active has expired (limited by p)".into())
        );
        let err_exp_anc =
            resolve_from(&rows, &PrincipalId::Familiar("c".into()), 1_000, false).unwrap_err();
        assert_eq!(
            err_exp_anc,
            AuthErr::Denied("outside your scope: limited by p (charter expired)".into())
        );

        // Unchartered when org_active = true
        rows.get_mut("operator:p").unwrap().expires = None;
        let err_unch = resolve_from(&rows, &PrincipalId::Familiar("c".into()), 1_000, true).unwrap_err();
        assert_eq!(
            err_unch,
            AuthErr::Denied("outside your scope: limited by c (not chartered)".into())
        );
    }

    #[test]
    fn pure_decisions_for_agent_familiar_operator_and_see() {
        let mut rows = HashMap::new();
        rows.insert("owner".into(), owner_row());
        let (as_, al) = agent_scope();
        rows.insert("agent".into(), row("agent", "agent", Some("owner"), as_, al));
        let (fs, fl) = familiar_scope(vec!["hello".into()], vec!["deploy".into()], vec!["mock".into()]);
        rows.insert("familiar:bot".into(), row("familiar:bot", "familiar", Some("owner"), fs, fl));
        let (os, ol) = template_bundle("auditor").unwrap();
        let mut aud = row("operator:aud", "operator", Some("owner"), os, ol);
        aud.template = Some("auditor".into());
        rows.insert(aud.id.clone(), aud);

        let agent_eff = resolve_from(&rows, &PrincipalId::Agent, 1_000, false).unwrap();
        assert!(authorize_agent(&agent_eff, &Act::Rpc { method: "invoke" }).is_ok());
        assert!(authorize_agent(&agent_eff, &Act::Rpc { method: "grant" }).is_err());
        assert!(authorize_agent(&agent_eff, &Act::Save { ritual: "r" }).is_err());

        let fam_eff = resolve_from(&rows, &PrincipalId::Familiar("bot".into()), 1_000, false).unwrap();
        assert!(authorize_familiar("bot", &fam_eff, &Act::Run { ritual: "hello" }).is_ok());
        assert!(authorize_familiar("bot", &fam_eff, &Act::Run { ritual: "other" }).is_err());
        assert!(authorize_familiar("bot", &fam_eff, &Act::Pact { name: "deploy" }).is_ok());
        assert!(authorize_familiar("bot", &fam_eff, &Act::Rpc { method: "grant" }).is_err());

        let aud_eff = resolve_from(&rows, &PrincipalId::Operator("aud".into()), 1_000, false).unwrap();
        assert!(operator_has_audit_rpc(&aud_eff.scope));
        assert!(authorize_operator("aud", &aud_eff, &Act::Rpc { method: "audit_list" }, &mut |_, _| Ok(false)).is_ok());
        assert!(authorize_operator("aud", &aud_eff, &Act::Model { ritual: "r", model: "m" }, &mut |_, _| Ok(false)).is_err());
        let grant_res = authorize_operator(
            "aud",
            &aud_eff,
            &Act::Grant {
                ritual: "r",
                atoms: &[Grant {
                    reagent: "file".into(),
                    action: "write_text".into(),
                    ..Default::default()
                }],
            },
            &mut |_, _| Ok(true),
        );
        assert_eq!(
            grant_res.unwrap_err(),
            AuthErr::Denied("lowering an approval floor or opening write targets requires the owner".into())
        );

        let sub = compute_subtree(
            &PrincipalId::Operator("lead".into()),
            &[("familiar:bot".into(), "operator:lead".into())],
            &[("deploy".into(), "familiar:bot".into())],
        );
        let check = VisibilityCheck::Subset {
            principals: sub,
            all_petitions: false,
        };
        assert!(authorize_see(
            &PrincipalId::Operator("lead".into()),
            &PrincipalId::Pact("deploy".into()),
            false,
            &check,
        )
        .is_ok());
        assert!(authorize_see(
            &PrincipalId::Operator("lead".into()),
            &PrincipalId::Owner,
            false,
            &check,
        )
        .is_err());
    }

    #[test]
    fn floor_lowering_and_prior_semantics() {
        let mut g_always = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            hold: Floor::Always,
            open_targets: false,
            ..Default::default()
        };
        let mut g_never = g_always.clone();
        g_never.hold = Floor::Never;

        // First write grant with Never lowers floor.
        assert!(floor_lowered_or_opened(true, &g_never, None));
        // First read grant with Never does not lower floor.
        assert!(!floor_lowered_or_opened(false, &g_never, None));
        // Lowering from Always -> Never triggers.
        let prior = effective_prior_for(&[&g_always]);
        assert!(floor_lowered_or_opened(true, &g_never, prior));
        // Same floor does not trigger unless open_targets is newly opened.
        assert!(!floor_lowered_or_opened(true, &g_always, prior));
        g_always.open_targets = true;
        assert!(floor_lowered_or_opened(true, &g_always, prior));
    }

    #[test]
    fn whet_r10_kills_all_principal_authority_mutants() {
        use crate::scope::{GrantPattern, LocalScope, Scope};
        use std::path::Path;

        fn mk_eff(
            id: &str,
            kind: &str,
            template: Option<&str>,
            scope: Scope,
            local_scope: LocalScope,
            is_chartered: bool,
            org_active: bool,
        ) -> EffectivePrincipal {
            EffectivePrincipal {
                row: PrincipalRow {
                    id: id.into(),
                    kind: kind.into(),
                    parent: Some("owner".into()),
                    key: None,
                    key_id: None,
                    template: template.map(String::from),
                    scope: scope.clone(),
                    local_scope: local_scope.clone(),
                    charter_name: is_chartered.then(|| "c1".into()),
                    custody: None,
                    created: 0,
                    revoked: None,
                    expires: None,
                },
                scope,
                local_scope,
                chain: vec![(id.into(), Scope::all())],
                earliest_expires: None,
                is_chartered,
                org_active,
            }
        }

        // 1. foil-summonr-61e27348: effective_prior_for(&[]) == None, non-empty == Some(...)
        assert_eq!(effective_prior_for(&[]), None);
        let g = Grant {
            reagent: "file".into(),
            action: "read_text".into(),
            ..Default::default()
        };
        assert!(effective_prior_for(&[&g]).is_some());

        // 2. foil-summonr-013af951: op_allowed effect == "pure" bypasses local_scope; "read" does not.
        let mut deny_ops_local = LocalScope::all();
        deny_ops_local.op_effect = Some("none".into());
        let eff_deny_ops = mk_eff(
            "operator:op1",
            "operator",
            Some("summoner"),
            Scope::all(),
            deny_ops_local,
            false,
            false,
        );
        assert!(op_allowed(&eff_deny_ops, "r1", &g, "pure").is_ok());
        assert!(op_allowed(&eff_deny_ops, "r1", &g, "read").is_err());

        // 3. foil-summonr-7cb6c19f, 67a880c3, 5c86f848, 6e0e2635, 31987dc4, de1b0498:
        //    op_allowed with ritual == "*" vs named ritual, and wildcard grant matching.
        let s_wild_grant = Scope {
            rituals: vec!["only-a".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "file".into(),
                action: "read_text".into(),
                on: Default::default(),
                into: Default::default(),
            }],
            ..Default::default()
        };
        let eff_wild = mk_eff(
            "operator:op2",
            "operator",
            Some("summoner"),
            s_wild_grant,
            LocalScope::all(),
            false,
            false,
        );
        // Named forbidden ritual must be denied (kills 7cb6c19f).
        assert!(op_allowed(&eff_wild, "forbidden", &g, "read").is_err());
        // Wildcard ritual "*" succeeds via grants.iter().any(...) even when scope.rituals = ["only-a"]
        // (kills 7cb6c19f, 67a880c3, 5c86f848).
        assert!(op_allowed(&eff_wild, "*", &g, "read").is_ok());
        // Wrong reagent must fail (kills 31987dc4).
        let g_wrong_reagent = Grant {
            reagent: "mail".into(),
            action: "read_text".into(),
            ..Default::default()
        };
        assert!(op_allowed(&eff_wild, "*", &g_wrong_reagent, "read").is_err());
        // Wrong action must fail (kills de1b0498).
        let g_wrong_action = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            ..Default::default()
        };
        assert!(op_allowed(&eff_wild, "*", &g_wrong_action, "read").is_err());
        // Grant scoped only to "only-a" (not "*") must NOT satisfy ritual "*" (kills 6e0e2635).
        let s_nonwild_grant = Scope {
            rituals: vec!["only-a".into()],
            grants: vec![GrantPattern {
                ritual: "only-a".into(),
                reagent: "file".into(),
                action: "read_text".into(),
                on: Default::default(),
                into: Default::default(),
            }],
            ..Default::default()
        };
        let eff_nonwild = mk_eff(
            "operator:op3",
            "operator",
            Some("summoner"),
            s_nonwild_grant,
            LocalScope::all(),
            false,
            false,
        );
        assert!(op_allowed(&eff_nonwild, "*", &g, "read").is_err());
        assert!(op_allowed(&eff_nonwild, "only-a", &g, "read").is_ok());

        // 4. foil-summonr-b30284c1, 886bd337, 8bbe6667, 4e5bb60e, b5a5afec:
        //    model_allowed with ritual == "*" vs named ritual, and wildcard model grant matching.
        let s_model_wild = Scope {
            rituals: vec!["only-a".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "model".into(),
                action: "*".into(),
                on: Default::default(),
                into: Default::default(),
            }],
            ..Default::default()
        };
        let eff_model_wild = mk_eff(
            "operator:op4",
            "operator",
            Some("summoner"),
            s_model_wild,
            LocalScope::all(),
            false,
            false,
        );
        // Forbidden named ritual fails (kills b30284c1).
        assert!(model_allowed(&eff_model_wild, "forbidden", "m1").is_err());
        // Allowed named ritual succeeds (kills b30284c1).
        assert!(model_allowed(&eff_model_wild, "only-a", "m1").is_ok());
        // Wildcard ritual "*" succeeds via grants.iter().any (kills 886bd337).
        assert!(model_allowed(&eff_model_wild, "*", "m1").is_ok());

        // Non-wildcard grant ritual "only-a" must NOT satisfy ritual "*" (kills 8bbe6667).
        let s_model_nonwild = Scope {
            rituals: vec!["only-a".into()],
            grants: vec![GrantPattern {
                ritual: "only-a".into(),
                reagent: "model".into(),
                action: "*".into(),
                on: Default::default(),
                into: Default::default(),
            }],
            ..Default::default()
        };
        let eff_model_nonwild = mk_eff(
            "operator:op5",
            "operator",
            Some("summoner"),
            s_model_nonwild,
            LocalScope::all(),
            false,
            false,
        );
        assert!(model_allowed(&eff_model_nonwild, "*", "m1").is_err());

        // Wrong reagent ("file") must NOT satisfy model_allowed (kills 4e5bb60e).
        let s_model_bad_reagent = Scope {
            rituals: vec!["only-a".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "file".into(),
                action: "*".into(),
                on: Default::default(),
                into: Default::default(),
            }],
            ..Default::default()
        };
        let eff_model_bad_reagent = mk_eff(
            "operator:op6",
            "operator",
            Some("summoner"),
            s_model_bad_reagent,
            LocalScope::all(),
            false,
            false,
        );
        assert!(model_allowed(&eff_model_bad_reagent, "*", "m1").is_err());

        // Wrong action ("other") must NOT satisfy model_allowed (kills b5a5afec).
        let s_model_bad_action = Scope {
            rituals: vec!["only-a".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "model".into(),
                action: "other".into(),
                on: Default::default(),
                into: Default::default(),
            }],
            ..Default::default()
        };
        let eff_model_bad_action = mk_eff(
            "operator:op7",
            "operator",
            Some("summoner"),
            s_model_bad_action,
            LocalScope::all(),
            false,
            false,
        );
        assert!(model_allowed(&eff_model_bad_action, "*", "m1").is_err());

        // 5. foil-summonr-3678c0df: chartered familiar with empty scope.rpc is allowed familiar RPCs.
        let empty_rpc_scope = Scope {
            rpc: vec![],
            ..Default::default()
        };
        let eff_chartered_fam = mk_eff(
            "familiar:cfam",
            "familiar",
            None,
            empty_rpc_scope.clone(),
            LocalScope::all(),
            true,
            true,
        );
        assert!(authorize_familiar("cfam", &eff_chartered_fam, &Act::Rpc { method: "rituals" }).is_ok());
        let eff_unchartered_fam = mk_eff(
            "familiar:ufam",
            "familiar",
            None,
            empty_rpc_scope,
            LocalScope::all(),
            false,
            false,
        );
        assert!(authorize_familiar("ufam", &eff_unchartered_fam, &Act::Rpc { method: "rituals" }).is_err());

        // 6. foil-summonr-6260d126, 6e7c5747, 6ed6d92b: authorize_operator Act::WritePath
        let mut no_paths_local = LocalScope::all();
        no_paths_local.paths = vec![];
        let non_wild_rpc = Scope {
            rpc: vec!["audit_export".into()],
            ..Default::default()
        };

        let eff_sec = mk_eff(
            "operator:sec",
            "operator",
            Some("security_admin"),
            non_wild_rpc.clone(),
            no_paths_local.clone(),
            false,
            false,
        );
        let mut never_lowers = |_: &str, _: &Grant| Ok(false);
        assert!(authorize_operator(
            "sec",
            &eff_sec,
            &Act::WritePath { method: "audit_export", path: Path::new("/tmp/out.json") },
            &mut never_lowers,
        )
        .is_ok());
        assert!(authorize_operator(
            "sec",
            &eff_sec,
            &Act::WritePath { method: "epitaph_export", path: Path::new("/tmp/out.json") },
            &mut never_lowers,
        )
        .is_err());

        let eff_rev = mk_eff(
            "operator:rev",
            "operator",
            Some("reviewer"),
            non_wild_rpc,
            no_paths_local.clone(),
            false,
            false,
        );
        assert!(authorize_operator(
            "rev",
            &eff_rev,
            &Act::WritePath { method: "audit_export", path: Path::new("/tmp/out.json") },
            &mut never_lowers,
        )
        .is_err());

        let wild_rpc = Scope {
            rpc: vec!["*".into()],
            ..Default::default()
        };
        let eff_admin = mk_eff(
            "operator:adm",
            "operator",
            Some("admin"),
            wild_rpc,
            no_paths_local,
            false,
            false,
        );
        assert!(authorize_operator(
            "adm",
            &eff_admin,
            &Act::WritePath { method: "epitaph_export", path: Path::new("/tmp/out.json") },
            &mut never_lowers,
        )
        .is_ok());
    }

    #[test]
    fn whet_r29_floor_lowered_or_opened_always_floor_without_prior_not_lowered() {
        // Kills foil-summonr-dacfaa48 (L252: `atom.hold < Floor::Always` -> `<=`).
        let g_always = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            hold: Floor::Always,
            open_targets: false,
            ..Default::default()
        };
        assert!(!floor_lowered_or_opened(true, &g_always, None));

        let mut g_never = g_always.clone();
        g_never.hold = Floor::Never;
        assert!(floor_lowered_or_opened(true, &g_never, None));
    }

    #[test]
    fn whet_r32_authorize_operator_pact_requires_both_rpc_and_local_scope() {
        // Kills foil-summonr-19dff9c0 (`allows_rpc("pact_call") && allows_pact` -> `||`).
        let mut rows = HashMap::new();
        rows.insert("owner".into(), owner_row());

        let rpc_and_pact_scope = Scope {
            rpc: vec!["pact_call".into()],
            ..Default::default()
        };
        let pact_local = LocalScope {
            pacts: vec!["deploy".into()],
            ..Default::default()
        };
        rows.insert(
            "operator:both".into(),
            row("operator:both", "operator", Some("owner"), rpc_and_pact_scope.clone(), pact_local.clone()),
        );
        rows.insert(
            "operator:rpc_only".into(),
            row("operator:rpc_only", "operator", Some("owner"), rpc_and_pact_scope, LocalScope::default()),
        );
        rows.insert(
            "operator:local_only".into(),
            row("operator:local_only", "operator", Some("owner"), Scope::default(), pact_local),
        );

        let mut never_lowers = |_: &str, _: &Grant| Ok(false);
        let eff_both = resolve_from(&rows, &PrincipalId::Operator("both".into()), 1_000, false).unwrap();
        assert!(authorize_operator("both", &eff_both, &Act::Pact { name: "deploy" }, &mut never_lowers).is_ok());

        let eff_rpc = resolve_from(&rows, &PrincipalId::Operator("rpc_only".into()), 1_000, false).unwrap();
        assert!(authorize_operator("rpc_only", &eff_rpc, &Act::Pact { name: "deploy" }, &mut never_lowers).is_err());

        let eff_local = resolve_from(&rows, &PrincipalId::Operator("local_only".into()), 1_000, false).unwrap();
        assert!(authorize_operator("local_only", &eff_local, &Act::Pact { name: "deploy" }, &mut never_lowers).is_err());
    }

    #[test]
    fn whet_r32_authorize_operator_attune_requires_both_rpc_and_local_scope() {
        // Kills foil-summonr-1258b675 (`allows_rpc("attune.probe") && allows_provider` -> `||`).
        let mut rows = HashMap::new();
        rows.insert("owner".into(), owner_row());

        let rpc_scope = Scope {
            rpc: vec!["attune.probe".into()],
            ..Default::default()
        };
        let provider_local = LocalScope {
            providers: vec!["ollama".into()],
            ..Default::default()
        };
        rows.insert(
            "operator:both".into(),
            row("operator:both", "operator", Some("owner"), rpc_scope.clone(), provider_local.clone()),
        );
        rows.insert(
            "operator:rpc_only".into(),
            row("operator:rpc_only", "operator", Some("owner"), rpc_scope, LocalScope::default()),
        );
        rows.insert(
            "operator:local_only".into(),
            row("operator:local_only", "operator", Some("owner"), Scope::default(), provider_local),
        );

        let mut never_lowers = |_: &str, _: &Grant| Ok(false);
        let eff_both = resolve_from(&rows, &PrincipalId::Operator("both".into()), 1_000, false).unwrap();
        assert!(authorize_operator("both", &eff_both, &Act::Attune { provider: "ollama" }, &mut never_lowers).is_ok());

        let eff_rpc = resolve_from(&rows, &PrincipalId::Operator("rpc_only".into()), 1_000, false).unwrap();
        assert!(authorize_operator("rpc_only", &eff_rpc, &Act::Attune { provider: "ollama" }, &mut never_lowers).is_err());

        let eff_local = resolve_from(&rows, &PrincipalId::Operator("local_only".into()), 1_000, false).unwrap();
        assert!(authorize_operator("local_only", &eff_local, &Act::Attune { provider: "ollama" }, &mut never_lowers).is_err());
    }

    #[test]
    fn whet_r32_authorize_see_subset_requires_both_petition_and_all_petitions() {
        // Kills foil-summonr-43a958e5 (`(petition && *all_petitions) || ...` -> `(petition || *all_petitions) || ...`).
        let who = PrincipalId::Operator("lead".into());
        let outsider = PrincipalId::Owner;
        let principals = HashSet::from([who.clone()]);

        let check_no_all = VisibilityCheck::Subset {
            principals: principals.clone(),
            all_petitions: false,
        };
        assert!(authorize_see(&who, &outsider, true, &check_no_all).is_err());

        let check_all = VisibilityCheck::Subset {
            principals,
            all_petitions: true,
        };
        assert!(authorize_see(&who, &outsider, false, &check_all).is_err());
        assert!(authorize_see(&who, &outsider, true, &check_all).is_ok());
    }
}
