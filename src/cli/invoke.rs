use super::output::{count, finish_with_exit, resolve_path};
use super::runs::finish_completed_run;
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::theme::{self, bold, paint, Ink};
use crate::util::{self, fmt_ago, fmt_dur};
use crate::{cwd, effects, finish, outcome_exit, print_warnings, row, rubric, s, target};
use serde_json::{json, Value};


pub(crate) fn resolve_run(client: &mut Client, run: &str) -> Result<String, RpcErr> {
    if run != "last" {
        return Ok(run.to_owned());
    }
    let runs = client.call("list", json!({"scope": "ended", "limit": 1}))?;
    runs[0]["id"].as_str().map(str::to_owned)
        .ok_or_else(|| RpcErr::not_found("No summon has ended yet."))
}

pub(crate) fn wait_for(client: &mut Client, id: &str, op: &Op) -> Result<Value, RpcErr> {
    let timeout = match &op.timeout {
        Some(t) => Some(util::parse_duration(t).map_err(RpcErr::invalid)?),
        None => None,
    };
    if op.cancel_on_drop {
        client.tether(id)?;
    }
    use std::io::{IsTerminal, Write};
    let brief = op.brief || (op.json && !op.full);
    // Progress goes to stderr, and only to a terminal when not emitting `--json`,
    // so JSON output never mixes with `\r` spinner frames even under a PTY.
    if op.json || !std::io::stderr().is_terminal() {
        return client.call("wait", json!({"summon": id, "timeout_ms": timeout, "brief": brief}));
    }
    let clear = || {
        eprint!("\r\x1b[2K");
        std::io::stderr().flush().ok();
    };
    let started = std::time::Instant::now();
    let mut tick = 0u64;
    let mut tree: Option<Vec<Value>> = None;
    let mut tree_read: Option<std::time::Instant> = None;
    loop {
        let d = client.call("get", json!({"summon": id}))?;
        if d["status"] == "ended" {
            clear();
            if op.json {
                return client.call("wait", json!({"summon": id, "timeout_ms": timeout, "brief": brief}));
            }
            if brief {
                return client.call("get", json!({"summon": id, "brief": true}));
            }
            return Ok(d);
        }
        if timeout.is_some_and(|t| started.elapsed().as_millis() as u64 >= t) {
            clear();
            return Err(RpcErr::new(
                "timeout",
                7,
                format!("stopped waiting for `{id}`; the summon is still running"),
            ));
        }
        // The tree changes slowly next to the spinner; read it once a second.
        if tree_read.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1)) {
            tree = client
                .call("list", json!({"scope": "children", "summon": id, "recursive": true, "limit": 10000}))
                .ok()
                .and_then(|v| v.as_array().cloned());
            tree_read = Some(std::time::Instant::now());
        }
        let elapsed = d["started"]
            .as_i64()
            .map(|s| util::now_ms() - s)
            .unwrap_or(started.elapsed().as_millis() as i64);
        let text = clip_to_width(&format!("{id} labours · {}", progress_line(&d, tree.as_deref(), elapsed)), terminal_width().saturating_sub(6));
        eprint!(
            "\r\x1b[2K  {} {} {}",
            paint(Ink::Ember, theme::phase(tick)),
            paint(Ink::Gold, &theme::sigil(id)),
            paint(Ink::Dim, &text)
        );
        std::io::stderr().flush().ok();
        tick += 1;
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}

/// Columns of the terminal on stderr, or 80 when it cannot be read.
fn terminal_width() -> usize {
    // SAFETY: TIOCGWINSZ only writes a `winsize` into the struct passed.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0;
    if ok && ws.ws_col > 0 { ws.ws_col as usize } else { 80 }
}

/// `s` cut to `width` characters, so an in-place line never wraps.
fn clip_to_width(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_string();
    }
    let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// One line of progress for a waiting run: items done, the child ritual at
/// work (down to the deepest running descendant), how many child runs
/// failed, and the whole tree's requests, tokens and elapsed time. `tree`
/// is every descendant, depth first, or `None` when it could not be read.
pub(crate) fn progress_line(root: &Value, tree: Option<&[Value]>, elapsed_ms: i64) -> String {
    let mut parts = Vec::new();
    if let t @ 1.. = root["total"].as_i64().unwrap_or(0) {
        parts.push(format!("{}/{t}", root["done"].as_i64().unwrap_or(0)));
    }
    if let Some(tree) = tree {
        // The deepest running descendant, and the running chain above it.
        let running = |r: &&Value| r["status"] != "ended";
        if let Some(leaf) = tree.iter().filter(running).max_by_key(|r| r["depth"].as_u64().unwrap_or(0)) {
            let mut chain = vec![leaf];
            let mut visited = std::collections::HashSet::new();
            if let Some(id) = leaf["id"].as_str() {
                visited.insert(id);
            }
            while chain.len() < tree.len() {
                let Some(parent) = chain.last().and_then(|c| c["parent"].as_str()) else {
                    break;
                };
                if !visited.insert(parent) {
                    break;
                }
                match tree.iter().find(|r| r["id"].as_str() == Some(parent)) {
                    Some(p) => chain.push(p),
                    None => break,
                }
            }
            let names: Vec<String> = chain
                .iter()
                .rev()
                .filter_map(|r| r["ritual"].as_str())
                .map(super::output::sanitize_terminal_strict)
                .collect();
            let shown = if names.len() > 3 { &names[names.len() - 3..] } else { &names[..] };
            parts.push(shown.join(" › "));
        }
        if !tree.is_empty() {
            let failed = tree
                .iter()
                .filter(|r| r["status"] == "ended" && !matches!(r["outcome"].as_str(), Some("returned" | "abstained" | "held")))
                .count();
            let children = count(tree.len() as u64, "child", "children");
            parts.push(if failed == 0 { children } else { format!("{children}, {failed} failed") });
        }
    }
    parts.push(count(root["requests"].as_u64().unwrap_or(0), "request", "requests"));
    parts.push(count(root["tokens"].as_u64().unwrap_or(0), "token", "tokens"));
    parts.push(fmt_dur(elapsed_ms));
    parts.join(" · ")
}

