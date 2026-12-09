use crate::grammar::{self, Op, Style};
use crate::rpc::{Client, RpcErr};
use crate::theme::{self, bold, paint, Ink};
use crate::util::{Config, Paths};
use crate::{core, finish, ritual, rubric, s, target};
use serde_json::{json, Value};

/// Offline compilation: never starts the core or contacts a backend.
pub(crate) fn validate_file(op: &Op, paths: &Paths) -> Result<Value, RpcErr> {
    let file = target(op, "ritual file")?;
    let path = std::path::Path::new(&file);
    let text = std::fs::read_to_string(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            RpcErr::not_found(format!("{file}: {e}"))
        } else {
            RpcErr::invalid(format!("{file}: {e}"))
        }
    })?;
    let mut def = ritual::parse_definition(path, &text).map_err(RpcErr::invalid)?;
    let db = if paths.db().exists() {
        Some(
            rusqlite::Connection::open_with_flags(
                paths.db(),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(|e| RpcErr::invalid(format!("cannot read saved dependencies: {e}")))?,
        )
    } else {
        None
    };
    let resolve = |name: &str, version: Option<u32>| -> Option<ritual::Resolved> {
        let db = db.as_ref()?;
        let row: (u32,String,String) = db.query_row("SELECT version,hash,def FROM rituals WHERE name=?1 AND (?2 IS NULL OR version=?2) ORDER BY version DESC LIMIT 1",rusqlite::params![name,version], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).ok()?;
        Some((row.0, row.1, ritual::decode_stored(&row.2).ok()?))
    };
    ritual::prepare(
        &mut def,
        path.parent().unwrap_or(std::path::Path::new(".")),
        &resolve,
    )
    .map_err(RpcErr::invalid)?;
    let cfg = load_config(paths)?;
    let (effects, mut warnings) =
        ritual::validate_with_warnings_cfg(&def, &resolve, &cfg, cfg.max_depth())
            .map_err(|errors| RpcErr::invalid(ritual::contract_message(&errors)).with(json!({"diagnostics": errors.into_iter().map(|message|json!({"code":"invalid_definition","file":file,"message":message})).collect::<Vec<_>>()})))?;
    warnings.extend(ritual::lint(&def));
    let schema_orders = ritual::collect_schema_orders(&def);
    let mut out = json!({"valid":true,"language_version":def.language_version,"hash":ritual::content_hash(&def),"effects":effects,"warnings":warnings,"definition":def});
    if !schema_orders.is_empty() {
        out["schema_orders"] = json!(schema_orders);
    }
    Ok(out)
}



pub(crate) fn check_saved_rituals(paths: &Paths) -> Result<Value, RpcErr> {
    let db_path = paths.db();
    if !db_path.try_exists().map_err(|e| RpcErr::invalid(format!("cannot locate saved rituals: {e}")))? {
        return Ok(json!({"checked": 0, "invalid": []}));
    }
    let cfg = load_config(paths)?;
    let mut db = rusqlite::Connection::open_with_flags(
        db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ).map_err(crate::store::error)?;
    let tx = db.transaction().map_err(crate::store::error)?;
    let (checked, invalid) = crate::store::Store::check_saved_rituals(&tx, &cfg)?;
    Ok(json!({"checked": checked, "invalid": invalid}))
}

