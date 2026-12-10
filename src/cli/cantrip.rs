//! Bounded standing fixes (`cantrip` / plain `autofix`):
//! `list`, `promote NAME RITUAL FAMILIAR [--limit N] [--timeout WINDOW]`,
//! `cast NAME [--arg k=v ...] [--wait]`, `revoke NAME`.
use super::output::{format_row, format_rubric};
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::theme::{bold, paint, Ink};
use crate::{finish, s};
use serde_json::{json, Value};

const USAGE: &str = "autofix list | autofix promote NAME RITUAL FAMILIAR [--limit N] [--every WINDOW] | autofix cast NAME [--arg k=v ...] [--wait] | autofix revoke NAME";

pub(crate) fn cantrip_command(op: &Op, client: &mut Client) -> i32 {
    let mut words = op.positionals.iter().map(String::as_str);
    let sub = words.next();
    match sub {
        None | Some("list") => {
            if let Some(extra) = words.next() {
                return finish(
                    Err(crate::syntax_at(
                        2,
                        format!("unexpected `{extra}`: `cantrip list` takes no arguments"),
                    )),
                    op.json,
                    |_| {},
                );
            }
            let res = client.call("cantrip_list", json!({}));
            finish(res, op.json, |d| {
                let list = d.as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    println!("{}", paint(Ink::Dim, "No cantrips are registered."));
                    return;
                }
                println!("{}", format_rubric(&format!("{} CANTRIP(S)", list.len())));
                for c in &list {
                    let name = s(c, "name");
                    let ritual = s(c, "ritual");
                    let ver = c["version"].as_u64().unwrap_or(0);
                    let fam = s(c, "familiar");
                    let rem = c["remaining_uses"].as_u64().unwrap_or(0);
                    let max = c["max_uses"].as_u64().unwrap_or(0);
                    let active = if c["active"].as_bool() == Some(true) {
                        "active"
                    } else {
                        "revoked"
                    };
                    println!(
                        "  {} {} v{:<3} familiar={:<14} uses={rem}/{max} ({active})",
                        bold(Ink::Bone, &format!("{name:<20}")),
                        paint(Ink::Gold, &format!("{ritual:<20}")),
                        ver,
                        fam,
                    );
                }
            })
        }
        Some("promote") => {
            let (Some(name), Some(ritual), Some(familiar)) =
                (words.next(), words.next(), words.next())
            else {
                return finish(
                    Err(crate::syntax_at(
                        1,
                        format!("`cantrip promote` needs NAME RITUAL FAMILIAR: {USAGE}"),
                    )),
                    op.json,
                    |_| {},
                );
            };
            let mut req = json!({
                "name": name,
                "ritual": ritual,
                "familiar": familiar,
            });
            if let Some(n) = op.limit {
                req["max_uses"] = json!(n);
            }
            if let Some(w) = &op.every {
                req["every"] = json!(w);
            }
            let res = client.call("cantrip_promote", req);
            finish(res, op.json, |d| {
                println!(
                    "{} cantrip {} -> {} v{} for familiar `{}` ({} uses)",
                    paint(Ink::Verdigris, "promoted"),
                    bold(Ink::Bone, s(d, "name")),
                    paint(Ink::Gold, s(d, "ritual")),
                    d["version"],
                    s(d, "familiar"),
                    d["max_uses"],
                );
            })
        }
        Some("cast") => {
            let Some(name) = words.next() else {
                return finish(
                    Err(crate::syntax_at(
                        1,
                        "`cantrip cast` needs a cantrip NAME",
                    )),
                    op.json,
                    |_| {},
                );
            };
            let args: serde_json::Map<String, Value> = op
                .args
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect();
            let res = client.call("cantrip_cast", json!({"name": name, "args": args})).and_then(
                |cast| {
                    if op.wait {
                        let sid = cast["summon"].as_str().unwrap_or("").to_string();
                        let mut done =
                            client.call("wait", json!({"summon": sid, "timeout_ms": 60_000}))?;
                        done["cantrip"] = cast["cantrip"].clone();
                        done["remaining_uses"] = cast["remaining_uses"].clone();
                        Ok(done)
                    } else {
                        Ok(cast)
                    }
                },
            );
            finish(res, op.json, |d| {
                println!(
                    "{}",
                    format_row("cantrip", s(d, "cantrip"))
                );
                if let Some(sid) = d["summon"].as_str().or_else(|| d["id"].as_str()) {
                    println!("{}", format_row("summon", sid));
                }
                if let Some(rem) = d["remaining_uses"].as_u64() {
                    println!("{}", format_row("remaining", &rem.to_string()));
                }
            })
        }
        Some("revoke") => {
            let Some(name) = words.next() else {
                return finish(
                    Err(crate::syntax_at(
                        1,
                        "`cantrip revoke` needs a cantrip NAME",
                    )),
                    op.json,
                    |_| {},
                );
            };
            let res = client.call("cantrip_revoke", json!({"name": name}));
            finish(res, op.json, |d| {
                println!(
                    "{} cantrip {}",
                    paint(Ink::Dim, "revoked"),
                    bold(Ink::Bone, s(d, "name")),
                );
            })
        }
        Some(other) => finish(
            Err(RpcErr::syntax(format!(
                "unknown cantrip operation `{other}`: {USAGE}"
            ))),
            op.json,
            |_| {},
        ),
    }
}
