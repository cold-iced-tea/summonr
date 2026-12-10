use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::process::Command;

#[derive(Debug, Clone, PartialEq)]
pub struct PetitionsEnvelopes {
    pub petitions: Value,
    pub proposals: Value,
    pub proposal_details: HashMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PetitionCard {
    pub id: String,
    pub summon: String,
    pub ritual: String,
    pub step: String,
    pub operation: String,
    pub effect: String,
    pub arguments_pretty: String,
    pub because_text: String,
    pub created_ms: i64,
    pub digest: Option<String>,
    pub familiar: Option<String>,
    pub held_by: Vec<String>,
    pub is_model_held: bool,
    pub unbound: bool,
    pub requires_unbound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalCard {
    pub id: String,
    pub name: String,
    pub hash: String,
    pub submitter: String,
    pub created_ms: i64,
    pub revises_version: Option<u32>,
    pub revises_hash: Option<String>,
    pub kind: Option<String>,
    pub definition: Option<String>,
    pub summary_lines: Vec<String>,
    pub crystallized: bool,
    pub needs_confirm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxState {
    pub petitions: Vec<PetitionCard>,
    pub proposals: Vec<ProposalCard>,
    pub notice: Option<String>,
    pub demo: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxTab {
    Petitions,
    Proposals,
}

fn envelope_error(v: &Value) -> Option<String> {
    if v["ok"].as_bool() == Some(true) {
        return None;
    }
    let msg = v["error"]["message"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown error");
    Some(msg.to_string())
}

fn extract_because(v: &Value) -> String {
    if let Some(obj) = v.as_object() {
        for (k, val) in obj {
            if let Some(reason) = val.get("reason").and_then(Value::as_str) {
                if !reason.trim().is_empty() {
                    return format!("{k}: {}", reason.trim());
                }
            }
            if let Some(s) = val.as_str() {
                if !s.trim().is_empty() {
                    return format!("{k}: {}", s.trim());
                }
            }
        }
        if !obj.is_empty() {
            return serde_json::to_string_pretty(v).unwrap_or_default();
        }
    }
    if let Some(s) = v.as_str() {
        return s.trim().to_string();
    }
    String::new()
}

fn parse_petitions(v: &Value) -> Vec<PetitionCard> {
    let mut out: Vec<PetitionCard> = v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item["id"].as_str()?.to_string();
            let summon = item["summon"].as_str().unwrap_or("").to_string();
            let ritual = item["ritual"].as_str().unwrap_or("").to_string();
            let step = item["step"].as_str().unwrap_or("").to_string();
            let operation = item["operation"].as_str().unwrap_or("").to_string();
            let effect = item["effect"].as_str().unwrap_or("").to_string();
            let arguments_pretty =
                serde_json::to_string_pretty(&item["arguments"]).unwrap_or_else(|_| "{}".into());
            let because_text = extract_because(&item["because"]);
            let created_ms = item["created"].as_i64().unwrap_or(0);
            let digest = item["digest"].as_str().map(String::from);
            let familiar = item["familiar"]
                .as_str()
                .map(|s| s.strip_prefix("familiar:").unwrap_or(s).to_string())
                .filter(|s| !s.is_empty());
            let held_by: Vec<String> = item["held_by"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|h| h.as_str().map(String::from))
                .collect();
            let is_model_held = held_by
                .iter()
                .any(|h| h == "model" || h == "model_taint" || h.contains("model"));
            let unbound = item["unbound"].as_bool().unwrap_or(false);
            let requires_unbound = item["requires_unbound"].as_bool().unwrap_or(false);
            Some(PetitionCard {
                id,
                summon,
                ritual,
                step,
                operation,
                effect,
                arguments_pretty,
                because_text,
                created_ms,
                digest,
                familiar,
                held_by,
                is_model_held,
                unbound,
                requires_unbound,
            })
        })
        .collect();
    // Oldest-waiting (most urgent) first; tie-break by id.
    out.sort_by(|a, b| a.created_ms.cmp(&b.created_ms).then_with(|| a.id.cmp(&b.id)));
    out
}

fn build_proposal_summary(item: &Value, detail: Option<&Value>) -> (Vec<String>, bool, bool) {
    let mut lines = Vec::new();
    let review = detail
        .and_then(|d| d.get("data"))
        .and_then(|d| d.get("review"))
        .or_else(|| item.get("review"));

    let mut crystallized = false;
    let mut needs_confirm = false;

    if let Some(rev_diff) = review.and_then(|r| r.get("revision_diff")) {
        if let Some(kind) = rev_diff["kind"].as_str() {
            if kind == "model_to_code" || kind == "crystallization" || kind == "tightening" {
                crystallized = true;
            }
            lines.push(format!("revision kind: {kind}"));
        }
        if let Some(removed) = rev_diff["removed_model_steps"].as_array() {
            if !removed.is_empty() {
                crystallized = true;
                let names: Vec<&str> = removed.iter().filter_map(Value::as_str).collect();
                lines.push(format!("crystallized model steps: {}", names.join(", ")));
            }
        }
        if let Some(added) = rev_diff["added_ops"].as_array() {
            if !added.is_empty() {
                needs_confirm = true;
                let names: Vec<&str> = added.iter().filter_map(Value::as_str).collect();
                lines.push(format!("new operations (confirm): {}", names.join(", ")));
            }
        }
    }

    let proof = review
        .and_then(|r| r.get("proof_summary"))
        .or_else(|| item.get("proof_summary"));
    if let Some(ps) = proof {
        if let (Some(passed), Some(total)) = (ps["passed"].as_u64(), ps["total"].as_u64()) {
            lines.push(format!("evidence replay: {passed}/{total} passed"));
        }
    }

    if let Some(r) = review {
        if r["requires_confirm"].as_bool() == Some(true) {
            needs_confirm = true;
        }
    }

    (lines, crystallized, needs_confirm)
}

fn parse_proposals(v: &Value, details: &HashMap<String, Value>) -> Vec<ProposalCard> {
    let mut out: Vec<ProposalCard> = v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item["id"].as_str()?.to_string();
            let name = item["name"].as_str().unwrap_or("").to_string();
            let hash = item["hash"].as_str().unwrap_or("").to_string();
            let submitter = item["submitter"].as_str().unwrap_or("unknown").to_string();
            let created_ms = item["created"].as_i64().unwrap_or(0);
            let revises_version = item["revises_version"].as_u64().map(|n| n as u32);
            let revises_hash = item["revises_hash"].as_str().map(String::from);
            let kind = item["kind"].as_str().map(String::from);
            let detail = details.get(&id);
            let definition = detail
                .and_then(|d| d["data"]["definition"].as_str())
                .map(String::from);
            let (summary_lines, mut crystallized, needs_confirm) =
                build_proposal_summary(item, detail);
            if matches!(
                kind.as_deref(),
                Some("model_to_code" | "crystallization" | "tightening")
            ) {
                crystallized = true;
            }
            Some(ProposalCard {
                id,
                name,
                hash,
                submitter,
                created_ms,
                revises_version,
                revises_hash,
                kind,
                definition,
                summary_lines,
                crystallized,
                needs_confirm,
            })
        })
        .collect();
    out.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then_with(|| a.id.cmp(&b.id)));
    out
}

