//! Composed `finish_gate` (Roadmap #2):
//! - Bounded `max_pushes = 3` (configurable ceiling, default 3)
//! - `reserve_final`: reserves the final push slot for explicit final confirmation
//! - Mandatory `[automated pre-send check - NOT a message from the user]` framing
//! - Deterministic introduced-vs-inherited issue splitting (baseline vs current)

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const DEFAULT_MAX_PUSHES: u32 = 3;
pub const AUTOMATED_FRAMING_PREFIX: &str =
    "[automated pre-send check - NOT a message from the user]";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FinishGateInput {
    #[serde(default = "default_max_pushes")]
    pub max_pushes: u32,
    #[serde(default)]
    pub pushes_used: u32,
    #[serde(default)]
    pub reserve_final: bool,
    #[serde(default)]
    pub final_confirmed: bool,
    #[serde(default)]
    pub baseline_issues: Vec<String>,
    #[serde(default)]
    pub current_issues: Vec<String>,
    #[serde(default)]
    pub delete_candidates: Vec<String>,
}

fn default_max_pushes() -> u32 {
    DEFAULT_MAX_PUSHES
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FinishGateDecision {
    pub framing: String,
    pub decision: String,
    pub pushes_used: u32,
    pub max_pushes: u32,
    pub remaining_pushes: u32,
    pub reserve_final: bool,
    pub introduced_issues: Vec<String>,
    pub inherited_issues: Vec<String>,
    pub shrink_candidates: Vec<String>,
    pub message: String,
}

/// Evaluate the composed `finish_gate` deterministically at 0 mana.
pub fn evaluate_finish_gate(input: &FinishGateInput) -> FinishGateDecision {
    let max_pushes = if input.max_pushes == 0 {
        DEFAULT_MAX_PUSHES
    } else {
        input.max_pushes
    };
    let baseline: BTreeSet<&str> = input.baseline_issues.iter().map(String::as_str).collect();
    let mut introduced_issues = Vec::new();
    let mut inherited_issues = Vec::new();
    for issue in &input.current_issues {
        if baseline.contains(issue.as_str()) {
            inherited_issues.push(issue.clone());
        } else {
            introduced_issues.push(issue.clone());
        }
    }

    let remaining = max_pushes.saturating_sub(input.pushes_used);
    let (decision, reason) = if !introduced_issues.is_empty() {
        (
            "block",
            format!(
                "{} introduced issue(s) must be resolved before finishing ({} inherited issue(s) separated)",
                introduced_issues.len(),
                inherited_issues.len()
            ),
        )
    } else if input.pushes_used >= max_pushes {
        (
            "exhausted",
            format!("max_pushes ({max_pushes}) reached; no further automated pushes allowed"),
        )
    } else if input.reserve_final && remaining == 1 && !input.final_confirmed {
        (
            "hold_final",
            "final push slot is reserved (`reserve_final=true`); requires explicit final confirmation"
                .to_string(),
        )
    } else {
        (
            "allow",
            format!(
                "0 introduced issues ({} inherited); {} push(es) remaining",
                inherited_issues.len(),
                remaining
            ),
        )
    };

    let message = format!("{AUTOMATED_FRAMING_PREFIX} finish_gate={decision}: {reason}");
    FinishGateDecision {
        framing: AUTOMATED_FRAMING_PREFIX.to_string(),
        decision: decision.to_string(),
        pushes_used: input.pushes_used,
        max_pushes,
        remaining_pushes: remaining,
        reserve_final: input.reserve_final,
        introduced_issues,
        inherited_issues,
        shrink_candidates: input.delete_candidates.clone(),
        message,
    }
}
