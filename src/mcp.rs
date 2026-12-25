//! An MCP server, so other agents can discover and invoke rituals without
//! this binary on their path: stdio for agents on this machine, Streamable
//! HTTP for agents in containers or on other hosts.
//!
//! The surface is deliberately narrow. A calling model can discover, preview,
//! run, check and stop. It cannot inscribe rituals, grant authority, choose a
//! different model, or approve held actions; those stay with the user.

use crate::link::{CoreLink, LinkFactory};
use summonr_core::requests::MAX_PROPOSAL_DEFINITION_BYTES;
use crate::rpc::RpcErr;
use crate::util::Paths;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Summonr runs saved procedures called rituals on local models, with limits and permissions enforced outside the model. \
Typical use: list_rituals (or call projected ritual_<name> tools directly), describe_ritual / preview_ritual to inspect inputs, effects, and missing permissions, then run_ritual (or simulate_ritual to dry-run writes). \
A run returns a compact result; if it is still running, call check_run with its run_id, or use get_record to page through events and large results. \
Use list_held_actions and list_fences to inspect pending approvals or fenced writes, compile_ritual / drill_ritual for offline validation and testing, and propose_ritual to submit inline ritual definitions for owner review. \
You cannot save or replace rituals, inspect or decide proposals, grant permissions, reconcile fences, or approve held actions. When a result says the user must do something or an error has retryable=false, tell the user and do not retry.";

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": properties, "required": required, "additionalProperties": false},
        "outputSchema": {"type":"object"},
    })
}

fn invoke_schema(extra: &[(&str, Value)]) -> Value {
    let mut props = serde_json::Map::from_iter([
        ("name".into(), json!({"type": "string"})),
        ("inputs".into(), json!({"type": "object", "description": "Input values by name, as described by describe_ritual"})),
        ("wait_seconds".into(), json!({"type": "integer", "minimum": 0, "maximum": 300})),
        ("expected_hash".into(), json!({"type": "string", "description": "Refuse if the saved contract has changed"})),
        ("idempotency_key".into(), json!({"type": "string", "minLength": 1, "maxLength": 200})),
        ("limits".into(), json!({"type": "object", "additionalProperties": false, "properties": {
            "requests": {"type": "integer", "minimum": 0},
            "tokens": {"type": "integer", "minimum": 0},
            "time": {"type": "string"},
            "tool_calls": {"type": "integer", "minimum": 0},
            "items": {"type": "integer", "minimum": 0},
        }})),
    ]);
    for (k, v) in extra {
        props.insert((*k).into(), v.clone());
    }
    Value::Object(props)
}

pub fn tools() -> Value {
    json!([
        tool("list_rituals", "List the saved rituals with a one-line description and the names of their inputs.", json!({}), &[]),
        tool(
            "describe_ritual",
            "Show one ritual's contract: its inputs with types and defaults, what it returns, its limits, every effect it can have, and whether it has the permissions it needs.",
            json!({"name": {"type": "string", "description": "Ritual name from list_rituals"}}),
            &["name"],
        ),
        tool(
            "preview_ritual",
            "Validate inputs and show what a run would do, without running anything.",
            json!({"name": {"type": "string"}, "inputs": {"type": "object", "description": "Input values by name"}}),
            &["name"],
        ),
        tool(
            "attune_provider",
            "Probe a model's schema, seed, and output-cap behavior. A familiar needs a grant for the provider. Returns the probe report and summon ID.",
            json!({"model": {"type": "string", "description": "Model identifier as provider/model"}}),
            &["model"],
        ),
        tool(
            "run_ritual",
            "Run a ritual. Waits up to wait_seconds (default 60, at most 300) and returns the result, or a run_id to check later if it is still running.",
            invoke_schema(&[(
                "petition_missing",
                json!({"type": "boolean", "description": "File pending authority petitions if standing grants are missing"}),
            )]),
            &["name"],
        ),
        tool(
            "simulate_ritual",
            "Run a saved ritual with all writes simulated (never performed or held).",
            invoke_schema(&[]),
            &["name"],
        ),
        tool(
            "record_ritual",
            "Run a saved ritual and record model and tool calls into a named core-managed cassette.",
            invoke_schema(&[
                ("cassette", json!({"type": "string", "minLength": 1, "maxLength": 128, "description": "Alphanumeric/dash/underscore cassette name"})),
                ("simulate", json!({"type": "boolean", "description": "Also simulate writes while recording"})),
            ]),
            &["name", "cassette"],
        ),
        tool(
            "replay_ritual",
            "Replay a saved ritual offline from a previously recorded named cassette (all writes simulated).",
            invoke_schema(&[
                ("cassette", json!({"type": "string", "minLength": 1, "maxLength": 128, "description": "Alphanumeric/dash/underscore cassette name"})),
                ("strict", json!({"type": "boolean", "description": "Return drifted when recorded entries go unused"})),
            ]),
            &["name", "cassette"],
        ),
        tool(
            "check_run",
            "Get the state and result of a run. Optionally wait up to wait_seconds for it to finish.",
            json!({"run_id": {"type": "string"}, "wait_seconds": {"type": "integer", "minimum": 0, "maximum": 300}}),
            &["run_id"],
        ),
        tool(
            "get_record",
            "Get a run's full record and bounded event/evidence trace (for runs you own). Use result_offset/result_limit to page through large results.",
            json!({
                "run_id": {"type": "string"},
                "after": {"type": "integer", "minimum": 0, "description": "Return events with seq > after (default 0)"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum events to return (default 100, max 200)"},
                "slim": {"type": "boolean", "description": "Omit large event data payloads"},
                "result_offset": {"type": "integer", "minimum": 0, "description": "Byte offset into serialized run.result JSON"},
                "result_limit": {"type": "integer", "minimum": 1, "maximum": 65536, "description": "Maximum bytes of serialized run.result JSON to return (1..65536)"}
            }),
            &["run_id"],
        ),
        tool("stop_run", "Ask a running ritual to stop. Work already finished is kept.", json!({"run_id": {"type": "string"}}), &["run_id"]),
        tool(
            "list_held_actions",
            "List actions that rituals proposed and are holding for the user's approval. Read-only: only the user can approve or deny them.",
            json!({}),
            &[],
        ),
        tool(
            "explain_held_action",
            "Return an advisory-only, S7-redacted petition-brief/1 explanation (deterministic Layer 0 fact sheet + optional local two-family pro/con brief) for a held action. Strictly read-only with zero permit/deny authority.",
            json!({
                "petition_id": {"type": "string", "description": "Held petition ID from list_held_actions"},
                "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 300, "description": "Optional timeout for local Ollama advisory panel (fails open to Layer 0)"}
            }),
            &["petition_id"],
        ),
        tool(
            "verify_retrieval_shadow",
            "Self-auditing retrieval shadow check against Leyline symbol status. Emits strictly symbolic Marain v0.3 errors (zero natural-language hints).",
            json!({
                "symbol_id": {"type": "string"},
                "expected_status": {"type": "string"},
                "observed_status": {"type": "string"},
                "expected_hash": {"type": "string"},
                "observed_hash": {"type": "string"}
            }),
            &["symbol_id", "observed_status"],
        ),
        tool(
            "list_fences",
            "List external-effect fences (applied, dispatched, or failed write guards) for a run or across recent runs. Read-only: only the user can reconcile them.",
            json!({"run_id": {"type": "string", "description": "Optional run_id filter"}}),
            &[],
        ),
        tool(
            "list_pacts",
            "List the pacts (agreed contracts with another organisation's core) you may call under, with their state.",
            json!({}),
            &[],
        ),
        tool(
            "describe_pact",
            "Show one pact: its terms, the pinned ritual's inputs and effects on the other side, its acceptance checks, and the calls you made under it.",
            json!({"pact": {"type": "string", "description": "Pact name from list_pacts"}}),
            &["pact"],
        ),
        tool(
            "call_pact",
            "Ask the other organisation's core to run the pact's pinned ritual with these inputs. It runs under their permissions and the pact's limits. Held actions and acceptance of the result belong to the owner of this core: report them, do not try to decide them.",
            json!({"pact": {"type": "string"}, "inputs": {"type": "object", "description": "Only the inputs the pact lets a call give"},
                   "idempotency_key": {"type": "string", "minLength": 1, "maxLength": 200}, "wait_seconds": {"type": "integer", "minimum": 0, "maximum": 300}}),
            &["pact"],
        ),
        tool(
            "check_pact_call",
            "Get a pact call's state (sent, delivered, awaiting_decision, settled, accepted, rejected, closed) and its entries. Optionally wait up to wait_seconds for it to finish.",
            json!({"pact": {"type": "string"}, "call": {"type": "integer"}, "wait_seconds": {"type": "integer", "minimum": 0, "maximum": 300}}),
            &["pact", "call"],
        ),
        tool(
            "compile_ritual",
            "Validate and type-check an inline ritual definition (JSON object or YAML/JSON string) offline without saving it or reading host files.",
            json!({"definition": {"description": "Ritual definition as a JSON object or YAML/JSON string"}}),
            &["definition"],
        ),
        tool(
            "propose_ritual",
            "Submit an inline ritual definition (YAML or JSON string) as a pending proposal for owner review — either a new ritual or a revision of an allowed saved ritual (supply `revises_hash` and/or `revises_version`). Cannot save, replace, grant permissions, run the ritual, or inspect/decide proposals.",
            json!({
                "definition": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_PROPOSAL_DEFINITION_BYTES,
                    "description": "Inline ritual definition as a YAML or JSON string (at most 128 KiB; no file paths or host bindings)"
                },
                "revises_hash": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 128,
                    "description": "Optional content hash of the current saved ritual version this proposal revises"
                },
                "revises_version": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional version number of the current saved ritual this proposal revises"
                }
            }),
            &["definition"],
        ),
        tool(
            "transmutation_candidates",
            "Inspect allowed saved rituals for mana-tightening headroom, model-to-code crystallization readiness, or clean hold-escalation streaks (read-only).",
            json!({
                "ritual": {"type": "string", "description": "Optional saved ritual name filter"},
                "min_runs": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Minimum Returned runs required (default 3)"}
            }),
            &[],
        ),
        tool(
            "learn_cantrip",
            "Save a strictly pure deterministic (`data.*` only, zero model steps, zero I/O, zero grants) helper in your own cantrip namespace without needing owner approval.",
            json!({
                "definition": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 32768,
                    "description": "Inline YAML or JSON pure ritual definition (`data.*` only, `mana.requests: 0`, no bindings or non-data reagents)"
                }
            }),
            &["definition"],
        ),
        tool(
            "list_cantrips",
            "List the strictly pure cantrips you have learned.",
            json!({}),
            &[],
        ),
        tool(
            "cast_cantrip",
            "Cast one of your learned pure cantrips instantly in sealed mode (zero grants, zero model calls) and return its result.",
            json!({
                "name": {"type": "string", "description": "Cantrip name from list_cantrips"},
                "inputs": {"type": "object", "description": "Typed inputs for the cantrip"}
            }),
            &["name"],
        ),
        tool(
            "forget_cantrip",
            "Remove one of your learned cantrips.",
            json!({"name": {"type": "string", "description": "Cantrip name to forget"}}),
            &["name"],
        ),
        tool(
            "drill_ritual",
            "Run inline scripted drill cases without real model calls or live writes, against a saved ritual (`ritual`) or a draft definition (`definition`, YAML or JSON string, as for propose_ritual). A draft drill is sealed: model steps are answered only by the cases' scripts, data operations are computed, and every other operation (reads included) is refused; it has no grants, no touchstone, no cassette and no sandbox.",
            json!({
                "ritual": {"type": "string", "description": "Saved ritual name; give this or `definition`"},
                "version": {"type": "integer", "minimum": 1},
                "definition": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_PROPOSAL_DEFINITION_BYTES,
                    "description": "Draft ritual definition as a YAML or JSON string (at most 128 KiB; no file paths or host bindings); give this or `ritual`"
                },
                "cases": {"description": "Drill specification (drill, ritual, optional touchstone, cases) as a JSON object or YAML/JSON string"}
            }),
            &["cases"],
        ),
    ])
}