pub fn build_inbox(env: &PetitionsEnvelopes) -> InboxState {
    let mut notices = Vec::new();
    let petitions = match envelope_error(&env.petitions) {
        Some(err) => {
            notices.push(format!("petitions: {err}"));
            Vec::new()
        }
        None => parse_petitions(&env.petitions),
    };
    let proposals = match envelope_error(&env.proposals) {
        Some(err) => {
            notices.push(format!("proposals: {err}"));
            Vec::new()
        }
        None => parse_proposals(&env.proposals, &env.proposal_details),
    };
    let notice = if notices.is_empty() {
        None
    } else {
        Some(notices.join(" · "))
    };
    InboxState {
        petitions,
        proposals,
        notice,
        demo: false,
    }
}

pub fn demo_inbox(now_ms: i64) -> InboxState {
    let min = 60_000_i64;
    InboxState {
        petitions: vec![
            PetitionCard {
                id: "p-demo-01".into(),
                summon: "s-demo-7a1f".into(),
                ritual: "sort-invoices".into(),
                step: "file_invoice".into(),
                operation: "file.write_text".into(),
                effect: "write".into(),
                arguments_pretty: "{\n  \"root\": \"ledger\",\n  \"path\": \"2026-q4/acme-4091.json\",\n  \"text\": \"{\\\"vendor\\\":\\\"Acme Corp\\\",\\\"category\\\":\\\"infrastructure\\\"}\"\n}".into(),
                because_text: "classify: Invoice line items reference cloud compute and DNS renewal.".into(),
                created_ms: now_ms - 14 * min,
                digest: Some("sha256:9f3c2a8b14e0d712".into()),
                familiar: Some("scribe".into()),
                held_by: vec!["floor".into(), "model_taint".into()],
                is_model_held: true,
                unbound: false,
                requires_unbound: false,
            },
            PetitionCard {
                id: "p-demo-02".into(),
                summon: "s-demo-9c04".into(),
                ritual: "weekly-digest".into(),
                step: "send_digest".into(),
                operation: "mail.send".into(),
                effect: "write".into(),
                arguments_pretty: "{\n  \"to\": \"owner@example.test\",\n  \"subject\": \"Weekly intake digest (12 items)\"\n}".into(),
                because_text: "step hold: outbound mail always awaits owner approval.".into(),
                created_ms: now_ms - 3 * min,
                digest: Some("sha256:41b8e702aa91f305".into()),
                familiar: Some("herald".into()),
                held_by: vec!["step".into()],
                is_model_held: false,
                unbound: false,
                requires_unbound: false,
            },
        ],
        proposals: vec![
            ProposalCard {
                id: "prop-demo-01".into(),
                name: "sort-invoices".into(),
                hash: "sha256:7d11e8c4b029a4f1".into(),
                submitter: "familiar:scribe".into(),
                created_ms: now_ms - 9 * min,
                revises_version: Some(1),
                revises_hash: Some("sha256:1a00b3f9c4e21807".into()),
                kind: Some("model_to_code".into()),
                definition: Some(
                    "ritual: sort-invoices\nversion: 2\nsteps:\n  - id: classify\n    op: data.choose\n    args:\n      rules:\n        - match: \"DNS|cloud|compute\"\n          value: infrastructure\n  - id: file_invoice\n    op: file.write_text\n    hold: model\n"
                        .into(),
                ),
                summary_lines: vec![
                    "revision kind: model_to_code".into(),
                    "crystallized model steps: classify".into(),
                    "evidence replay: 47/47 passed".into(),
                ],
                crystallized: true,
                needs_confirm: false,
            },
            ProposalCard {
                id: "prop-demo-02".into(),
                name: "triage-pr".into(),
                hash: "sha256:e49c01ab82d7f630".into(),
                submitter: "familiar:watcher".into(),
                created_ms: now_ms - 28 * min,
                revises_version: None,
                revises_hash: None,
                kind: None,
                definition: Some(
                    "ritual: triage-pr\nsteps:\n  - id: read_diff\n    op: gh.pr_diff\n  - id: review\n    model: local\n"
                        .into(),
                ),
                summary_lines: vec!["new ritual draft (starts with zero grants)".into()],
                crystallized: false,
                needs_confirm: false,
            },
        ],
        notice: None,
        demo: true,
    }
}

