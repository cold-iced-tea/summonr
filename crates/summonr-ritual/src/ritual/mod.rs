//! Ritual definitions: the structured file format, references and
//! conditions, typed inputs, whole-definition validation, and the effect plan.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use summonr_proto::util::sha256_hex;

pub type ToolLookup = dyn Fn(&str, &str) -> Option<&'static summonr_proto::tool::ToolSpec>;

fn language_v1() -> u32 {
    1
}
fn is_language_v1(v: &u32) -> bool {
    *v == 1
}

#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Ritual {
    #[serde(default = "language_v1", skip_serializing_if = "is_language_v1")]
    pub language_version: u32,
    #[serde(rename = "$defs", alias = "defs", default, skip_serializing_if = "BTreeMap::is_empty")]
    pub defs: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    pub ritual: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<summonr_proto::window_design::WindowDesign>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default)]
    pub inputs: BTreeMap<String, InputDecl>,
    #[serde(default)]
    pub bindings: BTreeMap<String, BindingDecl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub settings: BTreeMap<String, Value>,
    #[serde(default)]
    pub reagents: BTreeMap<String, ReagentDecl>,
    #[serde(default)]
    pub requires: Vec<Requirement>,
    #[serde(default)]
    pub mana: Mana,
    #[serde(default)]
    pub drift: DriftPolicy,
    /// When true, mechanically excludes or downgrades unpinned secondary prose
    /// claims (`hearsay`) crossing step/child/fallback boundaries at 0 mana.
    #[serde(default, skip_serializing_if = "is_false")]
    pub forbid_hearsay: bool,
    pub steps: Vec<Step>,
    /// Cleanup that runs once `steps` end, whatever the outcome; see
    /// `Run::run_finally`. Absent from the stored form when empty, so
    /// rituals without it keep their hash.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finally: Vec<Step>,
    #[serde(rename = "return", default)]
    pub ret: BTreeMap<String, Value>,
}

