use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_CLI_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const CLI_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ENTITY_ID_LEN: usize = 128;

/// Validate a petition or proposal identifier before passing it to the CLI.
/// Rejects empty strings, leading `-` flags, wildcard `"all"`, whitespace,
/// control characters, path separators, or overlong values.
pub fn validate_entity_id(id: &str) -> Result<&str, String> {
    if id.is_empty() || id.len() > MAX_ENTITY_ID_LEN {
        return Err("invalid id: must be 1..=128 characters".into());
    }
    if id.starts_with('-') {
        return Err(format!("invalid id `{id}`: must not start with '-'"));
    }
    if id.eq_ignore_ascii_case("all") {
        return Err("invalid id `all`: wildcard mass-approval is not allowed".into());
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err(format!(
            "invalid id `{id}`: contains disallowed characters"
        ));
    }
    Ok(id)
}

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
        // Core schema: review.revision_diff.model.removed_model_sites
        // Fallback: legacy review.revision_diff.removed_model_steps
        let removed_sites = rev_diff
            .get("model")
            .and_then(|m| m.get("removed_model_sites"))
            .and_then(Value::as_array)
            .or_else(|| rev_diff["removed_model_steps"].as_array());
        if let Some(removed) = removed_sites {
            if !removed.is_empty() {
                crystallized = true;
                let names: Vec<&str> = removed.iter().filter_map(Value::as_str).collect();
                if !names.is_empty() {
                    lines.push(format!("crystallized model sites: {}", names.join(", ")));
                }
            }
        }
        if let Some(added_sites) = rev_diff
            .get("model")
            .and_then(|m| m.get("added_model_sites"))
            .and_then(Value::as_array)
        {
            let names: Vec<&str> = added_sites.iter().filter_map(Value::as_str).collect();
            if !names.is_empty() {
                lines.push(format!("added model sites: {}", names.join(", ")));
            }
        }
        if let Some(added) = rev_diff["added_ops"].as_array() {
            if !added.is_empty() {
                needs_confirm = true;
                let names: Vec<&str> = added.iter().filter_map(Value::as_str).collect();
                lines.push(format!("new operations (confirm): {}", names.join(", ")));
            }
        }
        if let Some(flags) = rev_diff["risk_flags"].as_array() {
            let names: Vec<&str> = flags.iter().filter_map(Value::as_str).collect();
            if !names.is_empty() {
                lines.push(format!("risk flags: {}", names.join(", ")));
            }
        }
        if rev_diff["requires_confirm"].as_bool() == Some(true) {
            needs_confirm = true;
        }
    }

    if let Some(grants) = review.and_then(|r| r.get("grant_impact")) {
        let reactivated = grants["reactivated_grants"].as_u64().unwrap_or(0);
        if reactivated > 0 {
            needs_confirm = true;
            lines.push(format!(
                "reactivates {reactivated} standing grant(s) (confirm)"
            ));
        }
    }

    // Core schema: review.transmutation_proof (offline_executed / baseline_passed / exact_output_matches)
    // Fallback: review.proof_summary or item.proof_summary
    let proof = review
        .and_then(|r| r.get("transmutation_proof"))
        .or_else(|| review.and_then(|r| r.get("proof_summary")))
        .or_else(|| item.get("proof_summary"));
    if let Some(ps) = proof {
        if ps["offline_executed"].as_bool() == Some(true) {
            let b_pass = ps["baseline_passed"].as_u64().unwrap_or(0);
            let b_tot = ps["baseline_cases_checked"].as_u64().unwrap_or(0);
            let h_match = ps["exact_output_matches"].as_u64().unwrap_or(0);
            let h_tot = ps["historical_runs_checked"].as_u64().unwrap_or(0);
            let schema_ok = ps["schema_valid"].as_bool().unwrap_or(false);
            lines.push(format!(
                "evidence replay: baseline {b_pass}/{b_tot}, historical {h_match}/{h_tot}, schema_valid={schema_ok}"
            ));
        } else if let (Some(passed), Some(total)) = (ps["passed"].as_u64(), ps["total"].as_u64()) {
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
            let detail = details.get(&id);
            let detail_data = detail.and_then(|d| d.get("data"));
            // Core schema: item["revises"]["version"] / ["hash"] (also in detail["data"]["revises"])
            // Fallback: legacy top-level revises_version / revises_hash
            let revises_version = item
                .get("revises")
                .and_then(|r| r.get("version"))
                .and_then(Value::as_u64)
                .or_else(|| {
                    detail_data
                        .and_then(|d| d.get("revises"))
                        .and_then(|r| r.get("version"))
                        .and_then(Value::as_u64)
                })
                .or_else(|| item["revises_version"].as_u64())
                .and_then(|n| u32::try_from(n).ok());
            let revises_hash = item
                .get("revises")
                .and_then(|r| r.get("hash"))
                .and_then(Value::as_str)
                .or_else(|| {
                    detail_data
                        .and_then(|d| d.get("revises"))
                        .and_then(|r| r.get("hash"))
                        .and_then(Value::as_str)
                })
                .or_else(|| item["revises_hash"].as_str())
                .map(String::from);
            let kind = item["kind"]
                .as_str()
                .or_else(|| detail_data.and_then(|d| d["kind"].as_str()))
                .map(String::from);
            let definition = detail_data
                .and_then(|d| d["definition"].as_str())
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

fn read_bounded<R: Read>(mut reader: R, limit: usize) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let cap = (limit as u64).saturating_add(1);
    let _ = reader.by_ref().take(cap).read_to_end(&mut buf);
    if buf.len() > limit {
        buf.truncate(limit);
        (buf, true)
    } else {
        (buf, false)
    }
}

fn run_cli_with_limits(bin: &OsStr, args: &[&str], timeout: Duration, max_bytes: usize) -> Value {
    let mut child = match Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return json!({
                "ok": false,
                "error": { "code": "spawn_failed", "message": format!("could not run summonr: {e}") }
            })
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        stdout_pipe
            .map(|r| read_bounded(r, max_bytes))
            .unwrap_or_else(|| (Vec::new(), false))
    });
    let err_handle = std::thread::spawn(move || {
        stderr_pipe
            .map(|r| read_bounded(r, max_bytes))
            .unwrap_or_else(|| (Vec::new(), false))
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    return json!({
                        "ok": false,
                        "error": { "code": "timeout", "message": format!("summonr timed out after {}s", timeout.as_secs()) }
                    });
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => break Err(e),
        }
    };

    let (stdout_bytes, stdout_truncated) = out_handle.join().unwrap_or_else(|_| (Vec::new(), false));
    let (stderr_bytes, _) = err_handle.join().unwrap_or_else(|_| (Vec::new(), false));

    if stdout_truncated {
        return json!({
            "ok": false,
            "error": { "code": "output_too_large", "message": format!("summonr output exceeded {max_bytes} bytes") }
        });
    }

    if let Ok(v) = serde_json::from_slice::<Value>(&stdout_bytes) {
        return v;
    }
    let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
    let msg = if !stderr.is_empty() {
        stderr
    } else if let Ok(st) = status {
        format!("summonr exited with status {st}")
    } else {
        "summonr failed to exit cleanly".to_string()
    };
    json!({ "ok": false, "error": { "code": "bad_output", "message": msg } })
}

