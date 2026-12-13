//! `summonr launch check` / `summonr possess check`: read-only possession setup doctor.
use crate::cli::possess::{build_sudo_env_argv, current_username, sudo_rule_hint};
use crate::grammar::Op;
use crate::rpc::Client;
use crate::util::{Config, Paths};
use serde_json::{json, Value};
use std::ffi::{CStr, CString};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckStatus {
    Ok,
    Warn,
    Fail,
    Skip,
}

impl CheckStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Skip => "skip",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "FAIL",
            Self::Skip => "skip",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckResult {
    pub id: String,
    pub user: Option<String>,
    pub status: CheckStatus,
    pub detail: String,
    pub fix: Option<String>,
}

impl CheckResult {
    fn ok(id: &str, user: Option<&str>, detail: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            user: user.map(String::from),
            status: CheckStatus::Ok,
            detail: detail.into(),
            fix: None,
        }
    }

    fn warn(id: &str, user: Option<&str>, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            user: user.map(String::from),
            status: CheckStatus::Warn,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }

    fn fail(id: &str, user: Option<&str>, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            user: user.map(String::from),
            status: CheckStatus::Fail,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }

    fn skip(id: &str, user: Option<&str>, reason: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            user: user.map(String::from),
            status: CheckStatus::Skip,
            detail: reason.into(),
            fix: None,
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(self.id));
        if let Some(ref u) = self.user {
            obj.insert("user".into(), json!(u));
        }
        obj.insert("status".into(), json!(self.status.as_str()));
        obj.insert("detail".into(), json!(self.detail));
        if let Some(ref f) = self.fix {
            obj.insert("fix".into(), json!(f));
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupInfo {
    pub gid: u32,
    pub members: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UserInfo {
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathStat {
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
    pub is_dir: bool,
    pub is_socket: bool,
    pub is_symlink: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CmdOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Read-only seam for all OS, filesystem, sudo, and core RPC probes.
pub(crate) trait CheckProbe {
    fn load_config(&self, paths: &Paths) -> Result<Config, String>;
    fn owner_name(&self) -> String;
    fn owner_uid(&self) -> u32;
    fn session_gids(&self) -> Vec<u32>;
    fn lookup_group(&self, name: &str) -> Option<GroupInfo>;
    fn lookup_user(&self, name: &str) -> Option<UserInfo>;
    fn stat_path(&self, path: &Path) -> Option<PathStat>;
    fn find_tmpfiles_entry(&self, dir: &Path, owner: &str, group: &str) -> Option<String>;
    fn core_familiars(&self, paths: &Paths) -> Result<Vec<(String, bool)>, String>;
    fn run_cmd(&self, argv: &[String]) -> CmdOutput;
    fn possession_path(&self) -> String;
    fn owner_version(&self) -> String;
}

fn config_yaml_fix(paths: &Paths, owner: &str, familiar: Option<&str>) -> String {
    let fam = familiar.unwrap_or("builder");
    let cfg_path = paths.config.join("config.yaml");
    format!(
        "Add to {} (owner: {owner}):\n  agents:\n    group: summonr-agents\n    dir: /run/summonr-agents\n    users:\n      summonr-agent: {{familiar: {fam}}}",
        cfg_path.display()
    )
}

fn parse_version_str(stdout: &str) -> Option<String> {
    let line = stdout.lines().next()?.trim();
    if line.is_empty() {
        return None;
    }
    Some(line.strip_prefix("summonr ").unwrap_or(line).trim().to_string())
}

struct CheckedConfig {
    group_name: String,
    sock_dir: PathBuf,
    targets: Vec<(String, String)>,
}

struct MachineState {
    owner: String,
    group_name: String,
    group_info: Option<GroupInfo>,
    familiars_res: Result<Vec<(String, bool)>, String>,
    poss_path: String,
    owner_ver: String,
}

fn check_config(
    paths: &Paths,
    owner: &str,
    filter_familiar: Option<&str>,
    probe: &dyn CheckProbe,
    results: &mut Vec<CheckResult>,
) -> Option<CheckedConfig> {
    let fail_with = |detail: String, fix: String, results: &mut Vec<CheckResult>| -> Option<CheckedConfig> {
        results.push(CheckResult::fail(
            "config",
            None,
            detail,
            fix,
        ));
        for id in ["group", "owner_in_group", "socket_dir", "tmpfiles", "core"] {
            results.push(CheckResult::skip(id, None, "depends on: config"));
        }
        None
    };
    let fail = |detail: String, results: &mut Vec<CheckResult>| -> Option<CheckedConfig> {
        fail_with(detail, config_yaml_fix(paths, owner, filter_familiar), results)
    };

    let cfg = match probe.load_config(paths) {
        Ok(c) => c,
        Err(e) => {
            let cfg_path = paths.config.join("config.yaml");
            return fail_with(
                format!("config.yaml failed to parse: {e}"),
                format!("fix config.yaml ({})", cfg_path.display()),
                results,
            );
        }
    };
    let Some(agents) = cfg.agents.as_ref() else {
        return fail("no `agents:` section in config.yaml".into(), results);
    };
    if agents.group.trim().is_empty() {
        return fail("`agents.group` is empty in config.yaml".into(), results);
    }

    let targets: Vec<(String, String)> = agents
        .users
        .iter()
        .filter(|(_, b)| filter_familiar.is_none_or(|name| b.familiar == name))
        .map(|(u, b)| (u.clone(), b.familiar.clone()))
        .collect();
    if targets.is_empty() {
        let detail = match filter_familiar {
            Some(name) => format!("familiar `{name}` is not mapped under `agents.users` in config.yaml"),
            None => "`agents.users` has no mapped OS users in config.yaml".into(),
        };
        return fail(detail, results);
    }

    let group_name = agents.group.clone();
    let sock_dir = paths.agent_socket_dir(agents);
    let config_detail = match filter_familiar {
        Some(name) => format!("agents: configured (group `{group_name}`, `{}` -> `{name}`)", targets[0].0),
        None => format!("agents: configured (group `{group_name}`, {})", super::output::count(targets.len() as u64, "user", "users")),
    };
    results.push(CheckResult::ok("config", None, config_detail));
    Some(CheckedConfig { group_name, sock_dir, targets })
}

fn check_machine(
    paths: &Paths,
    owner: String,
    cfg: &CheckedConfig,
    probe: &dyn CheckProbe,
    results: &mut Vec<CheckResult>,
) -> MachineState {
    let owner_uid = probe.owner_uid();
    let group_name = cfg.group_name.as_str();
    let sock_dir = &cfg.sock_dir;

    // group
    let group_info = probe.lookup_group(group_name);
    if let Some(ref g) = group_info {
        results.push(CheckResult::ok("group", None, format!("group `{group_name}` exists (gid {})", g.gid)));
    } else {
        results.push(CheckResult::fail("group", None, format!("group `{group_name}` does not exist"), format!("sudo groupadd {group_name}")));
    }

    // owner_in_group
    if let Some(ref g) = group_info {
        if probe.session_gids().contains(&g.gid) {
            results.push(CheckResult::ok("owner_in_group", None, format!("`{owner}` is in `{group_name}` in this session")));
        } else {
            let owner_primary_gid = probe.lookup_user(&owner).map(|u| u.gid);
            let in_etc_group = owner_primary_gid == Some(g.gid) || g.members.iter().any(|m| m == &owner);
            if in_etc_group {
                results.push(CheckResult::fail(
                    "owner_in_group",
                    None,
                    format!("`{owner}` is in `{group_name}` in /etc/group, but not in this session"),
                    format!("log out and back in (or `newgrp {group_name}`)"),
                ));
            } else {
                results.push(CheckResult::fail(
                    "owner_in_group",
                    None,
                    format!("`{owner}` is not a member of `{group_name}`"),
                    format!("sudo usermod -aG {group_name} {owner}"),
                ));
            }
        }
    } else {
        results.push(CheckResult::skip("owner_in_group", None, "depends on: group"));
    }

    // socket_dir
    let dir_fix = format!("sudo install -d -m 0750 -o {owner} -g {group_name} {}", sock_dir.display());
    match probe.stat_path(sock_dir) {
        None => results.push(CheckResult::fail("socket_dir", None, format!("{} does not exist", sock_dir.display()), dir_fix)),
        Some(st) => {
            let mut problems = Vec::new();
            if st.is_symlink {
                problems.push("is a symlink (symlinks are forbidden)".to_string());
            } else if !st.is_dir {
                problems.push("not a directory".to_string());
            }
            if st.uid != owner_uid {
                problems.push(format!("owner uid is {} (expected {owner_uid})", st.uid));
            }
            match group_info.as_ref() {
                Some(g) if st.gid != g.gid => problems.push(format!("group gid is {} (expected {})", st.gid, g.gid)),
                None => problems.push(format!("group `{group_name}` does not exist")),
                _ => {}
            }
            if !st.is_symlink && (st.mode & 0o777) != 0o750 {
                problems.push(format!("mode is {:04o} (expected 0750)", st.mode & 0o777));
            }
            if problems.is_empty() {
                results.push(CheckResult::ok("socket_dir", None, format!("{} ({owner}:{group_name}, 0750)", sock_dir.display())));
            } else {
                results.push(CheckResult::fail("socket_dir", None, format!("{}: {}", sock_dir.display(), problems.join("; ")), dir_fix));
            }
        }
    }

    // tmpfiles (warning only, never a fail)
    if sock_dir.starts_with("/run") {
        if let Some(conf) = probe.find_tmpfiles_entry(sock_dir, &owner, group_name) {
            results.push(CheckResult::ok("tmpfiles", None, format!("{} listed in {conf}", sock_dir.display())));
        } else {
            results.push(CheckResult::warn(
                "tmpfiles",
                None,
                format!("{} is under /run and not in /etc/tmpfiles.d/*.conf (will be cleared on reboot)", sock_dir.display()),
                format!("echo \"d {} 0750 {owner} {group_name} -\" | sudo tee /etc/tmpfiles.d/summonr-agents.conf", sock_dir.display()),
            ));
        }
    } else {
        results.push(CheckResult::ok("tmpfiles", None, format!("{} is not under /run", sock_dir.display())));
    }

    // core
    let familiars_res = probe.core_familiars(paths);
    let agent_sock = sock_dir.join("agent.sock");
    match (&familiars_res, probe.stat_path(&agent_sock)) {
        (Err(e), _) => results.push(CheckResult::fail("core", None, format!("core is not running ({e})"), "summonr core restart")),
        (Ok(_), None) => results.push(CheckResult::fail("core", None, format!("core is running, but {} does not exist", agent_sock.display()), "summonr core restart")),
        (Ok(_), Some(st)) => {
            let mut problems = Vec::new();
            if st.is_symlink {
                problems.push("is a symlink (symlinks are forbidden)".to_string());
            } else if !st.is_socket {
                problems.push("not a Unix socket".to_string());
            }
            match group_info.as_ref() {
                Some(g) if st.gid != g.gid => problems.push(format!("group gid is {} (expected {})", st.gid, g.gid)),
                None => problems.push(format!("group `{group_name}` does not exist")),
                _ => {}
            }
            if (st.mode & 0o777) != 0o660 {
                problems.push(format!("mode is {:04o} (expected 0660)", st.mode & 0o777));
            }
            if problems.is_empty() {
                results.push(CheckResult::ok("core", None, format!("core running; {} (group {group_name}, 0660)", agent_sock.display())));
            } else {
                results.push(CheckResult::fail("core", None, format!("{}: {}", agent_sock.display(), problems.join("; ")), "summonr core restart"));
            }
        }
    }

    MachineState {
        owner,
        group_name: cfg.group_name.clone(),
        group_info,
        familiars_res,
        poss_path: probe.possession_path(),
        owner_ver: probe.owner_version(),
    }
}

fn check_user(
    paths: &Paths,
    machine: &MachineState,
    user: &str,
    familiar: &str,
    probe: &dyn CheckProbe,
    results: &mut Vec<CheckResult>,
) {
    let group_name = machine.group_name.as_str();

    // user
    let user_info = probe.lookup_user(user);
    if let Some(ref u) = user_info {
        results.push(CheckResult::ok("user", Some(user), format!("user `{user}` exists (uid {})", u.uid)));
    } else {
        results.push(CheckResult::fail(
            "user",
            Some(user),
            format!("OS user `{user}` does not exist"),
            format!("sudo useradd -m -s /bin/bash -G {group_name} {user}"),
        ));
    }

    // user_in_group
    match (&user_info, &machine.group_info) {
        (None, _) => results.push(CheckResult::skip("user_in_group", Some(user), "depends on: user")),
        (Some(_), None) => results.push(CheckResult::skip("user_in_group", Some(user), "depends on: group")),
        (Some(u), Some(g)) => {
            if u.gid == g.gid || g.members.iter().any(|m| m == user) {
                results.push(CheckResult::ok("user_in_group", Some(user), format!("`{user}` is in `{group_name}`")));
            } else {
                results.push(CheckResult::fail(
                    "user_in_group",
                    Some(user),
                    format!("`{user}` is not a member of `{group_name}`"),
                    format!("sudo usermod -aG {group_name} {user}"),
                ));
            }
        }
    }

    // familiar
    match &machine.familiars_res {
        Err(_) => results.push(CheckResult::skip("familiar", Some(user), "depends on: core")),
        Ok(fams) => match fams.iter().find(|(name, _)| name == familiar) {
            Some((_, false)) => results.push(CheckResult::ok("familiar", Some(user), format!("familiar `{familiar}` exists and is active"))),
            Some((_, true)) => results.push(CheckResult::fail(
                "familiar",
                Some(user),
                format!("familiar `{familiar}` is revoked"),
                format!("summonr familiar new <new-name> and update agents.users.{user}.familiar in config.yaml"),
            )),
            None => results.push(CheckResult::fail("familiar", Some(user), format!("familiar `{familiar}` does not exist"), format!("summonr familiar new {familiar}"))),
        },
    }

    // sudo (prerequisite for binary and boundary)
    if user_info.is_none() {
        for id in ["sudo", "binary", "boundary"] {
            results.push(CheckResult::skip(id, Some(user), "depends on: user"));
        }
        return;
    }

    let sudo_out = probe.run_cmd(&build_sudo_env_argv(user, &["true"]));
    if sudo_out.success {
        results.push(CheckResult::ok("sudo", Some(user), format!("sudo -n -u {user} -- /usr/bin/env true succeeded")));
    } else {
        let reason = if sudo_out.stderr.trim().is_empty() {
            "sudo -n refused".to_string()
        } else {
            sudo_out.stderr.trim().to_string()
        };
        let fix = format!(
            "{}\n  add with `sudo visudo -f /etc/sudoers.d/summonr-possess`",
            sudo_rule_hint(&machine.owner, user, "")
        );
        results.push(CheckResult::fail("sudo", Some(user), reason, fix));
        for id in ["binary", "boundary"] {
            results.push(CheckResult::skip(id, Some(user), "depends on: sudo"));
        }
        return;
    }

    // binary
    let path_kv = format!("PATH={}", machine.poss_path);
    let bin_out = probe.run_cmd(&build_sudo_env_argv(user, &["-i", &path_kv, "summonr", "--version"]));
    let install_fix = "sudo install -m 0755 \"$(command -v summonr)\" /usr/local/bin/summonr";
    if !bin_out.success {
        let err = bin_out.stderr.trim();
        let detail = if err.is_empty() {
            format!("`summonr` not found on `{user}`'s possession PATH")
        } else {
            format!("`summonr --version` failed for `{user}`: {err}")
        };
        results.push(CheckResult::fail("binary", Some(user), detail, install_fix));
    } else {
        match parse_version_str(&bin_out.stdout) {
            Some(ref seen) if seen == &machine.owner_ver => {
                results.push(CheckResult::ok("binary", Some(user), format!("summonr {} on possession PATH", machine.owner_ver)));
            }
            Some(seen) => {
                results.push(CheckResult::fail("binary", Some(user), format!("version mismatch: `{user}` runs {seen}, owner runs {}", machine.owner_ver), install_fix));
            }
            None => {
                results.push(CheckResult::fail("binary", Some(user), format!("unexpected `summonr --version` output for `{user}`"), install_fix));
            }
        }
    }

    // boundary (security-critical; NEVER downgraded to a warning)
    let mut exposed: Vec<String> = Vec::new();
    let mut chmod_dirs: Vec<String> = Vec::new();

    let state_str = paths.state.to_string_lossy().into_owned();
    let config_str = paths.config.to_string_lossy().into_owned();
    let key_str = paths.config.join("core.key").to_string_lossy().into_owned();
    let sock_str = paths.socket().to_string_lossy().into_owned();
    let rt_str = paths.runtime.to_string_lossy().into_owned();

    let boundary_probes: [(&str, &str, String, Vec<String>); 4] = [
        (
            "-r",
            &state_str,
            format!("state dir ({state_str}) is readable"),
            vec![format!("chmod 0700 {state_str}")],
        ),
        (
            "-r",
            &config_str,
            format!("config dir ({config_str}) is readable"),
            vec![format!("chmod 0700 {config_str}")],
        ),
        (
            "-r",
            &key_str,
            format!("core.key ({key_str}) is readable"),
            vec![format!("chmod 0700 {config_str}"), format!("chmod 0600 {key_str}")],
        ),
        (
            "-w",
            &sock_str,
            format!("core.sock ({sock_str}) is connectable"),
            vec![format!("chmod 0700 {rt_str}")],
        ),
    ];
    for (flag, path_str, breach, fixes) in boundary_probes {
        if probe.run_cmd(&build_sudo_env_argv(user, &["test", flag, path_str])).success {
            exposed.push(breach);
            for fix in fixes {
                if !chmod_dirs.contains(&fix) {
                    chmod_dirs.push(fix);
                }
            }
        }
    }

    if exposed.is_empty() {
        results.push(CheckResult::ok(
            "boundary",
            Some(user),
            "cannot read state dir, config dir, core.key, or connect to core.sock",
        ));
    } else {
        results.push(CheckResult::fail(
            "boundary",
            Some(user),
            format!("BOUNDARY BREACH: `{user}` can access: {}", exposed.join("; ")),
            chmod_dirs.join(" && "),
        ));
    }
}

pub(crate) fn run_checks(
    paths: &Paths,
    filter_familiar: Option<&str>,
    probe: &dyn CheckProbe,
) -> Vec<CheckResult> {
    let mut results = Vec::new();
    let owner = probe.owner_name();
    let Some(cfg) = check_config(paths, &owner, filter_familiar, probe, &mut results) else {
        return results;
    };
    let machine = check_machine(paths, owner, &cfg, probe, &mut results);
    for (user, familiar) in &cfg.targets {
        check_user(paths, &machine, user, familiar, probe, &mut results);
    }
    results
}

pub(crate) fn format_human(results: &[CheckResult]) -> String {
    let mut out = Vec::new();
    out.push(format!(
        "{:<16} {:<18} {:<6} {}",
        "CHECK", "USER", "STATUS", "DETAIL"
    ));
    for r in results {
        let user = r.user.as_deref().unwrap_or("-");
        out.push(format!(
            "{:<16} {:<18} {:<6} {}",
            r.id,
            user,
            r.status.label(),
            r.detail
        ));
    }

    let fails: Vec<&CheckResult> = results
        .iter()
        .filter(|r| r.status == CheckStatus::Fail)
        .collect();
    let warns: Vec<&CheckResult> = results
        .iter()
        .filter(|r| r.status == CheckStatus::Warn)
        .collect();

    out.push(String::new());
    if fails.is_empty() && warns.is_empty() {
        out.push("All checks passed.".to_string());
    } else if fails.is_empty() {
        out.push(format!(
            "All checks passed ({} {}).",
            warns.len(),
            if warns.len() == 1 { "warning" } else { "warnings" }
        ));
    } else {
        out.push(format!(
            "{} {}. Fix them in order:",
            fails.len(),
            if fails.len() == 1 { "problem" } else { "problems" }
        ));
        for (i, r) in fails.iter().enumerate() {
            if let Some(ref fix) = r.fix {
                let first_prefix = format!("{}. ", i + 1);
                let cont_indent = " ".repeat(first_prefix.len());
                for (li, line) in fix.lines().enumerate() {
                    if li == 0 {
                        out.push(format!("{first_prefix}{line}"));
                    } else {
                        out.push(format!("{cont_indent}{line}"));
                    }
                }
            }
        }
    }

    if !warns.is_empty() {
        out.push(String::new());
        out.push("Warnings:".to_string());
        for (i, r) in warns.iter().enumerate() {
            if let Some(ref fix) = r.fix {
                out.push(format!("{}. {fix}", i + 1));
            }
        }
    }

    out.join("\n")
}

pub(crate) fn results_to_json(results: &[CheckResult]) -> Value {
    let failed = results.iter().filter(|r| r.status == CheckStatus::Fail).count();
    let warnings = results.iter().filter(|r| r.status == CheckStatus::Warn).count();
    let checks: Vec<Value> = results.iter().map(CheckResult::to_json).collect();
    json!({
        "ok": failed == 0,
        "failed": failed,
        "warnings": warnings,
        "checks": checks,
    })
}

const MAX_GROUP_BUF: usize = 4 * 1024 * 1024;
const MAX_TMPFILES_CONF_BYTES: u64 = 256 * 1024;

fn lookup_group_with_initial_buf(name: &str, initial_buf: usize) -> Option<GroupInfo> {
    let cname = CString::new(name).ok()?;
    let mut buf_len = initial_buf.max(1);
    loop {
        let mut buf = vec![0u8; buf_len];
        let mut grp = std::mem::MaybeUninit::<libc::group>::uninit();
        let mut res: *mut libc::group = std::ptr::null_mut();
        // SAFETY: `getgrnam_r` writes into our owned `grp` and `buf`.
        let rc = unsafe {
            libc::getgrnam_r(
                cname.as_ptr(),
                grp.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut res,
            )
        };
        if rc == libc::ERANGE {
            if buf_len >= MAX_GROUP_BUF {
                return None;
            }
            buf_len = (buf_len.saturating_mul(2)).min(MAX_GROUP_BUF);
            continue;
        }
        if rc != 0 || res.is_null() {
            return None;
        }
        // SAFETY: `res` is valid and `gr_mem` is a NULL-terminated array of C strings.
        let (gid, members) = unsafe {
            let g = &*res;
            let mut members = Vec::new();
            let mut ptr = g.gr_mem;
            if !ptr.is_null() {
                while !(*ptr).is_null() {
                    let s = CStr::from_ptr(*ptr).to_string_lossy().into_owned();
                    members.push(s);
                    ptr = ptr.add(1);
                }
            }
            (g.gr_gid, members)
        };
        return Some(GroupInfo { gid, members });
    }
}

fn tmpfiles_line_matches(line: &str, needle: &str, owner: &str, group: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let cols: Vec<&str> = trimmed.split_whitespace().collect();
    if cols.len() < 5 {
        return false;
    }
    // Only directory-creation directives (`d`, `D`, `d!`, `D!`) satisfy the
    // requirement; delete/cleanup rules (`r`, `R`, `x`, `L`, etc.) must not.
    if !matches!(cols[0], "d" | "D" | "d!" | "D!") {
        return false;
    }
    fn norm(p: &str) -> &str {
        if p == "/" {
            "/"
        } else {
            p.trim_end_matches('/')
        }
    }
    if norm(cols[1]) != norm(needle) {
        return false;
    }
    let mode_raw = cols[2].trim_start_matches(['~', ':']);
    let Ok(mode) = u32::from_str_radix(mode_raw, 8) else {
        return false;
    };
    if (mode & 0o7777) != 0o750 {
        return false;
    }
    cols[3] == owner && cols[4] == group
}

fn find_tmpfiles_entry_in(
    conf_dir: &Path,
    target_dir: &Path,
    owner: &str,
    group: &str,
) -> Option<String> {
    let needle = target_dir.to_string_lossy();
    let entries = std::fs::read_dir(conf_dir).ok()?;
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("conf"))
        .collect();
    paths.sort();
    for p in paths {
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_TMPFILES_CONF_BYTES
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        if text
            .lines()
            .any(|line| tmpfiles_line_matches(line, needle.as_ref(), owner, group))
        {
            return Some(p.display().to_string());
        }
    }
    None
}

struct RealProbe;

impl CheckProbe for RealProbe {
    fn load_config(&self, paths: &Paths) -> Result<Config, String> {
        crate::util::load_config(paths)
    }

    fn owner_name(&self) -> String {
        current_username()
    }

    fn owner_uid(&self) -> u32 {
        // SAFETY: `geteuid` is always safe.
        unsafe { libc::geteuid() }
    }

    fn session_gids(&self) -> Vec<u32> {
        let mut gids = Vec::new();
        // SAFETY: `getegid` is always safe.
        gids.push(unsafe { libc::getegid() });
        // SAFETY: `getgroups(0, null)` queries the number of supplementary groups.
        let n = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        if n > 0 {
            let mut buf = vec![0 as libc::gid_t; n as usize];
            // SAFETY: `buf` has capacity `n`.
            let got = unsafe { libc::getgroups(n, buf.as_mut_ptr()) };
            if got > 0 {
                gids.extend_from_slice(&buf[..got as usize]);
            }
        }
        gids
    }

    fn lookup_group(&self, name: &str) -> Option<GroupInfo> {
        lookup_group_with_initial_buf(name, 8192)
    }

    fn lookup_user(&self, name: &str) -> Option<UserInfo> {
        crate::util::lookup_passwd(name)
            .ok()
            .flatten()
            .map(|e| UserInfo {
                uid: e.uid,
                gid: e.gid,
            })
    }

    fn stat_path(&self, path: &Path) -> Option<PathStat> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        let ft = meta.file_type();
        Some(PathStat {
            uid: meta.uid(),
            gid: meta.gid(),
            mode: meta.mode() & 0o777,
            is_dir: ft.is_dir(),
            is_socket: ft.is_socket(),
            is_symlink: ft.is_symlink(),
        })
    }

    fn find_tmpfiles_entry(&self, dir: &Path, owner: &str, group: &str) -> Option<String> {
        find_tmpfiles_entry_in(Path::new("/etc/tmpfiles.d"), dir, owner, group)
    }

    fn core_familiars(&self, paths: &Paths) -> Result<Vec<(String, bool)>, String> {
        let mut client = Client::connect_existing(paths).map_err(|e| e.message)?;
        let list = client
            .call("familiar_list", json!({}))
            .map_err(|e| e.message)?;
        let rows = list
            .as_array()
            .ok_or_else(|| "unexpected familiar_list response".to_string())?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                let name = r["name"].as_str()?.to_string();
                let revoked = !r["revoked"].is_null();
                Some((name, revoked))
            })
            .collect())
    }

    fn run_cmd(&self, argv: &[String]) -> CmdOutput {
        let Some((prog, rest)) = argv.split_first() else {
            return CmdOutput {
                success: false,
                stdout: String::new(),
                stderr: "empty argv".into(),
            };
        };
        match Command::new(prog)
            .args(rest)
            .stdin(Stdio::null())
            .output()
        {
            Ok(out) => CmdOutput {
                success: out.status.success(),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            },
            Err(e) => CmdOutput {
                success: false,
                stdout: String::new(),
                stderr: format!("cannot spawn `{prog}`: {e}"),
            },
        }
    }

    fn possession_path(&self) -> String {
        std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into())
    }

    fn owner_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }
}