const FORBIDDEN_TOOL_SUBSTRINGS: &[&str] = &["grant", "permit", "approve", "inscribe", "allow"];

fn has_forbidden_tool_substring(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    FORBIDDEN_TOOL_SUBSTRINGS
        .iter()
        .any(|f| lower.contains(&f.to_ascii_lowercase()))
}

/// Compile a saved ritual entry from `rituals` into a first-class MCP tool
/// (`ritual_<name>`), omitting `user_only` inputs so callers see only inputs
/// they are permitted to supply.
fn projected_ritual_tool(entry: &Value) -> Option<Value> {
    let ritual_name = entry["ritual"].as_str()?;
    let tool_name = format!("ritual_{ritual_name}");
    if has_forbidden_tool_substring(&tool_name) {
        return None;
    }
    let desc = match entry["description"].as_str().filter(|s| !s.trim().is_empty()) {
        Some(d) => format!("Run saved ritual `{ritual_name}`: {d}"),
        None => format!("Run saved ritual `{ritual_name}`."),
    };
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    if let Some(decls) = entry["input_decls"].as_object() {
        for (name, decl) in decls {
            if decl["user_only"].as_bool() == Some(true) {
                continue;
            }
            let json_ty = match decl["type"].as_str().unwrap_or("string") {
                "integer" => "integer",
                "decimal" => "number",
                "boolean" => "boolean",
                "list" | "array" => "array",
                "object" => "object",
                _ => "string",
            };
            let mut prop = json!({"type": json_ty});
            if let Some(min) = decl.get("min").filter(|v| v.is_number()) {
                prop["minimum"] = min.clone();
            }
            if let Some(max) = decl.get("max").filter(|v| v.is_number()) {
                prop["maximum"] = max.clone();
            }
            if let Some(en) = decl.get("enum").filter(|v| v.is_array()) {
                prop["enum"] = en.clone();
            }
            if let Some(def) = decl.get("default").filter(|v| !v.is_null()) {
                prop["default"] = def.clone();
            } else {
                required.push(Value::String(name.clone()));
            }
            properties.insert(name.clone(), prop);
        }
    }
    let result_schema = entry
        .get("output_schema")
        .filter(|s| s.is_object())
        .cloned()
        .unwrap_or_else(|| json!({"type": "object"}));
    let output_schema = json!({
        "type": "object",
        "properties": {
            "run_id": {"type": "string"},
            "ritual": {"type": "string"},
            "version": {"type": "integer"},
            "hash": {"type": "string"},
            "state": {"type": "string"},
            "result": result_schema,
        },
        "required": ["run_id", "ritual", "state"],
        "additionalProperties": true,
    });
    Some(json!({
        "name": tool_name,
        "description": desc,
        "inputSchema": {
            "type": "object",
            "properties": Value::Object(properties),
            "required": Value::Array(required),
            "additionalProperties": false,
        },
        "outputSchema": output_schema,
    }))
}

fn tools_for(link: &LinkFactory) -> Value {
    let mut list = tools().as_array().cloned().unwrap_or_default();
    if let Ok(mut client) = link() {
        if let Ok(Value::Array(rituals)) = client.call("rituals", json!({})) {
            for r in &rituals {
                if let Some(projected) = projected_ritual_tool(r) {
                    list.push(projected);
                }
            }
        }
    }
    Value::Array(list)
}

/// Preserve the declared result exactly. Execution metadata is separate from task data.
const MAX_COMPACT_RESULT_BYTES: usize = 32 * 1024;

fn slice_utf8(s: &str, offset: usize, limit: usize) -> (usize, usize, Option<usize>, &str) {
    let total = s.len();
    let mut start = offset.min(total);
    while start < total && !s.is_char_boundary(start) {
        start += 1;
    }
    let mut end = start.saturating_add(limit).min(total);
    while end > start && !s.is_char_boundary(end) {
        end -= 1;
    }
    let next = (end < total).then_some(end);
    (start, total, next, &s[start..end])
}

