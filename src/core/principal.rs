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
use crate::keys::PublicKey;
use crate::ritual::{has_directory_roots, normalize_grant_path, Floor, Grant, Step};
use crate::rpc::RpcErr;
use rusqlite::{params, OptionalExtension};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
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

type OpCheckCache = HashMap<(PrincipalId, String, bool), Result<Rc<OpCheck>, RpcErr>>;
type StoredGrantCache = HashMap<PrincipalId, Result<Rc<StoredGrantCheck>, RpcErr>>;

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

struct OpCheckCacheGuard {
    prev: Option<OpCheckCache>,
}

impl OpCheckCacheGuard {
    fn enter() -> Self {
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
    static AUTHORIZE_CALLS: std::sync::atomic::AtomicUsize =
        const { std::sync::atomic::AtomicUsize::new(0) };
    static LAST_WARD_PRINCIPAL: RefCell<Option<Option<PrincipalId>>> = const { RefCell::new(None) };
    static CAPTURED_GRANT_ATOMS: RefCell<Vec<Vec<Grant>>> = const { RefCell::new(Vec::new()) };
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
#[allow(dead_code)] // Consumed by Tasks 4-7 and tests.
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

/// Normalize path-valued scope keys (`root`, `under`) on directory-rooted
/// reagents (`file`, `sight`) before coverage comparison (hunt #8). Non-file
/// reagents are returned unchanged so `normalize_grant` and `Grant::covers`
/// share the exact same per-reagent rule.
fn normalize_grant(need: &Grant) -> Grant {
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
            if !matches!(who, PrincipalId::Owner) && super::is_path(ritual) {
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
        let eff_prior = if prior_rows.is_empty() {
            None
        } else {
            let max_hold = prior_rows
                .iter()
                .map(|r| r.hold)
                .max()
                .unwrap_or(Floor::Never);
            let all_open = prior_rows.iter().all(|r| r.open_targets);
            Some((max_hold, all_open))
        };
        let is_write = crate::reagent::is_write_effect(Some(&self.cfg), &atom.reagent, &atom.action);
        let lowers_floor = match eff_prior {
            Some((eff_hold, _)) => eff_hold > atom.hold,
            None => is_write && atom.hold == Floor::Never,
        };
        let opens_targets = atom.open_targets && !eff_prior.is_some_and(|(_, eff_open)| eff_open);
        Ok(lowers_floor || opens_targets)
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
            Act::Pact { .. } => Err(deny("unsigned agent may not use pacts")),
            Act::Save { .. } => Err(deny("unsigned agent may not save rituals")),
            Act::Grant { .. } => Err(deny("unsigned agent may not manage grants")),
            Act::GrantStored { .. } => unreachable!("Act::GrantStored is handled in Core::authorize"),
            Act::Op { .. } => unreachable!("Act::Op is handled in Core::authorize"),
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
            super::pacts::terms_of(&db, &id)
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
        if crate::pact::expires_ms(&terms.expires).map_or(true, |e| super::now_ms() > e) {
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
                    super::pacts::terms_of(&db, &id)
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
                    super::pacts::terms_of(&db, &id)
                        .map_err(|_| RpcErr::not_found(format!("no pact `{name}`")))?
                };
                if !self.key_is_party_to_terms(&conn_key, &terms) {
                    return Err(RpcErr::not_found(format!("no pact `{name}`")));
                }
                if !matches!(state.as_str(), "offered" | "agreed") {
                    return Err(deny(format!("pact `{name}` is {state}, not offered or agreed")));
                }
                if crate::pact::expires_ms(&terms.expires).map_or(true, |e| super::now_ms() > e) {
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
            Act::Save { .. }
            | Act::Grant { .. }
            | Act::Pact { .. }
            | Act::Attune { .. }
            | Act::ReadPath { .. } => Err(deny(format!(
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
}

enum StoredGrantCheck {
    AllowAll,
    OrgChain(Vec<crate::charter::Charter>),
}

/// Audit context for `Core::authorize_op_grants`.
pub(crate) struct OpAuditCtx<'a> {
    pub(crate) summon: &'a str,
    pub(crate) ritual: &'a str,
    pub(crate) step: &'a str,
    pub(crate) petition: Option<&'a str>,
    pub(crate) emit_event: bool,
}

enum OpCheck {
    AllowAll,
    OrgChain(Vec<crate::charter::Charter>),
    Rbac(super::rbac::ActorContext),
    PactGrants {
        name: String,
        standing: Vec<Grant>,
        agreer: Box<OpCheck>,
    },
}
