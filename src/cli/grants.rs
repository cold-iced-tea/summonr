//! `summonr allow` (`grant`) and `summonr revoke` CLI handlers.

use crate::cli;
use crate::cli::output::count;
use crate::grammar::Op;
use crate::rpc;
use crate::theme::{bold, paint, Ink};
use crate::{finish, s, target, Style};
use serde_json::{json, Value};

pub(crate) fn grant_confirm_command(op: &Op, style: Style, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let res = target(op, "a ritual name").and_then(|name| {
                client.call("grant_confirm", json!({"ritual": name, "expected_hash": op.expected_hash}))
            });
            finish(res, json_out, |d| {
                let pending = d["pending"].as_array().map(Vec::as_slice).unwrap_or_default();
                let confirmed = d["confirmed"].as_array().map_or(0, Vec::len);
                if confirmed == 0 && pending.is_empty() {
                    let state = if d["active"] == true { "its grants are active for" } else { "no grants are active for" };
                    println!("No suspended grants for {}; {state} version {}.", s(d, "ritual"), d["version"]);
                    return;
                }
                if confirmed == 0 {
                    println!("Review only — nothing approved yet.");
                    println!("Review suspended grants for {} at {}.", s(d, "ritual"), s(d, "hash"));
                    for grant in pending {
                        println!("  {}.{}{}", s(grant, "reagent"), s(grant, "action"), cli::output::grant_scope(grant));
                    }
                } else {
                    println!("Confirmed {} for {} at {}.", count(confirmed as u64, "grant", "grants"), s(d, "ritual"), s(d, "hash"));
                }
                for diff in d["effect_diff"].as_array().into_iter().flatten() {
                    println!("Changes since {}", s(diff, "from_hash"));
                    for diagnostic in diff["previous_diagnostics"].as_array().into_iter().flatten() {
                        println!("  Previous contract: {}", diagnostic.as_str().unwrap_or(""));
                    }
                    for (key, marker) in [("removed", "-"), ("added", "+")] {
                        for effect in diff[key].as_array().into_iter().flatten() {
                            println!("  {marker} {} {} ({})", s(effect, "step"), s(effect, "what"), s(effect, "effect"));
                            for note in effect["notes"].as_array().into_iter().flatten() {
                                println!("      {}", note.as_str().unwrap_or(""));
                            }
                        }
                    }
                    for change in diff["definition_diff"].as_array().into_iter().flatten() {
                        println!("  {} {}", s(change, "kind"), s(change, "path"));
                        if s(change, "kind") != "added" {
                            println!("    - {}", change["before"]);
                        }
                        if s(change, "kind") != "removed" {
                            println!("    + {}", change["after"]);
                        }
                    }
                    if diff["removed"].as_array().is_some_and(Vec::is_empty)
                        && diff["added"].as_array().is_some_and(Vec::is_empty)
                        && diff["definition_diff"].as_array().is_some_and(Vec::is_empty)
                        && diff["previous_diagnostics"].as_array().is_some_and(Vec::is_empty)
                    {
                        println!("  No changes.");
                    }
                }
                if let Some(command) = d["next"].as_str().or_else(|| d["confirm_command"].as_str()) {
                    if style == Style::Keyword {
                        println!("Keyword spelling: summonr grant {} confirm hash {}", s(d, "ritual"), s(d, "hash"));
                    }
                    println!("To approve exactly this version, run: {command}");
                }
            })
}

