//! Export Summonr run records (or historical run ensembles) as `scry-trace/1`
//! JSON documents for Scry's 4D trace lens and Ashby Phase-Space floor.

use crate::cli;
use crate::grammar::Op;
use crate::rpc::{self, RpcErr};
use crate::{finish, s};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) fn scry_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
    // Ensemble mode: no positional run ID and `--out DIR` (or `--limit N`).
    if op.positionals.is_empty() {
        let Some(out_dir) = op.out.as_deref() else {
            let err = RpcErr::syntax(
                "use: scry SUMMON|last [--out FILE]  or  scry --out DIR [--limit N]",
            );
            return finish(Err(err), json_out, |_| {});
        };
        let limit = op.limit.unwrap_or(40).clamp(1, 1000);
        let res = export_ensemble(client, Path::new(out_dir), limit);
        return finish(res, json_out, |d| {
            println!(
                "Exported {} scry-trace/1 file(s) to {}",
                d["count"].as_u64().unwrap_or(0),
                s(d, "dir")
            );
        });
    }

    let id_arg = op.positionals[0].clone();
    let res = fetch_and_build_trace(client, &id_arg);
    match (&op.out, res) {
        (Some(out_path), Ok(trace)) => {
            let write_res = write_trace_file(Path::new(out_path), &trace).map(|()| {
                json!({
                    "format": "scry-trace/1",
                    "path": out_path,
                    "title": trace["title"],
                    "status": trace["status"],
                    "nodes": trace["nodes"].as_array().map_or(0, Vec::len),
                    "outposts": trace["outposts"].as_array().map_or(0, Vec::len),
                    "links": trace["links"].as_array().map_or(0, Vec::len),
                })
            });
            finish(write_res, json_out, |d| {
                println!(
                    "Wrote {} ({} nodes, {} outposts) -> {}",
                    s(d, "title"),
                    d["nodes"],
                    d["outposts"],
                    s(d, "path")
                );
            })
        }
        (None, Ok(trace)) => {
            // Raw scry-trace/1 JSON on stdout so `summonr scry last > trace.json`
            // and `summonr scry last | scry dom trace -` work directly.
            println!(
                "{}",
                serde_json::to_string_pretty(&trace).unwrap_or_else(|_| trace.to_string())
            );
            0
        }
        (_, Err(err)) => finish(Err(err), json_out, |_| {}),
    }
}

fn export_ensemble(client: &mut rpc::Client, dir: &Path, limit: u32) -> Result<Value, RpcErr> {
    std::fs::create_dir_all(dir)
        .map_err(|e| RpcErr::new("io_error", 1, format!("create {}: {e}", dir.display())))?;
    let ended = client.call("list", json!({"scope": "ended", "limit": limit}))?;
    let rows = ended.as_array().cloned().unwrap_or_default();
    let mut written = Vec::new();
    for row in &rows {
        let id = s(row, "id");
        if id.is_empty() {
            continue;
        }
        let trace = fetch_and_build_trace(client, id)?;
        let file = dir.join(format!("{id}.scry-trace.json"));
        write_trace_file(&file, &trace)?;
        written.push(file.display().to_string());
    }
    Ok(json!({
        "format": "scry-trace/1",
        "dir": dir.display().to_string(),
        "count": written.len(),
        "files": written,
    }))
}

fn write_trace_file(path: &Path, trace: &Value) -> Result<(), RpcErr> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| RpcErr::new("io_error", 1, format!("create {}: {e}", parent.display())))?;
    }
    let text = serde_json::to_string_pretty(trace)
        .map_err(|e| RpcErr::new("encode_error", 1, e.to_string()))?;
    std::fs::write(path, format!("{text}\n"))
        .map_err(|e| RpcErr::new("io_error", 1, format!("write {}: {e}", path.display())))
}

fn fetch_and_build_trace(client: &mut rpc::Client, id_arg: &str) -> Result<Value, RpcErr> {
    let id = cli::invoke::resolve_run(client, id_arg)?;
    let record = client.call("get", json!({"summon": id}))?;
    let resolved = s(&record, "id").to_string();
    let events = client
        .call("events", json!({"summon": resolved, "slim": false, "limit": 5000}))?
        .as_array()
        .cloned()
        .unwrap_or_default();
    let children = match client.call("list", json!({"scope": "children", "summon": resolved})) {
        Ok(v) => v.as_array().cloned().unwrap_or_default(),
        Err(e) if e.code == "not_authorized" => Vec::new(),
        Err(e) => return Err(e),
    };
    let petitions = client
        .call("petitions", json!({"status": "all", "summon": resolved}))?
        .as_array()
        .cloned()
        .unwrap_or_default();
    Ok(build_scry_trace(&record, &events, &children, &petitions))
}

