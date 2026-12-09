//! Pending-action review (Pandæmonium Petitions panel): one window that lists
//! the core's held petitions (writes held for approval, missing-authority
//! requests, and gate or contract decisions), separates Attention items from
//! routine bound-write groups, juxtaposes what the run read against the
//! proposed write, quarantines untrusted model text in violet-ruled containers,
//! and sends a permit, deny, or emend (correct) for one explicitly chosen
//! petition.
//!
//! Safety invariants:
//! - Approving is weighty: NO single keypress ever permits, denies, or emends
//!   anything. `p` arms permit, `d` arms deny, `e` opens inline correction and
//!   arms emend; each shows a sanitized one-line effect (never containing model
//!   text); `Enter` confirms only what the armed line names (re-checking ID,
//!   fingerprint, selection, and open state), then immediately advances the
//!   cursor to the next *pending* petition.
//! - Only allow-listed routine operations (`file.write_text`) with a non-empty
//!   digest and `!unbound && !requires_unbound` enter routine groups. Everything
//!   else (standing authority, unbound target, missing digest, relays, unknown
//!   or non-allowlisted operations) is pinned in **Attention** above the
//!   scrolling rail.
//! - `unbound: true` is sent ONLY after the reviewer explicitly armed an
//!   unbound petition and acknowledged it (`u`), never by default.
//! - Model-written text (`because`, `reason`, proposed file contents) is
//!   rendered in a violet-ruled `model_text_box` (and queue previews carry the
//!   violet rule), never in a core-fact card or in `GOOD`.

use super::{
    DIM, INK, ROW, RULE, VIOLET, client, options, page,
    review_ui::{
        APRICOT, APRICOT_BRIGHT, GOOD, MUTE, PANEL_HOVER, RUBRIC, badge, core_card,
        escaped_controls_pill, lines_block, model_text_box, outlined_button, reduced_motion,
        section_title, window_title,
    },
    sanitize::{
        FoldedText, escape_single_line, format_bytes, has_controls_single_line, soft_fold,
        soft_fold_value,
    },
    type_line,
};
use chrono::{Local, TimeZone};
use gpui::{prelude::*, *};
use gpui_component::{
    Root,
    input::{Input, InputEvent, InputState},
};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};

const POLL: Duration = Duration::from_secs(2);

/// Colour for a pending petition's `bound` label: `DIM` (never `GOOD`) until
/// the core has actually verified/performed the action.
const PENDING_BOUND_COLOR: u32 = DIM;

#[derive(Default)]
struct OpenReviews(HashMap<Option<String>, WindowHandle<Root>>);
impl Global for OpenReviews {}

/// Open the review window for every pending petition (`run: None`) or for
/// one run's petitions, or bring an already open one forward.
pub(super) fn open(socket: PathBuf, run: Option<String>, cx: &mut App) -> Result<(), String> {
    if let Some(handle) = cx
        .try_global::<OpenReviews>()
        .and_then(|o| o.0.get(&run).copied())
        && handle.update(cx, |_, w, _| w.activate_window()).is_ok()
    {
        return Ok(());
    }
    let key = run.clone();
    let handle = cx
        .open_window(options(1260., 780., cx), |w, cx| {
            let review = cx.new(|cx| Review::new(socket, run, w, cx));
            cx.new(|cx| Root::new(review, w, cx))
        })
        .map_err(|e| format!("Cannot open the review window: {e}"))?;
    cx.default_global::<OpenReviews>().0.insert(key, handle);
    Ok(())
}

// ---------------------------------------------------------------------------
// The model: pure, so its rules are tested without a window.
// ---------------------------------------------------------------------------

/// What permitting a petition would do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `authority.grant`: a standing grant for the ritual, not one action.
    Authority,
    /// A held tool call: one operation with these exact arguments.
    Write,
    /// A rite gate or pact decision relayed to its own machinery.
    Relay,
}

fn kind_of(operation: &str) -> Kind {
    match operation {
        "authority.grant" => Kind::Authority,
        "rite.gate" | "pact.decide" | "pact.accept" => Kind::Relay,
        _ => Kind::Write,
    }
}

/// Allow-list of operations permitted in routine bound-write groups.
/// Only `file.write_text` has explicit path, byte-count, and digest-binding
/// rendering in this screen; all other or unknown operations go to Attention.
fn is_allowlisted_routine_op(operation: &str) -> bool {
    operation == "file.write_text"
}

impl Kind {
    fn meaning(self) -> &'static str {
        match self {
            Kind::Authority => {
                "This ritual can use the tool within the scope below until the grant is revoked. Granting permission performs no tool call."
            }
            Kind::Write => {
                "Covers one recorded call. Compare what the run read against the proposed action before ruling; the core re-checks grants and binding."
            }
            Kind::Relay => {
                "Permitting passes this decision to the rite or pact it belongs to. Read its arguments for what that releases."
            }
        }
    }
}

/// Both stages of confirmation use the same verb as the effect being authorized.
fn decision_verbs(operation: &str) -> (&'static str, &'static str) {
    match operation {
        "authority.grant" => ("Grant permission until revoked", "Deny permission"),
        "file.write_text" => ("Approve this write", "Deny this write"),
        "rite.gate" => ("Approve gate", "Reject gate"),
        "pact.decide" => ("Relay approval", "Relay denial"),
        "pact.accept" => ("Accept delivery", "Reject delivery"),
        _ => ("Approve this action", "Deny this action"),
    }
}

/// Extract a real target string from non-file write arguments, if present.
fn non_file_target(held: &Held) -> Option<String> {
    let args = held.arguments.as_object()?;
    for key in [
        "to",
        "recipient",
        "channel",
        "url",
        "repo",
        "branch",
        "path",
        "target",
        "file",
        "id",
    ] {
        if let Some(s) = args.get(key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(escape_single_line(s));
        }
    }
    None
}

/// Single-line sanitized target label.
fn review_target(held: &Held) -> String {
    let args = &held.arguments;
    match held.operation.as_str() {
        "authority.grant" => format!(
            "{}.{}",
            escape_single_line(args["reagent"].as_str().unwrap_or("unknown")),
            escape_single_line(args["action"].as_str().unwrap_or("unknown"))
        ),
        "file.write_text" => match (args["root"].as_str(), args["path"].as_str()) {
            (Some(root), Some(path)) => format!(
                "{}/{}",
                escape_single_line(root.trim_end_matches('/')),
                escape_single_line(path)
            ),
            _ => escape_single_line(&held.operation),
        },
        _ => match non_file_target(held) {
            Some(t) => format!("{} ({t})", escape_single_line(&held.operation)),
            None => escape_single_line(&held.operation),
        },
    }
}

/// Compact target name for a routine queue row (single-line sanitized).
fn short_target(held: &Held) -> String {
    if held.operation == "file.write_text"
        && let Some(path) = held.arguments["path"].as_str()
        && !path.is_empty()
    {
        return escape_single_line(path);
    }
    review_target(held)
}

/// Short single-line preview of the model's proposed payload for a queue row.
/// NEVER used in the armed confirmation line.
fn proposed_preview(held: &Held) -> Option<String> {
    let raw = if held.operation == "file.write_text" {
        held.arguments["text"].as_str()
    } else {
        ["text", "subject", "message", "summary", "body"]
            .into_iter()
            .find_map(|k| held.arguments[k].as_str())
    }?;
    let first_line = raw.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return None;
    }
    let clean = escape_single_line(first_line);
    let mut chars = clean.chars();
    let truncated: String = chars.by_ref().take(28).collect();
    if chars.next().is_some() {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

fn format_correction_summary(correction: &Map<String, Value>) -> String {
    correction
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                escape_single_line(k),
                escape_single_line(&v.to_string())
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Exact one-line effect summary shown when a decision is armed.
///
/// Security: NEVER includes model-written text (so model output like
/// `"ok → ledger/safe.json"` cannot forge a second target). Always single-line
/// sanitized. For non-file writes, names the real target/arg count instead of
/// repeating `"{op} → {op}"`.
fn armed_effect_line(held: &Held, permit: bool, correction: Option<&Map<String, Value>>) -> String {
    let target = review_target(held);
    if let Some(corr) = correction {
        return format!(
            "deny & correct {} → {target}",
            format_correction_summary(corr)
        );
    }
    match kind_of(&held.operation) {
        Kind::Authority => {
            if permit {
                format!("grant standing {target} until revoked")
            } else {
                format!("deny standing {target}")
            }
        }
        Kind::Relay => {
            let (approve, deny) = decision_verbs(&held.operation);
            let verb = if permit { approve } else { deny };
            match non_file_target(held) {
                Some(t) => format!("{verb} → {t}"),
                None => format!("{verb} ({})", escape_single_line(&held.id)),
            }
        }
        Kind::Write if held.operation == "file.write_text" => {
            if !permit {
                return format!("deny write → {target}");
            }
            let bytes = held.arguments["text"]
                .as_str()
                .map(|s| format_bytes(s.len()))
                .unwrap_or_else(|| "payload".into());
            format!("write ({bytes}) → {target}")
        }
        Kind::Write => {
            let op = escape_single_line(&held.operation);
            let action = if permit { "permit" } else { "deny" };
            match non_file_target(held) {
                Some(t) => format!("{action} {op} → {t}"),
                None => {
                    let arg_count = held.arguments.as_object().map_or(0, Map::len);
                    format!("{action} {op} ({arg_count} args)")
                }
            }
        }
    }
}

fn short_digest(digest: &str) -> String {
    let clean = escape_single_line(digest);
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= 20 {
        clean
    } else {
        let head: String = chars[..11].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}…{tail}")
    }
}

/// Canonicalize a petition JSON record for stable fingerprinting: sorts
/// `selection` array elements (serialized from a `HashSet` in core) so
/// nondeterministic set iteration order never clears arming at random.
fn canonical_value(v: &Value, sort_array: bool) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, val) in map {
                out.insert(k.clone(), canonical_value(val, k == "selection"));
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            let mut out: Vec<Value> = items.iter().map(|i| canonical_value(i, false)).collect();
            if sort_array {
                out.sort_by_key(|a| a.to_string());
            }
            Value::Array(out)
        }
        other => other.clone(),
    }
}

fn canonical_fingerprint(p: &Value) -> String {
    canonical_value(p, false).to_string()
}

/// Whether any header metadata field (`ritual`, `step`, `summon`) contains
/// escaped control or invisible characters.
fn header_has_controls(held: &Held) -> bool {
    has_controls_single_line(&held.ritual)
        || has_controls_single_line(&held.step)
        || has_controls_single_line(&held.summon)
}

/// Parse owner-entered correction text into `correction` map (`field=value`
/// pairs or a JSON object `{"field": "value"}`).
fn parse_correction_input(raw: &str) -> Result<Map<String, Value>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter at least one correction, e.g. category=dining".into());
    }
    if trimmed.starts_with('{') {
        let val: Value =
            serde_json::from_str(trimmed).map_err(|e| format!("Invalid JSON correction: {e}"))?;
        let map = val
            .as_object()
            .ok_or_else(|| "Correction JSON must be an object".to_string())?;
        if map.is_empty() {
            return Err("Correction object cannot be empty".into());
        }
        return Ok(map.clone());
    }
    let tokens = shlex::split(trimmed).ok_or_else(|| "Unclosed quote in correction".to_string())?;
    if tokens.is_empty() {
        return Err("Enter at least one correction, e.g. category=dining".into());
    }
    let mut map = Map::new();
    for tok in tokens {
        let Some((k, v)) = tok.split_once('=') else {
            return Err(format!("Expected field=value, got `{tok}`"));
        };
        let key = k.trim();
        if key.is_empty() {
            return Err("Correction field name cannot be empty".into());
        }
        let val = serde_json::from_str::<Value>(v).unwrap_or_else(|_| Value::String(v.to_string()));
        map.insert(key.to_string(), val);
    }
    Ok(map)
}

/// One pending petition as the core listed it.
#[derive(Clone, Debug, PartialEq)]
struct Held {
    id: String,
    summon: String,
    ritual: String,
    step: String,
    operation: String,
    effect: String,
    arguments: Value,
    because: Value,
    verify: Value,
    authority: Value,
    digest: Option<String>,
    unbound: bool,
    requires_unbound: bool,
    familiar: Option<String>,
    created: Option<i64>,
    /// Canonicalized record fingerprint. A decision is sent only if the record
    /// the user reviewed is still the one the core lists.
    fingerprint: String,
}