#[derive(Serialize, Clone, Debug)]
pub struct InputDecl {
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(rename = "enum", default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<Value>>,
    /// Only the user may change this input from its default. A calling agent
    /// that tries is refused, so it cannot switch off a safeguard.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub user_only: bool,
    /// For `object` inputs: a schema (the strict subset) the value must match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
}

impl<'de> serde::Deserialize<'de> for InputDecl {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(rename = "type")]
            ty: String,
            #[serde(default)]
            default: Option<Value>,
            #[serde(default)]
            min: Option<f64>,
            #[serde(default)]
            max: Option<f64>,
            #[serde(rename = "enum", default)]
            options: Option<Vec<Value>>,
            #[serde(default)]
            user_only: bool,
            #[serde(default)]
            schema: Option<Value>,
        }
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = InputDecl;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an input type string or input declaration map")
            }
            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<InputDecl, E> {
                let t = s.trim();
                if (t.starts_with("list<") || t.starts_with("array<")) && t.ends_with('>') {
                    return Ok(InputDecl {
                        ty: "array".to_string(),
                        default: None,
                        min: None,
                        max: None,
                        options: None,
                        user_only: false,
                        schema: Some(Value::String(t.to_string())),
                    });
                }
                Ok(InputDecl {
                    ty: s.to_string(),
                    default: None,
                    min: None,
                    max: None,
                    options: None,
                    user_only: false,
                    schema: None,
                })
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                seq: A,
            ) -> Result<InputDecl, A::Error> {
                let mut arr = Vec::<Value>::deserialize(
                    serde::de::value::SeqAccessDeserializer::new(seq),
                )?;
                if arr.len() != 1 {
                    return Err(serde::de::Error::custom(
                        "compact array input type must have exactly one element schema, e.g. `[string]`",
                    ));
                }
                let item = arr.remove(0);
                Ok(InputDecl {
                    ty: "array".to_string(),
                    default: None,
                    min: None,
                    max: None,
                    options: None,
                    user_only: false,
                    schema: Some(json!({"type": "array", "items": item})),
                })
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<InputDecl, A::Error> {
                let mut m = Map::<String, Value>::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )?;
                const RAW_KEYS: &[&str] =
                    &["type", "default", "min", "max", "enum", "user_only", "schema"];
                const RAW_ONLY_KEYS: &[&str] =
                    &["default", "min", "max", "enum", "user_only", "schema"];
                let is_schema_obj = m.contains_key("properties")
                    || m.contains_key("additionalProperties")
                    || m.contains_key("required")
                    || m.contains_key("items");
                let has_raw_only_key = m.keys().any(|k| RAW_ONLY_KEYS.contains(&k.as_str()));
                let looks_like_compact_object = !has_raw_only_key
                    && !m.is_empty()
                    && m.values().all(|v| match v {
                        Value::String(s) => matches!(
                            s.as_str(),
                            "string" | "integer" | "decimal" | "number" | "boolean" | "object" | "array" | "list" | "null"
                        ),
                        Value::Array(_) | Value::Object(_) => true,
                        _ => false,
                    });
                let is_raw = m.contains_key("type")
                    && !is_schema_obj
                    && (m.keys().all(|k| RAW_KEYS.contains(&k.as_str())) || !looks_like_compact_object);
                if is_raw {
                    let r = Raw::deserialize(Value::Object(m))
                        .map_err(serde::de::Error::custom)?;
                    return Ok(InputDecl {
                        ty: r.ty,
                        default: r.default,
                        min: r.min,
                        max: r.max,
                        options: r.options,
                        user_only: r.user_only,
                        schema: r.schema,
                    });
                }
                let user_only =
                    if is_schema_obj || matches!(m.get("user_only"), Some(Value::Bool(_))) {
                        match m.remove("user_only") {
                            Some(Value::Bool(b)) => b,
                            Some(_) => {
                                return Err(serde::de::Error::custom(
                                    "input `user_only` must be a boolean",
                                ))
                            }
                            None => false,
                        }
                    } else {
                        false
                    };
                let default = if is_schema_obj {
                    m.get("default").cloned()
                } else {
                    None
                };
                let ty = if is_schema_obj && m.get("type").and_then(Value::as_str) == Some("array") {
                    "array"
                } else {
                    "object"
                };
                Ok(InputDecl {
                    ty: ty.to_string(),
                    default,
                    min: None,
                    max: None,
                    options: None,
                    user_only,
                    schema: Some(Value::Object(m)),
                })
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct BindingDecl {
    /// Source path, relative to the ritual file. Kept as provenance only once
    /// the content is embedded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct ReagentDecl {
    #[serde(default)]
    pub select: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub reagent: String,
    pub action: String,
    #[serde(default)]
    pub on: BTreeMap<String, String>,
    /// Each key maps to one value or a list of allowed values.
    #[serde(default)]
    pub into: BTreeMap<String, Value>,
}

/// The owner's approval floor on a grant atom.
/// Variant order matters: `Always > Model > Never` so `max` picks the strictest floor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Floor {
    #[default]
    Never,
    Model,
    Always,
}

impl Floor {
    pub fn as_str(self) -> &'static str {
        match self {
            Floor::Never => "never",
            Floor::Model => "model",
            Floor::Always => "always",
        }
    }
}

impl std::fmt::Display for Floor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

fn is_never(f: &Floor) -> bool {
    *f == Floor::Never
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One indivisible permission: a tool, a resource scope, a destination scope.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub reagent: String,
    pub action: String,
    pub on: BTreeMap<String, String>,
    pub into: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_never")]
    pub hold: Floor,
    #[serde(default, skip_serializing_if = "is_false")]
    pub open_targets: bool,
}

/// Narrow available grants to the declared requirements. Conflicting scopes never overlap.
pub fn narrow_grants(have: &[Grant], requirements: &[Requirement]) -> Vec<Grant> {
    let needs: Vec<Grant> = requirements
        .iter()
        .flat_map(Requirement::atoms)
        .map(|mut g| {
            g.open_targets = true;
            g
        })
        .collect();
    intersect_grants(have, &needs)
}

/// Reagents whose `root` scope is a directory, so a grant may name a
/// directory it lies `under` instead of the root itself.
pub fn has_directory_roots(reagent: &str) -> bool {
    summonr_proto::tool::builtin_scope_kind(reagent)
        == Some(summonr_proto::tool::ScopeKind::DirectoryRoot)
}

