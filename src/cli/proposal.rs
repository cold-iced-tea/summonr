//! Owner review and submission of proposed rituals: `offering` (plain `proposal`)
//! `submit FILE [--revises VERSION]`, `list`, `show ID`, `accept ID [--confirm]`,
//! `reject ID`. The CLI only asks the core; the core decides. Accepting or
//! rejecting belongs to the owner, so nothing here is reachable over MCP.
use super::output::{format_row, format_rubric};
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::theme::{bold, paint, Ink};
use crate::util::fmt_ago;
use crate::{finish, s};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RevisesTarget {
    Latest,
    Version(u32),
}

/// One parsed proposal command and the core RPC it calls.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Action {
    Submit {
        file: String,
        revises: Option<RevisesTarget>,
    },
    Candidates(Option<String>),
    Tighten(String),
    List,
    Show(String),
    Accept {
        id: String,
        confirm: bool,
    },
    Reject(String),
}

impl Action {
    pub(crate) fn rpc(&self) -> (&'static str, Value) {
        match self {
            Action::Submit { .. } => ("propose_ritual", json!({})),
            Action::Candidates(None) => ("transmutation_candidates", json!({})),
            Action::Candidates(Some(r)) => ("transmutation_candidates", json!({"ritual": r})),
            Action::Tighten(r) => ("transmutation_propose_tightening", json!({"ritual": r})),
            Action::List => ("proposal_list", json!({})),
            Action::Show(id) => ("proposal_show", json!({"id": id})),
            Action::Accept { id, confirm } => {
                if *confirm {
                    ("proposal_accept", json!({"id": id, "confirm": true}))
                } else {
                    ("proposal_accept", json!({"id": id}))
                }
            }
            Action::Reject(id) => ("proposal_reject", json!({"id": id})),
        }
    }
}

const USAGE: &str = "proposal submit FILE [--revises VERSION] | proposal candidates [RITUAL] | proposal tighten RITUAL | proposal list | proposal show ID | proposal accept ID [--confirm] | proposal reject ID";

/// Read the action from a parsed operation. Unknown actions, missing or extra
/// arguments, or stray clauses are errors, never guesses.
pub(crate) fn action(op: &Op) -> Result<Action, RpcErr> {
    let bare = Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        confirm: op.confirm,
        revises: op.revises.clone(),
        presence: op.presence.clone(),
        ..Op::default()
    };
    if *op != bare {
        return Err(RpcErr::syntax(format!(
            "proposal commands accept only submit/list/show/accept/reject with their clauses and `returning json` (`--json`): {USAGE}"
        )));
    }
    let mut words = op.positionals.iter().map(String::as_str);
    let verb = words.next();
    let arg = words.next();
    if let Some(extra) = words.next() {
        return Err(crate::syntax_at(
            3,
            format!("unexpected `{extra}`: proposal commands act on one ID or FILE at a time: {USAGE}"),
        ));
    }
    if op.confirm && verb != Some("accept") {
        return Err(RpcErr::syntax(
            "`--confirm` (`confirmed`) is valid only with `proposal accept ID --confirm`",
        ));
    }
    if op.revises.is_some() && verb != Some("submit") {
        return Err(RpcErr::syntax(
            "`--revises` (`revising`) is valid only with `proposal submit FILE --revises VERSION`",
        ));
    }
    let id_for = |what: &str| {
        arg.map(String::from).ok_or_else(|| {
            crate::syntax_at(
                1,
                format!("`proposal {what}` needs a proposal ID: proposal {what} ID"),
            )
        })
    };
    match verb {
        None | Some("list") => match arg {
            None => Ok(Action::List),
            Some(x) => Err(crate::syntax_at(
                2,
                format!("`proposal list` takes no ID; to read `{x}` use `proposal show {x}`"),
            )),
        },
        Some("submit") => {
            let file = arg.map(String::from).ok_or_else(|| {
                crate::syntax_at(
                    1,
                    "`proposal submit` needs a ritual file: proposal submit FILE [--revises VERSION]",
                )
            })?;
            let revises = match op.revises.as_deref() {
                None => None,
                Some("latest") => Some(RevisesTarget::Latest),
                Some(raw) => {
                    let v: u32 = raw.parse().map_err(|_| {
                        RpcErr::syntax(format!(
                            "`--revises` expects a positive version number or `latest`, not `{raw}`"
                        ))
                    })?;
                    if v == 0 {
                        return Err(RpcErr::syntax("`--revises` version must be at least 1"));
                    }
                    Some(RevisesTarget::Version(v))
                }
            };
            Ok(Action::Submit { file, revises })
        }
        Some("candidates") => Ok(Action::Candidates(arg.map(String::from))),
        Some("tighten") => {
            let ritual = arg.map(String::from).ok_or_else(|| {
                crate::syntax_at(
                    1,
                    "`proposal tighten` needs a saved ritual name: proposal tighten RITUAL",
                )
            })?;
            Ok(Action::Tighten(ritual))
        }
        Some("show") => id_for("show").map(Action::Show),
        Some("accept") => id_for("accept").map(|id| Action::Accept {
            id,
            confirm: op.confirm,
        }),
        Some("reject") => id_for("reject").map(Action::Reject),
        Some(other) => Err(crate::syntax_at(
            1,
            format!("unknown proposal operation `{other}`: {USAGE}"),
        )),
    }
}