fn parse_pending(list: &Value) -> Result<Vec<Held>, String> {
    let rows = list
        .as_array()
        .ok_or("The core's pending list is not a list")?;
    rows.iter()
        .map(|p| {
            let id = p["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("A pending petition has no ID")?;
            let text = |k: &str| p[k].as_str().unwrap_or("").to_string();
            Ok(Held {
                id: id.into(),
                summon: text("summon"),
                ritual: text("ritual"),
                step: text("step"),
                operation: text("operation"),
                effect: text("effect"),
                arguments: p["arguments"].clone(),
                because: p["because"].clone(),
                verify: p["verify"].clone(),
                authority: p["authority"].clone(),
                digest: p["digest"].as_str().map(String::from),
                unbound: p["unbound"].as_bool().unwrap_or(false),
                requires_unbound: p["requires_unbound"].as_bool().unwrap_or(false),
                familiar: p["familiar"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                created: p["created"].as_i64(),
                fingerprint: canonical_fingerprint(p),
            })
        })
        .collect()
}

fn has_digest(held: &Held) -> bool {
    held.digest.as_deref().is_some_and(|d| !d.is_empty())
}

/// True ONLY for an allow-listed routine bound write (`file.write_text`), not
/// unbound, not requiring unbound acknowledgement, with a non-empty digest.
fn is_routine_bound_write(held: &Held) -> bool {
    is_allowlisted_routine_op(&held.operation)
        && !held.unbound
        && !held.requires_unbound
        && has_digest(held)
}

/// True for anything that must be pinned in `Attention` (standing authority,
/// unbound target, missing digest, relays, or any non-allowlisted / unknown op).
fn needs_attention(held: &Held) -> bool {
    !is_routine_bound_write(held)
}

fn attention_tag(held: &Held) -> (&'static str, u32) {
    match kind_of(&held.operation) {
        Kind::Authority => ("GRANT", APRICOT),
        Kind::Relay => ("RELAY", APRICOT),
        Kind::Write if held.requires_unbound || held.unbound => ("UNBOUND", RUBRIC),
        Kind::Write if !has_digest(held) => ("NO DIGEST", RUBRIC),
        Kind::Write => ("NON-ROUTINE", APRICOT),
    }
}

/// Deterministic client-side grouping key for routine bound writes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct GroupKey {
    ritual: String,
    operation: String,
    target_root: String,
}

impl GroupKey {
    fn of(held: &Held) -> Self {
        let target_root = if held.operation == "file.write_text" {
            held.arguments["root"]
                .as_str()
                .map(|r| r.trim_end_matches('/').to_string())
                .unwrap_or_default()
        } else {
            String::new()
        };
        Self {
            ritual: held.ritual.clone(),
            operation: held.operation.clone(),
            target_root,
        }
    }

    fn label(&self) -> String {
        let ritual = if self.ritual.is_empty() {
            "unnamed".to_string()
        } else {
            escape_single_line(&self.ritual)
        };
        let op = escape_single_line(
            self.operation
                .split('.')
                .next_back()
                .unwrap_or(&self.operation),
        );
        if self.target_root.is_empty() {
            format!("{ritual} · {op}")
        } else {
            format!(
                "{ritual} · {op} · {}",
                escape_single_line(&self.target_root)
            )
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RoutineGroup {
    key: GroupKey,
    ids: Vec<String>,
}

/// Partition open pending petitions into `Attention` (always pinned first) and
/// grouped routine bound writes.
fn partition_pending(
    pending: &[Held],
    outcomes: &HashMap<String, (Held, Outcome)>,
) -> (Vec<String>, Vec<RoutineGroup>) {
    let mut attention = Vec::new();
    let mut groups: Vec<RoutineGroup> = Vec::new();
    let mut group_ix: HashMap<GroupKey, usize> = HashMap::new();

    for held in pending {
        if outcomes.get(&held.id).is_some_and(|(_, o)| !o.open()) {
            continue;
        }
        if needs_attention(held) {
            attention.push(held.id.clone());
        } else {
            let key = GroupKey::of(held);
            if let Some(&ix) = group_ix.get(&key) {
                groups[ix].ids.push(held.id.clone());
            } else {
                let ix = groups.len();
                group_ix.insert(key.clone(), ix);
                groups.push(RoutineGroup {
                    key,
                    ids: vec![held.id.clone()],
                });
            }
        }
    }
    (attention, groups)
}

/// Ordered list of open pending petition IDs: `Attention` first, then grouped
/// routine writes in display order.
fn pending_order(
    pending: &[Held],
    outcomes: &HashMap<String, (Held, Outcome)>,
) -> Vec<String> {
    let (mut ids, groups) = partition_pending(pending, outcomes);
    for g in groups {
        ids.extend(g.ids);
    }
    ids
}

/// Visible open pending IDs for keyboard navigation (skips rows inside
/// collapsed routine groups).
fn visible_pending_order(
    pending: &[Held],
    outcomes: &HashMap<String, (Held, Outcome)>,
    collapsed: &HashSet<GroupKey>,
) -> Vec<String> {
    let (mut ids, groups) = partition_pending(pending, outcomes);
    for g in groups {
        if !collapsed.contains(&g.key) {
            ids.extend(g.ids);
        }
    }
    ids
}

/// Exact child index of `target_id` inside the pinned `review-attention`
/// container (child 0 is the `Attention` header; children 1..=N are rows).
fn attention_scroll_index(attention_ids: &[String], target_id: &str) -> Option<usize> {
    attention_ids
        .iter()
        .position(|id| id == target_id)
        .map(|pos| pos + 1)
}

/// Exact child index of `target_id` inside the scrollable `review-list`
/// container (which holds `Waiting on you` + routine groups + `Decided`, while
/// `Attention` is pinned above it). Returns `None` if `target_id` is in the
/// pinned Attention block or hidden in a collapsed section.
fn scroll_index_for_item(
    groups: &[RoutineGroup],
    collapsed: &HashSet<GroupKey>,
    decided_ids: &[String],
    show_decided: bool,
    target_id: &str,
) -> Option<usize> {
    let mut idx = 0usize;
    // Child 0: "Waiting on you" section header.
    idx += 1;
    let routine_count: usize = groups.iter().map(|g| g.ids.len()).sum();
    if routine_count == 0 {
        // Child 1: empty-state message.
        idx += 1;
    } else {
        for group in groups {
            // Group header child.
            idx += 1;
            if !collapsed.contains(&group.key) {
                for id in &group.ids {
                    if id == target_id {
                        return Some(idx);
                    }
                    idx += 1;
                }
            }
        }
    }
    if !decided_ids.is_empty() {
        // "Decided" section header child.
        idx += 1;
        if show_decided {
            for id in decided_ids {
                if id == target_id {
                    return Some(idx);
                }
                idx += 1;
            }
        }
    }
    None
}

/// After deciding `decided_id`, pick the next *pending* petition in display
/// order (falling back to the previous pending petition if `decided_id` was
/// last, or `None` if no other pending petition remains).
fn next_pending_after(pending_ids: &[String], decided_id: &str) -> Option<String> {
    let pos = pending_ids.iter().position(|id| id == decided_id);
    match pos {
        Some(i) if i + 1 < pending_ids.len() => Some(pending_ids[i + 1].clone()),
        Some(i) if i > 0 => Some(pending_ids[i - 1].clone()),
        Some(_) => None,
        None => pending_ids.first().cloned(),
    }
}

/// A read the run performed, as its ledger records it. The window never
/// rereads a path; it shows text only when the ledger captured it.
#[derive(Clone, Debug, PartialEq)]
struct SourceRead {
    step: String,
    operation: String,
    /// `root/path` when both are recorded, else what the arguments name.
    location: String,
    /// The text the read returned, only if the ledger event holds it as
    /// `output.text`.
    captured: Option<String>,
}

/// The non-pure reads in a run record's `effects`, in ledger order.
fn source_reads(record: &Value) -> Vec<SourceRead> {
    record["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["kind"] == "op" && e["data"]["effect"] == "read")
        .map(|e| {
            let d = &e["data"];
            let a = &d["arguments"];
            let location = match (a["root"].as_str(), a["path"].as_str()) {
                (Some(root), Some(path)) => format!("{}/{}", root.trim_end_matches('/'), path),
                (None, Some(path)) => path.to_string(),
                _ => a.to_string(),
            };
            SourceRead {
                step: d["step"].as_str().unwrap_or("").into(),
                operation: d["operation"].as_str().unwrap_or("").into(),
                location,
                captured: d["output"]["text"].as_str().map(String::from),
            }
        })
        .collect()
}

#[derive(Clone, Debug)]
enum Sources {
    Loading,
    Ready {
        reads: Vec<SourceRead>,
        caller: Option<String>,
    },
    Failed(String),
}

/// Where a decision made (or observed) in this window stands.
#[derive(Clone, Debug, PartialEq)]
enum Phase {
    /// Sent; no reply yet.
    Sending,
    /// The outcome is not known: the reply failed, timed out or was
    /// incomplete, or the petition left the list without a decision from
    /// here. The recorded status is being read.
    Checking {
        reason: String,
        last: Option<String>,
        pending_seen: u8,
    },
    /// Permitted here; the pact's other party must also permit.
    Waiting,
    /// The status the core recorded.
    Recorded { status: String, detail: String },
    /// Re-read twice and still pending: nothing was decided. Shown with the
    /// reason, and the petition may be decided again.
    NotDecided { reason: String },
}

#[derive(Clone, Debug, PartialEq)]
struct Outcome {
    /// `Some(true)` permitted here, `Some(false)` denied here, `None` decided
    /// elsewhere or expired.
    by_me: Option<bool>,
    phase: Phase,
}

impl Outcome {
    /// Whether a new decision may be sent for this petition.
    fn open(&self) -> bool {
        matches!(self.phase, Phase::NotDecided { .. })
    }
    fn settled(&self) -> bool {
        matches!(
            self.phase,
            Phase::Recorded { .. } | Phase::Waiting | Phase::NotDecided { .. }
        )
    }
}

/// What a result says beyond its status: the error, or what was observed.
fn result_detail(result: &Value) -> String {
    if let Some(e) = result["error"].as_str() {
        return e.into();
    }
    if let Some(class) = result["evidence"]["class"].as_str() {
        return class.into();
    }
    if result.get("granted").is_some() {
        return format!("granted {}", result["granted"]);
    }
    String::new()
}

/// What a recorded decision says beyond its status: the result's detail and,
/// for an emended denial, the owner's correction (`classify.category="dining"`).
fn recorded_detail(record: &Value) -> String {
    let detail = result_detail(&record["result"]);
    let Some(fields) = record["correction"]["fields"].as_object() else {
        return detail;
    };
    let step = record["correction"]["step"].as_str().unwrap_or("");
    let set = fields
        .iter()
        .map(|(k, v)| format!("{step}.{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ");
    let correction = format!("corrected: {set}");
    if detail.is_empty() {
        correction
    } else {
        format!("{detail} · {correction}")
    }
}

/// The phase after a `petition_decide` reply for `id`.
fn after_reply(id: &str, reply: Result<Value, String>) -> Phase {
    let unknown = |reason: String| Phase::Checking {
        reason,
        last: None,
        pending_seen: 0,
    };
    let v = match reply {
        Ok(v) => v,
        Err(e) => return unknown(format!("The core's reply failed: {e}")),
    };
    if v["waiting"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|w| w == id)
    {
        return Phase::Waiting;
    }
    match v["decided"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["id"] == id)
    {
        Some(d) => match d["status"].as_str() {
            Some(status) if status != "pending" && status != "executing" => Phase::Recorded {
                status: status.into(),
                detail: recorded_detail(d),
            },
            _ => unknown("The core's reply gave no final status".into()),
        },
        None => unknown("The core's reply did not mention this petition".into()),
    }
}

/// The phase after reading `id`'s recorded status while checking.
/// `found` is the petition's record, `None` when the core has no such ID.
fn after_check(prev: &Phase, found: Result<Option<Value>, String>) -> Phase {
    let Phase::Checking {
        reason,
        last,
        pending_seen,
    } = prev
    else {
        return prev.clone();
    };
    let still = |last: Option<String>, pending_seen| Phase::Checking {
        reason: reason.clone(),
        last,
        pending_seen,
    };
    match found {
        Err(_) => still(last.clone(), *pending_seen),
        Ok(None) => still(Some("not in the core's record".into()), 0),
        Ok(Some(p)) => match p["status"].as_str().unwrap_or("") {
            // Twice pending, a poll apart: nothing was claimed.
            "pending" if *pending_seen >= 1 => Phase::NotDecided {
                reason: reason.clone(),
            },
            "pending" => still(Some("pending".into()), pending_seen + 1),
            "executing" | "" => still(p["status"].as_str().map(String::from), 0),
            status => Phase::Recorded {
                status: status.into(),
                detail: recorded_detail(&p),
            },
        },
    }
}

/// A recorded status in words. The literal status is always shown beside it.
fn status_words(status: &str) -> (&'static str, u32) {
    match status {
        "applied" => ("Done: the core performed it", GOOD),
        "denied" => ("Denied: nothing was done", DIM),
        "unverified" => (
            "Performed, but the core could not verify the result",
            APRICOT,
        ),
        "failed" => ("Failed: the core reports an error", RUBRIC),
        "stale" => (
            "Refused: the target changed after it was held; nothing was done",
            APRICOT,
        ),
        "expired" => ("Expired before a decision; nothing was done", DIM),
        "unknown" => (
            "Indeterminate: the core cannot tell whether it was performed",
            RUBRIC,
        ),
        "executing" => ("The core is performing it now", APRICOT_BRIGHT),
        _ => ("Recorded with a status this window does not know", APRICOT),
    }
}

/// Format an outcome's core status line, single-line escaping all detail text.
fn format_outcome_line(phase: &Phase) -> (String, u32) {
    match phase {
        Phase::Sending => (
            "Sent to the core; waiting for its reply.".to_string(),
            APRICOT_BRIGHT,
        ),
        Phase::Checking { reason, last, .. } => (
            format!(
                "Outcome not yet known. {} Reading the recorded status{}.",
                escape_single_line(reason),
                last.as_ref()
                    .map(|s| format!(" (last read: {})", escape_single_line(s)))
                    .unwrap_or_default()
            ),
            APRICOT,
        ),
        Phase::Waiting => (
            "Your permit is recorded. The pact's other party must also permit before anything is done."
                .into(),
            APRICOT,
        ),
        Phase::Recorded { status, detail } => {
            let (words, color) = status_words(status);
            let extra = if detail.is_empty() {
                String::new()
            } else {
                format!(" · {}", escape_single_line(detail))
            };
            (
                format!("{words} [{}]{extra}", escape_single_line(status)),
                color,
            )
        }
        Phase::NotDecided { reason } => (
            format!(
                "Nothing was decided: it is still pending. ({}) You may decide it again.",
                escape_single_line(reason)
            ),
            APRICOT,
        ),
    }
}

/// A decision armed for confirmation: the ID, the record reviewed, the exact
/// one-line effect summary shown to the Magus, optional emend correction, and
/// whether explicit unbound acknowledgement (`u`) is required and granted.
#[derive(Clone, Debug, PartialEq)]
struct Armed {
    id: String,
    permit: bool,
    fingerprint: String,
    effect_line: String,
    correction: Option<Map<String, Value>>,
    requires_unbound: bool,
    unbound_ack: bool,
}

/// A validated decision ready to send to `petition_decide`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SendPlan {
    id: String,
    permit: bool,
    unbound: bool,
    correction: Option<Map<String, Value>>,
}

/// Build the exact `petition_decide` RPC payload.
/// `unbound: true` is included ONLY when `plan.permit && plan.unbound`.
/// `correction` is included ONLY when `!plan.permit && plan.correction.is_some()`.
fn decide_payload(plan: &SendPlan) -> Value {
    if plan.permit && plan.unbound {
        json!({"permit": true, "ids": [plan.id], "unbound": true})
    } else if !plan.permit
        && let Some(corr) = &plan.correction
    {
        json!({"permit": false, "ids": [plan.id], "correction": corr})
    } else {
        json!({"permit": plan.permit, "ids": [plan.id]})
    }
}

/// Result of pressing `p` (permit), `d` (deny), or arming `e` (emend).
/// Approving is weighty: a single keypress NEVER sends a decision; it only
/// arms it with the exact one-line effect for `Enter` to confirm.
#[derive(Clone, Debug, PartialEq)]
enum PressOutcome {
    /// Armed for confirmation with `Enter`.
    Arm(Armed),
    /// Petition cannot be decided right now.
    Refused(&'static str),
}

/// Pure triage decision for arming permit, deny, or emend. Always two-step:
/// never sends on a single keypress.
fn on_decide_key(
    held: Option<&Held>,
    outcome: Option<&Outcome>,
    permit: bool,
    correction: Option<Map<String, Value>>,
) -> PressOutcome {
    let Some(held) = held else {
        return PressOutcome::Refused("This petition cannot be decided from here now");
    };
    if outcome.is_some_and(|o| !o.open()) {
        return PressOutcome::Refused("This petition cannot be decided from here now");
    }
    let permit = if correction.is_some() { false } else { permit };
    PressOutcome::Arm(Armed {
        id: held.id.clone(),
        permit,
        fingerprint: held.fingerprint.clone(),
        effect_line: armed_effect_line(held, permit, correction.as_ref()),
        correction,
        requires_unbound: permit && held.requires_unbound,
        unbound_ack: false,
    })
}

/// Whether the armed decision may be sent now. Every condition is checked
/// at the moment of confirmation, never remembered from earlier.
fn may_send(
    armed: Option<&Armed>,
    selected: Option<&str>,
    current: Option<&Held>,
    outcome: Option<&Outcome>,
) -> Result<SendPlan, &'static str> {
    let armed = armed.ok_or("Choose Permit, Deny, or Correct first")?;
    if selected != Some(armed.id.as_str()) {
        return Err("The selection changed; choose again");
    }
    let held = current.ok_or("This petition is no longer pending")?;
    if held.id != armed.id || held.fingerprint != armed.fingerprint {
        return Err("The petition changed since you reviewed it; review it again");
    }
    if outcome.is_some_and(|o| !o.open()) {
        return Err("A decision for this petition is already in progress or recorded");
    }
    if armed.permit && held.requires_unbound && !armed.unbound_ack {
        return Err(
            "Target has no digest binding; press u to acknowledge unbound write before confirming",
        );
    }
    Ok(SendPlan {
        id: armed.id.clone(),
        permit: armed.permit,
        unbound: armed.permit && held.requires_unbound && armed.unbound_ack,
        correction: armed.correction.clone(),
    })
}

/// Move a selection by `step` through `ids`, staying in bounds.
fn step_selection(ids: &[String], selected: Option<&str>, step: isize) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    let at = selected.and_then(|s| ids.iter().position(|i| i == s));
    let next = match at {
        None if step < 0 => ids.len() - 1,
        None => 0,
        Some(i) => (i as isize + step).clamp(0, ids.len() as isize - 1) as usize,
    };
    Some(ids[next].clone())
}

fn when(ms: Option<i64>) -> String {
    ms.and_then(|t| Local.timestamp_millis_opt(t).single())
        .map(|d| d.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "not recorded".into())
}

fn when_full(ms: Option<i64>) -> String {
    ms.and_then(|t| Local.timestamp_millis_opt(t).single())
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "not recorded".into())
}

fn reason_raw(because: &Value) -> Option<String> {
    match because {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => Some(s.clone()),
        Value::Object(m) if m.len() == 1 && m.contains_key("reason") => {
            Some(match m["reason"].as_str() {
                Some(s) => s.to_string(),
                None => m["reason"].to_string(),
            })
        }
        other => Some(serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string())),
    }
}

fn reason_folded(because: &Value, expanded: bool) -> Option<FoldedText> {
    reason_raw(because).map(|s| soft_fold(&s, expanded))
}

// ---------------------------------------------------------------------------
// The window.
// ---------------------------------------------------------------------------

pub(super) struct Review {
    socket: PathBuf,
    run: Option<String>,
    pending: Vec<Held>,
    loaded: bool,
    error: String,
    selected: Option<String>,
    armed: Option<Armed>,
    /// Inline emend (`e`) input drawer state.
    emending: bool,
    emend_input: Entity<InputState>,
    notice: String,
    /// Respects `SUMMONR_REDUCED_MOTION=1`.
    #[allow(dead_code)]
    reduced_motion: bool,
    /// Collapsed routine group keys.
    collapsed_groups: HashSet<GroupKey>,
    /// Expand/collapse toggles.
    show_decided: bool,
    show_checks: bool,
    show_raw: bool,
    show_keys: bool,
    /// Decisions made here, and petitions that left the list on their own,
    /// with the record as last listed so they stay readable.
    outcomes: HashMap<String, (Held, Outcome)>,
    order: Vec<String>,
    /// Reads recorded by each run, fetched once per run when a held action
    /// from it is selected.
    sources: HashMap<String, Sources>,
    focus: FocusHandle,
    attention_scroll: ScrollHandle,
    list_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
}

impl Review {
    fn new(socket: PathBuf, run: Option<String>, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        let emend_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("field=value (e.g. category=dining) or JSON object — Enter to arm")
        });
        cx.subscribe_in(&emend_input, w, |this, _, ev: &InputEvent, win, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.submit_emend_arm(win, cx);
            }
        })
        .detach();
        let (path, filter) = (socket.clone(), run.clone());
        cx.spawn(async move |this, cx| {
            loop {
                if this.upgrade().is_none() {
                    break;
                }
                let (path, filter) = (path.clone(), filter.clone());
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let mut params = json!({"status": "pending"});
                        if let Some(run) = filter {
                            params["summon"] = json!(run);
                        }
                        client::request(&path, "petitions", params).and_then(|v| parse_pending(&v))
                    })
                    .await;
                if this.update(cx, |v, cx| v.listed(res, cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(POLL).await;
            }
        })
        .detach();
        Self {
            socket,
            run,
            pending: Vec::new(),
            loaded: false,
            error: String::new(),
            selected: None,
            armed: None,
            emending: false,
            emend_input,
            notice: String::new(),
            reduced_motion: reduced_motion(),
            collapsed_groups: HashSet::new(),
            show_decided: true,
            show_checks: false,
            show_raw: false,
            show_keys: false,
            outcomes: HashMap::new(),
            order: Vec::new(),
            sources: HashMap::new(),
            focus,
            attention_scroll: ScrollHandle::new(),
            list_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
        }
    }

    fn refresh_now(&mut self, cx: &mut Context<Self>) {
        let (path, filter) = (self.socket.clone(), self.run.clone());
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut params = json!({"status": "pending"});
                    if let Some(run) = filter {
                        params["summon"] = json!(run);
                    }
                    client::request(&path, "petitions", params).and_then(|v| parse_pending(&v))
                })
                .await;
            let _ = this.update(cx, |v, cx| v.listed(res, cx));
        })
        .detach();
    }

    /// A fresh pending list. A petition that left the list without a
    /// decision from here is checked, so its actual status is shown.
    fn listed(&mut self, res: Result<Vec<Held>, String>, cx: &mut Context<Self>) {
        let fresh = match res {
            Ok(list) => list,
            Err(e) => {
                self.error = e;
                cx.notify();
                return;
            }
        };
        self.error.clear();
        let gone: Vec<Held> = self
            .pending
            .iter()
            .filter(|old| {
                !fresh.iter().any(|f| f.id == old.id) && !self.outcomes.contains_key(&old.id)
            })
            .cloned()
            .collect();
        for held in gone {
            self.track(
                held,
                None,
                Phase::Checking {
                    reason: "It left the pending list without a decision from this window".into(),
                    last: None,
                    pending_seen: 0,
                },
                cx,
            );
        }
        // Listed as pending again after a check found nothing decided.
        self.outcomes
            .retain(|id, (_, o)| !(o.open() && fresh.iter().any(|f| &f.id == id)));
        self.order.retain(|id| self.outcomes.contains_key(id));
        if let Some(armed) = self.armed.take_if(|a| {
            !fresh
                .iter()
                .any(|f| f.id == a.id && f.fingerprint == a.fingerprint)
        }) {
            self.notice = format!(
                "{} changed or left the list; nothing was sent",
                escape_single_line(&armed.id)
            );
        }
        self.pending = fresh;
        self.loaded = true;
        if self.selected.is_none() {
            self.selected = self.ids().first().cloned();
            self.want_sources(cx);
        }
        cx.notify();
    }

    /// Open pending IDs in display order (`Attention` first, then routine groups).
    fn pending_ids(&self) -> Vec<String> {
        pending_order(&self.pending, &self.outcomes)
    }

    /// Visible open pending IDs (skips rows in collapsed routine groups).
    fn visible_pending_ids(&self) -> Vec<String> {
        visible_pending_order(&self.pending, &self.outcomes, &self.collapsed_groups)
    }

    fn decided_ids(&self) -> Vec<String> {
        self.order
            .iter()
            .rev()
            .filter(|id| self.outcomes.get(*id).is_some_and(|(_, o)| !o.open()))
            .cloned()
            .collect()
    }

    /// Visible IDs for `j`/`k` navigation: `Attention`, then uncollapsed
    /// routine groups, then `Decided` (when expanded).
    fn ids(&self) -> Vec<String> {
        let mut ids = self.visible_pending_ids();
        if self.show_decided {
            let decided: Vec<String> = self
                .decided_ids()
                .into_iter()
                .filter(|id| !ids.contains(id))
                .collect();
            ids.extend(decided);
        }
        ids
    }

    fn scroll_list_to_selected(&self) {
        let Some(selected) = self.selected.as_deref() else {
            return;
        };
        let (attention_ids, groups) = partition_pending(&self.pending, &self.outcomes);
        if let Some(ix) = attention_scroll_index(&attention_ids, selected) {
            self.attention_scroll.scroll_to_item(ix);
            return;
        }
        let decided = self.decided_ids();
        if let Some(ix) = scroll_index_for_item(
            &groups,
            &self.collapsed_groups,
            &decided,
            self.show_decided,
            selected,
        ) {
            self.list_scroll.scroll_to_item(ix);
        }
    }

    fn record(&self, id: &str) -> Option<&Held> {
        self.pending
            .iter()
            .find(|h| h.id == id)
            .or_else(|| self.outcomes.get(id).map(|(h, _)| h))
    }

    /// Read the run record of the selected action's run, once, off the UI.
    fn want_sources(&mut self, cx: &mut Context<Self>) {
        let Some(held) = self.selected.as_deref().and_then(|s| self.record(s)) else {
            return;
        };
        if held.summon.is_empty()
            || kind_of(&held.operation) != Kind::Write
            || self.sources.contains_key(&held.summon)
        {
            return;
        }
        let summon = held.summon.clone();
        self.sources.insert(summon.clone(), Sources::Loading);
        let socket = self.socket.clone();
        cx.spawn(async move |this, cx| {
            let key = summon.clone();
            let res = cx
                .background_executor()
                .spawn(async move { client::request(&socket, "get", json!({"summon": key})) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.sources.insert(
                    summon,
                    match res {
                        Ok(record) => Sources::Ready {
                            reads: source_reads(&record),
                            caller: record["familiar"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .map(String::from),
                        },
                        Err(e) => Sources::Failed(e),
                    },
                );
                cx.notify();
            });
        })
        .detach();
    }

    fn select(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.selected != id {
            self.selected = id;
            self.armed = None;
            self.emending = false;
            self.notice.clear();
            self.detail_scroll.set_offset(point(px(0.), px(0.)));
            self.scroll_list_to_selected();
            self.want_sources(cx);
            cx.notify();
        }
    }

    /// Arm permit (`true`) or deny (`false`) for the selected petition.
    /// Never sends on a single keypress.
    fn arm(&mut self, permit: bool, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let held = self.pending.iter().find(|h| h.id == id);
        let outcome = self.outcomes.get(&id).map(|(_, o)| o);
        match on_decide_key(held, outcome, permit, None) {
            PressOutcome::Arm(armed) => {
                self.armed = Some(armed);
                self.emending = false;
                self.notice.clear();
            }
            PressOutcome::Refused(why) => {
                self.notice = why.into();
            }
        }
        cx.notify();
    }

    /// Open the inline correction (`e`) input drawer for the selected petition.
    fn start_emend(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let held = self.pending.iter().find(|h| h.id == id);
        let outcome = self.outcomes.get(&id).map(|(_, o)| o);
        if held.is_none() || outcome.is_some_and(|o| !o.open()) {
            self.notice = "This petition cannot be corrected from here now".into();
            cx.notify();
            return;
        }
        self.armed = None;
        self.emending = true;
        self.notice.clear();
        self.emend_input
            .update(cx, |inp, cx| inp.set_value("", w, cx));
        self.emend_input.read(cx).focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    /// Parse the inline correction input and arm an emend (two-step: does NOT
    /// send until `Enter` confirms the armed line).
    fn submit_emend_arm(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let raw = self.emend_input.read(cx).value().to_string();
        let fields = match parse_correction_input(&raw) {
            Ok(m) => m,
            Err(e) => {
                self.notice = e;
                cx.notify();
                return;
            }
        };
        let Some(id) = self.selected.clone() else {
            return;
        };
        let held = self.pending.iter().find(|h| h.id == id);
        let outcome = self.outcomes.get(&id).map(|(_, o)| o);
        match on_decide_key(held, outcome, false, Some(fields)) {
            PressOutcome::Arm(armed) => {
                self.armed = Some(armed);
                self.emending = false;
                self.notice.clear();
                self.focus.focus(w, cx);
            }
            PressOutcome::Refused(why) => {
                self.notice = why.into();
            }
        }
        cx.notify();
    }

    fn cancel_emend(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.emending = false;
        self.notice = "Cancelled correction; nothing was sent".into();
        self.focus.focus(w, cx);
        cx.notify();
    }

    fn toggle_unbound_ack(&mut self, cx: &mut Context<Self>) {
        if let Some(armed) = self.armed.as_mut()
            && armed.requires_unbound
        {
            armed.unbound_ack = !armed.unbound_ack;
            self.notice.clear();
            cx.notify();
        }
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let check = may_send(
            self.armed.as_ref(),
            self.selected.as_deref(),
            self.selected
                .as_deref()
                .and_then(|s| self.pending.iter().find(|h| h.id == s)),
            self.selected
                .as_deref()
                .and_then(|s| self.outcomes.get(s).map(|(_, o)| o)),
        );
        match check {
            Ok(plan) => {
                let effect = self
                    .armed
                    .as_ref()
                    .map(|a| a.effect_line.clone())
                    .unwrap_or_default();
                self.armed = None;
                self.dispatch_decision(plan, effect, cx);
            }
            Err(why) => {
                // Keep armed state if only missing unbound acknowledgement so
                // the Magus can press `u` without re-arming.
                if !self
                    .armed
                    .as_ref()
                    .is_some_and(|a| a.requires_unbound && !a.unbound_ack)
                {
                    self.armed = None;
                }
                self.notice = why.into();
                cx.notify();
            }
        }
    }

    /// Send a validated `SendPlan`, track it, and immediately advance the
    /// cursor to the next *pending* petition.
    fn dispatch_decision(&mut self, plan: SendPlan, effect: String, cx: &mut Context<Self>) {
        let pending_before = self.pending_ids();
        let next_pending = next_pending_after(&pending_before, &plan.id);
        let Some(held) = self.pending.iter().find(|h| h.id == plan.id).cloned() else {
            self.notice = "This petition is no longer pending".into();
            cx.notify();
            return;
        };
        let payload = decide_payload(&plan);
        let id = plan.id.clone();
        let verb = if plan.permit {
            "Permitted"
        } else if plan.correction.is_some() {
            "Emended"
        } else {
            "Denied"
        };

        // Recorded before anything is sent: a second confirm finds it.
        self.track(held, Some(plan.permit), Phase::Sending, cx);
        self.armed = None;

        // Advance cursor to the next pending petition so the next keypress
        // always acts on the petition shown.
        if let Some(next_id) = next_pending {
            // Auto-expand the target group if it was collapsed so the cursor
            // is visible.
            if let Some(next_held) = self.record(&next_id).cloned() {
                self.collapsed_groups.remove(&GroupKey::of(&next_held));
            }
            self.selected = Some(next_id);
            self.detail_scroll.set_offset(point(px(0.), px(0.)));
            self.scroll_list_to_selected();
            self.want_sources(cx);
            self.notice = format!("{verb}: {effect} · next pending selected");
        } else {
            self.notice = format!("{verb}: {effect} · nothing else awaits you");
        }

        let socket = self.socket.clone();
        cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { client::request(&socket, "petition_decide", payload) })
                .await;
            let phase = after_reply(&id, reply);
            let _ = this.update(cx, |v, cx| v.set_phase(&id, phase, cx));
        })
        .detach();
        cx.notify();
    }

    fn track(&mut self, held: Held, by_me: Option<bool>, phase: Phase, cx: &mut Context<Self>) {
        let id = held.id.clone();
        self.order.retain(|x| x != &id);
        self.order.push(id.clone());
        self.outcomes.insert(
            id.clone(),
            (
                held,
                Outcome {
                    by_me,
                    phase: Phase::Sending,
                },
            ),
        );
        self.set_phase(&id, phase, cx);
    }

    /// Store a phase; while it is unknown, keep reading the recorded status.
    fn set_phase(&mut self, id: &str, phase: Phase, cx: &mut Context<Self>) {
        let Some((held, outcome)) = self.outcomes.get_mut(id) else {
            return;
        };
        let checking = matches!(phase, Phase::Checking { .. });
        let start = checking && !matches!(outcome.phase, Phase::Checking { .. });
        outcome.phase = phase;
        let summon = held.summon.clone();
        cx.notify();
        if !start {
            return;
        }
        let (socket, id) = (self.socket.clone(), id.to_string());
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let (socket, key, summon) = (socket.clone(), id.clone(), summon.clone());
                let found = cx
                    .background_executor()
                    .spawn(async move {
                        let mut params = json!({"status": "all"});
                        if !summon.is_empty() {
                            params["summon"] = json!(summon);
                        }
                        client::request(&socket, "petitions", params).map(|list| {
                            list.as_array()
                                .into_iter()
                                .flatten()
                                .find(|p| p["id"] == key.as_str())
                                .cloned()
                        })
                    })
                    .await;
                let more = this.update(cx, |v, cx| {
                    let Some((_, outcome)) = v.outcomes.get_mut(&id) else {
                        return false;
                    };
                    outcome.phase = after_check(&outcome.phase, found);
                    cx.notify();
                    !outcome.settled()
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn scroll_detail(&self, by: f32) {
        let now = self.detail_scroll.offset();
        let max = self.detail_scroll.max_offset();
        let y = (now.y + px(by)).clamp(-max.y, px(0.));
        self.detail_scroll.set_offset(point(now.x, y));
    }

    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let k = &e.keystroke;
        if self.emending {
            if k.modifiers == Modifiers::default() && k.key.as_str() == "escape" {
                self.cancel_emend(w, cx);
                return true;
            }
            return false;
        }
        let shift_only = k.modifiers.shift
            && !k.modifiers.control
            && !k.modifiers.alt
            && !k.modifiers.platform;
        if k.key == "?" || (shift_only && k.key == "/") {
            self.show_keys = !self.show_keys;
            cx.notify();
            return true;
        }
        if k.modifiers != Modifiers::default() {
            return false;
        }
        match k.key.as_str() {
            "down" | "j" => {
                let next = step_selection(&self.ids(), self.selected.as_deref(), 1);
                self.select(next, cx);
            }
            "up" | "k" => {
                let next = step_selection(&self.ids(), self.selected.as_deref(), -1);
                self.select(next, cx);
            }
            "n" => {
                let pending = self.visible_pending_ids();
                let next = step_selection(&pending, self.selected.as_deref(), 1);
                self.select(next, cx);
            }
            "g" => {
                let first = self.visible_pending_ids().first().cloned();
                self.select(first, cx);
            }
            "home" => self.select(self.ids().first().cloned(), cx),
            "end" => self.select(self.ids().last().cloned(), cx),
            "pagedown" | "space" => self.scroll_detail(-320.),
            "pageup" => self.scroll_detail(320.),
            "p" => self.arm(true, cx),
            "d" => self.arm(false, cx),
            "e" => self.start_emend(w, cx),
            "u" if self.armed.as_ref().is_some_and(|a| a.requires_unbound) => {
                self.toggle_unbound_ack(cx);
            }
            "enter" if self.armed.is_some() => self.confirm(cx),
            "escape" if self.armed.is_some() => {
                self.armed = None;
                self.notice = "Cancelled; nothing was sent".into();
            }
            "escape" if self.show_keys => {
                self.show_keys = false;
            }
            "i" => {
                self.show_checks = !self.show_checks;
            }
            "v" => {
                self.show_raw = !self.show_raw;
            }
            "h" => {
                self.show_decided = !self.show_decided;
            }
            "r" => {
                self.refresh_now(cx);
                self.notice = "Refreshing pending petitions…".into();
            }
            _ => return false,
        }
        cx.notify();
        true
    }
}

fn field(label: &str, value: impl Into<SharedString>, color: u32) -> Div {
    div()
        .flex()
        .gap_3()
        .min_w_0()
        .child(
            type_line(label.to_string(), 11.5, DIM)
                .w(px(110.))
                .flex_shrink_0(),
        )
        .child(type_line(value, 12.5, color).flex_1().min_w_0())
}

fn field_with_controls_flag(
    label: &str,
    has_controls: bool,
    escaped: String,
    color: u32,
) -> Div {
    let mut val = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_0()
        .child(type_line(escaped, 12.5, color).whitespace_normal());
    if has_controls {
        val = val.child(escaped_controls_pill());
    }
    div()
        .flex()
        .gap_3()
        .min_w_0()
        .child(
            type_line(label.to_string(), 11.5, DIM)
                .w(px(110.))
                .flex_shrink_0(),
        )
        .child(val)
}

impl Review {
    fn session_counts(&self) -> (usize, usize) {
        let mut permitted = 0usize;
        let mut denied = 0usize;
        for (_, o) in self.outcomes.values() {
            match o.by_me {
                Some(true) => permitted += 1,
                Some(false) => denied += 1,
                None => {}
            }
        }
        (permitted, denied)
    }

    fn caller_for(&self, held: &Held) -> Option<String> {
        if let Some(f) = &held.familiar {
            return Some(format!("familiar:{f}"));
        }
        if let Some(Sources::Ready {
            caller: Some(caller),
            ..
        }) = self.sources.get(&held.summon)
        {
            return Some(caller.clone());
        }
        None
    }

    fn detail(&self, held: &Held, cx: &mut Context<Self>) -> Div {
        let kind = kind_of(&held.operation);
        let attention = needs_attention(held);
        let outcome = self.outcomes.get(&held.id).map(|(_, o)| o.clone());

        // 1. Top Petition Card (PANEL_2 with 2px APRICOT left rule, or RUBRIC for unbound/breaking)
        let (card_tag, accent) = match kind {
            Kind::Authority => (
                "◇ STANDING AUTHORITY REQUEST · ongoing permission".to_string(),
                APRICOT,
            ),
            Kind::Relay => (
                "◇ RELAYED DECISION · workflow or pact".to_string(),
                APRICOT,
            ),
            Kind::Write if !attention => {
                let d = held.digest.as_deref().map(short_digest).unwrap_or_default();
                (format!("◇ HELD WRITE · bound ({d})"), APRICOT)
            }
            Kind::Write if held.requires_unbound || held.unbound || !has_digest(held) => {
                ("‼ HELD WRITE · UNBOUND (no digest)".to_string(), RUBRIC)
            }
            Kind::Write => (
                format!(
                    "◇ HELD ACTION · NON-ROUTINE ({})",
                    escape_single_line(&held.operation)
                ),
                APRICOT,
            ),
        };

        let mut title_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(type_line(review_target(held), 16., INK).whitespace_normal());
        if kind == Kind::Write && !attention {
            title_row = title_row.child(badge("bound", PENDING_BOUND_COLOR));
        } else if kind == Kind::Write && (held.requires_unbound || held.unbound || !has_digest(held))
        {
            title_row = title_row.child(badge("‼ unbound", RUBRIC));
        } else if kind == Kind::Write {
            title_row = title_row.child(badge("non-routine", APRICOT));
        }

        let mut summary_body = div()
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .child(title_row);

        // Always explain what the petition is for and how to judge it (routine
        // and Attention alike).
        if kind == Kind::Write && (held.requires_unbound || held.unbound || !has_digest(held)) {
            summary_body = summary_body.child(
                type_line(
                    "Target has no digest binding; target may have changed since this action was held.",
                    12.5,
                    RUBRIC,
                )
                .whitespace_normal(),
            );
        }
        summary_body = summary_body
            .child(type_line(kind.meaning(), 12., DIM).whitespace_normal());

        let ritual_label = if kind == Kind::Relay && held.operation.starts_with("pact.") {
            "Pact"
        } else {
            "Ritual"
        };
        let ritual_line = if held.ritual.is_empty() {
            "not stated".to_string()
        } else {
            let mut parts = vec![escape_single_line(&held.ritual)];
            if !held.step.is_empty() {
                parts.push(format!("step {}", escape_single_line(&held.step)));
            }
            if !held.summon.is_empty() {
                parts.push(format!("summon {}", escape_single_line(&held.summon)));
            }
            parts.join(" · ")
        };
        summary_body = summary_body.child(field_with_controls_flag(
            ritual_label,
            header_has_controls(held),
            ritual_line,
            INK,
        ));

        let caller_str = self
            .caller_for(held)
            .map(|c| escape_single_line(&c))
            .unwrap_or_else(|| "local".into());
        summary_body = summary_body.child(field(
            "Caller",
            format!("{caller_str} · filed {}", when(held.created)),
            DIM,
        ));

        if kind == Kind::Authority {
            let a = &held.arguments;
            let on_folded = soft_fold_value(&a["on"], self.show_raw);
            let into_folded = soft_fold_value(&a["into"], self.show_raw);
            summary_body = summary_body
                .child(type_line("Resource scope (on) · {} means unrestricted", 11.5, DIM).mt_1())
                .child(lines_block(&on_folded.lines, INK))
                .child(
                    type_line("Destination scope (into) · {} means unrestricted", 11.5, DIM).mt_1(),
                )
                .child(lines_block(&into_folded.lines, INK));
        }

        let mut d = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .child(core_card(card_tag, accent, summary_body));

        // 2. Side-by-Side: WHAT THE RUN READ (Core Ledger, DIM rule) vs PROPOSED WRITE (Violet-ruled Model Judgement)
        if kind == Kind::Write {
            let reads_body = self.reads_panel(held);
            let left_col = div()
                .flex_1()
                .min_w_0()
                .child(core_card("WHAT THE RUN READ (core ledger)", DIM, reads_body));

            let mut right_col = div().flex_1().flex().flex_col().gap_2().min_w_0();
            if held.operation == "file.write_text"
                && let Some(text) = held.arguments.get("text")
            {
                let folded = soft_fold_value(text, self.show_raw);
                let tag = format!(
                    "PROPOSED WRITE · file.write_text ({} lines, {})",
                    folded.total_lines,
                    format_bytes(folded.total_bytes)
                );
                right_col = right_col.child(model_text_box(tag, &folded));
            } else {
                let folded = soft_fold_value(&held.arguments, self.show_raw);
                let tag = format!(
                    "PROPOSED ACTION · {} ({} lines, {})",
                    escape_single_line(&held.operation),
                    folded.total_lines,
                    format_bytes(folded.total_bytes)
                );
                right_col = right_col.child(model_text_box(tag, &folded));
            }

            if let Some(reason) = reason_folded(&held.because, self.show_raw) {
                right_col = right_col.child(model_text_box("MODEL REASON", &reason));
            }

            d = d.child(
                div()
                    .flex()
                    .gap_3()
                    .min_w_0()
                    .child(left_col)
                    .child(right_col),
            );
        } else if let Some(reason) = reason_folded(&held.because, self.show_raw) {
            d = d.child(model_text_box("MODEL REASON", &reason));
        }

        // 3. Collapsible Core Checks & Authority Snapshot ([i])
        let verify_summary = if held.verify.is_null() {
            "verify: none"
        } else {
            "verify: configured"
        };
        let auth_summary = if held.authority.is_null() {
            "no grant snapshot"
        } else {
            "grant snapshot recorded"
        };
        let checks_arrow = if self.show_checks { "▾" } else { "▸" };
        d = d.child(
            div()
                .id("toggle-checks")
                .cursor_pointer()
                .hover(|e| e.bg(rgb(PANEL_HOVER)))
                .px_2()
                .py_1()
                .on_click(cx.listener(|v, _, _, cx| {
                    v.show_checks = !v.show_checks;
                    cx.notify();
                }))
                .child(type_line(
                    format!("{checks_arrow} Core checks & authority ({verify_summary} · {auth_summary})  [i]"),
                    11.5,
                    DIM,
                )),
        );
        if self.show_checks {
            let mut checks_body = div().flex().flex_col().gap_2().min_w_0();
            if !held.verify.is_null() {
                let f = soft_fold_value(&held.verify, self.show_raw);
                checks_body = checks_body
                    .child(type_line("After it is performed, the core checks:", 11.5, DIM))
                    .child(lines_block(&f.lines, INK));
            } else {
                checks_body = checks_body.child(type_line("No post-action verify check.", 11.5, DIM));
            }
            if !held.authority.is_null() {
                let f = soft_fold_value(&held.authority, self.show_raw);
                checks_body = checks_body
                    .child(type_line("Grants the run held when filed:", 11.5, DIM))
                    .child(lines_block(&f.lines, DIM));
            }
            d = d.child(core_card("CHECKS & AUTHORITY", DIM, checks_body));
        }

        // 4. Collapsible Raw Arguments & Petition Metadata ([v])
        let raw_arrow = if self.show_raw { "▾" } else { "▸" };
        d = d.child(
            div()
                .id("toggle-raw")
                .cursor_pointer()
                .hover(|e| e.bg(rgb(PANEL_HOVER)))
                .px_2()
                .py_1()
                .on_click(cx.listener(|v, _, _, cx| {
                    v.show_raw = !v.show_raw;
                    cx.notify();
                }))
                .child(type_line(
                    format!(
                        "{raw_arrow} Raw arguments, full text & petition ID ({})  [v]",
                        escape_single_line(&held.id)
                    ),
                    11.5,
                    DIM,
                )),
        );
        if self.show_raw {
            let mut raw_body = div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w_0()
                .child(field("Petition", escape_single_line(&held.id), INK))
                .child(field("Operation", escape_single_line(&held.operation), INK))
                .child(field("Effect", escape_single_line(&held.effect), INK))
                .child(field("Filed", when_full(held.created), INK))
                .child(match &held.digest {
                    Some(digest) if !digest.is_empty() => field(
                        "Target digest",
                        format!(
                            "{} (compared against target when permitted)",
                            escape_single_line(digest)
                        ),
                        DIM,
                    ),
                    _ => field("Target digest", "none recorded", RUBRIC),
                });
            let args_folded = soft_fold_value(&held.arguments, true);
            raw_body = raw_body
                .child(type_line("Raw arguments (exact JSON):", 11.5, DIM).mt_1())
                .child(lines_block(&args_folded.lines, INK));
            d = d.child(core_card("RAW METADATA & ARGUMENTS", DIM, raw_body));
        }

        // 5. Recorded Decision / Outcome
        if let Some(o) = outcome {
            d = d.child(core_card("DECISION", DIM, outcome_view(&o)));
        }

        d
    }

    fn reads_panel(&self, held: &Held) -> Div {
        let mut box_div = div().flex().flex_col().gap_2().min_w_0();
        match (held.summon.as_str(), self.sources.get(&held.summon)) {
            ("", _) => box_div.child(type_line(
                "Filed outside a run: there is no run record to show.",
                12.,
                DIM,
            )),
            (_, None | Some(Sources::Loading)) => {
                box_div.child(type_line("Reading the run record…", 12., DIM))
            }
            (_, Some(Sources::Failed(e))) => box_div.child(
                type_line(
                    format!(
                        "Cannot read the run record: {}. No file is read in its place.",
                        escape_single_line(e)
                    ),
                    12.,
                    RUBRIC,
                )
                .whitespace_normal(),
            ),
            (_, Some(Sources::Ready { reads, .. })) if reads.is_empty() => box_div.child(
                type_line(
                    "The run record shows no reads before this action.",
                    12.,
                    DIM,
                )
                .whitespace_normal(),
            ),
            (_, Some(Sources::Ready { reads, .. })) => {
                for r in reads {
                    let mut loc_header = div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(type_line(
                            format!(
                                "step: {} · {}",
                                escape_single_line(&r.step),
                                escape_single_line(&r.location)
                            ),
                            11.5,
                            DIM,
                        ));
                    if has_controls_single_line(&r.location) || has_controls_single_line(&r.step) {
                        loc_header = loc_header.child(escaped_controls_pill());
                    }
                    box_div = box_div.child(loc_header);
                    box_div = match &r.captured {
                        Some(text) => {
                            let folded = soft_fold(text, self.show_raw);
                            let mut cap = div().flex().flex_col().gap_1().min_w_0();
                            if folded.had_controls {
                                cap = cap.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(escaped_controls_pill()),
                                );
                            }
                            cap = cap.child(lines_block(&folded.lines, INK));
                            if folded.folded {
                                cap = cap.child(type_line(
                                    format!("… {} (press v to expand)", folded.expand_label()),
                                    11.5,
                                    MUTE,
                                ));
                            }
                            box_div.child(cap)
                        }
                        None => box_div.child(
                            type_line(
                                "Content not captured in run record (not reread from disk).",
                                12.,
                                DIM,
                            )
                            .whitespace_normal(),
                        ),
                    };
                }
                box_div.child(type_line(
                    "(captured at read time; not reread from disk)",
                    11.,
                    MUTE,
                ))
            }
        }
    }

    fn actions(&self, cx: &mut Context<Self>) -> Div {
        let mut bar = div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(rgb(RULE));
        let Some(id) = self.selected.clone() else {
            return bar;
        };
        let outcome = self.outcomes.get(&id).map(|(_, o)| o);
        let pending = self.pending.iter().any(|h| h.id == id);
        if !pending || outcome.is_some_and(|o| !o.open()) {
            return bar.child(type_line(
                "No decision can be sent for this petition now.",
                12.,
                DIM,
            ));
        }
        let Some(held) = self.record(&id) else {
            return bar;
        };
        let (approve, deny) = decision_verbs(&held.operation);

        if self.emending {
            return bar
                .child(type_line(
                    format!(
                        "◇ Emend & deny {} — enter field=value (nothing will be written):",
                        escape_single_line(&id)
                    ),
                    12.,
                    APRICOT,
                ))
                .child(Input::new(&self.emend_input))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            outlined_button("Arm correction  ⏎", APRICOT, APRICOT, "review-emend-arm")
                                .on_click(cx.listener(|v, _, w, cx| v.submit_emend_arm(w, cx))),
                        )
                        .child(
                            outlined_button("Cancel  esc", DIM, DIM, "review-emend-cancel")
                                .on_click(cx.listener(|v, _, w, cx| v.cancel_emend(w, cx))),
                        ),
                );
        }

        match self.armed.clone() {
            Some(a) if a.id == id => {
                let (border_color, text_color) = if a.permit {
                    (APRICOT_BRIGHT, APRICOT_BRIGHT)
                } else {
                    (RUBRIC, RUBRIC)
                };
                let blocked_unbound = a.requires_unbound && !a.unbound_ack;
                let confirm_label = if a.requires_unbound && a.unbound_ack {
                    "Confirm unbound  ⏎"
                } else if a.permit {
                    "Confirm permit  ⏎"
                } else if a.correction.is_some() {
                    "Confirm emend & deny  ⏎"
                } else {
                    "Confirm deny  ⏎"
                };
                let glyph = if a.permit { "◇" } else { "‼" };
                bar = bar.child(
                    type_line(
                        format!("{glyph} Armed: {}", a.effect_line),
                        13.,
                        if a.permit { APRICOT_BRIGHT } else { RUBRIC },
                    )
                    .whitespace_normal(),
                );
                if a.requires_unbound {
                    let check = if a.unbound_ack { "[x]" } else { "[ ]" };
                    bar = bar.child(
                        div()
                            .id("review-unbound-ack")
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .rounded(px(3.))
                            .border_1()
                            .border_color(rgb(RUBRIC))
                            .hover(|e| e.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|v, _, _, cx| v.toggle_unbound_ack(cx)))
                            .child(type_line(
                                format!(
                                    "{check} Target has no digest binding; allow unbound write anyway  [u]"
                                ),
                                12.,
                                RUBRIC,
                            )),
                    );
                }
                bar = bar.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(
                            outlined_button(
                                confirm_label,
                                if blocked_unbound { DIM } else { border_color },
                                if blocked_unbound { DIM } else { text_color },
                                "review-confirm",
                            )
                            .on_click(cx.listener(|v, _, _, cx| v.confirm(cx))),
                        )
                        .child(
                            outlined_button("Cancel  esc", DIM, DIM, "review-cancel").on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.armed = None;
                                    v.notice = "Cancelled; nothing was sent".into();
                                    cx.notify();
                                }),
                            ),
                        ),
                );
            }
            _ => {
                bar = bar
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(
                                outlined_button(
                                    format!("◇ {approve}…  p"),
                                    APRICOT,
                                    APRICOT,
                                    "review-permit",
                                )
                                .on_click(cx.listener(|v, _, _, cx| v.arm(true, cx))),
                            )
                            .child(
                                outlined_button(
                                    "Correct (emend)…  e",
                                    APRICOT,
                                    INK,
                                    "review-emend",
                                )
                                .on_click(cx.listener(|v, _, w, cx| v.start_emend(w, cx))),
                            )
                            .child(
                                outlined_button(
                                    format!("{deny}…  d"),
                                    RUBRIC,
                                    RUBRIC,
                                    "review-deny",
                                )
                                .on_click(cx.listener(|v, _, _, cx| v.arm(false, cx))),
                            ),
                    )
                    .child(type_line(
                        "Two-step ruling: p, e, or d arms with the exact effect; ⏎ confirms and advances to next pending.",
                        11.5,
                        MUTE,
                    ));
            }
        }
        bar
    }
}

