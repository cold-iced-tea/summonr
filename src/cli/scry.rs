//! Export Summonr run records (or historical run ensembles) as `scry-trace/1`
//! JSON documents for Scry's 4D trace lens and Ashby Phase-Space floor.

use crate::cli;
use crate::cli::output::sanitize_terminal_strict;
use crate::grammar::Op;
use crate::rpc::{self, RpcErr};
use crate::{finish, s};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path};

fn validate_scry_clauses(op: &Op) -> Result<(), RpcErr> {
    if op.positionals.len() > 1 {
        return Err(RpcErr::syntax(
            "scry takes at most one summon ID (or omit with --out DIR --limit N for an ensemble)",
        ));
    }
    let allowed = Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        out: op.out.clone(),
        limit: if op.positionals.is_empty() {
            op.limit
        } else {
            None
        },
        ..Op::default()
    };
    if *op != allowed {
        return Err(RpcErr::syntax(
            "unknown or unsupported option for scry",
        ));
    }
    Ok(())
}

fn format_ensemble_summary(d: &Value) -> String {
    format!(
        "Exported {} scry-trace/1 file(s) to {}",
        d["count"].as_u64().unwrap_or(0),
        sanitize_terminal_strict(s(d, "dir"))
    )
}

fn format_single_summary(d: &Value) -> String {
    format!(
        "Wrote {} ({} nodes, {} outposts) -> {}",
        sanitize_terminal_strict(s(d, "title")),
        d["nodes"],
        d["outposts"],
        sanitize_terminal_strict(s(d, "path"))
    )
}

pub(crate) fn scry_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
    if let Err(err) = validate_scry_clauses(op) {
        return finish(Err(err), json_out, |_| {});
    }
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
            println!("{}", format_ensemble_summary(d));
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
                println!("{}", format_single_summary(d));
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

fn validate_safe_trace_id(id: &str) -> Result<(), RpcErr> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains('\0')
        || id.contains("..")
        || id.chars().any(char::is_control)
    {
        return Err(RpcErr::invalid(format!(
            "unsafe run id for trace filename: `{}`",
            sanitize_terminal_strict(id)
        )));
    }
    let mut comps = Path::new(id).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(RpcErr::invalid(format!(
            "unsafe run id for trace filename: `{}`",
            sanitize_terminal_strict(id)
        ))),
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
        validate_safe_trace_id(id)?;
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
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(RpcErr::invalid(format!(
                    "refusing to write trace through symlink: {}",
                    path.display()
                )));
            }
            if meta.is_dir() {
                return Err(RpcErr::invalid(format!(
                    "refusing to write trace over directory: {}",
                    path.display()
                )));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(RpcErr::new(
                "io_error",
                1,
                format!("stat {}: {e}", path.display()),
            ));
        }
    }
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => {
            std::fs::create_dir_all(p).map_err(|e| {
                RpcErr::new("io_error", 1, format!("create {}: {e}", p.display()))
            })?;
            p
        }
        _ => Path::new("."),
    };
    let text = serde_json::to_string_pretty(trace)
        .map_err(|e| RpcErr::new("encode_error", 1, e.to_string()))?;
    let tmp_name = format!(".{}.tmp", crate::util::new_id("scry-trace"));
    let tmp_path = parent.join(tmp_name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp_path)
        .map_err(|e| RpcErr::new("io_error", 1, format!("create {}: {e}", tmp_path.display())))?;
    let write_res = file
        .write_all(format!("{text}\n").as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(RpcErr::new(
            "io_error",
            1,
            format!("write {}: {e}", path.display()),
        ));
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(RpcErr::invalid(format!(
                "refusing to write trace through symlink: {}",
                path.display()
            )));
        }
    }
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(RpcErr::new(
            "io_error",
            1,
            format!("rename {}: {e}", path.display()),
        ));
    }
    Ok(())
}