/// A pact call's status with the writes its callee left waiting for the
/// other side's owner: `held` lists their petition ids there.
fn with_remote_holds(mut status: Value) -> Value {
    // Once the call is settled or closed its holds were decided.
    if matches!(status["state"].as_str(), Some("settled" | "accepted" | "rejected" | "closed")) {
        return status;
    }
    let held: Vec<Value> = status["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["data"]["held"].as_array())
        .flatten()
        .map(|h| if h["petition"].is_string() { h["petition"].clone() } else { h.clone() })
        .collect();
    if !held.is_empty() {
        status["held"] = json!(held);
        status["next"] = json!("The callee's run left actions held for approval by its owner. Check again later; do not retry the call.");
    }
    status
}

pub fn compact(d: &Value) -> Value {
    let running = d["status"] != "ended";
    let mana_def = &d["mana"];
    let started = d["started"].as_i64().unwrap_or(0);
    let ended = d["ended"].as_i64().unwrap_or_else(crate::util::now_ms);
    let elapsed_ms = ended.saturating_sub(started).max(0) as u64;
    let cost_used = d["cost_microusd"]
        .as_u64()
        .map(crate::util::fmt_cost_microusd);
    let mana_summary = json!({
        "requests": {
            "used": d["requests"],
            "limit": mana_def.get("requests").cloned().unwrap_or(Value::Null),
        },
        "tokens": {
            "used": d["tokens"],
            "limit": mana_def.get("tokens").cloned().unwrap_or(Value::Null),
        },
        "cost": {
            "used": cost_used,
            "limit": mana_def.get("cost").cloned().unwrap_or(Value::Null),
        },
        "time": {
            "used_ms": elapsed_ms,
            "limit": mana_def.get("time").cloned().unwrap_or(Value::Null),
        },
    });
    let mut out = json!({
        "run_id": d["id"], "ritual": d["ritual"], "version": d["version"], "hash": d["hash"],
        "state": if running { json!("running") } else { d["outcome"].clone() },
        "progress": {"done":d["done"],"total":d["total"]},
        "usage": {"requests":d["requests"],"reported_tokens":d["tokens"]},
        "mana": mana_summary,
        "evidence": {"run_id":d["id"],"access":"get_record(run_id) or summonr record RUN_ID --json"},
    });
    let mut result_truncated = false;
    if !running {
        let serialized = serde_json::to_string(&d["result"]).unwrap_or_default();
        if serialized.len() > MAX_COMPACT_RESULT_BYTES {
            result_truncated = true;
            let (_, total, _, preview) = slice_utf8(&serialized, 0, 1024);
            out["result_truncated"] = json!(true);
            out["result_bytes"] = json!(total);
            out["result_preview"] = json!(preview);
        } else {
            out["result"] = d["result"].clone();
        }
    }
    if !d["error"].is_null() {
        out["error"] = d["error"].clone();
    }
    // So `held` over `abstained` hides nothing, and a loop's abstentions
    // are visible without reading the result.
    if !running {
        out["abstained"] = json!(d["abstained"].as_bool().unwrap_or(false));
        out["held"] = d["held"].as_array().map(|a| json!(a)).unwrap_or(json!([]));
        if d["items"].is_object() {
            out["items"] = d["items"].clone();
        }
    }
    if !d["warnings"].is_null() {
        out["warnings"] = d["warnings"].clone();
    }
    if d["reused"].as_bool() == Some(true) {
        out["reused"] = json!(true);
    }
    if d["effects"].is_array() {
        out["effects"] = d["effects"].clone();
    }
    if d["fences"].as_array().is_some_and(|a| !a.is_empty()) {
        out["fences"] = d["fences"].clone();
    }
    // Task data and historical events cannot establish current approval state.
    out["petitions"] = d["petitions"]
        .as_array()
        .map(|a| json!(a))
        .unwrap_or(json!([]));
    let pending = d["petitions"]
        .as_array()
        .is_some_and(|a| a.iter().any(|p| p["status"] == "pending"));
    let uncertain = d["petitions"]
        .as_array()
        .is_some_and(|a| a.iter().any(|p| p["status"] == "unknown"));
    let fenced_write = d["fences"].as_array().is_some_and(|a| {
        a.iter()
            .any(|f| f["effect"] == "write" && matches!(f["state"].as_str(), Some("dispatched" | "failed")))
    });
    if running {
        out["next"] = json!("Still running. Call check_run with this run_id.");
    } else if pending {
        out["next"] = json!(
            "Actions are held for approval. Tell the user to review them with: summonr petition"
        );
    } else if fenced_write {
        out["next"] = json!(
            "A non-idempotent write is fenced. Ask the user to inspect or reconcile it with: summonr fence list / apply / clear"
        );
    } else if uncertain
        || d["outcome"] == "exhausted"
        || d["outcome"] == "interrupted"
        || d["outcome"] == "unverified"
    {
        out["next"] =
            json!("Inspect partial work and effects with the user; do not rerun automatically.");
    } else if d["outcome"] == "invalid" {
        out["next"] =
            json!("Output did not satisfy contract or verification; inspect error and get_record(run_id).");
    } else if d["outcome"] == "cancelled" {
        out["next"] =
            json!("Run was cancelled; inspect progress and partial effects before retrying.");
    } else if d["outcome"] == "failed" {
        out["next"] =
            json!("Run failed; inspect error and get_record(run_id) before retrying.");
    } else if result_truncated {
        out["next"] = json!(
            "Result exceeds 32 KiB; call get_record(run_id, result_offset=0, result_limit=16384) to page through it."
        );
    }
    out
}

fn is_retryable_code(code: &str) -> bool {
    matches!(
        code,
        "timeout" | "unavailable" | "core_unavailable" | "backend_unavailable"
    )
}

fn failure(e: RpcErr) -> Value {
    let mut out = json!({
        "error": e.code,
        "message": e.message,
        "retryable": is_retryable_code(&e.code),
    });
    if let Some(cmds) = e.data["grant_commands"].as_array() {
        out["user_must_run"] = Value::Array(cmds.clone());
        out["note"] = json!("Only the user can grant these permissions. Show them these commands; do not retry until they confirm.");
    }
    if let Some(pids) = e.data["petitions"].as_array() {
        out["petitions"] = Value::Array(pids.clone());
    }
    if let Some(diags) = e.data.get("diagnostics").filter(|v| !v.is_null()) {
        out["diagnostics"] = diags.clone();
    }
    if let Some(hint) = e.data.get("hint").filter(|v| !v.is_null()) {
        out["hint"] = hint.clone();
    }
    out
}

fn wait(client: &mut dyn CoreLink, id: &str, seconds: u64) -> Result<Value, RpcErr> {
    if seconds == 0 {
        return client.call("get", json!({"summon": id}));
    }
    match client.call(
        "wait",
        json!({"summon": id, "timeout_ms": seconds.min(300) * 1000}),
    ) {
        Err(e) if e.code == "timeout" => client.call("get", json!({"summon": id})),
        other => other,
    }
}

fn valid_ritual_name(target: &str) -> bool {
    !target.is_empty()
        && target
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn invoke_and_wait(client: &mut dyn CoreLink, req: Value, wait_seconds: u64) -> Result<Value, RpcErr> {
    let accepted = client.call("invoke", req)?;
    let id = accepted["summon"].as_str().unwrap_or("").to_string();
    let mut d = wait(client, &id, wait_seconds)?;
    d["warnings"] = accepted["warnings"].clone();
    if accepted["reused"].as_bool() == Some(true) {
        d["reused"] = json!(true);
    }
    Ok(compact(&d))
}

fn call_tool(link: &LinkFactory, name: &str, args: &Value) -> Result<Value, RpcErr> {
    if let Some(target) = name.strip_prefix("ritual_") {
        if !valid_ritual_name(target) || has_forbidden_tool_substring(name) {
            return Err(RpcErr::invalid(format!("unknown tool `{name}`")));
        }
        let inputs = args
            .as_object()
            .cloned()
            .ok_or_else(|| RpcErr::invalid("arguments must be an object"))?;
        let mut client = link()?;
        let Value::Array(rituals) = client.call("rituals", json!({}))? else {
            return Err(RpcErr::invalid("unexpected rituals catalog response from core"));
        };
        if let Some(projected) = rituals
            .iter()
            .find(|r| r["ritual"] == target)
            .and_then(projected_ritual_tool)
        {
            summonr_proto::schema::check(&projected["inputSchema"], args, "arguments")
                .map_err(RpcErr::invalid)?;
        }
        return invoke_and_wait(
            &mut *client,
            json!({
                "target": target,
                "args": inputs,
                "caller": "agent",
                "limits": {},
            }),
            60,
        );
    }
    let catalog = tools();
    let declaration = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .ok_or_else(|| RpcErr::invalid(format!("unknown tool `{name}`")))?;
    summonr_proto::schema::check(&declaration["inputSchema"], args, "arguments")
        .map_err(RpcErr::invalid)?;
    if let Some(target) = args["name"].as_str() {
        if !valid_ritual_name(target) {
            return Err(RpcErr::invalid("use a saved ritual name, not a file path"));
        }
    }
    if name == "drill_ritual" && args.get("ritual").is_some() == args.get("definition").is_some() {
        return Err(RpcErr::invalid(
            "give exactly one of `ritual` (a saved name) or `definition` (a draft)",
        ));
    }
    if name == "drill_ritual" && args.get("definition").is_some() && args.get("version").is_some() {
        return Err(RpcErr::invalid("`version` names a saved ritual's version; a draft has none"));
    }
    if name == "propose_ritual" {
        let def_str = args["definition"]
            .as_str()
            .ok_or_else(|| RpcErr::invalid("definition must be a string"))?;
        if def_str.trim().is_empty() || def_str.len() > MAX_PROPOSAL_DEFINITION_BYTES {
            return Err(RpcErr::invalid(format!(
                "definition must be nonempty and at most {MAX_PROPOSAL_DEFINITION_BYTES} bytes"
            )));
        }
        if let Some(rh) = args.get("revises_hash").filter(|v| !v.is_null()) {
            let s = rh
                .as_str()
                .ok_or_else(|| RpcErr::invalid("revises_hash must be a string"))?;
            if s.trim().is_empty() || s.len() > 128 {
                return Err(RpcErr::invalid(
                    "revises_hash must be nonempty and at most 128 bytes",
                ));
            }
        }
        if let Some(rv) = args.get("revises_version").filter(|v| !v.is_null()) {
            let v = rv
                .as_u64()
                .ok_or_else(|| RpcErr::invalid("revises_version must be an integer >= 1"))?;
            if v == 0 || v > u32::MAX as u64 {
                return Err(RpcErr::invalid("revises_version must be an integer >= 1"));
            }
        }
        let parsed = crate::ritual::parse_file(def_str).map_err(RpcErr::invalid)?;
        if !parsed.bindings.is_empty() {
            return Err(RpcErr::invalid(
                "inline propose_ritual cannot read host binding files",
            ));
        }
    }
    let mut client = link()?;
    let text = |k: &str| args[k].as_str().unwrap_or("").to_string();
    let inputs = args["inputs"].as_object().cloned().unwrap_or_default();
    // Tools take saved names only, so the agent's directory is never needed
    // and is not sent (it would cross the network with `--via`).
    match name {
        "list_rituals" => {
            let list = client.call("rituals", json!({}))?;
            Ok(Value::Array(
                list.as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| json!({"name": r["ritual"], "description": r["description"], "inputs": r["inputs"]}))
                    .collect(),
            ))
        }
        "describe_ritual" => client.call("contract", json!({"name": text("name")})),
        "preview_ritual" => {
            let p = client.call(
                "rehearse",
                json!({"target": text("name"), "args": inputs, "caller": "agent"}),
            )?;
            Ok(json!({
                "ritual": p["ritual"], "inputs": p["inputs"], "mana": p["mana"], "effects": p["effects"],
                "generation_caps": p["generation_caps"],
                "context_windows": p["context_windows"],
                "attunement": p["attunement"],
                "missing_permissions": p["authority"]["missing"], "warnings": p["warnings"],
                "pinned_work": p["pinned_work"], "note": p["note"],
            }))
        }
        "run_ritual" | "simulate_ritual" | "record_ritual" | "replay_ritual" => {
            // `valid_ritual_name` above already rejects paths; only saved names reach here.
            let mut req = json!({
                "target": text("name"),
                "args": inputs,
                "caller": "agent",
                "expected_hash": args["expected_hash"],
                "idempotency_key": args["idempotency_key"],
                "limits": args.get("limits").cloned().unwrap_or(json!({})),
            });
            match name {
                "run_ritual" => {
                    if args["petition_missing"].as_bool() == Some(true) {
                        req["petition_missing"] = json!(true);
                    }
                }
                "simulate_ritual" => {
                    req["simulate"] = json!(true);
                }
                "record_ritual" => {
                    req["cassette_record"] = json!(text("cassette"));
                    if args["simulate"].as_bool() == Some(true) {
                        req["simulate"] = json!(true);
                    }
                }
                "replay_ritual" => {
                    req["cassette_replay"] = json!(text("cassette"));
                    if args["strict"].as_bool() == Some(true) {
                        req["strict"] = json!(true);
                    }
                }
                _ => {}
            }
            invoke_and_wait(
                &mut *client,
                req,
                args["wait_seconds"].as_u64().unwrap_or(60),
            )
        }
        "check_run" => Ok(compact(&wait(
                &mut *client,
            &text("run_id"),
            args["wait_seconds"].as_u64().unwrap_or(0),
        )?)),
        "get_record" => {
            let run_id = text("run_id");
            let after = args["after"].as_u64().unwrap_or(0);
            let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 200);
            let slim = args["slim"].as_bool().unwrap_or(false);
            // As the agent, never the owner: the record an agent reads has
            // what abstained steps said withheld.
            let mut run = client.call("get", json!({"summon": run_id, "caller": "agent"}))?;
            let resolved = run["id"].as_str().unwrap_or(&run_id).to_string();
            let events = client.call(
                "events",
                json!({"summon": resolved, "after": after, "limit": limit, "slim": slim, "caller": "agent"}),
            )?;
            let next_after = events
                .as_array()
                .filter(|arr| arr.len() as u64 == limit)
                .and_then(|arr| arr.last())
                .and_then(|e| e["seq"].as_u64());
            let mut out = json!({
                "events": events,
                "next_after": next_after,
            });
            if args.get("result_offset").is_some() || args.get("result_limit").is_some() {
                let offset = args["result_offset"].as_u64().unwrap_or(0) as usize;
                let rlimit = args["result_limit"].as_u64().unwrap_or(16384).clamp(1, 65536) as usize;
                let serialized = serde_json::to_string(&run["result"]).unwrap_or_default();
                let (start, total, next_offset, chunk) = slice_utf8(&serialized, offset, rlimit);
                if let Some(obj) = run.as_object_mut() {
                    obj.remove("result");
                }
                out["result_page"] = json!({
                    "offset": start,
                    "limit": rlimit,
                    "total_bytes": total,
                    "next_offset": next_offset,
                    "chunk": chunk,
                });
            }
            out["run"] = run;
            Ok(out)
        }
        "stop_run" => client
            .call("cancel", json!({"summon": text("run_id")}))
            .map(|d| json!({"run_id": d["summon"].as_str().unwrap_or(&text("run_id")), "stopping": true})),
        "list_held_actions" => {
            let list = client.call("petitions", json!({"status": "pending"}))?;
            Ok(json!({
                "held": list.as_array().into_iter().flatten().map(|p| json!({
                    "id": p["id"], "ritual": p["ritual"], "action": p["operation"], "arguments": p["arguments"], "because": p["because"],
                    "digest": p["digest"], "unbound": p["unbound"], "requires_unbound": p["requires_unbound"],
                })).collect::<Vec<_>>(),
                "note": "Only the user can approve or deny these: summonr petition permit ID, or summonr petition deny ID. A petition with requires_unbound needs permit ID --unbound.",
            }))
        }
        "explain_held_action" => {
            let mut params = json!({"id": text("petition_id")});
            if let Some(secs) = args.get("timeout_seconds").and_then(Value::as_u64) {
                params["timeout_ms"] = json!(secs.saturating_mul(1000));
            }
            client.call("petition_explain", params)
        }
        "verify_retrieval_shadow" => {
            verify_mcp_retrieval_shadow(
                &text("symbol_id"),
                args.get("expected_status").and_then(Value::as_str).unwrap_or("TRUE"),
                &text("observed_status"),
                args.get("expected_hash").and_then(Value::as_str),
                args.get("observed_hash").and_then(Value::as_str),
            )
        }
        "list_fences" => {
            let list = client.call("fence_list", json!({"summon": args.get("run_id").and_then(Value::as_str)}))?;
            Ok(json!({
                "fences": list,
                "note": "Only the user can reconcile fenced writes: summonr fence apply KEY, or summonr fence clear KEY.",
            }))
        }
        "attune_provider" => client.call("attune.probe", json!({"model": text("model")})),
        // `caller: agent` marks an anonymous agent, which pacts refuse; a
        // familiar's signed request is answered as that familiar instead.
        "list_pacts" => client.call("pact_list", json!({"caller": "agent"})),
        "describe_pact" => client.call("pact_show", json!({"pact": text("pact"), "caller": "agent"})),
        "call_pact" => {
            let started = client.call("pact_call", json!({"pact": text("pact"), "args": inputs, "idempotency_key": args["idempotency_key"], "caller": "agent"}))?;
            let wait_ms = args["wait_seconds"].as_u64().unwrap_or(60).min(300) * 1000;
            let mut status = client.call("pact_call_status", json!({"pact": text("pact"), "call": started["call"], "wait_ms": wait_ms, "caller": "agent"}))?;
            status["note"] = json!("Held actions and acceptance are decided by the owner of this core (summonr petition permit/deny, summonr pact accept/reject).");
            Ok(with_remote_holds(status))
        }
        "check_pact_call" => client
            .call(
                "pact_call_status",
                json!({"pact": text("pact"), "call": args["call"], "wait_ms": args["wait_seconds"].as_u64().unwrap_or(0).min(300) * 1000, "caller": "agent"}),
            )
            .map(with_remote_holds),
        "compile_ritual" => {
            let compiled = client.call("compile", json!({"definition": args["definition"]}))?;
            let mut out = json!({
                "valid": compiled["valid"],
                "language_version": compiled["language_version"],
                "hash": compiled["hash"],
                "effects": compiled["effects"],
                "warnings": compiled["warnings"],
                "return_types": compiled["return_types"],
                "output_schema": compiled["output_schema"],
            });
            if compiled["schema_orders"]
                .as_object()
                .is_some_and(|m| !m.is_empty())
            {
                out["schema_orders"] = compiled["schema_orders"].clone();
            }
            Ok(out)
        }
        "propose_ritual" => {
            let mut req = json!({"definition": args["definition"]});
            if let Some(rh) = args.get("revises_hash").filter(|v| !v.is_null()) {
                req["revises_hash"] = rh.clone();
            }
            if let Some(rv) = args.get("revises_version").filter(|v| !v.is_null()) {
                req["revises_version"] = rv.clone();
            }
            let proposed = client.call("propose_ritual", req)?;
            let mut out = json!({
                "id": proposed["id"],
                "name": proposed["name"],
                "hash": proposed["hash"],
                "status": proposed["status"],
            });
            for key in ["revises", "kind", "proof_summary"] {
                if let Some(v) = proposed.get(key).filter(|v| !v.is_null()) {
                    out[key] = v.clone();
                }
            }
            Ok(out)
        }
        "transmutation_candidates" => {
            let mut req = json!({});
            if let Some(r) = args.get("ritual").and_then(Value::as_str) {
                if !valid_ritual_name(r) {
                    return Err(RpcErr::invalid("use a saved ritual name, not a file path"));
                }
                req["ritual"] = json!(r);
            }
            if let Some(m) = args.get("min_runs").and_then(Value::as_u64) {
                req["min_runs"] = json!(m);
            }
            client.call("transmutation_candidates", req)
        }
        "learn_cantrip" => client.call("cantrip_learn", json!({"definition": text("definition")})),
        "list_cantrips" => client.call("cantrip_list", json!({})),
        "cast_cantrip" => client.call("cantrip_cast", json!({"name": text("name"), "args": inputs})),
        "forget_cantrip" => client.call("cantrip_forget", json!({"name": text("name")})),
        "drill_ritual" if args.get("definition").is_some() => client.call(
            "drill_draft",
            json!({"definition": args["definition"], "cases": args["cases"]}),
        ),
        "drill_ritual" => {
            let target = text("ritual");
            if !valid_ritual_name(&target) {
                return Err(RpcErr::invalid("use a saved ritual name, not a file path"));
            }
            client.call(
                "drill_inline",
                json!({
                    "ritual": target,
                    "version": args.get("version").cloned().unwrap_or(Value::Null),
                    "cases": args["cases"],
                    "caller": "agent",
                }),
            )
        }
        other => Err(RpcErr::invalid(format!("unknown tool `{other}`"))),
    }
}

