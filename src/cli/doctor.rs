//! `summonr doctor`: find every installed summonr and flag copies that
//! differ. Read-only: it reads files and directories, never executes a
//! binary it finds (the build is read from the binary's bytes) and never
//! writes.

use crate::build_info::{self, Embedded};
use crate::grammar::Op;
use crate::rpc::RpcErr;
use crate::util::Paths;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use summonr_proto::util::sanitize_terminal_strict;

pub(crate) const DEFAULT_BIN_DIR: &str = "/usr/local/bin";
const BINARY_CAP: u64 = 512 * 1024 * 1024;
const CONFIG_CAP: u64 = 64 * 1024 * 1024;

/// Where to look. Built from the process environment for the CLI, and from
/// temporary directories in tests.
#[derive(Debug, Clone)]
pub(crate) struct Env {
    pub home: Option<PathBuf>,
    pub path: Vec<PathBuf>,
    pub user_unit_dirs: Vec<PathBuf>,
    pub system_unit_dirs: Vec<PathBuf>,
    pub canonical: PathBuf,
    pub running: Option<PathBuf>,
    pub proc_dir: Option<PathBuf>,
}

impl Env {
    pub(crate) fn from_process(bin_dir: Option<&str>) -> Result<Env, RpcErr> {
        let canonical = canonical_path(bin_dir)?;
        let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute());
        let path = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).filter(|d| d.is_absolute()).collect())
            .unwrap_or_default();
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home.as_ref().map(|h| h.join(".config")));
        let mut user_unit_dirs: Vec<PathBuf> = config_home.into_iter().map(|c| c.join("systemd/user")).collect();
        user_unit_dirs.extend(["/etc/systemd/user", "/usr/local/lib/systemd/user", "/usr/lib/systemd/user", "/lib/systemd/user"].map(PathBuf::from));
        let system_unit_dirs = ["/etc/systemd/system", "/run/systemd/system", "/usr/local/lib/systemd/system", "/usr/lib/systemd/system", "/lib/systemd/system"]
            .map(PathBuf::from)
            .to_vec();
        Ok(Env {
            home,
            path,
            user_unit_dirs,
            system_unit_dirs,
            canonical,
            running: std::fs::read_link("/proc/self/exe").ok(),
            proc_dir: Some(PathBuf::from("/proc")),
        })
    }
}

/// `DIR/summonr`, for an absolute, normalized `DIR` (default `/usr/local/bin`).
pub(crate) fn canonical_path(bin_dir: Option<&str>) -> Result<PathBuf, RpcErr> {
    let dir = Path::new(bin_dir.unwrap_or(DEFAULT_BIN_DIR));
    if !dir.is_absolute() || dir.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return Err(RpcErr::invalid(format!(
            "`--bin-dir` must be an absolute path without `.` or `..`: {}",
            dir.display()
        )));
    }
    Ok(dir.join("summonr"))
}