fn eprint_warnings(list: &Value, skip: Option<&Value>) {
    let skipped: std::collections::HashSet<&str> = skip
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for w in list.as_array().into_iter().flatten() {
        let text = w.as_str().unwrap_or("");
        if skip.is_none() || (w.is_string() && !skipped.contains(text)) {
            eprintln!("  {} {text}", paint(Ink::Ember, "warning"));
        }
    }
}

pub(crate) fn invoke(op: &Op, client: &mut Client) -> i32 {
    let name = match target(op, "a ritual name or file") {
        Ok(n) => n,
        Err(e) => return finish(Err(e), op.json, |_| {}),
    };
    let args: serde_json::Map<String, Value> = op
        .args
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let record = op.record.as_deref().map(resolve_path);
    let replay = op.replay.as_deref().map(resolve_path);
    let mut params = json!({"target": name, "version": op.version, "model": op.model, "args": args, "cwd": cwd(), "record": record, "replay": replay, "strict": op.strict, "simulate": op.simulate});
    if !op.settings.is_empty() {
        params["settings"] = json!(op.settings);
    }
    if op.dry_run {
        return finish(client.call("rehearse", params), op.json, |d| {
            let st = super::output::sanitize_terminal_strict;
            rubric(&format!(
                "REHEARSAL · {} version {}",
                st(s(d, "ritual")),
                d["version"]
            ));
            row("hash", &st(s(d, "hash")));
            row("inputs", &st(&d["inputs"].to_string()));
            row("model", &st(d["model"].as_str().unwrap_or("none of its own")));
            row("mana", &st(&d["mana"].to_string()));
            for site in d["generation_caps"].as_array().into_iter().flatten() {
                if let Some(cap) = site["generation_cap"].as_u64() {
                    row("generation cap", &format!(
                        "{} through {} · {} ({})",
                        st(s(site, "step")), st(s(site, "model")), count(cap, "token", "tokens"), st(s(site, "generation_cap_source")),
                    ));
                }
            }
            for site in d["context_windows"].as_array().into_iter().flatten() {
                if let Some(ctx) = site["context_window"].as_u64() {
                    row("context window", &format!(
                        "{} through {} · {} ({})",
                        st(s(site, "step")), st(s(site, "model")), count(ctx, "token", "tokens"), st(s(site, "context_window_source")),
                    ));
                }
            }
            for site in d["attunement"].as_array().into_iter().flatten() {
                let declaration = &site["attunement"];
                let decl_str = declaration
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| declaration.to_string());
                row("attunement", &format!(
                    "{} through {} · {}",
                    st(s(site, "step")), st(s(site, "model")),
                    st(&decl_str),
                ));
            }
            for b in d["bindings"].as_array().into_iter().flatten() {
                row("binding", &format_rehearse_binding(b));
            }
            rubric("EFFECTS");
            effects(&d["effects"]);
            rubric("AUTHORITY");
            let missing = d["authority"]["missing"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if missing.is_empty() {
                println!(
                    "  {}",
                    paint(Ink::Verdigris, "every required permission is granted")
                );
            }
            for m in missing {
                println!(
                    "  {} {}.{}{}",
                    paint(Ink::Rubric, "missing"),
                    st(s(&m, "reagent")),
                    st(s(&m, "action")),
                    st(&super::output::grant_scope(&m))
                );
            }
            print_warnings(&d["warnings"]);
            if let Some(r) = d["refused"].as_str() {
                println!("  {} {}", paint(Ink::Rubric, "would refuse"), st(r));
            }
            println!("{}", paint(Ink::Dim, &format!("  {}", st(s(d, "note")))));
        });
    }
    let accepted = match client.call("invoke", params) {
        Ok(a) => a,
        Err(e) => return finish(Err(e), op.json, |_| {}),
    };
    let id = s(&accepted, "summon").to_string();
    if !op.wait {
        return finish(Ok(accepted), op.json, |d| {
            println!(
                "Summoned {} for {} version {}. It labours.",
                bold(Ink::Bone, &id),
                s(d, "ritual"),
                d["version"]
            );
            print_warnings(&d["warnings"]);
            println!(
                "{}",
                paint(
                    Ink::Dim,
                    &format!("  follow: summonr follow {id}    wait: summonr await {id} then return")
                )
            );
        });
    }
    if !op.json {
        eprint_warnings(&accepted["warnings"], None);
    }
    let res = wait_for(client, &id, op).map(|mut d| {
        if d.get("warnings").and_then(Value::as_array).is_none_or(Vec::is_empty) {
            d["warnings"] = accepted["warnings"].clone();
        }
        d
    });
    if !op.json {
        if let Ok(d) = &res {
            eprint_warnings(&d["warnings"], Some(&accepted["warnings"]));
        }
    }
    finish_completed_run(res, op.json)
}