fn run_cli(bin: &OsStr, args: &[&str]) -> Value {
    run_cli_with_limits(bin, args, CLI_TIMEOUT, MAX_CLI_OUTPUT_BYTES)
}

pub fn fetch_inbox_envelopes(bin: &OsStr) -> PetitionsEnvelopes {
    let petitions = run_cli(bin, &["petition", "--json"]);
    let proposals = run_cli(bin, &["proposal", "list", "--json"]);
    let mut proposal_details = HashMap::new();
    if let Some(arr) = proposals["data"].as_array() {
        for item in arr.iter().take(25) {
            if let Some(id) = item["id"].as_str() {
                if validate_entity_id(id).is_ok() {
                    let detail = run_cli(bin, &["proposal", "show", "--json", "--", id]);
                    proposal_details.insert(id.to_string(), detail);
                }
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
    let id = validate_entity_id(id)?;
    let verb = if permit { "permit" } else { "deny" };
    let v = run_cli(bin, &["petition", verb, "--json", "--", id]);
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
    let id = validate_entity_id(id)?;
    let v = if accept && confirm {
        run_cli(bin, &["proposal", "accept", "--confirm", "--json", "--", id])
    } else if accept {
        run_cli(bin, &["proposal", "accept", "--json", "--", id])
    } else {
        run_cli(bin, &["proposal", "reject", "--json", "--", id])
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