/// One place that names a summonr binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Site {
    /// `path`, `unit`, `user-unit`, `mcp`, or `process`.
    pub kind: &'static str,
    /// The file (or PATH directory, or process) that names it.
    pub source: PathBuf,
    /// The line, server name or command line.
    pub detail: String,
    /// The path as written (may be a symlink, or a bare name).
    pub command: String,
    /// The path as written, made absolute (bare names searched on PATH).
    pub path: Option<PathBuf>,
    /// The file it finally resolves to.
    pub resolved: Option<PathBuf>,
    pub error: Option<String>,
    /// For units: the `SUMMONR_HOME` the unit sets, if any.
    pub summonr_home: Option<PathBuf>,
    /// For processes: the binary was replaced or deleted after it started.
    pub deleted: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Binary {
    pub path: PathBuf,
    pub sha256: Option<String>,
    pub build: Option<Embedded>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Report {
    pub canonical: PathBuf,
    pub canonical_real: Option<PathBuf>,
    pub sites: Vec<Site>,
    pub binaries: BTreeMap<PathBuf, Binary>,
    pub running: Option<Binary>,
    /// Drift: copies that differ, missing files, stale processes.
    pub problems: Vec<String>,
    /// Not drift yet, but not one binary either: separate identical copies.
    pub notes: Vec<String>,
}

impl Report {
    pub(crate) fn canonical_binary(&self) -> Option<&Binary> {
        self.canonical_real.as_ref().and_then(|p| self.binaries.get(p))
    }
}

pub(crate) fn sha256_file(path: &Path) -> Result<(Vec<u8>, String), String> {
    use std::io::Read;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = opts.open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let meta = file.metadata().map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let mut bytes = Vec::with_capacity(meta.len().min(BINARY_CAP) as usize);
    file.take(BINARY_CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if bytes.len() as u64 > BINARY_CAP {
        return Err(format!("{} is larger than {} MiB", path.display(), BINARY_CAP >> 20));
    }
    let hash = sha256_hex(&bytes);
    Ok((bytes, hash))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    crate::util::hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

fn inspect(path: &Path) -> Binary {
    match sha256_file(path) {
        Ok((bytes, hash)) => Binary {
            path: path.to_path_buf(),
            sha256: Some(hash),
            build: build_info::find_embedded(&bytes),
            error: None,
        },
        Err(e) => Binary { path: path.to_path_buf(), sha256: None, build: None, error: Some(e) },
    }
}

fn read_small(path: &Path) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut s = String::new();
    file.take(CONFIG_CAP).read_to_string(&mut s).ok()?;
    Some(s)
}

fn is_summonr(command: &str) -> bool {
    Path::new(command).file_name().is_some_and(|n| n == "summonr")
}

/// Make `command` absolute: `~/` against home, bare names on PATH.
fn locate(command: &str, env: &Env) -> Option<PathBuf> {
    if let Some(rest) = command.strip_prefix("~/") {
        return env.home.as_ref().map(|h| h.join(rest));
    }
    let p = Path::new(command);
    if p.is_absolute() {
        return Some(p.to_path_buf());
    }
    if command.contains('/') {
        return None;
    }
    env.path.iter().map(|d| d.join(command)).find(|c| c.is_file())
}

fn site(kind: &'static str, source: &Path, detail: String, command: &str, env: &Env) -> Site {
    let path = locate(command, env);
    let (resolved, error) = match &path {
        None => (None, Some(format!("`{command}` is not an absolute path and is not on PATH"))),
        Some(p) => match std::fs::canonicalize(p) {
            Ok(r) => (Some(r), None),
            Err(e) => (None, Some(format!("{}: {e}", p.display()))),
        },
    };
    Site {
        kind,
        source: source.to_path_buf(),
        detail,
        command: command.to_string(),
        path,
        resolved,
        error,
        summonr_home: None,
        deleted: false,
    }
}

fn path_sites(env: &Env, out: &mut Vec<Site>) {
    let mut seen = BTreeSet::new();
    for dir in &env.path {
        let candidate = dir.join("summonr");
        if std::fs::symlink_metadata(&candidate).is_err() {
            continue;
        }
        let key = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        if !seen.insert(key) {
            continue;
        }
        out.push(site("path", dir, format!("PATH entry {}", dir.display()), &candidate.to_string_lossy(), env));
    }
}

/// The program of an `Exec*=` value: strip systemd's prefixes (`-@:+!`) and
/// take the first word, honouring simple double quotes.
fn exec_program(value: &str) -> Option<String> {
    let v = value.trim_start().trim_start_matches(['-', '@', ':', '+', '!']);
    let v = v.trim_start();
    if v.is_empty() {
        return None;
    }
    if let Some(rest) = v.strip_prefix('"') {
        return rest.split('"').next().map(str::to_string);
    }
    v.split_whitespace().next().map(str::to_string)
}

fn unit_environment_home(text: &str) -> Option<PathBuf> {
    let mut home = None;
    for line in text.lines() {
        let line = line.trim();
        let Some(value) = line.strip_prefix("Environment=") else { continue };
        for word in value.split_whitespace() {
            let word = word.trim_matches('"');
            if let Some(h) = word.strip_prefix("SUMMONR_HOME=") {
                home = Some(PathBuf::from(h));
            }
        }
    }
    home
}

pub(crate) const EXEC_KEYS: &[&str] = &[
    "ExecStart", "ExecStartPre", "ExecStartPost", "ExecStop", "ExecStopPost", "ExecReload", "ExecCondition",
];

fn unit_file_sites(kind: &'static str, file: &Path, env: &Env, out: &mut Vec<Site>) {
    let Some(text) = read_small(file) else { return };
    let home = unit_environment_home(&text);
    for line in text.lines() {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else { continue };
        if !EXEC_KEYS.contains(&key.trim()) {
            continue;
        }
        let Some(program) = exec_program(value) else { continue };
        if !is_summonr(&program) {
            continue;
        }
        let mut s = site(kind, file, line.to_string(), &program, env);
        s.summonr_home = home.clone();
        out.push(s);
    }
}

fn unit_sites(kind: &'static str, dirs: &[PathBuf], env: &Env, out: &mut Vec<Site>) {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        let mut names: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        names.sort();
        for p in names {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.ends_with(".service") && p.is_file() {
                unit_file_sites(kind, &p, env, out);
            } else if name.ends_with(".service.d") && p.is_dir() {
                let Ok(drop_ins) = std::fs::read_dir(&p) else { continue };
                let mut confs: Vec<PathBuf> = drop_ins.filter_map(|e| e.ok().map(|e| e.path())).collect();
                confs.sort();
                for c in confs.into_iter().filter(|c| c.extension().is_some_and(|x| x == "conf")) {
                    unit_file_sites(kind, &c, env, out);
                }
            }
        }
    }
}

/// MCP client configs, relative to the home directory.
pub(crate) const MCP_JSON_CONFIGS: &[(&str, &str)] = &[
    ("Claude Code", ".claude.json"),
    ("Claude Desktop", ".config/Claude/claude_desktop_config.json"),
    ("Gemini CLI", ".gemini/settings.json"),
    ("Antigravity", ".gemini/antigravity/mcp_config.json"),
    ("Antigravity", ".gemini/config/mcp_config.json"),
    ("Antigravity CLI", ".gemini/antigravity-cli/settings.json"),
    ("Cursor", ".cursor/mcp.json"),
];
pub(crate) const MCP_TOML_CONFIGS: &[(&str, &str)] = &[("Codex", ".codex/config.toml")];

fn json_mcp_servers(v: &Value, project: Option<&str>, out: &mut Vec<(String, String)>) {
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                match (k.as_str(), child) {
                    ("mcpServers", Value::Object(servers)) => {
                        for (name, server) in servers {
                            if let Some(cmd) = server.get("command").and_then(Value::as_str) {
                                let label = match project {
                                    Some(p) => format!("project {p} {name}"),
                                    None => name.clone(),
                                };
                                out.push((label, cmd.to_string()));
                            }
                        }
                    }
                    ("projects", Value::Object(projects)) => {
                        for (p, body) in projects {
                            json_mcp_servers(body, Some(p), out);
                        }
                    }
                    _ => json_mcp_servers(child, project, out),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|i| json_mcp_servers(i, project, out)),
        _ => {}
    }
}