fn fetch_and_build_trace(client: &mut rpc::Client, id_arg: &str) -> Result<Value, RpcErr> {
    let id = cli::invoke::resolve_run(client, id_arg)?;
    let record = client.call("get", json!({"summon": id}))?;
    let resolved = s(&record, "id").to_string();
    let events = client
        .call(
            "events",
            json!({"summon": resolved, "slim": false, "limit": 5000}),
        )?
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
        _ if has_pending_petition => "held",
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
    let mut producers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut blockers = Vec::new();
    let mut calls = BTreeMap::new();
    let mut holds = BTreeMap::new();
    let mut returns = Vec::new();
    let mut excluded = std::collections::BTreeSet::new();
    let mut quotes = BTreeMap::new();
    let mut seen_attacks = std::collections::BTreeSet::new();
    // An eligibility failure is permanent within the exported run. Collect
    // it before emitting any attack, including intended attacks seen earlier.
    let mut note = |arg: &str, info: &Value| {
        if arg.is_empty() {
            return;
        }
        if pruned(info) {
            excluded.insert(arg.to_owned());
        }
        if let Some(src) = info["quote_source"].as_str() {
            quotes.insert(arg.to_owned(), src.to_owned());
        }
    };
    for (arg, info) in record["inputs"]["arguments_meta"]
        .as_object()
        .into_iter()
        .flatten()
    {
        note(arg, info);
    }
    for event in events {
        let data = &event["data"];
        if matches!(s(event, "kind"), "abstain" | "abstained") || pruned(data) {
            note(s(data, "step"), &json!({"quarantined":true}));
        }
        for info in [
            data,
            &event["meta"],
            &data["evidence"]["observed"],
            &data["output"],
        ] {
            let arg = info["argument"].as_str().unwrap_or_else(|| s(data, "step"));
            note(arg, info);
            for (id, entry) in info["arguments_meta"].as_object().into_iter().flatten() {
                note(id, entry);
            }
        }
    }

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

        if kind_str == "return" {
            returns.extend(sources(&producers, &data["dependencies"]));
            continue;
        }
        let (node_kind, dead_end, mut tethers, mut meta) = match kind_str {
            "model" | "model.attempt" => {
                let model = data["model"].as_str().unwrap_or("model");
                let op = ensure_outpost(&format!("model:{model}"), model, "model");
                let failed = kind_str == "model.attempt" && data["error"].is_string();
                (
                    "Leap",
                    failed,
                    vec![op],
                    json!({"event": kind_str, "step": step_name, "model": model}),
                )
            }
            "abstain" | "abstained" => {
                let op =
                    ensure_outpost("quarantine:abstain", "abstain_if quarantine", "quarantine");
                (
                    "Leap",
                    true,
                    vec![op],
                    json!({"truth": "unknown", "status": "abstained", "quarantined": true, "step": step_name}),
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
                )
            }
            "child" | "item" | "each" | "each.failed" | "branch.match" => (
                "Subgoal",
                kind_str == "each.failed",
                Vec::new(),
                json!({"event":kind_str,"step":step_name}),
            ),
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
                )
            }
            "op.refused" | "rbac.denied" | "step.error" | "invalid" => (
                "Subgoal",
                true,
                Vec::new(),
                json!({"event": kind_str, "step": step_name, "truth": "false"}),
            ),
            "petition" | "hold" | "held" => {
                let op_name = data["operation"].as_str().unwrap_or("write");
                let lib = op_name.split('.').next().unwrap_or("reagent");
                let oid = ensure_outpost(&format!("hold:{op_name}"), op_name, lib);
                (
                    "Hole",
                    false,
                    vec![oid],
                    json!({"truth": "unknown", "gate": "hold", "step": step_name, "operation": op_name}),
                )
            }
            _ => continue,
        };

        let state = format!("{ritual}/{step_name}/{kind_str}");
        if let Some(path) = data["read_path"].as_str() {
            let label = format!("{path} · {}", s(data, "read_digest"));
            tethers.push(ensure_outpost(&label, &label, "evidence"));
        }
        if let Some(binding) = data["expected_digest"].as_str() {
            tethers.push(ensure_outpost(
                &format!("binding:{binding}"),
                binding,
                "binding",
            ));
        }
        if let Some(src) = data["quote_source"].as_str() {
            tethers.push(ensure_outpost(&format!("quote:{src}"), src, "quote"));
        }
        let mut support = sources(&producers, &data["dependencies"]);
        if data["return_source"] == true
            && matches!(outcome, "returned" | "held")
            && kind_str != "model.attempt"
        {
            returns.push(nid.clone());
        }
        if kind_str == "item" {
            for key in data["outputs_from"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if let Some(from) = producers.get(key).and_then(|ids| ids.last()) {
                    support.insert(from.clone());
                }
            }
        }
        if kind_str == "child" {
            calls.insert(s(data, "summon").to_owned(), nid.clone());
        }
        if kind_str == "held" {
            holds.insert(s(data, "petition").to_owned(), nid.clone());
            meta["held_by"] = data["held_by"].clone();
            for cause in data["held_by"].as_array().into_iter().flatten() {
                let source = match cause.as_str() {
                    Some("unknown") => "abstain",
                    Some("partial_failure") => "each.failed",
                    _ => continue,
                };
                support.extend(
                    nodes
                        .iter()
                        .filter(|n| n["meta"]["event"] == source)
                        .map(|n| s(n, "id").to_owned()),
                );
            }
        }
        meta["event"] = json!(kind_str);
        for from in support {
            links.push(json!({"from":from,"to":nid,"style":"supports"}));
        }
        producers
            .entry(step_name.into())
            .or_default()
            .push(nid.clone());
        nodes.push(json!({"id": nid,"state_id":state,"kind":node_kind,"title":format!("{step_name} · {kind_str}"),
            "detail": text,"dead_end":dead_end,"tethers":tethers,"meta":meta}));
        if data["operation"] == "data.arg_grounded" {
            let output = if data["output"].is_object() {
                &data["output"]
            } else {
                &data["evidence"]["observed"]
            };
            let mut ids = BTreeMap::new();
            for (arg, label) in output["labels"].as_object().into_iter().flatten() {
                let info = &data["arguments_meta"][arg];
                if excluded.contains(arg) || pruned(info) {
                    continue;
                }
                let aid = format!("{nid}_arg_{}", ids.len());
                ids.insert(arg.clone(), aid.clone());
                let quote = quotes
                    .get(arg)
                    .map(|src| ensure_outpost(&format!("quote:{src}"), src, "quote"));
                nodes.push(json!({"id":aid,"state_id":format!("{state}/{arg}"),"title":arg,"kind":"Subgoal",
                    "dead_end":label=="out","tethers":quote.into_iter().collect::<Vec<_>>(),
                    "meta":{"argument":arg,"arg_status":label,"quarantined":false,"reinstated":output["reinstated"].as_array().is_some_and(|xs|xs.contains(&json!(arg)))}}));
                links.push(json!({"from":aid,"to":nid,"style":"supports"}));
            }
            for edge in data["arguments"]["attacks"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let (Some(from), Some(to)) = (ids.get(s(edge, "from")), ids.get(s(edge, "to")))
                else {
                    continue;
                };
                let link = json!({"from":from,"to":to,"style":"opposes"});
                if seen_attacks.insert((from.clone(), to.clone())) {
                    blockers.push(link.clone());
                    links.push(link);
                }
            }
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
            "state_id":format!("{ritual}/child/{critual}"),
            "kind": "Subgoal",
            "title": format!("child · {critual} ({coutcome})"),
            "detail": format!("child summon {cid}"),
            "dead_end": dead_end,
            "tethers": [oid],
            "meta": {"child_id": cid, "ritual": critual, "outcome": coutcome},
        }));
        if let Some(call) = calls.get(cid) {
            links.push(json!({"from":nid,"to":call,"style":"supports"}));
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
            "applied" | "permitted" => ("Auto", false),
            _ => ("Subgoal", true),
        };
        let mut tethers = vec![oid];
        let mut support = std::collections::BTreeSet::new();
        if let Some(event) = holds.get(pid) {
            support.insert(event.clone());
        }
        for (path, pin) in pet["evidence_digests"].as_object().into_iter().flatten() {
            let digest = pin
                .as_str()
                .or_else(|| pin["expected"].as_str())
                .unwrap_or("unpinned");
            let label = format!("{path} · {digest}");
            tethers.push(ensure_outpost(&label, &label, "evidence"));
            support.extend(sources(&producers, &pin["steps"]));
        }
        if let Some(binding) = pet["expected_digest"]
            .as_str()
            .or_else(|| pet["digest"].as_str())
        {
            let label = format!("{pop} expected_digest {binding}");
            tethers.push(ensure_outpost(&label, &label, "binding"));
        }
        for from in support {
            links.push(json!({"from":from,"to":nid,"style":"supports"}));
        }
        if pstatus == "pending" {
            returns.push(nid.clone());
        }
        nodes.push(json!({
            "id": nid,
            "kind": nkind,
            "title": format!("petition · {pop} ({pstatus})"),
            "detail": format!("petition {pid} · status {pstatus}"),
            "dead_end": dead_end,
            "tethers": tethers,
            "state_id":format!("{ritual}/{}/petition/{pop}",s(pet,"step")),
            "meta": {
                "held_by":pet["held_by"],"evidence_digests":pet["evidence_digests"],
                "expected_digest":pet["digest"],
                "petition_id": pid,
                "operation": pop,
                "status": pstatus,
                "truth": if pstatus == "pending" { "unknown" } else if matches!(pstatus,"applied"|"permitted") { "true" } else { "false" },
            },
        }));
    }

    // 5. Terminal node (`Qed` for clean return, `Hole` for held/abstained, dead-end `Subgoal` otherwise).
    let term_id = "n_end".to_string();
    let (term_kind, term_title, term_dead, term_truth) = match status {
        "proved" => ("Qed", "Qed · returned", false, "true"),
        "held" => ("Hole", "Hold · awaiting owner approval", false, "unknown"),
        "abstained" => ("Hole", "Abstained · output withheld", false, "unknown"),
        other => (
            "Subgoal",
            if other.is_empty() { "Ended" } else { other },
            true,
            "false",
        ),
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
    for from in returns {
        links.push(json!({"from":from,"to":term_id,"style":"supports"}));
    }
    for node in &mut nodes {
        if node["state_id"].is_null() {
            node["state_id"] = json!(format!(
                "{ritual}/{}/{}",
                s(node, "kind"),
                s(&node["meta"], "ritual")
            ));
        }
    }

    json!({
        "format": "scry-trace/1",
        "title": format!("{ritual} v{version} · {id}"),
        "statement": format!("outcome: {outcome} · {requests} req · {tokens} tok"),
        "status": status,
        "outposts": outposts,
        "nodes": nodes,
        "negative_blockers":blockers,
        "links": links,
    })
}

