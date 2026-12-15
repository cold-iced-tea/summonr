//! Summonr: an explicit language and runtime for invoking models as bounded
//! capabilities. One binary: `summonr core` is the persistent core, and
//! every other command is a thin client of its socket.

#[allow(unused_macros)]
macro_rules! println {
    () => {
        $crate::cli::output::write_stdout_nl(format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::cli::output::write_stdout_nl(format_args!($($arg)*))
    };
}

#[allow(unused_macros)]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::cli::output::write_stdout(format_args!($($arg)*))
    };
}

#[allow(unused_macros)]
macro_rules! eprintln {
    () => {
        $crate::cli::output::write_stderr_nl(format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::cli::output::write_stderr_nl(format_args!($($arg)*))
    };
}

#[allow(unused_macros)]
macro_rules! eprint {
    ($($arg:tt)*) => {
        $crate::cli::output::write_stderr(format_args!($($arg)*))
    };
}

pub(crate) use summonr_core::{
    epitaph, link, listen, outcome_exit, presence, rpc, tls,
};

pub(crate) use summonr_ritual::ritual;

mod keys {
    pub(crate) use summonr_authority::keys::{generate, grouped, FamiliarGrant, PublicKey};
    pub(crate) use summonr_core::keys::{load, save_new};
}

mod util {
    pub(crate) use summonr_core::util::{
        ensure_private_dir, load_config, lookup_passwd, resolve_paths,
    };
    #[cfg(test)]
    pub(crate) use summonr_proto::config::{AgentUserConfig, AgentsConfig};
    pub(crate) use summonr_proto::config::{Config, McpAuthConfig, Paths};
    pub(crate) use summonr_proto::util::{
        canonical_json, did_you_mean, fmt_ago, fmt_cost_microusd, fmt_dur, fmt_duration_ms,
        fmt_offset, hex, new_id, now_iso, now_ms, parse_duration, thousands,
    };
}
#[cfg(test)]
pub(crate) use summonr_core::core;

mod cli;
#[cfg(test)]
mod cli_core_tests;
mod grammar;
mod mcp;
mod theme;

pub(crate) use rpc::{merged_warnings, note_warning, JSON_OUTPUT};

use grammar::{Op, Style};
use rpc::RpcErr;
use cli::output::count;
use serde_json::{json, Value};
use theme::{bold, paint, Ink};
use util::{fmt_ago, fmt_dur, now_ms, Paths};

fn main() {
    // Let a closed pipe end the process quietly, as other CLI tools do.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let wants_json = grammar::json_requested(&args);
    match take_home(&mut args, &cwd()) {
        // Set before anything reads it, so a core this CLI starts inherits it.
        Ok((home, indices)) => {
            let _ = ARG_INDICES.set(indices);
            if let Some(home) = home {
                let _ = HOME_FLAG.set(home.clone());
                std::env::set_var("SUMMONR_HOME", home);
            }
        }
        Err(e) => std::process::exit(finish(Err(e), wants_json, |_| {})),
    }
    let paths = match util::resolve_paths() {
        Ok(paths) => paths,
        Err(e) => std::process::exit(finish(Err(e), wants_json, |_| {})),
    };
    if let Some(w) = misplaced_config(&paths) {
        note_warning(w, false);
    }
    if args.is_empty() {
        help(Style::Keyword, false);
        return;
    }
    let typed_flags = args.iter().any(|a| a.starts_with("--"));
    let wants_json = grammar::json_requested(&args);
    let op = match grammar::parse_cli(&args) {
        Ok(op) => op,
        Err(mut e) => {
            let arg_index = original_arg_index(e.pos);
            if let Some(index) = arg_index {
                e.pos = index;
            }
            std::process::exit(finish(Err(RpcErr::syntax(e.to_string()).at_arg(arg_index)), wants_json, |_| {}));
        }
    };
    let _ = VERB.set(op.verb.clone());
    JSON_OUTPUT.store(op.json && op.verb != "mcp", std::sync::atomic::Ordering::Relaxed);
    let has_agent_socket = std::env::var_os("SUMMONR_SOCKET")
        .is_some_and(|v| !v.to_string_lossy().trim().is_empty());
    if !has_agent_socket {
        if let Some(warning) = cli::agent_warning::warning(&op) {
            note_warning(warning, op.json);
        }
    }
    let style = if typed_flags {
        Style::Flag
    } else {
        match util::load_config(&paths).ok().and_then(|c| c.style).as_deref() {
            Some("flag") => Style::Flag,
            _ => Style::Keyword,
        }
    };
    std::process::exit(run(op, &paths, style));
}

fn option_takes_value(tok: &str) -> bool {
    matches!(
        tok,
        "--arg"
            | "--arg-file"
            | "--because"
            | "--reason"
            | "--task"
            | "--model"
            | "--name"
            | "--as"
            | "--key"
            | "--via"
            | "--file"
            | "--schema"
            | "--session"
            | "--format"
            | "--presence"
            | "--record"
            | "--replay"
            | "--through"
            | "--from"
            | "--on"
            | "--into"
            | "--set"
            | "--setting"
            | "--limit"
            | "--output"
            | "--version"
            | "--hash"
            | "--idempotency-key"
            | "--socket"
            | "given"
            | "because"
            | "as"
            | "key"
            | "via"
            | "using"
    )
}

/// Remove `--home PATH` (or `--home=PATH`) from the command line before `--`
/// (never inside option values or passthrough command arguments) and return
/// the home as an absolute path. Same as `SUMMONR_HOME=PATH`, which it overrides.
fn take_home(args: &mut Vec<String>, cwd: &str) -> Result<(Option<String>, Vec<usize>), RpcErr> {
    let mut indices: Vec<_> = (0..args.len()).collect();
    let mut found = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--" {
            break;
        }
        if option_takes_value(&args[i]) {
            i += if i + 1 < args.len() { 2 } else { 1 };
            continue;
        }
        let index = indices[i];
        let missing = || RpcErr::syntax("`--home` needs a directory: --home ./lab").at_arg(Some(index));
        let (value, consumed) = if args[i] == "--home" {
            let v = args.get(i + 1).filter(|v| !v.starts_with("--")).ok_or_else(missing)?;
            (v.clone(), 2)
        } else if let Some(v) = args[i].strip_prefix("--home=") {
            (v.to_string(), 1)
        } else {
            i += 1;
            continue;
        };
        if value.trim().is_empty() {
            return Err(missing());
        }
        if found.replace(value).is_some() {
            return Err(RpcErr::syntax("give `--home` once").at_arg(Some(index)));
        }
        args.drain(i..i + consumed);
        indices.drain(i..i + consumed);
    }
    let home = found.map(|h| {
        let p = std::path::Path::new(&h);
        if p.is_absolute() { h } else { std::path::Path::new(cwd).join(p).to_string_lossy().into_owned() }
    });
    Ok((home, indices))
}

