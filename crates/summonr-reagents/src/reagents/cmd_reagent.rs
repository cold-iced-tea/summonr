//! The `cmd` reagent: execute owner-defined scoped commands from `config.yaml`
//! (`commands:`) with validated parameter bindings, bounded output, process-group
//! timeout enforcement, and optional resource digests for held writes.
//! Never invokes a shell.

use crate::file_reagent::validate_root;
use crate::reagents::proc::{is_sensitive_env, last_error_line, run_bounded_launch, Launch};

/// The most output a command keeps (its end); the rest is read and dropped.
const KEEP_BYTES: usize = 1 << 20;
use crate::reagent::{self, Authority, Fail, Reagent, ScopeKind, ToolMeta, ToolSpec};
use crate::ritual::{closed_obj, nullable, Ty};
use crate::util::{sha256_hex, CommandConfig, Config};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

pub struct Cmd;

const MAX_OUTPUT_CHARS: usize = 65_536;

pub(crate) const TOOLS: &[ToolSpec] = &[
    ToolSpec::read("cmd", "list", "List the configured command names, effects, and parameter names"),
    ToolSpec::read("cmd", "read", "Run a configured read-only command with validated parameters; never uses a shell"),
    ToolSpec::write(
        "cmd",
        "write",
        "Run a configured write command with validated parameters; never uses a shell",
        &["command", "params"],
    ),
];

fn bounded_text(text: &str) -> String {
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.chars().count() > MAX_OUTPUT_CHARS {
        trimmed.chars().take(MAX_OUTPUT_CHARS).collect()
    } else {
        trimmed.to_string()
    }
}

/// Extract `${param}` names from a single argument template.
fn template_params(arg: &str) -> Result<Vec<String>, Fail> {
    let mut out = Vec::new();
    let mut rest = arg;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let end = after.find('}').ok_or_else(|| {
            Fail::Invalid(format!("unterminated `${{` in command arg template `{arg}`"))
        })?;
        let name = after[..end].trim();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(Fail::Invalid(format!(
                "invalid parameter placeholder `${{{name}}}` in command arg template `{arg}`"
            )));
        }
        out.push(name.to_string());
        rest = &after[end + 1..];
    }
    Ok(out)
}

fn scalar_param(v: &Value, name: &str) -> Result<String, Fail> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) if n.is_i64() || n.is_u64() => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        _ => Err(Fail::Invalid(format!(
            "parameter `{name}` must be a string, integer, or boolean"
        ))),
    }
}

/// Validate the configured command and render its argument vector from `params`.
/// A configured command ready to run.
struct Prepared<'a> {
    name: &'a str,
    cfg: &'a CommandConfig,
    args: Vec<String>,
    launch: Launch,
}

impl Prepared<'_> {
    fn run(&self, deadline: Option<Instant>, cfg: &Config) -> Result<(i32, String, String), Fail> {
        let arg_refs: Vec<&str> = self.args.iter().map(String::as_str).collect();
        let cmd_deadline = self
            .cfg
            .timeout_ms
            .map(|ms| Instant::now() + std::time::Duration::from_millis(ms));
        let effective = match (deadline, cmd_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some((canon, arg0)) = resolve_allowlisted_token_binding_program(&self.cfg.program) {
            let canon_str = canon.to_string_lossy();
            return crate::reagents::proc::run_bounded_launch_arg0(
                &canon_str,
                Some(arg0),
                &arg_refs,
                Path::new(&self.cfg.cwd),
                effective,
                KEEP_BYTES,
                Some(cfg),
                &self.launch,
            );
        }
        run_bounded_launch(
            &self.cfg.program,
            &arg_refs,
            Path::new(&self.cfg.cwd),
            effective,
            KEEP_BYTES,
            Some(cfg),
            &self.launch,
        )
    }
}

/// A command's `env:` and `env_optional:` lists, resolved from the core's
/// environment. A required name must be set; an unset optional one is skipped.
pub fn resolve_env(
    cmd_name: &str,
    names: &[String],
    optional: &[String],
    cfg: &Config,
) -> Result<Vec<(String, String)>, Fail> {
    let mut out = Vec::with_capacity(names.len() + optional.len());
    let listed = names.iter().map(|n| (n, false)).chain(optional.iter().map(|n| (n, true)));
    for (name, is_optional) in listed {
        if name.is_empty() || name.contains(['=', '\0']) {
            return Err(Fail::Invalid(format!(
                "command `{cmd_name}` has an invalid `env` name `{name}` in config.yaml; list variable names, not NAME=value"
            )));
        }
        if is_sensitive_env(name, Some(cfg)) {
            return Err(Fail::Invalid(format!(
                "command `{cmd_name}` lists `{name}` in `env`, a credential Summonr never passes to commands"
            )));
        }
        let Some(value) = std::env::var_os(name) else {
            if is_optional {
                continue;
            }
            return Err(Fail::Failed(format!(
                "command `{cmd_name}` needs `{name}`, which is not set in the core's environment (the core keeps the environment it was started with; set it there and run `summonr core restart`)"
            )));
        };
        out.push((name.clone(), value.to_string_lossy().into_owned()));
    }
    Ok(out)
}

/// Runtime hardening for an allowlisted `cmd.write` (MS2 + MS3):
/// refuses any symlink in `cwd` or bound tokens and scrubs the child env.
fn finalize_allowlisted_write(prepared: &mut Prepared) -> Result<(), Fail> {
    let cwd_path = Path::new(&prepared.cfg.cwd);
    if path_has_symlink_component(cwd_path, ".") {
        return Err(Fail::Denied(format!(
            "refusing cmd.write `{}`: cwd `{}` traverses a symlink",
            prepared.name, prepared.cfg.cwd
        )));
    }
    for tok in &prepared.args {
        let candidate = if let Some((_, rhs)) = tok.split_once('=') {
            if tok.starts_with('-') { rhs } else { tok.as_str() }
        } else if tok.starts_with('-') {
            continue;
        } else {
            tok.as_str()
        };
        if !candidate.is_empty() && path_has_symlink_component(cwd_path, candidate) {
            return Err(Fail::Denied(format!(
                "refusing cmd.write `{}`: bound token `{candidate}` traverses a symlink",
                prepared.name
            )));
        }
    }
    prepared.launch.env = Some(scrub_allowlisted_env(prepared.launch.env.take()));
    Ok(())
}