fn pruned(info: &Value) -> bool {
    info["arg_status"] == "pruned"
        || info["status"] == "quarantined"
        || info["quarantined"] == true
        || info["abstained"] == true
        || info["status"] == "abstained"
        || info["quote_verified"] == false
}

fn sources(
    producers: &BTreeMap<String, Vec<String>>,
    deps: &Value,
) -> std::collections::BTreeSet<String> {
    deps.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|id| producers.get(id))
        .flatten()
        .cloned()
        .collect()
}

#[test]
fn independent_steps_and_contingent_attacks() {
    let events = [
        json!({"kind":"op","data":{"step":"a"}}),
        json!({"kind":"op","data":{"step":"b"}}),
        json!({"kind":"op","data":{"step":"judge","operation":"data.arg_grounded","dependencies":["a"],
      "arguments":{"attacks":[{"from":"x","to":"y"},{"from":"z","to":"x"}]},
      "output":{"labels":{"x":"in","y":"out","z":"in"}},"arguments_meta":{"z":{"quote_verified":false}}}}),
    ];
    let t = build_scry_trace(&json!({"ritual":"r"}), &events, &[], &[]);
    let links = t["links"].as_array().unwrap();
    assert!(!links.iter().any(|l| l["to"] == "n_ev_1"));
    assert!(links
        .iter()
        .any(|l| l["from"] == "n_ev_0" && l["to"] == "n_ev_2"));
    assert_eq!(links.iter().filter(|l| l["style"] == "opposes").count(), 1);
    assert!(t["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["meta"]["arg_status"] == "out"
            && n["dead_end"] == true
            && n["meta"]["quarantined"] == false));
}

