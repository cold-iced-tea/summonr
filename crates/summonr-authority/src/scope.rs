//! Unified principal scope types, pattern/path containment & meet algebra,
//! and named scope templates.
//!
//! Pure code with no I/O. Every containment and meet decision is exact;
//! malformed patterns are refused rather than guessed.
//!
//! `Scope` holds the three fields carried inside signed `Charter` envelopes
//! (`rituals`, `grants`, `rpc`). `LocalScope` holds owner-only local fields
//! (`pacts`, `providers`, `paths`, and optional `op_effect`) stored alongside
//! `Scope` in the `principals` table so signed charter payloads remain
//! byte-identical.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use summonr_ritual::ritual;

/// RPC methods an unsigned anonymous `Agent` (`caller: "agent"`, e.g. MCP)
/// may call.
pub const AGENT_RPC_METHODS: &[&str] = &[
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
    "petition_explain",
    "fence_list",
    "compile",
    "drill_inline",
    "drill_draft",
    "propose_ritual",
    "transmutation_candidates",
    "cantrip_learn",
    "cantrip_list",
    "cantrip_cast",
    "cantrip_forget",
    "cantrip_stage_cutover",
    "familiar_arbitrate",
    "attune.probe",
];

/// RPC methods available on the familiar channel surface (plus `"ping"`).
pub const FAMILIAR_RPC_METHODS: &[&str] = &[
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
    "petition_explain",
    "fence_list",
    "compile",
    "drill_inline",
    "drill_draft",
    "propose_ritual",
    "transmutation_candidates",
    "cantrip_learn",
    "cantrip_list",
    "cantrip_cast",
    "cantrip_forget",
    "cantrip_stage_cutover",
    "familiar_arbitrate",
    "pact_list",
    "pact_show",
    "pact_call",
    "pact_call_status",
    "attune.probe",
];

/// Read-only RPC methods shared across operator templates.
pub const READ_ONLY_RPCS: &[&str] = &[
    "ping",
    "identity",
    "rituals",
    "ritual_read",
    "contract",
    "transmutation_candidates",
    "cantrip_list",
    "tools",
    "get",
    "wait",
    "events",
    "list",
    "petitions",
    "petition_explain",
    "fence_list",
    "familiar_list",
    "familiar_arbitrate",
    "peer_list",
    "pool_list",
    "pool_draws",
    "operator_list",
    "org_tree",
    "scope_show",
    "pact_list",
    "pact_show",
    "pact_history",
    "pact_call_status",
    "reliquary_list",
    "reliquary_show",
    "rite_list",
    "rite_show",
    "rite_events",
    "epitaph_get",
    "epitaph_export",
    "epitaph_prove",
    "chain_head",
    "chain_verify",
    "audit_list",
    "audit_verify",
    "audit_export",
    "witness_list",
    "witness_compare",
    "job_status",
    "job_item",
    "session_list",
    "session_get",
];

/// Canonical list of all named scope templates.
#[cfg(test)]
pub const TEMPLATE_NAMES: &[&str] = &[
    "admin",
    "author",
    "policy_author",
    "agent_runner",
    "security_admin",
    "reviewer",
    "auditor",
    "summoner",
    "member",
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    /// Ritual names or prefix patterns (e.g. `"repo-*"`, `"*"`).
    #[serde(default)]
    pub rituals: Vec<String>,
    /// Reagent grant patterns the principal may hold or delegate.
    #[serde(default)]
    pub grants: Vec<GrantPattern>,
    /// RPC method names or prefix patterns (e.g. `"petition_*"`, `"*"`).
    #[serde(default)]
    pub rpc: Vec<String>,
}

/// Owner-only local scope fields stored in `principals.local_scope_json`
/// (separate from signed `Charter.scope` in v1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalScope {
    /// Pact names or prefix patterns the principal may call under.
    #[serde(default)]
    pub pacts: Vec<String>,
    /// Model provider names or prefix patterns the principal may attune/probe.
    #[serde(default)]
    pub providers: Vec<String>,
    /// Host directory roots the core may read/write on this principal's behalf.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Optional local effect ceiling on reagent execution (`None` = unrestricted,
    /// `Some("read")` = read-only ops and no model calls, `Some("none")` = no
    /// non-pure ops and no model calls).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_effect: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantPattern {
    pub ritual: String,
    pub reagent: String,
    pub action: String,
    #[serde(default)]
    pub on: BTreeMap<String, String>,
    #[serde(default)]
    pub into: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pattern<'a> {
    Any,
    Prefix(&'a str),
    Exact(&'a str),
}

fn parse_pattern(p: &str) -> Option<Pattern<'_>> {
    if p.is_empty() {
        return None;
    }
    if p == "*" {
        return Some(Pattern::Any);
    }
    if let Some(prefix) = p.strip_suffix('*') {
        if prefix.is_empty() || prefix.contains('*') {
            return None;
        }
        return Some(Pattern::Prefix(prefix));
    }
    if p.contains('*') {
        return None;
    }
    Some(Pattern::Exact(p))
}

