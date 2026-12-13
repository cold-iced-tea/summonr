use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::{finish, format_result, s, target};
use serde_json::{json, Value};

/// Hard byte cap for an inline or `@file` schema passed to `session_bid` (256 KiB).
const MAX_SESSION_SCHEMA_BYTES: usize = 256 * 1024;

fn san(text: &str) -> String {
    super::output::sanitize_terminal(text)
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(12).collect()
}

fn parse_session_mana(op: &Op) -> Result<Value, RpcErr> {
    let mut ess = serde_json::Map::new();
    for (k, v) in &op.args {
        if ess.contains_key(k) {
            return Err(RpcErr::invalid(format!("duplicate mana key `{k}`")));
        }
        match k.as_str() {
            "requests" | "tokens" | "tool_calls" | "items" => {
                let n: u64 = v
                    .parse()
                    .map_err(|_| RpcErr::invalid(format!("mana `{k}` must be a non-negative integer")))?;
                ess.insert(k.clone(), json!(n));
            }
            "time" | "cost" => {
                ess.insert(k.clone(), json!(v));
            }
            _ => {
                return Err(RpcErr::invalid(format!(
                    "unknown mana key `{k}`; expected requests, tokens, cost, time, tool_calls, or items"
                )));
            }
        }
    }
    if let Some(t) = &op.timeout {
        if ess.contains_key("time") {
            return Err(RpcErr::invalid(
                "conflicting mana `time`: pass either `--timeout` (`within`) or `--arg time=...`, not both",
            ));
        }
        ess.insert("time".into(), json!(t));
    }
    Ok(Value::Object(ess))
}

fn parse_session_schema(raw: &str) -> Result<Value, RpcErr> {
    let text = if let Some(path) = raw.strip_prefix('@') {
        if path.is_empty() {
            return Err(RpcErr::invalid("schema `@PATH` needs a file path"));
        }
        super::output::read_regular_file_to_string(path, MAX_SESSION_SCHEMA_BYTES)?
    } else {
        if raw.len() > MAX_SESSION_SCHEMA_BYTES {
            return Err(RpcErr::invalid(format!(
                "inline schema exceeds maximum size of {MAX_SESSION_SCHEMA_BYTES} bytes"
            )));
        }
        raw.to_string()
    };
    crate::ritual::parse_yaml_value(&text)
        .map_err(|e| RpcErr::invalid(format!("invalid schema: {e}")))
}

fn format_session_summon(d: &Value) -> Vec<String> {
    if let Some(arr) = d.as_array() {
        if arr.is_empty() {
            vec!["No summon sessions.".into()]
        } else {
            arr.iter()
                .map(|row| {
                    format!(
                        "{}  {}  {}  {} reqs / {} tok",
                        san(s(row, "session")),
                        san(row["name"].as_str().unwrap_or("-")),
                        san(s(row, "status")),
                        san(&row["used_requests"].to_string()),
                        san(&row["used_tokens"].to_string()),
                    )
                })
                .collect()
        }
    } else if d.get("status").and_then(Value::as_str) == Some("closed") {
        vec![format!("closed session {}", san(s(d, "session")))]
    } else if d.get("turns").is_some() {
        vec![format!(
            "session {} ({})  model: {}  turns: {}",
            san(s(d, "session")),
            san(s(d, "status")),
            san(d["model"].as_str().unwrap_or("-")),
            san(&d["turn_count"].to_string()),
        )]
    } else {
        vec![format!(
            "session {} open  model: {}",
            san(s(d, "session")),
            san(d["model"].as_str().unwrap_or("(default)")),
        )]
    }
}

fn format_session_soul(d: &Value) -> String {
    san(s(d, "system_prompt"))
}

fn format_session_bind(d: &Value) -> String {
    let hash_prefix = short_hash(s(d, "hash"));
    format!(
        "bound `{}` ({}) to session {}",
        san(s(d, "binding")),
        san(&hash_prefix),
        san(s(d, "session")),
    )
}

fn format_session_imbue(d: &Value) -> String {
    format!("imbued session {}", san(s(d, "session")))
}

fn format_session_lethe(d: &Value) -> String {
    format!(
        "forgot {} from {} ({} remaining)",
        super::output::count(d["forgotten"].as_u64().unwrap_or(0), "turn", "turns"),
        san(s(d, "session")),
        san(&d["remaining_turns"].to_string()),
    )
}

