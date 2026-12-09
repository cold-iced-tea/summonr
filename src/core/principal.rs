//! Canonical principal identifiers and per-request principal identity.
//!
//! Every request entering the core resolves to exactly one `PrincipalId`,
//! carried on the handling thread by `PrincipalGuard` (next to
//! `audit::ActorGuard`). Connection facts (uid, pid, socket) stay audit
//! context and are never principal identity.
use super::audit;
use crate::rpc::RpcErr;
use std::cell::RefCell;
use std::fmt;
use std::os::unix::net::UnixStream;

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
