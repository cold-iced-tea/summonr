//! Canonical principal identifiers and per-request principal identity.
//!
//! Every request entering the core resolves to exactly one `PrincipalId`,
//! carried on the handling thread by `PrincipalGuard` (next to
//! `audit::ActorGuard`). Connection facts (uid, pid, socket) stay audit
//! context and are never principal identity.
use super::audit;
use crate::keys::PublicKey;
use crate::ritual::{has_directory_roots, normalize_grant_path, Grant};
use crate::rpc::RpcErr;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::rc::Rc;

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

type OpCheckCache = HashMap<(PrincipalId, String, bool), Result<Rc<OpCheck>, RpcErr>>;
type StoredGrantCache = HashMap<PrincipalId, Result<Rc<StoredGrantCheck>, RpcErr>>;
type VisibilityCache = HashMap<PrincipalId, Result<Rc<VisibilityCheck>, RpcErr>>;

thread_local! {
    static CURRENT_PRINCIPAL: RefCell<Option<PrincipalId>> = const { RefCell::new(None) };
    static CURRENT_COUNTERPARTY_KEY: RefCell<Option<PublicKey>> = const { RefCell::new(None) };
    /// Per-operation hoisted `OpCheck` cache, active ONLY while an
    /// `OpCheckCacheGuard` is held inside a single `authorize_op_grants` call
    /// so `pinned_call_tree`, org chains, and RBAC contexts are not recomputed
    /// per grant, while every new operation reads fresh state.
    static OP_CHECK_CACHE: RefCell<Option<OpCheckCache>> = const { RefCell::new(None) };
    /// Per-call hoisted `StoredGrantCheck` cache, active ONLY while a
    /// `StoredGrantCacheGuard` is held (e.g., across `grant_list` rows or
    /// `grant_confirm`'s two `Act::GrantStored` checks) so principal liveness,
    /// org mode, and live org chains are computed once per call instead of
    /// O(rows) DB lookups, while every decision still runs through
    /// `Core::authorize`.
    static STORED_GRANT_CACHE: RefCell<Option<StoredGrantCache>> = const { RefCell::new(None) };
    /// Per-request hoisted `VisibilityCheck` cache, active ONLY while a
    /// `VisibilityCacheGuard` is held across list-style read RPCs (`list`,
    /// `petitions`, `fence_list`, `audit_export`, `epitaph_export`) so
    /// principal liveness, org chains, and subtree membership are computed
    /// once per request while every row decision still runs through
    /// `Core::authorize(who, &Act::See { .. })`.
    static VISIBILITY_CACHE: RefCell<Option<VisibilityCache>> = const { RefCell::new(None) };
}

pub(crate) struct VisibilityCacheGuard {
    active: bool,
}

impl VisibilityCacheGuard {
    /// Enter a per-request visibility cache scope, reusing an already-active
    /// cache if one is open on this thread (so nested lookups inside `list` /
    /// `petitions` do not recompute prepared invariants).
    pub(crate) fn enter() -> Self {
        let already = VISIBILITY_CACHE.with(|c| {
            let mut slot = c.borrow_mut();
            if slot.is_some() {
                true
            } else {
                *slot = Some(HashMap::new());
                false
            }
        });
        Self { active: !already }
    }
}

impl Drop for VisibilityCacheGuard {
    fn drop(&mut self) {
        if self.active {
            VISIBILITY_CACHE.with(|c| {
                *c.borrow_mut() = None;
            });
        }
    }
}

pub(crate) struct StoredGrantCacheGuard {
    prev: Option<StoredGrantCache>,
}

impl StoredGrantCacheGuard {
    pub(crate) fn enter() -> Self {
        let prev = STORED_GRANT_CACHE.with(|c| c.borrow_mut().replace(HashMap::new()));
        Self { prev }
    }
}

impl Drop for StoredGrantCacheGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        STORED_GRANT_CACHE.with(|c| {
            *c.borrow_mut() = prev;
        });
    }
}

pub(super) struct OpCheckCacheGuard {
    prev: Option<OpCheckCache>,
}

impl OpCheckCacheGuard {
    pub(super) fn enter() -> Self {
        let prev = OP_CHECK_CACHE.with(|c| c.borrow_mut().replace(HashMap::new()));
        Self { prev }
    }
}

impl Drop for OpCheckCacheGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        OP_CHECK_CACHE.with(|c| {
            *c.borrow_mut() = prev;
        });
    }
}

/// RAII guard that records the authenticated counterparty's public key for the
/// lifetime of a counterparty request so `authorize_pact` can verify the
/// connection's key against the pact terms (`other_key` / `witnesses`) without
/// relying on peer labels.
pub(crate) struct CounterpartyKeyGuard {
    prev: Option<PublicKey>,
}

impl CounterpartyKeyGuard {
    pub(crate) fn enter(key: PublicKey) -> Self {
        let prev = CURRENT_COUNTERPARTY_KEY.with(|c| c.borrow_mut().replace(key));
        Self { prev }
    }
}

impl Drop for CounterpartyKeyGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        CURRENT_COUNTERPARTY_KEY.with(|c| {
            *c.borrow_mut() = prev;
        });
    }
}