/// Whether pattern `have` covers pattern or name `want`.
///
/// Exact containment: `exact ⊂ prefix* ⊂ *`. Empty strings and mid-string
/// wildcards are refused (`false`).
pub fn pattern_covers(have: &str, want: &str) -> bool {
    let (Some(h), Some(w)) = (parse_pattern(have), parse_pattern(want)) else {
        return false;
    };
    match (h, w) {
        (Pattern::Any, _) => true,
        (Pattern::Prefix(hp), Pattern::Prefix(wp) | Pattern::Exact(wp)) => wp.starts_with(hp),
        (Pattern::Exact(he), Pattern::Exact(we)) => he == we,
        (Pattern::Prefix(_), Pattern::Any) | (Pattern::Exact(_), Pattern::Any | Pattern::Prefix(_)) => false,
    }
}

/// Greatest lower bound (intersection) of two name patterns, or `None` if
/// disjoint or malformed.
pub fn pattern_meet(a: &str, b: &str) -> Option<String> {
    let (pa, pb) = (parse_pattern(a)?, parse_pattern(b)?);
    match (pa, pb) {
        (Pattern::Any, _) => Some(b.to_string()),
        (_, Pattern::Any) => Some(a.to_string()),
        (Pattern::Prefix(ap), Pattern::Prefix(bp)) => {
            if ap.starts_with(bp) {
                Some(a.to_string())
            } else if bp.starts_with(ap) {
                Some(b.to_string())
            } else {
                None
            }
        }
        (Pattern::Prefix(ap), Pattern::Exact(be)) => be.starts_with(ap).then(|| b.to_string()),
        (Pattern::Exact(ae), Pattern::Prefix(bp)) => ae.starts_with(bp).then(|| a.to_string()),
        (Pattern::Exact(ae), Pattern::Exact(be)) => (ae == be).then(|| a.to_string()),
    }
}

fn valid_path_entry(p: &str) -> bool {
    if p.is_empty() || p.trim().is_empty() {
        return false;
    }
    if p == "*" {
        return true;
    }
    if p.contains('*') || p.contains('\\') {
        return false;
    }
    !p.split('/').any(|seg| seg == "..")
}