pub(crate) fn command(op: &Op, paths: &Paths) -> i32 {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = paths;
        return crate::finish(
            Err(crate::rpc::RpcErr::new(
                "not_supported",
                11,
                "possession (`summonr launch check` / `summonr possess check`) requires Linux SO_PEERCRED and is not supported on this OS",
            )),
            op.json,
            |_| {},
        );
    }
    #[cfg(target_os = "linux")]
    {
        let filter = op.positionals.get(1).map(String::as_str);
        let results = run_checks(paths, filter, &RealProbe);
        let data = results_to_json(&results);
        super::output::finish_with_exit(
            Ok(data),
            op.json,
            |d| if d["ok"] == true { 0 } else { 15 },
            |_| println!("{}", format_human(&results)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{AgentUserConfig, AgentsConfig};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    struct StubProbe {
        config: Result<Config, String>,
        owner: String,
        owner_uid: u32,
        session_gids: Vec<u32>,
        groups: BTreeMap<String, GroupInfo>,
        users: BTreeMap<String, UserInfo>,
        stats: BTreeMap<PathBuf, PathStat>,
        tmpfiles: Option<String>,
        familiars: Result<Vec<(String, bool)>, String>,
        cmd_results: BTreeMap<Vec<String>, CmdOutput>,
        recorded_cmds: std::cell::RefCell<Vec<Vec<String>>>,
        path: String,
        version: String,
    }

    fn sample_paths() -> Paths {
        Paths {
            runtime: PathBuf::from("/run/user/1000/summonr"),
            state: PathBuf::from("/home/alice/.local/state/summonr"),
            config: PathBuf::from("/home/alice/.config/summonr"),
        }
    }

    fn ok_cmd(stdout: &str) -> CmdOutput {
        CmdOutput {
            success: true,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn fail_cmd(stderr: &str) -> CmdOutput {
        CmdOutput {
            success: false,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }

    fn healthy_probe() -> StubProbe {
        let mut users_cfg = BTreeMap::new();
        users_cfg.insert(
            "summonr-agent".into(),
            AgentUserConfig {
                familiar: "builder".into(),
            },
        );
        let cfg = Config {
            agents: Some(AgentsConfig {
                group: "summonr-agents".into(),
                dir: Some("/run/summonr-agents".into()),
                users: users_cfg,
                possession_env: vec![],
            }),
            ..Default::default()
        };

        let mut groups = BTreeMap::new();
        groups.insert(
            "summonr-agents".into(),
            GroupInfo {
                gid: 980,
                members: vec!["alice".into(), "summonr-agent".into()],
            },
        );

        let mut users = BTreeMap::new();
        users.insert("alice".into(), UserInfo { uid: 1000, gid: 1000 });
        users.insert("summonr-agent".into(), UserInfo { uid: 1001, gid: 1001 });

        let mut stats = BTreeMap::new();
        stats.insert(
            PathBuf::from("/run/summonr-agents"),
            PathStat {
                uid: 1000,
                gid: 980,
                mode: 0o750,
                is_dir: true,
                is_socket: false,
                is_symlink: false,
            },
        );
        stats.insert(
            PathBuf::from("/run/summonr-agents/agent.sock"),
            PathStat {
                uid: 1000,
                gid: 980,
                mode: 0o660,
                is_dir: false,
                is_socket: true,
                is_symlink: false,
            },
        );

        let path = "/usr/local/bin:/usr/bin:/bin".to_string();
        let mut cmd_results = BTreeMap::new();
        cmd_results.insert(
            build_sudo_env_argv("summonr-agent", &["true"]),
            ok_cmd(""),
        );
        cmd_results.insert(
            build_sudo_env_argv(
                "summonr-agent",
                &["-i", &format!("PATH={path}"), "summonr", "--version"],
            ),
            ok_cmd("summonr 0.3.1\n"),
        );

        StubProbe {
            config: Ok(cfg),
            owner: "alice".into(),
            owner_uid: 1000,
            session_gids: vec![1000, 980],
            groups,
            users,
            stats,
            tmpfiles: Some("/etc/tmpfiles.d/summonr-agents.conf".into()),
            familiars: Ok(vec![("builder".into(), false)]),
            cmd_results,
            recorded_cmds: std::cell::RefCell::new(Vec::new()),
            path,
            version: "0.3.1".into(),
        }
    }

    impl CheckProbe for StubProbe {
        fn load_config(&self, _paths: &Paths) -> Result<Config, String> {
            self.config.clone()
        }
        fn owner_name(&self) -> String {
            self.owner.clone()
        }
        fn owner_uid(&self) -> u32 {
            self.owner_uid
        }
        fn session_gids(&self) -> Vec<u32> {
            self.session_gids.clone()
        }
        fn lookup_group(&self, name: &str) -> Option<GroupInfo> {
            self.groups.get(name).cloned()
        }
        fn lookup_user(&self, name: &str) -> Option<UserInfo> {
            self.users.get(name).cloned()
        }
        fn stat_path(&self, path: &Path) -> Option<PathStat> {
            self.stats.get(path).cloned()
        }
        fn find_tmpfiles_entry(&self, _dir: &Path, _owner: &str, _group: &str) -> Option<String> {
            self.tmpfiles.clone()
        }
        fn core_familiars(&self, _paths: &Paths) -> Result<Vec<(String, bool)>, String> {
            self.familiars.clone()
        }
        fn run_cmd(&self, argv: &[String]) -> CmdOutput {
            self.recorded_cmds.borrow_mut().push(argv.to_vec());
            self.cmd_results
                .get(argv)
                .cloned()
                .unwrap_or_else(|| fail_cmd("permission denied"))
        }
        fn possession_path(&self) -> String {
            self.path.clone()
        }
        fn owner_version(&self) -> String {
            self.version.clone()
        }
    }

    fn find<'a>(results: &'a [CheckResult], id: &str) -> &'a CheckResult {
        results
            .iter()
            .find(|r| r.id == id)
            .unwrap_or_else(|| panic!("missing check `{id}` in {results:?}"))
    }

    #[test]
    fn all_twelve_checks_pass_in_order() {
        let probe = healthy_probe();
        let results = run_checks(&sample_paths(), None, &probe);
        let ids: Vec<&str> = results.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "config",
                "group",
                "owner_in_group",
                "socket_dir",
                "tmpfiles",
                "core",
                "user",
                "user_in_group",
                "familiar",
                "sudo",
                "binary",
                "boundary",
            ]
        );
        for r in &results {
            assert_eq!(r.status, CheckStatus::Ok, "{r:?}");
        }
        let human = format_human(&results);
        assert!(human.contains("All checks passed."), "{human}");
        let j = results_to_json(&results);
        assert_eq!(j["ok"], true);
        assert_eq!(j["failed"], 0);
        assert_eq!(j["checks"].as_array().unwrap().len(), 12);
        assert!(j["checks"][0].get("user").is_none());
        assert_eq!(j["checks"][6]["user"], "summonr-agent");
    }

    #[test]
    fn missing_config_fails_and_skips_rest() {
        let mut probe = healthy_probe();
        probe.config = Ok(Config::default());
        let results = run_checks(&sample_paths(), None, &probe);
        let cfg = find(&results, "config");
        assert_eq!(cfg.status, CheckStatus::Fail);
        let fix = cfg.fix.as_deref().unwrap();
        assert!(fix.contains("agents:"), "{fix}");
        assert!(fix.contains("alice"), "{fix}");
        assert!(fix.contains("summonr-agent: {familiar: builder}"), "{fix}");
        assert_eq!(find(&results, "group").status, CheckStatus::Skip);
        assert_eq!(find(&results, "core").status, CheckStatus::Skip);
    }

    #[test]
    fn unparseable_config_reports_fix_config_yaml_instead_of_agents_snippet() {
        let mut probe = healthy_probe();
        probe.config = Err("/tmp/summonr-test/config/config.yaml: unknown field `bogus` at line 1 column 1".into());
        let results = run_checks(&sample_paths(), None, &probe);
        let cfg = find(&results, "config");
        assert_eq!(cfg.status, CheckStatus::Fail);
        assert!(cfg.detail.contains("config.yaml failed to parse"), "{cfg:?}");
        assert!(cfg.detail.contains("unknown field `bogus`"), "{cfg:?}");
        let fix = cfg.fix.as_deref().unwrap();
        assert!(
            fix.to_ascii_lowercase().contains("fix") && fix.contains("config.yaml"),
            "{fix}"
        );
        assert!(
            !fix.contains("agents:"),
            "parse error fix must not advise adding `agents:`: {fix}"
        );
    }

    #[test]
    fn group_missing_gives_groupadd_fix_and_skips_membership() {
        let mut probe = healthy_probe();
        probe.groups.clear();
        let results = run_checks(&sample_paths(), None, &probe);
        let g = find(&results, "group");
        assert_eq!(g.status, CheckStatus::Fail);
        assert_eq!(g.fix.as_deref(), Some("sudo groupadd summonr-agents"));
        assert_eq!(find(&results, "owner_in_group").status, CheckStatus::Skip);
        assert_eq!(find(&results, "user_in_group").status, CheckStatus::Skip);
    }

    #[test]
    fn owner_in_group_distinguishes_etc_group_vs_session() {
        let mut probe = healthy_probe();
        // Listed in /etc/group (`members` has "alice"), but not in current session gids.
        probe.session_gids = vec![1000];
        let results = run_checks(&sample_paths(), None, &probe);
        let oig = find(&results, "owner_in_group");
        assert_eq!(oig.status, CheckStatus::Fail);
        assert_eq!(
            oig.fix.as_deref(),
            Some("log out and back in (or `newgrp summonr-agents`)")
        );

        // Not in /etc/group at all.
        probe.groups.get_mut("summonr-agents").unwrap().members = vec!["summonr-agent".into()];
        let results2 = run_checks(&sample_paths(), None, &probe);
        let oig2 = find(&results2, "owner_in_group");
        assert_eq!(oig2.status, CheckStatus::Fail);
        assert_eq!(
            oig2.fix.as_deref(),
            Some("sudo usermod -aG summonr-agents alice")
        );
    }

    #[test]
    fn socket_dir_missing_or_wrong_mode_prints_install_fix() {
        let mut probe = healthy_probe();
        probe.stats.get_mut(Path::new("/run/summonr-agents")).unwrap().mode = 0o755;
        let results = run_checks(&sample_paths(), None, &probe);
        let sd = find(&results, "socket_dir");
        assert_eq!(sd.status, CheckStatus::Fail);
        assert_eq!(
            sd.fix.as_deref(),
            Some("sudo install -d -m 0750 -o alice -g summonr-agents /run/summonr-agents")
        );
    }

    #[test]
    fn tmpfiles_missing_is_warning_not_failure() {
        let mut probe = healthy_probe();
        probe.tmpfiles = None;
        let results = run_checks(&sample_paths(), None, &probe);
        let tf = find(&results, "tmpfiles");
        assert_eq!(tf.status, CheckStatus::Warn);
        let fix = tf.fix.as_deref().unwrap();
        assert!(
            fix.contains("d /run/summonr-agents 0750 alice summonr-agents -")
                && fix.contains("sudo tee /etc/tmpfiles.d/summonr-agents.conf"),
            "{fix}"
        );
        let j = results_to_json(&results);
        assert_eq!(j["ok"], true, "warnings do not fail the check");
        assert_eq!(j["failed"], 0);
        assert_eq!(j["warnings"], 1);
    }

    #[test]
    fn core_stopped_or_bad_socket_prints_restart_fix_and_skips_familiar() {
        let mut probe = healthy_probe();
        probe.familiars = Err("core is not running".into());
        let results = run_checks(&sample_paths(), None, &probe);
        let core = find(&results, "core");
        assert_eq!(core.status, CheckStatus::Fail);
        assert_eq!(core.fix.as_deref(), Some("summonr core restart"));
        assert_eq!(find(&results, "familiar").status, CheckStatus::Skip);

        // Core running, socket wrong mode.
        probe.familiars = Ok(vec![("builder".into(), false)]);
        probe
            .stats
            .get_mut(Path::new("/run/summonr-agents/agent.sock"))
            .unwrap()
            .mode = 0o600;
        let results2 = run_checks(&sample_paths(), None, &probe);
        let core2 = find(&results2, "core");
        assert_eq!(core2.status, CheckStatus::Fail);
        assert_eq!(core2.fix.as_deref(), Some("summonr core restart"));
    }

    #[test]
    fn missing_user_prints_useradd_and_skips_dependent_checks() {
        let mut probe = healthy_probe();
        probe.users.remove("summonr-agent");
        let results = run_checks(&sample_paths(), None, &probe);
        let u = find(&results, "user");
        assert_eq!(u.status, CheckStatus::Fail);
        assert_eq!(
            u.fix.as_deref(),
            Some("sudo useradd -m -s /bin/bash -G summonr-agents summonr-agent")
        );
        for dep in ["user_in_group", "sudo", "binary", "boundary"] {
            let r = find(&results, dep);
            assert_eq!(r.status, CheckStatus::Skip, "{dep}");
            assert!(r.detail.contains("user"), "{r:?}");
        }
    }

    #[test]
    fn user_not_in_group_and_missing_or_revoked_familiar_fail_with_fixes() {
        let mut probe = healthy_probe();
        probe.groups.get_mut("summonr-agents").unwrap().members = vec!["alice".into()];
        probe.familiars = Ok(vec![("builder".into(), true)]);
        let results = run_checks(&sample_paths(), None, &probe);
        let uig = find(&results, "user_in_group");
        assert_eq!(uig.status, CheckStatus::Fail);
        assert_eq!(
            uig.fix.as_deref(),
            Some("sudo usermod -aG summonr-agents summonr-agent")
        );
        let fam = find(&results, "familiar");
        assert_eq!(fam.status, CheckStatus::Fail);
        assert!(fam.detail.contains("revoked"), "{fam:?}");
        assert_eq!(
            fam.fix.as_deref(),
            Some("summonr familiar new <new-name> and update agents.users.summonr-agent.familiar in config.yaml")
        );
    }

    #[test]
    fn sudo_failure_prints_rule_hint_and_skips_binary_and_boundary() {
        let mut probe = healthy_probe();
        probe.cmd_results.insert(
            build_sudo_env_argv("summonr-agent", &["true"]),
            fail_cmd("sudo: a password is required"),
        );
        let results = run_checks(&sample_paths(), None, &probe);
        let s = find(&results, "sudo");
        assert_eq!(s.status, CheckStatus::Fail);
        let fix = s.fix.as_deref().unwrap();
        assert!(fix.contains(&sudo_rule_hint("alice", "summonr-agent", "")), "{fix}");
        assert!(fix.contains("sudo visudo -f /etc/sudoers.d/summonr-possess"), "{fix}");
        for dep in ["binary", "boundary"] {
            let r = find(&results, dep);
            assert_eq!(r.status, CheckStatus::Skip, "{dep}");
            assert_eq!(r.detail, "depends on: sudo");
        }
    }

    #[test]
    fn binary_missing_and_version_mismatch_fail_with_install_fix() {
        let mut probe = healthy_probe();
        let bin_argv = build_sudo_env_argv(
            "summonr-agent",
            &["-i", &format!("PATH={}", probe.path), "summonr", "--version"],
        );
        probe.cmd_results.insert(bin_argv.clone(), ok_cmd("summonr 0.2.0\n"));
        let results = run_checks(&sample_paths(), None, &probe);
        let b = find(&results, "binary");
        assert_eq!(b.status, CheckStatus::Fail);
        assert!(b.detail.contains("0.2.0") && b.detail.contains("0.3.1"), "{b:?}");
        assert_eq!(
            b.fix.as_deref(),
            Some("sudo install -m 0755 \"$(command -v summonr)\" /usr/local/bin/summonr")
        );

        probe.cmd_results.insert(bin_argv, fail_cmd("env: 'summonr': No such file or directory"));
        let results2 = run_checks(&sample_paths(), None, &probe);
        assert_eq!(find(&results2, "binary").status, CheckStatus::Fail);
    }

    #[test]
    fn boundary_breach_fails_loudly_with_path_and_chmod_fix() {
        let mut probe = healthy_probe();
        let paths = sample_paths();
        probe.cmd_results.insert(
            build_sudo_env_argv(
                "summonr-agent",
                &["test", "-r", paths.state.to_str().unwrap()],
            ),
            ok_cmd(""),
        );
        probe.cmd_results.insert(
            build_sudo_env_argv(
                "summonr-agent",
                &["test", "-w", paths.socket().to_str().unwrap()],
            ),
            ok_cmd(""),
        );
        let results = run_checks(&paths, None, &probe);
        let b = find(&results, "boundary");
        assert_eq!(b.status, CheckStatus::Fail);
        assert!(b.detail.contains(paths.state.to_str().unwrap()), "{b:?}");
        assert!(b.detail.contains(paths.socket().to_str().unwrap()), "{b:?}");
        let fix = b.fix.as_deref().unwrap();
        assert!(fix.contains(&format!("chmod 0700 {}", paths.state.display())), "{fix}");
        assert!(fix.contains(&format!("chmod 0700 {}", paths.runtime.display())), "{fix}");

        let human = format_human(&results);
        assert!(human.contains("1 problem. Fix them in order:"), "{human}");
        assert!(human.contains("1. chmod 0700"), "{human}");
    }

    #[test]
    fn filter_by_familiar_name_checks_only_that_user() {
        let mut probe = healthy_probe();
        if let Ok(ref mut cfg) = probe.config {
            cfg.agents.as_mut().unwrap().users.insert(
                "summonr-lilith".into(),
                AgentUserConfig {
                    familiar: "lilith".into(),
                },
            );
        }
        probe.users.insert("summonr-lilith".into(), UserInfo { uid: 1002, gid: 1002 });
        probe.groups.get_mut("summonr-agents").unwrap().members.push("summonr-lilith".into());
        probe.familiars = Ok(vec![("builder".into(), false), ("lilith".into(), false)]);
        probe.cmd_results.insert(build_sudo_env_argv("summonr-lilith", &["true"]), ok_cmd(""));
        probe.cmd_results.insert(
            build_sudo_env_argv(
                "summonr-lilith",
                &["-i", &format!("PATH={}", probe.path), "summonr", "--version"],
            ),
            ok_cmd("summonr 0.3.1\n"),
        );

        let results = run_checks(&sample_paths(), Some("lilith"), &probe);
        let user_checks: Vec<_> = results.iter().filter(|r| r.user.is_some()).collect();
        assert_eq!(user_checks.len(), 6);
        assert!(user_checks.iter().all(|r| r.user.as_deref() == Some("summonr-lilith")));
        assert!(results.iter().all(|r| r.status == CheckStatus::Ok));
    }

    #[test]
    fn config_failures_share_skip_order_and_run_no_commands() {
        let cases: Vec<(Result<Config, String>, Option<&str>, &str)> = vec![
            (Err("bad yaml".into()), None, "failed to parse"),
            (Ok(Config::default()), None, "no `agents:` section"),
            (
                Ok(Config {
                    agents: Some(AgentsConfig {
                        group: "   ".into(),
                        dir: None,
                        users: BTreeMap::new(),
                        possession_env: vec![],
                    }),
                    ..Default::default()
                }),
                None,
                "`agents.group` is empty",
            ),
            (
                Ok(Config {
                    agents: Some(AgentsConfig {
                        group: "summonr-agents".into(),
                        dir: None,
                        users: BTreeMap::new(),
                        possession_env: vec![],
                    }),
                    ..Default::default()
                }),
                Some("ghost"),
                "not mapped under `agents.users`",
            ),
        ];

        for (cfg, filter, expected_detail) in cases {
            let mut probe = healthy_probe();
            probe.config = cfg;
            let results = run_checks(&sample_paths(), filter, &probe);
            let ids: Vec<&str> = results.iter().map(|r| r.id.as_str()).collect();
            assert_eq!(
                ids,
                vec!["config", "group", "owner_in_group", "socket_dir", "tmpfiles", "core"]
            );
            assert_eq!(results[0].status, CheckStatus::Fail);
            assert!(results[0].detail.contains(expected_detail), "{:?}", results[0]);
            for r in &results[1..] {
                assert_eq!(r.status, CheckStatus::Skip, "{r:?}");
                assert_eq!(r.detail, "depends on: config");
            }
            assert!(
                probe.recorded_cmds.borrow().is_empty(),
                "config failure must not run any sudo/boundary probe: {:?}",
                probe.recorded_cmds.borrow()
            );
        }
    }

    #[test]
    fn probe_short_circuits_after_missing_user_and_failed_sudo() {
        // Missing OS user: no sudo, binary, or boundary command runs at all.
        let mut missing_user = healthy_probe();
        missing_user.users.remove("summonr-agent");
        let results = run_checks(&sample_paths(), None, &missing_user);
        assert_eq!(find(&results, "sudo").status, CheckStatus::Skip);
        assert_eq!(find(&results, "binary").status, CheckStatus::Skip);
        assert_eq!(find(&results, "boundary").status, CheckStatus::Skip);
        assert!(
            missing_user.recorded_cmds.borrow().is_empty(),
            "missing user must not run sudo/binary/boundary probes: {:?}",
            missing_user.recorded_cmds.borrow()
        );

        // Failed sudo: only the single `sudo ... true` probe runs; neither binary nor boundary runs.
        let mut failed_sudo = healthy_probe();
        let sudo_argv = build_sudo_env_argv("summonr-agent", &["true"]);
        failed_sudo
            .cmd_results
            .insert(sudo_argv.clone(), fail_cmd("sudo: a password is required"));
        let results2 = run_checks(&sample_paths(), None, &failed_sudo);
        assert_eq!(find(&results2, "sudo").status, CheckStatus::Fail);
        assert_eq!(find(&results2, "binary").status, CheckStatus::Skip);
        assert_eq!(find(&results2, "boundary").status, CheckStatus::Skip);
        assert_eq!(
            *failed_sudo.recorded_cmds.borrow(),
            vec![sudo_argv],
            "failed sudo must not run binary or boundary probes"
        );
    }

    #[test]
    fn real_probe_stat_path_does_not_follow_symlinks() {
        let dir = summonr_test_support::TempDir::new("summonr-possess-symlink");
        let real_dir = dir.join("real");
        std::fs::create_dir_all(&real_dir).unwrap();
        let link_dir = dir.join("link");
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

        let probe = RealProbe;
        let st = probe.stat_path(&link_dir).expect("lstat succeeds on symlink");
        assert!(st.is_symlink, "stat_path must report symlink");
        assert!(!st.is_dir, "stat_path must not follow symlink to directory");

        // Verify run_checks fails when socket_dir is a symlink.
        let mut p = healthy_probe();
        p.stats.get_mut(&PathBuf::from("/run/summonr-agents")).unwrap().is_symlink = true;
        p.stats.get_mut(&PathBuf::from("/run/summonr-agents")).unwrap().is_dir = false;
        let results = run_checks(&sample_paths(), None, &p);
        let sock_dir_res = find(&results, "socket_dir");
        assert_eq!(sock_dir_res.status, CheckStatus::Fail);
        assert!(sock_dir_res.detail.contains("symlink"), "{}", sock_dir_res.detail);
    }

    #[test]
    fn lookup_group_retries_on_erange_from_small_buffer() {
        // Start with a 1-byte buffer so getgrnam_r is guaranteed to return ERANGE
        // and retry with growing buffers until it resolves `root`.
        let info = lookup_group_with_initial_buf("root", 1)
            .expect("root group must resolve after ERANGE retry");
        assert_eq!(info.gid, 0);
    }

    #[test]
    fn find_tmpfiles_entry_rejects_delete_rules_bad_mode_and_symlinks() {
        let dir = summonr_test_support::TempDir::new("summonr-possess-tmpfiles");
        let target = Path::new("/run/summonr-agents");

        // Delete rule `r` must NOT match.
        std::fs::write(dir.join("01-delete.conf"), "r /run/summonr-agents - - - -\n").unwrap();
        // Wrong mode (0755) must NOT match.
        std::fs::write(
            dir.join("02-mode.conf"),
            "d /run/summonr-agents 0755 alice summonr-agents -\n",
        )
        .unwrap();
        // Wrong owner must NOT match.
        std::fs::write(
            dir.join("03-owner.conf"),
            "d /run/summonr-agents 0750 bob summonr-agents -\n",
        )
        .unwrap();
        // Symlinked .conf file must NOT be followed.
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, "d /run/summonr-agents 0750 alice summonr-agents -\n").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("04-link.conf")).unwrap();

        assert_eq!(
            find_tmpfiles_entry_in(&dir, target, "alice", "summonr-agents"),
            None
        );

        // Valid `d` rule with 0750, owner, and group matches.
        let valid = dir.join("05-valid.conf");
        std::fs::write(
            &valid,
            "# comment\nd /run/summonr-agents 0750 alice summonr-agents -\n",
        )
        .unwrap();
        assert_eq!(
            find_tmpfiles_entry_in(&dir, target, "alice", "summonr-agents"),
            Some(valid.display().to_string())
        );
    }
}