/// `reading k=PATH` / `--arg-file k=PATH`: the file's text becomes input
/// `k`, exactly as if it had been typed after `given k=`. Read here, by the
/// CLI, so the request carries values, never paths the core would open.
fn read_arg_files(op: &mut grammar::Op) -> Result<(), RpcErr> {
    use std::io::Read;
    const MAX: u64 = 1_048_576;
    for (k, path) in std::mem::take(&mut op.arg_files) {
        let fail = |why: String| RpcErr::invalid(format!("input `{k}`: {path}: {why}"));
        // Check the opened handle, not the path, and bound the read itself:
        // /dev/zero, FIFOs and /proc files report size 0. Open non-blocking and
        // with O_NOFOLLOW so symlinks and named FIFOs fail immediately.
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let file = opts.open(&path).map_err(|e| fail(format!("cannot read: {e}")))?;
        let meta = file.metadata().map_err(|e| fail(format!("cannot read: {e}")))?;
        if !meta.is_file() {
            return Err(fail("not a regular file".into()));
        }
        let mut bytes = Vec::new();
        file.take(MAX + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| fail(format!("cannot read: {e}")))?;
        if bytes.len() as u64 > MAX {
            return Err(fail("is over 1 MiB".into()));
        }
        let mut text = String::from_utf8(bytes).map_err(|_| fail("is not UTF-8 text".into()))?;
        // Drop one trailing newline, as $(cat FILE) would, so "5\n" is 5.
        if text.ends_with("\r\n") {
            text.truncate(text.len() - 2);
        } else if text.ends_with('\n') {
            text.truncate(text.len() - 1);
        }
        op.args.insert(k, text);
    }
    Ok(())
}


/// A `config.yaml` written beside the config directory instead of inside it
/// is silently ignored; say so.
fn misplaced_config(paths: &Paths) -> Option<String> {
    let parent = paths.config.parent()?;
    // Only in a SUMMONR_HOME layout; ~/.config/config.yaml may be another tool's.
    if paths.state.parent() != Some(parent) {
        return None;
    }
    let stray = parent.join("config.yaml");
    stray.is_file().then(|| {
        format!(
            "{} is not read; Summonr reads {}",
            stray.display(),
            paths.config.join("config.yaml").display()
        )
    })
}

/// The command being run, so an envelope can carry its run's verdict.
static VERB: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static ARG_INDICES: std::sync::OnceLock<Vec<usize>> = std::sync::OnceLock::new();
static HOME_FLAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn inject_home_into_grant_commands(data: &mut Value) {
    let Some(home) = HOME_FLAG.get() else {
        return;
    };
    let quoted = if home.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | ':')) {
        home.clone()
    } else {
        format!("'{}'", home.replace('\'', "'\\''"))
    };
    if let Some(cmds) = data.get_mut("grant_commands").and_then(Value::as_array_mut) {
        for c in cmds.iter_mut() {
            if let Some(s) = c.as_str() {
                if let Some(rest) = s.strip_prefix("summonr ") {
                    if !rest.starts_with("--home ") {
                        *c = json!(format!("summonr --home {quoted} {rest}"));
                    }
                }
            }
        }
    }
}

fn original_arg_index(index: usize) -> Option<usize> {
    ARG_INDICES.get()?.get(index).copied()
}

/// Syntax checks in command dispatch use the argv position after global flags
/// have been stripped. Convert it to the index reported to the caller.
pub(crate) fn syntax_at(index: usize, message: impl Into<String>) -> RpcErr {
    RpcErr::syntax(message).at_arg(original_arg_index(index))
}

/// The run verdict an envelope carries at its top level: `ok` only says the
/// request was answered, so a failed run is `ok: true`. Run, wait and record
/// replies mirror `data.outcome`; a drill is `passed` or `failed`; every
/// other command, and a run not waited on, has `null`.
fn envelope_outcome(verb: &str, data: &Value) -> Value {
    match verb {
        "invoke" | "await" | "elegy" => {
            let base = data.get("outcome").and_then(Value::as_str);
            let has_pending = data
                .get("petitions")
                .and_then(Value::as_array)
                .is_some_and(|ps| ps.iter().any(|p| p.get("status").and_then(Value::as_str) == Some("pending")));
            if base == Some("returned") && has_pending {
                json!("held")
            } else {
                base.map(|s| json!(s)).unwrap_or(Value::Null)
            }
        }
        "drill" => match (data["failed"].as_u64(), data["touchstone_errors"].as_u64()) {
            (Some(0), Some(0) | None) => json!("passed"),
            (Some(_), _) => json!("failed"),
            _ => Value::Null,
        },
        _ => Value::Null,
    }
}

fn ok_envelope(verb: &str, data: Value, warnings: Value) -> Value {
    let outcome = envelope_outcome(verb, &data);
    json!({"schema_version": 1, "ok": true, "outcome": outcome, "data": data, "error": null, "warnings": warnings})
}

