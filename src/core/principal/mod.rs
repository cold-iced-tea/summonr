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
#[cfg(test)]
use crate::ritual::Grant;
use crate::rpc::RpcErr;
use std::cell::RefCell;
use std::os::unix::net::UnixStream;

pub(crate) use summonr_authority::principal::{
    Act, AuthErr, EffectivePrincipal, PrincipalId, PrincipalRow, VisibilityCheck,
};
pub(super) use summonr_authority::principal::normalize_grant;

impl From<AuthErr> for RpcErr {
    fn from(e: AuthErr) -> Self {
        match e {
            AuthErr::Denied(m) => RpcErr::new("not_authorized", 4, m),
            AuthErr::NotFound(m) => RpcErr::not_found(m),
        }
    }
}

impl Core {
    /// Normalize an audit actor string such as `operator:alice(agent_runner)`
    /// into its canonical actor id `operator:alice`.
    pub(super) fn normalize_actor_id(raw: &str) -> String {
        summonr_authority::principal::normalize_actor_id(raw)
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

pub(super) fn deny(msg: impl Into<String>) -> RpcErr {
    RpcErr::new("not_authorized", 4, msg)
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
    PrincipalCache, PRINCIPALS_SCHEMA,
};
pub(crate) use visibility::SqlVisibility;