/// Convert a Summonr run record, its events, child summons, and petitions into
/// a `scry-trace/1` JSON document consumable by `scry` / `scry dom trace`.
pub(crate) fn build_scry_trace(
    record: &Value,
    events: &[Value],
    children: &[Value],
    petitions: &[Value],
) -> Value {
    let id = s(record, "id");
    let ritual = s(record, "ritual");
    let version = record["version"].as_u64().unwrap_or(0);
    let outcome = record["outcome"].as_str().unwrap_or(s(record, "status"));
    let requests = record["requests"].as_u64().unwrap_or(0);
    let tokens = record["tokens"].as_u64().unwrap_or(0);
    let has_pending_petition = petitions
        .iter()
        .any(|p| p["status"].as_str() == Some("pending"));

    let status = match outcome {
        "returned" if !has_pending_petition => "proved",
        "held" => "held",
        "returned" if has_pending_petition => "held",
        "abstained" => "abstained",
        other if !other.is_empty() => other,
        _ => "running",
    };

    let mut outposts: Vec<Value> = Vec::new();
    let mut outpost_ids: BTreeMap<String, String> = BTreeMap::new();
    let mut ensure_outpost = |key: &str, label: &str, library: &str| -> String {
        if let Some(existing) = outpost_ids.get(key) {
            return existing.clone();
        }
        let oid = format!("op_{}", outposts.len());
        outpost_ids.insert(key.to_string(), oid.clone());
        outposts.push(json!({
            "id": oid,
            "label": label,
            "library": library,
        }));
        oid
    };

    let mut nodes: Vec<Value> = Vec::new();
    let mut links: Vec<Value> = Vec::new();
    let mut spine_ids: Vec<String> = Vec::new();
    let mut opposing_ids: Vec<String> = Vec::new();

    // 1. Root node.
    let root_id = "n_root".to_string();
    let hash_short = record["hash"]
        .as_str()
        .map(|h| h.chars().take(12).collect::<String>())
        .unwrap_or_default();
    nodes.push(json!({
        "id": root_id,
        "kind": "Root",
        "title": format!("{ritual} v{version}"),
        "detail": format!("summon {id} · hash {hash_short} · outcome {outcome}"),
        "meta": {
            "summon": id,
            "ritual": ritual,
            "version": version,
            "outcome": outcome,
        }
    }));
    spine_ids.push(root_id.clone());

    let mut last_split: Option<String> = None;

    // 2. Chronological event nodes.
    for (idx, ev) in events.iter().enumerate() {
        let kind_str = ev["kind"].as_str().unwrap_or("");
        let text = ev["text"].as_str().unwrap_or("");
        let data = &ev["data"];
        let step_name = data["step"]
            .as_str()
            .or_else(|| data["operation"].as_str())
            .unwrap_or(kind_str);
        let nid = format!("n_ev_{idx}");

        let (node_kind, dead_end, tethers, meta, is_split, is_opposing) = match kind_str {
            "model" | "model.attempt" => {
                let model = data["model"].as_str().unwrap_or("model");
                let op = ensure_outpost(&format!("model:{model}"), model, "model");
                let failed = kind_str == "model.attempt" && data["error"].is_string();
                (
                    "Leap",
                    failed,
                    vec![op],
                    json!({"event": kind_str, "step": step_name, "model": model}),
                    false,
                    failed,
                )
            }
            "abstain" | "abstained" => {
                let op = ensure_outpost("quarantine:abstain", "abstain_if quarantine", "quarantine");
                (
                    "Leap",
                    true,
                    vec![op],
                    json!({"truth": "unknown", "status": "abstained", "quarantined": true, "step": step_name}),
                    false,
                    true,
                )
            }
            "branch.then" | "branch.else" | "branch.unknown" => {
                let truth = match kind_str {
                    "branch.then" => "true",
                    "branch.else" => "false",
                    _ => "unknown",
                };
                (
                    "Split",
                    false,
                    Vec::new(),
                    json!({"truth": truth, "branch": kind_str, "step": step_name}),
                    true,
                    false,
                )
            }
            "op" => {
                let op_name = data["operation"].as_str().unwrap_or("op");
                let lib = op_name.split('.').next().unwrap_or("reagent");
                let label = data["target"]
                    .as_str()
                    .map(|t| format!("{op_name} ({t})"))
                    .unwrap_or_else(|| op_name.to_string());
                let oid = ensure_outpost(&format!("op:{label}"), &label, lib);
                (
                    "Auto",
                    false,
                    vec![oid],
                    json!({"event": "op", "step": step_name, "operation": op_name}),
                    false,
                    false,
                )
            }
            "op.refused" | "rbac.denied" | "step.error" | "invalid" => (
                "Subgoal",
                true,
                Vec::new(),
                json!({"event": kind_str, "step": step_name, "truth": "false"}),
                false,
                true,
            ),
            "petition" | "hold" => {
                let op_name = data["operation"].as_str().unwrap_or("write");
                let lib = op_name.split('.').next().unwrap_or("reagent");
                let oid = ensure_outpost(&format!("hold:{op_name}"), op_name, lib);
                (
                    "Hole",
                    false,
                    vec![oid],
                    json!({"truth": "unknown", "gate": "hold", "step": step_name, "operation": op_name}),
                    false,
                    false,
                )
            }
            _ => continue,
        };

        let mut node = json!({
            "id": nid,
            "kind": node_kind,
            "title": format!("{step_name} · {kind_str}"),
            "detail": text,
            "dead_end": dead_end,
            "tethers": tethers,
            "meta": meta,
        });
        if dead_end {
            if let Some(split_id) = &last_split {
                node["side_of"] = json!(split_id);
            }
        }
        nodes.push(node);

        if is_split {
            last_split = Some(nid.clone());
        }
        if is_opposing {
            opposing_ids.push(nid.clone());
        } else {
            if let Some(prev) = spine_ids.last() {
                links.push(json!({"from": prev, "to": nid, "style": "supports"}));
            }
            spine_ids.push(nid);
        }
    }

    // 3. Child rituals.
    for (idx, child) in children.iter().enumerate() {
        let cid = s(child, "id");
        let critual = s(child, "ritual");
        let coutcome = child["outcome"].as_str().unwrap_or(s(child, "status"));
        let oid = ensure_outpost(&format!("ritual:{critual}"), critual, "ritual");
        let nid = format!("n_child_{idx}");
        let dead_end = coutcome != "returned";
        nodes.push(json!({
            "id": nid,
            "kind": "Subgoal",
            "title": format!("child · {critual} ({coutcome})"),
            "detail": format!("child summon {cid}"),
            "dead_end": dead_end,
            "tethers": [oid],
            "meta": {"child_id": cid, "ritual": critual, "outcome": coutcome},
        }));
        if let Some(prev) = spine_ids.last() {
            links.push(json!({"from": prev, "to": nid, "style": "supports"}));
        }
        if dead_end {
            opposing_ids.push(nid);
        } else {
            spine_ids.push(nid);
        }
    }

    // 4. Petitions (held write gates).
    for (idx, pet) in petitions.iter().enumerate() {
        let pid = s(pet, "id");
        let pop = pet["operation"].as_str().unwrap_or("write");
        let pstatus = pet["status"].as_str().unwrap_or("pending");
        let lib = pop.split('.').next().unwrap_or("reagent");
        let oid = ensure_outpost(&format!("petition:{pop}"), pop, lib);
        let nid = format!("n_pet_{idx}");
        let (nkind, dead_end) = match pstatus {
            "pending" => ("Hole", false),
            "permitted" => ("Auto", false),
            _ => ("Subgoal", true),
        };
        nodes.push(json!({
            "id": nid,
            "kind": nkind,
            "title": format!("petition · {pop} ({pstatus})"),
            "detail": format!("petition {pid} · status {pstatus}"),
            "dead_end": dead_end,
            "tethers": [oid],
            "meta": {
                "petition_id": pid,
                "operation": pop,
                "status": pstatus,
                "truth": if pstatus == "pending" { "unknown" } else if pstatus == "permitted" { "true" } else { "false" },
            },
        }));
        if let Some(prev) = spine_ids.last() {
            links.push(json!({"from": prev, "to": nid, "style": "supports"}));
        }
        if dead_end {
            opposing_ids.push(nid);
        } else {
            spine_ids.push(nid);
        }
    }

    // 5. Terminal node (`Qed` for clean return, `Hole` for held/abstained, dead-end `Subgoal` otherwise).
    let term_id = "n_end".to_string();
    let (term_kind, term_title, term_dead, term_truth) = match status {
        "proved" => ("Qed", "Qed · returned", false, "true"),
        "held" => ("Hole", "Hold · awaiting owner approval", false, "unknown"),
        "abstained" => ("Hole", "Abstained · output withheld", false, "unknown"),
        other => ("Subgoal", if other.is_empty() { "Ended" } else { other }, true, "false"),
    };
    nodes.push(json!({
        "id": term_id,
        "kind": term_kind,
        "title": term_title,
        "detail": format!("{ritual} v{version} ended as {outcome} ({requests} requests, {tokens} tokens)"),
        "dead_end": term_dead,
        "meta": {
            "outcome": outcome,
            "truth": term_truth,
            "requests": requests,
            "tokens": tokens,
        }
    }));
    if let Some(prev) = spine_ids.last() {
        links.push(json!({"from": prev, "to": term_id, "style": "supports"}));
    }
    for opp in opposing_ids {
        links.push(json!({"from": opp, "to": term_id, "style": "opposes"}));
    }

    json!({
        "format": "scry-trace/1",
        "title": format!("{ritual} v{version} · {id}"),
        "statement": format!("outcome: {outcome} · {requests} req · {tokens} tok"),
        "status": status,
        "outposts": outposts,
        "nodes": nodes,
        "links": links,
    })
}