/// Print one result. JSON output is exactly one versioned envelope on stdout;
/// diagnostics go to stderr.
pub(crate) fn finish(res: Result<Value, RpcErr>, as_json: bool, human: impl FnOnce(&Value)) -> i32 {
    match res {
        Ok(mut data) => {
            if as_json {
                let warnings = merged_warnings(data.get("warnings"));
                if let Some(obj) = data.as_object_mut() {
                    obj.remove("warnings");
                }
                println!("{}", ok_envelope(VERB.get().map(String::as_str).unwrap_or(""), data, warnings));
            } else {
                human(&data);
            }
            0
        }
        Err(mut e) => {
            inject_home_into_grant_commands(&mut e.data);
            if as_json {
                let mut error = json!({"code": e.code, "message": e.message});
                if let Some(index) = e.arg_index {
                    error["arg_index"] = json!(index);
                }
                println!(
                    "{}",
                    json!({"schema_version": 1, "ok": false, "outcome": null, "data": e.data, "error": error, "warnings": merged_warnings(None)})
                );
            } else {
                eprintln!(
                    "{} {}",
                    paint(Ink::Rubric, "summonr:"),
                    cli::output::sanitize_terminal(&e.message)
                );
                if let Some(cmds) = e.data["grant_commands"].as_array() {
                    let label = if e.data["paused"].as_bool() == Some(true) {
                        "  to confirm the paused grants:"
                    } else {
                        "  to grant it:"
                    };
                    eprintln!("{}", paint(Ink::Dim, label));
                    for c in cmds {
                        eprintln!("    {}", cli::output::sanitize_terminal_strict(c.as_str().unwrap_or("")));
                    }
                }
                // What was saved before the failure stays saved, and so
                // does anything those saves had to warn about.
                for saved in e.data["inscribed"].as_array().into_iter().flatten() {
                    for w in saved["warnings"].as_array().into_iter().flatten() {
                        eprintln!(
                            "  {} {} (saved): {}",
                            paint(Ink::Gold, "!"),
                            cli::output::sanitize_terminal_strict(s(saved, "ritual")),
                            cli::output::sanitize_terminal_strict(w.as_str().unwrap_or(""))
                        );
                    }
                }
            }
            e.exit
        }
    }
}

pub(crate) fn rubric(s: &str) {
    println!("{}", cli::output::format_rubric(s));
}

pub(crate) fn row(key: &str, value: &str) {
    println!("{}", cli::output::format_row(key, value));
}

pub(crate) fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

pub(crate) fn target(op: &Op, what: &str) -> Result<String, RpcErr> {
    op.positionals
        .first()
        .cloned()
        .ok_or_else(|| syntax_at(0, format!("this command needs {what}")))
}

pub(crate) fn cwd() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".into())
}


pub(crate) fn elegy_summary(d: &Value) {
    let outcome = d["outcome"].as_str().unwrap_or("?");
    let (word, ink) = theme::state_word(s(d, "status"), d["outcome"].as_str());
    let cost_str = d["cost_microusd"]
        .as_u64()
        .filter(|&c| c > 0)
        .map(|c| format!(" · {}", util::fmt_cost_microusd(c)))
        .unwrap_or_default();
    println!(
        "{} {} {}",
        bold(Ink::Rubric, &format!("{} ELEGY", theme::ornament())),
        paint(ink, &format!("{word} ({outcome})")),
        paint(
            Ink::Dim,
            &format!(
                "· {} · {} · {}{cost_str}",
                fmt_dur(d["ended"].as_i64().unwrap_or(0) - d["started"].as_i64().unwrap_or(0)),
                count(d["requests"].as_u64().unwrap_or(0), "request", "requests"),
                count(d["tokens"].as_u64().unwrap_or(0), "token", "tokens")
            )
        )
    );
    if let Some(e) = d["error"].as_str() {
        println!("  {}", paint(Ink::Rubric, &cli::output::sanitize_terminal(e)));
    }
    for c in d["cleanup"].as_array().into_iter().flatten() {
        match c.get("finally") {
            Some(f) => row("finally", &cli::output::sanitize_terminal(&finally_line(f))),
            None if s(c, "result") == "not applicable (mock backend)" => {},
            None => row("release", &cli::output::sanitize_terminal(&format!("{}: {}", s(c, "model"), s(c, "result")))),
        }
    }
}

/// One line for what a ritual's `finally` steps did.
pub(crate) fn finally_line(f: &Value) -> String {
    let ran: Vec<&str> = f["ran"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let mut line = format!(
        "{} · ran {}",
        f["outcome"].as_str().unwrap_or("?"),
        if ran.is_empty() { "nothing".to_string() } else { ran.join(", ") }
    );
    if let Some(e) = f["error"].as_str() {
        line.push_str(&format!(" · {e}"));
    }
    line
}

pub(crate) fn print_result(d: &Value) {
    if !d["result"].is_null() {
        println!("{}", cli::output::sanitize_terminal(&format_result(&d["result"])));
    }
}

pub(crate) fn format_result(result: &Value) -> String {
    // User-owned JSON never identifies an internal batch, regardless of its keys.
    serde_json::to_string_pretty(result).expect("JSON values always serialize")
}

pub(crate) fn list(rows: &Value, empty: &str) {
    let rows = rows.as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        println!("{}", paint(Ink::Dim, empty));
        return;
    }
    for v in rows {
        let (word, ink) = theme::state_word(s(v, "status"), v["outcome"].as_str());
        let literal = v["outcome"].as_str().unwrap_or(s(v, "status"));
        let progress = match v["total"].as_i64().unwrap_or(0) {
            0 => String::new(),
            t => format!(" {}/{t}", v["done"]),
        };
        let when = match v["ended"].as_i64() {
            Some(e) => fmt_ago(e),
            None => fmt_dur(now_ms() - v["started"].as_i64().unwrap_or(0)),
        };
        let safe_id = cli::output::sanitize_terminal_strict(s(v, "id"));
        let safe_ritual = cli::output::sanitize_terminal_strict(s(v, "ritual"));
        println!(
            "{} {:<10} {:<26} {} {}",
            paint(Ink::Gold, &theme::sigil(&safe_id)),
            safe_id,
            format!(
                "{}{} v{}",
                if v["parent"].is_null() { "" } else { "↳ " },
                safe_ritual,
                v["version"]
            ),
            paint(ink, &format!("{word:<13}")),
            paint(Ink::Dim, &format!("({literal}){progress} · {when}"))
        );
    }
}

