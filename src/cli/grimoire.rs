//! `summonr inscribe` and `summonr grimoire` CLI handlers.

use crate::cli;
use crate::cli::output::count;
use crate::grammar::Op;
use crate::rpc;
use crate::theme::{bold, paint, Ink};
use crate::util::fmt_ago;
use crate::{cwd, effects, finish, print_warnings, row, rubric, s, syntax_at, target};
use serde_json::json;

pub(crate) fn inscribe_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let res = if let Some(sess) = &op.session {
                target(op, "a ritual name").and_then(|ritual| {
                    client.call(
                        "session_inscribe",
                        json!({"session": sess, "ritual": ritual, "replace": op.replace}),
                    )
                })
            } else {
                target(op, "a ritual file").and_then(|path| {
                    client.call(
                        "inscribe",
                        json!({"path": path, "cwd": cwd(), "name": op.name, "replace": op.replace}),
                    )
                })
            };
            finish(res, json_out, |d| match d["inscribed"].as_array() {
                // A directory, children first.
                Some(all) => {
                    for r in all {
                        let state = if r["unchanged"] == true { "unchanged" } else { "inscribed" };
                        println!(
                            "  {} v{} {}",
                            bold(Ink::Bone, s(r, "ritual")),
                            r["version"],
                            paint(Ink::Dim, state)
                        );
                        print_warnings(&r["warnings"]);
                    }
                    println!("{} from {}, in dependency order.", count(all.len() as u64, "ritual", "rituals"), s(d, "directory"));
                }
                None => {
                    if d["unchanged"] == true {
                        println!(
                            "{} is already inscribed as version {} with these exact contents.",
                            s(d, "ritual"),
                            d["version"]
                        );
                    } else {
                        println!(
                            "Inscribed {} as version {}.",
                            bold(Ink::Bone, s(d, "ritual")),
                            d["version"]
                        );
                    }
                    row("hash", s(d, "hash"));
                    effects(&d["effects"]);
                    print_warnings(&d["warnings"]);
                }
            })
}

pub(crate) fn grimoire_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
    match op.positionals.first().map(String::as_str) {
            Some("read") => {
                let res = op
                    .positionals
                    .get(1)
                    .cloned()
                    .ok_or_else(|| syntax_at(1, "name the ritual: grimoire read NAME"))
                    .and_then(|name| {
                        client.call("ritual_read", json!({"name": name, "version": op.version}))
                    });
                finish(res, json_out, |d| {
                    rubric(&format!("{} · version {}", s(d, "ritual"), d["version"]));
                    row("hash", s(d, "hash"));
                    let grants = d["grants"].as_array().map(Vec::as_slice).unwrap_or_default();
                    if grants.is_empty() {
                        row("grants", "none");
                    }
                    for g in grants {
                        row("grant", &format!("{}.{}{}", s(g, "reagent"), s(g, "action"), cli::output::grant_scope(g)));
                    }
                    match d["baseline"].as_object() {
                        Some(b) => row(
                            "baseline",
                            &format!(
                                "{} · accuracy {:.0}% over {} · recorded {}",
                                b["set"].as_str().unwrap_or(""),
                                b["account"]["accuracy"].as_f64().unwrap_or(0.0) * 100.0,
                                count(b["account"]["cases"].as_u64().unwrap_or(0), "case", "cases"),
                                fmt_ago(b["created"].as_i64().unwrap_or(0))
                            ),
                        ),
                        None => row("baseline", "none recorded"),
                    }
                    print_warnings(&d["warnings"]);
                    println!(
                        "{}",
                        serde_yaml::to_string(&d["definition"]).unwrap_or_default()
                    );
                })
            }
            Some(other) => finish(
                Err(syntax_at(1, format!(
                    "unknown grimoire operation `{other}`; try `grimoire` or `grimoire read NAME`"
                ))),
                json_out,
                |_| {},
            ),
            None => finish(client.call("rituals", json!({})), json_out, |d| {
                let rows = d.as_array().map(Vec::as_slice).unwrap_or_default();
                if rows.is_empty() {
                    println!("{}", paint(Ink::Dim, "The grimoire is empty. To inscribe a ritual, run `summonr inscribe ./ritual.yaml`."));
                }
                for r in rows {
                    println!(
                        "{} {} {}",
                        bold(Ink::Bone, &format!("{:<22}", s(r, "ritual"))),
                        paint(Ink::Gold, &format!("v{}", r["version"])),
                        paint(
                            Ink::Dim,
                            &format!(
                                "{}{} · saved {}",
                                r["model"].as_str().unwrap_or("no model of its own"),
                                if r["baseline"] == true {
                                    " · baseline recorded"
                                } else {
                                    ""
                                },
                                fmt_ago(r["saved"].as_i64().unwrap_or(0))
                            )
                        )
                    );
                    if !s(r, "description").is_empty() {
                        println!("  {}", paint(Ink::Dim, s(r, "description")));
                    }
                }
            }),
    }
}