pub fn format_age(created_ms: i64, now_ms: i64) -> String {
    if created_ms <= 0 || now_ms <= created_ms {
        return "just now".into();
    }
    let secs = (now_ms - created_ms) / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d", secs / 86_400)
    }
}

fn run_cli(bin: &OsStr, args: &[&str]) -> Value {
    let out = match Command::new(bin).args(args).output() {
        Ok(o) => o,
        Err(e) => {
            return json!({
                "ok": false,
                "error": { "code": "spawn_failed", "message": format!("could not run summonr: {e}") }
            })
        }
    };
    if let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) {
        return v;
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let msg = if stderr.is_empty() {
        format!("summonr exited with status {}", out.status)
    } else {
        stderr
    };
    json!({ "ok": false, "error": { "code": "bad_output", "message": msg } })
}

pub fn fetch_inbox_envelopes(bin: &OsStr) -> PetitionsEnvelopes {
    let petitions = run_cli(bin, &["petition", "--json"]);
    let proposals = run_cli(bin, &["proposal", "list", "--json"]);
    let mut proposal_details = HashMap::new();
    if let Some(arr) = proposals["data"].as_array() {
        for item in arr.iter().take(25) {
            if let Some(id) = item["id"].as_str() {
                let detail = run_cli(bin, &["proposal", "show", id, "--json"]);
                proposal_details.insert(id.to_string(), detail);
            }
        }
    }
    PetitionsEnvelopes {
        petitions,
        proposals,
        proposal_details,
    }
}

pub fn decide_petition(bin: &OsStr, id: &str, permit: bool) -> Result<String, String> {
    let verb = if permit { "permit" } else { "deny" };
    let v = run_cli(bin, &["petition", verb, id, "--json"]);
    if let Some(err) = envelope_error(&v) {
        Err(err)
    } else {
        Ok(format!(
            "petition {id} {}",
            if permit { "permitted" } else { "denied" }
        ))
    }
}

pub fn decide_proposal(
    bin: &OsStr,
    id: &str,
    accept: bool,
    confirm: bool,
) -> Result<String, String> {
    let v = if accept && confirm {
        run_cli(bin, &["proposal", "accept", id, "--confirm", "--json"])
    } else if accept {
        run_cli(bin, &["proposal", "accept", id, "--json"])
    } else {
        run_cli(bin, &["proposal", "reject", id, "--json"])
    };
    if let Some(err) = envelope_error(&v) {
        Err(err)
    } else {
        Ok(format!(
            "proposal {id} {}",
            if accept { "accepted" } else { "rejected" }
        ))
    }
}