/// Handle one JSON-RPC message. Notifications produce no reply.
pub fn handle(link: &LinkFactory, req: &Value) -> Option<Value> {
    handle_mcp(link, req, false)
}

fn handle_mcp(link: &LinkFactory, req: &Value, anonymous: bool) -> Option<Value> {
    if req.is_array() {
        return Some(json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": {
                "code": -32600,
                "message": "Invalid Request: JSON-RPC batch arrays are not supported"
            }
        }));
    }
    if !req.is_object() || req.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        return Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32600,
                "message": "Invalid Request: missing or unsupported `jsonrpc` version (expected \"2.0\")"
            }
        }));
    }
    let id = req.get("id").cloned()?;
    let reply = |result: Value| Some(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    match req["method"].as_str().unwrap_or("") {
        "initialize" => {
            let asked = req["params"]["protocolVersion"].as_str().unwrap_or("");
            let version = if VERSIONS.contains(&asked) {
                asked
            } else {
                VERSIONS[0]
            };
            reply(json!({
                "protocolVersion": version,
                "capabilities": {
                    "tools": {},
                    "experimental": {
                        "summonr": {
                            "protocol": "mcp",
                            "version": env!("CARGO_PKG_VERSION"),
                            "controls": ["expected_hash", "idempotency_key", "limits", "wait_seconds"],
                            "features": [
                                "projected_ritual_tools",
                                "get_record_pagination",
                                "compile_ritual",
                                "propose_ritual",
                                "drill_ritual",
                                "simulate_ritual",
                                "record_ritual",
                                "replay_ritual",
                                "schema_defs",
                                "list_fences",
                                "petition_missing",
                                "retryable_errors"
                            ]
                        }
                    }
                },
                "serverInfo": {"name": "summonr", "version": env!("CARGO_PKG_VERSION")},
                "instructions": INSTRUCTIONS,
            }))
        }
        "ping" => reply(json!({})),
        "tools/list" => reply(json!({"tools": tools_for(link)})),
        "tools/call" => {
            let name = req["params"]["name"].as_str().unwrap_or("");
            let result = if anonymous && name == "attune_provider" {
                Err(RpcErr::new("not_authorized", 4, "attune_provider requires an owner session or an authorized familiar"))
            } else {
                call_tool(link, name, &req["params"]["arguments"])
            };
            let (body, is_error) = match result {
                Ok(v) => (v, false),
                Err(e) => (failure(e), true),
            };
            let structured = if body.is_object() {
                body.clone()
            } else {
                json!({"items":body})
            };
            reply(
                json!({"content": [{"type": "text", "text": structured.to_string()}], "structuredContent":structured, "isError": is_error}),
            )
        }
        other => Some(
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("method `{other}` is not supported")}}),
        ),
    }
}

