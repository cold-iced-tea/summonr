//! Strict socket request DTOs. Arbitrary ritual inputs remain task-owned JSON.
use crate::{ritual::Mana, rpc::RpcErr};
use serde::{de::DeserializeOwned, Deserialize, Deserializer};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub trait Validate {
    fn validate(&self) -> Result<(), String> {
        Ok(())
    }
}
pub fn decode<T: DeserializeOwned + Validate>(value: Value) -> Result<T, RpcErr> {
    let request: T = serde_json::from_value(value).map_err(|e| {
        let message = e.to_string();
        if message.contains("unknown field `essence`") && message.contains("`mana`") {
            RpcErr::invalid(format!("{message}. Send `mana` instead of `essence`."))
        } else {
            RpcErr::invalid(message)
        }
    })?;
    request.validate().map_err(RpcErr::invalid)?;
    Ok(request)
}
pub(crate) fn decode_raw<T: DeserializeOwned>(value: Value) -> Result<T, RpcErr> {
    serde_json::from_value(value).map_err(|e| RpcErr::invalid(e.to_string()))
}
fn nonempty<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let s = String::deserialize(d)?;
    if s.trim().is_empty() {
        Err(serde::de::Error::custom("must be a nonempty string"))
    } else {
        Ok(s)
    }
}
fn cwd() -> String {
    ".".into()
}
fn list_limit() -> u32 {
    100
}
fn events_limit() -> u32 {
    500
}
fn sample_count() -> u32 {
    10
}
fn one() -> u32 {
    1
}
fn lease() -> u64 {
    300000
}
fn range(value: u64, max: u64, label: &str) -> Result<(), String> {
    if value == 0 || value > max {
        Err(format!("{label} must be 1..{max}"))
    } else {
        Ok(())
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Invoke {
    #[serde(deserialize_with = "nonempty")]
    pub target: String,
    pub version: Option<u32>,
    pub model: Option<String>,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub args: Map<String, Value>,
    #[serde(default = "cwd")]
    #[allow(dead_code)]
    pub cwd: String,
    #[serde(default)]
    pub caller: String,
    pub expected_hash: Option<String>,
    /// Absolute path of a cassette to record this run into.
    pub record: Option<String>,
    /// Absolute path of a cassette to replay this run from.
    pub replay: Option<String>,
    /// Turn unused recorded entries during replay into a `drifted` outcome (exit 12).
    #[serde(default)]
    pub strict: bool,
    /// Answer writes with what they would do instead of doing them.
    #[serde(default)]
    pub simulate: bool,
    /// File pending `authority.grant` petitions when standing grants are missing.
    #[serde(default)]
    pub petition_missing: bool,
    /// Named cassette in `<state>/cassettes/<name>.json` for safe MCP recording.
    pub cassette_record: Option<String>,
    /// Named cassette in `<state>/cassettes/<name>.json` for safe MCP replay.
    pub cassette_replay: Option<String>,
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub limits: Mana,
    /// Set only inside the core for drills: model answers are scripted, so
    /// no backend is consulted for drift. Never read from a request.
    #[serde(skip)]
    pub scripted: bool,
}
impl Validate for Invoke {
    fn validate(&self) -> Result<(), String> {
        if self.version == Some(0) {
            return Err("version must be positive".into());
        }
        if self.model.as_ref().is_some_and(|s| s.trim().is_empty()) {
            return Err("model must not be empty".into());
        }
        if let Some(r) = &self.record {
            validate_cassette_path(r, "recording path")?;
        }
        if let Some(r) = &self.replay {
            validate_cassette_path(r, "replay path")?;
            if self.record.is_some() {
                return Err("replaying cannot be combined with recording".into());
            }
        }
        let valid_cassette_name = |n: &str| {
            !n.is_empty()
                && n.len() <= 128
                && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        };
        if let Some(n) = &self.cassette_record {
            if !valid_cassette_name(n) {
                return Err("cassette_record must be alphanumeric, `-`, or `_`".into());
            }
            if self.record.is_some() || self.replay.is_some() || self.cassette_replay.is_some() {
                return Err("cannot combine cassette_record with another record/replay option".into());
            }
        }
        if let Some(n) = &self.cassette_replay {
            if !valid_cassette_name(n) {
                return Err("cassette_replay must be alphanumeric, `-`, or `_`".into());
            }
            if self.record.is_some() || self.replay.is_some() || self.cassette_record.is_some() {
                return Err("cannot combine cassette_replay with another record/replay option".into());
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PetitionRequest {
    #[serde(deserialize_with = "nonempty")]
    pub ritual: String,
    #[serde(default)]
    pub args: Map<String, Value>,
}
impl Validate for PetitionRequest {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}
impl Validate for Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Named {
    pub name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    pub peer: String,
}
pub const MAX_PROPOSAL_DEFINITION_BYTES: usize = 128 * 1024;
/// Maximum total trials (`models * settings * cases`) allowed in one sweep request.
pub const MAX_SWEEP_TRIALS: usize = 1024;

fn validate_cassette_path(raw: &str, what: &str) -> Result<(), String> {
    if raw.trim().is_empty() || raw.chars().any(char::is_control) {
        return Err(format!("{what} must not be empty or contain control characters"));
    }
    let path = std::path::Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("{what} must be absolute"));
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!("{what} must not contain `..` traversal components"));
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!("{what} must not be a symlink"));
        }
    }
    Ok(())
}

/// Counts serialized JSON bytes without allocating the output string, failing
/// immediately once `limit` is exceeded.
struct BoundedSizeWriter {
    written: usize,
    limit: usize,
}

impl std::io::Write for BoundedSizeWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.written = self.written.saturating_add(buf.len());
        if self.written > self.limit {
            return Err(std::io::Error::other("size limit exceeded"));
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn check_object_or_string_size(value: &Value, max_bytes: usize, what: &str, kind_err: &str) -> Result<(), String> {
    match value {
        Value::String(s) => {
            if s.len() > max_bytes {
                return Err(format!("{what} must be at most {max_bytes} bytes"));
            }
            Ok(())
        }
        Value::Object(_) => {
            let mut w = BoundedSizeWriter {
                written: 0,
                limit: max_bytes,
            };
            serde_json::to_writer(&mut w, value)
                .map_err(|_| format!("{what} must be at most {max_bytes} bytes"))
        }
        _ => Err(kind_err.into()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compile {
    pub definition: Value,
}
impl Validate for Compile {
    fn validate(&self) -> Result<(), String> {
        check_object_or_string_size(
            &self.definition,
            MAX_PROPOSAL_DEFINITION_BYTES,
            "definition",
            "definition must be a ritual object or YAML/JSON string",
        )
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrillInline {
    #[serde(deserialize_with = "nonempty")]
    pub ritual: String,
    pub version: Option<u32>,
    pub cases: Value,
    #[serde(default)]
    pub caller: Option<String>,
}
impl Validate for DrillInline {
    fn validate(&self) -> Result<(), String> {
        if self.version == Some(0) {
            return Err("version must be positive".into());
        }
        check_object_or_string_size(
            &self.cases,
            MAX_PROPOSAL_DEFINITION_BYTES,
            "cases",
            "cases must be a drill object or YAML/JSON string",
        )
    }
}
/// The most cases one draft drill may run.
pub const MAX_DRAFT_DRILL_CASES: usize = 32;

/// A drill of an unsaved definition. Everything it runs is sealed: see
/// `io::Gated::sealed`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrillDraft {
    pub definition: String,
    pub cases: Value,
}
impl Validate for DrillDraft {
    fn validate(&self) -> Result<(), String> {
        if self.definition.trim().is_empty() || self.definition.len() > MAX_PROPOSAL_DEFINITION_BYTES {
            return Err(format!(
                "definition must be nonempty and at most {MAX_PROPOSAL_DEFINITION_BYTES} bytes"
            ));
        }
        check_object_or_string_size(
            &self.cases,
            MAX_PROPOSAL_DEFINITION_BYTES,
            "cases",
            "cases must be a drill object or YAML/JSON string",
        )
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionOpen {
    pub name: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub mana: Mana,
}
impl Validate for SessionOpen {
    fn validate(&self) -> Result<(), String> {
        if self.model.as_ref().is_some_and(|s| s.trim().is_empty()) {
            return Err("model must not be empty".into());
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionId {
    #[serde(deserialize_with = "nonempty")]
    pub session: String,
}
impl Validate for SessionId {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSoul {
    #[serde(deserialize_with = "nonempty")]
    pub session: String,
    pub text: String,
}
impl Validate for SessionSoul {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionBind {
    #[serde(deserialize_with = "nonempty")]
    pub session: String,
    #[serde(deserialize_with = "nonempty")]
    pub name: String,
    pub document: Option<String>,
    pub text: String,
}
impl Validate for SessionBind {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionImbue {
    #[serde(deserialize_with = "nonempty")]
    pub session: String,
    pub model: Option<String>,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    pub mana: Option<Mana>,
}
impl Validate for SessionImbue {
    fn validate(&self) -> Result<(), String> {
        if self.model.as_ref().is_some_and(|s| s.trim().is_empty()) {
            return Err("model must not be empty".into());
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionBid {
    #[serde(deserialize_with = "nonempty")]
    pub session: String,
    #[serde(deserialize_with = "nonempty")]
    pub prompt: String,
    pub schema: Option<Value>,
}
impl Validate for SessionBid {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionLethe {
    #[serde(deserialize_with = "nonempty")]
    pub session: String,
    pub keep: Option<usize>,
}
impl Validate for SessionLethe {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionInscribe {
    #[serde(deserialize_with = "nonempty")]
    pub session: String,
    #[serde(deserialize_with = "nonempty")]
    pub ritual: String,
    #[serde(default)]
    pub replace: bool,
}
impl Validate for SessionInscribe {}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SweepCase {
    pub id: Option<String>,
    #[serde(default)]
    pub inputs: Map<String, Value>,
    pub expect: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sweep {
    #[serde(deserialize_with = "nonempty")]
    pub ritual: String,
    pub version: Option<u32>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub settings: Vec<BTreeMap<String, String>>,
    #[serde(default)]
    pub cases: Vec<SweepCase>,
    #[serde(default)]
    pub live: bool,
    /// Optional aggregate monetary ceiling across all trials in the sweep (e.g. `"$2.50"`).
    #[serde(default)]
    pub max_cost: Option<String>,
}
impl Validate for Sweep {
    fn validate(&self) -> Result<(), String> {
        if self.version == Some(0) {
            return Err("version must be positive".into());
        }
        if self.models.iter().any(|m| m.trim().is_empty()) {
            return Err("model must not be empty".into());
        }
        let trials = self
            .models
            .len()
            .max(1)
            .checked_mul(self.settings.len().max(1))
            .and_then(|n| n.checked_mul(self.cases.len().max(1)))
            .unwrap_or(usize::MAX);
        if trials > MAX_SWEEP_TRIALS {
            return Err(format!(
                "sweep matrix exceeds maximum of {MAX_SWEEP_TRIALS} trials"
            ));
        }
        if let Some(c) = &self.max_cost {
            crate::util::parse_cost_microusd(c).map_err(|e| format!("max_cost: {e}"))?;
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Judge {
    #[serde(deserialize_with = "nonempty")]
    pub experiment: String,
    pub touchstone: Option<String>,
}
impl Validate for Judge {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Weigh {
    #[serde(deserialize_with = "nonempty")]
    pub experiment: String,
    pub against: Option<String>,
}
impl Validate for Weigh {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FenceList {
    pub summon: Option<String>,
    #[serde(default)]
    pub pending: bool,
}
impl Validate for FenceList {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FenceResolve {
    #[serde(deserialize_with = "nonempty")]
    pub fence_key: String,
    #[serde(deserialize_with = "nonempty")]
    pub action: String,
}
impl Validate for FenceResolve {
    fn validate(&self) -> Result<(), String> {
        if !matches!(self.action.as_str(), "applied" | "clear") {
            return Err("action must be `applied` or `clear`".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Summon {
    #[serde(deserialize_with = "nonempty")]
    pub summon: String,
    /// Only the outcome, result, usage and child runs; no effects or fences.
    #[serde(default)]
    pub brief: bool,
    /// Read where the request is authorized, before it is decoded.
    #[serde(default)]
    #[allow(dead_code)]
    pub caller: Option<String>,
}
impl Validate for Summon {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recast {
    #[serde(deserialize_with = "nonempty")]
    pub summon: String,
    #[serde(deserialize_with = "nonempty")]
    pub from_step: String,
    pub model: Option<String>,
}
impl Validate for Recast {
    fn validate(&self) -> Result<(), String> {
        if self.model.as_ref().is_some_and(|s| s.trim().is_empty()) {
            return Err("model must not be empty".into());
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wait {
    #[serde(deserialize_with = "nonempty")]
    pub summon: String,
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub brief: bool,
    /// Cancel the summon if this client goes away before the wait ends.
    /// Read by the connection loop, which watches the client (`watch_for_drop`).
    #[serde(default)]
    #[allow(dead_code)]
    pub cancel_on_drop: bool,
    /// Optional caller declaration (e.g. `"agent"`) on unsigned connections.
    #[serde(default)]
    #[allow(dead_code)]
    pub caller: Option<String>,
}
impl Validate for Wait {
    fn validate(&self) -> Result<(), String> {
        if self.timeout_ms.is_some_and(|t| t > 86400000) {
            Err("timeout_ms must be at most one day".into())
        } else {
            Ok(())
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Events {
    #[serde(deserialize_with = "nonempty")]
    pub summon: String,
    #[serde(default)]
    pub after: u64,
    #[serde(default = "events_limit")]
    pub limit: u32,
    #[serde(default)]
    pub slim: bool,
    /// Read where the request is authorized, before it is decoded.
    #[serde(default)]
    #[allow(dead_code)]
    pub caller: Option<String>,
}
impl Validate for Events {
    fn validate(&self) -> Result<(), String> {
        range(self.limit.into(), 10000, "limit")?;
        if self.after > i64::MAX as u64 {
            Err("after exceeds sequence range".into())
        } else {
            Ok(())
        }
    }
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ListScope {
    #[default]
    Active,
    Ended,
    Children,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    #[serde(default)]
    pub scope: ListScope,
    pub summon: Option<String>,
    #[serde(default = "list_limit")]
    pub limit: u32,
    /// With the ended scope: only summons that ended strictly before this summon ID.
    #[serde(default)]
    pub before: Option<String>,
    /// With the children scope: every descendant, depth first, with `depth`.
    #[serde(default)]
    pub recursive: bool,
}
impl Validate for List {
    fn validate(&self) -> Result<(), String> {
        let max_limit = if matches!(self.scope, ListScope::Ended) {
            1000
        } else {
            10000
        };
        range(self.limit.into(), max_limit, "limit")?;
        if self.recursive && !matches!(self.scope, ListScope::Children) {
            return Err("recursive applies only to the children scope".into());
        }
        if let Some(before) = &self.before {
            if !matches!(self.scope, ListScope::Ended) {
                return Err("before applies only to the ended scope".into());
            }
            if before.trim().is_empty() {
                return Err("before must be a nonempty summon ID".into());
            }
        }
        match (&self.scope, &self.summon) {
            (ListScope::Children, Some(id)) if !id.trim().is_empty() => Ok(()),
            (ListScope::Children, _) => Err("children scope requires summon".into()),
            (_, Some(_)) => Err("summon only applies to children scope".into()),
            _ => Ok(()),
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantCheck {
    /// One ritual and its children; absent: every ritual.
    #[serde(default)]
    pub ritual: Option<String>,
    /// The run's inputs, as `run` takes them: requirements scoped by an
    /// input are rendered with them, so the answer is definite.
    #[serde(default)]
    pub args: Map<String, Value>,
}
impl Validate for GrantCheck {
    fn validate(&self) -> Result<(), String> {
        if !self.args.is_empty() && self.ritual.is_none() {
            return Err("inputs apply to one ritual: allow check RITUAL --arg k=v".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantList {
    /// One ritual; absent: every ritual.
    #[serde(default)]
    pub ritual: Option<String>,
}
impl Validate for GrantList {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inscribe {
    #[serde(deserialize_with = "nonempty")]
    pub path: String,
    #[serde(default = "cwd")]
    #[allow(dead_code)]
    pub cwd: String,
    pub name: Option<String>,
    #[serde(default)]
    pub replace: bool,
}
impl Validate for Inscribe {
    fn validate(&self) -> Result<(), String> {
        if self.name.as_ref().is_some_and(|n| n.trim().is_empty()) {
            Err("name must not be empty".into())
        } else {
            Ok(())
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RitualRead {
    #[serde(deserialize_with = "nonempty")]
    pub name: String,
    pub version: Option<u32>,
}
impl Validate for RitualRead {
    fn validate(&self) -> Result<(), String> {
        if self.version == Some(0) {
            Err("version must be positive".into())
        } else {
            Ok(())
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RitualRemove {
    #[serde(deserialize_with = "nonempty")]
    pub name: String,
    /// One version; absent effaces every version.
    pub version: Option<u32>,
}
impl Validate for RitualRemove {
    fn validate(&self) -> Result<(), String> {
        if self.version == Some(0) {
            Err("version must be positive".into())
        } else {
            Ok(())
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contract {
    #[serde(deserialize_with = "nonempty")]
    pub name: String,
}
impl Validate for Contract {}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(default)]
    pub schemas: bool,
}
impl Validate for Tools {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantScope {
    #[serde(deserialize_with = "nonempty")]
    pub reagent: String,
    pub version: Option<u32>,
    #[serde(default)]
    pub select: Vec<String>,
    #[serde(default)]
    pub all: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    #[serde(deserialize_with = "nonempty")]
    pub ritual: String,
    pub expected_hash: Option<String>,
    pub scopes: Vec<GrantScope>,
    #[serde(default)]
    pub on: BTreeMap<String, String>,
    #[serde(default)]
    pub into: BTreeMap<String, String>,
    #[serde(default)]
    pub hold: Option<crate::ritual::Floor>,
    #[serde(default)]
    pub open_targets: Option<bool>,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantConfirm {
    #[serde(deserialize_with = "nonempty")]
    pub ritual: String,
    pub expected_hash: Option<String>,
}
impl Validate for GrantConfirm {}
impl Validate for Grant {
    fn validate(&self) -> Result<(), String> {
        if self.scopes.is_empty() {
            return Err("name at least one reagent scope".into());
        }
        for scope in &self.scopes {
            if scope.version.is_some_and(|v| v != 1) {
                return Err("built-in reagents only support version 1".into());
            }
            if scope.all != scope.select.is_empty() {
                return Err("choose either all or a nonempty tool selection".into());
            }
            if scope.select.iter().any(|s| s.trim().is_empty()) {
                return Err("tool names must not be empty".into());
            }
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assay {
    #[serde(deserialize_with = "nonempty")]
    pub ritual: String,
    pub version: Option<u32>,
    #[serde(default)]
    pub baseline: bool,
    pub model: Option<String>,
    pub against: Option<String>,
    #[serde(default = "cwd")]
    #[allow(dead_code)]
    pub cwd: String,
    /// Perform writes for real. Without it every case is simulated.
    #[serde(default)]
    pub live: bool,
}
impl Validate for Assay {
    fn validate(&self) -> Result<(), String> {
        if self.version == Some(0) {
            return Err("version must be positive".into());
        }
        if self.model.as_ref().is_some_and(|s| s.trim().is_empty()) {
            return Err("model must not be empty".into());
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drill {
    #[serde(deserialize_with = "nonempty")]
    pub ritual: String,
    pub version: Option<u32>,
    #[serde(deserialize_with = "nonempty")]
    pub against: String,
    #[serde(default = "cwd")]
    #[allow(dead_code)]
    pub cwd: String,
    #[serde(default)]
    pub inputs: serde_json::Map<String, Value>,
}
impl Validate for Drill {
    fn validate(&self) -> Result<(), String> {
        if self.version == Some(0) {
            Err("version must be positive".into())
        } else {
            Ok(())
        }
    }
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PetitionFilter {
    #[default]
    Pending,
    Executing,
    Unknown,
    Applied,
    Denied,
    Expired,
    Stale,
    Unverified,
    Failed,
    All,
}
impl PetitionFilter {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Executing => "executing",
            Self::Unknown => "unknown",
            Self::Applied => "applied",
            Self::Denied => "denied",
            Self::Expired => "expired",
            Self::Stale => "stale",
            Self::Unverified => "unverified",
            Self::Failed => "failed",
            Self::All => "all",
        }
    }
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Petitions {
    #[serde(default)]
    pub status: PetitionFilter,
    pub summon: Option<String>,
}
impl Validate for Petitions {
    fn validate(&self) -> Result<(), String> {
        if self.summon.as_ref().is_some_and(|s| s.trim().is_empty()) {
            return Err("summon must not be empty".into());
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decide {
    pub permit: bool,
    #[serde(default)]
    pub unbound: bool,
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub ids: Vec<String>,
    pub ritual: Option<String>,
    #[serde(default)]
    pub through: Option<String>,
    /// `petition emend`: deny, and record what the answer should have been.
    /// Field names, optionally `step.field`, mapped to corrected values.
    #[serde(default)]
    pub correction: Option<Map<String, Value>>,
}
impl Validate for Decide {
    fn validate(&self) -> Result<(), String> {
        if let Some(fields) = &self.correction {
            if self.permit {
                return Err("a correction is a denial; it cannot permit a petition".into());
            }
            if self.all || self.through.is_some() {
                return Err("each correction is about one input: name the petitions to emend, not all".into());
            }
            if fields.is_empty() {
                return Err("name at least one field to correct (FIELD=VALUE); nothing was decided".into());
            }
        }
        if self.unbound && !self.permit {
            return Err("unbound is only valid when permitting a petition".into());
        }
        if self.ritual.as_ref().is_some_and(|s| s.trim().is_empty()) {
            return Err("ritual must not be empty".into());
        }
        if self.through.as_ref().is_some_and(|s| s.trim().is_empty()) {
            return Err("through must not be empty".into());
        }
        if self.all != self.ids.is_empty() {
            return Err("choose either all or nonempty petition IDs".into());
        }
        if !self.all && self.ritual.is_some() {
            return Err("ritual filtering requires all".into());
        }
        if !self.all && self.through.is_some() {
            return Err("through is only valid with all".into());
        }
        if self.permit && self.all && self.through.is_none() {
            return Err(
                "permitting all petitions requires a snapshot (`--through ID` / `through ID`) from `summonr petition` so petitions filed after you looked are never approved"
                    .into(),
            );
        }
        if self.ids.iter().any(|s| s.trim().is_empty()) {
            return Err("petition IDs must not be empty".into());
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Glean {
    #[serde(deserialize_with = "nonempty")]
    pub ritual: String,
    #[serde(default = "sample_count")]
    pub count: u32,
    pub against: Option<String>,
    #[serde(default = "cwd")]
    #[allow(dead_code)]
    pub cwd: String,
}
impl Validate for Glean {
    fn validate(&self) -> Result<(), String> {
        range(self.count.into(), 10000, "count")
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shutdown {
    #[serde(default)]
    pub force: bool,
}
impl Validate for Shutdown {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobWork {
    #[serde(deserialize_with = "nonempty")]
    pub job: String,
    #[serde(default = "one")]
    pub count: u32,
    #[serde(default = "lease")]
    pub lease_ms: u64,
}
impl Validate for JobWork {
    fn validate(&self) -> Result<(), String> {
        range(self.count.into(), 100, "count")?;
        if !(1000..=3600000).contains(&self.lease_ms) {
            Err("lease_ms must be 1000..3600000".into())
        } else {
            Ok(())
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobStatus {
    #[serde(deserialize_with = "nonempty")]
    pub job: String,
    #[serde(default)]
    pub offset: u32,
}
impl Validate for JobStatus {
    fn validate(&self) -> Result<(), String> {
        if self.offset > 10000 {
            Err("offset exceeds job size limit".into())
        } else {
            Ok(())
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobItem {
    #[serde(deserialize_with = "nonempty")]
    pub job: String,
    #[serde(deserialize_with = "nonempty")]
    pub item: String,
}
impl Validate for JobItem {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn petition_filter_accepts_stale_and_petition_request_rejects_cwd() {
        let f: PetitionFilter = serde_json::from_value(json!("stale")).unwrap();
        assert_eq!(f.as_str(), "stale");

        let ok: Result<PetitionRequest, _> =
            serde_json::from_value(json!({"ritual": "tidy", "args": {}}));
        assert!(ok.is_ok());

        let bad: Result<PetitionRequest, _> =
            serde_json::from_value(json!({"ritual": "tidy", "args": {}, "cwd": "/tmp"}));
        assert!(bad.is_err());
    }

    #[test]
    fn bb_r17_0005_request_validation_hardening() {
        // 1. Invoke rejects traversal, control bytes, and symlinks in record/replay paths.
        let mut inv = Invoke {
            target: "r".into(),
            record: Some("/work/alice/../escape.json".into()),
            ..Default::default()
        };
        assert!(inv.validate().unwrap_err().contains(".."));
        inv.record = Some("/work/alice/bad\nname.json".into());
        assert!(inv.validate().unwrap_err().contains("control"));

        let dir = crate::store::test_support::TempDir::new("summonr-bb-r17-0005");
        let real = dir.join("real.json");
        let link = dir.join("link.json");
        std::fs::write(&real, "{}").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&real, &link).unwrap();
            inv.record = Some(link.to_string_lossy().into_owned());
            assert!(inv.validate().unwrap_err().contains("symlink"));
            inv.record = None;
            inv.replay = Some(link.to_string_lossy().into_owned());
            assert!(inv.validate().unwrap_err().contains("symlink"));
        }

        // 2. Compile, DrillInline, and DrillDraft cap payload sizes.
        let oversized_str = "a".repeat(MAX_PROPOSAL_DEFINITION_BYTES + 16);
        let c = Compile {
            definition: Value::String(oversized_str.clone()),
        };
        assert!(c.validate().is_err());
        let di = DrillInline {
            ritual: "r".into(),
            version: None,
            cases: json!({"blob": oversized_str}),
            caller: None,
        };
        assert!(di.validate().is_err());
        let dd = DrillDraft {
            definition: "ritual: r".into(),
            cases: json!({"blob": oversized_str}),
        };
        assert!(dd.validate().is_err());

        // 3. Sweep caps matrix product and rejects blank models.
        let sw_blank = Sweep {
            ritual: "r".into(),
            version: None,
            models: vec!["   ".into()],
            settings: vec![],
            cases: vec![],
            live: false,
            max_cost: None,
        };
        assert!(sw_blank.validate().is_err());
        let sw_huge = Sweep {
            ritual: "r".into(),
            version: None,
            models: (0..20).map(|i| format!("m{i}")).collect(),
            settings: (0..10).map(|_| BTreeMap::new()).collect(),
            cases: (0..10).map(|_| SweepCase::default()).collect(),
            live: false,
            max_cost: None,
        };
        assert!(sw_huge.validate().unwrap_err().contains("trials"));

        // 4. SessionImbue and Assay reject blank model names.
        let imbue = SessionImbue {
            session: "s1".into(),
            model: Some("  ".into()),
            settings: BTreeMap::new(),
            mana: None,
        };
        assert!(imbue.validate().is_err());
        let assay = Assay {
            ritual: "r".into(),
            version: None,
            baseline: false,
            model: Some("\t".into()),
            against: None,
            cwd: ".".into(),
            live: false,
        };
        assert!(assay.validate().is_err());
    }
}
