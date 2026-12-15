use summonr_proto::util::{sanitize_terminal, sanitize_terminal_strict};
use summonr_ritual::ritual;
use summonr_core::core;
use crate::grammar::{self, Op, Style};
use crate::rpc::{Client, RpcErr};
pub(crate) use crate::rpc::{connect_cold, connect_core};
pub(crate) use summonr_core::store::check_saved_rituals;
use crate::theme::{self, bold, paint, Ink};
use crate::util::{Config, Paths};
use crate::{finish, rubric, s, target};
use serde_json::{json, Value};

/// Offline compilation: never starts the core or contacts a backend.
pub(crate) fn validate_file(op: &Op, paths: &Paths) -> Result<Value, RpcErr> {
    let file = target(op, "ritual file")?;
    let path = std::path::Path::new(&file);
    let text = super::files::read_regular_file_to_string(&file, super::files::MAX_CLI_FILE_BYTES)?;
    let mut def = ritual::parse_definition(path, &text).map_err(RpcErr::invalid)?;
    let db = if paths.db().exists() {
        Some(
            summonr_core::store::Store::open_readonly(&paths.db())
                .map_err(|e| RpcErr::invalid(format!("cannot read saved dependencies: {e}")))?,
        )
    } else {
        None
    };
    let resolve_err: std::cell::RefCell<Option<RpcErr>> = std::cell::RefCell::new(None);
    let resolve = |name: &str, version: Option<u32>| -> Option<ritual::Resolved> {
        match db.as_ref()?.resolve_saved_ritual(name, version) {
            Ok(found) => found,
            Err(e) => {
                let mut slot = resolve_err.borrow_mut();
                if slot.is_none() {
                    *slot = Some(e);
                }
                None
            }
        }
    };
    summonr_core::ritual::prepare(
        &mut def,
        path.parent().unwrap_or(std::path::Path::new(".")),
        &resolve,
    )
    .map_err(RpcErr::invalid)?;
    if let Some(err) = resolve_err.borrow_mut().take() {
        return Err(err);
    }
    let cfg = load_config(paths)?;
    let validation = summonr_reagents::reagent::validate_ritual(&def, &resolve, Some(&cfg), cfg.max_depth());
    if let Some(err) = resolve_err.borrow_mut().take() {
        return Err(err);
    }
    let ritual::ValidationReport {
        effects,
        mut warnings,
        ..
    } = validation
        .map_err(|errors| RpcErr::invalid(ritual::contract_message(&errors)).with(json!({"diagnostics": errors.into_iter().map(|message|json!({"code":"invalid_definition","file":file,"message":message})).collect::<Vec<_>>()})))?;
    warnings.extend(ritual::lint(&def));
    let schema_orders = ritual::collect_schema_orders(&def);
    let mut out = json!({
        "valid": true,
        "language_version": def.language_version,
        "hash": ritual::content_hash(&def),
        "effects": effects,
        "warnings": warnings,
    });
    if op.full {
        out["definition"] = json!(def);
    }
    if !schema_orders.is_empty() {
        out["schema_orders"] = json!(schema_orders);
    }
    Ok(out)
}