/// Which clauses each MCP transport accepts. The secret-URL HTTP server is
/// always the anonymous agent, so it refuses a name rather than ignore it.
pub fn transport_clauses(transport: Option<&str>, name: Option<&str>, via: Option<&str>, socket: Option<&str>) -> Result<(), String> {
    if transport == Some("http") && (name.is_some() || via.is_some() || socket.is_some()) {
        return Err("`mcp http` serves the anonymous agent and takes no name, via, or socket; for familiars use `summonr mcp --socket PATH` (separate OS user) or `summonr listen` + `summonr mcp --name NAME --via PEER`".into());
    }
    if socket.is_some() && via.is_some() {
        return Err("`--socket` cannot be combined with `--via`".into());
    }
    if via.is_some() && name.is_none() {
        return Err("via needs a familiar: give `as NAME` (--name NAME) too".into());
    }
    Ok(())
}

/// At most this many tool calls run at once on one stdio connection.
pub const MAX_CONCURRENT_CALLS: usize = 8;

/// The output stream, shared by workers; each reply is written whole under the lock.
type Shared = Arc<Mutex<Box<dyn Write + Send>>>;

fn emit(out: &Shared, reply: &Value) -> bool {
    let mut o = out.lock().unwrap();
    writeln!(o, "{reply}").and_then(|_| o.flush()).is_ok()
}