fn format_rehearse_binding(b: &Value) -> String {
    let st = super::output::sanitize_terminal_strict;
    let hash_short: String = st(s(b, "hash")).chars().take(12).collect();
    format!("{} · {} chars · {hash_short}", st(s(b, "name")), b["chars"])
}

fn format_fence_lines(d: &Value, pending: bool) -> Vec<String> {
    let st = super::output::sanitize_terminal_strict;
    let mut lines = Vec::new();
    if let Some(arr) = d.as_array() {
        if arr.is_empty() {
            lines.push(if pending {
                "No fences need you.".into()
            } else {
                "No effect fences recorded.".into()
            });
        } else {
            for row in arr {
                let key = st(s(row, "fence_key"));
                let step = st(s(row, "step"));
                let operation = st(s(row, "operation"));
                let state = if pending && row["state"] == "dispatched" {
                    "uncertain".to_string()
                } else {
                    st(s(row, "state"))
                };
                let error = st(row["error"].as_str().unwrap_or(""));
                lines.push(format!("{key}  {step}  {operation}  {state}  {error}"));
                if pending {
                    lines.push(format!(
                        "  To clear after checking the effect, run `summonr fence clear {key}`."
                    ));
                }
            }
        }
    } else {
        lines.push(format!(
            "fence {} -> {}",
            st(s(d, "fence_key")),
            st(s(d, "state"))
        ));
    }
    lines
}

pub(crate) fn fence_command(op: &Op, client: &mut Client) -> i32 {
    let sub = op.positionals.first().map(String::as_str);
    let pending = op.pending_fences || (!op.json && !op.all);
    let res = match sub {
        None | Some("list") => {
            let mut args = json!({"summon": op.positionals.get(1)});
            if pending {
                args["pending"] = json!(true);
            }
            client.call("fence_list", args)
        }
        Some("apply") => match op.positionals.get(1) {
            Some(k) => client.call("fence_resolve", json!({"fence_key": k, "action": "applied"})),
            None => Err(crate::syntax_at(1, "`fence apply` needs a fence key")),
        },
        Some("clear") => match op.positionals.get(1) {
            Some(k) => client.call("fence_resolve", json!({"fence_key": k, "action": "clear"})),
            None => Err(crate::syntax_at(1, "`fence clear` needs a fence key")),
        },
        Some(other) => Err(crate::syntax_at(1, format!(
            "unknown fence action `{other}`; expected list, apply, or clear"
        ))),
    };
    finish(res, op.json, |d| {
        for line in format_fence_lines(d, pending) {
            println!("{line}");
        }
    })
}



pub(crate) fn petition(op: &Op, client: &mut Client) -> i32 {
    let action = op.positionals.first().map(String::as_str);
    match action {
        Some("request") => {
            let res = op
                .positionals
                .get(1)
                .ok_or_else(|| crate::syntax_at(1, "`petition request` needs a ritual name"))
                .and_then(|ritual| {
                    client.call(
                        "petition_request",
                        json!({"ritual": ritual, "args": op.args}),
                    )
                });
            finish(res, op.json, |d| {
                let pids = d["petitions"].as_array().cloned().unwrap_or_default();
                if pids.is_empty() {
                    println!("{} already has all required authority.", s(d, "ritual"));
                } else {
                    println!(
                        "requested {} for {}: {}",
                        count(pids.len() as u64, "standing permission", "standing permissions"),
                        s(d, "ritual"),
                        pids.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
                    );
                }
            })
        }
        None | Some("list") => finish(client.call("petitions", json!({"status": "pending"})), op.json, |d| {
            for line in petition_list_lines(d) {
                println!("{line}");
            }
        }),
        Some("show") => {
            let res = op
                .positionals
                .get(1)
                .cloned()
                .ok_or_else(|| crate::syntax_at(1, "name the petition ID: petition show ID"))
                .and_then(|id| {
                    let all = client.call("petitions", json!({"status": "all"}))?;
                    let mut entry = all
                        .as_array()
                        .and_then(|list| list.iter().find(|p| s(p, "id") == id).cloned())
                        .ok_or_else(|| RpcErr::not_found(format!("no petition `{id}`")))?;
                    if op.explain {
                        let mut params = json!({"id": id});
                        if let Some(t) = op.timeout.as_deref() {
                            if let Ok(ms) = util::parse_duration(t) {
                                params["timeout_ms"] = json!(ms);
                            }
                        }
                        if let Ok(brief) = client.call("petition_explain", params) {
                            entry["explanation"] = brief;
                        }
                    }
                    Ok(entry)
                });
            finish(res, op.json, |d| {
                for line in petition_list_lines(&json!([d])) {
                    println!("{line}");
                }
            })
        }
        Some("explain") => {
            let res = op
                .positionals
                .get(1)
                .cloned()
                .ok_or_else(|| crate::syntax_at(1, "name the petition ID: petition explain ID"))
                .and_then(|id| {
                    let mut params = json!({"id": id});
                    if let Some(t) = op.timeout.as_deref() {
                        let ms = util::parse_duration(t)
                            .map_err(RpcErr::invalid)?;
                        params["timeout_ms"] = json!(ms);
                    }
                    client.call("petition_explain", params)
                });
            finish(res, op.json, |d| {
                for line in petition_explain_lines(d) {
                    println!("{line}");
                }
            })
        }
        Some(verb @ ("permit" | "deny")) => {
            let ids: Vec<&String> = op.positionals.iter().skip(1).collect();
            let res = client.call("petition_decide", json!({"permit": verb == "permit", "ids": ids, "all": op.all, "unbound": op.unbound, "through": op.through}))
                .map(|d| if op.json && !op.full { compact_petition_decision(d) } else { d });
            // A permitted action that failed or could not be verified is not a success;
            // a stale petition was refused because its resource changed (conflict).
            finish_with_exit(
                res,
                op.json,
                |d| {
                    let count = |states: &[&str]| {
                        d["decided"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|x| states.contains(&s(x, "status")))
                            .count()
                    };
                    if count(&["failed", "unverified"]) > 0 {
                        11
                    } else if count(&["stale"]) > 0 {
                        5
                    } else {
                        0
                    }
                },
                |d| {
                    for line in petition_decision_lines(d) {
                        println!("{line}");
                    }
                },
            )
        }
        Some("emend") => {
            let res = parse_petition_emend_args(&op.positionals[1..]).and_then(|(ids, fields)| {
                client
                    .call(
                        "petition_decide",
                        json!({"permit": false, "ids": ids, "correction": fields}),
                    )
                    .map(|d| if op.json && !op.full { compact_petition_decision(d) } else { d })
            });
            finish(res, op.json, |d| {
                for line in petition_decision_lines(d) {
                    println!("{line}");
                }
            })
        }
        Some(other) => finish(Err(crate::syntax_at(1, format!("unknown petition operation `{other}`; use `petition`, `petition permit`, `petition deny`, or `petition emend`"))), op.json, |_| {}),
    }
}