/// `[mcp_servers.NAME]` tables with `command = "..."` (Codex). A small
/// reader for this one shape, not a TOML parser.
fn toml_mcp_servers(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut table: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            table = line
                .trim_start_matches('[')
                .trim_end_matches(']')
                .strip_prefix("mcp_servers.")
                .filter(|n| !n.contains('.'))
                .map(|n| n.trim_matches('"').to_string());
            continue;
        }
        let Some(name) = &table else { continue };
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim() != "command" {
            continue;
        }
        let v = v.trim();
        let cmd = v
            .strip_prefix('"')
            .and_then(|r| r.split('"').next())
            .or_else(|| v.strip_prefix('\'').and_then(|r| r.split('\'').next()));
        if let Some(cmd) = cmd {
            out.push((name.clone(), cmd.to_string()));
        }
    }
    out
}

fn mcp_sites(env: &Env, out: &mut Vec<Site>) {
    let Some(home) = &env.home else { return };
    for (client, rel) in MCP_JSON_CONFIGS {
        let file = home.join(rel);
        let Some(text) = read_small(&file) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        let mut servers = Vec::new();
        json_mcp_servers(&v, None, &mut servers);
        for (name, cmd) in servers.into_iter().filter(|(n, c)| is_summonr(c) || n.ends_with("summonr")) {
            out.push(site("mcp", &file, format!("{client}: {name}"), &cmd, env));
        }
    }
    for (client, rel) in MCP_TOML_CONFIGS {
        let file = home.join(rel);
        let Some(text) = read_small(&file) else { continue };
        for (name, cmd) in toml_mcp_servers(&text).into_iter().filter(|(n, c)| is_summonr(c) || n == "summonr") {
            out.push(site("mcp", &file, format!("{client}: {name}"), &cmd, env));
        }
    }
}