pub(crate) fn proposal_command(op: &Op, client: &mut Client) -> i32 {
    let act = match action(op) {
        Ok(a) => a,
        Err(e) => return finish(Err(e), op.json, |_| {}),
    };
    let res = match &act {
        Action::Submit { file, revises } => submit_proposal(file, revises.as_ref(), client),
        _ => {
            let (method, params) = act.rpc();
            client.call(method, params)
        }
    };
    let view: fn(&Value) -> Vec<String> = match act {
        Action::Submit { .. } | Action::Tighten(_) => submitted_lines,
        Action::Candidates(_) => candidates_lines,
        Action::List => list_lines,
        Action::Show(_) => show_lines,
        Action::Accept { .. } => accepted_lines,
        Action::Reject(_) => rejected_lines,
    };
    finish(res, op.json, |d| {
        for line in view(d) {
            println!("{line}");
        }
    })
}

fn extract_latest_revision_pins(existing: &Value) -> Result<(u64, String), RpcErr> {
    let version = existing["version"].as_u64().ok_or_else(|| {
        RpcErr::invalid(
            "cannot pin `--revises latest`: ritual_read reply omitted required `version`",
        )
    })?;
    let hash = existing["hash"]
        .as_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            RpcErr::invalid(
                "cannot pin `--revises latest`: ritual_read reply omitted required `hash`",
            )
        })?;
    Ok((version, hash.to_string()))
}

fn submit_proposal(
    file: &str,
    revises: Option<&RevisesTarget>,
    client: &mut Client,
) -> Result<Value, RpcErr> {
    let definition =
        super::output::read_regular_file_to_string(file, super::output::MAX_CLI_FILE_BYTES)?;
    let mut params = json!({"definition": definition});
    match revises {
        None => {}
        Some(RevisesTarget::Version(v)) => {
            params["revises_version"] = json!(v);
        }
        Some(RevisesTarget::Latest) => {
            let parsed =
                crate::ritual::parse_definition(std::path::Path::new(file), &definition)
                    .map_err(RpcErr::invalid)?;
            let existing = client.call("ritual_read", json!({"name": parsed.ritual}))?;
            let (v, h) = extract_latest_revision_pins(&existing)?;
            params["revises_version"] = json!(v);
            params["revises_hash"] = json!(h);
        }
    }
    client.call("propose_ritual", params)
}

/// Make agent-supplied text safe to read in a terminal without changing what
/// it says: C0 controls other than newline, DEL, C1 controls and Unicode bidi
/// formatting characters are shown as `⟦U+XXXX⟧`. `⟦` itself is escaped the
/// same way, so the shown text maps back to exactly one original. The stored
/// bytes and the JSON envelope are never altered; this is display only.
pub(crate) fn escape_for_terminal(text: &str) -> String {
    super::output::sanitize_terminal_strict(text)
}

/// A field of the reply, escaped for display.
fn field(v: &Value, k: &str) -> String {
    escape_for_terminal(s(v, k))
}

/// Who submitted a proposal: the core's audited `submitter`, shown exactly
/// (escaped for the terminal), with no reading of what kind of identity it is.
pub(crate) fn submitter_label(p: &Value) -> String {
    escape_for_terminal(s(p, "submitter"))
}

fn created_label(p: &Value) -> String {
    p["created"].as_i64().map(fmt_ago).unwrap_or_default()
}

/// The owner's row: `{id, name, hash, status, submitter, created}`.
fn list_row(p: &Value) -> String {
    let rev_note = if let Some(v) = p["revises"]["version"].as_u64() {
        let kind = p["kind"].as_str().map(escape_for_terminal).unwrap_or_else(|| "revision".into());
        format!(" · revises v{v} ({kind})")
    } else {
        String::new()
    };
    format!(
        "{}\n  {:<12} {}",
        summary_line(p),
        "",
        paint(
            Ink::Dim,
            &format!("by {} · {}{rev_note}", submitter_label(p), created_label(p))
        )
    )
}

/// `{id, name, hash, status}`, the fields every proposal reply carries.
fn summary_line(p: &Value) -> String {
    format!(
        "  {} {} {} {}",
        bold(Ink::Bone, &format!("{:<12}", field(p, "id"))),
        paint(Ink::Gold, &format!("{:<24}", field(p, "name"))),
        paint(Ink::Dim, &format!("{:<10}", field(p, "status"))),
        paint(Ink::Dim, &field(p, "hash"))
    )
}

