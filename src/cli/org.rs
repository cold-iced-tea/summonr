//! `summonr org` command handler and org-tree rendering.

use summonr_authority::charter;
use crate::grammar::Op;
use crate::keys;
use crate::rpc::{self, RpcErr};
use summonr_authority::scope;
use crate::theme::{bold, Ink};
use crate::util::{self, Paths};
use crate::{finish, now_ms, short};
use serde_json::{json, Value};

fn format_scope_summary(scope: &Value) -> String {
    let mut parts = Vec::new();
    let rituals: Vec<&str> = scope["rituals"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !rituals.is_empty() {
        parts.push(format!("runs {}", rituals.join(", ")));
    }
    let grants = scope["grants"].as_array().map(std::vec::Vec::len).unwrap_or(0);
    if grants > 0 {
        parts.push(format!("grants {grants}"));
    }
    let rpc: Vec<&str> = scope["rpc"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !rpc.is_empty() {
        parts.push(format!("rpc {}", rpc.join(", ")));
    }
    if parts.is_empty() {
        "scope: empty".into()
    } else {
        parts.join(" · ")
    }
}

fn render_org_subtree(nodes: &[Value], parent: &str, prefix: &str) {
    let children: Vec<&Value> = nodes
        .iter()
        .filter(|n| n["parent"].as_str() == Some(parent))
        .collect();
    for (idx, node) in children.iter().enumerate() {
        let is_last = idx + 1 == children.len();
        let branch = if is_last { "└─ " } else { "├─ " };
        let name = node["name"].as_str().unwrap_or("");
        let kind = node["kind"].as_str().unwrap_or("");
        let custody = node["custody"].as_str().unwrap_or("");
        let summary = format_scope_summary(&node["scope"]);
        println!(
            "{prefix}{branch}{name:<14} {kind} · custody: {custody} · {summary}"
        );
        let child_prefix = if is_last {
            format!("{prefix}   ")
        } else {
            format!("{prefix}│  ")
        };
        render_org_subtree(nodes, name, &child_prefix);
    }
}

pub(crate) fn org_command(op: &Op, paths: &Paths, client: &mut rpc::Client) -> i32 {
    let p = &op.positionals;
    let sub = p.first().map(String::as_str);
    let res: Result<Value, RpcErr> = match (sub, p.len()) {
        (Some("init"), 1) => match &op.key {
            Some(k) => client.call("org_init", json!({"root_key": k})),
            None => Err(RpcErr::syntax("use: org init key ed25519:...")),
        },
        (Some("charter"), 3) => (|| -> Result<Value, RpcErr> {
            let kind = match p[1].as_str() {
                "summoner" => charter::Kind::Summoner,
                "familiar" => charter::Kind::Familiar,
                other => {
                    return Err(RpcErr::invalid(format!(
                        "unknown principal kind `{other}`; use `summoner` or `familiar`"
                    )))
                }
            };
            let name = p[2].clone();
            let key_text = op
                .key
                .as_deref()
                .ok_or_else(|| RpcErr::syntax("org charter requires `key ed25519:...`"))?;
            let principal_pub = keys::PublicKey::parse(key_text).map_err(RpcErr::invalid)?;
            let parent = op
                .parent
                .clone()
                .ok_or_else(|| RpcErr::syntax("org charter requires `parent P`"))?;
            let custody = match op.custody.as_deref() {
                Some("device") => charter::Custody::Device,
                Some("token") => charter::Custody::Token,
                Some("hosted") => charter::Custody::Hosted,
                Some(other) => {
                    return Err(RpcErr::invalid(format!(
                        "unknown custody `{other}`; use `device`, `token`, or `hosted`"
                    )))
                }
                None => return Err(RpcErr::syntax("org charter requires `custody C`")),
            };
            let signing_path = op
                .signing
                .as_deref()
                .ok_or_else(|| RpcErr::syntax("org charter requires `signing KEYFILE`"))?;
            let signing_kp = keys::load(std::path::Path::new(signing_path))
                .map_err(|e| RpcErr::invalid(format!("cannot load signing key `{signing_path}`: {e}")))?;

            let scope = if let Some(tpl) = op.template.as_deref() {
                scope::template(tpl).map_err(RpcErr::invalid)?
            } else if let Some(sf) = op.scope.as_deref() {
                let text = super::output::read_regular_file_to_string(
                    sf,
                    super::output::MAX_CLI_FILE_BYTES,
                )?;
                serde_yaml::from_str::<scope::Scope>(&text)
                    .map_err(|e| RpcErr::invalid(format!("invalid scope file `{sf}`: {e}")))?
            } else {
                return Err(RpcErr::syntax(
                    "org charter requires either `scope FILE` or `template T`",
                ));
            };

            let issued = now_ms();
            let expires = match op.expires.as_deref() {
                Some(raw) => {
                    let dur_ms = util::parse_duration(raw).map_err(RpcErr::invalid)?;
                    Some(issued + dur_ms as i64)
                }
                None => None,
            };
            let seq = op.seq.unwrap_or(1);

            let (org_id, parent_charter) = if parent == "root" {
                let root_path = paths.config.join("root.pub");
                let org_id = if root_path.exists() {
                    let text = super::output::read_regular_file_to_string(
                        &root_path.to_string_lossy(),
                        super::output::MAX_CLI_FILE_BYTES,
                    )?;
                    keys::PublicKey::parse(&text)
                        .map_err(RpcErr::invalid)?
                        .id()
                } else {
                    let tree = client.call("org_tree", json!({}))?;
                    tree["root_id"]
                        .as_str()
                        .ok_or_else(|| RpcErr::invalid("org_tree missing root_id"))?
                        .to_string()
                };
                (org_id, None)
            } else {
                let tree = client.call("org_tree", json!({}))?;
                let org_id = tree["root_id"]
                    .as_str()
                    .ok_or_else(|| RpcErr::invalid("org_tree missing root_id"))?
                    .to_string();
                let parent_hash = tree["nodes"]
                    .as_array()
                    .and_then(|nodes| {
                        nodes
                            .iter()
                            .find(|n| n["name"].as_str() == Some(parent.as_str()))
                            .and_then(|n| n["hash"].as_str())
                    })
                    .ok_or_else(|| {
                        RpcErr::not_found(format!("parent `{parent}` not found in org tree"))
                    })?
                    .to_string();
                (org_id, Some(parent_hash))
            };

            let signed = charter::Charter::sign(
                &signing_kp,
                charter::Charter {
                    v: 1,
                    org: org_id,
                    name,
                    kind,
                    key: principal_pub.text(),
                    custody,
                    parent,
                    parent_charter,
                    scope,
                    issued,
                    expires,
                    seq,
                    signer: String::new(),
                    sig: String::new(),
                },
            );
            serde_json::to_value(&signed).map_err(|e| RpcErr::invalid(e.to_string()))
        })(),
        (Some("admit"), 2) => (|| -> Result<Value, RpcErr> {
            let file = &p[1];
            let text = super::output::read_regular_file_to_string(
                file,
                super::output::MAX_CLI_FILE_BYTES,
            )?;
            let c: charter::Charter = serde_json::from_str(&text)
                .or_else(|_| serde_yaml::from_str(&text))
                .map_err(|e| RpcErr::invalid(format!("invalid charter `{file}`: {e}")))?;
            client.call("org_admit", json!({"charter": c}))
        })(),
        (Some("activate"), 1) => client.call("org_activate", json!({})),
        (Some("tree"), 1) => client.call("org_tree", json!({})),
        (Some("show"), 2) => (|| -> Result<Value, RpcErr> {
            let name = &p[1];
            let tree = client.call("org_tree", json!({}))?;
            let nodes = tree["nodes"]
                .as_array()
                .ok_or_else(|| RpcErr::invalid("org_tree missing nodes"))?;
            let mut chain = Vec::new();
            let mut cur = name.as_str();
            let mut seen = std::collections::HashSet::new();
            loop {
                if !seen.insert(cur.to_string()) {
                    break;
                }
                let Some(node) = nodes.iter().find(|n| n["name"].as_str() == Some(cur)) else {
                    if chain.is_empty() {
                        return Err(RpcErr::not_found(format!(
                            "no principal `{name}` in org tree"
                        )));
                    }
                    break;
                };
                chain.push(node.clone());
                let parent = node["parent"].as_str().unwrap_or("root");
                if parent == "root" {
                    break;
                }
                cur = parent;
            }
            Ok(json!({
                "name": name,
                "root": tree["root"],
                "status": tree["status"],
                "chain": chain,
            }))
        })(),
        _ => Err(RpcErr::syntax(
            "use: org init key K | org charter summoner|familiar NAME key K parent P (scope FILE | template T) custody C signing KEYFILE [expires DUR] [seq N] | org admit FILE | org activate | org tree | org show NAME",
        )),
    };

    finish(res, op.json, |d| match sub {
        Some("charter") => {
            println!("{}", serde_json::to_string_pretty(d).unwrap_or_default());
        }
        Some("tree") => {
            let root = d["root"].as_str().unwrap_or("");
            let status = d["status"].as_str().unwrap_or("");
            let root_short: String = root.chars().take(20).collect();
            println!("org  (root {root_short}…, {status})");
            if let Some(nodes) = d["nodes"].as_array() {
                render_org_subtree(nodes, "root", "");
            }
        }
        Some("show") => {
            println!(
                "{}  (status: {})",
                bold(Ink::Gold, d["name"].as_str().unwrap_or("")),
                d["status"].as_str().unwrap_or("")
            );
            for (i, c) in d["chain"].as_array().into_iter().flatten().enumerate() {
                let tag = if i == 0 { "self" } else { "ancestor" };
                println!(
                    "  [{tag}] {} ({}, custody: {}, seq: {}, parent: {}) · {}",
                    c["name"].as_str().unwrap_or(""),
                    c["kind"].as_str().unwrap_or(""),
                    c["custody"].as_str().unwrap_or(""),
                    c["seq"],
                    c["parent"].as_str().unwrap_or(""),
                    format_scope_summary(&c["scope"])
                );
            }
        }
        Some("init") => {
            println!(
                "org initialized (status: {}, root: {})",
                d["status"].as_str().unwrap_or(""),
                d["root_id"].as_str().unwrap_or("")
            );
        }
        Some("admit") => {
            println!(
                "admitted {} seq {} ({})",
                d["name"].as_str().unwrap_or(""),
                d["seq"],
                short(d["hash"].as_str().unwrap_or(""))
            );
        }
        Some("activate") => {
            println!("org mode is now {}", d["status"].as_str().unwrap_or(""));
        }
        _ => println!("{d}"),
    })
}
