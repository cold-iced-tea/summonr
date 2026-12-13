//! Per-principal row visibility (`Act::See`) and SQL visibility predicates,
//! backed solely by `principals` effective scopes and parent links.

use super::store::effective_subtree_in;
use super::*;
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

    /// Fast-path check for whether `who` sees all rows (Owner, Agent, or holds
    /// an `audit_*` RPC).
    pub(crate) fn can_see_all(&self, who: &PrincipalId) -> bool {
        matches!(self.prepare_visibility_check(who), Ok(VisibilityCheck::SeeAll))
    }

    /// Fast-path check for whether `who` sees all petitions (Owner, Agent,
    /// holds an `audit_*` RPC, or holds `petition_decide`).
    pub(crate) fn can_see_all_petitions(&self, who: &PrincipalId) -> bool {
        matches!(
            self.prepare_visibility_check(who),
            Ok(VisibilityCheck::SeeAll | VisibilityCheck::Subset { all_petitions: true, .. })
        )
    }

    pub(super) fn authorize_see(
        &self,
        who: &PrincipalId,
        subject: &PrincipalId,
        petition: bool,
    ) -> Result<(), RpcErr> {
        let check = self.prepare_visibility_check(who)?;
        summonr_authority::principal::authorize_see(who, subject, petition, &check)
            .map_err(RpcErr::from)
    }

    fn prepare_visibility_check(&self, who: &PrincipalId) -> Result<VisibilityCheck, RpcErr> {
        match who {
            PrincipalId::Owner | PrincipalId::Agent => Ok(VisibilityCheck::SeeAll),
            PrincipalId::Pact(name) => Ok(VisibilityCheck::Subset {
                principals: HashSet::from([PrincipalId::Pact(name.clone())]),
                all_petitions: false,
            }),
            PrincipalId::Familiar(name) => {
                let _ = self.effective_principal(who)?;
                Ok(VisibilityCheck::Subset {
                    principals: HashSet::from([PrincipalId::Familiar(name.clone())]),
                    all_petitions: false,
                })
            }
            PrincipalId::Operator(_) => {
                let eff = self.effective_principal(who)?;
                if summonr_authority::principal::operator_has_audit_rpc(&eff.scope) {
                    return Ok(VisibilityCheck::SeeAll);
                }
                let all_petitions = eff.scope.allows_rpc("petition_decide");
                let principals = {
                    let db = self.db.lock().unwrap();
                    effective_subtree_in(&db, who)
                };
                Ok(VisibilityCheck::Subset {
                    principals,
                    all_petitions,
                })
            }
        }
    }

    /// Prepared SQL visibility predicate for `who` so list-style reads can
    /// filter in SQL with `LIMIT` kept and zero per-row DB lookups.
    pub(crate) fn sql_visibility(&self, who: &PrincipalId, petition: bool) -> SqlVisibility {
        match self.prepare_visibility_check(who) {
            Ok(VisibilityCheck::SeeAll) => SqlVisibility::All,
            Ok(VisibilityCheck::Subset {
                principals,
                all_petitions,
            }) => {
                if petition && all_petitions {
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
    /// links to the root if needed (bounded at 64 hops).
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

    /// Check whether `decider` is an originator of petition `pet_id` / summon `summon`
    /// for separation-of-duties (`independent_reviewer`).
    ///
    /// Returns `Ok(true)` if `decider` matches `petitions.principal_id`, `petitions.on_behalf`,
    /// or any `principal_id` / `on_behalf` / `familiar` along the summon's `parent` chain.
    /// Returns `Err(reason)` (fail closed) if the parent chain exceeds 64 hops or cycles
    /// before reaching a root.
    pub(crate) fn petition_involves_principal(
        &self,
        pet_id: &str,
        summon: &str,
        decider: &PrincipalId,
    ) -> Result<bool, String> {
        let db = self.db.lock().unwrap();
        if let Some((p_pid, p_ob)) = db
            .query_row(
                "SELECT principal_id, on_behalf FROM petitions WHERE id=?1",
                params![pet_id],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(|e| format!("separation of duties check failed reading petition `{pet_id}`: {e}"))?
        {
            if p_pid.as_deref().and_then(PrincipalId::parse).as_ref() == Some(decider)
                || p_ob.as_deref().and_then(PrincipalId::parse).as_ref() == Some(decider)
            {
                return Ok(true);
            }
        }
        let mut cur = summon.to_string();
        type SummonOriginRow = (Option<String>, Option<String>, Option<String>, Option<String>);
        for _ in 0..64 {
            let row: Option<SummonOriginRow> = db
                .query_row(
                    "SELECT parent, principal_id, on_behalf, familiar FROM summons WHERE id=?1",
                    params![cur],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(|e| {
                    format!("separation of duties check failed reading summon `{cur}`: {e}")
                })?;
            let Some((parent, pid, ob, fam)) = row else {
                return Ok(false);
            };
            if pid.as_deref().and_then(PrincipalId::parse).as_ref() == Some(decider)
                || ob.as_deref().and_then(PrincipalId::parse).as_ref() == Some(decider)
            {
                return Ok(true);
            }
            if let Some(raw) = fam.as_deref().filter(|s| !s.is_empty()) {
                if PrincipalId::parse(&Core::normalize_actor_id(raw)).as_ref() == Some(decider) {
                    return Ok(true);
                }
            }
            match parent.filter(|p| !p.is_empty()) {
                Some(p) => cur = p,
                None => {
                    if pid.is_none()
                        && fam.as_deref().is_none_or(str::is_empty)
                        && decider == &PrincipalId::Owner
                    {
                        return Ok(true);
                    }
                    return Ok(false);
                }
            }
        }
        Err(format!(
            "separation of duties: summon `{summon}` ancestry exceeds 64 hops; cannot verify independent reviewer for petition `{pet_id}`"
        ))
    }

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

    /// Whether `who` may see a record owned by `owner_raw`.
    pub(crate) fn principal_visible_to(
        &self,
        who: &PrincipalId,
        owner_raw: Option<&str>,
        empty_is_owner: bool,
    ) -> bool {
        let subject = match owner_raw {
            Some("") if empty_is_owner => Some(PrincipalId::Owner),
            Some(s) if !s.is_empty() => PrincipalId::parse(s)
                .or_else(|| PrincipalId::parse(&Core::normalize_actor_id(s))),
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

    pub(crate) fn summon_sql_clause(&self, alias: &str, start_idx: usize) -> (String, Vec<String>) {
        let id_expr = if alias.is_empty() {
            "summons.id".to_string()
        } else {
            format!("{alias}id")
        };
        self.summon_sql_clause_with_id(alias, &id_expr, start_idx)
    }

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
                // An older root records its familiar by bare name. A bare
                // name that reads as another principal (`agent`) is that
                // principal's, as `summon_subjects_in` reads it, and is
                // not matched for a familiar that happens to share it.
                let bare_is_this_familiar = PrincipalId::parse(&Core::normalize_actor_id(fname))
                    .is_none_or(|p| p == PrincipalId::Familiar(fname.clone()));
                let bare = if bare_is_this_familiar { fname.clone() } else { canon.clone() };
                (clause, vec![canon, bare])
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