/// Check if the running core reports a supervisor.
/// - `kind == "systemd"`: refuse `core stop` / `core restart` with the `systemctl` command.
/// - `kind == "unknown"`: allow the action and return a warning naming the unit.
///
/// Fails closed if a core socket is connectable but `ping` fails or times out.
fn check_supervisor(paths: &Paths, action: &str) -> Result<Option<String>, RpcErr> {
    let mut client = match Client::connect_existing(paths) {
        Ok(c) => c,
        Err(_) if std::os::unix::net::UnixStream::connect(paths.socket()).is_err() => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let ping = client.call("ping", json!({}))?;
    let Some(sup) = ping.get("supervisor").and_then(Value::as_object) else {
        return Ok(None);
    };
    let raw_kind = sup.get("kind").and_then(Value::as_str).unwrap_or("unknown");
    let raw_unit = sup.get("unit").and_then(Value::as_str).unwrap_or("unknown");
    let kind = sanitize_terminal_strict(raw_kind);
    let unit = sanitize_terminal_strict(raw_unit);
    if raw_kind == "systemd" {
        let cmd_key = if action == "restart" { "restart_command" } else { "stop_command" };
        let fallback = format!(
            "sudo systemctl {action} {}",
            unit.strip_suffix(".service").unwrap_or(&unit)
        );
        let cmd = sup
            .get(cmd_key)
            .and_then(Value::as_str)
            .map(sanitize_terminal_strict)
            .unwrap_or(fallback);
        return Err(RpcErr::conflict(format!(
            "this core is supervised by {kind} ({unit}); run `{cmd}` instead of `summonr core {action}`"
        ))
        .with(json!({"supervisor": ping["supervisor"]})));
    }
    Ok(Some(format!(
        "supervisor is {kind} (unit `{unit}`); proceeding with `summonr core {action}`"
    )))
}

pub(crate) fn stop_running_core(paths: &Paths) -> Result<bool, RpcErr> {
    Ok(stop_running_core_with_warning(paths)?.0)
}

pub(crate) fn stop_running_core_with_warning(paths: &Paths) -> Result<(bool, Option<String>), RpcErr> {
    if std::os::unix::net::UnixStream::connect(paths.socket()).is_err() {
        return Ok((false, None));
    }
    Client::check_core_version(paths);
    let warning = check_supervisor(paths, "stop")?;
    Client::connect_existing(paths)?.call("shutdown", json!({}))?;
    let wait_until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < wait_until
        && std::os::unix::net::UnixStream::connect(paths.socket()).is_ok()
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if std::os::unix::net::UnixStream::connect(paths.socket()).is_ok() {
        return Err(RpcErr::new(
            "core_unavailable",
            8,
            "core did not stop in time",
        ));
    }
    Ok((true, warning))
}

fn load_config(paths: &Paths) -> Result<Config, RpcErr> {
    crate::util::load_config(paths).map_err(|e| RpcErr::new("invalid_config", 2, e))
}

/// Active possession context when the CLI is running inside a possessed session
/// (via `SUMMONR_SOCKET` or a discovered `agent.sock` that authenticates this UID).
#[derive(Clone, Debug)]
pub(crate) struct PossessedSession {
    pub socket: std::path::PathBuf,
    pub user: String,
    pub familiar: String,
}

impl PossessedSession {
    fn from_greeting(socket: std::path::PathBuf, greeting: &Value) -> Option<Self> {
        Some(Self {
            socket,
            familiar: greeting["familiar"].as_str()?.to_owned(),
            user: greeting["user"].as_str().unwrap_or("").to_owned(),
        })
    }
}

/// Detect whether the plain CLI is running inside a possessed session.
///
/// Never auto-starts a core. If `SUMMONR_SOCKET` is set, the session is
/// unconditionally treated as possessed (failing closed with exit 8 if the
/// socket is unreachable). Otherwise, if `core.sock` is absent/unreachable and
/// a discovered `agent.sock` authenticates our OS UID via `agent_whoami`, the
/// session is possessed as that familiar.
pub(crate) fn possessed_session(paths: &Paths) -> Result<Option<PossessedSession>, RpcErr> {
    if let Some(env_sock) = std::env::var_os("SUMMONR_SOCKET") {
        let s = env_sock.to_string_lossy();
        if !s.trim().is_empty() {
            let sock = std::path::PathBuf::from(env_sock);
            let mut client = Client::connect_socket(&sock).map_err(|e| {
                RpcErr::new(
                    "core_unavailable",
                    8,
                    format!(
                        "this session is possessed, but agent.sock at {} is not reachable ({}); ask the owner to start the core",
                        sock.display(),
                        e.message
                    ),
                )
            })?;
            let who = client.call("agent_whoami", json!({})).map_err(|e| {
                RpcErr::new(
                    "not_authorized",
                    4,
                    format!("agent.sock at {} refused this OS user: {}", sock.display(), e.message),
                )
            })?;
            crate::rpc::report_core_version(&who);
            return PossessedSession::from_greeting(sock, &who).map(Some).ok_or_else(|| {
                RpcErr::new("not_authorized", 4, "agent.sock did not return a familiar identity")
            });
        }
    }
    if let Some(sock) = crate::link::discover_agent_socket(paths) {
        if let Ok(mut client) = Client::connect_socket(&sock) {
            if let Ok(who) = client.call("agent_whoami", json!({})) {
                if let Some(session) = PossessedSession::from_greeting(sock, &who) {
                    if std::os::unix::net::UnixStream::connect(paths.socket()).is_err() {
                        crate::rpc::report_core_version(&who);
                        return Ok(Some(session));
                    }
                }
            }
        }
    }
    Ok(None)
}

/// Whether a plain CLI command maps to the familiar-allowed `agent.sock`
/// surface (the core still enforces the exact same `SIGNED_METHODS` boundary).
pub(crate) fn is_familiar_cli_allowed(op: &Op) -> bool {
    // `op.verb` is always the keyword spelling (`elegy`, not `record`).
    let sub = op.positionals.first().map(String::as_str);
    match op.verb.as_str() {
        "invoke" | "elegy" | "await" | "banish" | "attune" => true,
        "grimoire" => matches!(sub, None | Some("list" | "read")),
        "petition" => matches!(sub, None | Some("list")),
        "fence" => matches!(sub, None | Some("list")),
        "pact" => matches!(sub, None | Some("list" | "show" | "call" | "status")),
        "offering" => matches!(sub, Some("submit")),
        _ => false,
    }
}

/// Render a human-readable command label for possessed-session refusal messages.
pub(crate) fn command_label(op: &Op) -> String {
    match op.positionals.first() {
        Some(sub) => format!("{} {sub}", op.verb),
        None => op.verb.clone(),
    }
}

pub(crate) fn restart_core(paths: &Paths) -> Result<Value, RpcErr> {
    load_config(paths)?;
    let warning = check_supervisor(paths, "restart")?;
    let was_running = stop_running_core(paths)?;
    let mut ping = connect_cold(paths)?.call("ping", json!({}))?;
    if let Some(obj) = ping.as_object_mut() {
        obj.insert("restarted".into(), json!(true));
        obj.insert("was_running".into(), json!(was_running));
        if let Some(w) = warning {
            obj.insert("warnings".into(), json!([w]));
        }
    }
    Ok(ping)
}

fn validate_core_clauses(op: &Op) -> Result<(), RpcErr> {
    if op.positionals.len() > 1 {
        return Err(RpcErr::syntax(
            "core takes at most one operation: `core`, `core status`, `core stop`, or `core restart`",
        ));
    }
    let allowed = Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        ..Op::default()
    };
    if *op != allowed {
        return Err(RpcErr::syntax(
            "unknown or unsupported option for core",
        ));
    }
    Ok(())
}

