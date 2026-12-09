//! Organization scope types, pattern containment, and role templates.
//!
//! Pure code with no I/O. Every containment decision is exact; malformed
//! patterns are refused rather than guessed.

use crate::ritual;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

impl GrantPattern {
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

    fn allows(&self, ritual_name: &str, need: &ritual::Grant) -> bool {
        !ritual_name.contains('*') && pattern_covers(&self.ritual, ritual_name) && self.allows_operation(need)
    }

    fn allows_operation(&self, need: &ritual::Grant) -> bool {
        if need.reagent.contains('*') || need.action.contains('*')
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
            && self.grants.iter().any(|g| g.ritual == "*" && g.allows_operation(need))
    }
}

/// Expand a named role template into a concrete [`Scope`].
pub fn template(name: &str) -> Result<Scope, String> {
    match name {
        "admin" => Ok(Scope {
            rituals: vec!["*".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "*".into(),
                action: "*".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
            }],
            rpc: vec!["*".into()],
        }),
        "reviewer" => Ok(Scope {
            rituals: Vec::new(),
            grants: Vec::new(),
            rpc: vec![
                "petition_*".into(),
                "petitions".into(),
                "rituals".into(),
                "contract".into(),
            ],
        }),
        "auditor" => Ok(Scope {
            rituals: Vec::new(),
            grants: Vec::new(),
            rpc: vec![
                "audit_*".into(),
                "chain_verify".into(),
                "history".into(),
                "graveyard".into(),
            ],
        }),
        "member" => Ok(Scope::default()),
        other => Err(format!(
            "unknown scope template `{other}`; use admin, reviewer, auditor, or member"
        )),
    }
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
        let admin = template("admin").unwrap();
        for name in ["admin", "reviewer", "auditor", "member"] {
            let t = template(name).unwrap();
            assert!(
                admin.contains(&t).is_ok(),
                "admin template should contain `{name}`"
            );
        }
    }

    #[test]
    fn unknown_template_is_an_error() {
        let err = template("superhero").unwrap_err();
        assert!(err.contains("superhero"), "unexpected error: {err}");
    }
}