fn parse_petition_emend_args(
    rest: &[String],
) -> Result<(Vec<String>, serde_json::Map<String, Value>), RpcErr> {
    let split = rest.iter().take_while(|w| !w.contains('=')).count();
    let ids: Vec<String> = rest[..split].to_vec();
    if ids.is_empty() {
        return Err(crate::syntax_at(
            1,
            "petition emend requires at least one petition ID before FIELD=VALUE",
        ));
    }
    if ids.iter().any(|id| id.trim().is_empty()) {
        return Err(crate::syntax_at(1, "petition ID cannot be empty"));
    }
    let tail = &rest[split..];
    if tail.is_empty() {
        return Err(crate::syntax_at(
            split + 1,
            "petition emend requires at least one FIELD=VALUE correction",
        ));
    }
    let mut fields = serde_json::Map::new();
    for (idx, w) in tail.iter().enumerate() {
        let Some((k, v)) = w.split_once('=') else {
            return Err(crate::syntax_at(
                split + idx + 1,
                format!("`{w}`: petition emend corrections must be FIELD=VALUE"),
            ));
        };
        if k.trim().is_empty() {
            return Err(crate::syntax_at(
                split + idx + 1,
                format!("`{w}`: correction field name cannot be empty"),
            ));
        }
        fields.insert(k.to_string(), json!(v));
    }
    Ok((ids, fields))
}