fn format_core_status_lines(d: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "The core keeps vigil: pid {}, {} active, socket {}.",
        d["pid"],
        d["active"],
        sanitize_terminal_strict(s(d, "socket"))
    ));
    lines.push(format!(
        "  version {} ({})",
        sanitize_terminal_strict(d["version"].as_str().unwrap_or("unknown")),
        sanitize_terminal_strict(d["binary_path"].as_str().unwrap_or("unknown"))
    ));
    if let Some(h) = d["home"].as_str() {
        lines.push(format!("  home    {}", sanitize_terminal_strict(h)));
    }
    lines.push(format!(
        "  config  {}{}",
        sanitize_terminal_strict(s(d, "config_path")),
        if d["config_loaded"] == false { " (none; defaults)" } else { "" }
    ));
    lines.push(format!(
        "  ollama  {}",
        sanitize_terminal_strict(s(d, "ollama_url"))
    ));
    if let Some(res) = d["resident"].as_array().filter(|a| !a.is_empty()) {
        let list: Vec<String> = res
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize_terminal_strict)
            .collect();
        lines.push(format!("  resident {}", list.join(", ")));
    }
    if let Some(sup) = d["supervisor"].as_object() {
        lines.push(format!(
            "  supervisor {} ({})",
            sanitize_terminal_strict(sup.get("kind").and_then(Value::as_str).unwrap_or("unknown")),
            sanitize_terminal_strict(sup.get("unit").and_then(Value::as_str).unwrap_or("unknown")),
        ));
    }
    if let Some(warning) = d["saved_ritual_warning"].as_str() {
        lines.push(format!("  {}", sanitize_terminal_strict(warning)));
    }
    lines
}