fn prepare_command<'a>(
    cfg: &'a Config,
    tool: &str,
    args: &'a Value,
) -> Result<Prepared<'a>, Fail> {
    let cmd_name = args["command"]
        .as_str()
        .ok_or_else(|| Fail::Invalid("`command` is required".into()))?;
    let cmd_cfg = cfg.commands.get(cmd_name).ok_or_else(|| {
        Fail::Denied(format!(
            "`{cmd_name}` is not a configured command in config.yaml `commands:`"
        ))
    })?;
    if !matches!(cmd_cfg.effect.as_str(), "read" | "write") {
        return Err(Fail::Invalid(format!(
            "command `{cmd_name}` has invalid effect `{}` in config.yaml; use `read` or `write`",
            cmd_cfg.effect
        )));
    }
    if cmd_cfg.effect != tool {
        return Err(Fail::Denied(format!(
            "command `{cmd_name}` is configured with effect `{}`, not `{tool}`; use cmd.{}",
            cmd_cfg.effect, cmd_cfg.effect
        )));
    }
    if cmd_cfg.program.trim().is_empty()
        || cmd_cfg.program.contains('\0')
        || cmd_cfg.program.contains('\n')
    {
        return Err(Fail::Invalid(format!(
            "command `{cmd_name}` has an invalid `program` in config.yaml"
        )));
    }
    validate_root(&cmd_cfg.cwd)
        .map_err(|e| Fail::Denied(format!("command `{cmd_name}` cwd: {e}")))?;
    if let Some(ms) = cmd_cfg.timeout_ms {
        if ms == 0 {
            return Err(Fail::Invalid(format!(
                "command `{cmd_name}`: `timeout_ms` must be positive"
            )));
        }
        if ms > crate::util::MAX_CMD_TIMEOUT_MS {
            return Err(Fail::Invalid(format!(
                "command `{cmd_name}`: `timeout_ms` ({ms}) exceeds maximum of {} ms (4 hours)",
                crate::util::MAX_CMD_TIMEOUT_MS
            )));
        }
    }

    let mut needed = BTreeSet::new();
    for tpl in &cmd_cfg.args {
        for p in template_params(tpl)? {
            needed.insert(p);
        }
    }
    let stdin_param = cmd_cfg.stdin.as_deref();
    if let Some(p) = stdin_param {
        if needed.contains(p) {
            return Err(Fail::Invalid(format!(
                "command `{cmd_name}` uses `{p}` both as stdin and in `args`; use one"
            )));
        }
        needed.insert(p.to_string());
    }
    let supplied = match args.get("params") {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(Fail::Invalid("`params` must be an object".into())),
    };
    for k in supplied.keys() {
        if !needed.contains(k) && !cmd_cfg.params.contains_key(k) {
            return Err(Fail::Invalid(format!(
                "command `{cmd_name}` has no parameter `{k}`"
            )));
        }
    }
    let mut validated: BTreeMap<String, String> = BTreeMap::new();
    for name in needed.union(&cmd_cfg.params.keys().cloned().collect()) {
        let Some(raw) = supplied.get(name) else {
            if needed.contains(name) {
                return Err(Fail::Invalid(format!(
                    "command `{cmd_name}` requires parameter `{name}`"
                )));
            }
            continue;
        };
        let val = scalar_param(raw, name)?;
        // Only stdin may span lines; NUL is never allowed.
        let multi_line = stdin_param == Some(name.as_str());
        if val.contains('\0') || (!multi_line && (val.contains('\n') || val.contains('\r'))) {
            return Err(Fail::Denied(format!(
                "parameter `{name}` may not contain NUL or newline characters"
            )));
        }
        let spec = cmd_cfg.params.get(name);
        let max_len = spec.and_then(|s| s.max_length).unwrap_or(1024);
        if val.chars().count() > max_len {
            return Err(Fail::Invalid(format!(
                "parameter `{name}` exceeds max_length of {max_len}"
            )));
        }
        if let Some(options) = spec.and_then(|s| s.options.as_ref()) {
            if !options.contains(&val) {
                return Err(Fail::Denied(format!(
                    "parameter `{name}` value `{val}` is not in allowed enum {options:?}"
                )));
            }
        }
        validated.insert(name.clone(), val);
    }

    let mut rendered_args = Vec::with_capacity(cmd_cfg.args.len());
    for tpl in &cmd_cfg.args {
        let mut out = String::new();
        let mut rest = tpl.as_str();
        let mut leading_dash_allowed = false;
        while let Some(start) = rest.find("${") {
            let after = &rest[start + 2..];
            let end = after.find('}').unwrap();
            let pname = after[..end].trim();
            let val = &validated[pname];
            let allow_dash = cmd_cfg
                .params
                .get(pname)
                .is_some_and(|s| s.allow_leading_dash);
            out.push_str(&rest[..start]);
            if out.is_empty() && val.starts_with('-') && allow_dash {
                leading_dash_allowed = true;
            }
            out.push_str(val);
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        if out.starts_with('-') && !tpl.starts_with('-') && !leading_dash_allowed {
            return Err(Fail::Denied(format!(
                "rendered argument `{out}` from `{tpl}` may not start with `-`"
            )));
        }
        rendered_args.push(out);
    }

    if tool == "write" {
        if let Some(ref dname) = cmd_cfg.digest_command {
            let dcfg = cfg.commands.get(dname).ok_or_else(|| {
                Fail::Invalid(format!(
                    "command `{cmd_name}` names unknown digest_command `{dname}`"
                ))
            })?;
            if dcfg.effect != "read" {
                return Err(Fail::Invalid(format!(
                    "digest_command `{dname}` must have effect `read`"
                )));
            }
        }
    }

    let mut env = match (&cmd_cfg.env, cmd_cfg.env_optional.is_empty()) {
        (None, true) => None,
        (names, _) => Some(resolve_env(
            cmd_name,
            names.as_deref().unwrap_or_default(),
            &cmd_cfg.env_optional,
            cfg,
        )?),
    };
    if !cmd_cfg.env_set.is_empty() {
        let mut vars = match env {
            Some(vars) => vars,
            None => crate::reagents::proc::allowlisted_env(&[], cfg)?,
        };
        vars.retain(|(k, _)| !cmd_cfg.env_set.iter().any(|(s, _)| s == k));
        vars.extend(cmd_cfg.env_set.iter().cloned());
        env = Some(vars);
    }
    let stdin = stdin_param.map(|p| validated[p].clone());
    Ok(Prepared {
        name: cmd_name,
        cfg: cmd_cfg,
        args: rendered_args,
        launch: Launch { env, stdin },
    })
}

