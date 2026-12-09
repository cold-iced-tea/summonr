//! Per-principal row visibility (`Act::See`) and SQL visibility predicates.

use super::*;
use crate::core::operators::OperatorRole;
use crate::core::org::OrgPerm;
use crate::core::Core;
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;

impl Core {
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

    pub(super) fn authorize_see(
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
                                super::super::familiars::valid_name(raw)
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

pub(super) enum VisibilityCheck {
    SeeAll,
    Subset {
        principals: HashSet<PrincipalId>,
        all_petitions: bool,
    },
}