fn petition_list_lines(d: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let list = d.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        out.push(paint(Ink::Dim, "No petitions await review."));
        return out;
    }
    out.push(format!("{} {}", bold(Ink::Rubric, theme::ornament()), bold(Ink::Bone, &format!("{} PETITIONS AWAIT", list.len()))));
    if list.len() > 1 {
        let mut counts = std::collections::BTreeMap::new();
        for petition in &list {
            let group = (
                super::output::sanitize_terminal_strict(s(petition, "ritual")),
                super::output::sanitize_terminal_strict(s(petition, "operation")),
            );
            *counts.entry(group).or_insert(0) += 1;
        }
        for ((ritual, operation), count) in counts {
            out.push(format!("  {count:>3} × {ritual} · {operation}"));
        }
        out.push(String::new());
    }
    for p in &list {
        let why_raw = p["because"]
            .as_object()
            .map(|b| {
                b.iter()
                    .map(|(k, v)| {
                        let rendered = v["reason"]
                            .as_str()
                            .map(String::from)
                            .unwrap_or_else(|| v.to_string());
                        let clipped = if rendered.len() > 140 {
                            let end = rendered.char_indices().take_while(|(i, _)| *i <= 140).last().map(|(i, _)| i).unwrap_or(0);
                            format!("{}…", &rendered[..end])
                        } else {
                            rendered
                        };
                        format!("{k}: {clipped}")
                    })
                    .collect::<Vec<_>>()
                    .join(" · ")
            })
            .unwrap_or_default();
        let why = super::output::sanitize_terminal(&why_raw);
        let ritual = super::output::sanitize_terminal(&p["ritual"].to_string());
        let operation = super::output::sanitize_terminal(s(p, "operation"));
        let arguments = &p["arguments"];
        let args_raw = format_petition_arguments(s(p, "operation"), arguments);
        let args_safe = super::output::sanitize_terminal(&args_raw);
        out.push(format!("  {}  ·  {}", bold(Ink::Bone, &super::output::sanitize_terminal(s(p, "id"))), fmt_ago(p["created"].as_i64().unwrap_or(0))));
        match s(p, "operation") {
            "authority.grant" => {
                out.push(format!("    Standing permission for {ritual} until revoked"));
                out.push(format!("    Tool: {}.{}{}",
                    super::output::sanitize_terminal(s(arguments, "reagent")),
                    super::output::sanitize_terminal(s(arguments, "action")),
                    super::output::sanitize_terminal(&super::output::grant_scope(arguments))));
            }
            "rite.gate" | "pact.decide" | "pact.accept" => {
                out.push(format!("    Forward this decision to {operation} for {ritual}"));
                out.push(format!("    Arguments: {args_safe}"));
            }
            _ => {
                out.push(format!("    One held action by {ritual} in run {}: {operation}", super::output::sanitize_terminal(&p["summon"].to_string())));
                out.push(format!("    Arguments: {args_safe}"));
                out.push("    Permitting authorizes this request only. The core checks the recorded and current grants before acting.".into());
            }
        }
        match p["digest"].as_str() {
            Some(d) => {
                let bound_label = if d == "missing" {
                    "bound to new file (target does not exist yet)".to_string()
                } else {
                    format!("bound to {}", super::output::sanitize_terminal(d))
                };
                out.push(format!("             {}", paint(Ink::Dim, &bound_label)));
                // Seals are for a person at a terminal, never for parsing.
                if theme::tty() {
                    for row in theme::seal(d).into_iter().flatten() {
                        out.push(format!("             {}", paint(Ink::Gold, &row)));
                    }
                }
            }
            None if p["requires_unbound"] == true => out.push(format!("             {}", paint(Ink::Gold, "unbound legacy petition. Permitting requires --unbound."))),
            None if p["unbound"] == true => out.push(format!("             {}", paint(Ink::Gold, "unbound by the ritual's explicit policy"))),
            None => {}
        }
        if let Some(reasons) = p["held_by"].as_array().filter(|a| !a.is_empty()) {
            let labels: Vec<String> = reasons
                .iter()
                .filter_map(Value::as_str)
                .map(|r| match r {
                    "floor" => "the owner's floor".to_string(),
                    "step" => "step hold".to_string(),
                    "pact_caller" => "pact caller".to_string(),
                    other => super::output::sanitize_terminal_strict(other),
                })
                .collect();
            if !labels.is_empty() {
                out.push(format!("             {}", paint(Ink::Dim, &format!("held by: {}", labels.join(", ")))));
            }
        }
        if !why.is_empty() {
            out.push(format!("             {}", paint(Ink::Dim, &why)));
        }
        if let Some(c) = correction_text(&p["correction"]) {
            out.push(format!("             {}", paint(Ink::Gold, &c)));
        }
    }
    // The last listed id is the snapshot: `permit all through ID` never
    // approves a petition filed after the owner looked (PoC p4).
    let snap = list
        .last()
        .and_then(|p| p["id"].as_str())
        .map(|id| format!(" through {}", super::output::sanitize_terminal(id)))
        .unwrap_or_default();
    out.push(paint(
        Ink::Dim,
        &format!("\n  permit: summonr petition permit ID...   or   summonr petition permit all{snap}\n  deny:   summonr petition deny ID...     or   summonr petition deny all\n  emend:  summonr petition emend ID... FIELD=VALUE...   (deny, and record the right answer)"),
    ));
    out
}