pub(crate) fn current_counterparty_key() -> Option<PublicKey> {
    CURRENT_COUNTERPARTY_KEY.with(|c| *c.borrow())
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

    pub(crate) fn clear() -> Self {
        let prev = CURRENT_PRINCIPAL.with(|c| c.borrow_mut().take());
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
    pub(super) static AUTHORIZE_CALLS: std::sync::atomic::AtomicUsize =
        const { std::sync::atomic::AtomicUsize::new(0) };
    static LAST_WARD_PRINCIPAL: RefCell<Option<Option<PrincipalId>>> = const { RefCell::new(None) };
    pub(super) static CAPTURED_GRANT_ATOMS: RefCell<Vec<Vec<Grant>>> = const { RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn reset_captured_grant_atoms() {
    CAPTURED_GRANT_ATOMS.with(|c| c.borrow_mut().clear());
}

#[cfg(test)]
pub(crate) fn captured_grant_atoms() -> Vec<Vec<Grant>> {
    CAPTURED_GRANT_ATOMS.with(|c| c.borrow().clone())
}

#[cfg(test)]
pub(crate) fn last_entered_principal() -> Option<PrincipalId> {
    LAST_ENTERED_PRINCIPAL.with(|c| c.borrow().clone())
}

#[cfg(test)]
pub(crate) fn reset_last_entered_principal() {
    LAST_ENTERED_PRINCIPAL.with(|c| *c.borrow_mut() = None);
}

#[cfg(test)]
pub(crate) fn reset_authorize_calls() {
    AUTHORIZE_CALLS.with(|c| c.store(0, std::sync::atomic::Ordering::SeqCst));
}

#[cfg(test)]
pub(crate) fn authorize_calls() -> usize {
    AUTHORIZE_CALLS.with(|c| c.load(std::sync::atomic::Ordering::SeqCst))
}

#[cfg(test)]
pub(crate) fn record_ward_principal(who: Option<PrincipalId>) {
    LAST_WARD_PRINCIPAL.with(|c| *c.borrow_mut() = Some(who));
}

#[cfg(test)]
pub(crate) fn last_ward_principal() -> Option<Option<PrincipalId>> {
    LAST_WARD_PRINCIPAL.with(|c| c.borrow().clone())
}

#[cfg(test)]
pub(crate) fn reset_ward_principal() {
    LAST_WARD_PRINCIPAL.with(|c| *c.borrow_mut() = None);
}

/// Every authorization-checked action the core can perform on behalf of a principal.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Act<'a> {
    Rpc { method: &'a str },
    Run { ritual: &'a str },
    Save { ritual: &'a str },
    Grant { ritual: &'a str, atoms: &'a [Grant] },
    /// Operations on already-stored grant rows (`grant_confirm`, `grant_list`,
    /// `revoke`, `ritual_remove`): decided inside `Core::authorize` without
    /// grant-creation floor-lowering semantics (`atom_lowers_or_opens`).
    GrantStored { ritual: &'a str, atoms: &'a [Grant] },
    Op { ritual: &'a str, need: &'a Grant, effect: &'a str },
    Model { ritual: &'a str, model: &'a str },
    Pact { name: &'a str },
    Attune { provider: &'a str },
    ReadPath {
        #[allow(dead_code)] // Phase 1 is owner-only; per-path scopes arrive in phase 2.
        path: &'a Path,
    },
    /// Core writes an export directly to a host filesystem path (`audit_export`,
    /// `dataset_export`). Allowed for `Owner`, legacy `Admin` (and `SecurityAdmin`
    /// for `audit_export`), and org-mode admin summoners whose live charter chain
    /// grants wildcard RPC authority (`*`).
    WritePath {
        method: &'a str,
        #[allow(dead_code)] // Per-path write scopes arrive in phase 2.
        path: &'a Path,
    },
    /// Whether `who` may see a row belonging to `subject` (summon, epitaph,
    /// fence, audit entry, or petition). When `petition` is true, principals
    /// with `petition_decide` in scope also see petitions they may decide.
    See { subject: &'a PrincipalId, petition: bool },
}

/// RPC methods an unsigned anonymous `Agent` (`caller: "agent"`, e.g. MCP)
/// may call today. Excludes owner-only management methods and `pact_*`
/// (refused for anonymous agents in `core.rs`).
pub(super) const AGENT_METHODS: &[&str] = &[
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

pub(super) fn deny(msg: impl Into<String>) -> RpcErr {
    RpcErr::new("not_authorized", 4, msg)
}

/// Normalize path-valued scope keys (`root`, `under`) on directory-rooted
/// reagents (`file`, `sight`) before coverage comparison (hunt #8). Non-file
/// reagents are returned unchanged so `normalize_grant` and `Grant::covers`
/// share the exact same per-reagent rule.
pub(super) fn normalize_grant(need: &Grant) -> Grant {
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


/// Audit context for `Core::authorize_op_grants`.
pub(crate) struct OpAuditCtx<'a> {
    pub(crate) summon: &'a str,
    pub(crate) ritual: &'a str,
    pub(crate) step: &'a str,
    pub(crate) petition: Option<&'a str>,
    pub(crate) emit_event: bool,
}


mod authorize;
mod visibility;

use authorize::{OpCheck, StoredGrantCheck};
use visibility::VisibilityCheck;

pub(crate) use visibility::SqlVisibility;