pub(crate) fn core_command(op: &Op, paths: &Paths) -> i32 {
    if let Err(err) = validate_core_clauses(op) {
        return finish(Err(err), op.json, |_| {});
    }
    match op.positionals.first().map(String::as_str) {
        None => match if std::env::var_os(crate::rpc::MCP_AUTOSTART).is_some() {
            core::Core::open_mcp(paths.clone())
        } else {
            core::Core::open(paths.clone())
        }.and_then(core::Core::serve) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("summonr core: {}", sanitize_terminal(&e));
                8
            }
        },
        Some("stop") => match stop_running_core_with_warning(paths) {
            Ok((false, _)) => finish(Ok(json!({"running":false})), op.json, |_| {
                println!("No core is running.");
            }),
            Ok((true, warning)) => {
                let mut payload = json!({"stopping": true});
                if let Some(w) = &warning {
                    payload["warnings"] = json!([w]);
                }
                finish(Ok(payload), op.json, |_| {
                    if let Some(w) = &warning {
                        eprintln!("warning: {}", sanitize_terminal_strict(w));
                    }
                    println!("The core is stopping.");
                })
            }
            Err(e) => finish(Err(e), op.json, |_| {}),
        },
        Some("restart") => finish(restart_core(paths), op.json, |d| {
            if let Some(ws) = d["warnings"].as_array() {
                for w in ws {
                    if let Some(msg) = w.as_str() {
                        eprintln!("warning: {}", sanitize_terminal_strict(msg));
                    }
                }
            }
            if d["was_running"].as_bool().unwrap_or(false) {
                println!(
                    "The core restarted: pid {}, socket {}.",
                    d["pid"],
                    sanitize_terminal_strict(s(d, "socket"))
                );
            } else {
                println!(
                    "The core started: pid {}, socket {}.",
                    d["pid"],
                    sanitize_terminal_strict(s(d, "socket"))
                );
            }
        }),
        Some("status") => {
            if std::os::unix::net::UnixStream::connect(paths.socket()).is_err() {
                // What a core started now would load.
                let config_path = paths.config.join("config.yaml");
                let payload = match crate::util::load_config(paths) {
                    Ok(cfg) => json!({
                        "running": false,
                        "home": paths.home(),
                        "config_path": config_path,
                        "config_loaded": config_path.is_file(),
                        "config_valid": true,
                        "config_error": null,
                        "ollama_url": cfg.ollama_url(),
                        "resident": cfg.resident,
                        "socket": paths.socket(),
                    }),
                    Err(err) => json!({
                        "running": false,
                        "home": paths.home(),
                        "config_path": config_path,
                        "config_loaded": false,
                        "config_valid": false,
                        "config_error": err,
                        "ollama_url": null,
                        "resident": [],
                        "socket": paths.socket(),
                    }),
                };
                return finish(
                    Ok(payload),
                    op.json,
                    |d| {
                        if let Some(err) = d["config_error"].as_str() {
                            println!(
                                "No core is running (config.yaml failed to parse: {}).",
                                sanitize_terminal_strict(err)
                            );
                        } else {
                            println!("No core is running. Any command starts one.");
                        }
                    },
                );
            }
            let res = Client::connect_existing(paths)
                .and_then(|mut c| c.call("ping", json!({})));
            match &res {
                Ok(status) => crate::rpc::report_core_version(status),
                Err(error) => crate::rpc::report_core_version(&error.data),
            }
            let res = res
                .map(|mut d| {
                    d["running"] = json!(true);
                    d
                });
            finish(res, op.json, |d| {
                for line in format_core_status_lines(d) {
                    println!("{line}");
                }
            })
        }
        Some("migrate") => finish(migrate(paths), op.json, |d| {
            let from = d["from"].as_i64().unwrap_or(0);
            let to = d["to"].as_i64().unwrap_or(0);
            match d["backup"].as_str() {
                Some(b) => {
                    println!("Backed up the state database to {}.", sanitize_terminal_strict(b));
                    println!("Migrated schema {from} to {to}; writer is now {}.", sanitize_terminal_strict(s(d, "writer")));
                }
                None => println!("The state database is at schema {to}; nothing to migrate."),
            }
        }),
        Some(other) => finish(
            Err(crate::syntax_at(1, format!(
                "unknown core operation `{}`; use `core`, `core status`, `core stop`, `core restart`, or `core migrate`",
                sanitize_terminal_strict(other)
            ))),
            op.json,
            |_| {},
        ),
    }
}