pub(crate) fn session_summon(op: &Op, client: &mut Client) -> i32 {
    let sub = op.positionals.first().map(String::as_str);
    let res = match sub {
        Some("list") => client.call("session_list", json!({})),
        Some("close") => match op.positionals.get(1) {
            Some(id) => client.call("session_close", json!({"session": id})),
            None => Err(crate::syntax_at(1, "`summon close` needs a session ID")),
        },
        Some("show") => match op.positionals.get(1) {
            Some(id) => client.call("session_get", json!({"session": id})),
            None => Err(crate::syntax_at(1, "`summon show` needs a session ID")),
        },
        _ => parse_session_mana(op).and_then(|ess| {
            let name = op.name.clone().or_else(|| op.positionals.first().cloned());
            client.call(
                "session_open",
                json!({
                    "name": name,
                    "model": op.model,
                    "settings": op.settings,
                    "mana": ess,
                }),
            )
        }),
    };
    finish(res, op.json, |d| {
        for line in format_session_summon(d) {
            println!("{line}");
        }
    })
}

pub(crate) fn session_soul(op: &Op, client: &mut Client) -> i32 {
    let res = target(op, "a session ID").and_then(|id| {
        let text = if let Some(path) = &op.file {
            Some(super::output::read_regular_file_to_string(
                path,
                super::output::MAX_CLI_FILE_BYTES,
            )?)
        } else if let Some(t) = &op.task {
            Some(t.clone())
        } else {
            op.positionals.get(1).cloned()
        };
        match text {
            Some(t) => client.call("session_soul", json!({"session": id, "text": t})),
            None => client.call("session_get", json!({"session": id})),
        }
    });
    finish(res, op.json, |d| {
        println!("{}", format_session_soul(d));
    })
}

pub(crate) fn session_bind(op: &Op, client: &mut Client) -> i32 {
    let res = target(op, "a session ID").and_then(|id| {
        let name = op
            .name
            .clone()
            .ok_or_else(|| crate::syntax_at(0, "name the binding: `bind SESSION as NAME file PATH`"))?;
        let (doc, text) = if let Some(path) = &op.file {
            let content = super::output::read_regular_file_to_string(
                path,
                super::output::MAX_CLI_FILE_BYTES,
            )?;
            (Some(path.clone()), content)
        } else if let Some(t) = &op.task {
            (None, t.clone())
        } else if let Some(t) = op.positionals.get(1) {
            (None, t.clone())
        } else {
            return Err(crate::syntax_at(0, "provide `file PATH` or `to TEXT` to bind"));
        };
        client.call(
            "session_bind",
            json!({"session": id, "name": name, "document": doc, "text": text}),
        )
    });
    finish(res, op.json, |d| {
        println!("{}", format_session_bind(d));
    })
}

pub(crate) fn session_imbue(op: &Op, client: &mut Client) -> i32 {
    let res = target(op, "a session ID").and_then(|id| {
        if let Some(extra) = op.positionals.get(1) {
            return Err(crate::syntax_at(2, format!(
                "unexpected argument `{extra}`; use `at k=v` (`--set`) for settings or `given requests=N` (`--arg`) for mana"
            )));
        }
        let ess = if op.args.is_empty() && op.timeout.is_none() {
            Value::Null
        } else {
            parse_session_mana(op)?
        };
        client.call(
            "session_imbue",
            json!({"session": id, "model": op.model, "settings": op.settings, "mana": ess}),
        )
    });
    finish(res, op.json, |d| {
        println!("{}", format_session_imbue(d));
    })
}

pub(crate) fn session_bid(op: &Op, client: &mut Client) -> i32 {
    let res = target(op, "a session ID").and_then(|id| {
        let prompt = op
            .task
            .clone()
            .or_else(|| op.positionals.get(1).cloned())
            .ok_or_else(|| crate::syntax_at(0, "give a prompt: `bid SESSION to \"...\"` (`ask SESSION --task \"...\"`)"))?;
        let schema: Option<Value> = match &op.schema {
            Some(raw) => Some(parse_session_schema(raw)?),
            None => None,
        };
        client.call(
            "session_bid",
            json!({"session": id, "prompt": prompt, "schema": schema}),
        )
    });
    finish(res, op.json, |d| {
        if let Some(text) = d["output"].as_str() {
            println!("{}", super::output::sanitize_terminal(text));
        } else {
            println!("{}", super::output::sanitize_terminal(&format_result(&d["output"])));
        }
    })
}

