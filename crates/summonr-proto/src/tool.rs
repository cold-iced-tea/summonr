//! Pure tool metadata, effect/scope descriptors, and tool failure types shared
//! across Summonr crates (no filesystem, SQLite, or HTTP client dependencies).

use crate::outcome::Outcome;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const EXEC_EFFECT: &str = "exec";

/// A verification with its references already resolved, so it can travel
/// with a held operation and run when that operation is approved.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Check {
    pub observe: String,
    pub arguments: Value,
    pub expect: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "class")]
pub enum Evidence {
    #[serde(rename = "computed by the runtime")]
    Computed { observed: Value },
    #[serde(rename = "reported by the tool")]
    Reported { observed: Value },
    #[serde(rename = "observed by the runtime")]
    Observed {
        by: String,
        observed: Value,
        expected: Value,
    },
    /// The write was authorized but not performed.
    #[serde(rename = "simulated by the runtime")]
    Simulated { would: Value },
}

impl Evidence {
    pub fn observation(&self) -> Option<(&str, &Value)> {
        match self {
            Self::Observed { by, observed, .. } => Some((by, observed)),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum Fail {
    Exhausted(String),
    Cancelled,
    Invalid(String),
    Denied(String),
    Failed(String),
    Stale { current: Option<String>, message: String },
    /// An effect was attempted but the runtime did not observe the expected
    /// state afterward.
    Unverified(String),
    /// A step would have read output that an abstention withheld. Never
    /// retried and never handed to a fallback: the frame it is in ends.
    Withheld(String),
}

impl Fail {
    pub fn outcome(&self) -> Outcome {
        match self {
            Fail::Exhausted(_) => Outcome::Exhausted,
            Fail::Cancelled => Outcome::Cancelled,
            Fail::Invalid(_) => Outcome::Invalid,
            Fail::Denied(_) | Fail::Failed(_) | Fail::Stale { .. } | Fail::Withheld(_) => Outcome::Failed,
            Fail::Unverified(_) => Outcome::Unverified,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Fail::Exhausted(what) => format!("mana exhausted: {what}"),
            Fail::Cancelled => "cancelled by a caller".into(),
            Fail::Invalid(m) => format!("invalid output: {m}"),
            Fail::Denied(m) => format!("not authorized: {m}"),
            Fail::Failed(m) | Fail::Withheld(m) => m.clone(),
            Fail::Stale { message, .. } => message.clone(),
            Fail::Unverified(m) => format!("not verified: {m}"),
        }
    }
}

/// Metadata used by validation, contracts and execution.
#[derive(Clone, Copy, Debug)]
pub struct ToolSpec {
    pub reagent: &'static str,
    pub name: &'static str,
    pub effect: &'static str,
    pub determinism: &'static str,
    pub description: &'static str,
    /// Target argument names for writing/exec tools; empty for read/pure tools.
    pub targets: &'static [&'static str],
    /// Subset of `targets` that accept a single `data.name_segment` inside a literal path template.
    pub segment_targets: &'static [&'static str],
    /// Whether this tool has a static target-binding adapter for held petitions.
    pub bindable: bool,
}

impl ToolSpec {
    pub const fn pure(reagent: &'static str, name: &'static str, description: &'static str) -> Self {
        Self {
            reagent,
            name,
            effect: "pure",
            determinism: "deterministic",
            description,
            targets: &[],
            segment_targets: &[],
            bindable: false,
        }
    }

    pub const fn read(reagent: &'static str, name: &'static str, description: &'static str) -> Self {
        Self {
            reagent,
            name,
            effect: "read",
            determinism: "deterministic over live state",
            description,
            targets: &[],
            segment_targets: &[],
            bindable: false,
        }
    }

    pub const fn write(
        reagent: &'static str,
        name: &'static str,
        description: &'static str,
        targets: &'static [&'static str],
    ) -> Self {
        Self {
            reagent,
            name,
            effect: "write",
            determinism: "deterministic over live state",
            description,
            targets,
            segment_targets: &[],
            bindable: false,
        }
    }

    pub const fn idempotent_write(
        reagent: &'static str,
        name: &'static str,
        description: &'static str,
        targets: &'static [&'static str],
    ) -> Self {
        Self {
            reagent,
            name,
            effect: "idempotent write",
            determinism: "deterministic over live state",
            description,
            targets,
            segment_targets: &[],
            bindable: false,
        }
    }

    pub const fn with_effect(mut self, effect: &'static str) -> Self {
        self.effect = effect;
        self
    }

    pub const fn with_determinism(mut self, determinism: &'static str) -> Self {
        self.determinism = determinism;
        self
    }

    pub const fn with_segments(mut self, segment_targets: &'static [&'static str]) -> Self {
        self.segment_targets = segment_targets;
        self
    }

    pub const fn bindable(mut self) -> Self {
        self.bindable = true;
        self
    }
}

/// How a built-in reagent scopes its grants and maps step arguments to scope keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    None,
    DirectoryRoot,
    Origin,
    Named(&'static str),
    MailFolder,
}

/// Pure scope-kind lookup for built-in reagents, matching `reagent::scope_kind`.
pub fn builtin_scope_kind(reagent: &str) -> Option<ScopeKind> {
    match reagent {
        "data" | "lot" | "colab" => Some(ScopeKind::None),
        "file" | "sight" | "delete_scan" => Some(ScopeKind::DirectoryRoot),
        "http" => Some(ScopeKind::Origin),
        "mail" => Some(ScopeKind::MailFolder),
        "git" | "gh" | "trial" => Some(ScopeKind::Named("repo")),
        "cmd" => Some(ScopeKind::Named("command")),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolTargets {
    /// Specific top-level argument names that are write targets.
    Named(Vec<String>),
    /// Every argument is a target (safe default for undeclared MCP/Wasm writes).
    All,
}

#[derive(Clone, Debug)]
pub struct ToolMeta {
    pub effect: &'static str,
    pub determinism: &'static str,
    pub targets: ToolTargets,
}

impl From<&'static ToolSpec> for ToolMeta {
    fn from(s: &'static ToolSpec) -> Self {
        Self {
            effect: s.effect,
            determinism: s.determinism,
            targets: ToolTargets::Named(s.targets.iter().map(|&t| t.to_string()).collect()),
        }
    }
}

pub fn external_tool_meta(
    raw_effect: &str,
    declared_targets: Option<&[String]>,
    allow_pure: bool,
) -> ToolMeta {
    let (effect, determinism) = match raw_effect {
        "pure" if allow_pure => ("pure", "deterministic"),
        "read" => (
            "read",
            if allow_pure {
                "deterministic over live state"
            } else {
                "external"
            },
        ),
        _ => ("write", "external"),
    };
    let targets = if matches!(effect, "pure" | "read") {
        ToolTargets::Named(Vec::new())
    } else {
        match declared_targets {
            Some(list) => ToolTargets::Named(list.to_vec()),
            None => ToolTargets::All,
        }
    };
    ToolMeta {
        effect,
        determinism,
        targets,
    }
}

pub fn default_write_target_values<'a>(
    spec: &ToolMeta,
    args: &'a Value,
) -> Vec<(String, &'a Value, bool)> {
    let mut out = Vec::new();
    match &spec.targets {
        ToolTargets::Named(names) => {
            for arg_name in names {
                if let Some(v) = args.get(arg_name.as_str()) {
                    out.push((arg_name.clone(), v, false));
                }
            }
        }
        ToolTargets::All => {
            if let Some(map) = args.as_object() {
                for (arg_name, v) in map {
                    out.push((arg_name.clone(), v, true));
                }
            }
        }
    }
    out
}