#[test]
fn anchor_loss_reinstates_only_eligible_arguments() {
    let trace = |run: &str, anchored: bool| {
        let mut labels = json!({"a":"in","q":"in","u":"in","v":"in"});
        if anchored {
            labels["a"] = json!("out");
            labels["b"] = json!("in");
        }
        let events = [
            json!({"kind":"op","data":{"step":"court","operation":"data.arg_grounded",
            "arguments":{"attacks":(["b","q","u","v"].map(|from|json!({"from":from,"to":"a"})))},
            "output":{"labels":labels},"arguments_meta":{"b":{"quote_source":"log"},"q":{"quarantined":true},
            "u":{"status":"abstained"},"v":{"quote_verified":false}}}}),
        ];
        build_scry_trace(&json!({"id":run,"ritual":"court"}), &events, &[], &[])
    };
    let old = trace("old", true);
    let new = trace("new", false);
    let arg = |t: &Value| {
        t["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["meta"]["argument"] == "a")
            .unwrap()
            .clone()
    };
    assert_eq!(arg(&old)["state_id"], arg(&new)["state_id"]);
    assert_eq!(arg(&new)["meta"]["arg_status"], "in");
    assert_eq!(old["negative_blockers"].as_array().unwrap().len(), 1);
    assert_eq!(new["negative_blockers"], json!([]));
    assert!(old["outposts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["library"] == "quote"));
    assert_eq!(
        new["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["meta"]["argument"].is_string())
            .count(),
        1
    );
}

#[test]
fn r23_0001_scry_trace_id_traversal_and_symlink_write_refused() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    assert!(validate_safe_trace_id("sm_123456").is_ok());
    for bad in ["../escape", "a/b", "a\\b", ".", "..", "", "id\0evil", "id\x1b[31m"] {
        assert!(
            validate_safe_trace_id(bad).is_err(),
            "expected unsafe trace id `{bad:?}` to be rejected"
        );
    }

    let dir = std::env::temp_dir().join(crate::util::new_id("summonr-scry-r23"));
    std::fs::create_dir_all(&dir).unwrap();
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, "original").unwrap();
    let link = dir.join("trace.scry-trace.json");
    symlink(&victim, &link).unwrap();

    let err = write_trace_file(&link, &json!({"format": "scry-trace/1"})).unwrap_err();
    assert!(err.message.contains("symlink"), "unexpected err: {err:?}");
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");

    let regular = dir.join("clean.scry-trace.json");
    write_trace_file(&regular, &json!({"format": "scry-trace/1"})).unwrap();
    let mode = std::fs::metadata(&regular).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn r23_0001_scry_clauses_terminal_sanitization_and_trace_edge_cases() {
    let mut extra_pos = Op {
        verb: "scry".into(),
        positionals: vec!["sm_1".into(), "sm_2".into()],
        ..Op::default()
    };
    assert!(validate_scry_clauses(&extra_pos).is_err());

    extra_pos.positionals.truncate(1);
    extra_pos.limit = Some(5);
    assert!(validate_scry_clauses(&extra_pos).is_err());

    let stray = Op {
        verb: "scry".into(),
        out: Some("out".into()),
        wait: true,
        ..Op::default()
    };
    assert!(validate_scry_clauses(&stray).is_err());

    let valid_ensemble = Op {
        verb: "scry".into(),
        out: Some("out".into()),
        limit: Some(10),
        json: true,
        ..Op::default()
    };
    assert!(validate_scry_clauses(&valid_ensemble).is_ok());

    let ens = format_ensemble_summary(&json!({"count": 2, "dir": "dir\x1b[31mevil"}));
    assert!(!ens.contains('\x1b'));
    let single = format_single_summary(&json!({
        "title": "t\x1b[2J",
        "nodes": 1,
        "outposts": 0,
        "path": "/work/a\x1b]52;c;xx\x07"
    }));
    assert!(!single.contains('\x1b'));
    assert!(!single.contains('\x07'));

    // Non-'returned' outcome with pending petition must report status "held".
    let trace_held = build_scry_trace(
        &json!({"id": "sm_1", "ritual": "r", "outcome": "running"}),
        &[],
        &[],
        &[json!({"id": "p1", "operation": "file.write", "status": "pending"})],
    );
    assert_eq!(trace_held["status"], "held");

    // Stepless abstained event must not pollute excluded with empty string "".
    let events = [
        json!({"kind": "abstain", "data": {}}),
        json!({
            "kind": "op",
            "data": {
                "step": "judge",
                "operation": "data.arg_grounded",
                "output": {"labels": {"": "in", "a": "in"}}
            }
        }),
    ];
    let trace_stepless = build_scry_trace(&json!({"id": "sm_2", "ritual": "r"}), &events, &[], &[]);
    assert!(trace_stepless["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["meta"]["argument"] == ""));
}