/// Run one tool call on a worker: its slot is released and its caller answered
/// even if the handler panics.
fn answer_call(out: &Shared, in_flight: &AtomicUsize, id: Value, call: impl FnOnce() -> Option<Value>) {
    struct Release<'a>(&'a AtomicUsize);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let _slot = Release(in_flight);
    let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)).unwrap_or_else(|_| {
        Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": "internal error while handling this tool call"}}))
    });
    if let Some(r) = reply {
        emit(out, &r);
    }
}

/// Newline-delimited JSON-RPC on stdin and stdout.
pub fn stdio(link: &LinkFactory) -> i32 {
    let out: Shared = Arc::new(Mutex::new(Box::new(std::io::stdout())));
    serve_lines(link, std::io::stdin().lock(), out)
}

/// Serve requests line by line. Tool calls run on worker threads, so a call
/// that waits (`run_ritual`) never blocks `stop_run` or `check_run`; replies
/// are written in completion order and correlated by id.
pub fn serve_lines<R: BufRead>(link: &LinkFactory, mut input: R, out: Shared) -> i32 {
    let in_flight = Arc::new(AtomicUsize::new(0));
    let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();
    use summonr_proto::ipc_frame::MAX_FRAME;
    let mut exit = 0;
    loop {
        // Reserve room for CRLF. Terminate on oversize rather than parsing
        // the remaining bytes of the same message as another request.
        let mut line = Vec::new();
        match input
            .by_ref()
            .take(MAX_FRAME as u64 + 2)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => break,
            Err(_) => {
                exit = 2;
                break;
            }
            Ok(_) => {}
        }
        if line.last() == Some(&b'\n') {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
        }
        if line.len() > MAX_FRAME {
            let reply = json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"frame too large"}});
            emit(&out, &reply);
            exit = 2;
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let req = match serde_json::from_slice::<Value>(&line) {
            Ok(req) => req,
            Err(e) => {
                let reply = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}});
                if !emit(&out, &reply) {
                    break;
                }
                continue;
            }
        };
        workers.retain(|w| !w.is_finished());
        if req["method"] == "tools/call" && req.get("id").is_some() {
            if in_flight.load(Ordering::SeqCst) >= MAX_CONCURRENT_CALLS {
                let reply = json!({"jsonrpc": "2.0", "id": req["id"], "error": {"code": -32000,
                    "message": format!("server busy: {MAX_CONCURRENT_CALLS} tool calls in flight; retry when one finishes")}});
                if !emit(&out, &reply) {
                    break;
                }
                continue;
            }
            in_flight.fetch_add(1, Ordering::SeqCst);
            let (link, out, count) = (link.clone(), out.clone(), in_flight.clone());
            workers.push(std::thread::spawn(move || {
                let id = req["id"].clone();
                answer_call(&out, &count, id, || handle(&link, &req));
            }));
            continue;
        }
        if let Some(r) = handle(link, &req) {
            if !emit(&out, &r) {
                break;
            }
        }
    }
    // Let in-flight calls finish and answer before exiting.
    for w in workers {
        let _ = w.join();
    }
    exit
}

/// Maximum number of JSON-RPC requests accepted in a single HTTP batch array.
pub const MAX_HTTP_BATCH_SIZE: usize = 32;

fn read_existing_token(file: &std::path::Path) -> Result<Option<String>, String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    let f = match opts.open(file) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "MCP token file {} cannot be opened safely: {e}",
                file.display()
            ));
        }
    };
    let meta = f
        .metadata()
        .map_err(|e| format!("cannot stat MCP token file {}: {e}", file.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!(
            "MCP token path {} is not a regular file",
            file.display()
        ));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "MCP token file {} is readable by other users; run `chmod 600 {}`",
            file.display(),
            file.display()
        ));
    }
    let mut t = String::new();
    f.take(4096)
        .read_to_string(&mut t)
        .map_err(|e| format!("cannot read MCP token file {}: {e}", file.display()))?;
    let trimmed = t.trim();
    if trimmed.len() >= 32 {
        Ok(Some(trimmed.to_string()))
    } else {
        Err("invalid or incomplete MCP credential; repair it explicitly".into())
    }
}

/// The secret path segment that stands in for a credential. Clients that can
/// only be given a URL (no custom headers) can still be kept out.
pub fn token(paths: &Paths) -> Result<String, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = paths.config.join("mcp_token");
    if let Some(existing) = read_existing_token(&file)? {
        return Ok(existing);
    }
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("cannot read random bytes: {e}"))?;
    let t: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    crate::util::ensure_private_dir(&paths.config)?;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&file)
    {
        Ok(mut f) => {
            f.write_all(t.as_bytes()).map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return read_existing_token(&file)?.ok_or_else(|| {
                "invalid or incomplete MCP credential; repair it explicitly".to_string()
            });
        }
        Err(e) => return Err(e.to_string()),
    }
    Ok(t)
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    let tag = ring::hmac::sign(&k, msg);
    tag.as_ref().try_into().expect("HMAC-SHA256 is 32 bytes")
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s.trim_end_matches('='))
        .ok()
}

/// Validate an OAuth 2.1 `Authorization: Bearer <jwt>` header against `cfg`.
/// Returns `Ok(())` or `Err((http_status, oauth_error_code, description))`.
fn verify_bearer_jwt(
    auth_header: Option<&str>,
    cfg: &crate::util::McpAuthConfig,
    now_secs: u64,
) -> Result<(), (&'static str, &'static str, &'static str)> {
    let raw = auth_header
        .and_then(|h| {
            let mut parts = h.splitn(2, ' ');
            let scheme = parts.next()?;
            let tok = parts.next()?.trim();
            if scheme.eq_ignore_ascii_case("bearer") && !tok.is_empty() {
                Some(tok)
            } else {
                None
            }
        })
        .ok_or(("401 Unauthorized", "invalid_token", "missing Bearer token"))?;

    let mut segs = raw.split('.');
    let (Some(h_b64), Some(p_b64), Some(s_b64), None) =
        (segs.next(), segs.next(), segs.next(), segs.next())
    else {
        return Err(("401 Unauthorized", "invalid_token", "malformed JWT"));
    };
    let signing_input = format!("{h_b64}.{p_b64}");

    let hdr_bytes = b64url_decode(h_b64)
        .ok_or(("401 Unauthorized", "invalid_token", "invalid JWT header"))?;
    let hdr: Value = serde_json::from_slice(&hdr_bytes)
        .map_err(|_| ("401 Unauthorized", "invalid_token", "invalid JWT header JSON"))?;
    let alg = hdr["alg"]
        .as_str()
        .ok_or(("401 Unauthorized", "invalid_token", "missing JWT alg"))?;
    let sig = b64url_decode(s_b64)
        .ok_or(("401 Unauthorized", "invalid_token", "invalid JWT signature"))?;

    let expected_alg = match (cfg.public_key.as_deref(), cfg.hs256_secret_env.as_deref()) {
        (Some(_), Some(_)) => {
            return Err((
                "401 Unauthorized",
                "invalid_token",
                "ambiguous JWT algorithm configuration",
            ));
        }
        (Some(_), None) => "EdDSA",
        (None, Some(_)) => "HS256",
        (None, None) => {
            return Err((
                "401 Unauthorized",
                "invalid_token",
                "no JWT verification key configured",
            ));
        }
    };
    if alg != expected_alg {
        return Err(("401 Unauthorized", "invalid_token", "JWT algorithm mismatch"));
    }

    let sig_ok = match expected_alg {
        "EdDSA" => cfg
            .public_key
            .as_deref()
            .and_then(|pk| crate::keys::PublicKey::parse(pk).ok())
            .is_some_and(|pk| pk.verify(b"", signing_input.as_bytes(), &sig)),
        "HS256" => cfg
            .hs256_secret_env
            .as_deref()
            .and_then(|env_name| std::env::var(env_name).ok())
            .filter(|secret| !secret.is_empty())
            .is_some_and(|secret| {
                let expected = hmac_sha256(secret.as_bytes(), signing_input.as_bytes());
                ct_eq(&expected, &sig)
            }),
        _ => false,
    };
    if !sig_ok {
        return Err(("401 Unauthorized", "invalid_token", "JWT signature invalid"));
    }

    let payload_bytes = b64url_decode(p_b64)
        .ok_or(("401 Unauthorized", "invalid_token", "invalid JWT payload"))?;
    let claims: Value = serde_json::from_slice(&payload_bytes)
        .map_err(|_| ("401 Unauthorized", "invalid_token", "invalid JWT payload JSON"))?;

    if claims["iss"].as_str() != Some(cfg.issuer.as_str()) {
        return Err(("401 Unauthorized", "invalid_token", "issuer mismatch"));
    }
    let aud_ok = match &claims["aud"] {
        Value::String(s) => s == &cfg.audience,
        Value::Array(arr) => arr.iter().any(|v| v.as_str() == Some(cfg.audience.as_str())),
        _ => false,
    };
    if !aud_ok {
        return Err(("401 Unauthorized", "invalid_token", "audience mismatch"));
    }
    let exp = claims["exp"]
        .as_u64()
        .ok_or(("401 Unauthorized", "invalid_token", "missing exp claim"))?;
    if now_secs > exp.saturating_add(cfg.clock_skew_secs) {
        return Err(("401 Unauthorized", "invalid_token", "token expired"));
    }
    if let Some(nbf_val) = claims.get("nbf") {
        let nbf = nbf_val
            .as_u64()
            .ok_or(("401 Unauthorized", "invalid_token", "invalid nbf claim"))?;
        if now_secs.saturating_add(cfg.clock_skew_secs) < nbf {
            return Err(("401 Unauthorized", "invalid_token", "token not yet valid"));
        }
    }

    if !cfg.required_scopes.is_empty() {
        let mut granted: Vec<&str> = Vec::new();
        if let Some(s) = claims["scope"].as_str() {
            granted.extend(s.split_whitespace());
        }
        if let Some(arr) = claims["scp"].as_array() {
            granted.extend(arr.iter().filter_map(Value::as_str));
        }
        if !cfg
            .required_scopes
            .iter()
            .all(|req| granted.contains(&req.as_str()))
        {
            return Err(("403 Forbidden", "insufficient_scope", "missing required scope"));
        }
    }
    Ok(())
}

