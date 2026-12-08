//! Pending-action review: one window that lists the core's held petitions
//! (writes held for approval, missing-authority requests, and gate or
//! contract decisions), shows exactly what each would do and where it came
//! from, and sends a permit or deny for one explicitly chosen petition.
//!
//! Nothing here decides anything. A decision needs a selection, an arming
//! step and a confirmation, and is sent for that one ID only, never `all`.
//! The window reports the status the core recorded. A reply that fails, times
//! out or does not mention the petition is treated as unknown: the window
//! re-reads the petition's recorded status instead of assuming either
//! outcome.
use super::{APRICOT, DIM, INK, ROW, RULE, VIOLET, client, options, page, type_line};
use chrono::{Local, TimeZone};
use gpui::{prelude::*, *};
use gpui_component::Root;
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, time::Duration};

const POLL: Duration = Duration::from_secs(2);
const GOOD: u32 = 0xb9d799;
const BAD: u32 = 0xf49686;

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
        .open_window(options(1000., 700., cx), |w, cx| {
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

/// What permitting a petition would do. Shown first, in words.
#[derive(Clone, Copy, Debug, PartialEq)]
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

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Kind::Authority => "STANDING AUTHORITY REQUEST · ongoing permission",
            Kind::Write => "HELD ACTION · one-time operation",
            Kind::Relay => "RELAYED DECISION · workflow or pact",
        }
    }
    fn meaning(self) -> &'static str {
        match self {
            Kind::Authority => {
                "This ritual can use the tool within the scope below until the grant is revoked. Granting permission performs no tool call."
            }
            Kind::Write => {
                "Your decision covers one recorded call. Before acting, the core checks it against both the original and current grants."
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

fn review_target(held: &Held) -> String {
    let args = &held.arguments;
    match held.operation.as_str() {
        "authority.grant" => format!(
            "{}.{}",
            escape(args["reagent"].as_str().unwrap_or("unknown")),
            escape(args["action"].as_str().unwrap_or("unknown"))
        ),
        "file.write_text" => match (args["root"].as_str(), args["path"].as_str()) {
            (Some(root), Some(path)) => {
                format!("{}/{}", escape(root.trim_end_matches('/')), escape(path))
            }
            _ => escape(&held.operation),
        },
        _ => escape(&held.operation),
    }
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
    created: Option<i64>,
    /// The whole record as listed. A decision is sent only if the record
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
                created: p["created"].as_i64(),
                fingerprint: p.to_string(),
            })
        })
        .collect()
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
        "failed" => ("Failed: the core reports an error", BAD),
        "stale" => (
            "Refused: the target changed after it was held; nothing was done",
            APRICOT,
        ),
        "expired" => ("Expired before a decision; nothing was done", DIM),
        "unknown" => (
            "Indeterminate: the core cannot tell whether it was performed",
            BAD,
        ),
        "executing" => ("The core is performing it now", APRICOT),
        _ => ("Recorded with a status this window does not know", APRICOT),
    }
}

/// A decision armed for confirmation: the ID and the record reviewed.
#[derive(Clone, Debug, PartialEq)]
struct Armed {
    id: String,
    permit: bool,
    fingerprint: String,
}

/// Whether the armed decision may be sent now. Every condition is checked
/// at the moment of confirmation, never remembered from earlier.
fn may_send(
    armed: Option<&Armed>,
    selected: Option<&str>,
    current: Option<&Held>,
    outcome: Option<&Outcome>,
) -> Result<(String, bool), &'static str> {
    let armed = armed.ok_or("Choose Permit or Deny first")?;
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
    Ok((armed.id.clone(), armed.permit))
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