fn submitted_lines(d: &Value) -> Vec<String> {
    let id = field(d, "id");
    let mut out = vec![format!(
        "{} {}",
        paint(Ink::Verdigris, "submitted"),
        summary_line(d).trim_start()
    )];
    if let Some(v) = d["revises"]["version"].as_u64() {
        let kind = d["kind"].as_str().map(escape_for_terminal).unwrap_or_else(|| "revision".into());
        out.push(format!("  revises: v{v} -> v{} ({kind})", v.saturating_add(1)));
    }
    if let Some(ps) = d.get("proof_summary").filter(|v| v.is_object()) {
        model_evidence_lines(&mut out, ps);
        if ps["offline_executed"].as_bool() == Some(true) {
            out.push(format!(
                "  proof: baseline {}/{}, historical replay {}/{}, schema_valid={}",
                ps["baseline_passed"].as_u64().unwrap_or(0),
                ps["baseline_cases_checked"].as_u64().unwrap_or(0),
                ps["exact_output_matches"].as_u64().unwrap_or(0),
                ps["historical_runs_checked"].as_u64().unwrap_or(0),
                ps["schema_valid"].as_bool().unwrap_or(false),
            ));
        }
    }
    out.push(paint(
        Ink::Dim,
        &format!("  review: summonr proposal show {id}\n  decide: summonr proposal accept {id}   or   summonr proposal reject {id}"),
    ));
    out
}

fn model_evidence_lines(out: &mut Vec<String>, data: &Value) {
    if let Some(counts) = data["outcomes"].as_object() {
        let counts = counts
            .iter()
            .map(|(label, n)| format!("{}={}", escape_for_terminal(label), n.as_u64().unwrap_or(0)))
            .collect::<Vec<_>>();
        if !counts.is_empty() {
            out.push(format_row("outcomes", &counts.join(", ")));
        }
    }
    for site in data["untouched_model_sites"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let name = site["name"]
            .as_str()
            .map(escape_for_terminal)
            .unwrap_or_else(|| escape_for_terminal(&site["one_of"].to_string()));
        out.push(format_row(
            "override",
            &format!("{} keeps {name}", field(site, "step")),
        ));
    }
    if data["paired_assay_verified"] == false {
        out.push(format_row("assay", "No paired model assay verified"));
    }
}

fn candidates_lines(d: &Value) -> Vec<String> {
    let list = d["candidates"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return vec![paint(
            Ink::Dim,
            "No rituals currently qualify as transmutation candidates.",
        )];
    }
    let mut out = vec![format_rubric(&format!(
        "{} TRANSMUTATION CANDIDATE(S)",
        list.len()
    ))];
    for c in &list {
        let name = field(c, "ritual");
        let ver = c["version"].as_u64().unwrap_or(0);
        let runs = c["runs_sampled"].as_u64().unwrap_or(0);
        let signals: Vec<String> = c["signals"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(escape_for_terminal)
            .collect();
        out.push(format!(
            "  {} v{:<3} {} ({runs} run(s))",
            paint(Ink::Gold, &format!("{name:<24}")),
            ver,
            bold(Ink::Bone, &signals.join(", ")),
        ));
        model_evidence_lines(&mut out, c);
        if c["suggested_mana"].is_object() {
            out.push(paint(
                Ink::Dim,
                &format!("    tighten: summonr proposal tighten {name}"),
            ));
        }
    }
    out
}

fn list_lines(d: &Value) -> Vec<String> {
    let list = d.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return vec![paint(Ink::Dim, "No proposals await review.")];
    }
    let mut out = vec![format_rubric(&format!("{} PROPOSAL(S)", list.len()))];
    out.extend(list.iter().map(list_row));
    out.push(paint(
        Ink::Dim,
        "\n  review: summonr proposal show ID\n  decide: summonr proposal accept ID   or   summonr proposal reject ID",
    ));
    out
}