/// Programs that neither interpret code nor exec child processes nor create
/// symlinks/redirections, and whose argv tokens can therefore be bound to
/// filesystem paths (briefs/stage4/summonr-pr171-r7.md SM1 + Addendum).
/// `sort` (`--compress-program`, `-o`), `ln` (symlink redirection), and
/// `cargo`/`rustc` (build.rs, proc macros, linker) are excluded.
const TOKEN_BINDING_PROGRAM_ALLOWLIST: &[&str] = &[
    "touch",
    "cp",
    "mv",
    "mkdir",
    "rm",
    "rmdir",
    "tee",
    "cat",
    "head",
    "tail",
    "wc",
    "diff",
    "cmp",
    "sha256sum",
];

/// True when every existing component of `path` is root-owned (`uid == 0`)
/// and neither group- nor world-writable (`mode & 0o022 == 0`).
#[cfg(unix)]
fn all_components_root_immutable(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let mut prefix = std::path::PathBuf::new();
    for comp in path.components() {
        prefix.push(comp);
        let Ok(meta) = std::fs::symlink_metadata(&prefix) else {
            return false;
        };
        if meta.uid() != 0 {
            return false;
        }
        if !meta.file_type().is_symlink() && (meta.mode() & 0o022 != 0) {
            return false;
        }
    }
    true
}

#[cfg(not(unix))]
fn all_components_root_immutable(_path: &Path) -> bool {
    true
}

fn is_forbidden_multicall_basename(canon_base: &str) -> bool {
    let cb_l = canon_base.to_ascii_lowercase();
    cb_l == "busybox" || cb_l == "toybox" || cb_l.contains("busybox") || cb_l.contains("toybox")
}

/// Resolve `prog` to `(canonical_path, allowlisted_arg0)` iff it satisfies
/// Round 8 TM1:
/// - `basename(configured)` MUST equal an allowlisted non-interpreting name.
/// - Bare names resolve ONLY via fixed `/usr/bin` or `/bin`.
/// - Configured paths MUST be absolute, NOT directly inside `/usr/lib` or
///   `/lib`, and have every component root-owned and not group/world-writable.
/// - Canonical target MUST be a root-owned non-writable regular file (every
///   component root-owned & non-writable) and MUST NOT be `busybox` or `toybox`.
/// - Callers exec `canonical_path` with `argv[0]` forced to `allowlisted_arg0`,
///   so multicall binaries (e.g. Ubuntu rust-coreutils / GNU single-binary)
///   dispatch strictly on the allowlisted applet name.
pub fn resolve_allowlisted_token_binding_program(
    prog: &str,
) -> Option<(std::path::PathBuf, &'static str)> {
    let configured_base = Path::new(prog).file_name()?.to_str()?;
    let &allowlisted = TOKEN_BINDING_PROGRAM_ALLOWLIST
        .iter()
        .find(|&&a| a == configured_base)?;
    let candidates: Vec<std::path::PathBuf> = if prog.contains('/') {
        let p = Path::new(prog);
        if !p.is_absolute() || p.starts_with("/usr/lib") || p.starts_with("/lib") {
            return None;
        }
        if !all_components_root_immutable(p) {
            return None;
        }
        vec![p.to_path_buf()]
    } else {
        vec![
            std::path::Path::new("/usr/bin").join(allowlisted),
            std::path::Path::new("/bin").join(allowlisted),
        ]
    };
    for cand in candidates {
        if !all_components_root_immutable(&cand) {
            continue;
        }
        let Ok(canon) = std::fs::canonicalize(&cand) else {
            continue;
        };
        if !all_components_root_immutable(&canon) {
            continue;
        }
        let Some(canon_base) = canon.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_forbidden_multicall_basename(canon_base) {
            return None;
        }
        let Ok(meta) = std::fs::metadata(&canon) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        return Some((canon, allowlisted));
    }
    None
}

/// Whether `prog` is on the TM1 token-binding allowlist.
pub fn is_allowlisted_token_binding_program(prog: &str) -> bool {
    resolve_allowlisted_token_binding_program(prog).is_some()
}

/// True if `path` (joined onto `cwd` when relative) or any of its existing
/// ancestor components is a symbolic link (Addendum: runtime realpath check).
pub fn path_has_symlink_component(cwd: &Path, raw: &str) -> bool {
    let full = if Path::new(raw).is_absolute() {
        std::path::PathBuf::from(raw)
    } else {
        cwd.join(raw)
    };
    let mut prefix = std::path::PathBuf::new();
    for comp in full.components() {
        prefix.push(comp);
        if let Ok(meta) = std::fs::symlink_metadata(&prefix) {
            if meta.file_type().is_symlink() {
                return true;
            }
        }
    }
    false
}

fn is_loader_or_locale_env(key: &str) -> bool {
    let u = key.to_ascii_uppercase();
    u.starts_with("LD_")
        || matches!(
            u.as_str(),
            "GCONV_PATH"
                | "LOCPATH"
                | "NLSPATH"
                | "HOSTALIASES"
                | "RES_OPTIONS"
                | "LOCALDOMAIN"
                | "ENV"
                | "BASH_ENV"
                | "CDPATH"
                | "GLOBIGNORE"
                | "IFS"
                | "PYTHONPATH"
                | "PERL5LIB"
                | "NODE_OPTIONS"
                | "RUBYOPT"
        )
}

fn scrub_allowlisted_env(env: Option<Vec<(String, String)>>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = env
        .unwrap_or_default()
        .into_iter()
        .filter(|(k, _)| !is_loader_or_locale_env(k) && k != "PATH" && k != "LANG" && k != "LC_ALL")
        .collect();
    out.push(("PATH".into(), "/usr/bin:/bin".into()));
    out.push(("LANG".into(), "C".into()));
    out.push(("LC_ALL".into(), "C".into()));
    out
}

/// The working directory, rendered argv (program first), and optional rendered
/// stdin a `cmd.write` with `args` would run, exactly as prepared. Used to
/// check built-in and repo cloisters before the write.
pub fn rendered_write(
    cfg: &Config,
    args: &Value,
) -> Result<(String, Vec<String>, Option<String>), Fail> {
    let p = prepare_command(cfg, "write", args)?;
    let mut argv = Vec::with_capacity(p.args.len() + 1);
    argv.push(p.cfg.program.clone());
    argv.extend(p.args);
    Ok((p.cfg.cwd.clone(), argv, p.launch.stdin))
}