pub(crate) fn grant_list_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let res = client.call("grant_list", json!({"ritual": op.positionals.get(1)}));
            finish(res, json_out, |d| {
                let grants = d["grants"].as_array().map(Vec::as_slice).unwrap_or_default();
                let mut bindings = std::collections::BTreeMap::<_, Vec<_>>::new();
                for grant in grants {
                    bindings.entry((s(grant, "ritual"), s(grant, "hash"))).or_default().push(grant);
                }
                let mut previous = None;
                for ((ritual, hash), rows) in bindings {
                    if previous != Some(ritual) {
                        println!("{ritual}");
                        let names: Vec<_> = rows[0]["familiars"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                        if !names.is_empty() {
                            println!("  Familiars allowed to invoke: {}", names.join(", "));
                        }
                        previous = Some(ritual);
                    }
                    let hash = if hash.is_empty() { "unknown" } else { hash.get(..12).unwrap_or(hash) };
                    let state = if rows[0]["suspended"] == true { "suspended for the latest version" } else { "active" };
                    println!("  {hash} · {state}");
                    let tools: Vec<_> = rows.iter().map(|grant| format!("{}.{}", s(grant, "reagent"), s(grant, "action"))).collect();
                    let width = tools.iter().map(String::len).max().unwrap_or(0);
                    for (tool, grant) in tools.iter().zip(rows) {
                        let scope = cli::output::grant_scope(grant);
                        if scope.is_empty() {
                            println!("    {tool}");
                        } else {
                            println!("    {tool:<width$}{scope}");
                        }
                    }
                }
                if grants.is_empty() {
                    println!("No standing grants.");
                }
            })
}

pub(crate) fn grant_check_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let ritual = op.positionals.get(1).cloned();
            let res = client.call("grant_check", json!({"ritual": ritual}));
            finish(res, json_out, |d| {
                for r in d["rituals"].as_array().into_iter().flatten() {
                    let missing = r["missing"].as_array().map(Vec::as_slice).unwrap_or_default();
                    let state = match (missing.is_empty(), r["called_by"].as_str()) {
                        (true, _) => paint(Ink::Verdigris, "granted"),
                        (false, Some(by)) => paint(Ink::Dim, &format!("runs under {by}'s grants; needs these only if invoked directly")),
                        (false, None) => paint(Ink::Rubric, "missing"),
                    };
                    println!("{} v{} {}", bold(Ink::Bone, s(r, "ritual")), r["version"], state);
                    for (m, c) in missing.iter().zip(r["grant_commands"].as_array().into_iter().flatten()) {
                        println!("  {}", m.as_str().unwrap_or(""));
                        println!("    {}", paint(Ink::Dim, c.as_str().unwrap_or("")));
                    }
                    for t in r["scoped_by_inputs"].as_array().into_iter().flatten() {
                        println!("  {} {}", t.as_str().unwrap_or(""), paint(Ink::Dim, "is scoped by an input; checked when the ritual is run"));
                    }
                }
                if d["ready"] == true {
                    println!("Ready: every ritual that can be invoked has the authority it declares.");
                }
            })
}

pub(crate) fn grant_or_revoke_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let res = target(op, "a ritual name").and_then(|name| {
                let mut body = json!({"ritual": name, "scopes": op.scopes, "on": op.on, "into": op.into, "expected_hash": op.expected_hash});
                if op.verb == "grant" && op.confirm {
                    body["confirm"] = json!(true);
                }
                client.call(&op.verb, body)
            });
            finish(res, json_out, |d| {
                let (key, word) = if op.verb == "grant" {
                    ("granted", "Granted")
                } else {
                    ("revoked", "Revoked")
                };
                let items = d[key].as_array().map(Vec::as_slice).unwrap_or_default();
                if items.is_empty() {
                    println!("Nothing matched.");
                }
                for g in items {
                    println!(
                        "{word} {} {}.{}{}",
                        s(d, "ritual"),
                        s(g, "reagent"),
                        s(g, "action"),
                        paint(Ink::Dim, &cli::output::grant_scope(g))
                    );
                }
                if let Some(open) = d["open_target_steps"].as_array().filter(|a| !a.is_empty()) {
                    let list: Vec<_> = open.iter().filter_map(Value::as_str).collect();
                    println!(
                        "  {}",
                        paint(
                            Ink::Gold,
                            &format!("warning: unwarded write targets (open_target: true) on step(s): {}", list.join(", "))
                        )
                    );
                }
            })
}