fn transmutation_review_lines(d: &Value) -> Vec<String> {
    let Some(rev) = d.get("revises").filter(|v| v.is_object()) else {
        return Vec::new();
    };
    let review = &d["review"];
    let diff = &review["revision_diff"];
    let proof = &review["transmutation_proof"];
    let grants = &review["grant_impact"];

    let base_v = rev["version"].as_u64().unwrap_or(0);
    let base_h = escape_for_terminal(rev["hash"].as_str().unwrap_or(""));
    let kind = escape_for_terminal(
        diff["kind"]
            .as_str()
            .or_else(|| d["kind"].as_str())
            .unwrap_or("general_revision"),
    );

    let mut out = vec![
        format_rubric("TRANSMUTATION REVIEW · structural diff & offline proof"),
        format_row(
            "revision",
            &format!("v{base_v} -> v{} (base {base_h})", base_v.saturating_add(1)),
        ),
        format_row("class", &kind),
    ];

    if let Some(model) = diff.get("model").filter(|v| v.is_object()) {
        let from_cls = escape_for_terminal(model["base_execution_class"].as_str().unwrap_or("?"));
        let to_cls = escape_for_terminal(model["candidate_execution_class"].as_str().unwrap_or("?"));
        out.push(format_row("execution", &format!("{from_cls} -> {to_cls}")));
        let removed: Vec<String> = model["removed_model_sites"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(escape_for_terminal)
            .collect();
        let added: Vec<String> = model["added_model_sites"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(escape_for_terminal)
            .collect();
        if !removed.is_empty() || !added.is_empty() {
            let mut parts = Vec::new();
            if !removed.is_empty() {
                parts.push(format!("-{}", removed.join(", -")));
            }
            if !added.is_empty() {
                parts.push(format!("+{}", added.join(", +")));
            }
            out.push(format_row("model_sites", &parts.join("  ")));
        }
    }

    if let Some(mana) = diff.get("mana").filter(|v| v.is_object()) {
        let mut changed = Vec::new();
        for axis in ["requests", "tokens", "cost", "time", "tool_calls", "items"] {
            let st = mana[axis]["status"].as_str().unwrap_or("unchanged");
            if st != "unchanged" {
                let b = mana[axis]
                    .get("base")
                    .map(|v| escape_for_terminal(&v.to_string()))
                    .unwrap_or_else(|| "∞".into());
                let c = mana[axis]
                    .get("candidate")
                    .map(|v| escape_for_terminal(&v.to_string()))
                    .unwrap_or_else(|| "∞".into());
                let st_escaped = escape_for_terminal(st);
                changed.push(format!("{axis}: {b} -> {c} ({st_escaped})"));
            }
        }
        let mana_str = if changed.is_empty() {
            "unchanged".to_string()
        } else {
            changed.join(", ")
        };
        out.push(format_row("mana", &mana_str));
    }

    if let Some(tel) = proof.get("observed_telemetry").filter(|v| v.is_object()) {
        model_evidence_lines(&mut out, tel);
        let sampled = tel["runs_sampled"].as_u64().unwrap_or(0);
        let max_req = tel["max_requests"].as_u64().unwrap_or(0);
        let max_tok = tel["max_tokens"].as_u64().unwrap_or(0);
        let max_ms = tel["max_duration_ms"].as_u64().unwrap_or(0);
        let exhaust = tel["would_exhaust_historical_runs"].as_bool().unwrap_or(false);
        out.push(format_row(
            "telemetry",
            &format!(
                "{sampled} historical run(s) sampled; max requests={max_req}, tokens={max_tok}, duration={max_ms}ms; would_exhaust={exhaust}"
            ),
        ));
    }

    if proof.is_object() {
        let offline = proof["offline_executed"].as_bool().unwrap_or(false);
        if offline {
            let b_pass = proof["baseline_passed"].as_u64().unwrap_or(0);
            let b_tot = proof["baseline_cases_checked"].as_u64().unwrap_or(0);
            let h_match = proof["exact_output_matches"].as_u64().unwrap_or(0);
            let h_tot = proof["historical_runs_checked"].as_u64().unwrap_or(0);
            let schema_ok = proof["schema_valid"].as_bool().unwrap_or(false);
            let max_ms = proof["max_duration_ms"].as_u64().unwrap_or(0);
            out.push(format_row(
                "replay",
                &format!(
                    "baseline {b_pass}/{b_tot}, historical {h_match}/{h_tot}, schema_valid={schema_ok}, max={max_ms}ms"
                ),
            ));
        } else {
            out.push(format_row("replay", "not offline-executable (skipped sealed replay)"));
        }
    }

    if let Some(flags) = diff["risk_flags"].as_array().filter(|a| !a.is_empty()) {
        let list: Vec<String> = flags
            .iter()
            .filter_map(Value::as_str)
            .map(escape_for_terminal)
            .collect();
        out.push(format_row("risk_flags", &list.join(", ")));
    }
    if let Some(added) = diff["effects"]["added_write_effects"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        let list: Vec<String> = added
            .iter()
            .map(|e| {
                let what = escape_for_terminal(e["what"].as_str().unwrap_or("?"));
                match e["target"].as_str() {
                    Some(t) => format!("{what} {}", escape_for_terminal(t)),
                    None => what,
                }
            })
            .collect();
        out.push(format_row("added_writes", &list.join(", ")));
    }
    if let Some(relaxed) = diff["effects"]["relaxed_holds"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        let list: Vec<String> = relaxed
            .iter()
            .filter_map(Value::as_str)
            .map(escape_for_terminal)
            .collect();
        out.push(format_row("relaxed_holds", &list.join(", ")));
    }
    let reactivated = grants["reactivated_grants"].as_u64().unwrap_or(0);
    if review["proof_scope"] == "proposer" {
        out.push(format_row(
            "proof scope",
            "only the runs the proposer could see; no baseline",
        ));
    }
    if diff["requires_confirm"].as_bool() == Some(true) || reactivated > 0 {
        out.push(format_row(
            "confirm",
            "required (`proposal accept ID --confirm`)",
        ));
    }
    if grants.is_object() {
        let pinned = grants["pinned_grants"].as_u64().unwrap_or(0);
        let unpinned = grants["unpinned_grants"].as_u64().unwrap_or(0);
        let floors = grants["approval_floors"].as_u64().unwrap_or(0);
        out.push(format_row(
            "grants",
            &format!(
                "{pinned} pinned (stay pinned to v{base_v}), {unpinned} unpinned, {floors} approval floor(s) preserved"
            ),
        ));
        if reactivated > 0 {
            out.push(format_row(
                "reactivates",
                &format!(
                    "{reactivated} grant(s) bound to this exact content by an older version take effect again on acceptance"
                ),
            ));
        }
    }
    out
}

fn show_lines(d: &Value) -> Vec<String> {
    let id = field(d, "id");
    let mut out = vec![
        format_rubric(&format!("PROPOSAL {id}")),
        format_row("name", &field(d, "name")),
        format_row("hash", &field(d, "hash")),
        format_row("status", &field(d, "status")),
        format_row("by", &submitter_label(d)),
        format_row("created", &created_label(d)),
    ];
    out.extend(transmutation_review_lines(d));
    out.push(format_rubric("REVIEW · deterministic, computed by the core"));
    out.extend(review_lines(&d["review"]).into_iter().map(|l| format!("  {l}")));
    out.push(format_rubric(
        "DEFINITION · the proposed source; ⟦U+XXXX⟧ marks an escaped character",
    ));
    out.extend(definition_lines(s(d, "definition")));
    let needs_confirm = d["review"]["revision_diff"]["requires_confirm"].as_bool() == Some(true)
        || d["review"]["grant_impact"]["reactivated_grants"].as_u64().unwrap_or(0) > 0;
    let accept_cmd = if needs_confirm {
        format!("summonr proposal accept {id} --confirm")
    } else {
        format!("summonr proposal accept {id}")
    };
    out.push(paint(
        Ink::Dim,
        &format!("\n  accept: {accept_cmd}\n  reject: summonr proposal reject {id}"),
    ));
    out
}

/// The proposed source line by line, escaped for the terminal.
pub(crate) fn definition_lines(source: &str) -> Vec<String> {
    source.split('\n').map(escape_for_terminal).collect()
}

/// Every field of the review object, in the core's order, nothing dropped
/// (bounded in nesting depth to prevent stack overflow on pathological JSON).
pub(crate) fn review_lines(review: &Value) -> Vec<String> {
    const MAX_REVIEW_DEPTH: usize = 32;

    fn scalar(v: &Value) -> String {
        escape_for_terminal(&match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    }
    fn walk(out: &mut Vec<String>, key: &str, v: &Value, depth: usize) {
        let pad = "  ".repeat(depth);
        let key = escape_for_terminal(key);
        if depth >= MAX_REVIEW_DEPTH {
            out.push(format!(
                "{pad}{key}: <max review nesting depth {MAX_REVIEW_DEPTH} exceeded>"
            ));
            return;
        }
        match v {
            Value::Object(m) if m.is_empty() => out.push(format!("{pad}{key}: {{}}")),
            Value::Array(a) if a.is_empty() => out.push(format!("{pad}{key}: none")),
            Value::Object(m) => {
                out.push(format!("{pad}{key}:"));
                for (k, x) in m {
                    walk(out, k, x, depth + 1);
                }
            }
            Value::Array(a) => {
                out.push(format!("{pad}{key}:"));
                for x in a {
                    out.push(format!("{pad}  - {}", scalar(x)));
                }
            }
            _ => out.push(format!("{pad}{key}: {}", scalar(v))),
        }
    }
    let mut out = Vec::new();
    for (k, v) in review.as_object().into_iter().flatten() {
        walk(&mut out, k, v, 0);
    }
    out
}

fn accepted_lines(d: &Value) -> Vec<String> {
    let mut out = vec![format!(
        "{} {} as version {}",
        paint(Ink::Verdigris, "accepted"),
        summary_line(d).trim_start(),
        d["version"]
    )];
    let suspended = d["suspended_grants"].as_u64().unwrap_or(0);
    let reactivated = d["reactivated_grants"].as_u64().unwrap_or(0);
    if reactivated > 0 {
        let name = field(d, "name");
        out.push(format!(
            "  {reactivated} grant(s) made for this exact content under an older version are in effect again. Review with: summonr allow check {name}"
        ));
    }
    if suspended > 0 {
        let name = field(d, "name");
        out.push(paint(
            Ink::Dim,
            &format!(
                "  {suspended} prior grant(s) remain pinned to the previous hash. Review with: summonr allow {name} --confirm"
            ),
        ));
    } else if reactivated == 0 && d["active_grants"].as_u64().unwrap_or(0) > 0 {
        let name = field(d, "name");
        let active = d["active_grants"].as_u64().unwrap_or(0);
        out.push(format!(
            "  {active} grant(s) bound to this exact content are in effect. Review with: summonr allow check {name}"
        ));
    } else if reactivated == 0 {
        out.push(paint(
            Ink::Dim,
            "  Accepting inscribes the ritual; it holds no grants. Check them: summonr allow check",
        ));
    }
    out
}

fn rejected_lines(d: &Value) -> Vec<String> {
    vec![format!(
        "{} {}",
        paint(Ink::Dim, "rejected"),
        summary_line(d).trim_start()
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grammar::parse;

    fn act(s: &str) -> Result<Action, RpcErr> {
        let args: Vec<String> = s.split_whitespace().map(String::from).collect();
        action(&parse(&args).unwrap_or_else(|e| panic!("{s}: {e}")))
    }

    #[test]
    fn both_spellings_name_the_same_action() {
        for (kw, plain, want) in [
            ("offering list", "proposal list", Action::List),
            ("offering", "proposal", Action::List),
            (
                "offering show pr-1",
                "proposal show pr-1",
                Action::Show("pr-1".into()),
            ),
            (
                "offering accept pr-1",
                "proposal accept pr-1",
                Action::Accept {
                    id: "pr-1".into(),
                    confirm: false,
                },
            ),
            (
                "offering accept pr-1 confirmed",
                "proposal accept pr-1 --confirm",
                Action::Accept {
                    id: "pr-1".into(),
                    confirm: true,
                },
            ),
            (
                "offering submit ./r.yaml",
                "proposal submit ./r.yaml",
                Action::Submit {
                    file: "./r.yaml".into(),
                    revises: None,
                },
            ),
            (
                "offering submit ./r.yaml revising 2",
                "proposal submit ./r.yaml --revises 2",
                Action::Submit {
                    file: "./r.yaml".into(),
                    revises: Some(RevisesTarget::Version(2)),
                },
            ),
            (
                "offering submit ./r.yaml revising latest",
                "proposal submit ./r.yaml --revises latest",
                Action::Submit {
                    file: "./r.yaml".into(),
                    revises: Some(RevisesTarget::Latest),
                },
            ),
            (
                "offering reject pr-1",
                "proposal reject pr-1",
                Action::Reject("pr-1".into()),
            ),
            (
                "offering show pr-1 returning json",
                "proposal show pr-1 --json",
                Action::Show("pr-1".into()),
            ),
        ] {
            assert_eq!(act(kw).unwrap(), want, "{kw}");
            assert_eq!(act(plain).unwrap(), want, "{plain}");
        }
    }

    #[test]
    fn actions_call_the_core_rpcs() {
        assert_eq!(Action::List.rpc(), ("proposal_list", json!({})));
        assert_eq!(
            Action::Show("a".into()).rpc(),
            ("proposal_show", json!({"id": "a"}))
        );
        assert_eq!(
            Action::Accept {
                id: "a".into(),
                confirm: false
            }
            .rpc(),
            ("proposal_accept", json!({"id": "a"}))
        );
        assert_eq!(
            Action::Accept {
                id: "a".into(),
                confirm: true
            }
            .rpc(),
            ("proposal_accept", json!({"id": "a", "confirm": true}))
        );
        assert_eq!(
            Action::Reject("a".into()).rpc(),
            ("proposal_reject", json!({"id": "a"}))
        );
    }

    #[test]
    fn nothing_is_guessed() {
        for bad in [
            "proposal show",
            "proposal accept",
            "proposal reject",
            "proposal submit",
            "proposal submit ./r.yaml --revises 0",
            "proposal submit ./r.yaml --revises nope",
            "proposal list pr-1",
            "proposal accept pr-1 pr-2",
            "proposal approve pr-1",
            "proposal accept --all",
            "proposal reject pr-1 because no",
            "proposal accept pr-1 --model mock/keyword",
            "proposal accept pr-1 --wait",
        ] {
            let args: Vec<String> = bad.split_whitespace().map(String::from).collect();
            if let Ok(op) = parse(&args) {
                let e = action(&op).expect_err(bad);
                assert_eq!(e.exit, 2, "{bad}: invalid input exits 2");
            }
        }
    }

    /// The lines without the theme's colour codes (present when a test runs
    /// with its stdout on a terminal), so only the content is compared.
    fn unpainted(lines: &[String]) -> String {
        let joined = lines.join("\n");
        let mut out = String::new();
        let mut it = joined.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\u{1b}' && it.peek() == Some(&'[') {
                for x in it.by_ref() {
                    if x == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn source_is_shown_with_controls_escaped_and_newlines_kept() {
        let src = "ritual: x\n# ok\u{202E}evil\u{202C}\r\nnote: \u{1b}[2Jgone\u{7}\ttab\u{9b}c\n";
        let lines = definition_lines(src);
        assert_eq!(
            lines,
            vec![
                "ritual: x",
                "# ok⟦U+202E⟧evil⟦U+202C⟧⟦U+000D⟧",
                "note: ⟦U+001B⟧[2Jgone⟦U+0007⟧⟦U+0009⟧tab⟦U+009B⟧c",
                "",
            ]
        );
        // No raw control or bidi character reaches the terminal.
        for l in &lines {
            assert!(
                !l.chars().any(|c| c.is_control()
                    || ('\u{2066}'..='\u{2069}').contains(&c)
                    || ('\u{202A}'..='\u{202E}').contains(&c)),
                "{l:?}"
            );
        }
        // Ordinary text, including non-ASCII, is untouched.
        assert_eq!(
            escape_for_terminal("naïve — 日本 \\u{202E}"),
            "naïve — 日本 \\u{202E}"
        );
        // The escape bracket is itself escaped, so a source cannot spoof one.
        assert_eq!(escape_for_terminal("⟦U+202E⟧"), "⟦U+27E6⟧U+202E⟧");
        for c in ['\u{61C}', '\u{200E}', '\u{200F}', '\u{2066}', '\u{2069}'] {
            assert_eq!(
                escape_for_terminal(&c.to_string()),
                format!("⟦U+{:04X}⟧", c as u32)
            );
        }
    }

    #[test]
    fn show_renders_summary_review_and_source() {
        let d = json!({
            "id": "pr-1", "name": "x\u{202E}", "hash": "abc", "status": "pending", "submitter": "local:uid=1000:pid=42", "created": 0,
            "definition": "ritual: x\nsteps: []\n",
            "review": {"valid": true, "effects": ["file.write_text"], "missing_grants": [], "warnings": ["w\u{1b}"]},
        });
        let text = unpainted(&show_lines(&d));
        for needle in [
            "pr-1",
            "x⟦U+202E⟧",
            "abc",
            "pending",
            "valid: true",
            "by         local:uid=1000:pid=42",
            "- file.write_text",
            "missing_grants: none",
            "- w⟦U+001B⟧",
            "ritual: x\nsteps: []\n",
            "proposal accept pr-1",
        ] {
            assert!(text.contains(needle), "{needle:?} in\n{text}");
        }
        assert!(!text.contains('\u{202E}') && !text.contains('\u{1b}'));
    }

    #[test]
    fn show_renders_transmutation_review_and_escapes_fields() {
        let d = json!({
            "id": "pr-rev",
            "name": "norm",
            "hash": "new-h",
            "status": "pending",
            "submitter": "familiar:bot",
            "created": 0,
            "revises": {"version": 1, "hash": "old-h"},
            "kind": "crystallization",
            "definition": "ritual: norm\nsteps: []\n",
            "review": {
                "revision_diff": {
                    "kind": "crystallization",
                    "model": {
                        "base_execution_class": "model_dependent",
                        "candidate_execution_class": "pure_deterministic",
                        "removed_model_sites": ["mock/keyword"],
                        "added_model_sites": [],
                    },
                    "mana": {
                        "requests": {"status": "tightened", "base": 2, "candidate": 0},
                        "tokens": {"status": "unchanged"},
                        "cost": {"status": "unchanged"},
                        "time": {"status": "unchanged"},
                        "tool_calls": {"status": "unchanged"},
                        "items": {"status": "unchanged"},
                    },
                    "risk_flags": [],
                    "requires_confirm": false,
                },
                "transmutation_proof": {
                    "offline_executed": true,
                    "baseline_cases_checked": 2,
                    "baseline_passed": 2,
                    "historical_runs_checked": 4,
                    "exact_output_matches": 4,
                    "schema_valid": true,
                    "max_duration_ms": 3,
                    "observed_telemetry": {
                        "runs_sampled": 4,
                        "outcomes": {"returned": 3, "failed": 1},
                        "untouched_model_sites": [{"step":"judge","name":"mock/keyword"}],
                        "paired_assay_verified": false,
                        "max_requests": 1,
                        "max_tokens": 42,
                        "max_duration_ms": 12,
                        "would_exhaust_historical_runs": false,
                    }
                },
                "grant_impact": {
                    "pinned_grants": 1,
                    "unpinned_grants": 0,
                    "approval_floors": 1,
                }
            }
        });
        let text = unpainted(&show_lines(&d));
        for needle in [
            "TRANSMUTATION REVIEW",
            "failed=1",
            "judge keeps mock/keyword",
            "No paired model assay",
            "v1 -> v2 (base old-h)",
            "crystallization",
            "model_dependent -> pure_deterministic",
            "-mock/keyword",
            "requests: 2 -> 0 (tightened)",
            "baseline 2/2, historical 4/4, schema_valid=true",
            "1 pinned (stay pinned to v1), 0 unpinned, 1 approval floor(s) preserved",
        ] {
            assert!(text.contains(needle), "{needle:?} in\n{text}");
        }
    }

    #[test]
    fn list_and_decisions_use_the_contract_fields() {
        let list = json!([
            {"id": "pr-1", "name": "a", "hash": "h1", "status": "pending", "submitter": "local:uid=1000:pid=42", "created": 0},
            {"id": "pr-2", "name": "b", "hash": "h2", "status": "pending", "submitter": "familiar:drafter", "created": 0},
        ]);
        let text = unpainted(&list_lines(&list));
        assert!(
            text.contains("pr-1") && text.contains("h1") && text.contains("pending"),
            "{text}"
        );
        // The audited value exactly as the core recorded it.
        assert!(text.contains("by local:uid=1000:pid=42 · "), "{text}");
        assert!(text.contains("by familiar:drafter · "), "{text}");
        assert_eq!(
            submitter_label(&json!({"submitter": "familiar:drafter"})),
            "familiar:drafter"
        );
        // Escaped like any agent-supplied text; never reinterpreted.
        assert_eq!(
            submitter_label(&json!({"submitter": "familiar:a\u{1b}\u{202E}"})),
            "familiar:a⟦U+001B⟧⟦U+202E⟧"
        );
        assert!(list_lines(&json!([]))[0].contains("No proposals"));
        let acc = unpainted(&accepted_lines(
            &json!({"id": "pr-1", "name": "a", "hash": "h1", "status": "accepted", "version": 4}),
        ));
        assert!(acc.contains("accepted") && acc.contains("as version 4"), "{acc}");
        let rej = unpainted(&rejected_lines(
            &json!({"id": "pr-1", "name": "a", "hash": "h1", "status": "rejected"}),
        ));
        assert!(rej.starts_with("rejected pr-1"), "{rej}");
    }

    #[test]
    fn r23_0005_revises_latest_pins_fail_closed_and_review_lines_bounded_and_escaped() {
        // 1. Missing version or hash in ritual_read must fail closed.
        assert!(extract_latest_revision_pins(&json!({"hash": "abc"})).is_err());
        assert!(extract_latest_revision_pins(&json!({"version": 2})).is_err());
        assert!(extract_latest_revision_pins(&json!({"version": 2, "hash": ""})).is_err());
        assert_eq!(
            extract_latest_revision_pins(&json!({"version": 2, "hash": "abc"})).unwrap(),
            (2, "abc".into())
        );

        // 2. Deeply nested review object must not overflow the stack.
        let mut nested = json!({"leaf": "ok"});
        for _ in 0..200 {
            let mut m = serde_json::Map::new();
            m.insert("next".into(), nested);
            nested = Value::Object(m);
        }
        let lines = review_lines(&nested);
        assert!(lines.len() <= 40, "expected bounded lines, got {}", lines.len());
        assert!(
            lines.iter().any(|l| l.contains("max review nesting depth")),
            "expected depth truncation marker"
        );

        // 3. transmutation_review_lines escapes mana status and avoids u64::MAX + 1 overflow.
        let d = json!({
            "id": "pr-max",
            "name": "r",
            "hash": "h",
            "status": "pending",
            "revises": {"version": u64::MAX, "hash": "base"},
            "review": {
                "revision_diff": {
                    "kind": "tightening",
                    "mana": {
                        "requests": {"base": 2, "candidate": 1, "status": "tight\x1b[31m"}
                    }
                }
            }
        });
        let sub = submitted_lines(&d);
        assert!(sub.iter().any(|l| l.contains(&u64::MAX.to_string())));
        let trans = unpainted(&transmutation_review_lines(&d));
        assert!(!trans.contains('\x1b'), "unsanitized ESC in: {trans}");
        assert!(trans.contains("tight⟦U+001B⟧[31m"), "{trans}");
    }

    #[test]
    fn r2_proposal_show_renders_escaped_added_write_targets_and_relaxed_holds() {
        let d = json!({
            "id": "pr-targets",
            "name": "r",
            "hash": "h",
            "status": "pending",
            "revises": {"version": 1, "hash": "base"},
            "review": {
                "revision_diff": {
                    "kind": "widening",
                    "risk_flags": ["adds_write_effects", "relaxes_step_hold"],
                    "requires_confirm": true,
                    "effects": {
                        "added_write_effects": [
                            {"kind": "operation", "what": "file.write_text", "effect": "write", "target": "{\"path\":\"billing.rs\x1b[31m\"}"}
                        ],
                        "relaxed_holds": ["decoy (file.write_text)\u{202E}"]
                    }
                }
            }
        });
        let text = unpainted(&transmutation_review_lines(&d));
        assert!(text.contains("added_writes"), "{text}");
        assert!(text.contains("billing.rs⟦U+001B⟧[31m"), "{text}");
        assert!(text.contains("relaxed_holds"), "{text}");
        assert!(text.contains("decoy (file.write_text)⟦U+202E⟧"), "{text}");
        assert!(!text.contains('\x1b') && !text.contains('\u{202E}'), "{text}");
    }
}