/// Compute a resource digest for a `cmd.write` operation when its configured
/// command specifies `digest_command`.
pub fn target_digest(
    cfg: Option<&Config>,
    args: &Value,
    deadline: Option<Instant>,
) -> Result<Option<String>, Fail> {
    let Some(cfg) = cfg else {
        return Ok(None);
    };
    let cmd_cfg = prepare_command(cfg, "write", args)?.cfg;
    let Some(ref dname) = cmd_cfg.digest_command else {
        return Ok(None);
    };
    let dcfg = cfg.commands.get(dname).ok_or_else(|| {
        Fail::Invalid(format!("unknown digest_command `{dname}`"))
    })?;
    let mut dneeded = BTreeSet::new();
    for tpl in &dcfg.args {
        for p in template_params(tpl)? {
            dneeded.insert(p);
        }
    }
    if let Some(ref stdin_param) = dcfg.stdin {
        dneeded.insert(stdin_param.clone());
    }
    dneeded.extend(dcfg.params.keys().cloned());
    let mut dparams = serde_json::Map::new();
    if let Some(m) = args.get("params").and_then(Value::as_object) {
        for (k, v) in m {
            if dneeded.contains(k) {
                dparams.insert(k.clone(), v.clone());
            }
        }
    }
    let dargs = json!({"command": dname, "params": Value::Object(dparams)});
    let digest = prepare_command(cfg, "read", &dargs)?;
    let (code, out, err) = digest.run(deadline, cfg)?;
    if code != 0 && !digest.cfg.allow_nonzero {
        let last = last_error_line(&err);
        return Err(Fail::Failed(format!(
            "digest_command `{dname}` failed (exit {code}): {last}"
        )));
    }
    Ok(Some(digest_output_hash(code, &out, &err)))
}

fn digest_output_hash(code: i32, out: &str, err: &str) -> String {
    let payload = format!(
        "v1:code={code}:stdout_len={}:{out}:stderr_len={}:{err}",
        out.len(),
        err.len()
    );
    sha256_hex(payload.as_bytes())
}