/// This user's running summonr processes (other users' are not readable
/// without privileges, and are skipped).
fn process_sites(env: &Env, out: &mut Vec<Site>) {
    let Some(proc_dir) = &env.proc_dir else { return };
    let Ok(entries) = std::fs::read_dir(proc_dir) else { return };
    let me = std::process::id().to_string();
    let mut pids: Vec<(u32, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()).map(|pid| (pid, e.path())))
        .collect();
    pids.sort();
    for (pid, dir) in pids {
        if pid.to_string() == me {
            continue;
        }
        let Ok(exe) = std::fs::read_link(dir.join("exe")) else { continue };
        let text = exe.to_string_lossy().into_owned();
        let (path, deleted) = match text.strip_suffix(" (deleted)") {
            Some(p) => (p.to_string(), true),
            None => (text.clone(), false),
        };
        if !is_summonr(&path) {
            continue;
        }
        let cmdline = std::fs::read(dir.join("cmdline"))
            .map(|b| b.split(|&c| c == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        let mut s = site("process", &dir, format!("pid {pid}: {cmdline}"), &path, env);
        if deleted {
            s.deleted = true;
            s.resolved = None;
            s.error = Some(format!("pid {pid} runs a binary that was replaced or deleted after it started"));
        }
        out.push(s);
    }
}

pub(crate) fn scan(env: &Env) -> Report {
    let mut sites = Vec::new();
    path_sites(env, &mut sites);
    unit_sites("user-unit", &env.user_unit_dirs, env, &mut sites);
    unit_sites("unit", &env.system_unit_dirs, env, &mut sites);
    mcp_sites(env, &mut sites);
    process_sites(env, &mut sites);

    let canonical_real = std::fs::canonicalize(&env.canonical).ok();
    let mut binaries: BTreeMap<PathBuf, Binary> = BTreeMap::new();
    for p in sites.iter().filter_map(|s| s.resolved.clone()).chain(canonical_real.clone()) {
        binaries.entry(p.clone()).or_insert_with(|| inspect(&p));
    }
    let running = env.running.as_ref().map(|p| inspect(p));

    let mut problems = Vec::new();
    let mut notes = Vec::new();
    let canonical_bin = canonical_real.as_ref().and_then(|p| binaries.get(p));
    match (&canonical_real, canonical_bin) {
        (None, _) => problems.push(format!("the canonical binary {} does not exist", env.canonical.display())),
        (Some(_), Some(b)) if b.sha256.is_none() => problems.push(format!(
            "cannot read the canonical binary: {}",
            b.error.as_deref().unwrap_or("unknown error")
        )),
        _ => {}
    }
    // Installed copies: what PATH, units and configs name, and the canonical
    // binary. A running process's binary counts only through those (a
    // process on a binary nothing else names is a note, not an install).
    let installed: BTreeSet<&PathBuf> = sites
        .iter()
        .filter(|s| s.kind != "process")
        .filter_map(|s| s.resolved.as_ref())
        .chain(canonical_real.as_ref())
        .collect();
    let hashes: BTreeSet<&str> = binaries
        .values()
        .filter(|b| installed.contains(&b.path))
        .filter_map(|b| b.sha256.as_deref())
        .collect();
    if hashes.len() > 1 {
        let list: Vec<String> = binaries
            .values()
            .filter(|b| b.sha256.is_some() && installed.contains(&b.path))
            .map(|b| format!("{} ({}, {})", b.path.display(), short(b.sha256.as_deref()), build_label(b)))
            .collect();
        problems.push(format!("{} different summonr binaries are installed: {}", hashes.len(), list.join("; ")));
    }
    let canonical_hash = canonical_bin.and_then(|b| b.sha256.as_deref());
    for s in &sites {
        let place = format!("{} ({})", s.source.display(), s.detail);
        if let Some(err) = &s.error {
            problems.push(format!("{place}: {err}"));
            continue;
        }
        let Some(r) = &s.resolved else { continue };
        if Some(r) == canonical_real.as_ref() {
            continue;
        }
        let b = binaries.get(r);
        let hash = b.and_then(|b| b.sha256.as_deref());
        match (hash, canonical_hash) {
            // A process on an identical copy changes nothing when relinked.
            (Some(h), Some(c)) if h == c && s.kind == "process" => {}
            (Some(h), Some(c)) if h == c => notes.push(format!(
                "{place} uses {}, a separate copy of the canonical binary; `summonr self-install` makes it a link",
                r.display()
            )),
            (Some(_), _) if s.kind == "process" => notes.push(format!(
                "{place} runs {} ({}), not the canonical {}; restart it after the upgrade",
                r.display(),
                b.map(build_label).unwrap_or_default(),
                env.canonical.display()
            )),
            (Some(_), _) => problems.push(format!(
                "{place} uses {} ({}), not the canonical {}",
                r.display(),
                b.map(build_label).unwrap_or_default(),
                env.canonical.display()
            )),
            (None, _) => problems.push(format!(
                "{place}: {}",
                b.and_then(|b| b.error.clone()).unwrap_or_else(|| "unreadable".into())
            )),
        }
    }
    if let (Some(run), Some(c)) = (&running, canonical_hash) {
        if run.sha256.as_deref().is_some_and(|h| h != c) {
            notes.push(format!(
                "this summonr ({}, {}) is not the canonical binary",
                run.path.display(),
                build_label(run)
            ));
        }
    }
    Report { canonical: env.canonical.clone(), canonical_real, sites, binaries, running, problems, notes }
}

fn short(h: Option<&str>) -> String {
    h.map(|h| h.chars().take(12).collect()).unwrap_or_else(|| "unreadable".into())
}

fn build_label(b: &Binary) -> String {
    match &b.build {
        Some(e) => e.label(),
        None if b.sha256.is_some() => "build not recorded (older than 0.6.0)".into(),
        None => "unreadable".into(),
    }
}

fn binary_json(b: &Binary) -> Value {
    json!({
        "path": b.path,
        "sha256": b.sha256,
        "build": b.build.as_ref().map(Embedded::label),
        "version": b.build.as_ref().map(|e| e.version.clone()),
        "sha": b.build.as_ref().map(|e| e.sha.clone()),
        "channel": b.build.as_ref().map(|e| e.channel.clone()),
        "error": b.error,
    })
}

pub(crate) fn report_json(r: &Report) -> Value {
    json!({
        "ok": r.problems.is_empty(),
        "canonical": r.canonical,
        "canonical_resolves_to": r.canonical_real,
        "running": r.running.as_ref().map(binary_json),
        "sites": r.sites.iter().map(|s| json!({
            "kind": s.kind,
            "source": s.source,
            "detail": s.detail,
            "command": s.command,
            "resolves_to": s.resolved,
            "summonr_home": s.summonr_home,
            "error": s.error,
        })).collect::<Vec<_>>(),
        "binaries": r.binaries.values().map(binary_json).collect::<Vec<_>>(),
        "problems": r.problems,
        "notes": r.notes,
    })
}

pub(crate) fn print_report(d: &Value) {
    let t = |v: &Value| sanitize_terminal_strict(v.as_str().unwrap_or("")).clone();
    println!("canonical  {}", t(&d["canonical"]));
    if let Some(run) = d["running"].as_object() {
        println!(
            "running    {} ({})",
            t(&run["path"]),
            run.get("build").and_then(Value::as_str).unwrap_or("build not recorded")
        );
    }
    println!();
    for b in d["binaries"].as_array().into_iter().flatten() {
        let hash: String = b["sha256"].as_str().unwrap_or("unreadable").chars().take(12).collect();
        println!("{}  {}  {}", t(&b["path"]), hash, b["build"].as_str().unwrap_or("build not recorded"));
        for s in d["sites"].as_array().into_iter().flatten().filter(|s| s["resolves_to"] == b["path"]) {
            println!("    {:<9} {}", t(&s["kind"]), t(&s["detail"]));
        }
    }
    for p in d["problems"].as_array().into_iter().flatten() {
        println!("✗ {}", t(p));
    }
    for n in d["notes"].as_array().into_iter().flatten() {
        println!("· {}", t(n));
    }
    if d["ok"] == true {
        println!("✓ every summonr found resolves to one binary");
    }
}

pub(crate) fn doctor_command(op: &Op, _paths: &Paths) -> i32 {
    let env = match Env::from_process(op.bin_dir.as_deref()) {
        Ok(env) => env,
        Err(e) => return crate::finish(Err(e), op.json, |_| {}),
    };
    let report = scan(&env);
    let data = report_json(&report);
    let drifted = !report.problems.is_empty();
    if op.json {
        let out = crate::finish(Ok(data), true, |_| {});
        return if drifted && out == 0 { 12 } else { out };
    }
    print_report(&data);
    if drifted { 12 } else { 0 }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    pub(crate) struct Fixture {
        pub root: PathBuf,
    }

    impl Fixture {
        pub(crate) fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("summonr-doctor-{tag}-{}", crate::util::new_id("t")));
            std::fs::create_dir_all(&root).unwrap();
            Fixture { root }
        }
        pub(crate) fn dir(&self, rel: &str) -> PathBuf {
            let d = self.root.join(rel);
            std::fs::create_dir_all(&d).unwrap();
            d
        }
        pub(crate) fn file(&self, rel: &str, body: &[u8]) -> PathBuf {
            let p = self.root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        }
        pub(crate) fn env(&self) -> Env {
            Env {
                home: Some(self.dir("home")),
                path: vec![self.dir("home/.local/bin"), self.dir("home/.cargo/bin"), self.dir("usr-local-bin")],
                user_unit_dirs: vec![self.dir("home/.config/systemd/user")],
                system_unit_dirs: vec![self.dir("etc-systemd-system")],
                canonical: self.root.join("usr-local-bin/summonr"),
                running: None,
                proc_dir: None,
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn fake_binary(version: &str, sha: char) -> Vec<u8> {
        let mut b = b"ELF-ish bytes ".to_vec();
        b.extend_from_slice(b"\0summonr-build-info:");
        b.extend_from_slice(format!("{version};{};release;0;", sha.to_string().repeat(40)).as_bytes());
        b.push(0);
        b
    }

    #[test]
    fn one_binary_linked_everywhere_is_clean() {
        let fx = Fixture::new("clean");
        let env = fx.env();
        fx.file("usr-local-bin/summonr", &fake_binary("0.6.0", 'a'));
        std::os::unix::fs::symlink(&env.canonical, fx.root.join("home/.local/bin/summonr")).unwrap();
        std::os::unix::fs::symlink(&env.canonical, fx.root.join("home/.cargo/bin/summonr")).unwrap();
        fx.file(
            "etc-systemd-system/summonr-peer-core.service",
            format!("[Service]\nEnvironment=SUMMONR_HOME=/srv/w\nExecStart={} core\nExecStop={} core stop\n", env.canonical.display(), env.canonical.display()).as_bytes(),
        );
        fx.file(
            "home/.claude.json",
            format!(r#"{{"mcpServers":{{"summonr":{{"command":"{}","args":["mcp"]}}}}}}"#, fx.root.join("home/.cargo/bin/summonr").display()).as_bytes(),
        );
        fx.file("home/.codex/config.toml", b"[mcp_servers.summonr]\ncommand = \"summonr\"\nargs = [\"mcp\"]\n");
        let r = scan(&env);
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert!(r.notes.is_empty(), "{:?}", r.notes);
        let kinds: Vec<&str> = r.sites.iter().map(|s| s.kind).collect();
        assert_eq!(kinds.iter().filter(|k| **k == "path").count(), 3, "{kinds:?}");
        assert_eq!(kinds.iter().filter(|k| **k == "unit").count(), 2, "{kinds:?}");
        assert_eq!(kinds.iter().filter(|k| **k == "mcp").count(), 2, "{kinds:?}");
        let unit = r.sites.iter().find(|s| s.kind == "unit").unwrap();
        assert_eq!(unit.summonr_home.as_deref(), Some(Path::new("/srv/w")));
        assert_eq!(r.binaries.len(), 1);
        assert_eq!(r.canonical_binary().unwrap().build.as_ref().unwrap().version, "0.6.0");
    }

    #[test]
    fn a_drifted_copy_is_flagged_by_hash_and_build() {
        let fx = Fixture::new("drift");
        let env = fx.env();
        fx.file("usr-local-bin/summonr", &fake_binary("0.6.0", 'a'));
        // Same crate version, different build: the Dec 9 case.
        let stale = fx.file("home/.cargo/bin/summonr", &fake_binary("0.6.0", 'b'));
        // A copy with identical bytes is only a note.
        fx.file("home/.local/bin/summonr", &fake_binary("0.6.0", 'a'));
        fx.file(
            "home/.gemini/config/mcp_config.json",
            format!(r#"{{"mcpServers":{{"summonr":{{"command":"{}"}}}}}}"#, stale.display()).as_bytes(),
        );
        fx.file(
            "home/.claude.json",
            format!(r#"{{"projects":{{"/w":{{"mcpServers":{{"s":{{"command":"{}"}}}}}}}}}}"#, stale.display()).as_bytes(),
        );
        let r = scan(&env);
        let all = r.problems.join("\n");
        assert!(all.contains("2 different summonr binaries"), "{all}");
        assert!(all.contains(&format!("0.6.0+{}", "b".repeat(12))), "names the drifted build: {all}");
        assert!(all.contains(".gemini/config/mcp_config.json"), "{all}");
        assert!(all.contains(".claude.json (Claude Code: project /w s)"), "{all}");
        assert!(r.notes.iter().any(|n| n.contains("home/.local/bin/summonr") && n.contains("separate copy")), "{:?}", r.notes);
        let json = report_json(&r);
        assert_eq!(json["ok"], false);
        assert_eq!(json["binaries"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn units_pointing_elsewhere_and_missing_files_are_flagged() {
        let fx = Fixture::new("units");
        let env = fx.env();
        fx.file("usr-local-bin/summonr", &fake_binary("0.6.0", 'a'));
        let old = fx.file("opt/summonr", b"no marker at all");
        fx.file(
            "home/.config/systemd/user/summonr-core.service",
            format!("[Service]\nExecStart=-{} core\n", old.display()).as_bytes(),
        );
        fx.file(
            "etc-systemd-system/x.service.d/override.conf",
            b"[Service]\nExecStart=\nExecStart=/nonexistent/summonr core\n",
        );
        let r = scan(&env);
        let all = r.problems.join("\n");
        assert!(all.contains("summonr-core.service") && all.contains("build not recorded"), "{all}");
        assert!(all.contains("override.conf") && all.contains("/nonexistent/summonr"), "{all}");
        assert_eq!(r.sites.iter().filter(|s| s.kind == "user-unit").count(), 1);
    }

    #[test]
    fn a_missing_canonical_binary_is_a_problem() {
        let fx = Fixture::new("nocanon");
        let env = fx.env();
        let r = scan(&env);
        assert!(r.problems.iter().any(|p| p.contains("does not exist")), "{:?}", r.problems);
    }

    #[test]
    fn exec_lines_and_codex_tables_parse() {
        assert_eq!(exec_program("-/usr/bin/summonr core").as_deref(), Some("/usr/bin/summonr"));
        assert_eq!(exec_program("@\"/opt/x y/summonr\" core").as_deref(), Some("/opt/x y/summonr"));
        assert_eq!(exec_program("  "), None);
        let t = toml_mcp_servers("[mcp_servers.summonr]\ncommand = \"/a/summonr\"\n[mcp_servers.summonr.env]\ncommand = \"x\"\n[other]\ncommand = \"/b/summonr\"\n");
        assert_eq!(t, vec![("summonr".to_string(), "/a/summonr".to_string())]);
        assert!(canonical_path(Some("relative/bin")).is_err());
        assert!(canonical_path(Some("/usr/../bin")).is_err());
        assert_eq!(canonical_path(None).unwrap(), PathBuf::from("/usr/local/bin/summonr"));
    }
}