pub(crate) fn session_lethe(op: &Op, client: &mut Client) -> i32 {
    let res = target(op, "a session ID").and_then(|id| {
        let keep = if let Some(v) = op.version {
            Some(v as usize)
        } else if let Some(arg) = op.positionals.get(1) {
            Some(
                arg.parse::<usize>().map_err(|_| {
                    RpcErr::invalid(format!(
                        "`{arg}` is not a turn count (omit it to forget all turns)"
                    ))
                })?,
            )
        } else {
            None
        };
        client.call("session_lethe", json!({"session": id, "keep": keep}))
    });
    finish(res, op.json, |d| {
        println!("{}", format_session_lethe(d));
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grammar;

    #[test]
    fn parse_session_mana_accepts_cost() {
        let args: Vec<String> = ["summon", "--arg", "cost=$1.50", "--arg", "requests=5"]
            .into_iter()
            .map(String::from)
            .collect();
        let op = grammar::parse(&args).unwrap();
        let mana = parse_session_mana(&op).unwrap();
        assert_eq!(mana["cost"], "$1.50");
        assert_eq!(mana["requests"], 5);
    }

    #[test]
    fn r25_0005_parse_session_mana_rejects_duplicate_args_and_timeout_conflict() {
        let dup_args: Vec<String> = ["summon", "--arg", "requests=5", "--arg", "requests=10"]
            .into_iter()
            .map(String::from)
            .collect();
        let dup_err = grammar::parse(&dup_args).unwrap_err();
        assert!(dup_err.msg.contains("assigned more than once"), "{dup_err:?}");

        let mut op = grammar::parse(&[
            "summon".to_string(),
            "--arg".to_string(),
            "time=5m".to_string(),
        ])
        .unwrap();
        op.timeout = Some("10m".to_string());
        let err = parse_session_mana(&op).unwrap_err();
        assert!(err.message.contains("conflicting mana `time`"), "{err:?}");
    }

    #[test]
    fn r25_0005_format_session_bind_handles_non_ascii_hash_without_panic() {
        let d = json!({
            "binding": "doc",
            "hash": "🦀🦀🦀🦀🦀🦀🦀🦀🦀🦀🦀🦀🦀",
            "session": "sess-1"
        });
        let rendered = format_session_bind(&d);
        assert!(rendered.contains("bound `doc`"), "{rendered}");
        assert!(rendered.contains("sess-1"), "{rendered}");
    }

    #[test]
    fn r25_0005_parse_session_schema_no_cwd_shadowing_and_rejects_yaml_bomb() {
        // An inline string matching an existing file path (like Cargo.toml) must NOT read that file.
        let inline = parse_session_schema("Cargo.toml").unwrap();
        assert_eq!(inline, Value::String("Cargo.toml".into()));

        // Explicit `@path` reads a regular file, and rejects symlinks.
        let dir = std::env::temp_dir().join(format!(
            "summonr-r25-0005-schema-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let schema_path = dir.join("schema.yaml");
        let link_path = dir.join("link.yaml");
        std::fs::write(&schema_path, "type: object\n").unwrap();
        let _ = std::fs::remove_file(&link_path);
        std::os::unix::fs::symlink(&schema_path, &link_path).unwrap();

        let from_file = parse_session_schema(&format!("@{}", schema_path.display())).unwrap();
        assert_eq!(from_file["type"], "object");
        let sym_err = parse_session_schema(&format!("@{}", link_path.display())).unwrap_err();
        assert!(sym_err.message.contains("symlink"), "{sym_err:?}");

        let _ = std::fs::remove_dir_all(&dir);

        // YAML alias/anchor bomb must be rejected by bounded parse_yaml_value.
        let bomb = "a: &a [x, x, x, x, x, x, x, x, x, x]\n\
                    b: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a, *a]\n\
                    c: &c [*b, *b, *b, *b, *b, *b, *b, *b, *b, *b]\n\
                    d: &d [*c, *c, *c, *c, *c, *c, *c, *c, *c, *c]\n\
                    e: &e [*d, *d, *d, *d, *d, *d, *d, *d, *d, *d]\n\
                    f: &f [*e, *e, *e, *e, *e, *e, *e, *e, *e, *e]\n";
        assert!(parse_session_schema(bomb).is_err(), "YAML bomb must be rejected");
    }

    #[test]
    fn r25_0005_all_five_session_formatters_sanitize_ansi_and_bidi() {
        let dirty = "\x1b[31m\u{202E}bad\x1b[0m";
        let summon_lines = format_session_summon(&json!([{
            "session": dirty,
            "name": dirty,
            "status": dirty,
            "used_requests": 1,
            "used_tokens": 2
        }]));
        let soul = format_session_soul(&json!({"system_prompt": dirty}));
        let bind = format_session_bind(&json!({"binding": dirty, "hash": dirty, "session": dirty}));
        let imbue = format_session_imbue(&json!({"session": dirty}));
        let lethe = format_session_lethe(&json!({"forgotten": 2, "session": dirty, "remaining_turns": 1}));

        for out in summon_lines.into_iter().chain([soul, bind, imbue, lethe]) {
            assert!(!out.contains('\x1b'), "ANSI ESC leaked in `{out:?}`");
            assert!(!out.contains('\u{202E}'), "BiDi override leaked in `{out:?}`");
        }
    }
}