impl Reagent for Cmd {
    fn name(&self) -> &'static str {
        "cmd"
    }
    fn tools(&self) -> &'static [ToolSpec] {
        TOOLS
    }
    fn scope_kind(&self) -> ScopeKind {
        ScopeKind::Named("command")
    }
    fn can_bind(&self, cfg: Option<&Config>, tool: &str, args: &Value) -> bool {
        tool == "write"
            && args["command"]
                .as_str()
                .and_then(|command| cfg?.commands.get(command))
                .and_then(|cmd| cmd.digest_command.as_ref())
                .and_then(|name| cfg?.commands.get(name))
                .is_some_and(|cmd| cmd.effect == "read")
    }
    fn target_digest(
        &self,
        _: Option<&str>,
        cfg: Option<&Config>,
        tool: &str,
        args: &Value,
        deadline: Option<Instant>,
    ) -> Result<Option<String>, Fail> {
        if tool == "write" {
            target_digest(cfg, args, deadline)
        } else {
            Ok(None)
        }
    }
    fn output_type(
        &self,
        tool: &str,
        _: Option<&BTreeMap<String, Value>>,
        _: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        Some(match tool {
            "list" => Ty::List(Box::new(closed_obj([
                ("command", Ty::Str),
                ("effect", Ty::Str),
                ("params", Ty::List(Box::new(Ty::Str))),
            ]))),
            "read" | "write" => closed_obj([
                ("command", Ty::Str),
                ("passed", Ty::Bool),
                ("code", Ty::Int),
                ("stdout", Ty::Str),
                ("stderr", Ty::Str),
                ("tail", Ty::Str),
                ("json", Ty::Any),
                ("duration_ms", Ty::Int),
                ("held", nullable(Ty::Bool)),
                ("petition", nullable(Ty::Str)),
            ]),
            _ => return None,
        })
    }
    fn write_target_values<'a>(
        &self,
        cfg: Option<&Config>,
        tool: &str,
        spec: &ToolMeta,
        args: &'a Value,
    ) -> Vec<(String, &'a Value, bool)> {
        if tool != "write" {
            return reagent::default_write_target_values(spec, args);
        }
        let mut out = Vec::new();
        let cmd_targets: Option<&[String]> = args
            .get("command")
            .and_then(Value::as_str)
            .and_then(|c| cfg?.commands.get(c))
            .and_then(|c| c.targets.as_deref());
        if let Some(v) = args.get("command") {
            out.push(("command".to_string(), v, false));
        }
        if let Some(Value::Object(params_map)) = args.get("params") {
            for (k, v) in params_map {
                match cmd_targets {
                    Some(list) => {
                        if list.iter().any(|t| t == k) {
                            out.push((format!("params.{k}"), v, false));
                        }
                    }
                    None => out.push((format!("params.{k}"), v, true)),
                }
            }
        } else if let Some(v) = args.get("params") {
            if cmd_targets != Some(&[][..]) {
                out.push(("params".to_string(), v, cmd_targets.is_none()));
            }
        }
        out
    }
    fn schema(&self, name: &str) -> Option<Value> {
        match name {
            "list" => Some(reagent::object_schema(&[], &[])),
            "read" | "write" => Some(reagent::object_schema(
                &[
                    ("command", json!({"type": "string", "minLength": 1, "maxLength": 64})),
                    ("params", json!({"type": "object"})),
                ],
                &["command"],
            )),
            _ => None,
        }
    }
    fn authorize(
        &self,
        _: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<(), Fail> {
        let cfg = auth
            .config
            .ok_or_else(|| Fail::Denied("no commands are configured".into()))?;
        match name {
            "list" => reagent::require(auth, reagent::need("cmd", "list", &[], &[])),
            "read" | "write" => {
                let cmd_name = prepare_command(cfg, name, args)?.name;
                reagent::require(
                    auth,
                    reagent::need("cmd", name, &[("command", cmd_name)], &[]),
                )
            }
            other => Err(Fail::Failed(format!("reagent `cmd` has no tool `{other}`"))),
        }
    }
    fn call(
        &self,
        root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail> {
        self.authorize(root, name, args, auth)?;
        let cfg = auth.config.expect("authorize checked config");
        match name {
            "list" => {
                let list: Vec<Value> = cfg
                    .commands
                    .iter()
                    .map(|(k, c)| {
                        let mut params = BTreeSet::new();
                        for tpl in &c.args {
                            if let Ok(ps) = template_params(tpl) {
                                params.extend(ps);
                            }
                        }
                        params.extend(c.params.keys().cloned());
                        json!({
                            "command": k,
                            "effect": c.effect,
                            "params": params.into_iter().collect::<Vec<_>>()
                        })
                    })
                    .collect();
                Ok(Value::Array(list))
            }
            "read" | "write" => {
                let mut prepared = prepare_command(cfg, name, args)?;
                let (cmd_name, cmd_cfg) = (prepared.name, prepared.cfg);
                if name == "write" {
                    if let Some(want) = auth.expected_digest {
                        reagent::verify_digest(want, target_digest(Some(cfg), args, auth.deadline),
                            format!("resource state for command `{cmd_name}` changed after its petition was filed"))?;
                    }
                    if is_allowlisted_token_binding_program(&cmd_cfg.program) {
                        finalize_allowlisted_write(&mut prepared)?;
                    }
                }
                let started = Instant::now();
                match prepared.run(auth.deadline, cfg) {
                    Ok((code, out, err)) => {
                        let duration_ms = started.elapsed().as_millis() as u64;
                        if code != 0 && !cmd_cfg.allow_nonzero {
                            // Both streams' ends, as trial reports them: the
                            // cause is usually on stderr, not the last line.
                            return Err(Fail::Failed(format!(
                                "cmd {cmd_name} (exit {code}): {}",
                                crate::trial_reagent::report(&out, &err)
                            )));
                        }
                        let stdout = bounded_text(&out);
                        let stderr = bounded_text(&err);
                        let parsed_json: Value = {
                            let t = stdout.trim();
                            if (t.starts_with('{') && t.ends_with('}'))
                                || (t.starts_with('[') && t.ends_with(']'))
                            {
                                serde_json::from_str(t).unwrap_or(Value::Null)
                            } else {
                                Value::Null
                            }
                        };
                        Ok(json!({
                            "command": cmd_name,
                            "passed": code == 0,
                            "code": code,
                            "stdout": stdout,
                            "stderr": stderr,
                            "tail": crate::util::tail_lines(&format!("{out}{err}"), 30),
                            "json": parsed_json,
                            "duration_ms": duration_ms,
                        }))
                    }
                    Err(e) => Err(e),
                }
            }
            other => Err(Fail::Failed(format!("reagent `cmd` has no tool `{other}`"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::CommandParam;
    use std::collections::HashSet;
    use std::sync::Mutex;

    fn test_cfg(dir: &Path) -> Config {
        let mut commands = BTreeMap::new();
        commands.insert(
            "echo-json".into(),
            CommandConfig {
                program: "printf".into(),
                args: vec![r#"{"service":"%s","ok":true}"#.into(), "${service}".into()],
                cwd: dir.to_string_lossy().into_owned(),
                effect: "read".into(),
                params: BTreeMap::from([(
                    "service".into(),
                    CommandParam {
                        options: Some(vec!["api".into(), "worker".into()]),
                        max_length: Some(32),
                        allow_leading_dash: false,
                    },
                )]),
                allow_nonzero: false,
                targets: None,
                digest_command: None,
                env: None,
                env_optional: Vec::new(),
                stdin: None,
                timeout_ms: None,
                env_set: Vec::new(),
            },
        );
        commands.insert(
            "read-state".into(),
            CommandConfig {
                program: "cat".into(),
                args: vec!["state.txt".into()],
                cwd: dir.to_string_lossy().into_owned(),
                effect: "read".into(),
                params: BTreeMap::new(),
                allow_nonzero: false,
                targets: None,
                digest_command: None,
                env: None,
                env_optional: Vec::new(),
                stdin: None,
                timeout_ms: None,
                env_set: Vec::new(),
            },
        );
        commands.insert(
            "write-state".into(),
            CommandConfig {
                program: "sh".into(),
                args: vec![
                    "-c".into(),
                    "printf '%s' \"$1\" > state.txt".into(),
                    "sh".into(),
                    "${value}".into(),
                ],
                cwd: dir.to_string_lossy().into_owned(),
                effect: "write".into(),
                params: BTreeMap::new(),
                allow_nonzero: false,
                targets: None,
                digest_command: Some("read-state".into()),
                env: None,
                env_optional: Vec::new(),
                stdin: None,
                timeout_ms: None,
                env_set: Vec::new(),
            },
        );
        Config {
            commands,
            ..Config::default()
        }
    }

    /// Run one configured command (given as config.yaml text) with `params`.
    fn run_one(yaml: &str, params: Value) -> Result<Value, Fail> {
        let dir = summonr_test_support::TempDir::new("summonr-cmd");
        std::fs::create_dir_all(&dir).unwrap();
        let text = yaml.replace("CWD", &dir.to_string_lossy());
        let cmd: CommandConfig = serde_yaml::from_str(&text).unwrap();
        let cfg = Config {
            commands: BTreeMap::from([("c".to_string(), cmd)]),
            ..Config::default()
        };
        let grants = vec![reagent::need("cmd", "read", &[("command", "c")], &[])];
        let selected = Mutex::new(HashSet::new());
        let auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg), summon_id: None, floor: None };
        Cmd.call(None, "read", &json!({"command": "c", "params": params}), &auth)
    }

    #[test]
    fn a_failed_command_reports_its_exit_code_and_both_tails() {
        let err = run_one(
            "program: sh\nargs: ['-c', 'echo progress; echo boom-on-stderr >&2; echo last-stdout; exit 3']\ncwd: CWD\n",
            json!({}),
        )
        .unwrap_err();
        let msg = err.message();
        assert!(matches!(err, Fail::Failed(_)), "{err:?}");
        assert!(msg.contains("exit 3"), "{msg}");
        assert!(msg.contains("boom-on-stderr"), "{msg}");
        assert!(msg.contains("last-stdout"), "{msg}");
        assert!(msg.len() <= 1024, "{} bytes", msg.len());
    }

    #[test]
    fn env_passes_exactly_the_listed_variables() {
        std::env::set_var("SUMMONR_CMD_TEST_KEEP", "kept");
        std::env::set_var("SUMMONR_CMD_TEST_DROP", "dropped");
        let out = run_one(
            "program: sh\nargs: ['-c', 'printf \"%s|%s|%s\" \"$SUMMONR_CMD_TEST_KEEP\" \"$SUMMONR_CMD_TEST_DROP\" \"$HOME\"']\ncwd: CWD\nenv: [SUMMONR_CMD_TEST_KEEP]\n",
            json!({}),
        )
        .unwrap();
        assert_eq!(out["stdout"], "kept||");
        let missing = run_one(
            "program: 'true'\ncwd: CWD\nenv: [SUMMONR_CMD_TEST_NEVER_SET]\n",
            json!({}),
        )
        .unwrap_err();
        assert!(
            missing.message().contains("SUMMONR_CMD_TEST_NEVER_SET"),
            "{}",
            missing.message()
        );
        let bad = run_one("program: 'true'\ncwd: CWD\nenv: ['A=B']\n", json!({})).unwrap_err();
        assert!(matches!(bad, Fail::Invalid(_)), "{bad:?}");
    }

    #[test]
    fn env_optional_passes_a_set_variable_and_skips_an_unset_one() {
        std::env::set_var("SUMMONR_CMD_TEST_OPT_SET", "present");
        std::env::set_var("SUMMONR_CMD_TEST_REQ", "required");
        // (a) optional unset: the command runs without it.
        // (b) optional set: passed through alongside the required entry.
        let out = run_one(
            "program: sh\nargs: ['-c', 'printf \"%s|%s|%s\" \"$SUMMONR_CMD_TEST_REQ\" \"$SUMMONR_CMD_TEST_OPT_SET\" \"$(printenv SUMMONR_CMD_TEST_OPT_UNSET || echo absent)\"']\ncwd: CWD\nenv: [SUMMONR_CMD_TEST_REQ]\nenv_optional: [SUMMONR_CMD_TEST_OPT_SET, SUMMONR_CMD_TEST_OPT_UNSET]\n",
            json!({}),
        )
        .unwrap();
        assert_eq!(out["stdout"], "required|present|absent");
        // Optional names alone still make `env` an allowlist.
        let out = run_one(
            "program: sh\nargs: ['-c', 'printf \"%s|%s\" \"$SUMMONR_CMD_TEST_OPT_SET\" \"$SUMMONR_CMD_TEST_REQ\"']\ncwd: CWD\nenv_optional: [SUMMONR_CMD_TEST_OPT_SET]\n",
            json!({}),
        )
        .unwrap();
        assert_eq!(out["stdout"], "present|");
        // (c) a required entry that is unset is still refused.
        let missing = run_one(
            "program: 'true'\ncwd: CWD\nenv: [SUMMONR_CMD_TEST_OPT_UNSET_REQ]\nenv_optional: [SUMMONR_CMD_TEST_OPT_SET]\n",
            json!({}),
        )
        .unwrap_err();
        assert!(matches!(missing, Fail::Failed(_)), "{missing:?}");
        assert!(missing.message().contains("SUMMONR_CMD_TEST_OPT_UNSET_REQ"), "{}", missing.message());
        // A sensitive optional name is refused at call time too, set or not.
        let secret = run_one(
            "program: 'true'\ncwd: CWD\nenv_optional: [SUMMONR_KEY_PASSPHRASE]\n",
            json!({}),
        )
        .unwrap_err();
        assert!(matches!(secret, Fail::Invalid(_)), "{secret:?}");
    }

    #[test]
    fn stdin_carries_a_multi_line_parameter() {
        let yaml = "program: cat\ncwd: CWD\nstdin: prompt\nparams:\n  prompt: {max_length: 100}\n";
        let out = run_one(yaml, json!({"prompt": "line one\nline two"})).unwrap();
        assert_eq!(out["stdout"], "line one\nline two");
        let too_long = run_one(yaml, json!({"prompt": "x".repeat(101)})).unwrap_err();
        assert!(matches!(too_long, Fail::Invalid(_)), "{too_long:?}");
        // Newlines stay refused in arguments.
        let arg = run_one(
            "program: printf\nargs: ['${p}']\ncwd: CWD\nstdin: prompt\n",
            json!({"p": "a\nb", "prompt": "x"}),
        )
        .unwrap_err();
        assert!(matches!(arg, Fail::Denied(_)), "{arg:?}");
        // The stdin parameter may not also be an argument.
        let both = run_one(
            "program: printf\nargs: ['${prompt}']\ncwd: CWD\nstdin: prompt\n",
            json!({"prompt": "x"}),
        )
        .unwrap_err();
        assert!(matches!(both, Fail::Invalid(_)), "{both:?}");
    }

    #[test]
    fn cmd_read_enforces_grants_enums_and_flag_injection() {
        let dir = summonr_test_support::TempDir::new("summonr-cmd");
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = test_cfg(&dir);
        let grants = vec![reagent::need(
            "cmd",
            "read",
            &[("command", "echo-json")],
            &[],
        )];
        let selected = Mutex::new(HashSet::new());
        let auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg), summon_id: None, floor: None };
        let out = Cmd
            .call(
                None,
                "read",
                &json!({"command": "echo-json", "params": {"service": "api"}}),
                &auth,
            )
            .unwrap();
        assert_eq!(out["passed"], true);
        assert_eq!(out["json"]["service"], "api");

        // Disallowed enum value is refused.
        let bad_enum = Cmd.call(
            None,
            "read",
            &json!({"command": "echo-json", "params": {"service": "db"}}),
            &auth,
        );
        assert!(matches!(bad_enum, Err(Fail::Denied(_))), "{bad_enum:?}");

        // Extra undeclared parameter is rejected.
        let extra = Cmd.call(
            None,
            "read",
            &json!({"command": "echo-json", "params": {"service": "api", "extra": "x"}}),
            &auth,
        );
        assert!(matches!(extra, Err(Fail::Invalid(_))), "{extra:?}");

        // Calling a write command via cmd.read is refused.
        let wrong_effect = Cmd.call(
            None,
            "read",
            &json!({"command": "write-state", "params": {"value": "v2"}}),
            &auth,
        );
        assert!(
            matches!(wrong_effect, Err(Fail::Denied(_))),
            "{wrong_effect:?}"
        );
    }

    #[test]
    fn cmd_write_verifies_resource_digest_against_stale_mutations() {
        let dir = summonr_test_support::TempDir::new("summonr-cmd-digest");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("state.txt"), "v1").unwrap();
        let cfg = test_cfg(&dir);
        let args = json!({"command": "write-state", "params": {"value": "v2"}});
        let digest = target_digest(Some(&cfg), &args, None).unwrap().unwrap();

        let grants = vec![reagent::need(
            "cmd",
            "write",
            &[("command", "write-state")],
            &[],
        )];
        let selected = Mutex::new(HashSet::new());

        // Mutate state.txt before permitting -> must refuse as stale!
        std::fs::write(dir.join("state.txt"), "tampered").unwrap();
        let stale_auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: Some(&digest),
            config: Some(&cfg), summon_id: None, floor: None };
        let res = Cmd.call(None, "write", &args, &stale_auth);
        assert!(matches!(res, Err(Fail::Stale { .. })), "{res:?}");
        assert_eq!(std::fs::read_to_string(dir.join("state.txt")).unwrap(), "tampered");

        // Restore v1 -> permit succeeds!
        std::fs::write(dir.join("state.txt"), "v1").unwrap();
        let ok_auth = Authority {
            expected_digest: Some(&digest),
            ..stale_auth
        };
        let out = Cmd.call(None, "write", &args, &ok_auth).unwrap();
        assert_eq!(out["passed"], true);
        assert_eq!(std::fs::read_to_string(dir.join("state.txt")).unwrap(), "v2");
    }

    #[test]
    fn cmd_timeout_ms_allows_up_to_four_hours_and_enforces_limit() {
        let dir = summonr_test_support::TempDir::new("summonr-cmd-timeout");
        // Runtime enforcement: short timeout kills a slow command.
        let slow_yaml = format!(
            "commands:\n  slow:\n    program: sleep\n    args: [\"5\"]\n    cwd: {}\n    timeout_ms: 100\n",
            dir.display()
        );
        let slow_cfg: Config = serde_yaml::from_str(&slow_yaml).unwrap();
        let grants = vec![reagent::need("cmd", "read", &[("command", "slow")], &[])];
        let selected = Mutex::new(HashSet::new());
        let auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: Some(&slow_cfg), summon_id: None, floor: None };
        let res = Cmd.call(None, "read", &json!({"command": "slow"}), &auth);
        assert!(matches!(res, Err(Fail::Exhausted(_))), "{res:?}");
    }

    #[test]
    fn cmd_leading_dash_checks_rendered_argument() {
        // Empty prefix before literal `-v` must be denied as flag injection.
        let yaml = r#"
program: printf
args: ["%s", "${prefix}-v"]
cwd: CWD
effect: read
"#;
        let denied = run_one(yaml, json!({"prefix": ""}));
        assert!(matches!(denied, Err(Fail::Denied(_))), "{denied:?}");

        // Compound `${a}${b}` where `a` is non-empty and `b` starts with `-` renders to
        // `foo-bar` (does not start with `-`), so it must be allowed.
        let compound_yaml = r#"
program: printf
args: ["%s", "${a}${b}"]
cwd: CWD
effect: read
"#;
        let ok = run_one(compound_yaml, json!({"a": "foo", "b": "-bar"})).unwrap();
        assert_eq!(ok["stdout"], "foo-bar");

        // Compound `${a}${b}` where `a` is empty and `b` starts with `-` renders to `-bar`,
        // which must be denied unless `b` has `allow_leading_dash: true`.
        let denied_second = run_one(compound_yaml, json!({"a": "", "b": "-bar"}));
        assert!(
            matches!(denied_second, Err(Fail::Denied(_))),
            "{denied_second:?}"
        );
    }

    /// Bandit Bob R10 #5 (`summonr-wave3-bb-r10-0005`):
    /// (1) `target_digest` forwards `dcfg.stdin` parameters even when not repeated in `params:`;
    /// (2) `digest_output_hash` uses length-prefixed framing so `(stdout, stderr)` cannot collide.
    #[test]
    fn bb_r10_0005_target_digest_includes_stdin_and_avoids_stream_collision() {
        // 1. Delimiter collision regression: previously both produced identical hashes.
        let h1 = digest_output_hash(0, "a\nstderr=b", "c");
        let h2 = digest_output_hash(0, "a", "b\nstderr=c");
        assert_ne!(h1, h2, "distinct (stdout, stderr) streams must produce distinct digests");

        // 2. `digest_command` using `stdin: payload` without listing `payload` in `params:` succeeds.
        let yaml = format!(
            r#"
commands:
  read_stdin:
    program: cat
    args: []
    cwd: {}
    effect: read
    stdin: payload
  write_with_stdin_digest:
    program: cat
    args: []
    cwd: {}
    effect: write
    stdin: payload
    digest_command: read_stdin
"#,
            std::env::temp_dir().display(),
            std::env::temp_dir().display()
        );
        let cfg: Config = serde_yaml::from_str(&yaml).unwrap();
        let d_a = target_digest(
            Some(&cfg),
            &json!({"command": "write_with_stdin_digest", "params": {"payload": "alpha"}}),
            None,
        )
        .unwrap()
        .unwrap();
        let d_b = target_digest(
            Some(&cfg),
            &json!({"command": "write_with_stdin_digest", "params": {"payload": "beta"}}),
            None,
        )
        .unwrap()
        .unwrap();
        assert_ne!(d_a, d_b, "distinct stdin payloads must yield distinct target digests");
    }

    #[test]
    fn whet_r31_template_params_rejects_non_ident_punctuation() {
        // Kills foil-summonr-ce0ab2e5 (L56: c == '_' -> c != '_')
        assert_eq!(template_params("--arg=${ok_name-1}").unwrap(), vec!["ok_name-1"]);
        for bad in ["${bad!name}", "${a;b}", "${a/b}", "${a b}"] {
            assert!(
                matches!(template_params(bad), Err(Fail::Invalid(_))),
                "expected invalid placeholder `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn whet_r36_scalar_param_accepts_negative_i64_and_large_u64() {
        // Kills foil-summonr-c93de01f (L71: n.is_i64() || n.is_u64() -> &&)
        assert_eq!(scalar_param(&json!(-42), "neg").unwrap(), "-42");
        assert_eq!(
            scalar_param(&json!(u64::MAX), "big").unwrap(),
            u64::MAX.to_string()
        );
    }

    #[test]
    fn r8_tl2_ms3_allowlisted_env_scrubbed() {
        // Kills MS3: allowlisted token-binding programs must strip loader/locale/shell
        // env vars and force PATH=/usr/bin:/bin, LANG=C, LC_ALL=C.
        let scrubbed = scrub_allowlisted_env(Some(vec![
            ("LD_PRELOAD".into(), "/tmp/evil.so".into()),
            ("LD_LIBRARY_PATH".into(), "/tmp/evil".into()),
            ("BASH_ENV".into(), "/tmp/evil.sh".into()),
            ("PYTHONPATH".into(), "/tmp/py".into()),
            ("NODE_OPTIONS".into(), "--require=/tmp/e.js".into()),
            ("PATH".into(), "/tmp/evil-bin".into()),
            ("LANG".into(), "en_US.UTF-8".into()),
            ("LC_ALL".into(), "en_US.UTF-8".into()),
            ("SAFE_VAR".into(), "ok".into()),
        ]));
        let map: std::collections::BTreeMap<String, String> = scrubbed.into_iter().collect();
        for forbidden in ["LD_PRELOAD", "LD_LIBRARY_PATH", "BASH_ENV", "PYTHONPATH", "NODE_OPTIONS"] {
            assert!(!map.contains_key(forbidden), "MS3: {forbidden} must be stripped");
        }
        assert_eq!(map.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
        assert_eq!(map.get("LANG").map(String::as_str), Some("C"));
        assert_eq!(map.get("LC_ALL").map(String::as_str), Some("C"));
        assert_eq!(map.get("SAFE_VAR").map(String::as_str), Some("ok"));
    }

    #[test]
    fn r8_tl2_ms2_runtime_cmd_write_refuses_symlink_token() {
        // Kills MS2: runtime `Cmd::call("write", ...)` refuses symlink tokens even
        // if admission was bypassed.
        let tmp = summonr_test_support::TempDir::new("summonr-ms2-rt");
        let plain = tmp.join("plain");
        let target = tmp.join("target.txt");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(&target, "orig\n").unwrap();
        std::os::unix::fs::symlink(&target, plain.join("lnk.txt")).unwrap();
        let yaml = format!(
            "commands:\n  tp:\n    program: touch\n    args: ['${{f}}']\n    params:\n      f:\n        max_length: 128\n    cwd: '{}'\n    effect: write\n",
            plain.display()
        );
        let cfg: Config = serde_yaml::from_str(&yaml).unwrap();
        let grants = vec![reagent::need("cmd", "write", &[("command", "tp")], &[])];
        let selected = Mutex::new(HashSet::new());
        let auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg),
            summon_id: None,
            floor: None,
        };
        let err = Cmd
            .call(
                None,
                "write",
                &json!({"command": "tp", "params": {"f": "lnk.txt"}}),
                &auth,
            )
            .expect_err("MS2: runtime cmd.write must refuse symlink token");
        assert!(
            format!("{err:?}").to_ascii_lowercase().contains("symlink"),
            "MS2: expected symlink refusal, got {err:?}"
        );
    }

    #[test]
    fn r9_l2_ms3_f7_f8_call_site_scrub_arg0_and_busybox() {
        // Kills F8: busybox and toybox basenames are forbidden.
        assert!(is_forbidden_multicall_basename("busybox"));
        assert!(is_forbidden_multicall_basename("toybox"));
        assert!(is_forbidden_multicall_basename("busybox-static"));
        assert!(!is_forbidden_multicall_basename("coreutils"));
        assert!(!is_forbidden_multicall_basename("touch"));

        // Kills F7: `Prepared::run` forces `argv[0]` to the allowlisted name
        // even when the configured path is `/usr/bin/../bin/cat`.
        #[cfg(target_os = "linux")]
        if std::path::Path::new("/usr/bin/../bin/cat").exists() {
            let tmp = summonr_test_support::TempDir::new("summonr-f7");
            let yaml = format!(
                "commands:\n  c:\n    program: /usr/bin/../bin/cat\n    args: ['/proc/self/cmdline']\n    cwd: '{}'\n    effect: read\n",
                tmp.display()
            );
            let cfg: Config = serde_yaml::from_str(&yaml).unwrap();
            let grants = vec![reagent::need("cmd", "read", &[("command", "c")], &[])];
            let selected = Mutex::new(HashSet::new());
            let auth = Authority {
                grants: &grants,
                deadline: None,
                on_item: None,
                selected: &selected,
                expected_digest: None,
                config: Some(&cfg),
                summon_id: None,
                floor: None,
            };
            let out = Cmd
                .call(None, "read", &json!({"command": "c"}), &auth)
                .expect("F7: /usr/bin/../bin/cat must succeed");
            let stdout = out["stdout"].as_str().unwrap_or_default();
            let argv0 = stdout.split('\0').next().unwrap_or_default();
            assert_eq!(argv0, "cat", "F7: argv[0] must be forced to `cat`, got `{argv0}`");
        }

        // Kills MS3 call site: `finalize_allowlisted_write` (invoked by `Cmd::call`
        // for every allowlisted `cmd.write`) scrubs `prepared.launch.env`.
        let tmp = summonr_test_support::TempDir::new("summonr-ms3-call");
        let yaml_ms3 = format!(
            "commands:\n  tp:\n    program: touch\n    args: ['out.txt']\n    cwd: '{}'\n    effect: write\n",
            tmp.display()
        );
        let cfg_ms3: Config = serde_yaml::from_str(&yaml_ms3).unwrap();
        let args_ms3 = json!({"command": "tp"});
        let mut prepared = prepare_command(&cfg_ms3, "write", &args_ms3).unwrap();
        prepared.launch.env = Some(vec![
            ("LD_PRELOAD".into(), "/tmp/evil.so".into()),
            ("PATH".into(), "/tmp/evil-bin".into()),
        ]);
        finalize_allowlisted_write(&mut prepared).unwrap();
        let scrubbed = prepared.launch.env.expect("MS3: scrubbed env must be Some");
        let map: std::collections::BTreeMap<String, String> = scrubbed.into_iter().collect();
        assert!(!map.contains_key("LD_PRELOAD"), "MS3 call site: LD_PRELOAD must be stripped");
        assert_eq!(map.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
        assert_eq!(map.get("LANG").map(String::as_str), Some("C"));
        assert_eq!(map.get("LC_ALL").map(String::as_str), Some("C"));
    }
}
