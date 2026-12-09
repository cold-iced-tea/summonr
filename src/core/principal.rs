//! Canonical principal identifiers and per-request principal identity.
//!
//! Every request entering the core resolves to exactly one `PrincipalId`,
//! carried on the handling thread by `PrincipalGuard` (next to
//! `audit::ActorGuard`). Connection facts (uid, pid, socket) stay audit
//! context and are never principal identity.
use super::audit;
use super::operators::OperatorRole;
use super::org::{OrgMode, OrgPerm};
use super::rbac::{PermissionAction, RbacDecision};
use super::Core;
use crate::ritual::{normalize_grant_path, Grant};
use crate::rpc::RpcErr;
use rusqlite::{params, OptionalExtension};
use std::cell::RefCell;
use std::fmt;
use std::os::unix::net::UnixStream;
use std::path::Path;

/// Canonical identity of an actor acting on the core.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PrincipalId {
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
    #[allow(dead_code)] // Consumed by Task 2+ and tests.
    pub(crate) fn parse(s: &str) -> Option<Self> {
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

thread_local! {
    static CURRENT_PRINCIPAL: RefCell<Option<PrincipalId>> = const { RefCell::new(None) };
}

/// RAII guard that binds the current thread's `PrincipalId` for the lifetime
/// of a request and restores the previous value on drop.
pub(crate) struct PrincipalGuard {
    prev: Option<PrincipalId>,
}

impl PrincipalGuard {
    pub(crate) fn enter(principal: PrincipalId) -> Self {
        #[cfg(test)]
        LAST_ENTERED_PRINCIPAL.with(|c| *c.borrow_mut() = Some(principal.clone()));
        let prev = CURRENT_PRINCIPAL.with(|c| c.borrow_mut().replace(principal));
        Self { prev }
    }
}

impl Drop for PrincipalGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        CURRENT_PRINCIPAL.with(|c| {
            *c.borrow_mut() = prev;
        });
    }
}

/// Return the principal currently bound to this thread, or `None` when no
/// `PrincipalGuard` is active (never fails open to `Owner`).
pub(crate) fn current_principal() -> Option<PrincipalId> {
    CURRENT_PRINCIPAL.with(|c| c.borrow().clone())
}

/// Require an active principal on the current thread, refusing with
/// `not_authorized` (exit 4) if none is bound.
pub(crate) fn require_principal() -> Result<PrincipalId, RpcErr> {
    current_principal().ok_or_else(|| {
        RpcErr::new(
            "not_authorized",
            4,
            "request has no authenticated principal",
        )
    })
}

/// Effective UID of the core process.
#[cfg(unix)]
pub(crate) fn core_owner_uid() -> u32 {
    // SAFETY: `geteuid` is always safe and thread-safe.
    unsafe { libc::geteuid() }
}

/// True when the peer connected to `stream` has the same UID (`SO_PEERCRED`)
/// as the core process (`geteuid`).
pub(crate) fn peer_is_core_owner(stream: &UnixStream) -> bool {
    audit::peer_cred_uid(stream) == Some(core_owner_uid())
}