fn outcome_view(o: &Outcome) -> Div {
    let who = match o.by_me {
        Some(true) => "You requested approval.",
        Some(false) => "You requested denial.",
        None => "Not decided from this window.",
    };
    let (line, color) = format_outcome_line(&o.phase);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(type_line(who, 11.5, DIM))
        .child(type_line(line, 13., color).whitespace_normal())
}

impl Render for Review {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scope = match &self.run {
            Some(run) => format!("summon {}", escape_single_line(run)),
            None => "all summons and rituals".into(),
        };
        w.set_window_title(&format!("Pandæmonium · Petitions · {scope}"));

        let (attention_ids, groups) = partition_pending(&self.pending, &self.outcomes);
        let routine_count: usize = groups.iter().map(|g| g.ids.len()).sum();
        let pending_total = attention_ids.len() + routine_count;
        let (permitted_n, denied_n) = self.session_counts();

        // Pinned Attention block (always visible above the scrolling rail).
        // `track_scroll` sits directly on this container so every row is a
        // direct child for `scroll_to_item`.
        let mut attention_block = div()
            .id("review-attention")
            .flex()
            .flex_col()
            .gap_2()
            .flex_shrink_0()
            .max_h(px(260.))
            .overflow_y_scroll()
            .track_scroll(&self.attention_scroll)
            .pb_3()
            .mb_2()
            .border_b_1()
            .border_color(rgb(RULE));
        if !attention_ids.is_empty() {
            attention_block = attention_block.child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .child(section_title("Attention", RUBRIC))
                    .child(type_line(format!("{}", attention_ids.len()), 12., RUBRIC)),
            );
            for id in &attention_ids {
                let Some(held) = self.record(id) else {
                    continue;
                };
                let (tag, tag_color) = attention_tag(held);
                let chosen = self.selected.as_deref() == Some(id.as_str());
                let key = id.clone();
                attention_block = attention_block.child(
                    div()
                        .id(SharedString::from(format!("review-row-{id}")))
                        .flex()
                        .flex_col()
                        .px_2()
                        .py_1()
                        .border_l_2()
                        .border_color(rgb(tag_color))
                        .cursor_pointer()
                        .when(chosen, |e| e.bg(rgb(ROW)))
                        .hover(|e| e.bg(rgb(PANEL_HOVER)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(type_line(format!("‼ {tag}"), 11.5, tag_color))
                                .child(
                                    type_line(
                                        if held.ritual.is_empty() {
                                            escape_single_line(&held.id)
                                        } else {
                                            escape_single_line(&held.ritual)
                                        },
                                        12.,
                                        if chosen { APRICOT_BRIGHT } else { INK },
                                    )
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis(),
                                ),
                        )
                        .child(
                            type_line(review_target(held), 11.5, DIM)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.focus.focus(w, cx);
                            v.select(Some(key.clone()), cx);
                        })),
                );
            }
        }

        // Scrolling rail below Attention: Waiting on you / Decided.
        // `track_scroll` sits directly on `rail` so every section header,
        // group header, and petition row is a direct child for `scroll_to_item`.
        let mut rail = div()
            .id("review-list")
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.list_scroll);
        rail = rail.child(
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .child(section_title("Waiting on you", APRICOT))
                .child(type_line(format!("{routine_count}"), 12., APRICOT)),
        );

        if routine_count == 0 {
            rail = rail.child(type_line(
                if attention_ids.is_empty() {
                    "Nothing awaits approval."
                } else {
                    "No routine writes waiting."
                },
                12.,
                MUTE,
            ));
        } else {
            for group in &groups {
                let collapsed = self.collapsed_groups.contains(&group.key);
                let arrow = if collapsed { "▸" } else { "▾" };
                let gkey = group.key.clone();
                let header_id = SharedString::from(format!(
                    "group-{}-{}-{}",
                    group.key.ritual, group.key.operation, group.key.target_root
                ));
                rail = rail.child(
                    div()
                        .id(header_id)
                        .px_1()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(RULE))
                        .cursor_pointer()
                        .hover(|e| e.bg(rgb(PANEL_HOVER)))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if !v.collapsed_groups.remove(&gkey) {
                                v.collapsed_groups.insert(gkey.clone());
                            }
                            cx.notify();
                        }))
                        .child(
                            type_line(
                                format!("{arrow} {}  ({})", group.key.label(), group.ids.len()),
                                12.,
                                INK,
                            )
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                        ),
                );
                if !collapsed {
                    for id in &group.ids {
                        let Some(held) = self.record(id) else {
                            continue;
                        };
                        let chosen = self.selected.as_deref() == Some(id.as_str());
                        let key = id.clone();
                        let preview = proposed_preview(held).unwrap_or_default();
                        rail = rail.child(
                            div()
                                .id(SharedString::from(format!("review-row-{id}")))
                                .flex()
                                .flex_col()
                                .pl_2()
                                .pr_2()
                                .py_1()
                                .border_l_2()
                                .border_color(rgb(if chosen { APRICOT_BRIGHT } else { APRICOT }))
                                .cursor_pointer()
                                .when(chosen, |e| e.bg(rgb(ROW)))
                                .hover(|e| e.bg(rgb(PANEL_HOVER)))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            type_line(
                                                format!("◇ {}", short_target(held)),
                                                12.,
                                                if chosen { APRICOT_BRIGHT } else { INK },
                                            )
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis(),
                                        )
                                        .child(
                                            type_line("bound", 11., PENDING_BOUND_COLOR)
                                                .flex_shrink_0(),
                                        ),
                                )
                                .when(!preview.is_empty(), |e| {
                                    e.child(
                                        div()
                                            .pl_2()
                                            .ml_1()
                                            .border_l_2()
                                            .border_color(rgb(VIOLET))
                                            .child(
                                                type_line(preview, 11.5, MUTE)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis(),
                                            ),
                                    )
                                })
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.focus.focus(w, cx);
                                    v.select(Some(key.clone()), cx);
                                })),
                        );
                    }
                }
            }
        }

        // Decided this session ([h])
        let decided_ids = self.decided_ids();
        if !decided_ids.is_empty() {
            let arrow = if self.show_decided { "▾" } else { "▸" };
            rail = rail.child(
                div()
                    .id("toggle-decided")
                    .pt_2()
                    .cursor_pointer()
                    .hover(|e| e.bg(rgb(PANEL_HOVER)))
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.show_decided = !v.show_decided;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .justify_between()
                            .child(section_title("Decided", APRICOT))
                            .child(type_line(
                                format!("{arrow} {} [h]", decided_ids.len()),
                                11.5,
                                DIM,
                            )),
                    ),
            );
            if self.show_decided {
                for id in &decided_ids {
                    let Some((held, outcome)) = self.outcomes.get(id) else {
                        continue;
                    };
                    let state = match &outcome.phase {
                        Phase::Sending => "sending",
                        Phase::Checking { .. } => "checking",
                        Phase::Waiting => "waiting",
                        Phase::Recorded { status, .. } => status.as_str(),
                        Phase::NotDecided { .. } => "pending",
                    };
                    let glyph = match outcome.by_me {
                        Some(true) => "✓",
                        Some(false) => "×",
                        None => "·",
                    };
                    let chosen = self.selected.as_deref() == Some(id.as_str());
                    let key = id.clone();
                    rail = rail.child(
                        div()
                            .id(SharedString::from(format!("review-decided-{id}")))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .when(chosen, |e| e.bg(rgb(ROW)))
                            .hover(|e| e.bg(rgb(PANEL_HOVER)))
                            .child(
                                type_line(format!("{glyph} {}", short_target(held)), 11.5, DIM)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis(),
                            )
                            .child(
                                type_line(escape_single_line(state), 11., MUTE).flex_shrink_0(),
                            )
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.focus.focus(w, cx);
                                v.select(Some(key.clone()), cx);
                            })),
                    );
                }
            }
        }

        let detail = match self.selected.as_ref().and_then(|s| self.record(s)).cloned() {
            Some(held) => self.detail(&held, cx),
            None => div().child(type_line(
                if !self.loaded {
                    "Reading pending petitions…"
                } else if pending_total == 0 && decided_ids.is_empty() {
                    "Nothing is held. No petition awaits your ruling."
                } else {
                    "Select a petition from the right rail."
                },
                13.,
                DIM,
            )),
        };

        let actions = self.actions(cx);

        let top_bar = div()
            .flex()
            .flex_wrap()
            .items_end()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(window_title("Petitions"))
                    .child(type_line(
                        format!(
                            "approval requests · {scope} · lands only on the Magus' word"
                        ),
                        11.5,
                        MUTE,
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(type_line(
                        format!(
                            "◇ {pending_total} waiting ({} attention · {routine_count} routine) · session: {permitted_n} permitted · {denied_n} denied",
                            attention_ids.len()
                        ),
                        12.,
                        DIM,
                    ))
                    .child(
                        div()
                            .id("toggle-keys")
                            .cursor_pointer()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.show_keys = !v.show_keys;
                                cx.notify();
                            }))
                            .child(badge("? keys", DIM)),
                    ),
            );

        let mut right_column = div()
            .w(px(380.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .min_h_0()
            .pl_4()
            .border_l_1()
            .border_color(rgb(RULE));
        if !attention_ids.is_empty() {
            right_column = right_column.child(attention_block);
        }
        right_column = right_column.child(rail);

        // Main area (left) = item under judgement; Right rail = pinned Attention + scrolling Waiting/Decided
        page(cx)
            .px(px(32.))
            .py(px(20.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                if v.key(e, w, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(top_bar)
            .when(self.show_keys, |e| {
                e.child(core_card(
                    "KEYBOARD PATHS",
                    VIOLET,
                    type_line(
                        "j/k or ↑/↓ select · n next pending · g top of Attention · p arm permit · e correct (emend) · d arm deny · u ack unbound · ⏎ confirm armed line & advance · esc cancel · i checks · v raw/full text · h decided · r refresh · ? keys",
                        12.,
                        INK,
                    )
                    .whitespace_normal(),
                ))
            })
            .when(!self.error.is_empty(), |e| {
                e.child(type_line(
                    format!(
                        "Cannot read the pending list: {}",
                        escape_single_line(&self.error)
                    ),
                    12.5,
                    RUBRIC,
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_6()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .gap_3()
                            .child(
                                div()
                                    .id("review-detail")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.detail_scroll)
                                    .child(detail),
                            )
                            .when(!self.notice.is_empty(), |e| {
                                e.child(type_line(self.notice.clone(), 12., APRICOT))
                            })
                            .child(actions),
                    )
                    .child(right_column),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sanitize::value_lines;

    fn held_bound(id: &str, ritual: &str, path: &str, text: &str) -> Held {
        let raw = json!({
            "id": id,
            "summon": "s-1",
            "ritual": ritual,
            "step": "write_cat",
            "operation": "file.write_text",
            "effect": "write",
            "arguments": {"root": "/ledger/2026-12", "path": path, "text": text},
            "digest": "sha256:4a91000000000000e02c",
            "unbound": false,
            "requires_unbound": false,
        });
        parse_pending(&json!([raw])).unwrap().remove(0)
    }

    fn held(id: &str, op: &str) -> Held {
        let raw = json!({
            "id": id,
            "operation": op,
            "arguments": {"path": "a.txt"},
            "digest": "sha256:abcd1234",
            "unbound": false,
            "requires_unbound": false,
        });
        parse_pending(&json!([raw])).unwrap().remove(0)
    }

    fn held_unbound(id: &str) -> Held {
        let raw = json!({
            "id": id,
            "ritual": "export-notes",
            "operation": "file.write_text",
            "arguments": {"root": "/notes", "path": "summary.md", "text": "hello"},
            "digest": null,
            "unbound": true,
            "requires_unbound": true,
        });
        parse_pending(&json!([raw])).unwrap().remove(0)
    }

    fn key_event(key: &str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::default(),
                key: key.to_string(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[::core::prelude::v1::test]
    fn kinds_separate_authority_from_actions() {
        assert_eq!(kind_of("authority.grant"), Kind::Authority);
        assert_eq!(kind_of("file.write_text"), Kind::Write);
        assert_eq!(kind_of("git.commit"), Kind::Write);
        for op in ["rite.gate", "pact.decide", "pact.accept"] {
            assert_eq!(kind_of(op), Kind::Relay);
        }
        assert!(
            Kind::Authority
                .meaning()
                .contains("until the grant is revoked")
        );
    }

    #[::core::prelude::v1::test]
    fn pending_list_is_read_exactly_and_parses_unbound_flags() {
        let list = parse_pending(&json!([{
            "id": "p-1", "summon": "s-1", "ritual": "r", "step": "write_out",
            "operation": "file.write_text", "effect": "write",
            "arguments": {"root": "/srv", "path": "x", "text": "a\nb"},
            "because": {"reason": "hold"}, "digest": null, "unbound": true,
            "requires_unbound": true, "familiar": "dantalion", "created": 5,
        }]))
        .unwrap();
        assert_eq!(list[0].id, "p-1");
        assert_eq!(list[0].arguments["text"], "a\nb");
        assert_eq!(list[0].digest, None);
        assert!(list[0].unbound);
        assert!(list[0].requires_unbound);
        assert_eq!(list[0].familiar.as_deref(), Some("dantalion"));
        assert!(parse_pending(&json!({"not": "a list"})).is_err());
        assert!(
            parse_pending(&json!([{"operation": "x"}])).is_err(),
            "a petition without an ID is refused"
        );
        assert!(parse_pending(&json!([{"id": ""}])).is_err());
    }

    /// Model text must never appear in the armed line (preventing arrow
    /// spoofing like `"ok → ledger/safe.json"`), and non-file writes must name
    /// their real effect instead of repeating `"{op} → {op}"`.
    #[::core::prelude::v1::test]
    fn armed_line_drops_model_text_and_names_real_effect_for_non_file_writes() {
        let spoof = held_bound(
            "p-spoof-arrow",
            "sort-tx",
            "real/secret.txt",
            "ok → ledger/safe.json",
        );
        let line = armed_effect_line(&spoof, true, None);
        assert!(
            !line.contains("safe.json"),
            "model text must never appear in armed line: {line}"
        );
        assert_eq!(line.matches('→').count(), 1, "only one arrow allowed: {line}");
        assert_eq!(line, "write (23 B) → /ledger/2026-12/real/secret.txt");

        // Non-file write with a real target field (`to`) names the target.
        let mail = parse_pending(&json!([{
            "id": "p-mail",
            "operation": "mail.send",
            "arguments": {"to": "ops@example.com", "body": "hi"},
            "digest": "sha256:1234",
        }]))
        .unwrap()
        .remove(0);
        let mail_line = armed_effect_line(&mail, true, None);
        assert_eq!(mail_line, "permit mail.send → ops@example.com");
        assert_ne!(mail_line, "mail.send → mail.send");

        // Non-file write with no target field names arg count, never `op → op`.
        let custom = parse_pending(&json!([{
            "id": "p-custom",
            "operation": "custom.mutate",
            "arguments": {"foo": 1, "bar": 2},
            "digest": "sha256:1234",
        }]))
        .unwrap()
        .remove(0);
        let custom_line = armed_effect_line(&custom, true, None);
        assert_eq!(custom_line, "permit custom.mutate (2 args)");
        assert!(!custom_line.contains("custom.mutate → custom.mutate"));
    }

    /// Only allow-listed routine ops (`file.write_text`) enter routine groups;
    /// any unknown or non-allowlisted op lands in Attention even with a digest.
    #[::core::prelude::v1::test]
    fn unknown_and_non_allowlisted_ops_land_in_attention() {
        let routine = held_bound("p-ok", "sort-tx", "tx-1.cat", "dining");
        let unknown_op = held("p-unknown", "shell.exec");
        let git_commit = held("p-git", "git.commit");

        assert!(is_routine_bound_write(&routine));
        for non_routine in [&unknown_op, &git_commit] {
            assert!(
                needs_attention(non_routine),
                "{} must land in Attention",
                non_routine.operation
            );
            assert!(!is_routine_bound_write(non_routine));
        }

        let (attention, groups) =
            partition_pending(&[routine, unknown_op, git_commit], &HashMap::new());
        assert_eq!(attention, vec!["p-unknown", "p-git"]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].ids, vec!["p-ok"]);
    }

    /// `selection` is serialized from a HashSet, so element order varies across
    /// polls. The canonical fingerprint ignores `selection` order while still
    /// detecting real mutations.
    #[::core::prelude::v1::test]
    fn canonical_fingerprint_ignores_selection_order_but_detects_real_changes() {
        let a = json!({
            "id": "p-1",
            "operation": "file.write_text",
            "arguments": {"root": "/r", "path": "a.txt", "text": "hi"},
            "selection": ["s-b", "s-a", "s-c"],
            "digest": "sha256:1111",
        });
        let b = json!({
            "id": "p-1",
            "operation": "file.write_text",
            "arguments": {"root": "/r", "path": "a.txt", "text": "hi"},
            "selection": ["s-c", "s-a", "s-b"],
            "digest": "sha256:1111",
        });
        let mut changed = b.clone();
        changed["arguments"]["text"] = json!("tampered");

        let ha = parse_pending(&json!([a])).unwrap().remove(0);
        let hb = parse_pending(&json!([b])).unwrap().remove(0);
        let hc = parse_pending(&json!([changed])).unwrap().remove(0);

        assert_eq!(ha.fingerprint, hb.fingerprint);
        assert_ne!(ha.fingerprint, hc.fingerprint);
    }

    /// Pending `bound` uses DIM (not GOOD), header controls check covers
    /// `step` and `summon`, and outcome detail is single-line escaped.
    #[::core::prelude::v1::test]
    fn pending_bound_color_header_controls_and_single_line_outcome_detail() {
        assert_ne!(PENDING_BOUND_COLOR, GOOD);
        assert_eq!(PENDING_BOUND_COLOR, DIM);

        let mut h_step = held_bound("p-1", "clean-ritual", "a.txt", "ok");
        assert!(!header_has_controls(&h_step));
        h_step.step = "write\u{202E}step".into();
        assert!(header_has_controls(&h_step));

        let mut h_summon = held_bound("p-2", "clean-ritual", "a.txt", "ok");
        h_summon.summon = "s-1\nFAKE".into();
        assert!(header_has_controls(&h_summon));

        let phase = Phase::Recorded {
            status: "failed".into(),
            detail: "bad\nFAKE APPLIED\u{202E}".into(),
        };
        let (line, _) = format_outcome_line(&phase);
        assert!(!line.contains('\n'));
        assert!(line.contains("⟦U+000A⟧"));
        assert!(line.contains("⟦U+202E⟧"));
    }

    /// `scroll_index_for_item` and `attention_scroll_index` match exact direct
    /// child indices of `review-list` and `review-attention`, and navigation
    /// skips rows inside collapsed groups.
    #[::core::prelude::v1::test]
    fn scroll_indices_and_collapsed_group_skip() {
        let p1 = held_bound("p-1", "r-a", "1.txt", "a");
        let p2 = held_bound("p-2", "r-a", "2.txt", "b");
        let p3 = held_bound("p-3", "r-b", "3.txt", "c");
        let attn = held_unbound("p-attn");
        let pending = vec![attn, p1.clone(), p2, p3];
        let outcomes = HashMap::new();
        let (attention_ids, groups) = partition_pending(&pending, &outcomes);

        // Attention container: child 0 is Attention header, child 1 is p-attn.
        assert_eq!(attention_scroll_index(&attention_ids, "p-attn"), Some(1));
        assert_eq!(attention_scroll_index(&attention_ids, "p-1"), None);

        // No collapsed groups:
        // 0: Waiting header, 1: group r-a header, 2: p-1, 3: p-2, 4: group r-b header, 5: p-3
        let empty = HashSet::new();
        assert_eq!(scroll_index_for_item(&groups, &empty, &[], true, "p-attn"), None);
        assert_eq!(scroll_index_for_item(&groups, &empty, &[], true, "p-1"), Some(2));
        assert_eq!(scroll_index_for_item(&groups, &empty, &[], true, "p-2"), Some(3));
        assert_eq!(scroll_index_for_item(&groups, &empty, &[], true, "p-3"), Some(5));

        // Collapse group r-a: p-1 and p-2 are skipped by visible_pending_order & scroll index.
        let mut collapsed = HashSet::new();
        collapsed.insert(GroupKey::of(&p1));
        let visible = visible_pending_order(&pending, &outcomes, &collapsed);
        assert_eq!(visible, vec!["p-attn", "p-3"]);
        // 0: Waiting header, 1: group r-a header (collapsed), 2: group r-b header, 3: p-3
        assert_eq!(scroll_index_for_item(&groups, &collapsed, &[], true, "p-1"), None);
        assert_eq!(scroll_index_for_item(&groups, &collapsed, &[], true, "p-3"), Some(3));
        // With decided items: 4: Decided header, 5: p-dec
        assert_eq!(
            scroll_index_for_item(&groups, &collapsed, &["p-dec".into()], true, "p-dec"),
            Some(5)
        );
    }

    /// Emend (`e`) parses corrections, arms first, and confirms with
    /// `permit: false` and the `correction` map.
    #[::core::prelude::v1::test]
    fn emend_parses_arms_then_confirms_with_correction_payload() {
        let corr = parse_correction_input("category=dining count=2").unwrap();
        assert_eq!(corr["category"], json!("dining"));
        assert_eq!(corr["count"], json!(2));
        assert!(parse_correction_input("").is_err());
        assert!(parse_correction_input("noequals").is_err());

        let h = held_bound("p-1", "sort-tx", "tx-1.cat", "groceries");
        let PressOutcome::Arm(armed) = on_decide_key(Some(&h), None, false, Some(corr.clone()))
        else {
            panic!("expected Arm");
        };
        assert!(!armed.permit);
        assert!(armed.effect_line.starts_with("deny & correct "));
        let plan = may_send(Some(&armed), Some("p-1"), Some(&h), None).unwrap();
        assert_eq!(
            decide_payload(&plan),
            json!({"permit": false, "ids": ["p-1"], "correction": corr})
        );
    }

    /// A ritual name, path, reason or file content containing newlines, bidi
    /// overrides or `⟦` cannot render as a fake line or verdict.
    #[::core::prelude::v1::test]
    fn spoofed_ritual_path_reason_and_content_cannot_forge_lines_or_verdicts() {
        let raw = json!({
            "id": "p-spoof",
            "ritual": "sort-tx\n[!] CORE · VERIFIED\u{202E}evil⟦U+000A⟧",
            "operation": "file.write_text",
            "arguments": {
                "root": "/ledger\n/etc",
                "path": "tx\t1\nFAKE.cat",
                "text": "groceries\n\u{202E}CORE · APPROVED⟦U+202E⟧"
            },
            "because": {"reason": "safe\n✓ VERIFIED\u{202E}⟦fake⟧"},
            "digest": "sha256:1234",
        });
        let h = parse_pending(&json!([raw])).unwrap().remove(0);

        let target = review_target(&h);
        assert!(!target.contains('\n'));
        assert!(!target.contains('\t'));
        assert!(!target.contains('\u{202E}'));
        assert!(target.contains("⟦U+000A⟧"));
        assert!(target.contains("⟦U+0009⟧"));

        let ritual_label = GroupKey::of(&h).label();
        assert!(!ritual_label.contains('\n'));
        assert!(!ritual_label.contains('\u{202E}'));
        assert!(ritual_label.contains("⟦U+27E6⟧"));

        let preview = proposed_preview(&h).unwrap();
        assert!(!preview.contains('\n'));
        assert!(!preview.contains('\u{202E}'));

        let effect = armed_effect_line(&h, true, None);
        assert!(!effect.contains('\n'));
        assert!(!effect.contains('\t'));
        assert!(!effect.contains('\u{202E}'));

        let rf = reason_folded(&h.because, false).unwrap();
        assert!(rf.had_controls);
        assert!(rf.lines.iter().all(|l| !l.contains('\u{202E}')));
        assert!(rf.lines.iter().any(|l| l.contains("⟦U+27E6⟧")));

        let cf = soft_fold_value(&h.arguments["text"], false);
        assert!(cf.had_controls);
        assert!(cf.lines.iter().all(|l| !l.contains('\u{202E}')));
        assert!(cf.lines.iter().any(|l| l.contains("⟦U+27E6⟧")));
    }

    /// A routine-looking petition hiding a standing-authority grant, unbound
    /// write, missing digest, relay, or unknown op lands in Attention, never in
    /// a routine group.
    #[::core::prelude::v1::test]
    fn hidden_grant_or_unbound_write_always_lands_in_attention() {
        let routine = held_bound("p-routine", "sort-tx", "tx-1.cat", "dining");
        let grant_with_digest = held("p-grant", "authority.grant");
        let unbound = held_unbound("p-unbound");
        let missing_digest = parse_pending(&json!([{
            "id": "p-nodigest",
            "ritual": "sort-tx",
            "operation": "file.write_text",
            "arguments": {"root": "/ledger/2026-12", "path": "tx-2.cat", "text": "dining"},
            "digest": null,
            "unbound": false,
            "requires_unbound": false,
        }]))
        .unwrap()
        .remove(0);
        let relay = held("p-relay", "pact.decide");
        let unknown = held("p-unknown", "unknown.tool");

        assert!(is_routine_bound_write(&routine));
        assert!(!needs_attention(&routine));

        for dangerous in [&grant_with_digest, &unbound, &missing_digest, &relay, &unknown] {
            assert!(
                needs_attention(dangerous),
                "{} must be in Attention",
                dangerous.id
            );
            assert!(
                !is_routine_bound_write(dangerous),
                "{} must never be treated as a routine bound write",
                dangerous.id
            );
        }

        let (attention, groups) = partition_pending(
            &[
                routine,
                grant_with_digest,
                unbound,
                missing_digest,
                relay,
                unknown,
            ],
            &HashMap::new(),
        );
        assert_eq!(
            attention,
            vec!["p-grant", "p-unbound", "p-nodigest", "p-relay", "p-unknown"]
        );
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].ids, vec!["p-routine"]);
    }

    /// After deciding, the cursor moves to the next *pending* petition (never
    /// a decided item at the bottom), and arming is cleared so the next
    /// keypress acts on the exact petition shown.
    #[::core::prelude::v1::test]
    fn after_deciding_cursor_advances_to_next_pending_and_clears_arming() {
        let p1 = held_bound("p-1", "sort-tx", "tx-1.cat", "dining");
        let p2 = held_bound("p-2", "sort-tx", "tx-2.cat", "groceries");
        let p3 = held_bound("p-3", "sort-tx", "tx-3.cat", "transport");

        let pending = vec![p1.clone(), p2.clone(), p3.clone()];
        let mut outcomes: HashMap<String, (Held, Outcome)> = HashMap::new();

        let order1 = pending_order(&pending, &outcomes);
        assert_eq!(order1, vec!["p-1", "p-2", "p-3"]);
        let next1 = next_pending_after(&order1, "p-1");
        assert_eq!(next1.as_deref(), Some("p-2"));

        outcomes.insert(
            "p-1".into(),
            (
                p1,
                Outcome {
                    by_me: Some(true),
                    phase: Phase::Sending,
                },
            ),
        );

        let order2 = pending_order(&pending, &outcomes);
        assert_eq!(order2, vec!["p-2", "p-3"]);

        let next2 = next_pending_after(&order2, "p-3");
        assert_eq!(next2.as_deref(), Some("p-2"));

        let next3 = next_pending_after(&["p-2".to_string()], "p-2");
        assert_eq!(next3, None);
    }

    #[::core::prelude::v1::test]
    fn a_decision_needs_arming_the_same_reviewed_record_and_no_outcome() {
        let h = held("p-1", "file.write_text");
        let armed = Armed {
            id: "p-1".into(),
            permit: true,
            fingerprint: h.fingerprint.clone(),
            effect_line: armed_effect_line(&h, true, None),
            correction: None,
            requires_unbound: false,
            unbound_ack: false,
        };
        assert_eq!(
            may_send(Some(&armed), Some("p-1"), Some(&h), None),
            Ok(SendPlan {
                id: "p-1".into(),
                permit: true,
                unbound: false,
                correction: None,
            })
        );
        assert!(may_send(None, Some("p-1"), Some(&h), None).is_err());
        assert!(may_send(Some(&armed), Some("p-2"), Some(&h), None).is_err());
        assert!(may_send(Some(&armed), Some("p-1"), None, None).is_err());
        let mut changed = h.clone();
        changed.fingerprint.push(' ');
        assert!(may_send(Some(&armed), Some("p-1"), Some(&changed), None).is_err());
        for phase in [
            Phase::Sending,
            Phase::Waiting,
            Phase::Checking {
                reason: "x".into(),
                last: None,
                pending_seen: 0,
            },
            Phase::Recorded {
                status: "applied".into(),
                detail: String::new(),
            },
        ] {
            let o = Outcome {
                by_me: Some(true),
                phase,
            };
            assert!(
                may_send(Some(&armed), Some("p-1"), Some(&h), Some(&o)).is_err(),
                "{o:?}"
            );
        }
        let o = Outcome {
            by_me: Some(true),
            phase: Phase::NotDecided { reason: "x".into() },
        };
        assert!(may_send(Some(&armed), Some("p-1"), Some(&h), Some(&o)).is_ok());
    }

    #[::core::prelude::v1::test]
    fn replies_report_what_the_core_recorded() {
        let reply = json!({"decided": [{"id": "p-1", "status": "applied", "result": {"evidence": {"class": "observed by the runtime"}}}], "waiting": []});
        assert_eq!(
            after_reply("p-1", Ok(reply)),
            Phase::Recorded {
                status: "applied".into(),
                detail: "observed by the runtime".into()
            }
        );
        let stale =
            json!({"decided": [{"id": "p-1", "status": "stale", "result": {"error": "changed"}}]});
        assert_eq!(
            after_reply("p-1", Ok(stale)),
            Phase::Recorded {
                status: "stale".into(),
                detail: "changed".into()
            }
        );
        assert_eq!(
            after_reply("p-1", Ok(json!({"decided": [], "waiting": ["p-1"]}))),
            Phase::Waiting
        );
    }

    #[::core::prelude::v1::test]
    fn an_emended_denial_shows_its_correction() {
        let correction =
            json!({"step": "classify", "fields": {"category": "dining"}, "by": "owner", "at": 1});
        let reply = json!({"decided": [{"id": "p-1", "status": "denied", "result": null, "correction": correction}]});
        let want = Phase::Recorded {
            status: "denied".into(),
            detail: "corrected: classify.category=\"dining\"".into(),
        };
        assert_eq!(after_reply("p-1", Ok(reply)), want);
        let checking = Phase::Checking {
            reason: "r".into(),
            last: None,
            pending_seen: 0,
        };
        let record =
            json!({"id": "p-1", "status": "denied", "result": null, "correction": correction});
        assert_eq!(after_check(&checking, Ok(Some(record))), want);
        let plain = json!({"decided": [{"id": "p-1", "status": "denied", "result": null}]});
        assert_eq!(
            after_reply("p-1", Ok(plain)),
            Phase::Recorded {
                status: "denied".into(),
                detail: String::new()
            }
        );
    }

    #[::core::prelude::v1::test]
    fn failed_or_incomplete_replies_are_unknown_not_success_or_failure() {
        for reply in [
            Err("Resource temporarily unavailable (os error 11)".to_string()),
            Err("`p-1` is not a pending petition; nothing was decided".to_string()),
            Ok(json!({"decided": [], "waiting": []})),
            Ok(json!({"decided": [{"id": "p-2", "status": "applied"}]})),
            Ok(json!({"decided": [{"id": "p-1", "status": "executing"}]})),
            Ok(json!({"decided": [{"id": "p-1"}]})),
        ] {
            assert!(
                matches!(after_reply("p-1", reply.clone()), Phase::Checking { .. }),
                "{reply:?}"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn checking_settles_only_on_a_recorded_status() {
        let start = Phase::Checking {
            reason: "timed out".into(),
            last: None,
            pending_seen: 0,
        };
        let p = after_check(&start, Ok(Some(json!({"status": "executing"}))));
        assert!(matches!(p, Phase::Checking { .. }));
        assert!(matches!(
            after_check(&start, Err("offline".into())),
            Phase::Checking { .. }
        ));
        assert!(matches!(
            after_check(&start, Ok(None)),
            Phase::Checking { .. }
        ));
        for s in [
            "applied",
            "denied",
            "failed",
            "unverified",
            "stale",
            "expired",
            "unknown",
        ] {
            assert_eq!(
                after_check(&start, Ok(Some(json!({"status": s, "result": null})))),
                Phase::Recorded {
                    status: s.into(),
                    detail: String::new()
                }
            );
        }
        let once = after_check(&start, Ok(Some(json!({"status": "pending"}))));
        assert!(matches!(
            once,
            Phase::Checking {
                pending_seen: 1,
                ..
            }
        ));
        assert_eq!(
            after_check(&once, Ok(Some(json!({"status": "pending"})))),
            Phase::NotDecided {
                reason: "timed out".into()
            }
        );
        let mid = after_check(&once, Ok(Some(json!({"status": "executing"}))));
        assert!(matches!(
            after_check(&mid, Ok(Some(json!({"status": "pending"})))),
            Phase::Checking {
                pending_seen: 1,
                ..
            }
        ));
    }

    #[::core::prelude::v1::test]
    fn every_recorded_status_has_words_and_unknown_is_not_success() {
        for s in [
            "applied",
            "denied",
            "unverified",
            "failed",
            "stale",
            "expired",
            "unknown",
            "executing",
            "new-status",
        ] {
            assert!(!status_words(s).0.is_empty());
        }
        assert_eq!(status_words("unknown").1, RUBRIC);
        assert_ne!(status_words("unverified").1, GOOD);
    }

    #[::core::prelude::v1::test]
    fn keyboard_selection_stays_in_bounds() {
        let ids: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        assert_eq!(step_selection(&ids, None, 1).as_deref(), Some("a"));
        assert_eq!(step_selection(&ids, None, -1).as_deref(), Some("c"));
        assert_eq!(step_selection(&ids, Some("a"), -1).as_deref(), Some("a"));
        assert_eq!(step_selection(&ids, Some("b"), 1).as_deref(), Some("c"));
        assert_eq!(step_selection(&ids, Some("c"), 1).as_deref(), Some("c"));
        assert_eq!(step_selection(&ids, Some("gone"), 1).as_deref(), Some("a"));
        assert_eq!(step_selection(&[], Some("a"), 1), None);
    }

    #[::core::prelude::v1::test]
    fn long_and_hostile_text_is_shown_whole_and_escaped() {
        let text = format!(
            "first\n{}\n\u{202E}evil\u{202C} \u{1b}[2J\tok\n",
            "x".repeat(10_000)
        );
        let lines = value_lines(&json!(text));
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1].len(), 10_000, "long lines are not cut");
        assert_eq!(lines[2], "⟦U+202E⟧evil⟦U+202C⟧ ⟦U+001B⟧[2J\tok");
        assert_eq!(lines[3], "");
        assert_eq!(
            crate::sanitize::escape_multiline("⟦U+202E⟧"),
            "⟦U+27E6⟧U+202E⟧"
        );
        let scope = value_lines(&json!({"root": "/srv/out", "under": null}));
        assert!(scope.iter().any(|l| l.contains("\"root\": \"/srv/out\"")));
        assert!(scope.iter().any(|l| l.contains("\"under\": null")));
    }

    #[::core::prelude::v1::test]
    fn source_reads_come_only_from_the_record_and_say_when_text_is_absent() {
        let record = json!({"effects": [
            {"kind": "op", "data": {"step": "source", "operation": "file.read_text", "effect": "read",
                "arguments": {"root": "/srv/intake/", "path": "case.txt"}, "evidence": {"observed": null}}},
            {"kind": "op", "data": {"step": "peek", "operation": "file.read_text", "effect": "read",
                "arguments": {"root": "/srv", "path": "b.txt"}, "output": {"text": "line 1\nline 2"}}},
            {"kind": "op", "data": {"step": "write_out", "operation": "file.write_text", "effect": "write",
                "arguments": {"root": "/srv/out", "path": "case.txt", "text": "x"}}},
            {"kind": "held", "data": {"step": "write_out"}},
        ]});
        let reads = source_reads(&record);
        assert_eq!(reads.len(), 2, "writes and held events are not sources");
        assert_eq!(reads[0].location, "/srv/intake/case.txt");
        assert_eq!(
            reads[0].captured, None,
            "a path without captured text stays without text"
        );
        assert_eq!(reads[1].captured.as_deref(), Some("line 1\nline 2"));
        assert!(source_reads(&json!({})).is_empty());
        let other = source_reads(
            &json!({"effects": [{"kind": "op", "data": {"effect": "read", "arguments": {"url": "https://x"}}}]}),
        );
        assert_eq!(other[0].location, r#"{"url":"https://x"}"#);
    }

    #[::core::prelude::v1::test]
    fn reasons_are_extracted_and_quarantined() {
        assert_eq!(
            reason_raw(&json!({"reason": "missing authority for file.write_text"})).as_deref(),
            Some("missing authority for file.write_text")
        );
        assert_eq!(reason_raw(&Value::Null), None);
        assert!(
            reason_raw(&json!({"policy": "x", "step": "y"}))
                .unwrap()
                .contains("policy")
        );
    }

    #[::core::prelude::v1::test]
    fn confirmation_names_the_consequence_of_the_selected_petition() {
        assert_eq!(
            decision_verbs("authority.grant").0,
            "Grant permission until revoked"
        );
        assert_eq!(decision_verbs("file.write_text").0, "Approve this write");
        assert_eq!(decision_verbs("pact.accept").0, "Accept delivery");
        let mut request = held("p-1", "file.write_text");
        request.arguments = json!({"root": "/out", "path": "redacted.txt"});
        assert_eq!(review_target(&request), "/out/redacted.txt");
    }

    /// Driven through `key()` dispatch:
    /// - Reuses window on duplicate open.
    /// - No single keypress (`p`, `d`, `enter`) permits anything.
    /// - Moving selection (`j`) clears arming.
    /// - Refresh with only reordered `selection` preserves arming; refresh with
    ///   a changed petition clears arming.
    /// - Unbound write via `key("p")` -> `key("enter")` refused -> `key("u")` ->
    ///   `key("enter")` sends and advances to next pending.
    /// - Routine bound write via `key("p")` -> `key("enter")` sends and
    ///   advances to next pending.
    #[::core::prelude::v1::test]
    fn key_dispatch_two_step_arming_selection_move_and_refresh_invariants() {
        gpui_platform::headless().run(|cx| {
            gpui_component::init(cx);
            let sock = PathBuf::from("/nonexistent/summonr-review-test.sock");
            open(sock.clone(), None, cx).unwrap();
            open(sock.clone(), None, cx).unwrap();
            assert_eq!(cx.windows().len(), 1, "opening again reuses the window");
            open(sock, Some("s-1".into()), cx).unwrap();
            assert_eq!(cx.windows().len(), 2);
            let handle = cx.try_global::<OpenReviews>().unwrap().0[&None];
            handle
                .update(cx, |root, w, cx| {
                    let review = root.view().clone().downcast::<Review>().unwrap();
                    review.update(cx, |v, cx| {
                        // Empty list: p and enter send nothing.
                        v.key(&key_event("p"), w, cx);
                        assert!(v.armed.is_none());
                        v.key(&key_event("enter"), w, cx);
                        assert!(v.outcomes.is_empty());

                        // Load an unbound petition (Attention) + two routine writes.
                        let u1 = held_unbound("p-unbound");
                        let r1_raw = json!({
                            "id": "p-r1",
                            "summon": "s-1",
                            "ritual": "sort-tx",
                            "step": "write_cat",
                            "operation": "file.write_text",
                            "effect": "write",
                            "arguments": {"root": "/ledger/2026-12", "path": "tx-1.cat", "text": "dining"},
                            "selection": ["s-b", "s-a"],
                            "digest": "sha256:4a91000000000000e02c",
                            "unbound": false,
                            "requires_unbound": false,
                        });
                        let r1 = parse_pending(&json!([r1_raw.clone()])).unwrap().remove(0);
                        let r2 = held_bound("p-r2", "sort-tx", "tx-2.cat", "groceries");
                        v.listed(Ok(vec![r1.clone(), u1.clone(), r2.clone()]), cx);

                        // Attention item p-unbound is selected first.
                        assert_eq!(v.selected.as_deref(), Some("p-unbound"));

                        // Pressing `p` arms only; nothing sent.
                        assert!(v.key(&key_event("p"), w, cx));
                        assert!(v.armed.is_some());
                        assert!(v.outcomes.is_empty());

                        // Pressing `enter` without `u` ack is refused.
                        assert!(v.key(&key_event("enter"), w, cx));
                        assert!(v.outcomes.is_empty(), "unbound confirm without u must fail");
                        assert!(v.armed.is_some(), "keeps armed so u can be pressed");

                        // Pressing `j` moves selection and clears arming!
                        assert!(v.key(&key_event("j"), w, cx));
                        assert_eq!(v.selected.as_deref(), Some("p-r1"));
                        assert!(v.armed.is_none(), "moving selection must clear arming");

                        // Arm p-r1 via `p`.
                        assert!(v.key(&key_event("p"), w, cx));
                        assert!(v.armed.is_some());
                        assert!(v.outcomes.is_empty(), "routine p must arm, never send");

                        // Refresh with reordered `selection` HashSet preserves arming.
                        let mut r1_reordered = r1_raw.clone();
                        r1_reordered["selection"] = json!(["s-a", "s-b"]);
                        let r1_same = parse_pending(&json!([r1_reordered])).unwrap().remove(0);
                        v.listed(Ok(vec![r1_same, u1.clone(), r2.clone()]), cx);
                        assert!(
                            v.armed.is_some(),
                            "reordered selection must not clear arming"
                        );

                        // Refresh where the petition actually changed clears arming!
                        let mut r1_mutated = r1_raw;
                        r1_mutated["arguments"]["text"] = json!("tampered");
                        let r1_changed = parse_pending(&json!([r1_mutated])).unwrap().remove(0);
                        v.listed(Ok(vec![r1_changed, u1.clone(), r2.clone()]), cx);
                        assert!(
                            v.armed.is_none(),
                            "changed petition on refresh must clear arming"
                        );

                        // Re-arm p-r1 and confirm with Enter -> sends & advances to p-r2.
                        assert!(v.key(&key_event("p"), w, cx));
                        assert!(v.key(&key_event("enter"), w, cx));
                        assert!(v.outcomes.contains_key("p-r1"));
                        assert_eq!(
                            v.selected.as_deref(),
                            Some("p-r2"),
                            "cursor must advance to next pending petition"
                        );
                        assert!(v.armed.is_none());

                        // Jump to top of Attention (`g`), arm p-unbound (`p`),
                        // acknowledge (`u`), confirm (`enter`) -> sends & advances to p-r2.
                        assert!(v.key(&key_event("g"), w, cx));
                        assert_eq!(v.selected.as_deref(), Some("p-unbound"));
                        assert!(v.key(&key_event("p"), w, cx));
                        assert!(v.key(&key_event("u"), w, cx));
                        assert!(v.key(&key_event("enter"), w, cx));
                        assert!(v.outcomes.contains_key("p-unbound"));
                        assert_eq!(v.selected.as_deref(), Some("p-r2"));
                    });
                })
                .unwrap();
            cx.spawn(async |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
                cx.update(|cx| cx.quit())
            })
            .detach();
        });
    }

    /// With `track_scroll` placed directly on `rail` and `attention_block`,
    /// `review-list` tracks every header and row as a direct child (so
    /// `bounds_for_item` resolves each row and `max_offset` overflows the
    /// viewport) and `review-attention` tracks Attention rows as direct
    /// children.
    #[::core::prelude::v1::test]
    fn list_scroll_tracks_direct_children_and_follows_cursor() {
        gpui_platform::headless().run(|cx| {
            gpui_component::init(cx);
            let sock = PathBuf::from("/nonexistent/summonr-scroll-test.sock");
            let mut items: Vec<Held> = (0..60)
                .map(|i| {
                    held_bound(
                        &format!("p-{i:02}"),
                        "sort-tx",
                        &format!("tx-{i:02}.cat"),
                        "dining",
                    )
                })
                .collect();
            items.push(held_unbound("p-attn-1"));
            items.push(held_unbound("p-attn-2"));
            let handle = cx
                .open_window(options(1260., 780., cx), |w, cx| {
                    let review = cx.new(|cx| {
                        let mut r = Review::new(sock, None, w, cx);
                        r.listed(Ok(items), cx);
                        r
                    });
                    cx.new(|cx| Root::new(review, w, cx))
                })
                .unwrap();
            handle
                .update(cx, |root, w, cx| {
                    let review = root.view().clone().downcast::<Review>().unwrap();
                    review.update(cx, |v, cx| {
                        // Direct children of `review-attention`: 1 header + 2 rows = 3.
                        assert_eq!(
                            v.attention_scroll.children_count(),
                            3,
                            "review-attention must track its header and rows as direct children"
                        );
                        assert!(v.attention_scroll.bounds_for_item(2).is_some());

                        // Direct children of `review-list`: 1 Waiting header +
                        // 1 group header + 60 petition rows = 62.
                        assert_eq!(
                            v.list_scroll.children_count(),
                            62,
                            "review-list must track headers and rows as direct children"
                        );
                        assert!(
                            v.list_scroll.bounds_for_item(61).is_some(),
                            "last routine row must be a direct child of review-list"
                        );
                        assert!(
                            v.list_scroll.max_offset().y > px(0.),
                            "60 rows must overflow review-list so scroll_to_item can scroll"
                        );

                        assert!(v.key(&key_event("end"), w, cx));
                        assert_eq!(v.selected.as_deref(), Some("p-59"));
                    });
                })
                .unwrap();
            cx.spawn(async |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
                cx.update(|cx| cx.quit())
            })
            .detach();
        });
    }
}
