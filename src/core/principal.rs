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

    fn org_active(&self) -> Result<bool, RpcErr> {
        match self.org_mode() {
            Ok(OrgMode::Active) => Ok(true),
            Ok(OrgMode::Off | OrgMode::Initialized) => Ok(false),
            Err(e) => Err(deny(format!("org state unavailable: {e}"))),
        }
    }

    pub(super) fn operator_role_by_name(&self, name: &str) -> Option<OperatorRole> {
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

    /// Whether `who` may see a summon/epitaph/fence belonging to `summon_principal`
    /// (decided through `Core::authorize`).
    pub(crate) fn visible_to(&self, who: &PrincipalId, summon_principal: &PrincipalId) -> bool {
        self.authorize(
            who,
            &Act::See {
                subject: summon_principal,
                petition: false,
            },
        )
        .is_ok()
    }

    /// Fast-path check for whether `who` sees all rows (Owner or holds an
    /// `audit_*` RPC), reusing `VisibilityCacheGuard` when active.
    pub(crate) fn can_see_all(&self, who: &PrincipalId) -> bool {
        matches!(
            self.cached_visibility_check(who).as_deref(),
            Ok(VisibilityCheck::SeeAll)
        )
    }

    /// Fast-path check for whether `who` sees all petitions (Owner, holds an
    /// `audit_*` RPC, or holds `petition_decide`), reusing
    /// `VisibilityCacheGuard` when active.
    pub(crate) fn can_see_all_petitions(&self, who: &PrincipalId) -> bool {
        matches!(
            self.cached_visibility_check(who).as_deref(),
            Ok(VisibilityCheck::SeeAll | VisibilityCheck::Subset { all_petitions: true, .. })
        )
    }

    fn cached_visibility_check(&self, who: &PrincipalId) -> Result<Rc<VisibilityCheck>, RpcErr> {
        let cached: Option<Result<Rc<VisibilityCheck>, RpcErr>> = VISIBILITY_CACHE.with(|c| {
            c.borrow()
                .as_ref()
                .and_then(|map| map.get(who).cloned())
        });
        match cached {
            Some(res) => res,
            None => {
                let computed = self.prepare_visibility_check(who).map(Rc::new);
                VISIBILITY_CACHE.with(|c| {
                    if let Some(map) = c.borrow_mut().as_mut() {
                        map.insert(who.clone(), computed.clone());
                    }
                });
                computed
            }
        }
    }

    fn authorize_see(
        &self,
        who: &PrincipalId,
        subject: &PrincipalId,
        petition: bool,
    ) -> Result<(), RpcErr> {
        let check = self.cached_visibility_check(who)?;
        match check.as_ref() {
            VisibilityCheck::SeeAll => Ok(()),
            VisibilityCheck::Subset {
                principals,
                all_petitions,
            } => {
                if (petition && *all_petitions) || principals.contains(subject) {
                    Ok(())
                } else {
                    Err(deny(format!(
                        "`{who}` may not view rows belonging to `{subject}`"
                    )))
                }
            }
        }
    }

    fn prepare_visibility_check(&self, who: &PrincipalId) -> Result<VisibilityCheck, RpcErr> {
        match who {
            PrincipalId::Owner | PrincipalId::Agent => Ok(VisibilityCheck::SeeAll),
            PrincipalId::Pact(name) => Ok(VisibilityCheck::Subset {
                principals: HashSet::from([PrincipalId::Pact(name.clone())]),
                all_petitions: false,
            }),
            PrincipalId::Familiar(name) => {
                if self.familiar_allowed_by_name(name).is_none() {
                    return Err(deny(format!("familiar `{name}` is not active")));
                }
                if self.org_active()? {
                    let principal = format!("familiar:{name}");
                    self.org_chain_live(&principal).map_err(deny)?;
                }
                Ok(VisibilityCheck::Subset {
                    principals: HashSet::from([PrincipalId::Familiar(name.clone())]),
                    all_petitions: false,
                })
            }
            PrincipalId::Operator(name) => {
                let Some(role) = self.operator_role_by_name(name) else {
                    return Err(deny(format!("operator `{name}` is not active")));
                };
                let org_active = self.org_active()?;
                let (see_all, all_petitions) = if org_active {
                    let principal = format!("operator:{name}");
                    let chain = {
                        let db = self.db.lock().unwrap();
                        Self::org_chain_live_in(&db, &principal).map_err(deny)?
                    };
                    let allows_rpc = |m: &str| {
                        (role == OperatorRole::Summoner || role.allows(m))
                            && Self::org_scope_allows(&chain, OrgPerm::Rpc(m)).is_ok()
                    };
                    let has_audit = ["audit_list", "audit_verify", "audit_export", "audit_prune"]
                        .iter()
                        .any(|m| allows_rpc(m));
                    (has_audit, allows_rpc("petition_decide"))
                } else {
                    let has_audit = ["audit_list", "audit_verify", "audit_export", "audit_prune"]
                        .iter()
                        .any(|m| role.allows(m));
                    (has_audit, role.allows("petition_decide"))
                };
                if see_all {
                    return Ok(VisibilityCheck::SeeAll);
                }

                // Collect `who` and its entire subtree via `operators.parent`,
                // `familiars.owner`, and `pacts.agreed_by` in one DB lock.
                let mut visible_ops: HashSet<String> = HashSet::from([name.clone()]);
                let mut principals: HashSet<PrincipalId> =
                    HashSet::from([PrincipalId::Operator(name.clone())]);
                {
                    let db = self.db.lock().unwrap();
                    let op_edges: Vec<(String, String)> = db
                        .prepare("SELECT name, parent FROM operators WHERE parent IS NOT NULL")
                        .and_then(|mut st| {
                            let rows = st.query_map([], |r| {
                                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                            })?;
                            rows.collect::<rusqlite::Result<Vec<_>>>()
                        })
                        .unwrap_or_default();
                    let mut changed = true;
                    while changed {
                        changed = false;
                        for (child, parent) in &op_edges {
                            let p_name = parent.strip_prefix("operator:").unwrap_or(parent);
                            if visible_ops.contains(p_name) && visible_ops.insert(child.clone()) {
                                principals.insert(PrincipalId::Operator(child.clone()));
                                changed = true;
                            }
                        }
                    }
                    let fam_edges: Vec<(String, String)> = db
                        .prepare("SELECT name, owner FROM familiars WHERE owner IS NOT NULL")
                        .and_then(|mut st| {
                            let rows = st.query_map([], |r| {
                                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                            })?;
                            rows.collect::<rusqlite::Result<Vec<_>>>()
                        })
                        .unwrap_or_default();
                    for (fam, owner) in fam_edges {
                        let o_name = owner.strip_prefix("operator:").unwrap_or(&owner);
                        if visible_ops.contains(o_name) {
                            principals.insert(PrincipalId::Familiar(fam));
                        }
                    }
                    let pact_edges: Vec<(String, String)> = db
                        .prepare("SELECT name, agreed_by FROM pacts WHERE agreed_by IS NOT NULL")
                        .and_then(|mut st| {
                            let rows = st.query_map([], |r| {
                                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                            })?;
                            rows.collect::<rusqlite::Result<Vec<_>>>()
                        })
                        .unwrap_or_default();
                    for (pact_name, agreed_by) in pact_edges {
                        if let Some(agreer) = PrincipalId::parse(&agreed_by) {
                            if principals.contains(&agreer) {
                                principals.insert(PrincipalId::Pact(pact_name));
                            }
                        }
                    }
                }
                Ok(VisibilityCheck::Subset {
                    principals,
                    all_petitions,
                })
            }
        }
    }

    /// Prepared SQL visibility predicate for `who` (reusing
    /// `VisibilityCacheGuard` when active) so list-style reads can filter in
    /// SQL with `LIMIT` kept and zero per-row DB lookups.
    pub(crate) fn sql_visibility(&self, who: &PrincipalId, petition: bool) -> SqlVisibility {
        match self.cached_visibility_check(who).as_deref() {
            Ok(VisibilityCheck::SeeAll) => SqlVisibility::All,
            Ok(VisibilityCheck::Subset {
                principals,
                all_petitions,
            }) => {
                if petition && *all_petitions {
                    return SqlVisibility::All;
                }
                let mut ids: Vec<String> = principals.iter().map(ToString::to_string).collect();
                ids.sort();
                let familiar_name = match who {
                    PrincipalId::Familiar(name) => Some(name.clone()),
                    _ => None,
                };
                SqlVisibility::Principals { ids, familiar_name }
            }
            Err(_) => SqlVisibility::None,
        }
    }

    /// Resolve the canonical `PrincipalId` of a summon row, walking `parent`
    /// links to the root if needed (bounded at 64 hops, like `owner_of`).
    /// Falls back to `familiar` only when `principal_id` is `NULL` (fail-closed
    /// for non-`SeeAll` viewers; used for pre-migration / raw test fixture rows).
    pub(crate) fn summon_principal_of(&self, summon: &str) -> Option<PrincipalId> {
        let db = self.db.lock().unwrap();
        Self::summon_principal_in(&db, summon)
    }

    pub(crate) fn summon_principal_in(
        db: &rusqlite::Connection,
        summon: &str,
    ) -> Option<PrincipalId> {
        let mut cur = summon.to_string();
        for _ in 0..64 {
            let (parent, pid, fam): (Option<String>, Option<String>, Option<String>) = db
                .query_row(
                    "SELECT parent, principal_id, familiar FROM summons WHERE id=?1",
                    params![cur],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .ok()
                .flatten()?;
            if let Some(raw) = pid {
                return PrincipalId::parse(&raw);
            }
            match parent.filter(|p| !p.is_empty()) {
                Some(p) => cur = p,
                None => {
                    return match fam.as_deref() {
                        None | Some("") => Some(PrincipalId::Owner),
                        Some(raw) => PrincipalId::parse(&Core::normalize_actor_id(raw)),
                    };
                }
            }
        }
        None
    }

    /// Resolve `(pid_present, principal_id, on_behalf, root_familiar)` for a
    /// summon by walking `parent` to the root (bounded at 64 hops). Used so
    /// single-owner familiars see a run iff its root's `familiar` column is
    /// `familiar:F`/`F`, or `principal_id` or `on_behalf` is `familiar:F` (I2),
    /// while non-familiar viewers fail closed if `principal_id` is present but
    /// unparseable.
    fn summon_subjects_in(db: &rusqlite::Connection, summon: &str) -> Option<SummonSubjects> {
        let mut cur = summon.to_string();
        for _ in 0..64 {
            let (parent, pid, ob, fam): (
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            ) = db
                .query_row(
                    "SELECT parent, principal_id, on_behalf, familiar FROM summons WHERE id=?1",
                    params![cur],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .ok()
                .flatten()?;
            match parent.filter(|p| !p.is_empty()) {
                Some(p) => cur = p,
                None => {
                    let pid_present = pid.is_some();
                    let p_id = pid.as_deref().and_then(PrincipalId::parse);
                    let ob_id = ob.as_deref().and_then(PrincipalId::parse);
                    let fam_id = match fam.as_deref() {
                        None | Some("") => {
                            if !pid_present {
                                Some(PrincipalId::Owner)
                            } else {
                                None
                            }
                        }
                        Some(raw) => PrincipalId::parse(&Core::normalize_actor_id(raw)).or_else(
                            || {
                                super::familiars::valid_name(raw)
                                    .ok()
                                    .map(|()| PrincipalId::Familiar(raw.to_string()))
                            },
                        ),
                    };
                    return Some(SummonSubjects {
                        pid_present,
                        pid: p_id,
                        ob: ob_id,
                        fam: fam_id,
                    });
                }
            }
        }
        None
    }

    /// Whether `who` may see summon `summon_id` (routed through `Core::authorize`).
    /// For a `Familiar` viewer, matches the old `owner_of` rule: visible if the
    /// root's `familiar` column is `F`, or `principal_id` or `on_behalf` is `familiar:F`.
    pub(crate) fn summon_visible_to(
        &self,
        who: &PrincipalId,
        summon_id: &str,
        petition: bool,
    ) -> bool {
        let subjects = {
            let db = self.db.lock().unwrap();
            Self::summon_subjects_in(&db, summon_id)
        };
        let Some(SummonSubjects {
            pid_present,
            pid,
            ob,
            fam,
        }) = subjects
        else {
            return if petition {
                self.can_see_all_petitions(who)
            } else {
                self.can_see_all(who)
            };
        };
        if matches!(who, PrincipalId::Familiar(_)) {
            for candidate in [pid, ob, fam].into_iter().flatten() {
                if self
                    .authorize(
                        who,
                        &Act::See {
                            subject: &candidate,
                            petition,
                        },
                    )
                    .is_ok()
                {
                    return true;
                }
            }
            return false;
        }
        // If `principal_id` is present on the root row, never fall back to
        // `familiar` when it fails to parse (fail closed).
        let subject = if pid_present { pid } else { fam };
        match subject {
            Some(subject) => self
                .authorize(
                    who,
                    &Act::See {
                        subject: &subject,
                        petition,
                    },
                )
                .is_ok(),
            None => {
                if petition {
                    self.can_see_all_petitions(who)
                } else {
                    self.can_see_all(who)
                }
            }
        }
    }
    /// Whether `who` may see a record owned by `owner_raw` (canonical
    /// `PrincipalId` string, or empty string for Owner when `empty_is_owner` is
    /// true). Missing or unparseable owners are visible only to `can_see_all`.
    pub(crate) fn principal_visible_to(
        &self,
        who: &PrincipalId,
        owner_raw: Option<&str>,
        empty_is_owner: bool,
    ) -> bool {
        let subject = match owner_raw {
            Some("") if empty_is_owner => Some(PrincipalId::Owner),
            Some(s) if !s.is_empty() => PrincipalId::parse(s).or_else(|| {
                PrincipalId::parse(&Core::normalize_actor_id(s))
            }),
            _ => None,
        };
        match subject {
            Some(ref s) => self
                .authorize(
                    who,
                    &Act::See {
                        subject: s,
                        petition: false,
                    },
                )
                .is_ok(),
            None => self.can_see_all(who),
        }
    }
}

struct SummonSubjects {
    pid_present: bool,
    pid: Option<PrincipalId>,
    ob: Option<PrincipalId>,
    fam: Option<PrincipalId>,
}

pub(crate) enum SqlVisibility {
    All,
    Principals {
        ids: Vec<String>,
        familiar_name: Option<String>,
    },
    None,
}

impl SqlVisibility {
    /// Build a parameterized SQL predicate matching a canonical `PrincipalId`
    /// column (e.g. `rites.starter`, `jobs.creator`).
    pub(crate) fn principal_column_clause(
        &self,
        col: &str,
        start_idx: usize,
    ) -> (String, Vec<String>) {
        match self {
            Self::All => ("1=1".to_string(), Vec::new()),
            Self::None => ("0=1".to_string(), Vec::new()),
            Self::Principals { ids, .. } => {
                if ids.is_empty() {
                    return ("0=1".to_string(), Vec::new());
                }
                let placeholders: Vec<String> = (0..ids.len())
                    .map(|i| format!("?{}", start_idx + i))
                    .collect();
                (format!("{col} IN ({})", placeholders.join(", ")), ids.clone())
            }
        }
    }

    /// Build a parameterized SQL predicate against a `summons` table alias
    /// (e.g. `""` for bare `FROM summons` or `"s."` for aliased `FROM summons s`),
    /// returning `(sql_fragment, bound_params)` where placeholders start at
    /// `start_idx` (1-based `?N`).
    pub(crate) fn summon_sql_clause(&self, alias: &str, start_idx: usize) -> (String, Vec<String>) {
        // Always qualify the outer `summons.id` so the correlated CTE's inner
        // `FROM summons s_base` never shadows the outer row's `id`.
        let id_expr = if alias.is_empty() {
            "summons.id".to_string()
        } else {
            format!("{alias}id")
        };
        self.summon_sql_clause_with_id(alias, &id_expr, start_idx)
    }

    /// Same as `summon_sql_clause`, with an explicit expression for the summon's
    /// id column (e.g. `"s_id"` inside a subquery projection).
    pub(crate) fn summon_sql_clause_with_id(
        &self,
        alias: &str,
        id_expr: &str,
        start_idx: usize,
    ) -> (String, Vec<String>) {
        match self {
            Self::All => ("1=1".to_string(), Vec::new()),
            Self::None => ("0=1".to_string(), Vec::new()),
            Self::Principals {
                ids,
                familiar_name: Some(fname),
            } => {
                let canon = format!("familiar:{fname}");
                let p1 = start_idx;
                let p2 = start_idx + 1;
                // Match `owner_of` exactly: check this row's `principal_id` /
                // `on_behalf`, or walk `parent` to the root summon (bounded at
                // 64 hops) and check the root's `familiar` column.
                let clause = format!(
                    "({alias}principal_id = ?{p1} OR {alias}on_behalf = ?{p1} OR EXISTS (\
                     WITH RECURSIVE anc(id, parent, fam, depth) AS (\
                     SELECT s_base.id, s_base.parent, s_base.familiar, 0 FROM summons s_base WHERE s_base.id = {id_expr} \
                     UNION ALL \
                     SELECT s0.id, s0.parent, s0.familiar, anc.depth + 1 \
                     FROM summons s0 JOIN anc ON s0.id = anc.parent \
                     WHERE anc.parent IS NOT NULL AND anc.parent != '' AND anc.depth < 64\
                     ) SELECT 1 FROM anc WHERE (parent IS NULL OR parent = '') AND fam IN (?{p1}, ?{p2})))"
                );
                let _ = ids;
                (clause, vec![canon, fname.clone()])
            }
            Self::Principals {
                ids,
                familiar_name: None,
            } => {
                if ids.is_empty() {
                    return ("0=1".to_string(), Vec::new());
                }
                let placeholders: Vec<String> = (0..ids.len())
                    .map(|i| format!("?{}", start_idx + i))
                    .collect();
                let list = placeholders.join(", ");
                let clause = format!(
                    "({alias}principal_id IN ({list}) OR ({alias}principal_id IS NULL AND {alias}familiar IN ({list})))"
                );
                (clause, ids.clone())
            }
        }
    }
}

enum VisibilityCheck {
    SeeAll,
    Subset {
        principals: HashSet<PrincipalId>,
        all_petitions: bool,
    },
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