/// Check if the running core reports a supervisor.
/// - `kind == "systemd"`: refuse `core stop` / `core restart` with the `systemctl` command.
/// - `kind == "unknown"`: allow the action and return a warning naming the unit.
fn check_supervisor(paths: &Paths, action: &str) -> Result<Option<String>, RpcErr> {
    let Ok(mut client) = Client::connect_existing(paths) else {
        return Ok(None);
    };
    let Ok(ping) = client.call("ping", json!({})) else {
        return Ok(None);
    };
    let Some(sup) = ping.get("supervisor").and_then(Value::as_object) else {
        return Ok(None);
    };
    let kind = sup.get("kind").and_then(Value::as_str).unwrap_or("unknown");
    let unit = sup.get("unit").and_then(Value::as_str).unwrap_or("unknown");
    if kind == "systemd" {
        let cmd_key = if action == "restart" { "restart_command" } else { "stop_command" };
        let fallback = format!(
            "sudo systemctl {action} {}",
            unit.strip_suffix(".service").unwrap_or(unit)
        );
        let cmd = sup.get(cmd_key).and_then(Value::as_str).unwrap_or(&fallback);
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
    Config::load(paths).map_err(|e| RpcErr::new("invalid_config", 2, e))
}

fn core_lock_held(paths: &Paths) -> bool {
    matches!(
        crate::util::try_lock_file(&paths.state.join("core.lock"), false),
        Ok(None)
    )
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
    if !paths.socket().exists() {
        if let Some(sock) = crate::link::discover_agent_socket(paths) {
            if let Ok(mut client) = Client::connect_socket(&sock) {
                if let Ok(who) = client.call("agent_whoami", json!({})) {
                    if let Some(session) = PossessedSession::from_greeting(sock, &who) {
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

/// Connect to the core, validating `config.yaml` once before autostart so
/// config errors report `invalid_config` (exit 2) immediately, and waiting
/// under one 5 s deadline when another core is already starting.
pub(crate) fn connect_core(paths: &Paths) -> Result<Client, RpcErr> {
    connect_core_inner(paths, false)
}

pub(crate) fn connect_mcp(paths: &Paths) -> Result<Client, RpcErr> {
    connect_core_inner(paths, true)
}

fn connect_core_inner(paths: &Paths, mcp: bool) -> Result<Client, RpcErr> {
    let client = if let Some(client) = Client::try_connect(paths) {
        client
    } else {
        load_config(paths)?;
        connect_cold_with_timeout(paths, std::time::Duration::from_secs(5), mcp)?
    };
    Client::check_core_version(paths);
    client.with_signer_from_env(paths)
}

fn connect_cold(paths: &Paths) -> Result<Client, RpcErr> {
    connect_cold_with_timeout(paths, std::time::Duration::from_secs(5), false)
}

fn connect_cold_with_timeout(
    paths: &Paths,
    timeout: std::time::Duration,
    mcp: bool,
) -> Result<Client, RpcErr> {
    let sock = paths.socket();
    let deadline = std::time::Instant::now() + timeout;
    let _ = crate::util::ensure_private_dir(&paths.state);
    // `core.lock` is acquired by the spawned `summonr core` child only after
    // exec, so a separate `core.start.lock` serializes cold-start callers
    // during the spawn window without blocking the child from taking `core.lock`.
    let start_lock = paths.state.join("core.start.lock");
    let mut start_guard = None;
    while std::time::Instant::now() < deadline {
        if let Some(client) = Client::try_connect(paths) {
            return Ok(client);
        }
        if start_guard.is_none() {
            if let Ok(Some(g)) = crate::util::try_lock_file(&start_lock, true) {
                start_guard = Some(g);
            }
        }
        if start_guard.is_some() && !core_lock_held(paths) {
            if mcp {
                core::check_mcp_start_version(paths, env!("CARGO_PKG_VERSION"))?;
            }
            return Client::spawn_and_connect(paths, deadline, mcp);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if let Some(client) = Client::try_connect(paths) {
        return Ok(client);
    }
    Err(RpcErr::new(
        "backend_unavailable",
        8,
        format!(
            "the core did not answer on {}; see {}",
            sock.display(),
            paths.state.join("core.log").display()
        ),
    ))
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

pub(crate) fn core_command(op: &Op, paths: &Paths) -> i32 {
    match op.positionals.first().map(String::as_str) {
        None => match if std::env::var_os(crate::rpc::MCP_AUTOSTART).is_some() {
            core::Core::open_mcp(paths.clone())
        } else {
            core::Core::open(paths.clone())
        }.and_then(super::super::core::Core::serve) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("summonr core: {e}");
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
                        eprintln!("warning: {w}");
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
                        eprintln!("warning: {msg}");
                    }
                }
            }
            if d["was_running"].as_bool().unwrap_or(false) {
                println!(
                    "The core restarted: pid {}, socket {}.",
                    d["pid"],
                    s(d, "socket")
                );
            } else {
                println!(
                    "The core started: pid {}, socket {}.",
                    d["pid"],
                    s(d, "socket")
                );
            }
        }),
        Some("status") => {
            if std::os::unix::net::UnixStream::connect(paths.socket()).is_err() {
                // What a core started now would load.
                let config_path = paths.config.join("config.yaml");
                let payload = match Config::load(paths) {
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
                            println!("No core is running (config.yaml failed to parse: {err}).");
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
                println!(
                    "The core keeps vigil: pid {}, {} active, socket {}.",
                    d["pid"],
                    d["active"],
                    s(d, "socket")
                );
                println!("  version {} ({})",
                    d["version"].as_str().unwrap_or("unknown"),
                    d["binary_path"].as_str().unwrap_or("unknown"));
                if let Some(h) = d["home"].as_str() {
                    println!("  home    {h}");
                }
                println!(
                    "  config  {}{}",
                    s(d, "config_path"),
                    if d["config_loaded"] == false { " (none; defaults)" } else { "" }
                );
                println!("  ollama  {}", s(d, "ollama_url"));
                if let Some(res) = d["resident"].as_array().filter(|a| !a.is_empty()) {
                    let list: Vec<&str> = res.iter().filter_map(Value::as_str).collect();
                    println!("  resident {}", list.join(", "));
                }
                if let Some(sup) = d["supervisor"].as_object() {
                    println!(
                        "  supervisor {} ({})",
                        sup.get("kind").and_then(Value::as_str).unwrap_or("unknown"),
                        sup.get("unit").and_then(Value::as_str).unwrap_or("unknown"),
                    );
                }
                if let Some(warning) = d["saved_ritual_warning"].as_str() {
                    println!("  {warning}");
                }
            })
        }
        Some(other) => finish(
            Err(crate::syntax_at(1, format!(
                "unknown core operation `{other}`; use `core`, `core status`, `core stop`, or `core restart`"
            ))),
            op.json,
            |_| {},
        ),
    }
}


const HELP_GROUPS: &[(&str, &[&str])] = &[
    ("Run", &["invoke", "rehearse", "circle", "await", "banish", "revive", "recast", "follow", "job", "rite"]),
    ("Write rituals", &["validate", "inscribe", "efface", "grimoire", "satchel", "reliquary"]),
    ("Permissions and approvals", &["grant", "revoke", "petition", "offering", "fence", "pool"]),
    ("Records and evidence", &["graveyard", "elegy", "ledger", "epitaph", "chain", "verify", "audit", "exhume"]),
    ("Sessions", &["summon", "soul", "bind", "imbue", "bid", "lethe"]),
    ("Testing and experiments", &["assay", "drill", "glean", "sweep", "judge", "weigh", "attune", "demo"]),
    ("Agents, peers and pacts", &["familiar", "possess", "mcp", "peer", "pact", "listen", "witness", "presence", "identity", "key"]),
    ("Organisation", &["org", "operator", "charter", "owner"]),
    ("The core", &["core", "help", "version"]),
];

pub(crate) fn help(style: Style, all: bool) {
    println!("{}", bold(Ink::Rubric, &format!("{} SUMMONR", theme::sun())));
    for (group, verbs) in HELP_GROUPS {
        rubric(group);
        let mut names = Vec::new();
        for name in *verbs {
            let (ritual, plain, _, meaning) = grammar::VERBS.iter()
                .find(|(ritual, _, _, _)| ritual == name).expect("help group command");
            let plain = if *ritual == "rehearse" { "run --dry-run" } else { plain };
            let (lead, other) = if style == Style::Flag && !plain.is_empty() {
                (plain, *ritual)
            } else {
                (*ritual, plain)
            };
            if all {
                println!("  {} {} {meaning}", bold(Ink::Bone, &format!("{lead:<16}")), paint(Ink::Dim, &format!("{other:<16}")));
            } else if other.is_empty() || *ritual == "rehearse" {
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
    for (kw, flag, meaning) in grammar::CLAUSES {
        if !all && !COMMON.contains(kw) {
            continue;
        }
        let (lead, other) = if style == Style::Flag { (*flag, *kw) } else { (*kw, *flag) };
        println!("  {lead:<22} {} {meaning}", paint(Ink::Dim, &format!("{other:<22}")));
    }
    if all {
        let example = "invoke inbox-triage given count=10 then return json within 5m";
        let args = example.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        let op = grammar::parse(&args).expect("help example");
        println!("\nExample: summonr {}", grammar::render(&op, style).join(" "));
    }
    println!("\nUse `summonr help COMMAND` for usage or `summonr help all` for both spellings and every clause.");
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let mut grouped: Vec<_> = HELP_GROUPS.iter().flat_map(|(_, names)| names.iter().copied()).collect();
        grouped.sort_unstable();
        let mut declared: Vec<_> = grammar::VERBS.iter().map(|(name, _, _, _)| *name).collect();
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
        let start_guard = crate::util::try_lock_file(&paths.state.join("core.start.lock"), true)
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
        let core_guard = crate::util::try_lock_file(&paths.state.join("core.lock"), true)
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
}