fn host_allowed(
    host: &str,
    local: Option<std::net::SocketAddr>,
    auth: Option<&crate::util::McpAuthConfig>,
    allowed_hosts: &[String],
) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    let strip_port = |s: &str| -> String {
        if let Some(rest) = s.strip_prefix('[') {
            rest.split(']').next().unwrap_or(s).to_string()
        } else {
            s.split(':').next().unwrap_or(s).to_string()
        }
    };
    let h_bare = strip_port(&h);
    if let Some(a) = local {
        if h == a.to_string().to_ascii_lowercase() || h_bare == a.ip().to_string().to_ascii_lowercase() {
            return true;
        }
        if a.ip().is_loopback()
            && matches!(h_bare.as_str(), "localhost" | "127.0.0.1" | "::1")
        {
            return true;
        }
    }
    if let Some(cfg) = auth {
        if let Ok(u) = url::Url::parse(&cfg.audience) {
            if let Some(aud_host) = u.host_str() {
                let aud_bare = aud_host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
                if h_bare == aud_bare {
                    return true;
                }
            }
        }
    }
    allowed_hosts.iter().any(|entry| {
        let e = entry.trim().to_ascii_lowercase();
        !e.is_empty() && (h == e || h_bare == strip_port(&e))
    })
}

fn verify_bearer_jwt_with_clock(
    auth_header: Option<&str>,
    cfg: &crate::util::McpAuthConfig,
    now_secs: Result<u64, ()>,
) -> Result<(), (&'static str, &'static str, &'static str)> {
    let now = now_secs.map_err(|()| {
        (
            "500 Internal Server Error",
            "server_error",
            "system clock unavailable",
        )
    })?;
    verify_bearer_jwt(auth_header, cfg, now)
}

fn handle_mcp_bounded(
    link: &LinkFactory,
    req: &Value,
    remote: bool,
    in_flight: &AtomicUsize,
) -> Option<Value> {
    if req["method"] == "tools/call" {
        loop {
            let cur = in_flight.load(Ordering::SeqCst);
            if cur >= MAX_CONCURRENT_CALLS {
                return req.get("id").cloned().map(|id| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32000,
                            "message": format!("server busy: {MAX_CONCURRENT_CALLS} tool calls in flight; retry when one finishes")
                        }
                    })
                });
            }
            if in_flight
                .compare_exchange_weak(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                break;
            }
        }
        struct Release<'a>(&'a AtomicUsize);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _slot = Release(in_flight);
        return handle_mcp(link, req, remote);
    }
    handle_mcp(link, req, remote)
}

#[cfg(test)]
fn serve_connection(
    stream: crate::tls::NetStream,
    local: Option<std::net::SocketAddr>,
    link: LinkFactory,
    path: String,
    auth: Option<std::sync::Arc<crate::util::McpAuthConfig>>,
) {
    serve_connection_with_hosts(
        stream,
        local,
        link,
        path,
        auth,
        std::sync::Arc::new(Vec::new()),
        crate::listen::REQUEST_DEADLINE,
        Arc::new(AtomicUsize::new(0)),
    );
}

#[cfg(test)]
fn serve_connection_with_deadline(
    stream: crate::tls::NetStream,
    local: Option<std::net::SocketAddr>,
    link: LinkFactory,
    path: String,
    auth: Option<std::sync::Arc<crate::util::McpAuthConfig>>,
    request_deadline: Duration,
) {
    serve_connection_with_hosts(
        stream,
        local,
        link,
        path,
        auth,
        std::sync::Arc::new(Vec::new()),
        request_deadline,
        Arc::new(AtomicUsize::new(0)),
    );
}