pub(crate) fn help(style: Style, all: bool) {
    println!("{}", bold(Ink::Rubric, &format!("{} SUMMONR", theme::sun())));
    for &group in grammar::HelpGroup::ALL {
        rubric(group.title());
        let mut names = Vec::new();
        for v in grammar::VERBS.iter().filter(|v| v.group == group) {
            let plain = if v.ritual == "rehearse" { "run --dry-run" } else { v.plain };
            let (lead, other) = if style == Style::Flag && !plain.is_empty() {
                (plain, v.ritual)
            } else {
                (v.ritual, plain)
            };
            if all {
                println!(
                    "  {} {} {}",
                    bold(Ink::Bone, &format!("{lead:<16}")),
                    paint(Ink::Dim, &format!("{other:<16}")),
                    v.summary
                );
            } else if other.is_empty() || v.ritual == "rehearse" {
                names.push(lead.to_string());
            } else {
                names.push(format!("{lead}/{other}"));
            }
        }
        if !all {
            let mut line = String::new();
            for name in names {
                if !line.is_empty() && 2 + line.chars().count() + 3 + name.chars().count() > 96 {
                    println!("  {line}");
                    line.clear();
                }
                if !line.is_empty() {
                    line.push_str(" · ");
                }
                line.push_str(&name);
            }
            println!("  {line}");
        }
    }
    println!();
    rubric(if all { "Clauses" } else { "Common clauses" });
    const COMMON: &[&str] = &["through M", "given k=v ...", "returning json", "then return [json]", "from R", "on k=v"];
    for c in grammar::CLAUSE_DEFS.iter().filter(|c| c.is_documented()) {
        if !all && !COMMON.contains(&c.kw_doc) {
            continue;
        }
        let (lead, other) = if style == Style::Flag { (c.flag_doc, c.kw_doc) } else { (c.kw_doc, c.flag_doc) };
        println!("  {lead:<22} {} {}", paint(Ink::Dim, &format!("{other:<22}")), c.meaning);
    }
    if all {
        let example = "invoke inbox-triage given count=10 then return json within 5m";
        let args = example.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        let op = grammar::parse(&args).expect("help example");
        println!("\nExample: summonr {}", grammar::render(&op, style).join(" "));
    }
    println!("\nGlobal flags: `--home PATH` (anywhere on the line, overrides SUMMONR_HOME), `--json`, `--full`, `--help`.");
    println!("Start here: `summonr help ritual` (YAML template), `summonr tools <reagent>` (schemas), `summonr help COMMAND`, or `summonr help all`.");
}