fn format_petition_arguments(op: &str, args: &Value) -> String {
    if matches!(op, "file.write_text" | "file.append_line") {
        if let Some(obj) = args.as_object() {
            let root = obj.get("root").and_then(Value::as_str).unwrap_or("");
            let path = obj.get("path").and_then(Value::as_str).unwrap_or("");
            let body = obj
                .get("text")
                .or_else(|| obj.get("line"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let target = if root.is_empty() {
                path.to_string()
            } else {
                format!("{}/{}", root.trim_end_matches('/'), path)
            };
            let preview = if body.len() > 160 {
                let end = body.char_indices().take_while(|(i, _)| *i <= 160).last().map(|(i, _)| i).unwrap_or(0);
                format!("{}…", &body[..end])
            } else {
                body.to_string()
            };
            return format!("{target} ({} bytes): {}", body.len(), preview.replace('\n', " "));
        }
    }
    let raw = args.to_string();
    if raw.len() > 240 {
        let end = raw.char_indices().take_while(|(i, _)| *i <= 240).last().map(|(i, _)| i).unwrap_or(0);
        format!("{}… ({} bytes)", &raw[..end], raw.len())
    } else {
        raw
    }
}

fn petition_decision_lines(d: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let list = d["decided"].as_array().cloned().unwrap_or_default();
    let waiting = d["waiting"].as_array().map(Vec::as_slice).unwrap_or_default();
    for id in waiting {
        out.push(format!("  {} · Approval recorded. Waiting for the other party.", super::output::sanitize_terminal(&id.to_string())));
    }
    if list.is_empty() && waiting.is_empty() {
        out.push("Nothing was pending.".into());
    }
    for x in list {
        let (mark, ink) = match s(&x, "status") {
            "applied" => ("✓", Ink::Verdigris),
            "denied" => ("⊘", Ink::Dim),
            "stale" => ("≠", Ink::Gold),
            _ => ("✕", Ink::Rubric),
        };
        let detail_raw = match x["result"]["evidence"]["class"].as_str() {
            Some("observed by the runtime") => format!("observed {} by {}", x["result"]["evidence"]["observed"], s(&x["result"]["evidence"], "by")),
            Some(other) => other.to_string(),
            None => x["result"]["error"].as_str().unwrap_or("").to_string(),
        };
        let args_safe = super::output::sanitize_terminal(&x["arguments"].to_string());
        let detail = super::output::sanitize_terminal(&detail_raw);
        out.push(format!("  {} {} {} {} {}", paint(ink, mark), super::output::sanitize_terminal(s(&x, "id")), paint(ink, s(&x, "status")), super::output::sanitize_terminal(s(&x, "operation")), paint(Ink::Dim, &format!("{args_safe} {detail}"))));
        if let Some(w) = x["warning"].as_str() {
            out.push(format!("      {}", paint(Ink::Dim, &super::output::sanitize_terminal(w))));
        }
        if let Some(c) = correction_text(&x["correction"]) {
            out.push(format!("      {}", paint(Ink::Gold, &c)));
        }
    }
    out
}

/// Compact a `petition_decide` response for `--json` (unless `--full` is set),
/// dropping full write `arguments` payloads while keeping id, status, digest,
/// bytes, error, warning, and correction.
/// The owner-facing lines for `petition explain`. Every field is core- or
/// model-written, so each goes through the strict terminal sanitizer: escape
/// sequences, C0/C1 controls, bidi overrides and newlines are shown, never
/// interpreted, while the owner decides on a held action.
pub(crate) fn petition_explain_lines(d: &Value) -> Vec<String> {
    use super::output::sanitize_terminal_strict as clean;
    let l0 = &d["layer0"];
    let mut lines = vec![format!(
        "{} · {} ({}.{}) · status: {}",
        clean(s(l0, "petition_id")),
        clean(s(l0, "ritual")),
        clean(s(l0, "reagent")),
        clean(s(l0, "action")),
        clean(s(d, "advisory_status")),
    )];
    match d["layer1"]["plain_primer"].as_str() {
        Some(primer) => lines.push(format!("  primer: {}", clean(primer))),
        None => lines.push("  advisory model unavailable (showing deterministic Layer 0 fact sheet)".into()),
    }
    lines
}

fn compact_petition_decision(mut d: Value) -> Value {
    if let Some(list) = d.get_mut("decided").and_then(Value::as_array_mut) {
        for item in list.iter_mut() {
            let mut out = serde_json::Map::new();
            for k in ["id", "status", "operation", "decided_by"] {
                if let Some(v) = item.get(k) {
                    out.insert(k.to_string(), v.clone());
                }
            }
            if let Some(res) = item.get("result") {
                if let Some(sha) = res.get("sha256").or_else(|| res.get("output").and_then(|o| o.get("sha256"))) {
                    out.insert("sha256".into(), sha.clone());
                }
                if let Some(bytes) = res.get("bytes").or_else(|| res.get("output").and_then(|o| o.get("bytes"))) {
                    out.insert("bytes".into(), bytes.clone());
                }
                if let Some(err) = res.get("error") {
                    out.insert("error".into(), err.clone());
                }
                if let Some(granted) = res.get("granted") {
                    out.insert("granted".into(), granted.clone());
                }
            }
            if let Some(w) = item.get("warning").filter(|v| !v.is_null()) {
                out.insert("warning".into(), w.clone());
            }
            if let Some(c) = item.get("correction").filter(|v| !v.is_null()) {
                out.insert("correction".into(), c.clone());
            }
            *item = Value::Object(out);
        }
    }
    d
}

/// An owner's correction in words: `corrected by owner: classify.category="dining"`.
fn correction_text(c: &Value) -> Option<String> {
    let fields = c["fields"].as_object()?;
    let step = s(c, "step");
    let set = fields.iter().map(|(k, v)| format!("{step}.{k}={v}")).collect::<Vec<_>>().join(" ");
    Some(super::output::sanitize_terminal(&format!("corrected by {}: {set}", s(c, "by"))))
}


pub(crate) fn follow_command(op: &Op, client: &mut Client) -> i32 {
    let id = match target(op, "a summon ID") {
        Ok(id) => id,
        Err(e) => return finish(Err(e), op.json, |_| {}),
    };
    let mut after: i64 = 0;
    let mut started: Option<i64> = None;
    const BATCH: usize = 200;
    loop {
        let info = match client.call("get", json!({"summon": id})) {
            Ok(d) => d,
            Err(e) => return finish(Err(e), op.json, |_| {}),
        };
        if started.is_none() {
            started = info["started"].as_i64();
        }
        loop {
            let ev = match client.call("events", json!({"summon": id, "after": after, "limit": BATCH})) {
                Ok(e) => e,
                Err(e) => return finish(Err(e), op.json, |_| {}),
            };
            let count = ev.as_array().map(Vec::len).unwrap_or(0);
            if let Some(arr) = ev.as_array() {
                for item in arr {
                    if let Some(seq) = item["seq"].as_i64() {
                        after = after.max(seq);
                    }
                    if op.json {
                        println!("{item}");
                    } else {
                        super::output::print_ledger_event(item, started.unwrap_or(0));
                    }
                }
            }
            if count < BATCH {
                break;
            }
        }
        if info["status"].as_str() == Some("ended") {
            return outcome_exit(s(&info, "outcome"));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p1_petition_explain_lines_escape_model_and_core_text() {
        // A primer an injected model reply could produce: clear screen, move
        // the cursor, an OSC 8 hyperlink and title set, an 8-bit CSI, a bidi
        // override, and a forged status line after a newline.
        let primer = "looks safe\u{1b}[2J\u{1b}[1;1H\u{1b}]8;;https://x.test\u{7}click\u{1b}]8;;\u{7}\u{1b}]0;title\u{7}\u{9b}31m\u{202e}evil\u{2066}\r\nstatus: approved";
        let d = json!({
            "advisory_status": "ok\u{1b}[8m",
            "layer0": {"petition_id": "p-1\u{1b}[A", "ritual": "r\u{0}", "reagent": "file\u{85}", "action": "write_text\u{200f}"},
            "layer1": {"plain_primer": primer},
        });
        let lines = petition_explain_lines(&d);
        assert_eq!(lines.len(), 2, "a newline in model text must not add a line: {lines:?}");
        for line in &lines {
            for c in line.chars() {
                assert!(
                    !(c.is_control()
                        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')),
                    "unescaped {:?} (U+{:04X}) in {line:?}",
                    c,
                    c as u32
                );
            }
        }
        assert!(lines[1].starts_with("  primer: looks safe⟦U+001B⟧[2J"), "{}", lines[1]);
        assert!(lines[1].contains("⟦U+000A⟧status: approved"), "{}", lines[1]);
        assert!(lines[0].starts_with("p-1⟦U+001B⟧[A · r⟦U+0000⟧ (file⟦U+0085⟧.write_text⟦U+200F⟧)"), "{}", lines[0]);
    }

    #[test]
    fn the_progress_line_rolls_up_the_whole_tree() {
        let root = json!({"id": "s-1", "ritual": "bughunt-test", "status": "running", "done": 3, "total": 25, "requests": 41, "tokens": 223555});
        let tree = vec![
            json!({"id": "s-2", "parent": "s-1", "ritual": "bughunt-gather", "status": "ended", "outcome": "returned", "depth": 1}),
            json!({"id": "s-3", "parent": "s-1", "ritual": "bughunt-triage", "status": "ended", "outcome": "invalid", "depth": 1}),
            json!({"id": "s-4", "parent": "s-1", "ritual": "bughunt-verdict", "status": "running", "done": 1, "total": 4, "depth": 1}),
            json!({"id": "s-5", "parent": "s-4", "ritual": "bughunt-compile", "status": "running", "depth": 2}),
            json!({"id": "s-6", "parent": "s-1", "ritual": "bughunt-triage", "status": "ended", "outcome": "cancelled", "depth": 1}),
        ];
        let line = progress_line(&root, Some(&tree), 723_000);
        assert_eq!(
            line,
            "3/25 · bughunt-verdict › bughunt-compile · 5 children, 2 failed · 41 requests · 223,555 tokens · 12:03"
        );
        let quiet = progress_line(&json!({"requests": 0, "tokens": 0, "done": 0, "total": 0}), Some(&[]), 1500);
        assert_eq!(quiet, "0 requests · 0 tokens · 00:01");
        let unknown = progress_line(&root, None, 1000);
        assert!(!unknown.contains("children"), "no tree, no rollup: {unknown}");
    }

    fn strip_sgr(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' && chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ch == 'm' {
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
    fn petition_display_escapes_control_sequences() {
        let list = json!([{
            "id": "p-esc1",
            "created": 0,
            "ritual": "on-call",
            "summon": "s-1",
            "operation": "cmd.write",
            "arguments": {"service": "pay\u{009B}2J\u{202E}evil"},
            "because": {
                "decide": {"reason": "looks safe\x1b[2J\x1b[1AArguments: harmless\r\nok\tindented\nline2"}
            }
        }]);
        let rendered = strip_sgr(&petition_list_lines(&list).join("\n"));
        assert!(!rendered.contains('\x1b'), "raw ESC leaked into petition list:\n{rendered}");
        assert!(!rendered.contains('\r'), "raw CR leaked into petition list:\n{rendered}");
        assert!(!rendered.contains('\u{009B}'), "raw CSI leaked into petition list:\n{rendered}");
        assert!(!rendered.contains('\u{202E}'), "raw RLO bidi leaked into petition list:\n{rendered}");
        assert!(rendered.contains("⟦U+001B⟧[2J"), "ESC should be rendered visibly:\n{rendered}");
        assert!(rendered.contains("ok\tindented\nline2"), "tab and newline should be preserved:\n{rendered}");

        let decided = json!({
            "decided": [{
                "id": "p-esc1",
                "status": "failed",
                "operation": "cmd.write",
                "arguments": {"service": "pay\u{202E}"},
                "result": {"error": "boom \x1b[31mred\x1b[0m"},
                "warning": "warn \x1b[2Jhidden"
            }],
            "waiting": []
        });
        let dec_rendered = strip_sgr(&petition_decision_lines(&decided).join("\n"));
        assert!(!dec_rendered.contains('\x1b'), "raw ESC leaked into decision output:\n{dec_rendered}");
        assert!(!dec_rendered.contains('\u{202E}'), "raw bidi leaked into decision output:\n{dec_rendered}");
        assert!(dec_rendered.contains("⟦U+001B⟧[31m"), "ESC should be visible:\n{dec_rendered}");
        assert!(dec_rendered.contains("⟦U+001B⟧[2Jhidden"), "warning ESC should be visible:\n{dec_rendered}");
    }

    #[test]
    fn an_emended_petition_shows_its_correction_and_a_plain_one_does_not() {
        let correction = json!({"step": "classify", "fields": {"category": "dining\x1b[2J"}, "by": "owner", "at": 1});
        let decided = json!({"decided": [
            {"id": "p-1", "status": "denied", "operation": "file.write_text", "arguments": {}, "result": null, "correction": correction},
            {"id": "p-2", "status": "denied", "operation": "file.write_text", "arguments": {}, "result": null},
        ], "waiting": []});
        let lines: Vec<String> = petition_decision_lines(&decided).iter().map(|l| strip_sgr(l)).collect();
        let shown = lines.iter().filter(|l| l.contains("corrected by owner")).collect::<Vec<_>>();
        assert_eq!(shown.len(), 1, "{lines:?}");
        assert!(shown[0].contains("classify.category=\"dining"), "{lines:?}");
        assert!(!lines.join("\n").contains('\x1b'), "{lines:?}");
    }

    #[test]
    fn r22_0005_progress_line_terminates_on_cyclic_parent_links() {
        let root = json!({"requests": 1, "tokens": 10});
        // Self-cycle and 2-node parent cycle must terminate cleanly without OOM
        let self_cycle = vec![json!({"id": "a", "parent": "a", "ritual": "r1", "status": "running", "depth": 1})];
        let line1 = progress_line(&root, Some(&self_cycle), 100);
        assert!(line1.contains("r1"), "{line1}");

        let two_cycle = vec![
            json!({"id": "a", "parent": "b", "ritual": "ra", "status": "running", "depth": 1}),
            json!({"id": "b", "parent": "a", "ritual": "rb", "status": "running", "depth": 2}),
        ];
        let line2 = progress_line(&root, Some(&two_cycle), 100);
        assert!(line2.contains("ra › rb"), "{line2}");
    }

    #[test]
    fn r22_0005_petition_list_rehearse_and_fence_sanitize_and_avoid_utf8_panic() {
        let evil = "ok\x1b[2J\u{202e}spoof";
        let list = json!([
            {"id": "p-1", "created": 0, "ritual": evil, "summon": "s-1", "operation": evil, "arguments": {}, "held_by": [evil]},
            {"id": "p-2", "created": 0, "ritual": evil, "summon": "s-2", "operation": evil, "arguments": {}, "held_by": [evil]},
        ]);
        let rendered = strip_sgr(&petition_list_lines(&list).join("\n"));
        assert!(!rendered.contains('\x1b'), "ESC leaked in petition_list_lines:\n{rendered}");
        assert!(!rendered.contains('\u{202e}'), "RLO leaked in petition_list_lines:\n{rendered}");

        // Multibyte UTF-8 hash in rehearse binding must not panic on char boundary
        let binding = json!({"name": evil, "chars": 42, "hash": "🔥🔥🔥abcdef0123456789"});
        let bline = format_rehearse_binding(&binding);
        assert!(!bline.contains('\x1b') && !bline.contains('\u{202e}'), "{bline}");
        assert!(bline.contains("🔥🔥🔥abcdef012"), "{bline}");

        // Fence output sanitizes all untrusted fields
        let fences = json!([{"fence_key": evil, "step": evil, "operation": evil, "state": evil, "error": evil}]);
        let flines = format_fence_lines(&fences, true).join("\n");
        assert!(!flines.contains('\x1b') && !flines.contains('\u{202e}'), "{flines}");
    }

    #[test]
    fn r22_0005_petition_emend_rejects_malformed_args_and_empty_fields() {
        // Trailing positional lacking '=' must fail closed
        assert!(parse_petition_emend_args(&["p-1".into(), "field=val".into(), "bogus_no_eq".into()]).is_err());
        // Empty ids
        assert!(parse_petition_emend_args(&["field=val".into()]).is_err());
        // Empty correction list
        assert!(parse_petition_emend_args(&["p-1".into()]).is_err());
        // Empty field name
        assert!(parse_petition_emend_args(&["p-1".into(), "=val".into()]).is_err());
        // Empty id
        assert!(parse_petition_emend_args(&["  ".into(), "field=val".into()]).is_err());
        // Valid call succeeds
        let (ids, fields) = parse_petition_emend_args(&["p-1".into(), "cat=receipts".into()]).unwrap();
        assert_eq!(ids, vec!["p-1".to_string()]);
        assert_eq!(fields["cat"], json!("receipts"));
    }
}