/// Normalize a host path or directory scope entry (preserving `"*"`).
pub fn normalize_path_pattern(p: &str) -> Option<String> {
    if !valid_path_entry(p) || p.contains('\0') {
        return None;
    }
    if p == "*" {
        return Some("*".to_string());
    }
    let parts: Vec<&str> = p
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect();
    if p.starts_with('/') {
        if parts.is_empty() {
            Some("/".to_string())
        } else {
            Some(format!("/{}", parts.join("/")))
        }
    } else if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Whether directory/path pattern `have` covers `want` (after path
/// normalization: trailing slashes, `//`, `.`). `..` segments are refused.
pub fn path_pattern_covers(have: &str, want: &str) -> bool {
    let (Some(h), Some(w)) = (normalize_path_pattern(have), normalize_path_pattern(want)) else {
        return false;
    };
    if h == "*" {
        return true;
    }
    if w == "*" {
        return false;
    }
    if h == w {
        return true;
    }
    if h == "/" {
        return w.starts_with('/');
    }
    w.strip_prefix(&h)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Greatest lower bound of two host path patterns, or `None` if disjoint.
pub fn path_pattern_meet(a: &str, b: &str) -> Option<String> {
    let (na, nb) = (normalize_path_pattern(a)?, normalize_path_pattern(b)?);
    if path_pattern_covers(&na, &nb) {
        Some(nb)
    } else if path_pattern_covers(&nb, &na) {
        Some(na)
    } else {
        None
    }
}

fn meet_pattern_lists(a: &[String], b: &[String]) -> Vec<String> {
    let mut raw = Vec::new();
    for x in a {
        for y in b {
            if let Some(m) = pattern_meet(x, y) {
                if !raw.contains(&m) {
                    raw.push(m);
                }
            }
        }
    }
    // Drop entries already covered by another strictly-or-equally general entry.
    let mut out: Vec<String> = Vec::new();
    for (i, cand) in raw.iter().enumerate() {
        let covered_by_other = raw
            .iter()
            .enumerate()
            .any(|(j, other)| i != j && pattern_covers(other, cand) && (other != cand || j < i));
        if !covered_by_other {
            out.push(cand.clone());
        }
    }
    out
}

fn meet_path_lists(a: &[String], b: &[String]) -> Vec<String> {
    let mut raw = Vec::new();
    for x in a {
        for y in b {
            if let Some(m) = path_pattern_meet(x, y) {
                if !raw.contains(&m) {
                    raw.push(m);
                }
            }
        }
    }
    let mut out: Vec<String> = Vec::new();
    for (i, cand) in raw.iter().enumerate() {
        let covered_by_other = raw.iter().enumerate().any(|(j, other)| {
            i != j && path_pattern_covers(other, cand) && (other != cand || j < i)
        });
        if !covered_by_other {
            out.push(cand.clone());
        }
    }
    out
}

impl GrantPattern {
    /// Wildcard grant pattern covering every ritual, reagent, and action.
    pub fn all() -> Self {
        Self {
            ritual: "*".into(),
            reagent: "*".into(),
            action: "*".into(),
            on: BTreeMap::new(),
            into: BTreeMap::new(),
        }
    }

    /// Whether this grant pattern covers `child` using exact pattern
    /// containment on names and `ritual::Grant::covers` on `on`/`into`.
    pub fn covers(&self, child: &GrantPattern) -> bool {
        if !pattern_covers(&self.ritual, &child.ritual)
            || !pattern_covers(&self.reagent, &child.reagent)
            || !pattern_covers(&self.action, &child.action)
        {
            return false;
        }
        let have = ritual::Grant {
            reagent: child.reagent.clone(),
            action: child.action.clone(),
            on: self.on.clone(),
            into: self.into.clone(),
            ..Default::default()
        };
        let want = ritual::Grant {
            reagent: child.reagent.clone(),
            action: child.action.clone(),
            on: child.on.clone(),
            into: child.into.clone(),
            ..Default::default()
        };
        have.covers(&want)
    }

    /// Greatest lower bound of two grant patterns, or `None` if disjoint.
    pub fn meet(&self, other: &GrantPattern) -> Option<GrantPattern> {
        let ritual = pattern_meet(&self.ritual, &other.ritual)?;
        let reagent = pattern_meet(&self.reagent, &other.reagent)?;
        let action = pattern_meet(&self.action, &other.action)?;
        let on = ritual::meet_scope_maps(&reagent, true, &self.on, &other.on)?;
        let into = ritual::meet_scope_maps(&reagent, false, &self.into, &other.into)?;
        Some(GrantPattern {
            ritual,
            reagent,
            action,
            on,
            into,
        })
    }

    fn allows(&self, ritual_name: &str, need: &ritual::Grant) -> bool {
        !ritual_name.contains('*')
            && pattern_covers(&self.ritual, ritual_name)
            && self.allows_operation(need)
    }

    fn allows_operation(&self, need: &ritual::Grant) -> bool {
        if need.reagent.contains('*')
            || need.action.contains('*')
            || !pattern_covers(&self.reagent, &need.reagent)
            || !pattern_covers(&self.action, &need.action)
        {
            return false;
        }
        let have = ritual::Grant {
            reagent: need.reagent.clone(),
            action: need.action.clone(),
            on: self.on.clone(),
            into: self.into.clone(),
            ..Default::default()
        };
        have.covers(need)
    }
}

impl Scope {
    /// Wildcard scope covering every ritual, grant, and RPC method.
    pub fn all() -> Self {
        Self {
            rituals: vec!["*".into()],
            grants: vec![GrantPattern::all()],
            rpc: vec!["*".into()],
        }
    }

    /// Whether every entry in `child` is covered by `self`.
    /// Returns `Err` naming the first uncovered entry.
    pub fn contains(&self, child: &Scope) -> Result<(), String> {
        for r in &child.rituals {
            if !self.rituals.iter().any(|p| pattern_covers(p, r)) {
                return Err(format!("ritual `{r}` is not covered by parent scope"));
            }
        }
        for g in &child.grants {
            if !self.grants.iter().any(|p| p.covers(g)) {
                return Err(format!(
                    "grant `{}` (`{}.{}`) is not covered by parent scope",
                    g.ritual, g.reagent, g.action
                ));
            }
        }
        for m in &child.rpc {
            if !self.rpc.iter().any(|p| pattern_covers(p, m)) {
                return Err(format!("rpc `{m}` is not covered by parent scope"));
            }
        }
        Ok(())
    }

    /// Greatest lower bound (intersection) of two scopes.
    pub fn meet(&self, other: &Scope) -> Scope {
        let rituals = meet_pattern_lists(&self.rituals, &other.rituals);
        let rpc = meet_pattern_lists(&self.rpc, &other.rpc);
        let mut raw_grants = Vec::new();
        for a in &self.grants {
            for b in &other.grants {
                if let Some(m) = a.meet(b) {
                    if !raw_grants.contains(&m) {
                        raw_grants.push(m);
                    }
                }
            }
        }
        let mut grants = Vec::new();
        for (i, cand) in raw_grants.iter().enumerate() {
            let covered = raw_grants
                .iter()
                .enumerate()
                .any(|(j, other)| i != j && other.covers(cand) && (other != cand || j < i));
            if !covered {
                grants.push(cand.clone());
            }
        }
        Scope {
            rituals,
            grants,
            rpc,
        }
    }

    pub fn allows_ritual(&self, ritual: &str) -> bool {
        !ritual.contains('*') && self.rituals.iter().any(|p| pattern_covers(p, ritual))
    }

    pub fn allows_rpc(&self, method: &str) -> bool {
        !method.contains('*') && self.rpc.iter().any(|p| pattern_covers(p, method))
    }

    pub fn allows_grant(&self, ritual: &str, need: &ritual::Grant) -> bool {
        self.grants.iter().any(|g| g.allows(ritual, need))
    }

    pub fn allows_session_model(&self, need: &ritual::Grant) -> bool {
        self.rituals.iter().any(|p| p == "*")
            && self
                .grants
                .iter()
                .any(|g| g.ritual == "*" && g.allows_operation(need))
    }
}

fn effect_rank(effect: Option<&str>) -> Option<u8> {
    match effect {
        None => Some(2),
        Some("read") => Some(1),
        Some("none") => Some(0),
        Some(_) => None,
    }
}

fn rank_to_effect(rank: u8) -> Option<String> {
    match rank {
        2 => None,
        1 => Some("read".into()),
        _ => Some("none".into()),
    }
}

impl LocalScope {
    /// Wildcard local scope (owner root).
    pub fn all() -> Self {
        Self {
            pacts: vec!["*".into()],
            providers: vec!["*".into()],
            paths: vec!["*".into()],
            op_effect: None,
        }
    }

    /// Whether every local entry in `child` is covered by `self`.
    pub fn contains(&self, child: &LocalScope) -> Result<(), String> {
        for p in &child.pacts {
            if !self.pacts.iter().any(|h| pattern_covers(h, p)) {
                return Err(format!("pact `{p}` is not covered by parent local scope"));
            }
        }
        for pr in &child.providers {
            if !self.providers.iter().any(|h| pattern_covers(h, pr)) {
                return Err(format!(
                    "provider `{pr}` is not covered by parent local scope"
                ));
            }
        }
        for path in &child.paths {
            if !self.paths.iter().any(|h| path_pattern_covers(h, path)) {
                return Err(format!("path `{path}` is not covered by parent local scope"));
            }
        }
        let parent_rank = effect_rank(self.op_effect.as_deref())
            .ok_or_else(|| format!("invalid parent op_effect `{:?}`", self.op_effect))?;
        let child_rank = effect_rank(child.op_effect.as_deref())
            .ok_or_else(|| format!("invalid op_effect `{:?}`", child.op_effect))?;
        if child_rank > parent_rank {
            return Err("op_effect is wider than parent local scope".into());
        }
        Ok(())
    }

    /// Greatest lower bound (intersection) of two local scopes.
    pub fn meet(&self, other: &LocalScope) -> LocalScope {
        let pacts = meet_pattern_lists(&self.pacts, &other.pacts);
        let providers = meet_pattern_lists(&self.providers, &other.providers);
        let paths = meet_path_lists(&self.paths, &other.paths);
        let ra = effect_rank(self.op_effect.as_deref()).unwrap_or(0);
        let rb = effect_rank(other.op_effect.as_deref()).unwrap_or(0);
        LocalScope {
            pacts,
            providers,
            paths,
            op_effect: rank_to_effect(ra.min(rb)),
        }
    }

    pub fn allows_pact(&self, name: &str) -> bool {
        !name.contains('*') && self.pacts.iter().any(|p| pattern_covers(p, name))
    }

    pub fn allows_provider(&self, provider: &str) -> bool {
        !provider.contains('*') && self.providers.iter().any(|p| pattern_covers(p, provider))
    }

    pub fn allows_path(&self, path: &str) -> bool {
        !path.contains('*') && self.paths.iter().any(|p| path_pattern_covers(p, path))
    }

    pub fn allows_op_effect(&self, effect: &str) -> bool {
        if effect == "pure" {
            return true;
        }
        match self.op_effect.as_deref() {
            None => true,
            Some("read") => effect == "read",
            Some(_) => false,
        }
    }

    pub fn allows_model(&self) -> bool {
        self.op_effect.is_none()
    }
}

fn rpc_list(extra: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = READ_ONLY_RPCS.iter().map(|s| (*s).to_string()).collect();
    for m in extra {
        if !out.iter().any(|x| x == m) {
            out.push((*m).to_string());
        }
    }
    out
}

/// Default `(Scope, LocalScope)` for the unsigned anonymous `agent` principal.
pub fn agent_scope() -> (Scope, LocalScope) {
    (
        Scope {
            rituals: vec!["*".into()],
            grants: vec![GrantPattern::all()],
            rpc: AGENT_RPC_METHODS.iter().map(|s| (*s).to_string()).collect(),
        },
        LocalScope {
            pacts: Vec::new(),
            providers: vec!["*".into()],
            paths: Vec::new(),
            op_effect: None,
        },
    )
}

/// Default `(Scope, LocalScope)` for a freshly created non-chartered familiar.
pub fn familiar_scope(rituals: Vec<String>, pacts: Vec<String>, providers: Vec<String>) -> (Scope, LocalScope) {
    (
        Scope {
            rituals,
            grants: vec![GrantPattern::all()],
            rpc: FAMILIAR_RPC_METHODS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        },
        LocalScope {
            pacts,
            providers,
            paths: Vec::new(),
            op_effect: None,
        },
    )
}

/// Expand a named template into `(Scope, LocalScope)`.
///
/// The unified template set covers every role previously defined in
/// `OperatorRole` (`admin`, `author`, `policy_author`, `agent_runner`,
/// `security_admin`, `reviewer`, `auditor`, `summoner`) plus `member`.
pub fn template_bundle(name: &str) -> Result<(Scope, LocalScope), String> {
    match name {
        "admin" => Ok((
            Scope::all(),
            LocalScope {
                pacts: vec!["*".into()],
                providers: vec!["*".into()],
                paths: Vec::new(),
                op_effect: None,
            },
        )),
        "policy_author" => Ok((
            Scope {
                rituals: vec!["*".into()],
                grants: vec![GrantPattern::all()],
                rpc: rpc_list(&[
                    "inscribe",
                    "compile",
                    "rehearse",
                    "drill",
                    "drill_inline",
                    "drill_draft",
                    "assay",
                    "assay_compare",
                    "glean",
                    "experiment_sweep",
                    "experiment_judge",
                    "experiment_weigh",
                    "reliquary_publish",
                    "reliquary_retract",
                    "reliquary_export",
                    "rite_rehearse",
                ]),
            },
            LocalScope {
                pacts: Vec::new(),
                providers: Vec::new(),
                paths: Vec::new(),
                op_effect: Some("read".into()),
            },
        )),
        "agent_runner" => Ok((
            Scope {
                rituals: vec!["*".into()],
                grants: vec![GrantPattern::all()],
                rpc: rpc_list(&[
                    "invoke",
                    "cancel",
                    "revive",
                    "recast",
                    "rite_start",
                    "rite_advance",
                    "session_open",
                    "session_close",
                    "session_soul",
                    "session_bind",
                    "session_imbue",
                    "session_bid",
                    "session_lethe",
                    "job_create",
                    "job_work",
                    "job_retry",
                ]),
            },
            LocalScope::default(),
        )),
        "author" => Ok((
            Scope {
                rituals: vec!["*".into()],
                grants: vec![GrantPattern::all()],
                rpc: rpc_list(&[
                    "inscribe",
                    "compile",
                    "rehearse",
                    "invoke",
                    "cancel",
                    "revive",
                    "recast",
                    "drill",
                    "drill_inline",
                    "drill_draft",
                    "assay",
                    "assay_compare",
                    "glean",
                    "experiment_sweep",
                    "experiment_judge",
                    "experiment_weigh",
                    "reliquary_publish",
                    "reliquary_retract",
                    "reliquary_export",
                    "rite_rehearse",
                    "rite_start",
                    "rite_advance",
                    "session_open",
                    "session_close",
                    "session_soul",
                    "session_bind",
                    "session_imbue",
                    "session_bid",
                    "session_lethe",
                    "session_inscribe",
                    "job_create",
                    "job_work",
                    "job_retry",
                ]),
            },
            LocalScope::default(),
        )),
        "security_admin" => Ok((
            Scope {
                rituals: vec!["*".into()],
                grants: vec![GrantPattern::all()],
                rpc: rpc_list(&[
                    "grant",
                    "grant_list",
                    "revoke",
                    "ritual_remove",
                    "familiar_new",
                    "familiar_add",
                    "familiar_register_grant",
                    "familiar_allow",
                    "familiar_disallow",
                    "familiar_revoke",
                    "peer_add",
                    "peer_remove",
                    "operator_new",
                    "operator_add",
                    "operator_revoke",
                    "scope_set",
                    "pact_admit",
                    "pact_unadmit",
                    "pact_limit",
                    "reliquary_add_peer",
                    "reliquary_remove_peer",
                    "reliquary_inscribe",
                    "reliquary_import",
                    "witness_accept",
                    "witness_drop",
                    "witness_to",
                    "witness_tsa",
                    "fence_resolve",
                    "audit_prune",
                ]),
            },
            LocalScope {
                pacts: Vec::new(),
                providers: Vec::new(),
                paths: Vec::new(),
                op_effect: Some("read".into()),
            },
        )),
        "reviewer" => Ok((
            Scope {
                rituals: vec!["*".into()],
                grants: vec![GrantPattern::all()],
                rpc: rpc_list(&[
                    "petition_decide",
                    "pact_agree",
                    "pact_decline",
                    "pact_accept",
                    "pact_reject",
                    "pact_end",
                    "rite_falsify",
                    "rite_assert",
                ]),
            },
            LocalScope {
                pacts: Vec::new(),
                providers: Vec::new(),
                paths: Vec::new(),
                op_effect: Some("read".into()),
            },
        )),
        "auditor" => Ok((
            Scope {
                rituals: vec!["*".into()],
                grants: vec![GrantPattern::all()],
                rpc: rpc_list(&["grant_list"]),
            },
            LocalScope {
                pacts: Vec::new(),
                providers: Vec::new(),
                paths: Vec::new(),
                op_effect: Some("none".into()),
            },
        )),
        "summoner" | "member" => Ok((Scope::default(), LocalScope::default())),
        other => Err(format!(
            "unknown scope template `{other}`; use admin, author, policy_author, agent_runner, security_admin, reviewer, auditor, summoner, or member"
        )),
    }
}

/// Expand a named role template into a concrete [`Scope`].
pub fn template(name: &str) -> Result<Scope, String> {
    template_bundle(name).map(|(s, _)| s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_containment_table() {
        assert!(pattern_covers("*", "x"));
        assert!(pattern_covers("*", "*"));
        assert!(pattern_covers("*", "repo-*"));
        assert!(pattern_covers("repo-*", "repo-status"));
        assert!(pattern_covers("repo-*", "repo-st*"));
        assert!(pattern_covers("repo-*", "repo-*"));
        assert!(pattern_covers("repo-status", "repo-status"));

        assert!(!pattern_covers("repo-*", "re*"));
        assert!(!pattern_covers("repo-*", "*"));
        assert!(!pattern_covers("repo-status", "repo-*"));
        assert!(!pattern_covers("", "x"));
        assert!(!pattern_covers("x", ""));
        assert!(!pattern_covers("a*b", "axb"));
        assert!(!pattern_covers("*", "a*b"));
    }

    #[test]
    fn pattern_meet_is_exact_and_commutative() {
        assert_eq!(pattern_meet("*", "repo-*").as_deref(), Some("repo-*"));
        assert_eq!(pattern_meet("repo-*", "*").as_deref(), Some("repo-*"));
        assert_eq!(pattern_meet("repo-*", "repo-st*").as_deref(), Some("repo-st*"));
        assert_eq!(pattern_meet("repo-st*", "repo-*").as_deref(), Some("repo-st*"));
        assert_eq!(pattern_meet("repo-*", "repo-status").as_deref(), Some("repo-status"));
        assert_eq!(pattern_meet("repo-status", "repo-*").as_deref(), Some("repo-status"));
        assert_eq!(pattern_meet("repo-status", "repo-status").as_deref(), Some("repo-status"));
        assert_eq!(pattern_meet("repo-*", "mail-*"), None);
        assert_eq!(pattern_meet("a", "b"), None);
        assert_eq!(pattern_meet("", "a"), None);
        assert_eq!(pattern_meet("a*b", "axb"), None);
    }

    #[test]
    fn path_pattern_normalizes_and_meets() {
        assert!(path_pattern_covers("*", "/tmp/work"));
        assert!(path_pattern_covers("/tmp/work/", "/tmp//work/sub/./a.yaml"));
        assert!(path_pattern_covers("/tmp/work", "/tmp/work"));
        assert!(!path_pattern_covers("/tmp/work", "/tmp/workshop"));
        assert!(!path_pattern_covers("/tmp/work", "/tmp/work/../secret"));
        assert!(!path_pattern_covers("/tmp/work/sub", "/tmp/work"));
        assert_eq!(
            path_pattern_meet("/tmp/work/", "/tmp/work/sub/").as_deref(),
            Some("/tmp/work/sub")
        );
        assert_eq!(path_pattern_meet("/tmp/a", "/tmp/b"), None);
        assert_eq!(path_pattern_meet("/tmp/a", "/tmp/../a"), None);
    }

    #[test]
    fn contains_refuses_wider_child() {
        let parent = Scope {
            rituals: vec!["repo-*".into()],
            grants: Vec::new(),
            rpc: Vec::new(),
        };
        let child = Scope {
            rituals: vec!["commit-work".into()],
            grants: Vec::new(),
            rpc: Vec::new(),
        };
        let err = parent.contains(&child).unwrap_err();
        assert!(
            err.contains("commit-work"),
            "expected error to name commit-work, got: {err}"
        );
    }

    #[test]
    fn scope_meet_narrows_rituals_grants_and_rpc() {
        let a = Scope {
            rituals: vec!["repo-*".into(), "mail-triage".into()],
            grants: vec![GrantPattern {
                ritual: "repo-*".into(),
                reagent: "file".into(),
                action: "*".into(),
                on: BTreeMap::from([("under".into(), "/work/".into())]),
                into: BTreeMap::new(),
            }],
            rpc: vec!["invoke".into(), "get".into(), "audit_*".into()],
        };
        let b = Scope {
            rituals: vec!["repo-status".into(), "other".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "file".into(),
                action: "read_text".into(),
                on: BTreeMap::from([("root".into(), "/work/sub/".into())]),
                into: BTreeMap::new(),
            }],
            rpc: vec!["invoke".into(), "audit_list".into(), "grant".into()],
        };
        let m = a.meet(&b);
        assert_eq!(m.rituals, vec!["repo-status"]);
        assert_eq!(m.rpc, vec!["invoke", "audit_list"]);
        assert_eq!(m.grants.len(), 1);
        assert_eq!(m.grants[0].ritual, "repo-*");
        assert_eq!(m.grants[0].action, "read_text");
        assert_eq!(m.grants[0].on.get("root").map(String::as_str), Some("/work/sub"));
        assert!(a.contains(&m).is_ok());
        assert!(b.contains(&m).is_ok());
        // Disjoint exact `root` grants have an empty meet.
        let root_a = GrantPattern {
            ritual: "*".into(),
            reagent: "file".into(),
            action: "read_text".into(),
            on: BTreeMap::from([("root".into(), "/work".into())]),
            into: BTreeMap::new(),
        };
        let root_b = GrantPattern {
            ritual: "*".into(),
            reagent: "file".into(),
            action: "read_text".into(),
            on: BTreeMap::from([("root".into(), "/work/sub".into())]),
            into: BTreeMap::new(),
        };
        assert!(root_a.meet(&root_b).is_none());
    }

    #[test]
    fn local_scope_contains_and_meet() {
        let parent = LocalScope {
            pacts: vec!["team-*".into()],
            providers: vec!["*".into()],
            paths: vec!["/work/".into()],
            op_effect: Some("read".into()),
        };
        let child_ok = LocalScope {
            pacts: vec!["team-a".into()],
            providers: vec!["ollama".into()],
            paths: vec!["/work/sub".into()],
            op_effect: Some("none".into()),
        };
        assert!(parent.contains(&child_ok).is_ok());
        let child_wide_effect = LocalScope {
            op_effect: None,
            ..child_ok.clone()
        };
        assert!(parent.contains(&child_wide_effect).is_err());
        let met = parent.meet(&child_wide_effect);
        assert_eq!(met.op_effect.as_deref(), Some("read"));
        assert_eq!(met.pacts, vec!["team-a"]);
        assert_eq!(met.paths, vec!["/work/sub"]);
    }

    #[test]
    fn grant_pattern_uses_existing_coverage() {
        let parent = Scope {
            rituals: Vec::new(),
            grants: vec![GrantPattern {
                ritual: "inbox-triage".into(),
                reagent: "mail".into(),
                action: "move".into(),
                on: BTreeMap::from([("folder".into(), "Inbox".into())]),
                into: BTreeMap::new(),
            }],
            rpc: Vec::new(),
        };
        let narrower = Scope {
            rituals: Vec::new(),
            grants: vec![GrantPattern {
                ritual: "inbox-triage".into(),
                reagent: "mail".into(),
                action: "move".into(),
                on: BTreeMap::from([("folder".into(), "Inbox".into())]),
                into: BTreeMap::from([("folder".into(), "Receipts".into())]),
            }],
            rpc: Vec::new(),
        };
        assert!(parent.contains(&narrower).is_ok());

        let wider = Scope {
            rituals: Vec::new(),
            grants: vec![GrantPattern {
                ritual: "inbox-triage".into(),
                reagent: "mail".into(),
                action: "move".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
            }],
            rpc: Vec::new(),
        };
        assert!(parent.contains(&wider).is_err());

        let need_ok = ritual::Grant {
            reagent: "mail".into(),
            action: "move".into(),
            on: BTreeMap::from([("folder".into(), "Inbox".into())]),
            into: BTreeMap::from([("folder".into(), "Receipts".into())]),
            ..Default::default()
        };
        let need_bad = ritual::Grant {
            reagent: "mail".into(),
            action: "move".into(),
            on: BTreeMap::from([("folder".into(), "Sent".into())]),
            into: BTreeMap::from([("folder".into(), "Receipts".into())]),
            ..Default::default()
        };
        assert!(parent.allows_grant("inbox-triage", &need_ok));
        assert!(!parent.allows_grant("inbox-triage", &need_bad));
    }

    #[test]
    fn admin_template_contains_everything() {
        let (admin_s, admin_l) = template_bundle("admin").unwrap();
        for name in TEMPLATE_NAMES {
            let (ts, tl) = template_bundle(name).unwrap();
            assert!(
                admin_s.contains(&ts).is_ok(),
                "admin template scope should contain `{name}`"
            );
            assert!(
                admin_l.contains(&tl).is_ok(),
                "admin template local scope should contain `{name}`"
            );
        }
        // Auditor drops non-RPC entries (`history`, `graveyard`).
        let aud = template("auditor").unwrap();
        assert!(!aud.allows_rpc("history"));
        assert!(!aud.allows_rpc("graveyard"));
        assert!(aud.allows_rpc("audit_verify"));
        assert!(aud.allows_rpc("grant_list"));
    }

    #[test]
    fn grant_pattern_meet_is_sound_lattice_lower_bound() {
        let gp = |reagent: &str, on: &[(&str, &str)], into: &[(&str, &str)]| GrantPattern {
            ritual: "*".into(),
            reagent: reagent.into(),
            action: "read_text".into(),
            on: on.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
            into: into.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
        };

        // Invalid `on["under"]` values (relative paths, `.`, `..`, `*`) must
        // be refused on directory-rooted reagents (`file`, `sight`), whether
        // paired with another `under`, a `root`, or an unconstrained grant.
        for reagent in ["file", "sight"] {
            let empty = gp(reagent, &[], &[]);
            let valid_under = gp(reagent, &[("under", "/work")], &[]);
            let valid_root = gp(reagent, &[("root", "/work/sub")], &[]);
            for bad in ["*", "work", "work/sub", "./work", "/work/./sub", "/work/.", "/work/../etc"] {
                let bad_under = gp(reagent, &[("under", bad)], &[]);
                for other in [&empty, &valid_under, &valid_root, &bad_under] {
                    assert_eq!(
                        bad_under.meet(other),
                        None,
                        "expected None for {reagent} on[under]={bad:?} meet {other:?}"
                    );
                    assert_eq!(
                        other.meet(&bad_under),
                        None,
                        "expected None for {other:?} meet {reagent} on[under]={bad:?}"
                    );
                }
            }
            // Wildcard reagent narrowed to a directory-rooted reagent must also
            // refuse invalid `on["under"]`.
            let wild_star = gp("*", &[("under", "*")], &[]);
            assert_eq!(wild_star.meet(&empty), None);
            assert_eq!(empty.meet(&wild_star), None);
        }

        // Pairwise lattice soundness check: whenever `a.meet(&b)` is `Some(m)`,
        // BOTH `a.covers(&m)` AND `b.covers(&m)` hold, `meet` is commutative,
        // and `m.meet(&m) == Some(m)`.
        let corpus = vec![
            gp("file", &[], &[]),
            gp("file", &[("under", "/work")], &[]),
            gp("file", &[("under", "/work/")], &[]),
            gp("file", &[("under", "/work//sub/")], &[]),
            gp("file", &[("under", "/other")], &[]),
            gp("file", &[("under", "*")], &[]),
            gp("file", &[("under", "rel/dir")], &[]),
            gp("file", &[("under", "/work/./sub")], &[]),
            gp("file", &[("under", "/work/../etc")], &[]),
            gp("file", &[("root", "/work/sub")], &[]),
            gp("file", &[("root", "/work//sub/")], &[]),
            gp("file", &[("root", "/other/sub")], &[]),
            gp("file", &[("root", "/work/./sub")], &[]),
            gp("file", &[("under", "/work"), ("root", "/work/sub")], &[]),
            gp("file", &[("under", "/other"), ("root", "/work/sub")], &[]),
            gp("file", &[], &[("under", "/work/")]),
            gp("file", &[], &[("under", "/work/sub")]),
            gp("file", &[], &[("root", "/work/sub/")]),
            gp("sight", &[("under", "/work")], &[]),
            gp("sight", &[("root", "/work/sub")], &[]),
            gp("sight", &[("under", "*")], &[]),
            gp("*", &[("under", "/work")], &[]),
            gp("*", &[("under", "*")], &[]),
            gp("mail", &[("folder", "Inbox")], &[]),
            gp("mail", &[("folder", "Inbox")], &[("folder", "Receipts")]),
            gp("mail", &[("under", "relative")], &[("under", "relative")]),
        ];

        for a in &corpus {
            for b in &corpus {
                let ab = a.meet(b);
                let ba = b.meet(a);
                assert_eq!(ab, ba, "meet must be commutative for {a:?} and {b:?}");
                if let Some(m) = ab {
                    assert!(
                        a.covers(&m),
                        "soundness violated: a={a:?} does not cover m={m:?} (from b={b:?})"
                    );
                    assert!(
                        b.covers(&m),
                        "soundness violated: b={b:?} does not cover m={m:?} (from a={a:?})"
                    );
                    assert_eq!(
                        m.meet(&m).as_ref(),
                        Some(&m),
                        "meet result must be idempotent: {m:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn unknown_template_is_an_error() {
        let err = template("superhero").unwrap_err();
        assert!(err.contains("superhero"), "unexpected error: {err}");
    }

    #[test]
    fn relative_path_patterns_normalize_dot_and_double_slash() {
        assert_eq!(normalize_path_pattern("./src/lib.rs").as_deref(), Some("src/lib.rs"));
        assert_eq!(normalize_path_pattern("src//sub/./a.rs").as_deref(), Some("src/sub/a.rs"));
        assert_eq!(normalize_path_pattern("."), None);
        assert_eq!(normalize_path_pattern("./"), None);
        assert!(path_pattern_covers("src", "./src/lib.rs"));
        assert!(path_pattern_covers("./src", "src/lib.rs"));
        assert!(path_pattern_covers("src//sub", "src/sub/a.rs"));
        assert_eq!(path_pattern_meet("./src", "src//sub/a.rs").as_deref(), Some("src/sub/a.rs"));
    }

    #[test]
    fn path_pattern_rejects_backslashes_and_whitespace_only() {
        assert_eq!(normalize_path_pattern("   "), None);
        assert_eq!(normalize_path_pattern("\t\n"), None);
        assert_eq!(normalize_path_pattern("src/..\\..\\etc\\passwd"), None);
        assert_eq!(normalize_path_pattern("/allowed/sub\\..\\..\\etc"), None);
        assert!(!path_pattern_covers("/allowed", "/allowed/sub\\..\\..\\etc"));
        assert!(!path_pattern_covers("/allowed", "   "));
    }
}