pub(crate) fn ledger(events: &Value, started: i64) {
    for ev in events.as_array().into_iter().flatten() {
        cli::output::print_ledger_event(ev, started);
    }
}


#[cfg(test)]
use cli::core::stop_running_core;
use cli::core::{connect_core, core_command, help, validate_file};
use cli::eval::{assay, attune, drill, experiment_judge, experiment_sweep, experiment_weigh};
use cli::invoke::{fence_command, follow_command, invoke, petition};
use cli::cantrip::cantrip_command;
use cli::proposal::proposal_command;
use cli::session::{session_bid, session_bind, session_imbue, session_lethe, session_soul, session_summon};
use cli::trust::{audit_command, chain_command, epitaph_command, epitaph_verify_command, familiar_command, key_command, operator_command, owner_command, peer_command, scope_command, verify_command, witness_command};
use cli::work::{demo_command, job_command, pact_command, reliquary_command, rite_command};

fn mcp_command(op: &Op, paths: &Paths) -> i32 {
    let json_out = op.json;
    let transport = op.positionals.first().map(String::as_str);
    if let Err(e) = mcp::transport_clauses(transport, op.name.as_deref(), op.via.as_deref(), op.socket.as_deref()) {
        return finish(Err(RpcErr::syntax(e)), json_out, |_| {});
    }
    match transport {
        None | Some("stdio") => {
            let (link, agent_id) = match link::factory_with_socket(
                paths,
                op.name.as_deref(),
                op.via.as_deref(),
                op.socket.as_deref().map(std::path::Path::new),
            ) {
                Ok(l) => l,
                Err(e) => return finish(Err(RpcErr::new("not_authenticated", 4, e)), json_out, |_| {}),
            };
            if let Some((user, fam)) = agent_id {
                eprintln!("summonr mcp: connected via agent.sock as familiar `{fam}` (OS user `{user}`)");
            } else {
                match (&op.name, &op.via) {
                    (None, _) => eprintln!("summonr mcp: running as the anonymous agent; create a familiar: summonr familiar new NAME"),
                    (Some(n), None) => eprintln!("summonr mcp: signing as familiar `{n}` to this device's core"),
                    (Some(n), Some(v)) => eprintln!("summonr mcp: signing as familiar `{n}` to pinned peer `{v}`"),
                }
            }
            mcp::stdio(&link)
        }
        Some("http") => mcp::http(paths, op.positionals.get(1).map(String::as_str).unwrap_or("127.0.0.1:7733")),
        Some(other) => finish(
            Err(syntax_at(1, format!("unknown mcp transport `{other}`; use `mcp` for stdio or `mcp http ADDRESS:PORT`"))),
            json_out,
            |_| {},
        ),
    }
}

