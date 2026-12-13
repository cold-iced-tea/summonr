//! Multi-Familiar Worktree Concurrency Arbitration (Roadmap #5).
//!
//! Pure, deterministic arbitration of `nyx-agent-lock` scope declarations
//! across concurrent familiars using `data.arg_grounded` (Dung grounded
//! argumentation semantics, outside the model).

use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NyxAgentLockClaim {
    pub claim_id: String,
    pub familiar: String,
    pub worktree: String,
    pub paths: Vec<String>,
    #[serde(default)]
    pub priority: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArbitrationResult {
    pub accepted: Vec<String>,
    pub rejected: Vec<String>,
    pub undecided: Vec<String>,
    pub conflicts: Vec<(String, String)>,
}

fn normalize_lock_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.contains('\0') {
        return Err("lock path contains NUL byte".into());
    }
    if trimmed.contains('\\') {
        return Err(format!("lock path `{trimmed}` contains disallowed backslash `\\`"));
    }
    if trimmed == "*" {
        return Ok("*".to_string());
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                return Err(format!(
                    "lock path `{trimmed}` contains disallowed parent traversal `..`"
                ));
            }
            other => parts.push(other),
        }
    }
    Ok(parts.join("/"))
}

fn normalized_paths_overlap(na: &str, nb: &str) -> bool {
    if na.is_empty() || nb.is_empty() || na == "*" || nb == "*" {
        return true;
    }
    na == nb
        || na.starts_with(&format!("{nb}/"))
        || nb.starts_with(&format!("{na}/"))
}

fn claims_conflict(
    a: &NyxAgentLockClaim,
    a_paths: &[String],
    b: &NyxAgentLockClaim,
    b_paths: &[String],
) -> bool {
    if a.worktree != b.worktree || a.familiar == b.familiar {
        return false;
    }
    a_paths
        .iter()
        .any(|pa| b_paths.iter().any(|pb| normalized_paths_overlap(pa, pb)))
}

/// Pure deterministic arbitration over `nyx-agent-lock` declarations using
/// `summonr_ritual::stdlib::run("arg_grounded", ...)`.
pub fn arbitrate_nyx_locks(claims: &[NyxAgentLockClaim]) -> Result<ArbitrationResult, String> {
    let mut seen_ids = std::collections::BTreeSet::new();
    let mut normalized_paths: Vec<Vec<String>> = Vec::with_capacity(claims.len());
    for c in claims {
        if c.claim_id.trim().is_empty() {
            return Err("claim_id must not be empty".into());
        }
        if !seen_ids.insert(c.claim_id.as_str()) {
            return Err(format!("duplicate claim_id `{}`", c.claim_id));
        }
        if c.familiar.trim().is_empty() {
            return Err(format!("claim `{}` has empty familiar", c.claim_id));
        }
        if c.worktree.trim().is_empty() {
            return Err(format!("claim `{}` has empty worktree", c.claim_id));
        }
        let mut norm = Vec::with_capacity(c.paths.len());
        for p in &c.paths {
            norm.push(normalize_lock_path(p)?);
        }
        normalized_paths.push(norm);
    }

    let mut nodes: Vec<String> = claims.iter().map(|c| c.claim_id.clone()).collect();
    nodes.sort();

    let mut by_id: BTreeMap<&str, &NyxAgentLockClaim> = BTreeMap::new();
    for c in claims {
        by_id.insert(c.claim_id.as_str(), c);
    }

    let mut attacks: Vec<Value> = Vec::new();
    let mut conflicts: Vec<(String, String)> = Vec::new();
    for i in 0..claims.len() {
        for j in (i + 1)..claims.len() {
            let a = &claims[i];
            let b = &claims[j];
            if claims_conflict(a, &normalized_paths[i], b, &normalized_paths[j]) {
                conflicts.push((a.claim_id.clone(), b.claim_id.clone()));
                if a.priority > b.priority {
                    attacks.push(json!({"from": a.claim_id, "to": b.claim_id}));
                } else if b.priority > a.priority {
                    attacks.push(json!({"from": b.claim_id, "to": a.claim_id}));
                } else {
                    // Equal priority conflict -> symmetric attack -> undecided (escalate/hold).
                    attacks.push(json!({"from": a.claim_id, "to": b.claim_id}));
                    attacks.push(json!({"from": b.claim_id, "to": a.claim_id}));
                }
            }
        }
    }

    let grounded = summonr_ritual::stdlib::call_with_limit(
        "arg_grounded",
        &json!({
            "arguments": nodes,
            "attacks": attacks,
        }),
        1024 * 1024,
    )?;

    let extract = |key: &str| -> Vec<String> {
        grounded[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect()
    };

    Ok(ArbitrationResult {
        accepted: extract("in"),
        rejected: extract("out"),
        undecided: extract("undecided"),
        conflicts,
    })
}

impl Core {
    /// Read-only pure RPC `familiar_arbitrate`: deterministically arbitrates
    /// concurrent `nyx-agent-lock` scope declarations via `data.arg_grounded`.
    pub(super) fn familiar_arbitrate(&self, p: Value) -> Result<Value, RpcErr> {
        let _ = principal::require_principal()?;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Req {
            claims: Vec<NyxAgentLockClaim>,
        }
        impl requests::Validate for Req {
            fn validate(&self) -> Result<(), String> {
                if self.claims.len() > 256 {
                    return Err("at most 256 lock claims may be arbitrated at once".into());
                }
                Ok(())
            }
        }
        let req: Req = decode(p)?;
        let res = arbitrate_nyx_locks(&req.claims).map_err(RpcErr::invalid)?;
        Ok(serde_json::to_value(res).unwrap())
    }
}
