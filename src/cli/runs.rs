//! Run lifecycle and inspection CLI handlers (`graveyard`, `banish`, `revive`, `recast`, `await`, `elegy`, `ledger`, `glean`).

use crate::cli;
use crate::cli::invoke::wait_for;
use crate::cli::output::count;
use crate::grammar::Op;
use crate::rpc::{self, RpcErr};
use crate::theme::{self, bold, paint, Ink};
use crate::{cwd, elegy_summary, finish, ledger, list, outcome_exit, print_result, row, rubric, s, syntax_at, target};
use serde_json::{json, Value};

pub(crate) fn graveyard_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
    match &op.children {
            Some(parent) if op.recursive => finish(
                client.call("list", json!({"scope": "children", "summon": parent, "limit": 10000, "recursive": true})),
                json_out,
                |d| {
                    let rows = d.as_array().cloned().unwrap_or_default();
                    if rows.is_empty() {
                        println!("{}", paint(Ink::Dim, "That run has no child summons."));
                    }
                    for r in rows {
                        let indent = "  ".repeat(r["depth"].as_u64().unwrap_or(1).saturating_sub(1) as usize);
                        let (word, ink) = theme::state_word(s(&r, "status"), r["outcome"].as_str());
                        println!(
                            "{indent}{} {} v{} {} {}",
                            s(&r, "id"),
                            bold(Ink::Bone, s(&r, "ritual")),
                            r["version"],
                            paint(ink, word),
                            paint(Ink::Dim, &format!("{} · {}", count(r["requests"].as_u64().unwrap_or(0), "request", "requests"), count(r["tokens"].as_u64().unwrap_or(0), "token", "tokens")))
                        );
                    }
                },
            ),
            // A big run's children (hunts, chunks) without reading its record.
            Some(parent) => finish(
                client.call("list", json!({"scope": "children", "summon": parent, "limit": 1000})),
                json_out,
                |d| list(d, "That run has no child summons."),
            ),
            None => {
                let mut req = json!({"scope": "ended", "limit": op.limit.unwrap_or(40)});
                if let Some(before) = &op.before {
                    req["before"] = json!(before);
                }
                finish(client.call("list", req), json_out, |d| {
                    list(d, "No summon has ended yet.");
                })
            }
    }
}

pub(crate) fn banish_all_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            // Every running summon in this home; a root's children stop with it.
            let res = client.call("list", json!({"scope": "active"})).and_then(|active| {
                let mut stopped = Vec::new();
                for r in active.as_array().into_iter().flatten().filter(|r| r["parent"].is_null()) {
                    let id = s(r, "id").to_string();
                    client.call("cancel", json!({"summon": id}))?;
                    stopped.push(json!({"summon": id, "ritual": r["ritual"]}));
                }
                Ok(json!({"stopped": stopped}))
            });
            finish(res, json_out, |d| {
                let all = d["stopped"].as_array().cloned().unwrap_or_default();
                if all.is_empty() {
                    println!("Nothing is running.");
                }
                for r in &all {
                    println!("Banishing {} ({}).", s(r, "summon"), s(r, "ritual"));
                }
                if !all.is_empty() {
                    println!("Commands and plain-HTTP model requests stop at once; an HTTPS backend may keep generating.");
                }
            })
}

pub(crate) fn banish_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let res = target(op, "a summon ID")
                .and_then(|id| client.call("cancel", json!({"summon": id})));
            finish(res, json_out, |d| {
                println!(
                    "Banishing {}. Commands and plain-HTTP model requests stop at once; an HTTPS backend may keep generating.",
                    s(d, "summon")
                );
            })
}

pub(crate) fn finish_completed_run(res: Result<Value, RpcErr>, json_out: bool) -> i32 {
    let code = res
        .as_ref()
        .map(|d| outcome_exit(s(d, "outcome")))
        .unwrap_or(0);
    let shown = finish(res, json_out, |d| {
        print_result(d);
        elegy_summary(d);
    });
    if shown != 0 {
        shown
    } else {
        code
    }
}