/// Agent-supplied text made safe to read: control characters other than
/// newline and tab, and Unicode bidi formatting, are shown as `⟦U+XXXX⟧`
/// (and `⟦` itself, so a value cannot fake one). Display only.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = matches!(c,
            '\u{0}'..='\u{8}' | '\u{B}'..='\u{1F}' | '\u{7F}'..='\u{9F}'
            | '\u{61C}' | '\u{200E}' | '\u{200F}'
            | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '⟦');
        if hidden {
            out.push_str(&format!("⟦U+{:04X}⟧", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// A value as lines for reading: a string exactly as held (line by line), any
/// other value as indented JSON. Every line escaped.
fn value_lines(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => s.split('\n').map(escape).collect(),
        other => serde_json::to_string_pretty(other)
            .unwrap_or_default()
            .lines()
            .map(escape)
            .collect(),
    }
}

fn when(ms: Option<i64>) -> String {
    ms.and_then(|t| Local.timestamp_millis_opt(t).single())
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "not recorded".into())
}

fn reason_text(because: &Value) -> String {
    match because {
        Value::Null => "none given".into(),
        Value::String(s) => escape(s),
        Value::Object(m) if m.len() == 1 && m.contains_key("reason") => {
            escape(m["reason"].as_str().unwrap_or(&m["reason"].to_string()))
        }
        other => escape(&other.to_string()),
    }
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
    notice: String,
    /// Decisions made here, and petitions that left the list on their own,
    /// with the record as last listed so they stay readable.
    outcomes: HashMap<String, (Held, Outcome)>,
    order: Vec<String>,
    /// Reads recorded by each run, fetched once per run when a held action
    /// from it is selected.
    sources: HashMap<String, Sources>,
    focus: FocusHandle,
    list_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
}

impl Review {
    fn new(socket: PathBuf, run: Option<String>, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(w, cx);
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
            notice: String::new(),
            outcomes: HashMap::new(),
            order: Vec::new(),
            sources: HashMap::new(),
            focus,
            list_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
        }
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
            self.notice = format!("{} changed or left the list; nothing was sent", armed.id);
        }
        self.pending = fresh;
        self.loaded = true;
        if self.selected.is_none() {
            self.selected = self.ids().first().cloned();
            self.want_sources(cx);
        }
        cx.notify();
    }

    /// Pending first, then those decided or observed here, newest last.
    fn ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .pending
            .iter()
            .filter(|h| !self.outcomes.get(&h.id).is_some_and(|(_, o)| !o.open()))
            .map(|h| h.id.clone())
            .collect();
        let decided: Vec<String> = self
            .order
            .iter()
            .filter(|id| !ids.contains(id))
            .cloned()
            .collect();
        ids.extend(decided);
        ids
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
            self.notice.clear();
            self.detail_scroll.set_offset(point(px(0.), px(0.)));
            if let Some(ix) = self
                .selected
                .as_ref()
                .and_then(|s| self.ids().iter().position(|i| i == s))
            {
                self.list_scroll.scroll_to_item(ix);
            }
            self.want_sources(cx);
            cx.notify();
        }
    }

    fn arm(&mut self, permit: bool, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let outcome = self.outcomes.get(&id).map(|(_, o)| o);
        match self.pending.iter().find(|h| h.id == id) {
            Some(held) if outcome.is_none_or(Outcome::open) => {
                self.armed = Some(Armed {
                    id,
                    permit,
                    fingerprint: held.fingerprint.clone(),
                });
                self.notice.clear();
            }
            _ => self.notice = "This petition cannot be decided from here now".into(),
        }
        cx.notify();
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
        self.armed = None;
        let (id, permit) = match check {
            Ok(x) => x,
            Err(why) => {
                self.notice = why.into();
                cx.notify();
                return;
            }
        };
        let held = self
            .pending
            .iter()
            .find(|h| h.id == id)
            .cloned()
            .expect("checked above");
        // Recorded before anything is sent: a second confirm finds it.
        self.track(held, Some(permit), Phase::Sending, cx);
        self.notice.clear();
        let socket = self.socket.clone();
        cx.spawn(async move |this, cx| {
            let key = id.clone();
            let reply = cx
                .background_executor()
                .spawn(async move {
                    client::request(
                        &socket,
                        "petition_decide",
                        json!({"permit": permit, "ids": [key]}),
                    )
                })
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

    fn key(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let k = &e.keystroke;
        if k.modifiers != Modifiers::default() {
            return false;
        }
        match k.key.as_str() {
            "down" | "j" => {
                let next = step_selection(&self.ids(), self.selected.as_deref(), 1);
                self.select(next, cx)
            }
            "up" | "k" => {
                let next = step_selection(&self.ids(), self.selected.as_deref(), -1);
                self.select(next, cx)
            }
            "home" => self.select(self.ids().first().cloned(), cx),
            "end" => self.select(self.ids().last().cloned(), cx),
            "pagedown" | "space" => self.scroll_detail(-320.),
            "pageup" => self.scroll_detail(320.),
            "p" => self.arm(true, cx),
            "d" => self.arm(false, cx),
            "enter" if self.armed.is_some() => self.confirm(cx),
            "escape" if self.armed.is_some() => {
                self.armed = None;
                self.notice = "Cancelled; nothing was sent".into();
            }
            _ => return false,
        }
        cx.notify();
        true
    }
}

fn button(label: impl Into<SharedString>, color: u32, id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .border_1()
        .border_color(rgb(color))
        .cursor_pointer()
        .hover(|e| e.bg(rgb(RULE)))
        .child(type_line(label, 13., color))
}

fn field(label: &str, value: impl Into<SharedString>, color: u32) -> Div {
    div()
        .flex()
        .gap_3()
        .child(
            type_line(label.to_string(), 12., DIM)
                .w(px(120.))
                .flex_shrink_0(),
        )
        .child(type_line(value, 13., color).flex_1().min_w_0())
}

/// A block of lines, each wrapped, kept apart so newlines survive.
fn block(lines: Vec<String>, color: u32) -> Div {
    let mut b = div().flex().flex_col().px_2().py_1().bg(rgb(ROW)).min_w_0();
    for line in lines {
        b = b.child(
            type_line(
                if line.is_empty() {
                    " ".to_string()
                } else {
                    line
                },
                13.,
                color,
            )
            .whitespace_normal(),
        );
    }
    b
}

impl Review {
    fn detail(&self, held: &Held, cx: &mut Context<Self>) -> Div {
        let kind = kind_of(&held.operation);
        let outcome = self.outcomes.get(&held.id).map(|(_, o)| o.clone());
        let accent = if kind == Kind::Authority {
            VIOLET
        } else {
            APRICOT
        };
        let mut summary_card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(ROW))
            .border_l_2()
            .border_color(rgb(accent))
            .child(type_line(kind.title(), 11.5, accent))
            .child(type_line(review_target(held), 19., INK).whitespace_normal())
            .child(type_line(kind.meaning(), 14., INK).whitespace_normal())
            .child(field(
                if kind == Kind::Relay && held.operation.starts_with("pact.") {
                    "Pact"
                } else {
                    "Ritual"
                },
                if held.ritual.is_empty() {
                    "not stated".into()
                } else {
                    escape(&held.ritual)
                },
                INK,
            ));
        if let Some(Sources::Ready {
            caller: Some(caller),
            ..
        }) = self.sources.get(&held.summon)
            && kind == Kind::Write
        {
            summary_card = summary_card.child(field("Run caller", escape(caller), INK));
        }
        let mut d = div()
            .flex()
            .flex_col()
            .gap_2()
            .min_w_0()
            .child(summary_card);

        if held.operation == "file.write_text"
            && let Some(text) = held.arguments.get("text")
        {
            let header = match text.as_str() {
                Some(s) => format!(
                    "PROPOSED FILE CONTENTS · {} lines, {} bytes",
                    s.split('\n').count(),
                    s.len()
                ),
                None => "PROPOSED FILE CONTENTS".into(),
            };
            d = d
                .child(type_line(header, 12., VIOLET).mt_2())
                .child(
                    type_line("The proposed write contains this text.", 12., DIM)
                        .whitespace_normal(),
                )
                .child(block(value_lines(text), INK));
        }

        if kind == Kind::Authority {
            let a = &held.arguments;
            d = d
                .child(
                    type_line(
                        "Requested scope · {} means unrestricted for that scope",
                        13.,
                        VIOLET,
                    )
                    .mt_2(),
                )
                .child(type_line(
                    "Resource scope (on), exactly as requested",
                    12.,
                    DIM,
                ))
                .child(block(value_lines(&a["on"]), INK))
                .child(type_line(
                    "Destination scope (into), exactly as requested",
                    12.,
                    DIM,
                ))
                .child(block(value_lines(&a["into"]), INK));
        }

        if kind == Kind::Write {
            d = d.child(type_line("WHAT THE RUN READ · from its record", 12., VIOLET).mt_2());
            d = match (held.summon.as_str(), self.sources.get(&held.summon)) {
                ("", _) => d.child(type_line(
                    "Filed outside a run: there is no run record to show.",
                    12.,
                    DIM,
                )),
                (_, None | Some(Sources::Loading)) => {
                    d.child(type_line("Reading the run record…", 12., DIM))
                }
                (_, Some(Sources::Failed(e))) => d.child(
                    type_line(
                        format!(
                            "Cannot read the run record: {}. No file is read in its place.",
                            escape(e)
                        ),
                        12.,
                        APRICOT,
                    )
                    .whitespace_normal(),
                ),
                (_, Some(Sources::Ready { reads, .. })) if reads.is_empty() => d.child(type_line(
                    "The run record shows no reads before this action.",
                    12.,
                    DIM,
                )),
                (_, Some(Sources::Ready { reads, .. })) => {
                    for r in reads {
                        d = d.child(field(
                            "Read",
                            format!(
                                "{} · step {} · {}",
                                escape(&r.location),
                                escape(&r.step),
                                escape(&r.operation)
                            ),
                            INK,
                        ));
                        d = match &r.captured {
                            Some(text) => d
                                .child(type_line(
                                    format!("Text captured by the run at read time ({} lines). Not reread; the file may differ now.", text.split('\n').count()),
                                    12.,
                                    DIM,
                                ))
                                .child(block(value_lines(&json!(text)), INK)),
                            None => d.child(
                                type_line(
                                    "Content not available: the run record holds this read's path, not its text, and this window does not reread files.",
                                    12.,
                                    DIM,
                                )
                                .whitespace_normal(),
                            ),
                        };
                    }
                    d
                }
            };
        }

        d = d
            .child(type_line("REQUEST DETAILS · recorded metadata", 12., VIOLET).mt_2())
            .child(field("Petition", held.id.clone(), INK))
            .child(field("Operation", escape(&held.operation), INK))
            .child(field("Effect", escape(&held.effect), INK))
            .child(field(
                "Run",
                if held.summon.is_empty() {
                    "none (filed outside a run)".into()
                } else {
                    escape(&held.summon)
                },
                INK,
            ))
            .child(field(
                "Step",
                if held.step.is_empty() {
                    "none".into()
                } else {
                    escape(&held.step)
                },
                INK,
            ))
            .child(field("Filed", when(held.created), INK))
            .child(field("Reason", reason_text(&held.because), INK));

        if kind == Kind::Write || held.digest.is_some() {
            d = d.child(match &held.digest {
                Some(digest) => field(
                    "Target digest",
                    format!(
                        "{} (compared against target when permitted)",
                        escape(digest)
                    ),
                    DIM,
                ),
                None => field("Target digest", "none recorded", APRICOT),
            });
        }

        let remaining_args: Vec<(&String, &Value)> = match held.arguments.as_object() {
            Some(args) => args
                .iter()
                .filter(|(k, v)| {
                    if held.operation == "file.write_text" && k.as_str() == "text" && v.is_string()
                    {
                        return false;
                    }
                    if kind == Kind::Authority
                        && matches!(k.as_str(), "reagent" | "action" | "on" | "into")
                    {
                        return false;
                    }
                    true
                })
                .collect(),
            None => Vec::new(),
        };
        if !remaining_args.is_empty() || !held.arguments.is_object() {
            d = d
                .child(type_line("ARGUMENTS · exactly as held", 12., VIOLET).mt_2())
                .child(
                    type_line(
                        "These are the values that will be sent. Any content shown is the proposed content, not the target's current contents, which this window does not read.",
                        12.,
                        DIM,
                    )
                    .whitespace_normal(),
                );
            if held.arguments.is_object() {
                for (k, v) in remaining_args {
                    let size = match v {
                        Value::String(s) => format!(
                            "{} · {} lines, {} bytes",
                            escape(k),
                            s.split('\n').count(),
                            s.len()
                        ),
                        _ => escape(k),
                    };
                    d = d
                        .child(type_line(size, 12., DIM))
                        .child(block(value_lines(v), INK));
                }
            } else {
                d = d.child(block(value_lines(&held.arguments), INK));
            }
        }
        if !held.verify.is_null() {
            d = d
                .child(type_line("AFTER IT IS PERFORMED, THE CORE CHECKS", 12., VIOLET).mt_2())
                .child(block(value_lines(&held.verify), INK));
        }
        if !held.authority.is_null() {
            d = d
                .child(type_line("GRANTS THE RUN HELD WHEN THIS WAS FILED", 12., VIOLET).mt_2())
                .child(block(value_lines(&held.authority), DIM));
        }
        if let Some(o) = outcome {
            d = d
                .child(type_line("DECISION", 12., VIOLET).mt_2())
                .child(outcome_view(&o));
        }
        let _ = cx;
        d
    }

    fn actions(&self, cx: &mut Context<Self>) -> Div {
        let mut bar = div().flex().flex_col().gap_2();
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
        match self.armed.clone() {
            Some(a) if a.id == id => {
                let (verb, color) = if a.permit {
                    (approve, GOOD)
                } else {
                    (deny, BAD)
                };
                let label = format!("Confirm: {verb}  ⏎");
                bar = bar
                    .child(
                        type_line(
                            format!(
                                "{} · {} · {}",
                                escape(&held.ritual),
                                review_target(held),
                                id
                            ),
                            12.,
                            DIM,
                        )
                        .whitespace_normal(),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(
                                button(label, color, "review-confirm")
                                    .on_click(cx.listener(|v, _, _, cx| v.confirm(cx))),
                            )
                            .child(button("Cancel  esc", DIM, "review-cancel").on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.armed = None;
                                    v.notice = "Cancelled; nothing was sent".into();
                                    cx.notify();
                                }),
                            )),
                    );
            }
            _ => {
                bar = bar.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(
                            button(format!("{approve}…  P"), GOOD, "review-permit")
                                .on_click(cx.listener(|v, _, _, cx| v.arm(true, cx))),
                        )
                        .child(
                            button(format!("{deny}…  D"), BAD, "review-deny")
                                .on_click(cx.listener(|v, _, _, cx| v.arm(false, cx))),
                        ),
                );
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
    let (line, color) = match &o.phase {
        Phase::Sending => ("Sent to the core; waiting for its reply.".to_string(), APRICOT),
        Phase::Checking { reason, last, .. } => (
            format!(
                "Outcome not yet known. {} Reading the recorded status{}.",
                escape(reason),
                last.as_ref().map(|s| format!(" (last read: {s})")).unwrap_or_default()
            ),
            APRICOT,
        ),
        Phase::Waiting => ("Your permit is recorded. The pact's other party must also permit before anything is done.".into(), APRICOT),
        Phase::Recorded { status, detail } => {
            let (words, color) = status_words(status);
            let extra = if detail.is_empty() { String::new() } else { format!(" · {}", escape(detail)) };
            (format!("{words} [{status}]{extra}"), color)
        }
        Phase::NotDecided { reason } => (
            format!("Nothing was decided: it is still pending. ({}) You may decide it again.", escape(reason)),
            APRICOT,
        ),
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(type_line(who, 12., DIM))
        .child(type_line(line, 14., color).whitespace_normal())
}

impl Render for Review {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scope = match &self.run {
            Some(run) => format!("for run {}", escape(run)),
            None => "all runs and rituals".into(),
        };
        w.set_window_title(&format!("Summonr · Review {scope}"));
        let ids = self.ids();
        let mut list = div().flex().flex_col().gap_1();
        for id in &ids {
            let Some(held) = self.record(id) else {
                continue;
            };
            let state = match self.outcomes.get(id).map(|(_, o)| &o.phase) {
                None | Some(Phase::NotDecided { .. }) => "pending".to_string(),
                Some(Phase::Sending) => "sending".into(),
                Some(Phase::Checking { .. }) => "outcome unknown".into(),
                Some(Phase::Waiting) => "waiting for other party".into(),
                Some(Phase::Recorded { status, .. }) => status.clone(),
            };
            let chosen = self.selected.as_deref() == Some(id.as_str());
            let key = id.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("review-row-{id}")))
                    .flex()
                    .flex_col()
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .when(chosen, |e| e.bg(rgb(RULE)))
                    .hover(|e| e.bg(rgb(ROW)))
                    .child(type_line(
                        format!(
                            "{}  {}  · {state}",
                            held.id,
                            kind_of(&held.operation).title()
                        ),
                        12.,
                        if chosen { APRICOT } else { INK },
                    ))
                    .child(
                        type_line(
                            format!("{} · {}", escape(&held.ritual), review_target(held)),
                            12.,
                            DIM,
                        )
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis(),
                    )
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.focus.focus(w, cx);
                        v.select(Some(key.clone()), cx)
                    })),
            );
        }
        let detail = match self.selected.as_ref().and_then(|s| self.record(s)).cloned() {
            Some(held) => self.detail(&held, cx),
            None => div().child(type_line(
                if !self.loaded {
                    "Reading pending petitions…"
                } else if ids.is_empty() {
                    "Nothing is held. No petition awaits a decision."
                } else {
                    "Select a petition."
                },
                13.,
                DIM,
            )),
        };
        let actions = self.actions(cx);
        let pending_count = self.pending.len();
        page(cx)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, _, cx| {
                if v.key(e, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(type_line(format!("Review  /  {scope}"), 20., INK))
            .child(type_line(
                format!("{pending_count} pending · ↑↓ or j k select · PgUp PgDn scroll · p arm permit · d arm deny · ⏎ confirm · esc cancel"),
                12.,
                DIM,
            ))
            .when(!self.error.is_empty(), |e| {
                e.child(type_line(format!("Cannot read the pending list: {}", self.error), 13., BAD))
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .child(
                        div()
                            .id("review-list")
                            .w(px(300.))
                            .flex_shrink_0()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.list_scroll)
                            .child(list),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .gap_2()
                            .child(
                                div()
                                    .id("review-detail")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.detail_scroll)
                                    .child(detail),
                            )
                            .when(!self.notice.is_empty(), |e| e.child(type_line(self.notice.clone(), 13., APRICOT)))
                            .child(actions),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(id: &str, op: &str) -> Held {
        let raw = json!({"id": id, "operation": op, "arguments": {"path": "a.txt"}});
        parse_pending(&json!([raw])).unwrap().remove(0)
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
    fn pending_list_is_read_exactly_and_never_guessed() {
        let list = parse_pending(&json!([{
            "id": "p-1", "summon": "s-1", "ritual": "r", "step": "write_out",
            "operation": "file.write_text", "effect": "write",
            "arguments": {"root": "/srv", "path": "x", "text": "a\nb"},
            "because": {"reason": "hold"}, "digest": "abc", "created": 5,
        }]))
        .unwrap();
        assert_eq!(list[0].id, "p-1");
        assert_eq!(list[0].arguments["text"], "a\nb");
        assert_eq!(list[0].digest.as_deref(), Some("abc"));
        assert!(parse_pending(&json!({"not": "a list"})).is_err());
        assert!(
            parse_pending(&json!([{"operation": "x"}])).is_err(),
            "a petition without an ID is refused"
        );
        assert!(parse_pending(&json!([{"id": ""}])).is_err());
    }

    #[::core::prelude::v1::test]
    fn a_decision_needs_arming_the_same_reviewed_record_and_no_outcome() {
        let h = held("p-1", "file.write_text");
        let armed = Armed {
            id: "p-1".into(),
            permit: true,
            fingerprint: h.fingerprint.clone(),
        };
        assert_eq!(
            may_send(Some(&armed), Some("p-1"), Some(&h), None),
            Ok(("p-1".into(), true))
        );
        // Not armed: nothing is implied.
        assert!(may_send(None, Some("p-1"), Some(&h), None).is_err());
        // Selection moved.
        assert!(may_send(Some(&armed), Some("p-2"), Some(&h), None).is_err());
        // No longer pending.
        assert!(may_send(Some(&armed), Some("p-1"), None, None).is_err());
        // The record changed after it was reviewed.
        let mut changed = h.clone();
        changed.fingerprint.push(' ');
        assert!(may_send(Some(&armed), Some("p-1"), Some(&changed), None).is_err());
        // Already sent, being checked or recorded: a second click sends nothing.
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
        // Confirmed still pending after a failure: it may be decided again.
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
        let correction = json!({"step": "classify", "fields": {"category": "dining"}, "by": "owner", "at": 1});
        let reply = json!({"decided": [{"id": "p-1", "status": "denied", "result": null, "correction": correction}]});
        let want = Phase::Recorded {
            status: "denied".into(),
            detail: "corrected: classify.category=\"dining\"".into(),
        };
        assert_eq!(after_reply("p-1", Ok(reply)), want);
        let checking = Phase::Checking { reason: "r".into(), last: None, pending_seen: 0 };
        let record = json!({"id": "p-1", "status": "denied", "result": null, "correction": correction});
        assert_eq!(after_check(&checking, Ok(Some(record))), want);
        let plain = json!({"decided": [{"id": "p-1", "status": "denied", "result": null}]});
        assert_eq!(
            after_reply("p-1", Ok(plain)),
            Phase::Recorded { status: "denied".into(), detail: String::new() }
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
        // Executing or unreadable: keep checking.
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
        // Terminal statuses, including indeterminate `unknown`, are shown as recorded.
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
        // Pending must be seen twice, a poll apart, before it counts as undecided.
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
        // An executing read in between restarts the count.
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
        assert_eq!(status_words("unknown").1, BAD);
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
        assert_eq!(escape("⟦U+202E⟧"), "⟦U+27E6⟧U+202E⟧");
        // Scopes are shown as exact JSON, keys and values intact.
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
        // A read named some other way is shown as its exact arguments.
        let other = source_reads(
            &json!({"effects": [{"kind": "op", "data": {"effect": "read", "arguments": {"url": "https://x"}}}]}),
        );
        assert_eq!(other[0].location, r#"{"url":"https://x"}"#);
    }

    #[::core::prelude::v1::test]
    fn reasons_are_shown_whole() {
        assert_eq!(
            reason_text(&json!({"reason": "missing authority for file.write_text"})),
            "missing authority for file.write_text"
        );
        assert_eq!(reason_text(&Value::Null), "none given");
        assert!(reason_text(&json!({"policy": "x", "step": "y"})).contains("policy"));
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

    #[::core::prelude::v1::test]
    fn opening_twice_reuses_the_window_and_an_offline_core_decides_nothing() {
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
                .update(cx, |root, _, cx| {
                    let review = root.view().clone().downcast::<Review>().unwrap();
                    review.update(cx, |v, cx| {
                        // Nothing listed: arming and confirming send nothing.
                        v.arm(true, cx);
                        assert!(v.armed.is_none());
                        v.confirm(cx);
                        assert!(v.outcomes.is_empty());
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