/// `core migrate`: back up and migrate the state database with no core
/// running, so a core never starts against a database it must first change.
fn migrate(paths: &Paths) -> Result<Value, RpcErr> {
    if std::os::unix::net::UnixStream::connect(paths.socket()).is_ok() {
        return Err(RpcErr::new(
            "conflict",
            5,
            "a core is running on this state directory; stop it first (`summonr core stop`, or `systemctl stop` its unit)",
        ));
    }
    match core::upgrade::migrate_offline(paths) {
        Ok(report) => Ok(serde_json::to_value(report).expect("migrate report")),
        Err(e) if e.contains("a core is running") || e.contains("is newer than schema version") => {
            Err(RpcErr::new("conflict", 5, e))
        }
        Err(e) => Err(RpcErr::new("failed", 11, e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::connect_cold_with_timeout;
    use crate::util::new_id;

    fn familiar_allowed(line: &str) -> bool {
        let args = line.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        is_familiar_cli_allowed(&grammar::parse(&args).expect(line))
    }

    #[test]
    fn familiar_allowlist_accepts_both_spellings() {
        for (keyword, flag) in [
            ("invoke triage", "run triage"),
            ("elegy s-1", "record s-1"),
            ("await s-1", "wait s-1"),
            ("banish s-1", "stop s-1"),
            ("attune loom/qwen", "probe loom/qwen"),
            ("grimoire read triage", "rituals read triage"),
            ("petition list", "approval list"),
            ("offering submit ./r.yaml", "proposal submit ./r.yaml"),
        ] {
            assert!(familiar_allowed(keyword), "{keyword}");
            assert!(familiar_allowed(flag), "{flag}");
        }
    }

    #[test]
    fn familiar_allowlist_refuses_owner_acts() {
        for line in ["offering accept pr-1", "proposal list", "petition permit p-1", "inscribe ./r.yaml"] {
            assert!(!familiar_allowed(line), "{line}");
        }
    }

    #[test]
    fn help_groups_cover_every_command_once() {
        let mut grouped: Vec<_> = grammar::HelpGroup::ALL
            .iter()
            .flat_map(|&g| grammar::VERBS.iter().filter(move |v| v.group == g).map(|v| v.ritual))
            .collect();
        grouped.sort_unstable();
        let mut declared: Vec<_> = grammar::VERBS.iter().map(|v| v.ritual).collect();
        declared.sort_unstable();
        assert_eq!(grouped, declared);
    }

    #[test]
    fn invalid_config_fails_autostart_with_invalid_config_exit_2() {
        let dir = std::env::temp_dir().join(new_id("summonr-badcfg"));
        let paths = Paths {
            runtime: dir.join("run"),
            state: dir.join("state"),
            config: dir.join("config"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            paths.config.join("config.yaml"),
            "commands:\n  broken:\n    program: /bin/true\n    args: []\n    effect: read\n",
        )
        .unwrap();

        let Err(err) = connect_core(&paths) else {
            panic!("expected invalid_config error");
        };
        assert_eq!(err.code, "invalid_config");
        assert_eq!(err.exit, 2);
        assert!(
            err.message.contains("config.yaml")
                && err.message.contains("cwd")
                && err.message.contains("line"),
            "expected file, field, and line in error: {}",
            err.message
        );

        let err = restart_core(&paths).unwrap_err();
        assert_eq!(err.code, "invalid_config");
        assert_eq!(err.exit, 2);
        assert!(err.message.contains("cwd"), "{}", err.message);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cold_start_waits_for_starting_core_and_preserves_single_core_lock() {
        let dir = std::env::temp_dir().join(new_id("summonr-race"));
        let paths = Paths {
            runtime: dir.join("run"),
            state: dir.join("state"),
            config: dir.join("config"),
        };
        // Open the winning core so `core.lock` is held before `core.sock` exists.
        let winning = core::Core::open(paths.clone()).unwrap();
        winning.clear_supervisor();
        assert!(
            std::os::unix::net::UnixStream::connect(paths.socket()).is_err(),
            "socket is not bound yet while core is initializing"
        );
        // Core lock semantics remain strict: a second Core::open is refused.
        let Err(dup_err) = core::Core::open(paths.clone()) else {
            panic!("expected duplicate Core::open to fail");
        };
        assert!(dup_err.contains("another core owns"), "{dup_err}");

        // Delay `serve()` briefly to simulate a slow cold start while racing
        // callers attempt `connect_core`.
        let server = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            winning.serve()
        });

        let handles: Vec<_> = (0..4)
            .map(|_| {
                let p = paths.clone();
                std::thread::spawn(move || {
                    let mut client = connect_core(&p)?;
                    client.call("ping", json!({}))
                })
            })
            .collect();

        for h in handles {
            let reply = h.join().unwrap().unwrap();
            assert!(reply["pid"].as_u64().is_some(), "{reply}");
        }

        assert!(stop_running_core(&paths).unwrap());
        server.join().unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cold_start_deadline_never_spawns_while_startup_is_in_flight() {
        let dir = std::env::temp_dir().join(new_id("summonr-nospawn"));
        let paths = Paths {
            runtime: dir.join("run"),
            state: dir.join("state"),
            config: dir.join("config"),
        };
        std::fs::create_dir_all(&paths.state).unwrap();
        let log = paths.state.join("core.log");

        // Case 1: another starter holds `core.start.lock`.
        let start_guard = summonr_core::util::try_lock_file(&paths.state.join("core.start.lock"), true)
            .unwrap()
            .expect("acquired start lock");
        let Err(err) = connect_cold_with_timeout(&paths, std::time::Duration::from_millis(80), false) else {
            panic!("expected backend_unavailable when start lock is held");
        };
        assert_eq!(err.code, "backend_unavailable");
        assert_eq!(err.exit, 8);
        assert!(err.message.contains("core.log"), "{}", err.message);
        assert!(!log.exists(), "must not spawn a second core when start lock is held");
        drop(start_guard);

        // Case 2: a starting core holds `core.lock` without binding a socket yet.
        let core_guard = summonr_core::util::try_lock_file(&paths.state.join("core.lock"), true)
            .unwrap()
            .expect("acquired core lock");
        let Err(err) = connect_cold_with_timeout(&paths, std::time::Duration::from_millis(80), false) else {
            panic!("expected backend_unavailable when core.lock is held");
        };
        assert_eq!(err.code, "backend_unavailable");
        assert_eq!(err.exit, 8);
        assert!(err.message.contains("core.log"), "{}", err.message);
        assert!(!log.exists(), "must not spawn a second core when core.lock is held");
        drop(core_guard);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn r23_0002_check_supervisor_fails_closed_on_ping_error_and_sanitizes_output() {
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(new_id("summonr-sup-r23"));
        let paths = Paths {
            runtime: dir.join("run"),
            state: dir.join("state"),
            config: dir.join("config"),
        };
        std::fs::create_dir_all(&paths.runtime).unwrap();
        let sock = paths.socket();
        let listener = UnixListener::bind(&sock).unwrap();

        // Accept and immediately close the connection so `ping` errors out.
        let handle = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });

        let err = check_supervisor(&paths, "stop").unwrap_err();
        assert_ne!(err.exit, 0, "check_supervisor must fail closed on ping error");
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(&dir);

        // Core clause validation and status output sanitization.
        let extra = Op {
            verb: "core".into(),
            positionals: vec!["stop".into(), "extra".into()],
            ..Op::default()
        };
        assert!(validate_core_clauses(&extra).is_err());
        let stray = Op {
            verb: "core".into(),
            positionals: vec!["status".into()],
            wait: true,
            ..Op::default()
        };
        assert!(validate_core_clauses(&stray).is_err());

        let lines = format_core_status_lines(&json!({
            "pid": 123,
            "active": 0,
            "socket": "/work/s\x1b[31m",
            "version": "1.0\x1b[2J",
            "binary_path": "/bin/s\x1b]52;c;x\x07",
            "home": "/work/h\x1b[32m",
            "config_path": "/work/c\x1b[33m",
            "config_loaded": true,
            "ollama_url": "http://localhost\x1b[34m",
            "resident": ["m\x1b[35m"],
            "supervisor": {"kind": "systemd\x1b[36m", "unit": "u\x1b[37m"},
            "saved_ritual_warning": "warn\x1b[31m",
        }));
        for line in &lines {
            assert!(!line.contains('\x1b'), "unsanitized ESC in: {line}");
            assert!(!line.contains('\x07'), "unsanitized BEL in: {line}");
        }
    }

    #[test]
    fn r23_0002_possessed_session_discovers_agent_sock_despite_stale_core_sock() {
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("sr23-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths {
            runtime: dir.join("r"),
            state: dir.join("s"),
            config: dir.join("c"),
        };
        std::fs::create_dir_all(&paths.runtime).unwrap();
        // Plant a stale (unconnectable) core.sock file on disk.
        std::fs::write(paths.socket(), b"stale").unwrap();
        assert!(paths.socket().exists());

        // Bind a mock agent.sock in the discovered summonr-agents directory.
        let agents_dir = dir.join("summonr-agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let agent_sock = agents_dir.join("agent.sock");
        let listener = UnixListener::bind(&agent_sock).unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let _ = summonr_proto::ipc_frame::read_frame(&mut stream);
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {"familiar": "scout", "user": "alice", "version": env!("CARGO_PKG_VERSION")}
                });
                let _ = summonr_proto::ipc_frame::write_frame(&mut stream, &resp);
            }
        });

        // Ensure SUMMONR_SOCKET is unset for this test.
        let prev = std::env::var_os("SUMMONR_SOCKET");
        std::env::remove_var("SUMMONR_SOCKET");
        let found = possessed_session(&paths).unwrap();
        if let Some(v) = prev {
            std::env::set_var("SUMMONR_SOCKET", v);
        }
        let _ = server.join();
        let _ = std::fs::remove_dir_all(&dir);

        let sess = found.expect("stale core.sock must not block agent.sock discovery");
        assert_eq!(sess.familiar, "scout");
    }
}