pub(crate) fn revive_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let res = target(op, "a summon ID")
        .and_then(|id| client.call("revive", json!({"summon": id})))
        .and_then(|accepted| {
            let id = s(&accepted, "summon").to_string();
            wait_for(client, &id, op)
        });
    finish_completed_run(res, op.json)
}

pub(crate) fn recast_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let res = (|| -> Result<Value, RpcErr> {
        let id = op
            .positionals
            .first()
            .ok_or_else(|| syntax_at(op.positionals.len(), "use: recast RUN STEP [through MODEL]"))?;
        let step = op
            .positionals
            .get(1)
            .ok_or_else(|| syntax_at(op.positionals.len(), "use: recast RUN STEP [through MODEL]"))?;
        let accepted = client.call(
            "recast",
            json!({"summon": id, "from_step": step, "model": op.model}),
        )?;
        let new_id = s(&accepted, "summon").to_string();
        wait_for(client, &new_id, op)
    })();
    finish_completed_run(res, op.json)
}

pub(crate) fn await_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let res = target(op, "a summon ID").and_then(|id| wait_for(client, &id, op));
    finish_completed_run(res, op.json)
}

pub(crate) fn elegy_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let res = target(op, "a summon ID").and_then(|id| {
                let id = cli::invoke::resolve_run(client, &id)?;
                if op.brief {
                    return client.call("get", json!({"summon": id, "brief": true}));
                }
                let mut d = client.call("get", json!({"summon": id}))?;
                let resolved = s(&d, "id").to_string();
                d["events"] = client.call(
                    "events",
                    json!({"summon": resolved, "slim": !json_out, "limit": 5000}),
                )?;
                d["children"] = match client.call("list", json!({"scope": "children", "summon": resolved})) {
                    Ok(v) => v,
                    Err(e) if e.code == "not_authorized" => json!([]),
                    Err(e) => return Err(e),
                };
                d["petitions"] =
                    client.call("petitions", json!({"status": "all", "summon": resolved}))?;
                Ok(d)
            });
            finish(res, json_out, |d| {
                rubric(&format!(
                    "INCIPIT · {} {}",
                    theme::sigil(s(d, "id")),
                    s(d, "id")
                ));
                row(
                    "ritual",
                    &format!(
                        "{} · version {} · {}",
                        s(d, "ritual"),
                        d["version"],
                        s(d, "hash")
                    ),
                );
                row("model", d["model"].as_str().unwrap_or("none of its own"));
                row("inputs", &cli::output::sanitize_terminal(&d["inputs"].to_string()));
                row("mana", &d["mana"].to_string());
                if let Some(p) = d["parent"].as_str() {
                    row("lineage", &format!("called by {p}"));
                }
                for c in d["children"].as_array().into_iter().flatten() {
                    row(
                        "child",
                        &format!(
                            "{} {} ({})",
                            s(c, "id"),
                            s(c, "ritual"),
                            c["outcome"].as_str().unwrap_or("running")
                        ),
                    );
                }
                for p in d["petitions"].as_array().into_iter().flatten() {
                    row(
                        "petition",
                        &format!(
                            "{} {} {} ({})",
                            s(p, "id"),
                            s(p, "operation"),
                            cli::output::sanitize_terminal(&p["arguments"].to_string()),
                            s(p, "status")
                        ),
                    );
                }
                rubric("LEDGER");
                ledger(&d["events"], d["started"].as_i64().unwrap_or(0));
                if d["status"] == "ended" {
                    rubric("RESULT");
                    print_result(d);
                    elegy_summary(d);
                }
                println!(
                    "{}",
                    paint(
                        Ink::Dim,
                        "  Exact outgoing payloads: add `returning json` (`--json`)."
                    )
                );
            })
}

pub(crate) fn ledger_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let res = target(op, "a summon ID").and_then(|id| {
                let id = cli::invoke::resolve_run(client, &id)?;
                let d = client.call("get", json!({"summon": id}))?;
                let resolved = s(&d, "id").to_string();
                let ev = client.call(
                    "events",
                    json!({"summon": resolved, "slim": !json_out, "limit": 5000}),
                )?;
                Ok(json!({"summon": resolved, "started": d["started"], "events": ev}))
            });
            finish(res, json_out, |d| {
                ledger(&d["events"], d["started"].as_i64().unwrap_or(0));
            })
}

