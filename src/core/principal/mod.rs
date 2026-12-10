//! Canonical principal identifiers, per-request principal identity, and
//! unified `principals`-backed authorization and visibility.
//!
//! Every request entering the core resolves to exactly one `PrincipalId`,
//! carried on the handling thread by `PrincipalGuard` (next to
//! `audit::ActorGuard`). Connection facts (uid, pid, socket) stay audit
//! context and are never principal identity.
use super::audit;
use crate::core::Core;
use crate::keys::PublicKey;
use crate::ritual::{has_directory_roots, normalize_grant_path, Grant};
use crate::rpc::RpcErr;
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

impl Core {
    /// Normalize an audit actor string such as `operator:alice(agent_runner)`
    /// into its canonical actor id `operator:alice`.
    pub(super) fn normalize_actor_id(raw: &str) -> String {
        if raw.starts_with("operator:") {
            if let Some(idx) = raw.find('(') {
                return raw[..idx].to_string();
            }
        }
        raw.to_string()
    }
}

thread_local! {
    static CURRENT_PRINCIPAL: RefCell<Option<PrincipalId>> = const { RefCell::new(None) };
    static CURRENT_COUNTERPARTY_KEY: RefCell<Option<PublicKey>> = const { RefCell::new(None) };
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
    ReadPath { path: &'a Path },
    /// Core writes an export directly to a host filesystem path (`audit_export`,
    /// `dataset_export`, `reliquary_export`, `pact_export`).
    WritePath { method: &'a str, path: &'a Path },
    /// Whether `who` may see a row belonging to `subject` (summon, epitaph,
    /// fence, audit entry, or petition). When `petition` is true, principals
    /// with `petition_decide` in scope also see petitions they may decide.
    See { subject: &'a PrincipalId, petition: bool },
}

pub(super) fn deny(msg: impl Into<String>) -> RpcErr {
    RpcErr::new("not_authorized", 4, msg)
}

/// Normalize path-valued scope keys (`root`, `under`) on directory-rooted
/// reagents (`file`, `sight`) before coverage comparison (hunt #8).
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
mod store;
mod visibility;

pub(crate) use store::{
    key_conflict_in, principal_exists, principal_row_in, principal_upsert_in, LocalPrincipalSpec,
    PrincipalCache, PrincipalRow, PRINCIPALS_SCHEMA,
};
pub(crate) use visibility::SqlVisibility;