#[allow(clippy::too_many_arguments)]
fn serve_connection_with_hosts(
    stream: crate::tls::NetStream,
    local: Option<std::net::SocketAddr>,
    link: LinkFactory,
    path: String,
    auth: Option<std::sync::Arc<crate::util::McpAuthConfig>>,
    allowed_hosts: std::sync::Arc<Vec<String>>,
    request_deadline: Duration,
    in_flight: Arc<AtomicUsize>,
) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let mut reader = BufReader::new(crate::listen::Deadline {
        stream,
        until: std::time::Instant::now() + request_deadline,
    });
    loop {
        reader.get_mut().until = std::time::Instant::now() + request_deadline;
        let Some(head) = crate::listen::read_http_head(&mut reader) else {
            return;
        };
        let host_ok = head
            .host
            .as_deref()
            .is_some_and(|v| host_allowed(v, local, auth.as_deref(), &allowed_hosts));
        if head.invalid || !host_ok {
            let body = if !host_ok {
                b"{\"error\":\"invalid Host header\"}" as &[u8]
            } else {
                b"{\"error\":\"bad request\"}"
            };
            let _ = crate::listen::write_json_response(
                &mut reader.get_mut().stream,
                "400 Bad Request",
                body,
                "Connection: close\r\n",
            );
            return;
        }
        let req_path = head.target.split('?').next().unwrap_or("");
        let is_metadata = auth.is_some() && req_path == "/.well-known/oauth-protected-resource";
        let is_mcp_path =
            ct_eq(req_path.as_bytes(), path.as_bytes()) || (auth.is_some() && req_path == "/mcp");
        // Check browser origin, route, and auth BEFORE allocating or reading any body.
        if head.has_origin {
            let _ = crate::listen::write_json_response(
                &mut reader.get_mut().stream,
                "403 Forbidden",
                b"{\"error\":\"browser requests are refused\"}",
                "Connection: close\r\n",
            );
            return;
        }
        if is_metadata {
            let out_stream = &mut reader.get_mut().stream;
            let sent = match head.method.as_str() {
                "GET" => {
                    let cfg = auth.as_ref().unwrap();
                    let meta = json!({
                        "resource": cfg.audience,
                        "authorization_servers": cfg.authorization_servers,
                        "scopes_supported": cfg.required_scopes,
                        "bearer_methods_supported": ["header"],
                    });
                    crate::listen::write_json_response(out_stream, "200 OK", meta.to_string().as_bytes(), "")
                }
                _ => crate::listen::write_json_response(out_stream, "405 Method Not Allowed", b"", "Allow: GET\r\n"),
            };
            if sent.is_err() {
                return;
            }
            continue;
        }
        if !is_mcp_path {
            let _ = crate::listen::write_json_response(
                &mut reader.get_mut().stream,
                "404 Not Found",
                b"{\"error\":\"not found\"}",
                "Connection: close\r\n",
            );
            return;
        }
        let auth_err = auth.as_ref().and_then(|cfg| {
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .map_err(|_| ());
            verify_bearer_jwt_with_clock(head.authorization.as_deref(), cfg, now_secs).err()
        });
        if let Some((status, code, desc)) = auth_err {
            let hdr = format!(
                "Connection: close\r\nWWW-Authenticate: Bearer resource_metadata=\"/.well-known/oauth-protected-resource\", error=\"{code}\", error_description=\"{desc}\"\r\n"
            );
            let body = json!({"error": code, "error_description": desc}).to_string();
            let _ = crate::listen::write_json_response(&mut reader.get_mut().stream, status, body.as_bytes(), &hdr);
            return;
        }
        if head.method != "POST" {
            let out_stream = &mut reader.get_mut().stream;
            let sent = match head.method.as_str() {
                "DELETE" => crate::listen::write_json_response(out_stream, "200 OK", b"{}", ""),
                // No server-initiated stream is offered (GET and other methods return 405).
                _ => crate::listen::write_json_response(
                    out_stream,
                    "405 Method Not Allowed",
                    b"",
                    "Allow: POST, DELETE\r\n",
                ),
            };
            if sent.is_err() {
                return;
            }
            continue;
        }
        let Some(length) = head.content_length else {
            let _ = crate::listen::write_json_response(
                &mut reader.get_mut().stream,
                "411 Length Required",
                b"{\"error\":\"Content-Length header is required\"}",
                "Connection: close\r\n",
            );
            return;
        };
        if length > 8 * 1024 * 1024 {
            let _ = crate::listen::write_json_response(
                &mut reader.get_mut().stream,
                "413 Payload Too Large",
                b"{}",
                "Connection: close\r\n",
            );
            return;
        }
        let Some(body) = crate::listen::read_http_body(&mut reader, length) else {
            return;
        };
        let out_stream = &mut reader.get_mut().stream;
        let sent = match serde_json::from_slice::<Value>(&body) {
            Ok(Value::Array(batch)) => {
                if batch.is_empty() {
                    let err = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "empty JSON-RPC batch"}});
                    crate::listen::write_json_response(
                        out_stream,
                        "400 Bad Request",
                        err.to_string().as_bytes(),
                        "",
                    )
                } else if batch.len() > MAX_HTTP_BATCH_SIZE {
                    let err = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": format!("JSON-RPC batch too large (max {MAX_HTTP_BATCH_SIZE})")}});
                    crate::listen::write_json_response(
                        out_stream,
                        "400 Bad Request",
                        err.to_string().as_bytes(),
                        "",
                    )
                } else {
                    let replies: Vec<Value> = batch
                        .iter()
                        .filter_map(|r| handle_mcp_bounded(&link, r, true, &in_flight))
                        .collect();
                    if replies.is_empty() {
                        crate::listen::write_json_response(out_stream, "202 Accepted", b"", "")
                    } else {
                        crate::listen::write_json_response(
                            out_stream,
                            "200 OK",
                            Value::Array(replies).to_string().as_bytes(),
                            "",
                        )
                    }
                }
            }
            Ok(req) => match handle_mcp_bounded(&link, &req, true, &in_flight) {
                Some(r) => crate::listen::write_json_response(out_stream, "200 OK", r.to_string().as_bytes(), ""),
                None => crate::listen::write_json_response(out_stream, "202 Accepted", b"", ""),
            },
            Err(e) => {
                let err = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}});
                crate::listen::write_json_response(
                    out_stream,
                    "400 Bad Request",
                    err.to_string().as_bytes(),
                    "",
                )
            }
        };
        if sent.is_err() {
            return;
        }
    }
}

/// Self-auditing retrieval shadow verifier (Roadmap #3, Marain v0.3 #5).
/// Emits strictly symbolic errors with zero phrase-shaped natural-language hints.
pub(crate) fn verify_mcp_retrieval_shadow(
    symbol_id: &str,
    expected_status: &str,
    observed_status: &str,
    expected_hash: Option<&str>,
    observed_hash: Option<&str>,
) -> Result<Value, RpcErr> {
    if symbol_id.trim().is_empty() {
        return Err(RpcErr::invalid("@err(code=SYMBOL_EMPTY)"));
    }
    if observed_status != expected_status {
        return Err(RpcErr::conflict(format!(
            "@err(code=SHADOW_STATUS_MISMATCH,sym={symbol_id},expected={expected_status},actual={observed_status})"
        )));
    }
    if let Some(exp) = expected_hash {
        match observed_hash {
            Some(obs) if obs == exp => {}
            Some(obs) => {
                return Err(RpcErr::conflict(format!(
                    "@err(code=SHADOW_HASH_MISMATCH,sym={symbol_id},expected={exp},actual={obs})"
                )));
            }
            None => {
                return Err(RpcErr::conflict(format!(
                    "@err(code=SHADOW_HASH_MISSING,sym={symbol_id},expected={exp})"
                )));
            }
        }
    }
    Ok(json!({
        "status": "ok",
        "symbol_id": symbol_id,
        "verified_status": observed_status,
        "hash_verified": expected_hash.is_some(),
    }))
}

fn format_http_startup_banner(
    scheme: &str,
    addr: &str,
    token_file: &std::path::Path,
    has_auth: bool,
) -> String {
    let mut lines = vec!["Summonr MCP server (Streamable HTTP)".to_string()];
    if has_auth {
        lines.push(format!("  url   {scheme}://{addr}/mcp"));
        lines.push(format!(
            "  auth  OAuth 2.1 Bearer JWT required; metadata at {scheme}://{addr}/.well-known/oauth-protected-resource"
        ));
    } else {
        lines.push(format!("  url   {scheme}://{addr}/mcp/<token>"));
        lines.push(format!(
            "  token stored in {} (omitted from stdout)",
            token_file.display()
        ));
        lines.push(
            "  The token in the URL is a secret. Anyone who can reach this address and knows it can run your rituals.".to_string(),
        );
    }
    lines.push(
        "  Every caller here is the same anonymous agent. To give agents their own identities, use `summonr listen` with familiars (see the Identity page of the book).".to_string(),
    );
    lines.push(
        "  Callers can discover, preview, run, check and stop. They cannot grant authority or approve held actions.".to_string(),
    );
    lines.join("\n")
}

/// Streamable HTTP on `addr`, at a path that includes the secret token
/// (or `/mcp` when `mcp_auth` OAuth 2.1 Bearer JWT verification is configured).
pub fn http(paths: &Paths, addr: &str) -> i32 {
    let cfg = match crate::util::load_config(paths) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("summonr mcp: {e}");
            return 2;
        }
    };
    let auth = cfg.mcp_auth.map(std::sync::Arc::new);
    let allowed_hosts = std::sync::Arc::new(cfg.mcp_allowed_hosts);
    let tls = match cfg.tls {
        Some(ref t) => match crate::tls::load_server_config(&t.cert, &t.key) {
            Ok(sc) => Some(sc),
            Err(e) => {
                eprintln!("summonr mcp: {e}");
                return 2;
            }
        },
        None => None,
    };
    if let Err(e) = crate::tls::require_tls_for_bind_addr(addr, tls.is_some()) {
        eprintln!("summonr mcp: {e}");
        return 2;
    }
    let token = match token(paths) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("summonr mcp: {e}");
            return 1;
        }
    };
    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("summonr mcp: cannot listen on {addr}: {e}");
            return 8;
        }
    };
    if let Err(e) = crate::tls::require_tls_for_listener(&listener, addr, tls.is_some()) {
        eprintln!("summonr mcp: {e}");
        return 2;
    }
    let scheme = if tls.is_some() { "https" } else { "http" };
    let path = format!("/mcp/{token}");
    let token_file = paths.config.join("mcp_token");
    println!(
        "{}",
        format_http_startup_banner(scheme, addr, &token_file, auth.is_some())
    );
    let link = crate::link::factory(paths, None, None).expect("an unsigned link always builds");
    let in_flight = Arc::new(AtomicUsize::new(0));
    crate::listen::serve_tcp(listener, tls, crate::listen::REQUEST_DEADLINE, move |net, local| {
        serve_connection_with_hosts(
            net,
            local,
            link.clone(),
            path.clone(),
            auth.clone(),
            allowed_hosts.clone(),
            crate::listen::REQUEST_DEADLINE,
            in_flight.clone(),
        );
    });
    0
}

#[cfg(test)]
#[path = "mcp_tests.rs"]
mod tests;