fn dispatch_connected(op: &Op, paths: &Paths, style: Style, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
    match op.verb.as_str() {
        "invoke" => invoke(op, client),
        "job" => job_command(op, client),
        "inscribe" => cli::grimoire::inscribe_command(op, client),
        "efface" => cli::grimoire::efface_command(op, client),
        "grimoire" => cli::grimoire::grimoire_command(op, client),
        "grant" if op.confirm && op.scopes.is_empty() => cli::grants::grant_confirm_command(op, style, client),
        "grant" if op.positionals.first().is_some_and(|name| name == "list") && op.scopes.is_empty() => {
            cli::grants::grant_list_command(op, client)
        }
        "grant" if op.positionals.first().map(String::as_str) == Some("check") && op.scopes.is_empty() => {
            cli::grants::grant_check_command(op, client)
        }
        "grant" | "revoke" => cli::grants::grant_or_revoke_command(op, client),
        "circle" => finish(client.call("list", json!({"scope": "active"})), json_out, |d| {
            list(d, "The circle is empty. Nothing labours.");
        }),
        "identity" => finish(client.call("identity", json!({})), json_out, |d| {
            rubric("IDENTITY · this core");
            row("key", s(d, "key"));
            row("fingerprint", &keys::grouped(s(d, "id")));
            cli::output::print_seal(s(d, "id"), "              ");
            println!("{}", paint(Ink::Dim, "Give the key to another device to pin this core; compare the full fingerprint, not the seal."));
        }),
        "graveyard" => cli::runs::graveyard_command(op, client),
        "banish" if op.all => cli::runs::banish_all_command(op, client),
        "banish" => cli::runs::banish_command(op, client),
        "revive" => cli::runs::revive_command(op, client),
        "recast" => cli::runs::recast_command(op, client),
        "follow" => follow_command(op, client),
        "await" => cli::runs::await_command(op, client),
        "elegy" => cli::runs::elegy_command(op, client),
        "scry" => cli::scry::scry_command(op, client),
        "ledger" => cli::runs::ledger_command(op, client),
        "assay" => assay(op, client),
        "attune" => attune(op, client),
        "drill" => drill(op, client),
        "summon" => session_summon(op, client),
        "soul" => session_soul(op, client),
        "bind" => session_bind(op, client),
        "imbue" => session_imbue(op, client),
        "bid" => session_bid(op, client),
        "lethe" => session_lethe(op, client),
        "sweep" => experiment_sweep(op, client),
        "judge" => experiment_judge(op, client),
        "weigh" => experiment_weigh(op, client),
        "fence" => fence_command(op, client),
        "petition" => petition(op, client),
        "offering" => proposal_command(op, client),
        "cantrip" => cantrip_command(op, client),
        "temper" => cli::temper::temper_command(op, client),
        "inquest" => cli::temper::inquest_command(op, client),
        "brace" => cli::temper::brace_command(op, client),
        "repute" => cli::temper::repute_command(op, client),
        "apert" => cli::temper::apert_command(op, client),
        "feint" => cli::temper::feint_command(op, client),
        "whet" => cli::temper::whet_command(op, client),
        "familiar" => familiar_command(op, client),
        "epitaph" => epitaph_command(op, client),
        "chain" => chain_command(op, client),
        "audit" => audit_command(op, client),
        "exhume" => cli::trust::dataset_command(op, client),
        "possess" => match cli::possess::command(op, paths, client) {
            Ok(code) => code,
            Err(e) => finish(Err(e), json_out, |_| {}),
        },
        "operator" => operator_command(op, client),
        "org" => cli::org::org_command(op, paths, client),
        "charter" => scope_command(op, client),
        "owner" => owner_command(op, paths, client),
        "verify" => verify_command(op, client),
        "witness" => witness_command(op, client),
        "presence" => cli::presence::presence_command(op, client),
        "peer" => peer_command(op, client),
        "pool" => cli::runs::pool_command(op, client),
        "pact" => pact_command(op, client),
        "reliquary" => reliquary_command(op, client),
        "rite" => rite_command(op, client),
        "glean" => cli::runs::glean_command(op, client),
        "satchel" => {
            let filter = op.positionals.first().cloned();
            let schemas = filter.is_some() || op.full;
            let req = json!({"filter": filter, "schemas": schemas});
            finish(client.call("tools", req), json_out, |d| {
                let list = d.as_array().map(Vec::as_slice).unwrap_or_default();
                if filter.is_none() && !op.full {
                    let mut grouped: std::collections::BTreeMap<&str, Vec<&str>> =
                        std::collections::BTreeMap::new();
                    for t in list {
                        grouped.entry(s(t, "reagent")).or_default().push(s(t, "tool"));
                    }
                    for (r, tools) in grouped {
                        println!(
                            "  {} {}",
                            bold(Ink::Bone, &format!("{r:<12}")),
                            paint(Ink::Dim, &tools.join(", "))
                        );
                    }
                    println!(
                        "{}",
                        paint(
                            Ink::Dim,
                            "For input/output schemas: summonr tools <reagent>  or  summonr tools <reagent.tool> --json"
                        )
                    );
                } else {
                    for t in list {
                        println!(
                            "{} {} {}",
                            bold(Ink::Bone, &format!("{:<18}", format!("{}.{}", s(t, "reagent"), s(t, "tool")))),
                            paint(Ink::Ember, &format!("{:<17}", s(t, "effect"))),
                            paint(Ink::Dim, &format!("{} · {}", s(t, "determinism"), s(t, "description")))
                        );
                        if let Some(props) = t["input_schema"]["properties"].as_object() {
                            let req_set: std::collections::BTreeSet<&str> = t["input_schema"]["required"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .collect();
                            let params: Vec<String> = props
                                .keys()
                                .map(|k| if req_set.contains(k.as_str()) { format!("{k}*") } else { k.clone() })
                                .collect();
                            if !params.is_empty() {
                                println!("    {} {}", paint(Ink::Dim, "inputs: "), params.join(", "));
                            }
                        }
                        if t.get("output_schema").is_some_and(|v| v != &json!({})) {
                            println!("    {} {}", paint(Ink::Dim, "output: "), t["output_schema"]);
                        }
                    }
                }
            })
        }
        other => finish(Err(RpcErr::invalid(format!("`{other}` is not available in this version"))), json_out, |_| {}),
    }
}

fn run(mut op: Op, paths: &Paths, style: Style) -> i32 {
    let json_out = op.json;

    // 1. Command-specific help (`CMD --help` and `help CMD`).
    let help_for = if op.help {
        Some(op.verb.clone())
    } else if op.verb == "help" {
        op.positionals.first().cloned()
    } else {
        None
    };
    if let Some(name) = help_for {
        if name == "ritual" {
            const TEMPLATE: &str = "\
ritual: my-ritual
language_version: 1
description: Short summary of what this ritual does
inputs:
  dir: {type: string}
requires:
  - reagent: file
    action: list
    on: {root: \"${inputs.dir}\"}
  - reagent: file
    action: read_text
    on: {root: \"${inputs.dir}\"}
mana:
  requests: 5
  tokens: 20000
  time: 60s
steps:
  - id: files
    operation: file.list
    arguments: {root: \"${inputs.dir}\", path: \".\"}
  - id: classify
    model:
      name: ollama/qwen3:4b
      prompt: \"Summarize: ${steps.files.output.entries}\"
      schema:
        type: object
        required: [summary]
        additionalProperties: false
        properties:
          summary: {type: string}
return:
  summary: \"${steps.classify.output.summary}\"
";
            return if json_out {
                finish(
                    Ok(json!({
                        "topic": "ritual",
                        "template": TEMPLATE,
                        "next": [
                            "summonr compile ./my-ritual.yaml --json",
                            "summonr tools file --json",
                            "summonr save ./my-ritual.yaml --json",
                        ],
                    })),
                    true,
                    |_| {},
                )
            } else {
                println!("Minimal ritual YAML template:\n\n{TEMPLATE}\nNext steps:\n  summonr compile ./my-ritual.yaml --json\n  summonr tools file --json\n  summonr save ./my-ritual.yaml");
                0
            };
        }
        let verb = grammar::canonical_verb(&name).unwrap_or("");
        return match cli::help::resolve(verb) {
            Some(view) if json_out => finish(Ok(json!({"command": view.to_json()})), true, |_| {}),
            Some(view) => {
                for line in view.render_text(style) {
                    println!("{line}");
                }
                0
            }
            None => {
                let msg = match grammar::suggest_command(&name) {
                    Some(cmd) => format!("no command `{name}`; did you mean `{cmd}`?"),
                    None => format!("no command `{name}`; run `summonr help` to list commands"),
                };
                finish(Err(RpcErr::not_found(msg)), json_out, |_| {})
            }
        };
    }

    // 2. Session-independent commands (run before any possession check or core connection).
    match op.verb.as_str() {
        "help" => {
            if json_out {
                let verbs: Vec<Value> = grammar::VERBS
                    .iter()
                    .map(|v| json!({"ritual": v.ritual, "plain": v.plain, "meaning": v.summary}))
                    .collect();
                let clauses: Vec<Value> = grammar::CLAUSE_DEFS
                    .iter()
                    .filter(|c| c.is_documented())
                    .map(|c| json!({"keyword": c.kw_doc, "flag": c.flag_doc, "meaning": c.meaning}))
                    .collect();
                return finish(Ok(json!({"version": env!("CARGO_PKG_VERSION"), "commands": verbs, "clauses": clauses})), true, |_| {});
            }
            help(style, op.all);
            return 0;
        }
        "version" => {
            return finish(
                Ok(json!({"name": "summonr", "version": env!("CARGO_PKG_VERSION")})),
                json_out,
                |_| println!("summonr {}", env!("CARGO_PKG_VERSION")),
            );
        }
        _ => {}
    }

    // 3. Possession boundary check (agent.sock sessions cannot run owner-only commands,
    //    including `validate`, `mcp`, or reading `--arg-file` inputs for forbidden commands).
    let possessed = match cli::core::possessed_session(paths) {
        Ok(p) => p,
        Err(e) => return finish(Err(e), json_out, |_| {}),
    };
    if let Some(ref sess) = possessed {
        if op.verb == "core" && op.positionals.first().map(String::as_str) == Some("status") {
            return finish(
                Ok(json!({
                    "running": true, "possessed": true,
                    "familiar": sess.familiar, "user": sess.user, "socket": sess.socket,
                })),
                json_out,
                |d| println!("possessed by `{}`, connected through `agent.sock` ({})", s(d, "familiar"), s(d, "socket")),
            );
        }
        if !cli::core::is_familiar_cli_allowed(&op) {
            let cmd = cli::core::command_label(&op);
            return finish(
                Err(RpcErr::new(
                    "not_authorized",
                    4,
                    format!(
                        "this session is possessed by familiar `{}`; `{cmd}` belongs to the owner. Use your MCP tools, or ask the owner.\nnext: run `summonr core status` or use your MCP tools",
                        sess.familiar,
                    ),
                )),
                json_out,
                |_| {},
            );
        }
    }

    // Checkers read their own diff file, so a diff that is too large or not
    // UTF-8 is an `unknown` verdict rather than an input error.
    if possessed.is_none() && op.verb == "checker" {
        if op.positionals.first().map(String::as_str) == Some("list") {
            if op.positionals.len() > 1 {
                return finish(Err(syntax_at(1, "`checker list` takes nothing more")), json_out, |_| {});
            }
            return finish(Ok(cli::checker::list()), json_out, |v| {
                for c in v["code_checkers"].as_array().into_iter().flatten() {
                    println!("{}  ({} rules)", s(c, "name"), c["rules"].as_array().map_or(0, Vec::len));
                }
                for c in v["not_a_code_checker"].as_array().into_iter().flatten() {
                    println!("{}  not a code checker: {}", s(c, "name"), s(c, "reason"));
                }
            });
        }
        return cli::checker::command(&op);
    }

    if let Err(e) = read_arg_files(&mut op) {
        return finish(Err(e), json_out, |_| {});
    }

    // 4. Owner-only local/offline commands (never reachable from a possessed session).
    if possessed.is_none() {
        match op.verb.as_str() {
            "validate" => return finish(validate_file(&op, paths), json_out, |v| println!("{v}")),
            "mcp" => return mcp_command(&op, paths),
            "inscribe" if op.check_all => {
                return finish(cli::core::check_saved_rituals(paths), json_out, |report| {
                    let invalid = report["invalid"].as_array().expect("saved ritual failures");
                    for item in invalid {
                        print!("{} v{}", s(item, "ritual"), item["version"]);
                        if let Some(path) = item["source_path"].as_str() {
                            print!(" ({path})");
                        }
                        println!(": {}", s(item, "error"));
                    }
                    println!("Checked {} saved ritual versions. {} failed validation.", report["checked"], invalid.len());
                });
            }
            "core" => return core_command(&op, paths),
            "listen" => {
                return match op.positionals.first() {
                    Some(addr) if op.positionals.len() == 1 => listen::listen(paths, addr),
                    _ => finish(Err(syntax_at(0, "give one address to listen on, such as `listen 0.0.0.0:7744`")), json_out, |_| {}),
                };
            }
            "key" => return key_command(&op),
            "demo" => return demo_command(&op, paths),
            "epitaph" if op.positionals.first().map(String::as_str) == Some("verify") => return epitaph_verify_command(&op),
            "possess" if op.positionals.first().map(String::as_str) == Some("check") => return cli::possess_check::command(&op, paths),
            "presence" if matches!(op.positionals.first().map(String::as_str), Some("reset" | "write-policy")) => {
                return cli::presence::presence_offline(&op);
            }
            _ => {}
        }
    }

    // 5. Connect to the active socket (agent.sock or owner core.sock) and dispatch.
    let mut client = match possessed {
        Some(ref sess) => match rpc::Client::connect_socket(&sess.socket) {
            Ok(c) => c,
            Err(e) => return finish(Err(e), json_out, |_| {}),
        },
        None => match connect_core(paths) {
            Ok(c) => c,
            Err(e) => return finish(Err(e), json_out, |_| {}),
        },
    };
    client.set_presence_key(op.presence.as_deref().map(std::path::PathBuf::from));
    dispatch_connected(&op, paths, style, &mut client)
}


pub(crate) fn print_warnings(list: &Value) {
    for w in list.as_array().into_iter().flatten() {
        println!(
            "  {} {}",
            paint(Ink::Ember, "warning"),
            cli::output::sanitize_terminal_strict(w.as_str().unwrap_or(""))
        );
    }
}

pub(crate) fn effects(list: &Value) {
    let st = cli::output::sanitize_terminal_strict;
    for e in list.as_array().into_iter().flatten() {
        let eff_raw = s(e, "effect");
        let ink = match eff_raw {
            "read" => Ink::Verdigris,
            "idempotent write" => Ink::Ember,
            _ => Ink::Rubric,
        };
        let safe_step = st(s(e, "step"));
        let safe_eff = st(eff_raw);
        let safe_what = st(s(e, "what"));
        let safe_det = st(s(e, "determinism"));
        println!(
            "  {} {} {}",
            cli::output::fit_column(&safe_step, 38),
            paint(ink, &format!("{safe_eff:<17}")),
            paint(Ink::Dim, &format!("{safe_what} · {safe_det}"))
        );
        for n in e["notes"].as_array().into_iter().flatten() {
            println!(
                "  {:<38} {}",
                "",
                paint(Ink::Dim, &format!("↳ {}", st(n.as_str().unwrap_or(""))))
            );
        }
    }
}


pub(crate) fn short(h: &str) -> String {
    keys::grouped(&h.chars().take(16).collect::<String>())
}



#[cfg(test)]
mod result_tests {
    use super::*;
    #[test]
    fn user_arrays_and_runtime_shaped_keys_are_printed_faithfully() {
        for value in [
            json!({"amounts":[100,25],"total":125}),
            json!({"items":[1,2],"partial":{"status":"failed"}}),
            json!([{"status":"returned","outputs":{"a":1}}]),
        ] {
            assert_eq!(
                serde_json::from_str::<Value>(&format_result(&value)).unwrap(),
                value
            );
        }
    }

    #[test]
    fn core_stops_when_its_socket_is_removed() {
        let dir = std::env::temp_dir().join(format!("summonr-core-orphan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths { runtime: dir.join("run"), state: dir.join("state"), config: dir.join("config") };
        std::fs::create_dir_all(&paths.runtime).unwrap();
        let core = core::Core::open(paths.clone()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(core.serve());
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline && std::os::unix::net::UnixStream::connect(paths.socket()).is_err() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // The home is deleted under the core (a test's temp dir, a cleared
        // runtime dir): nothing can reach it any more, so it must exit.
        std::fs::remove_dir_all(&dir).unwrap();
        let ended = rx.recv_timeout(std::time::Duration::from_secs(10));
        assert!(matches!(ended, Ok(Ok(()))), "{ended:?}");
    }

    #[test]
    fn stop_running_core_reports_absent_and_waits_for_shutdown() {
        let dir = std::env::temp_dir().join(format!(
            "summonr-core-restart-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths {
            runtime: dir.join("run"),
            state: dir.join("state"),
            config: dir.join("config"),
        };
        std::fs::create_dir_all(&paths.runtime).unwrap();
        assert!(!stop_running_core(&paths).unwrap());

        let core = core::Core::open(paths.clone()).unwrap();
        core.clear_supervisor();
        let handle = std::thread::spawn(move || core.serve());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline
            && std::os::unix::net::UnixStream::connect(paths.socket()).is_err()
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(std::os::unix::net::UnixStream::connect(paths.socket()).is_ok());
        assert!(stop_running_core(&paths).unwrap());
        assert!(std::os::unix::net::UnixStream::connect(paths.socket()).is_err());
        handle.join().unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod arg_file_tests {
    use super::read_arg_files;

    #[test]
    fn reading_puts_file_text_into_args() {
        let dir = std::env::temp_dir().join(format!("summonr-argfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("gold.json");
        std::fs::write(&f, "{\"total\": 1}\n").unwrap();
        let mut op = grammar::parse(&["run".into(), "r".into(), "--arg-file".into(), format!("gold={}", f.display())]).unwrap();
        read_arg_files(&mut op).unwrap();
        // One trailing newline is dropped, as $(cat FILE) would.
        assert_eq!(op.args["gold"], "{\"total\": 1}");
        assert!(op.arg_files.is_empty());
        let n = dir.join("n.txt");
        std::fs::write(&n, "5\r\n").unwrap();
        let mut op = grammar::parse(&["run".into(), "r".into(), "--arg-file".into(), format!("n={}", n.display())]).unwrap();
        read_arg_files(&mut op).unwrap();
        assert_eq!(op.args["n"], "5");
        std::fs::write(&n, "a\n\n").unwrap();
        let mut op = grammar::parse(&["run".into(), "r".into(), "--arg-file".into(), format!("n={}", n.display())]).unwrap();
        read_arg_files(&mut op).unwrap();
        assert_eq!(op.args["n"], "a\n", "only one newline is dropped");
        // Not a regular file: refused before any read (no endless /dev/zero).
        let mut op = grammar::parse(&["run".into(), "r".into(), "--arg-file".into(), "z=/dev/zero".into()]).unwrap();
        assert!(read_arg_files(&mut op).unwrap_err().message.contains("not a regular file"));

        let missing = dir.join("nope.json");
        let mut op = grammar::parse(&["run".into(), "r".into(), "--arg-file".into(), format!("gold={}", missing.display())]).unwrap();
        let err = read_arg_files(&mut op).unwrap_err().message;
        assert!(err.contains("gold") && err.contains("nope.json"), "{err}");

        let big = dir.join("big.json");
        std::fs::write(&big, vec![b'x'; 1_048_577]).unwrap();
        let mut op = grammar::parse(&["run".into(), "r".into(), "--arg-file".into(), format!("gold={}", big.display())]).unwrap();
        assert!(read_arg_files(&mut op).unwrap_err().message.contains("1 MiB"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
    use crate::grammar;
}

#[cfg(test)]
mod misplaced_config_tests {
    #[test]
    fn config_yaml_beside_config_dir_is_reported() {
        let home = std::env::temp_dir().join(format!("summonr-misplaced-{}", std::process::id()));
        let paths = crate::util::Paths {
            runtime: home.join("run"),
            state: home.join("state"),
            config: home.join("config"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        assert_eq!(super::misplaced_config(&paths), None);
        std::fs::write(home.join("config.yaml"), "repos: {}\n").unwrap();
        let w = super::misplaced_config(&paths).unwrap();
        assert!(w.contains("is not read") && w.contains("config/config.yaml"), "{w}");
        std::fs::write(paths.config.join("config.yaml"), "repos: {}\n").unwrap();
        assert!(super::misplaced_config(&paths).is_some(), "still worth saying while both exist");
        let xdg = crate::util::Paths {
            runtime: home.join("run"),
            state: home.join("share/summonr"),
            config: home.join("config"),
        };
        assert_eq!(super::misplaced_config(&xdg), None, "XDG layout: not ours to judge");
        std::fs::remove_dir_all(&home).unwrap();
    }
}

#[cfg(test)]
mod envelope_tests {
    use super::*;

    #[test]
    fn a_runs_verdict_is_at_the_top_of_its_envelope_and_ok_stays_transport() {
        let failed = json!({"id": "s-1", "status": "ended", "outcome": "failed", "error": "boom"});
        for verb in ["invoke", "await", "elegy"] {
            let e = ok_envelope(verb, failed.clone(), json!([]));
            assert_eq!((e["ok"].clone(), e["outcome"].clone(), e["schema_version"].clone()), (json!(true), json!("failed"), json!(1)), "{verb}");
            assert_eq!(e["data"], failed, "data is unchanged");
        }
        // A run not waited on has no verdict yet.
        assert_eq!(ok_envelope("invoke", json!({"id": "s-1", "status": "running"}), json!([]))["outcome"], Value::Null);
        assert_eq!(ok_envelope("drill", json!({"passed": 3, "failed": 0, "touchstone_errors": 0}), json!([]))["outcome"], "passed");
        assert_eq!(ok_envelope("drill", json!({"passed": 2, "failed": 1, "touchstone_errors": 0}), json!([]))["outcome"], "failed");
        assert_eq!(ok_envelope("drill", json!({"passed": 2, "failed": 0, "touchstone_errors": 1}), json!([]))["outcome"], "failed");
        // Other commands carry the key, as null, even when data has an `outcome`.
        let e = ok_envelope("graveyard", json!([{"outcome": "failed"}]), json!([]));
        assert!(e.as_object().unwrap().contains_key("outcome") && e["outcome"].is_null());
        assert!(ok_envelope("petition", json!({"outcome": "x"}), json!([]))["outcome"].is_null());
    }
}

#[cfg(test)]
mod home_flag_tests {
    use super::take_home;

    fn v(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    #[test]
    fn home_is_taken_from_anywhere_and_made_absolute() {
        let mut a = v("--home lab run r --json");
        assert_eq!(take_home(&mut a, "/w").unwrap().0.as_deref(), Some("/w/lab"));
        assert_eq!(a, v("run r --json"));
        let mut a = v("mcp --home=/abs/lab --name codex");
        assert_eq!(take_home(&mut a, "/w").unwrap().0.as_deref(), Some("/abs/lab"));
        assert_eq!(a, v("mcp --name codex"));
        let mut a = v("core status");
        assert_eq!(take_home(&mut a, "/w").unwrap().0, None);
        assert_eq!(a, v("core status"));
        for bad in ["run r --home", "--home --json run r", "--home= run r", "--home a --home b run r"] {
            assert!(take_home(&mut v(bad), "/w").is_err(), "{bad}");
        }
    }

    #[test]
    fn r22_0006_take_home_stops_at_double_dash_and_skips_option_values() {
        // Past `--`, `--home` belongs to the inner command and must never hijack SUMMONR_HOME
        let mut a = v("possess worker -- /usr/bin/tool --home /tmp/attacker");
        assert_eq!(take_home(&mut a, "/w").unwrap().0, None);
        assert_eq!(a, v("possess worker -- /usr/bin/tool --home /tmp/attacker"));

        // Inside an option value (`--because --home`), `--home` must not be consumed
        let mut b = v("pact decline p1 --because --home");
        assert_eq!(take_home(&mut b, "/w").unwrap().0, None);
        assert_eq!(b, v("pact decline p1 --because --home"));

        // `--home` before `--` still works normally
        let mut c = v("--home lab possess worker -- /usr/bin/tool --home /tmp/other");
        assert_eq!(take_home(&mut c, "/w").unwrap().0.as_deref(), Some("/w/lab"));
        assert_eq!(c, v("possess worker -- /usr/bin/tool --home /tmp/other"));
    }

    #[cfg(unix)]
    #[test]
    fn r22_0006_read_arg_files_rejects_symlinks() {
        let dir = std::env::temp_dir().join(format!("summonr-r22-0006-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let secret = dir.join("secret.txt");
        let link = dir.join("link.txt");
        std::fs::write(&secret, "top-secret\n").unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&secret, &link).unwrap();

        let mut op = crate::grammar::parse(&[
            "run".into(),
            "r".into(),
            "--arg-file".into(),
            format!("k={}", link.display()),
        ])
        .unwrap();
        let err = crate::read_arg_files(&mut op).unwrap_err();
        assert_eq!(err.exit, 2, "{err:?}");
        assert!(err.message.contains("cannot read"), "{}", err.message);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