#[cfg(test)]
thread_local! {
    static LAST_ENTERED_PRINCIPAL: RefCell<Option<PrincipalId>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn last_entered_principal() -> Option<PrincipalId> {
    LAST_ENTERED_PRINCIPAL.with(|c| c.borrow().clone())
}

#[cfg(test)]
pub(crate) fn reset_last_entered_principal() {
    LAST_ENTERED_PRINCIPAL.with(|c| *c.borrow_mut() = None);
}

/// Every authorization-checked action the core can perform on behalf of a principal.
#[allow(dead_code)] // Consumed by Tasks 4-7 and tests.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Act<'a> {
    Rpc { method: &'a str },
    Run { ritual: &'a str },
    Save { ritual: &'a str },
    Grant { ritual: &'a str, atoms: &'a [Grant] },
    Op { ritual: &'a str, need: &'a Grant, effect: &'a str },
    Model { ritual: &'a str, model: &'a str },
    Pact { name: &'a str },
    Attune { provider: &'a str },
    ReadPath { path: &'a Path },
}

/// RPC methods an unsigned anonymous `Agent` (`caller: "agent"`, e.g. MCP)
/// may call today. Excludes owner-only management methods and `pact_*`
/// (refused for anonymous agents in `core.rs`).
const AGENT_METHODS: &[&str] = &[
    "ping",
    "rituals",
    "contract",
    "rehearse",
    "invoke",
    "get",
    "wait",
    "events",
    "cancel",
    "petitions",
    "fence_list",
    "compile",
    "drill_inline",
    "drill_draft",
    "propose_ritual",
    "attune.probe",
];

fn deny(msg: impl Into<String>) -> RpcErr {
    RpcErr::new("not_authorized", 4, msg)
}

/// Normalize path-valued scope keys (`root`, `under`) on a grant before
/// coverage comparison (hunt #8).
fn normalize_grant(need: &Grant) -> Grant {
    let mut norm = need.clone();
    for map in [&mut norm.on, &mut norm.into] {
        for key in ["root", "under"] {
            if let Some(val) = map.get_mut(key) {
                *val = normalize_grant_path(val);
            }
        }
    }
    norm
}

impl Core {
    /// Single authorization gate for every principal and every act, implemented
    /// over today's stores through per-principal adapters (Phase 1).
    #[allow(dead_code)] // Wired into entry points and runtime in Tasks 4-7.
    pub(crate) fn authorize(&self, who: &PrincipalId, act: &Act<'_>) -> Result<(), RpcErr> {
        match who {
            PrincipalId::Owner => Self::authorize_owner(act),
            PrincipalId::Agent => Self::authorize_agent(act),
            PrincipalId::Familiar(name) => self.authorize_familiar(name, act),
            PrincipalId::Operator(name) => self.authorize_operator(name, act),
            PrincipalId::Pact(name) => self.authorize_pact(name, act),
        }
    }

    fn org_active(&self) -> Result<bool, RpcErr> {
        match self.org_mode() {
            Ok(OrgMode::Active) => Ok(true),
            Ok(OrgMode::Off | OrgMode::Initialized) => Ok(false),
            Err(e) => Err(deny(format!("org state unavailable: {e}"))),
        }
    }

    fn operator_role_by_name(&self, name: &str) -> Option<OperatorRole> {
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
            Act::Run { .. }
            | Act::Save { .. }
            | Act::Grant { .. }
            | Act::Op { .. }
            | Act::Model { .. }
            | Act::Pact { .. }
            | Act::Attune { .. } => Ok(()),
        }
    }

    fn authorize_familiar(&self, name: &str, act: &Act<'_>) -> Result<(), RpcErr> {
        let Some(allowed) = self.familiar_allowed_by_name(name) else {
            return Err(deny(format!("familiar `{name}` is not active")));
        };
        let org_active = self.org_active()?;
        let principal = format!("familiar:{name}");
        if org_active {
            self.org_chain_live(&principal).map_err(deny)?;
        }
        match act {
            Act::Rpc { method } => {
                if *method == "ping" || super::signed::SIGNED_METHODS.contains(method) {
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
                        .map_err(deny)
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
            Act::Op {
                ritual,
                need,
                effect,
            } => {
                if *effect == "pure" {
                    return Ok(());
                }
                if org_active {
                    if *ritual != "*" {
                        self.org_allows(&principal, OrgPerm::Ritual(ritual))
                            .map_err(deny)?;
                    }
                    let norm = normalize_grant(need);
                    self.org_allows(
                        &principal,
                        OrgPerm::Grant {
                            ritual,
                            need: &norm,
                        },
                    )
                    .map_err(deny)
                } else {
                    Ok(())
                }
            }
            Act::Model { ritual, model } => {
                if org_active {
                    self.authorize_org_model(&principal, ritual, model)
                } else {
                    Ok(())
                }
            }
            Act::Grant { .. } => Err(deny(format!("familiar `{name}` may not manage grants"))),
            Act::ReadPath { .. } => {
                Err(deny(format!("familiar `{name}` may not read host paths")))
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
            Act::Rpc { method } => {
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
                        .map_err(deny)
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
                    Ok(())
                } else if role.allows("grant") || role.allows("revoke") {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "operator `{name}` with role `{}` is not authorized to manage grants on `{ritual}`",
                        role.as_str()
                    )))
                }
            }
            Act::Op {
                ritual,
                need,
                effect,
            } => {
                if *effect == "pure" {
                    return Ok(());
                }
                if org_active {
                    if *ritual != "*" {
                        self.org_allows(&principal, OrgPerm::Ritual(ritual))
                            .map_err(deny)?;
                    }
                    let norm = normalize_grant(need);
                    self.org_allows(
                        &principal,
                        OrgPerm::Grant {
                            ritual,
                            need: &norm,
                        },
                    )
                    .map_err(deny)
                } else {
                    let action = if *effect == "read" {
                        PermissionAction::Read
                    } else {
                        PermissionAction::Write
                    };
                    let op = format!("{}.{}", need.reagent, need.action);
                    let ctx = self.actor_context_for(&principal);
                    match self.authorize_reagent(Some(&ctx), &op, action) {
                        RbacDecision::Allow { .. } => Ok(()),
                        RbacDecision::Deny { reason } => Err(deny(reason)),
                    }
                }
            }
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

    fn authorize_pact(&self, name: &str, act: &Act<'_>) -> Result<(), RpcErr> {
        let row = self
            .pact_row(name)
            .map_err(|_| deny(format!("pact `{name}` is not active")))?;
        if row.state != "agreed" {
            return Err(deny(format!(
                "pact `{name}` is {}, not agreed",
                row.state
            )));
        }
        let terms = {
            let db = self.db.lock().unwrap();
            super::pacts::terms_of(&db, &row.id)
                .map_err(|_| deny(format!("pact `{name}` terms are unavailable")))?
        };
        if crate::pact::expires_ms(&terms.expires).map_or(true, |e| super::now_ms() > e) {
            return Err(deny(format!("pact `{name}` has expired")));
        }
        let covers_ritual = |ritual: &str| {
            !ritual.contains('*') && crate::scope::pattern_covers(&terms.ritual.name, ritual)
        };
        match act {
            Act::Run { ritual } => {
                if covers_ritual(ritual) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "pact `{name}` pins `{}`, not `{ritual}`",
                        terms.ritual.name
                    )))
                }
            }
            Act::Op {
                ritual,
                need,
                effect,
            } => {
                if !covers_ritual(ritual) {
                    return Err(deny(format!(
                        "pact `{name}` pins `{}`, not `{ritual}`",
                        terms.ritual.name
                    )));
                }
                if *effect == "pure" {
                    return Ok(());
                }
                if terms.ceilings.per_call.tool_calls == Some(0)
                    || terms.ceilings.total.tool_calls == Some(0)
                {
                    return Err(deny(format!("pact `{name}` does not allow tool calls")));
                }
                let grants = self
                    .grants_for(&terms.ritual.name, &terms.ritual.hash)
                    .map_err(|e| deny(e.message))?;
                let norm = normalize_grant(need);
                if grants.iter().any(|g| g.covers(&norm)) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "pact `{name}` lacks standing grant for `{}.{}`",
                        need.reagent, need.action
                    )))
                }
            }
            Act::Model { ritual, .. } => {
                if !covers_ritual(ritual) {
                    return Err(deny(format!(
                        "pact `{name}` pins `{}`, not `{ritual}`",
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
                Ok(())
            }
            Act::Rpc { .. }
            | Act::Save { .. }
            | Act::Grant { .. }
            | Act::Pact { .. }
            | Act::Attune { .. }
            | Act::ReadPath { .. } => Err(deny(format!(
                "pact `{name}` is not authorized for this act"
            ))),
        }
    }
}