pub(crate) fn glean_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let res = target(op, "a ritual name").and_then(|name| {
                let count = match op.positionals.get(1) {
                    Some(n) => Some(
                        n.parse::<u64>()
                            .map_err(|_| RpcErr::invalid(format!("`{n}` is not a count")))?,
                    ),
                    None => None,
                };
                client.call(
                    "glean",
                    json!({"ritual": name, "count": count, "against": op.against, "cwd": cwd()}),
                )
            });
            finish(res, json_out, |d| {
                let cases = d["cases"].as_array().cloned().unwrap_or_default();
                println!("# {} gleaned from real runs of {} ({} eligible, {} skipped as duplicates).", count(cases.len() as u64, "unlabeled case", "unlabeled cases"), s(d, "ritual"), d["eligible_runs"], d["skipped_duplicates"]);
                println!("# `observed` is what the ritual answered. Fill in `expect` with what is correct,");
                println!("# then append these lines under `cases:` in your assay set. Unlabeled cases cannot be scored.");
                for c in cases {
                    println!("- {c}");
                }
            })
}

/// `pool [list | draws | kill <name>]`: inspect or kill owner-declared spending pools.
pub(crate) fn pool_command(op: &Op, client: &mut rpc::Client) -> i32 {
    match op.positionals.first().map(String::as_str) {
        None | Some("list") => {
            finish(client.call("pool_list", json!({})), op.json, |d| {
                let pools = d.as_array().cloned().unwrap_or_default();
                if pools.is_empty() {
                    println!("{}", paint(Ink::Dim, "No spending pools. Declare them under `pools:` in config.yaml."));
                }
                let usd = |v: &Value| crate::util::fmt_cost_microusd(v.as_u64().unwrap_or(0));
                for p in pools {
                    let mut tags = Vec::new();
                    if p["kind"].as_str() == Some("exploration") {
                        tags.push("exploration".to_string());
                    }
                    if let Some(cc) = p["cost_center"].as_str() {
                        tags.push(format!("cost_center={cc}"));
                    }
                    if p["killed"].as_bool() == Some(true) {
                        tags.push("KILLED".to_string());
                    } else if p["expired"].as_bool() == Some(true) {
                        tags.push("EXPIRED".to_string());
                    }
                    let tag_str = if tags.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", tags.join(", "))
                    };
                    let mut headline_parts = Vec::new();
                    if p.get("budget_microusd").is_some() {
                        headline_parts.push(format!(
                            "{} left of {}",
                            usd(&p["remaining_microusd"]),
                            usd(&p["budget_microusd"]),
                        ));
                    }
                    if let Some(tok) = p.get("tokens").and_then(Value::as_object) {
                        headline_parts.push(format!(
                            "{} / {} tokens left",
                            tok["remaining"].as_u64().unwrap_or(0),
                            tok["budget"].as_u64().unwrap_or(0),
                        ));
                    }
                    if let Some(req) = p.get("requests").and_then(Value::as_object) {
                        headline_parts.push(format!(
                            "{} / {} requests left",
                            req["remaining"].as_u64().unwrap_or(0),
                            req["budget"].as_u64().unwrap_or(0),
                        ));
                    }
                    if let Some(tm) = p.get("time_ms").and_then(Value::as_object) {
                        headline_parts.push(format!(
                            "{} / {} time left",
                            crate::util::fmt_duration_ms(tm["remaining"].as_u64().unwrap_or(0)),
                            crate::util::fmt_duration_ms(tm["budget"].as_u64().unwrap_or(0)),
                        ));
                    }
                    println!(
                        "  {}  {} every {}{}",
                        bold(Ink::Bone, s(&p, "name")),
                        headline_parts.join(" · "),
                        s(&p, "every"),
                        tag_str,
                    );
                    let mut detail_parts = Vec::new();
                    if p.get("budget_microusd").is_some() {
                        detail_parts.push(format!(
                            "spent {} · reserved {}",
                            usd(&p["spent_microusd"]),
                            usd(&p["reserved_microusd"]),
                        ));
                    }
                    if let Some(tok) = p.get("tokens").and_then(Value::as_object) {
                        detail_parts.push(format!(
                            "tokens spent {} · reserved {}",
                            tok["spent"].as_u64().unwrap_or(0),
                            tok["reserved"].as_u64().unwrap_or(0),
                        ));
                    }
                    if let Some(req) = p.get("requests").and_then(Value::as_object) {
                        detail_parts.push(format!(
                            "requests spent {} · reserved {}",
                            req["spent"].as_u64().unwrap_or(0),
                            req["reserved"].as_u64().unwrap_or(0),
                        ));
                    }
                    if let Some(tm) = p.get("time_ms").and_then(Value::as_object) {
                        detail_parts.push(format!(
                            "time spent {} · reserved {}",
                            crate::util::fmt_duration_ms(tm["spent"].as_u64().unwrap_or(0)),
                            crate::util::fmt_duration_ms(tm["reserved"].as_u64().unwrap_or(0)),
                        ));
                    }
                    let shadow = p["shadow_cost_microusd"].as_u64().unwrap_or(0);
                    if shadow > 0 {
                        detail_parts.push(format!(
                            "shadow cost {} (reported)",
                            crate::util::fmt_cost_microusd(shadow)
                        ));
                    }
                    if !detail_parts.is_empty() {
                        println!("      {}", paint(Ink::Dim, &detail_parts.join(" · ")));
                    }
                    if let Some(wms) = p.get("watermarks").and_then(Value::as_array) {
                        if !wms.is_empty() {
                            let labels: Vec<String> = wms
                                .iter()
                                .map(|w| {
                                    format!(
                                        "{} {}%",
                                        w["dimension"].as_str().unwrap_or(""),
                                        w["threshold_pct"].as_u64().unwrap_or(0),
                                    )
                                })
                                .collect();
                            println!(
                                "      {}",
                                paint(Ink::Dim, &format!("watermarks crossed: {}", labels.join(", "))),
                            );
                        }
                    }
                }
            })
        }
        Some("kill") => {
            let Some(name) = op.positionals.get(1) else {
                return finish(
                    Err(syntax_at(1, "pool kill requires a pool name")),
                    op.json,
                    |_| {},
                );
            };
            finish(client.call("pool_kill", json!({"pool": name})), op.json, |d| {
                println!("killed spending pool {}", bold(Ink::Bone, s(d, "pool")));
            })
        }
        Some("draws") => {
            let pool = op
                .positionals
                .get(1)
                .cloned()
                .or_else(|| op.pool_filter.clone());
            let params = json!({
                "pool": pool,
                "cost_center": op.cost_center,
                "filter_caller": op.caller_filter,
                "ritual_hash": op.ritual_hash,
                "limit": op.limit,
            });
            finish(client.call("pool_draws", params), op.json, |d| {
                let draws = d.as_array().cloned().unwrap_or_default();
                if draws.is_empty() {
                    println!("{}", paint(Ink::Dim, "No pool draws recorded."));
                    return;
                }
                for row in draws {
                    let cost = row["cost_microusd"]
                        .as_u64()
                        .map(crate::util::fmt_cost_microusd)
                        .unwrap_or_else(|| "pending".into());
                    let shadow = row["shadow_cost_microusd"].as_u64().unwrap_or(0);
                    println!(
                        "  {}  {}  cost {} (shadow {})  cc={}",
                        bold(Ink::Bone, s(&row, "pool")),
                        s(&row, "summon"),
                        cost,
                        crate::util::fmt_cost_microusd(shadow),
                        row["cost_center"].as_str().unwrap_or("-"),
                    );
                }
            })
        }
        Some(other) => finish(
            Err(syntax_at(
                1,
                format!("unknown pool action `{other}`; use: pool [list | draws | kill <name>]"),
            )),
            op.json,
            |_| {},
        ),
    }
}