/// Normalize a lexical absolute directory path by collapsing repeated `/`
/// separators and stripping trailing slashes (except for `"/"`). Relative
/// paths, NUL-containing paths, and paths containing `.` or `..` segments are
/// returned unchanged so `validate_root` still rejects them.
pub fn normalize_grant_path(path: &str) -> String {
    if !path.starts_with('/') || path.contains('\0') {
        return path.to_string();
    }
    let mut parts = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." {
            return path.to_string();
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

/// Whether directory `root` is `dir` or lies beneath it. Purely lexical:
/// both must be absolute with no `..` parts, so the comparison is of
/// normalized path components and `/work-other` is not under `/work`. Symlinks
/// are not resolved here; the file and sight reagents refuse any symlink along
/// a root when they open it.
pub fn root_is_under(root: &str, dir: &str) -> bool {
    let parts = |p: &str| -> Option<Vec<String>> {
        let norm = normalize_grant_path(p);
        summonr_proto::util::validate_root(&norm).ok()?;
        Some(norm.split('/').filter(|x| !x.is_empty()).map(String::from).collect())
    };
    match (parts(root), parts(dir)) {
        (Some(r), Some(d)) => r.starts_with(&d),
        _ => false,
    }
}

/// Whether `v` is a pure unrendered template placeholder such as
/// `${inputs.target}` used during static ritual validation (before runtime
/// rendering). Any path separator, `..`, backslash, or control character
/// disqualifies it so traversal strings can never masquerade as placeholders.
fn is_static_template_placeholder(v: &str) -> bool {
    v.starts_with("${")
        && v.ends_with('}')
        && v.len() > 3
        && !v.contains('/')
        && !v.contains('\\')
        && !v.contains("..")
        && !v.chars().any(char::is_control)
}

fn is_valid_dir_scope_value(v: &str) -> bool {
    is_static_template_placeholder(v) || summonr_proto::util::validate_root(v).is_ok()
}

/// Greatest lower bound (intersection) of two `on` or `into` scope maps, or
/// `None` when they are disjoint (or contain an invalid directory `under`
/// constraint on a directory-rooted `on` map).
///
/// For directory-rooted reagents (`file`, `sight`):
/// - `root` and `under` are normalized via [`normalize_grant_path`].
/// - When `is_on` is `true`, `under` is a directory subtree constraint checked
///   via [`root_is_under`]; two `under` values meet at the deeper directory (or
///   are disjoint), and `under` + `root` narrows to `root` when
///   `root_is_under(root, under)` holds (disjoint otherwise).
/// - When `is_on` is `false` (`into`), `root` and `under` require exact
///   normalized equality.
/// - Non-directory keys (and all keys on non-directory-rooted reagents)
///   require exact equality.
pub fn meet_scope_maps(
    reagent: &str,
    is_on: bool,
    a: &BTreeMap<String, String>,
    b: &BTreeMap<String, String>,
) -> Option<BTreeMap<String, String>> {
    let mut a = a.clone();
    let mut b = b.clone();
    if has_directory_roots(reagent) {
        for map in [&mut a, &mut b] {
            for key in ["root", "under"] {
                if let Some(val) = map.get_mut(key) {
                    *val = normalize_grant_path(val);
                    if !is_valid_dir_scope_value(val) {
                        return None;
                    }
                }
            }
        }
        if is_on {
            let dirs: Vec<String> = [a.remove("under"), b.remove("under")]
                .into_iter()
                .flatten()
                .collect();
            match a.get("root").or(b.get("root")) {
                // A root (equal on both sides, checked below) under every directory.
                Some(r) => {
                    if !dirs.iter().all(|d| root_is_under(r, d)) {
                        return None;
                    }
                }
                // Only directories: the deeper one, if one contains the other.
                None => {
                    if let Some(deepest) = dirs
                        .iter()
                        .find(|d| dirs.iter().all(|o| root_is_under(d, o)))
                    {
                        a.insert("under".into(), deepest.clone());
                    } else if !dirs.is_empty() {
                        return None;
                    }
                }
            }
        }
    }
    if a.iter().any(|(k, v)| b.get(k).is_some_and(|w| w != v)) {
        return None;
    }
    a.extend(b);
    Some(a)
}

pub fn intersect_grants(left: &[Grant], right: &[Grant]) -> Vec<Grant> {
    let mut out = Vec::new();
    for a in left {
        for b in right {
            if a.reagent != b.reagent || a.action != b.action {
                continue;
            }
            if let (Some(on), Some(into)) = (
                meet_scope_maps(&a.reagent, true, &a.on, &b.on),
                meet_scope_maps(&a.reagent, false, &a.into, &b.into),
            ) {
                let g = Grant {
                    reagent: a.reagent.clone(),
                    action: a.action.clone(),
                    on,
                    into,
                    hold: a.hold.max(b.hold),
                    open_targets: a.open_targets && b.open_targets,
                };
                if !out.contains(&g) {
                    out.push(g);
                }
            }
        }
    }
    out
}

impl Grant {
    /// An empty scope on the grant means "any"; otherwise every key the grant
    /// names must match what is needed.
    ///
    /// On file and sight grants, `under: DIR` in `on` covers a needed `root`
    /// in `on` that is DIR or lies beneath it (see [`root_is_under`]). Path
    /// keys in `into` are compared by normalized equality only.
    pub fn covers(&self, need: &Grant) -> bool {
        let dir_roots = has_directory_roots(&self.reagent);
        if dir_roots {
            let paths_valid = |m: &BTreeMap<String, String>| {
                ["root", "under"].iter().all(|k| {
                    m.get(*k).is_none_or(|v| {
                        let norm = normalize_grant_path(v);
                        is_valid_dir_scope_value(&norm)
                    })
                })
            };
            if !paths_valid(&self.on)
                || !paths_valid(&self.into)
                || !paths_valid(&need.on)
                || !paths_valid(&need.into)
            {
                return false;
            }
        }
        let scope_ok = |have: &BTreeMap<String, String>, want: &BTreeMap<String, String>| {
            have.iter().all(|(k, v)| {
                if dir_roots && (k == "root" || k == "under") {
                    want.get(k)
                        .is_some_and(|nv| normalize_grant_path(nv) == normalize_grant_path(v))
                } else {
                    want.get(k) == Some(v)
                }
            })
        };
        let on_ok = || {
            self.on.iter().all(|(k, v)| {
                if k == "under" && dir_roots {
                    want_under(need, v)
                } else if k == "root" && dir_roots {
                    need.on
                        .get(k)
                        .is_some_and(|nv| normalize_grant_path(nv) == normalize_grant_path(v))
                } else {
                    need.on.get(k) == Some(v)
                }
            })
        };
        self.reagent == need.reagent
            && self.action == need.action
            && on_ok()
            && scope_ok(&self.into, &need.into)
    }

    /// Whether two grants name the exact same scope, ignoring floor and open_targets.
    pub fn same_scope(&self, other: &Grant) -> bool {
        if self.reagent != other.reagent || self.action != other.action {
            return false;
        }
        if has_directory_roots(&self.reagent) {
            let norm = |m: &BTreeMap<String, String>| -> BTreeMap<String, String> {
                m.iter()
                    .map(|(k, v)| {
                        let v = if k == "root" || k == "under" {
                            normalize_grant_path(v)
                        } else {
                            v.clone()
                        };
                        (k.clone(), v)
                    })
                    .collect()
            };
            norm(&self.on) == norm(&other.on) && norm(&self.into) == norm(&other.into)
        } else {
            self.on == other.on && self.into == other.into
        }
    }

    pub fn describe(&self) -> String {
        let mut s = format!("{}.{}", self.reagent, self.action);
        for (k, v) in &self.on {
            s.push_str(&format!(" on {k}={v}"));
        }
        for (k, v) in &self.into {
            s.push_str(&format!(" into {k}={v}"));
        }
        if self.hold != Floor::Never {
            s.push_str(&format!(" hold={}", self.hold));
        }
        if self.open_targets {
            s.push_str(" targets=open");
        }
        s
    }
}

/// Whether `need` asks for a root under `dir`, or for a directory under it.
fn want_under(need: &Grant, dir: &str) -> bool {
    match (need.on.get("root"), need.on.get("under")) {
        (Some(r), _) => root_is_under(r, dir),
        (None, Some(d)) => root_is_under(d, dir),
        (None, None) => false,
    }
}

/// Maximum number of grant atoms a single `Requirement` may expand into
/// via cartesian product over `into` list scopes (prevents OOM DoS).
pub const MAX_REQUIREMENT_ATOMS: usize = 1024;

impl Requirement {
    /// Checked expansion of a `Requirement` into atomic `Grant`s.
    /// Fails closed on empty `into` list scopes (`[]`) and caps cartesian
    /// product cardinality at [`MAX_REQUIREMENT_ATOMS`].
    pub fn atoms_checked(&self) -> Result<Vec<Grant>, String> {
        let mut out = vec![Grant {
            reagent: self.reagent.clone(),
            action: self.action.clone(),
            on: self.on.clone(),
            into: BTreeMap::new(),
            ..Default::default()
        }];
        for (k, v) in &self.into {
            let values: Vec<String> = match v {
                Value::Array(a) => {
                    if a.is_empty() {
                        return Err(format!(
                            "requirement `{}.{}` has empty `into.{k}` scope list",
                            self.reagent, self.action
                        ));
                    }
                    a.iter().map(plain_string).collect()
                }
                other => vec![plain_string(other)],
            };
            let next_len = out.len().saturating_mul(values.len());
            if next_len > MAX_REQUIREMENT_ATOMS {
                return Err(format!(
                    "requirement `{}.{}` cartesian scope expansion exceeds {MAX_REQUIREMENT_ATOMS} atoms",
                    self.reagent, self.action
                ));
            }
            let mut next = Vec::with_capacity(next_len);
            for g in &out {
                for val in &values {
                    let mut g2 = g.clone();
                    g2.into.insert(k.clone(), val.clone());
                    next.push(g2);
                }
            }
            out = next;
        }
        Ok(out)
    }

    pub fn atoms(&self) -> Vec<Grant> {
        match self.atoms_checked() {
            Ok(atoms) => atoms,
            Err(reason) => vec![Grant {
                reagent: format!("\0invalid-requirement:{reason}"),
                action: "\0denied".into(),
                ..Default::default()
            }],
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Mana {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<String>,
    /// How long `finally` steps may take, from when they start, whatever
    /// was left of `time`. Default 30s, at most 10m.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_time: Option<String>,
}

impl Mana {
    pub fn time_ms(&self) -> Result<Option<u64>, String> {
        self.time
            .as_deref()
            .map(summonr_proto::util::parse_duration)
            .transpose()
            .map_err(|e| format!("mana.time: {e}"))
    }

    pub fn cost_microusd(&self) -> Result<Option<u64>, String> {
        self.cost
            .as_deref()
            .map(summonr_proto::util::parse_cost_microusd)
            .transpose()
            .map_err(|e| format!("mana.cost: {e}"))
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct DriftPolicy {
    /// `note`, `warn` (default) or `refuse` when the backend fingerprint no
    /// longer matches the recorded baseline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_mismatch: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    // native operation
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<BTreeMap<String, Value>>,
    /// After the operation, observe the resulting state and compare it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<Verify>,
    /// True (or a reference to a boolean) records the operation as a petition
    /// awaiting approval instead of performing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<Value>,
    /// Allow an unbound petition only when this operation has no binding adapter.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unbound: bool,
    /// Opt out of the compile-time write-target ward on this operation step.
    /// Accepted as `open_target: true` (plain) or `unwarded_target: true` (themed).
    #[serde(default, alias = "unwarded_target", skip_serializing_if = "std::ops::Not::not")]
    pub open_target: bool,
    /// How long this step's petitions wait for a decision (e.g. `"10m"`),
    /// overriding the global `petition_ttl` but never exceeding it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub petition_ttl: Option<String>,
    /// A write's `efference-forecast/1`: the files it expects to touch and
    /// the invariants it keeps. Sealed before dispatch; the residual after it
    /// is the surprise. An object, its JSON text, or a reference to either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forecast: Option<Value>,
    // model step
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelStep>,
    // ritual step
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ritual: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    // bounded iteration
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub each: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<Step>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<String>,
    /// `each` only: keep just these body steps' outputs in each item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<u32>,
    // condition
    #[serde(rename = "if", default, skip_serializing_if = "Option::is_none")]
    pub cond: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub then: Option<Vec<Step>>,
    // multi-way literal match
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub match_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cases: Option<BTreeMap<String, Vec<Step>>>,
    #[serde(rename = "else", default, skip_serializing_if = "Option::is_none")]
    pub otherwise: Option<Vec<Step>>,
    /// `if` only: the branch run when the condition reads output that an
    /// abstention withheld, so it is neither true nor false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown: Option<Vec<Step>>,
    // ergonomic shorthands (desugared by normalize)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assert: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    // recovery policy (Operation and Model steps)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Vec<Step>>,
    /// Mechanically exclude/downgrade unpinned `hearsay` claims in this step's
    /// output (including fallback and child ritual outputs) at 0 mana.
    #[serde(default, skip_serializing_if = "is_false")]
    pub forbid_hearsay: bool,
}

/// A read-back that turns "the tool said it worked" into "the runtime
/// observed the expected state".
#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Verify {
    pub observe: String,
    #[serde(default)]
    pub arguments: BTreeMap<String, Value>,
    pub expect: BTreeMap<String, Value>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct ModelStep {
    /// A model pinned for this step. It is not affected by a `through` override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A closed set of models the step may run on, chosen per run by
    /// `choose`. Every member is known before the run (model sites,
    /// fingerprints, rehearsal); a choice outside the set is invalid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub one_of: Option<Vec<String>>,
    /// With `one_of`: a single reference whose value names the member to run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choose: Option<String>,
    #[serde(default)]
    pub settings: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default)]
    pub bind: Vec<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
    /// Keep property order of `schema` as written when sent to model providers,
    /// and bind that order into the ritual's content hash. Accepts `true` (or
    /// `inscribed_order: true`) in authored YAML/JSON, and normalizes to a map
    /// of JSON Pointers to ordered property names.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "inscribed_order",
        deserialize_with = "summonr_proto::schema::deserialize_opt_schema_order"
    )]
    pub schema_order: Option<summonr_proto::schema::SchemaOrder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abstain_if: Option<String>,
    /// Image handles shown to the model: references only, never literals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Images>,
}

/// One reference (possibly to a list of handles) or a list of references.
#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(untagged)]
pub enum Images {
    One(String),
    Many(Vec<String>),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Operation,
    Model,
    Ritual,
    Each,
    If,
    Match,
}

impl Ritual {
    /// Every direct `ritual:` step reference in `steps` and `finally`,
    /// depth-first, as `(name, pinned_version)`.
    pub fn direct_child_refs(&self) -> Vec<(String, Option<u32>)> {
        self.child_ritual_steps()
            .into_iter()
            .filter_map(|s| s.ritual.as_ref().map(|name| (name.clone(), s.version)))
            .collect()
    }

    /// Every direct `ritual:` step in `steps` and `finally`, depth-first,
    /// including those inside loops, branches and fallbacks.
    pub fn child_ritual_steps(&self) -> Vec<&Step> {
        lint::walk(&self.steps)
            .chain(lint::walk(&self.finally))
            .filter(|s| s.ritual.is_some())
            .collect()
    }
}

impl Requirement {
    /// Whether any scope value is a template (`${inputs.x}`), so the
    /// requirement can be rendered only with the run's inputs.
    pub fn is_templated(&self) -> bool {
        self.on.values().any(|v| v.contains("${"))
            || self.into.values().any(|v| v.to_string().contains("${"))
    }
}

impl Step {
    /// Direct child step blocks in canonical order: `each` body, `if`/`match`
    /// branches (`then`, `cases`, `else`), and `fallback`.
    pub fn child_blocks(&self) -> impl DoubleEndedIterator<Item = &[Step]> {
        let mut out: Vec<&[Step]> = Vec::new();
        if let Some(s) = self.steps.as_deref() {
            out.push(s);
        }
        if let Some(s) = self.then.as_deref() {
            out.push(s);
        }
        if let Some(cases) = &self.cases {
            for b in cases.values() {
                out.push(b.as_slice());
            }
        }
        if let Some(s) = self.otherwise.as_deref() {
            out.push(s);
        }
        if let Some(s) = self.unknown.as_deref() {
            out.push(s);
        }
        if let Some(s) = self.fallback.as_deref() {
            out.push(s);
        }
        out.into_iter()
    }

    /// Mutable direct child step blocks in canonical order: `each` body,
    /// `if`/`match` branches (`then`, `cases`, `else`), and `fallback`.
    pub fn child_blocks_mut(&mut self) -> impl Iterator<Item = &mut [Step]> {
        let mut out: Vec<&mut [Step]> = Vec::new();
        if let Some(s) = self.steps.as_deref_mut() {
            out.push(s);
        }
        if let Some(s) = self.then.as_deref_mut() {
            out.push(s);
        }
        if let Some(cases) = &mut self.cases {
            for b in cases.values_mut() {
                out.push(b.as_mut_slice());
            }
        }
        if let Some(s) = self.otherwise.as_deref_mut() {
            out.push(s);
        }
        if let Some(s) = self.unknown.as_deref_mut() {
            out.push(s);
        }
        if let Some(s) = self.fallback.as_deref_mut() {
            out.push(s);
        }
        out.into_iter()
    }

    pub fn kind(&self) -> Result<Kind, String> {
        let mut kinds = Vec::new();
        if self.operation.is_some() {
            kinds.push(Kind::Operation);
        }
        if self.model.is_some() {
            kinds.push(Kind::Model);
        }
        if self.ritual.is_some() {
            kinds.push(Kind::Ritual);
        }
        if self.each.is_some() {
            kinds.push(Kind::Each);
        }
        if self.cond.is_some() {
            kinds.push(Kind::If);
        }
        if self.match_expr.is_some() {
            kinds.push(Kind::Match);
        }
        if kinds.len() == 1 {
            let k = kinds[0];
            let forbidden = (k != Kind::Operation
                && (self.verify.is_some()
                    || self.hold.is_some()
                    || self.petition_ttl.is_some()
                    || self.forecast.is_some()))
                || (!matches!(k, Kind::Operation | Kind::Ritual) && self.arguments.is_some())
                || (k != Kind::Ritual && (self.version.is_some() || self.hash.is_some()))
                || (k != Kind::Each
                    && (self.each.is_some()
                        || self.steps.is_some()
                        || self.parallel.is_some()
                        || self.on_failure.is_some()
                        || self.keep.is_some()))
                || (!matches!(k, Kind::Operation | Kind::Model)
                    && (self.retry.is_some() || self.fallback.is_some()))
                || (k != Kind::If && (self.then.is_some() || self.unknown.is_some()))
                || (k != Kind::Match && self.cases.is_some())
                || (!matches!(k, Kind::If | Kind::Match) && self.otherwise.is_some());
            if forbidden {
                return Err("step contains modifiers that do not apply to its kind".into());
            }
        }
        match kinds.as_slice() {
            [k] => Ok(*k),
            [] => Err("a step must be one of: operation, model, ritual, each, if, match".into()),
            _ => Err("a step may be only one of: operation, model, ritual, each, if, match".into()),
        }
    }
}

pub fn plain_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------- expressions


mod diff;
mod expr;
mod inputs;
mod lint;
pub use lint::{lint, return_dependencies};
mod parse;
mod template;
mod types;
mod validate;

pub use diff::{
    diff_revisions, execution_class, is_offline_executable, ChildChange, ContractDiff, EffectDelta,
    EffectSummary, InputTypeChange, ManaAxisDelta, ManaChange, ManaDelta, ModelDelta,
    ReturnTypeChange, RevisionDiff, RevisionKind,
};

pub use expr::{
    compare_values, descend, eval, eval_condition, eval_condition_with_limit, eval_truth, eval_truth_src, eval_with_limit, expr_refs_outside_unknown, Truth,
    expr_refs, parse_expr, show, validate_distinct_by, values_equal, Env, Expr,
};
pub use inputs::{
    check_schema, coerce, expand_schema, resolve_authority_inputs, resolve_inputs,
    user_only_changes,
};
pub use parse::{
    canonical_json, canonical_value, collect_schema_orders, content_hash, decode_stored,
    decode_stored_value, definition_error, legacy_content_hash, parse_definition, parse_file,
    parse_yaml_value, prepare_with_reader, Resolved, Resolver,
};
pub use template::{render_template, render_value, render_value_sharing, template_refs, RenderBudget, TEMPLATE_REPEAT_BYTES};
pub use types::{closed_obj, image_handle_type, nullable, Effect, Ty};
pub use validate::{
    model_sites, validate_with_catalog, EmptyCatalog, ToolCatalog, ValidationReport,
};

/// The error message for a definition that fails validation: the first
/// problem in full, so a caller reading only `error.message` can act on it.
pub fn contract_message(errors: &[String]) -> String {
    match errors {
        [] => "definition does not satisfy its contract".into(),
        [one] => format!("definition does not satisfy its contract: {one}"),
        [first, rest @ ..] => format!(
            "definition does not satisfy its contract: {first} (and {} more in data.diagnostics)",
            rest.len()
        ),
    }
}

#[cfg(test)]
mod whet_p14_tests {
    use super::*;

    /// Tycho Phase 14 whet (`foil-summonr-63c910b4`, `foil-summonr-118fea57`):
    /// Verify `InputDecl` deserialization for `list<T>`/`array<T>` strings
    /// (requiring BOTH prefix and trailing `>`) and compact `[T]` sequences
    /// (requiring `arr.len() == 1`).
    #[test]
    fn whet_p14_kills_input_decl_list_angle_and_compact_array_mutants() {
        // Kills `foil-summonr-63c910b4` (`&& t.ends_with('>')` -> `|| t.ends_with('>')`).
        let ok_list: InputDecl = serde_yaml::from_str("\"list<string>\"").unwrap();
        assert_eq!(ok_list.ty, "array");
        assert_eq!(ok_list.schema, Some(json!("list<string>")));

        let ok_array: InputDecl = serde_yaml::from_str("\"array<integer>\"").unwrap();
        assert_eq!(ok_array.ty, "array");
        assert_eq!(ok_array.schema, Some(json!("array<integer>")));

        let missing_close: InputDecl = serde_yaml::from_str("\"list<string\"").unwrap();
        assert_eq!(missing_close.ty, "list<string");
        assert_eq!(missing_close.schema, None);

        let stray_close: InputDecl = serde_yaml::from_str("\"foo>\"").unwrap();
        assert_eq!(stray_close.ty, "foo>");
        assert_eq!(stray_close.schema, None);

        // Kills `foil-summonr-118fea57` (`arr.len() != 1` -> `arr.len() == 1`).
        let compact_ok: InputDecl = serde_yaml::from_str("[string]").unwrap();
        assert_eq!(compact_ok.ty, "array");
        assert_eq!(
            compact_ok.schema,
            Some(json!({"type": "array", "items": "string"}))
        );
        assert!(serde_yaml::from_str::<InputDecl>("[]").is_err());
        assert!(serde_yaml::from_str::<InputDecl>("[string, integer]").is_err());
    }

    #[test]
    fn r20_0003_input_decl_preserves_user_only_on_all_schema_forms() {
        let raw_obj: InputDecl =
            serde_json::from_str(r#"{"type":"object","user_only":true}"#).unwrap();
        assert!(raw_obj.user_only, "raw object schema must preserve user_only");

        let compact_obj: InputDecl =
            serde_json::from_str(r#"{"a":"string","user_only":true}"#).unwrap();
        assert!(
            compact_obj.user_only,
            "compact object schema must preserve user_only"
        );
        assert_eq!(compact_obj.schema, Some(json!({"a": "string"})));

        let full_schema: InputDecl = serde_json::from_str(
            r#"{"type":"object","properties":{"a":{"type":"string"}},"user_only":true}"#,
        )
        .unwrap();
        assert!(full_schema.user_only);
    }

    #[test]
    fn r20_0003_requirement_atoms_fails_closed_on_empty_and_caps_cartesian() {
        let empty_req = Requirement {
            reagent: "mail".into(),
            action: "move".into(),
            on: BTreeMap::new(),
            into: BTreeMap::from([("folder".into(), json!([]))]),
        };
        assert!(empty_req.atoms_checked().is_err());
        let atoms = empty_req.atoms();
        assert_eq!(atoms.len(), 1, "must not collapse to 0 grants");
        let wildcard = Grant {
            reagent: "mail".into(),
            action: "move".into(),
            ..Default::default()
        };
        assert!(
            !wildcard.covers(&atoms[0]),
            "sentinel grant must never be covered by any real grant"
        );

        // 6 keys x 20 values = 64,000,000 -> must fail closed without OOM.
        let mut big_into = BTreeMap::new();
        let twenty: Vec<Value> = (0..20).map(|i| json!(format!("v{i}"))).collect();
        for k in 0..6 {
            big_into.insert(format!("k{k}"), Value::Array(twenty.clone()));
        }
        let big_req = Requirement {
            reagent: "mail".into(),
            action: "move".into(),
            on: BTreeMap::new(),
            into: big_into,
        };
        assert!(big_req.atoms_checked().is_err());
        let big_atoms = big_req.atoms();
        assert_eq!(big_atoms.len(), 1);
        assert!(!wildcard.covers(&big_atoms[0]));
    }

    #[test]
    fn r20_0003_grant_denies_unknown_fields_and_rejects_traversal() {
        let unknown_json = r#"{"reagent":"file","action":"read","on":{},"into":{},"unknown_policy":true}"#;
        assert!(serde_json::from_str::<Grant>(unknown_json).is_err());

        let bad_on = BTreeMap::from([("root".into(), "/work/../escape".into())]);
        assert!(
            meet_scope_maps("file", true, &bad_on, &bad_on).is_none(),
            "meet_scope_maps must reject .. even when dirs is empty"
        );
        assert!(
            meet_scope_maps("file", false, &bad_on, &bad_on).is_none(),
            "meet_scope_maps must reject .. in into map"
        );

        let wildcard_file = Grant {
            reagent: "file".into(),
            action: "read".into(),
            on: BTreeMap::new(),
            into: BTreeMap::new(),
            ..Default::default()
        };
        let traversal_need = Grant {
            reagent: "file".into(),
            action: "read".into(),
            on: BTreeMap::from([("root".into(), "/work/../escape".into())]),
            into: BTreeMap::new(),
            ..Default::default()
        };
        assert!(
            !wildcard_file.covers(&traversal_need),
            "empty grant.on must never cover invalid .. traversal paths"
        );
    }
}
