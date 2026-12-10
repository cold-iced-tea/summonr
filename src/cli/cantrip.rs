//! Strictly pure, zero-grant cantrips (`cantrip` / plain `helper`):
//! `learn FILE`, `list`, `cast NAME [--arg k=v ...]`, `forget NAME`.
use super::output::{format_row, format_rubric};
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::theme::{bold, paint, Ink};
use crate::{finish, s};
use serde_json::{json, Value};

const USAGE: &str = "helper learn FILE | helper list | helper cast NAME [--arg k=v ...] | helper forget NAME";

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
                    println!("{}", paint(Ink::Dim, "No cantrips have been learned."));
                    return;
                }
                println!("{}", format_rubric(&format!("{} CANTRIP(S)", list.len())));
                for c in &list {
                    let name = s(c, "name");
                    let owner = s(c, "owner");
                    let desc = s(c, "description");
                    println!(
                        "  {} {} {}",
                        bold(Ink::Bone, &format!("{name:<22}")),
                        paint(Ink::Dim, &format!("{owner:<18}")),
                        desc,
                    );
                }
            })
        }
        Some("learn") => {
            let Some(file) = words.next() else {
                return finish(
                    Err(crate::syntax_at(
                        1,
                        "`cantrip learn` needs a pure ritual file: cantrip learn FILE",
                    )),
                    op.json,
                    |_| {},
                );
            };
            let definition = match std::fs::read_to_string(file) {
                Ok(text) => text,
                Err(e) => {
                    return finish(
                        Err(RpcErr::not_found(format!("cannot read `{file}`: {e}"))),
                        op.json,
                        |_| {},
                    );
                }
            };
            let res = client.call("cantrip_learn", json!({"definition": definition}));
            finish(res, op.json, |d| {
                println!(
                    "{} cantrip {} ({})",
                    paint(Ink::Verdigris, "learned"),
                    bold(Ink::Bone, s(d, "name")),
                    paint(Ink::Dim, s(d, "hash")),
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
            let res = client.call("cantrip_cast", json!({"name": name, "args": args}));
            finish(res, op.json, |d| {
                println!("{}", format_row("cantrip", s(d, "cantrip")));
                println!("{}", format_row("outcome", s(d, "outcome")));
                println!(
                    "{}",
                    serde_json::to_string_pretty(&d["result"]).unwrap_or_default()
                );
            })
        }
        Some("forget") => {
            let Some(name) = words.next() else {
                return finish(
                    Err(crate::syntax_at(
                        1,
                        "`cantrip forget` needs a cantrip NAME",
                    )),
                    op.json,
                    |_| {},
                );
            };
            let res = client.call("cantrip_forget", json!({"name": name}));
            finish(res, op.json, |d| {
                println!(
                    "{} cantrip {}",
                    paint(Ink::Dim, "forgotten"),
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
