//! Reagents: tool capabilities whose authority the core enforces outside the
//! model. Built-ins provide pure data, scoped file/HTTP reads, and fixture mail.

use crate::ritual::{
    closed_obj, nullable, validate_with_catalog, Grant, Resolver, Ritual, ToolCatalog, Ty,
    ValidationReport,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

pub(crate) use summonr_proto::schema::object_schema;
pub use summonr_proto::tool::{
    default_write_target_values, external_tool_meta, Check, Evidence, Fail, ScopeKind, ToolMeta,
    ToolSpec, EXEC_EFFECT,
};
#[allow(unused_imports)]
pub use summonr_proto::tool::ToolTargets;

/// A server reagent's error: `Cancelled` when the run was stopped under it.
fn stopped_or_failed(e: String) -> Fail {
    if crate::cancel::requested() {
        Fail::Cancelled
    } else {
        Fail::Failed(e)
    }
}

const MAIL_TOOLS: &[ToolSpec] = &[
    ToolSpec::read("mail", "search", "List the newest messages in a folder"),
    ToolSpec::read("mail", "read", "Read one selected message"),
    ToolSpec::idempotent_write(
        "mail",
        "move",
        "Move one selected message to a folder",
        &["message", "folder"],
    )
    .with_determinism("deterministic")
    .bindable(),
    ToolSpec::read("mail", "locate", "Report which folder a selected message is in now"),
];

pub(crate) trait Reagent: Sync {
    fn name(&self) -> &'static str;
    fn tools(&self) -> &'static [ToolSpec];
    fn schema(&self, name: &str) -> Option<Value>;
    fn scope_kind(&self) -> ScopeKind {
        ScopeKind::None
    }
    fn can_bind(&self, _cfg: Option<&crate::util::Config>, tool: &str, _args: &Value) -> bool {
        self.tools().iter().any(|t| t.name == tool && t.bindable)
    }
    fn target_digest(
        &self,
        _mail_root: Option<&str>,
        _cfg: Option<&crate::util::Config>,
        _tool: &str,
        _args: &Value,
        _deadline: Option<std::time::Instant>,
    ) -> Result<Option<String>, Fail> {
        Ok(None)
    }
    fn output_type(
        &self,
        _tool: &str,
        _args: Option<&BTreeMap<String, Value>>,
        _arg_types: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        None
    }
    fn write_target_values<'a>(
        &self,
        _cfg: Option<&crate::util::Config>,
        _tool: &str,
        spec: &ToolMeta,
        args: &'a Value,
    ) -> Vec<(String, &'a Value, bool)> {
        default_write_target_values(spec, args)
    }
    /// Every check that decides whether `name` is permitted with `args`:
    /// grants, selection, plain names, roots and origins. It performs no
    /// effect and no I/O beyond what a check itself needs. `call` begins
    /// with it, so a refusal here is exactly what a live call would return.
    fn authorize(
        &self,
        root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<(), Fail>;
    /// Take on the authority side effects of an output that was not produced
    /// by `call` (a replayed or simulated one). Most tools have none.
    fn adopt(&self, _name: &str, _output: &Value, _auth: &Authority) {}
    fn call(
        &self,
        root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail>;
}
struct Data;
struct Mail;
impl Reagent for Data {
    fn name(&self) -> &'static str {
        "data"
    }
    fn tools(&self) -> &'static [ToolSpec] {
        crate::stdlib::TOOLS
    }
    fn schema(&self, name: &str) -> Option<Value> {
        crate::stdlib::schema(name)
    }
    fn output_type(
        &self,
        tool: &str,
        args: Option<&BTreeMap<String, Value>>,
        arg_types: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        crate::stdlib::output_type(tool, args, arg_types)
    }
    fn authorize(&self, _: Option<&str>, _: &str, _: &Value, _: &Authority) -> Result<(), Fail> {
        Ok(())
    }
    fn call(
        &self,
        root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail> {
        self.authorize(root, name, args, auth)?;
        let limit = auth
            .config
            .map_or(crate::stdlib::DEFAULT_DATA_BYTES, crate::util::Config::data_bytes);
        if matches!(name, "map" | "filter" | "fold") {
            crate::stdlib::collection_with_limit(name, args, auth.on_item, limit)
        } else {
            crate::stdlib::call_checked(name, args, limit).map_err(Fail::Invalid)
        }
    }
}
impl Reagent for Mail {
    fn name(&self) -> &'static str {
        "mail"
    }
    fn tools(&self) -> &'static [ToolSpec] {
        MAIL_TOOLS
    }
    fn schema(&self, name: &str) -> Option<Value> {
        mail_schema(&format!("mail.{name}"))
    }
    fn scope_kind(&self) -> ScopeKind {
        ScopeKind::MailFolder
    }
    fn target_digest(
        &self,
        mail_root: Option<&str>,
        _: Option<&crate::util::Config>,
        tool: &str,
        args: &Value,
        _: Option<std::time::Instant>,
    ) -> Result<Option<String>, Fail> {
        if tool != "move" {
            return Ok(None);
        }
        let root = self::mail_root(mail_root)?;
        let id = str_arg(args, "message", "mail.move")?;
        safe_name(id, "message id")?;
        let (folder, path) = find(&root, id)?
            .ok_or_else(|| Fail::Failed(format!("message `{id}` no longer exists")))?;
        message_digest(id, &folder, &path).map(Some)
    }
    fn output_type(
        &self,
        tool: &str,
        _: Option<&BTreeMap<String, Value>>,
        _: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        Some(match tool {
            "search" => Ty::List(Box::new(closed_obj([
                ("id", Ty::Str),
                ("from", Ty::Str),
                ("subject", Ty::Str),
                ("date", Ty::Str),
            ]))),
            "read" => closed_obj([
                ("id", Ty::Str),
                ("folder", Ty::Str),
                ("from", Ty::Str),
                ("subject", Ty::Str),
                ("text", Ty::Str),
                ("truncated", Ty::Bool),
            ]),
            "locate" => closed_obj([
                ("id", Ty::Str),
                ("folder", nullable(Ty::Str)),
                ("exists", Ty::Bool),
            ]),
            "move" => closed_obj([
                ("id", Ty::Str),
                ("from", Ty::Str),
                ("to", Ty::Str),
                ("moved", Ty::Bool),
                ("already_there", nullable(Ty::Bool)),
                ("held", nullable(Ty::Bool)),
                ("petition", nullable(Ty::Str)),
            ]),
            _ => return None,
        })
    }
    fn authorize(
        &self,
        root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<(), Fail> {
        mail_authorize(root, name, args, auth).map(|_| ())
    }
    fn adopt(&self, name: &str, output: &Value, auth: &Authority) {
        if name == "search" {
            select(
                auth,
                output
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| m.get("id").and_then(Value::as_str)),
            );
        }
    }
    fn call(
        &self,
        root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail> {
        mail_call(root, name, args, auth)
    }
}

/// Add message ids to this summon's selection: the only way a message
/// becomes readable or movable.
fn select<'a>(auth: &Authority, ids: impl Iterator<Item = &'a str>) {
    let mut selected = auth.selected.lock().unwrap();
    for id in ids {
        selected.insert(id.to_owned());
    }
}
static REAGENTS: &[&dyn Reagent] = &[
    &Data,
    &Mail,
    &crate::file_reagent::Files,
    &crate::git_reagent::Git,
    &crate::gh_reagent::Gh,
    &crate::trial_reagent::Trial,
    &crate::cmd_reagent::Cmd,
    &crate::http_reagent::Http,
    &crate::lot_reagent::Lot,
    &crate::sight_reagent::Sight,
    &crate::colab_reagent::Colab,
    &crate::delete_scan_reagent::DeleteScan,
];
fn reagent(name: &str) -> Option<&'static dyn Reagent> {
    REAGENTS.iter().copied().find(|r| r.name() == name)
}
pub fn scope_kind(name: &str) -> Option<ScopeKind> {
    reagent(name).map(Reagent::scope_kind)
}

pub fn is_segment_target(operation: &str, arg_name: &str) -> bool {
    operation
        .split_once('.')
        .and_then(|(r, t)| tool(r, t))
        .is_some_and(|spec| spec.segment_targets.contains(&arg_name))
}

pub fn output_type(
    op: &str,
    args: Option<&BTreeMap<String, Value>>,
    arg_types: &BTreeMap<String, Ty>,
) -> Option<Ty> {
    let (r, t) = op.split_once('.')?;
    reagent(r)?.output_type(t, args, arg_types)
}

/// Static JSON Schema for a built-in tool's return value (best-effort without concrete call arguments).
pub fn output_schema(op: &str) -> Value {
    let empty = BTreeMap::new();
    output_type(op, None, &empty)
        .unwrap_or(Ty::Any)
        .to_json_schema()
}

pub fn write_target_values<'a>(
    cfg: Option<&crate::util::Config>,
    op: &str,
    spec: &ToolMeta,
    args: &'a Value,
) -> Vec<(String, &'a Value, bool)> {
    if let Some((r, t)) = op.split_once('.') {
        if let Some(imp) = reagent(r) {
            return imp.write_target_values(cfg, t, spec, args);
        }
    }
    default_write_target_values(spec, args)
}

pub fn all_tools() -> impl Iterator<Item = &'static ToolSpec> {
    REAGENTS.iter().flat_map(|r| r.tools())
}

pub fn tool(reagent_name: &str, name: &str) -> Option<&'static ToolSpec> {
    reagent(reagent_name)?
        .tools()
        .iter()
        .find(|t| t.name == name)
}

pub fn tool_meta(
    cfg: Option<&crate::util::Config>,
    reagent_name: &str,
    name: &str,
) -> Option<ToolMeta> {
    if let Some(t) = tool(reagent_name, name) {
        return Some(ToolMeta::from(t));
    }
    if let Some(mcp) = cfg?.mcp_reagents.get(reagent_name) {
        let t = mcp.tools.get(name)?;
        return Some(external_tool_meta(&t.effect, t.targets.as_deref(), false));
    }
    let wasm = cfg?.wasm_reagents.get(reagent_name)?;
    let t = wasm.tools.get(name)?;
    // Only a sealed Wasm sandbox (verified default wasmtime with no preopens)
    // can be trusted to stay `pure` or `read`. Any unsealed Wasm tool reaches
    // the host, so upgrade it to `write` and enforce hold semantics fail-closed.
    let effect = if !wasm_sealed(wasm) { "write" } else { t.effect.as_str() };
    Some(external_tool_meta(effect, t.targets.as_deref(), true))
}

/// A Wasm reagent with no host access: the default `wasmtime` runner (or a
/// trusted system wasmtime path) and no preopened directories.
fn wasm_sealed(wasm: &crate::util::WasmReagentConfig) -> bool {
    let runtime = wasm
        .runtime
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty());
    wasm.preopen_dirs.is_empty()
        && runtime.is_none_or(|r| {
            matches!(
                r,
                "wasmtime" | "/usr/bin/wasmtime" | "/usr/local/bin/wasmtime" | "/bin/wasmtime"
            )
        })
}
pub fn is_write_effect(
    cfg: Option<&crate::util::Config>,
    reagent_name: &str,
    tool_name: &str,
) -> bool {
    !matches!(
        tool_meta(cfg, reagent_name, tool_name).map(|m| m.effect),
        Some("read" | "pure")
    )
}

pub fn tools_of(name: &str) -> Vec<&'static str> {
    reagent(name)
        .map(|r| r.tools().iter().map(|t| t.name).collect())
        .unwrap_or_default()
}
pub fn tools_of_cfg(cfg: Option<&crate::util::Config>, name: &str) -> Vec<String> {
    let builtin = tools_of(name);
    if !builtin.is_empty() {
        return builtin.into_iter().map(String::from).collect();
    }
    if let Some(tools) = cfg
        .and_then(|c| c.mcp_reagents.get(name))
        .map(|m| m.tools.keys().cloned().collect::<Vec<_>>())
    {
        return tools;
    }
    cfg.and_then(|c| c.wasm_reagents.get(name))
        .map(|w| w.tools.keys().cloned().collect())
        .unwrap_or_default()
}
pub fn input_schema(operation: &str) -> Option<Value> {
    let (r, t) = operation.split_once('.')?;
    reagent(r)?.schema(t)
}

fn mail_schema(operation: &str) -> Option<Value> {
    let text = json!({"type":"string","minLength":1});
    Some(match operation {
        "mail.search" => object_schema(
            &[("folder", text), ("newest", json!({"type":"integer","minimum":0,"maximum":10000}))],
            &["folder"],
        ),
        "mail.read" => object_schema(
            &[("message", text), ("max_chars", json!({"type":"integer","minimum":0,"maximum":1048576}))],
            &["message"],
        ),
        "mail.move" => object_schema(&[("message", text.clone()), ("folder", text)], &["message", "folder"]),
        "mail.locate" => object_schema(&[("message", text)], &["message"]),
        _ => return None,
    })
}

fn validate_arguments_with_limit(
    operation: &str,
    arguments: &Value,
    rendered: bool,
    data_limit: Option<usize>,
) -> Result<(), String> {
    if matches!(operation, "data.map" | "data.filter" | "data.fold") {
        crate::stdlib::validate_collection(operation, arguments)?;
    }
    let schema = match (data_limit, operation.strip_prefix("data.")) {
        (Some(limit), Some(tool)) => crate::stdlib::schema_with_limit(tool, limit),
        _ => input_schema(operation),
    }
    .ok_or_else(|| format!("unknown operation {operation}"))?;
    if let Some(limit) = data_limit {
        // Check encoded JSON size before string maxLength so oversized values always
        // report the actual encoded size, ceiling, and owner-config guidance.
        crate::stdlib::check_bounds(arguments, limit)?;
    }
    crate::schema::validate_arguments_against_schema(operation, &schema, arguments, rendered)
}

/// Validate literal arguments at compilation; templates are checked after rendering.
pub fn validate_arguments(
    operation: &str,
    arguments: &Value,
    rendered: bool,
) -> Result<(), String> {
    validate_arguments_with_limit(operation, arguments, rendered, None)
}

fn validate_builtin_args(
    reagent: &str,
    tool: &str,
    args: &Value,
    auth: &Authority,
) -> Result<(), Fail> {
    let operation = format!("{reagent}.{tool}");
    let data_limit = (reagent == "data").then(|| {
        auth.config
            .map_or(crate::stdlib::DEFAULT_DATA_BYTES, crate::util::Config::data_bytes)
    });
    validate_arguments_with_limit(&operation, args, true, data_limit).map_err(Fail::Invalid)
}

/// Approval floor and open-target permission collected across every covering
/// grant atom for an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FloorSeen {
    pub hold: crate::ritual::Floor,
    pub all_open: bool,
    pub any: bool,
    /// When true, `FloorSeen::record_grant` refuses immediately if any covering
    /// grant has `hold == Floor::Always`.
    pub refuse_always: bool,
    /// When true, `FloorSeen::record_grant` refuses immediately if any covering
    /// grant has `hold >= Floor::Model` (for model-tainted unheld execution).
    pub refuse_model: bool,
}

impl Default for FloorSeen {
    fn default() -> Self {
        Self {
            hold: crate::ritual::Floor::Never,
            all_open: true,
            any: false,
            refuse_always: false,
            refuse_model: false,
        }
    }
}

impl FloorSeen {
    pub fn record(&mut self, g: &Grant) {
        self.hold = self.hold.max(g.hold);
        self.all_open = self.all_open && g.open_targets;
        self.any = true;
    }

    /// Record a covering grant in `collector` if attached, refusing immediately
    /// when `refuse_always` / `refuse_model` is violated.
    pub fn record_grant(
        collector: Option<&std::sync::Mutex<FloorSeen>>,
        g: &Grant,
    ) -> Result<(), Fail> {
        if let Some(collector) = collector {
            let mut seen = collector.lock().unwrap();
            seen.record(g);
            if seen.refuse_always && g.hold == crate::ritual::Floor::Always {
                return Err(Fail::Denied(
                    "operation matched a grant with hold=always during unheld execution".into(),
                ));
            }
            if seen.refuse_model && g.hold >= crate::ritual::Floor::Model {
                return Err(Fail::Denied(
                    "model-tainted operation matched a grant with hold=model during unheld execution".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn allows_open_target(&self) -> bool {
        self.any && self.all_open
    }
}

pub struct Authority<'a> {
    pub grants: &'a [Grant],
    pub deadline: Option<std::time::Instant>,
    pub on_item: Option<&'a dyn Fn() -> Result<(), Fail>>,
    /// Message IDs this summon's own searches returned. Reads and moves
    /// outside this set are refused whatever the model asked for.
    pub selected: &'a std::sync::Mutex<HashSet<String>>,
    /// For an approved petition: the `target_digest` recorded when it was
    /// held. The write re-checks it against the bytes it is about to act on.
    pub expected_digest: Option<&'a str>,
    /// The owner's configuration, for reagents that act on configured
    /// resources (the git, gh and trial reagents' repositories).
    pub config: Option<&'a crate::util::Config>,
    /// The current summon/run ID, used to bind recorded draws (`lot.draw`) to
    /// the run.
    pub summon_id: Option<&'a str>,
    /// Optional collector recording the strictest floor and `open_targets`
    /// across every grant atom covering each need checked by `authorize`.
    pub floor: Option<&'a std::sync::Mutex<FloorSeen>>,
}

pub fn need(
    reagent: &str,
    action: &str,
    on: &[(&str, &str)],
    into: &[(&str, &str)],
) -> Grant {
    let m = |kv: &[(&str, &str)]| -> BTreeMap<String, String> {
        kv.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    Grant {
        reagent: reagent.into(),
        action: action.into(),
        on: m(on),
        into: m(into),
        ..Default::default()
    }
}

/// Refuse unless some grant covers `n`. Records every covering grant in
/// `auth.floor` when a collector is attached.
pub(crate) fn require(auth: &Authority, n: Grant) -> Result<(), Fail> {
    let mut matched = false;
    for g in auth.grants {
        if g.covers(&n) {
            matched = true;
            FloorSeen::record_grant(auth.floor, g)?;
        }
    }
    if matched {
        Ok(())
    } else {
        Err(Fail::Denied(format!("no grant covers {}", n.describe())))
    }
}

/// Require a covering grant and reject legacy/broad unscoped grants that omit
/// the explicit resource boundary (`root` for file/sight, `origin` for http).
pub(crate) fn require_explicit_scope(
    auth: &Authority,
    reagent: &str,
    action: &str,
    key: &str,
    value: &str,
    label: &str,
) -> Result<(), Fail> {
    let n = need(reagent, action, &[(key, value)], &[]);
    require(auth, n.clone())?;
    // Legacy/broad grants do not bypass explicit resource scoping; the same
    // grant that declares the explicit boundary must also cover `n`.
    if !auth.grants.iter().any(|g| {
        g.covers(&n) && g.on.get(key).is_some_and(|v| v == value)
    }) {
        return Err(Fail::Denied(format!(
            "{label} access requires an explicit {key} grant"
        )));
    }
    Ok(())
}

/// Run `authorize` with a fresh collector and return the strictest floor and
/// open-targets permission across every covering grant atom.
pub fn floor_for(
    mail_root: Option<&str>,
    operation: &str,
    args: &Value,
    auth: &Authority,
) -> Result<FloorSeen, Fail> {
    let seen = std::sync::Mutex::new(FloorSeen::default());
    let probe = Authority {
        grants: auth.grants,
        deadline: auth.deadline,
        on_item: auth.on_item,
        selected: auth.selected,
        expected_digest: auth.expected_digest,
        config: auth.config,
        summon_id: auth.summon_id,
        floor: Some(&seen),
    };
    authorize(mail_root, operation, args, &probe)?;
    Ok(seen.into_inner().unwrap())
}

fn safe_name(s: &str, what: &str) -> Result<(), Fail> {
    if s.is_empty() || s.contains('/') || s.contains('\\') || s.starts_with('.') {
        return Err(Fail::Denied(format!("{what} `{s}` is not a plain name")));
    }
    Ok(())
}

fn str_arg<'a>(args: &'a Value, key: &str, op: &str) -> Result<&'a str, Fail> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| Fail::Failed(format!("{op} needs a string argument `{key}`")))
}

fn headers(text: &str) -> (String, String, String) {
    let mut from = String::new();
    let mut subject = String::new();
    let mut date = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            match k.to_ascii_lowercase().as_str() {
                "from" => from = v.trim().to_string(),
                "subject" => subject = v.trim().to_string(),
                "date" => date = v.trim().to_string(),
                _ => {}
            }
        }
    }
    (from, subject, date)
}

fn message_files(dir: &Path) -> Result<Vec<(String, PathBuf)>, Fail> {
    let dir_meta = match std::fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(Fail::Failed(format!(
                "cannot stat mail folder `{}`: {e}",
                dir.display()
            )));
        }
    };
    if dir_meta.file_type().is_symlink() {
        return Err(Fail::Denied(format!(
            "refusing symlink mail folder `{}`",
            dir.display()
        )));
    }
    if !dir_meta.file_type().is_dir() {
        return Err(Fail::Failed(format!(
            "mail folder `{}` is not a directory",
            dir.display()
        )));
    }
    let rd = std::fs::read_dir(dir)
        .map_err(|e| Fail::Failed(format!("cannot read mail folder `{}`: {e}", dir.display())))?;
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for entry in rd {
        let entry = entry
            .map_err(|e| Fail::Failed(format!("cannot read mail folder entry: {e}")))?;
        let p = entry.path();
        let meta = std::fs::symlink_metadata(&p)
            .map_err(|e| Fail::Failed(format!("cannot stat `{}`: {e}", p.display())))?;
        if meta.file_type().is_symlink() {
            return Err(Fail::Denied(format!(
                "refusing symlink `{}` in mail folder",
                p.display()
            )));
        }
        if !meta.file_type().is_file() {
            continue;
        }
        if !matches!(
            p.extension().and_then(|e| e.to_str()),
            Some("eml" | "txt")
        ) {
            continue;
        }
        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
            out.push((stem.to_string(), p));
        }
    }
    // Newest first; fixture names sort chronologically.
    out.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(out)
}

/// A digest of the resource a write would act on, recorded when the write is
/// held so that approving it later applies only to what was reviewed. For a
/// mail move: SHA-256 of the message's folder, a newline, and its bytes.
/// Operations without a digest return `Ok(None)` and file unbound petitions.
#[cfg_attr(not(test), allow(dead_code))]
pub fn target_digest(
    mail_root: Option<&str>,
    operation: &str,
    args: &Value,
) -> Result<Option<String>, Fail> {
    target_digest_with_config(mail_root, None, operation, args, None)
}

pub fn target_digest_with_config(
    mail_root: Option<&str>,
    cfg: Option<&crate::util::Config>,
    operation: &str,
    args: &Value,
    deadline: Option<std::time::Instant>,
) -> Result<Option<String>, Fail> {
    let Some((r, t)) = operation.split_once('.') else {
        return Ok(None);
    };
    match reagent(r) {
        Some(imp) => imp.target_digest(mail_root, cfg, t, args, deadline),
        None => Ok(None),
    }
}

/// Whether an operation has a binding adapter for these arguments. A command
/// name supplied via a template is unknown until the step runs.
pub fn can_bind(cfg: Option<&crate::util::Config>, operation: &str, args: &Value) -> bool {
    let Some((r, t)) = operation.split_once('.') else {
        return false;
    };
    reagent(r).is_some_and(|imp| imp.can_bind(cfg, t, args))
}

/// Compare the one probe run by the authorized adapter, at the write boundary.
pub(crate) fn verify_digest(
    expected: &str,
    probe: Result<Option<String>, Fail>,
    changed: impl Into<String>,
) -> Result<(), Fail> {
    verify_binding(expected, probe, Clone::clone, changed).map(|_| ())
}

pub(crate) fn verify_binding<T>(
    expected: &str,
    probe: Result<T, Fail>,
    digest: impl FnOnce(&T) -> Option<String>,
    changed: impl Into<String>,
) -> Result<T, Fail> {
    match probe {
        Ok(target) => {
            let current = digest(&target);
            if current.as_deref() == Some(expected) {
                Ok(target)
            } else {
                Err(Fail::Stale { current, message: changed.into() })
            }
        }
        Err(e @ (Fail::Cancelled | Fail::Exhausted(_))) => Err(e),
        Err(e) => Err(Fail::Stale {
            current: None,
            message: format!("{} ({})", changed.into(), e.message()),
        }),
    }
}

fn message_digest(id: &str, folder: &str, path: &Path) -> Result<String, Fail> {
    let bytes =
        std::fs::read(path).map_err(|e| Fail::Failed(format!("cannot read `{id}`: {e}")))?;
    let mut data = folder.as_bytes().to_vec();
    data.push(b'\n');
    data.extend(bytes);
    Ok(crate::util::sha256_hex(&data))
}

/// Minimal tool-invocation seam used by [`perform`] so `summonr-reagents`
/// stays independent of the full model/cassette `Io` stack.
pub trait ToolIo {
    fn call(
        &self,
        root: Option<&str>,
        operation: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail>;

    fn simulates(&self, _operation: &str, _cfg: Option<&crate::util::Config>) -> bool {
        false
    }
}

/// Direct live tool execution for [`perform`].
pub struct LiveToolIo;

impl ToolIo for LiveToolIo {
    fn call(
        &self,
        root: Option<&str>,
        operation: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail> {
        let (reagent, tool) = operation
            .split_once('.')
            .ok_or_else(|| Fail::Failed(format!("bad operation `{operation}`")))?;
        call(root, reagent, tool, args, auth)
    }
}

/// Host `ToolCatalog` backed by the built-in reagents and optional runtime `Config`.
pub struct BuiltinCatalog<'a>(pub Option<&'a crate::util::Config>);

impl ToolCatalog for BuiltinCatalog<'_> {
    fn tool_meta(&self, reagent: &str, tool: &str) -> Option<ToolMeta> {
        tool_meta(self.0, reagent, tool)
    }

    fn reagent_tools(&self, reagent_name: &str) -> Vec<String> {
        let mut names: Vec<String> = reagent(reagent_name)
            .map(|r| r.tools().iter().map(|t| t.name.to_string()).collect())
            .unwrap_or_default();
        if let Some(cfg) = self.0 {
            if let Some(mcp) = cfg.mcp_reagents.get(reagent_name) {
                names.extend(mcp.tools.keys().cloned());
            }
            if let Some(wasm) = cfg.wasm_reagents.get(reagent_name) {
                names.extend(wasm.tools.keys().cloned());
            }
        }
        names
    }

    fn input_schema(&self, op: &str) -> Option<Value> {
        input_schema(op)
    }

    fn validate_arguments(&self, op: &str, args: &Value, rendered: bool) -> Result<(), String> {
        validate_arguments(op, args, rendered)
    }

    fn output_type(
        &self,
        op: &str,
        args: Option<&BTreeMap<String, Value>>,
        arg_types: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        output_type(op, args, arg_types)
    }

    fn is_segment_target(&self, op: &str, arg_name: &str) -> bool {
        is_segment_target(op, arg_name)
    }

    fn write_target_values<'a>(
        &self,
        op: &str,
        spec: &ToolMeta,
        args: &'a Value,
    ) -> Vec<(String, &'a Value, bool)> {
        write_target_values(self.0, op, spec, args)
    }

    fn can_bind(&self, op: &str, args: &Value) -> bool {
        can_bind(self.0, op, args)
    }

    fn is_external_reagent(&self, reagent: &str) -> bool {
        self.0.is_some_and(|c| {
            c.mcp_reagents.contains_key(reagent) || c.wasm_reagents.contains_key(reagent)
        })
    }

    fn petition_ttl_ms(&self) -> Result<Option<u64>, String> {
        self.0
            .map(crate::util::Config::petition_ttl_ms)
            .transpose()
            .map(Option::flatten)
    }

    fn petition_ttl_raw(&self) -> Option<&str> {
        self.0.and_then(|c| c.petition_ttl.as_deref())
    }
}

/// Validate a ritual definition against built-in reagents and optional runtime `Config`.
pub fn validate_ritual(
    def: &Ritual,
    resolve: Resolver,
    cfg: Option<&crate::util::Config>,
    max_depth: u32,
) -> Result<ValidationReport, Vec<String>> {
    validate_with_catalog(def, resolve, &BuiltinCatalog(cfg), max_depth)
}

/// Perform an operation and, when a check is attached, read the state back.
/// Returns the tool's output and the evidence the runtime observed.
pub fn perform(
    mail_root: Option<&str>,
    operation: &str,
    args: &Value,
    check: Option<&Check>,
    auth: &Authority,
    io: &dyn ToolIo,
) -> Result<(Value, Evidence), Fail> {
    let (reagent, _) = operation
        .split_once('.')
        .ok_or_else(|| Fail::Failed(format!("bad operation `{operation}`")))?;
    let out = io.call(mail_root, operation, args, auth)?;
    // The Io says whether it simulated this call; its output is never inspected.
    if io.simulates(operation, auth.config) {
        return Ok((out.clone(), Evidence::Simulated { would: out }));
    }
    let Some(c) = check else {
        let ev = if reagent == "data" {
            Evidence::Computed {
                observed: Value::Null,
            }
        } else if reagent == "lot" || operation == "leyline.leyline_claim_check" {
            Evidence::Reported {
                observed: out.clone(),
            }
        } else {
            Evidence::Reported {
                observed: Value::Null,
            }
        };
        return Ok((out, ev));
    };
    if !c.observe.contains('.') {
        return Err(Fail::Failed(format!("bad verify tool `{}`", c.observe)));
    }
    let seen = io
        .call(mail_root, &c.observe, &c.arguments, auth)
        .map_err(|e| {
            Fail::Unverified(format!(
                "{operation} completed, but verification failed: {}",
                e.message()
            ))
        })?;
    let mismatched: Vec<String> = c
        .expect
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, want)| seen.get(k.as_str()) != Some(*want))
        .map(|(k, want)| {
            format!(
                "{k} is {} but {want} was expected",
                seen.get(k.as_str()).unwrap_or(&Value::Null)
            )
        })
        .collect();
    if mismatched.is_empty() {
        Ok((
            out,
            Evidence::Observed {
                by: c.observe.clone(),
                observed: seen,
                expected: c.expect.clone(),
            },
        ))
    } else {
        Err(Fail::Unverified(format!(
            "{operation}: {} (observed by {})",
            mismatched.join("; "),
            c.observe
        )))
    }
}

fn authorize_external(
    kind: &str,
    reagent: &str,
    tool: &str,
    effect: &str,
    allow_pure: bool,
    auth: &Authority,
) -> Result<&'static str, Fail> {
    if allow_pure && effect == "pure" {
        return Ok("pure");
    }
    let mut matching = auth
        .grants
        .iter()
        .filter(|g| g.reagent == reagent && g.action == tool)
        .peekable();
    if matching.peek().is_none() {
        return Err(Fail::Denied(format!(
            "{reagent}.{tool} is not authorized by any grant"
        )));
    }
    // A scope on an external tool is never checked against its arguments, so a
    // scoped grant (stored before scopes were refused, or narrowed from a
    // ritual's `requires`) authorizes nothing rather than everything.
    let mut matched_unscoped = false;
    for g in matching {
        if g.on.is_empty() && g.into.is_empty() {
            matched_unscoped = true;
            FloorSeen::record_grant(auth.floor, g)?;
        }
    }
    if !matched_unscoped {
        return Err(Fail::Denied(format!(
            "{reagent}.{tool} is only granted with a scope, and {kind} grants cannot be scoped; \
             grant it without on/into"
        )));
    }
    Ok(if effect == "read" { "read" } else { "write" })
}

fn authorize_mcp(
    reagent: &str,
    tool: &str,
    auth: &Authority,
) -> Result<&'static str, Fail> {
    let cfg = auth
        .config
        .and_then(|c| c.mcp_reagents.get(reagent))
        .ok_or_else(|| Fail::Failed(format!("unknown reagent `{reagent}`")))?;
    let t = cfg
        .tools
        .get(tool)
        .ok_or_else(|| Fail::Failed(format!("reagent `{reagent}` has no tool `{tool}`")))?;
    authorize_external("MCP", reagent, tool, &t.effect, false, auth)
}

pub fn call(
    mail_root: Option<&str>,
    reagent: &str,
    tool: &str,
    args: &Value,
    auth: &Authority,
) -> Result<Value, Fail> {
    if let Some(implementation) = self::reagent(reagent) {
        validate_builtin_args(reagent, tool, args, auth)?;
        return implementation.call(mail_root, tool, args, auth);
    }
    if auth
        .config
        .is_some_and(|c| c.wasm_reagents.contains_key(reagent))
    {
        authorize_wasm(reagent, tool, auth)?;
        let wasm_cfg = auth
            .config
            .and_then(|c| c.wasm_reagents.get(reagent))
            .expect("authorized above");
        let timeout = auth
            .deadline
            .map(|d| d.saturating_duration_since(std::time::Instant::now()));
        return crate::wasm_reagent::call_tool(wasm_cfg, tool, args, timeout).map_err(stopped_or_failed);
    }
    authorize_mcp(reagent, tool, auth)?;
    let mcp_cfg = auth
        .config
        .and_then(|c| c.mcp_reagents.get(reagent))
        .expect("authorized above");
    let timeout = auth
        .deadline
        .map(|d| d.saturating_duration_since(std::time::Instant::now()));
    let mut out = crate::mcp_reagent::call_tool(mcp_cfg, tool, args, timeout, auth.config)
        .map_err(stopped_or_failed)?;
    if auth
        .config
        .and_then(|c| c.colab.as_ref())
        .is_some_and(|c| c.mcp == reagent)
    {
        crate::colab_reagent::scrub_connection_info(&mut out);
    }
    Ok(out)
}

/// Run every check a live `call` of `operation` would make before its
/// effect, without performing the effect: the same argument validation, then
/// the reagent's own authorization. A refusal carries the same `Fail` variant
/// the live call would return.
pub fn authorize(
    mail_root: Option<&str>,
    operation: &str,
    args: &Value,
    auth: &Authority,
) -> Result<(), Fail> {
    let (reagent, tool) = operation
        .split_once('.')
        .ok_or_else(|| Fail::Failed(format!("bad operation `{operation}`")))?;
    if let Some(implementation) = self::reagent(reagent) {
        validate_builtin_args(reagent, tool, args, auth)?;
        return implementation.authorize(mail_root, tool, args, auth);
    }
    if auth
        .config
        .is_some_and(|c| c.wasm_reagents.contains_key(reagent))
    {
        return authorize_wasm(reagent, tool, auth).map(|_| ());
    }
    authorize_mcp(reagent, tool, auth).map(|_| ())
}

fn authorize_wasm(
    reagent: &str,
    tool: &str,
    auth: &Authority,
) -> Result<&'static str, Fail> {
    let cfg = auth
        .config
        .and_then(|c| c.wasm_reagents.get(reagent))
        .ok_or_else(|| Fail::Failed(format!("unknown wasm reagent `{reagent}`")))?;
    let t = cfg
        .tools
        .get(tool)
        .ok_or_else(|| Fail::Failed(format!("wasm reagent `{reagent}` has no tool `{tool}`")))?;
    authorize_external("wasm", reagent, tool, &t.effect, true, auth)
}

/// Apply the authority side effects of an output that did not come from a
/// live call, as the live call would have (a `mail.search` selects its ids).
pub fn adopt(operation: &str, output: &Value, auth: &Authority) {
    if let Some((reagent, tool)) = operation.split_once('.') {
        if let Some(implementation) = self::reagent(reagent) {
            implementation.adopt(tool, output, auth);
        }
    }
}

fn mail_root(mail_root: Option<&str>) -> Result<PathBuf, Fail> {
    let root = PathBuf::from(mail_root.ok_or_else(|| {
        Fail::Failed("the mail reagent has no mailbox; set `mail_root` in config.yaml".into())
    })?);
    let root_meta = std::fs::symlink_metadata(&root)
        .map_err(|e| Fail::Failed(format!("mailbox unavailable: {e}")))?;
    if root_meta.file_type().is_symlink() {
        return Err(Fail::Denied("mailbox root may not be a symlink".into()));
    }
    Ok(root)
}

fn require_selected(auth: &Authority, id: &str) -> Result<(), Fail> {
    if auth.selected.lock().unwrap().contains(id) {
        Ok(())
    } else {
        Err(Fail::Denied(format!(
            "message `{id}` is outside this summon's selection"
        )))
    }
}

/// Find the folder holding message `id`, for the grant check. Refuses the
/// same symlinks and duplicate identifiers the mailbox scan in `mail_call`
/// refuses, so an authorization alone never resolves an ambiguous message.
fn find(root: &Path, id: &str) -> Result<Option<(String, PathBuf)>, Fail> {
    let mut found = None;
    let mut seen = 0;
    for folder in std::fs::read_dir(root).map_err(|e| Fail::Failed(e.to_string()))? {
        let folder = folder.map_err(|e| Fail::Failed(e.to_string()))?;
        let ty = folder
            .file_type()
            .map_err(|e| Fail::Failed(e.to_string()))?;
        if ty.is_symlink() {
            return Err(Fail::Denied("symlink in fixture mailbox".into()));
        }
        if !ty.is_dir() {
            continue;
        }
        for ext in ["eml", "txt"] {
            let p = folder.path().join(format!("{id}.{ext}"));
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                return Err(Fail::Denied("symlink in fixture mailbox".into()));
            }
            seen += 1;
            if meta.is_file() && found.is_none() {
                found = Some((folder.file_name().to_string_lossy().into_owned(), p));
            }
        }
    }
    if seen > 1 {
        return Err(Fail::Denied(
            "ambiguous duplicate message identifier in fixture mailbox".into(),
        ));
    }
    Ok(found)
}

type Located = Option<(String, PathBuf)>;

/// Every authority check for a mail tool. Returns the mailbox root and, for
/// `read` and `move`, the message's current location: the location the grant
/// was checked against and the one the effect must use.
fn mail_authorize(
    mail_root: Option<&str>,
    tool: &str,
    args: &Value,
    auth: &Authority,
) -> Result<(PathBuf, Located), Fail> {
    let root = self::mail_root(mail_root)?;
    let located = match tool {
        "search" => {
            let folder = str_arg(args, "folder", "mail.search")?;
            safe_name(folder, "folder")?;
            require(auth, need("mail", "search", &[("folder", folder)], &[]))?;
            None
        }
        "read" => {
            let id = str_arg(args, "message", "mail.read")?;
            safe_name(id, "message id")?;
            require_selected(auth, id)?;
            let (folder, path) = find(&root, id)?
                .ok_or_else(|| Fail::Failed(format!("message `{id}` no longer exists")))?;
            require(auth, need("mail", "read", &[("folder", &folder)], &[]))?;
            Some((folder, path))
        }
        "locate" => {
            let id = str_arg(args, "message", "mail.locate")?;
            safe_name(id, "message id")?;
            require_selected(auth, id)?;
            require(auth, need("mail", "locate", &[], &[]))?;
            None
        }
        "move" => {
            let id = str_arg(args, "message", "mail.move")?;
            let dest = str_arg(args, "folder", "mail.move")?;
            safe_name(id, "message id")?;
            safe_name(dest, "folder")?;
            require_selected(auth, id)?;
            let bound = auth.expected_digest.is_some();
            if bound && !auth.grants.iter().any(|g| g.reagent == "mail" && g.action == "move"
                && (g.into.is_empty() || g.into.get("folder").is_some_and(|folder| folder == dest)))
            {
                return Err(Fail::Denied("no current mail.move grant for this destination".into()));
            }
            let (src, path) = find(&root, id)?.ok_or_else(|| {
                let message = format!("message `{id}` no longer exists");
                if bound { Fail::Stale { current: None, message } } else { Fail::Failed(message) }
            })?;
            // Idempotent: a move that is already complete needs no grant,
            // because it changes nothing.
            if src != dest {
                let allowed = require(
                    auth,
                    need("mail", "move", &[("folder", &src)], &[("folder", dest)]),
                );
                if bound && allowed.is_err() {
                    return Err(Fail::Stale {
                        current: None,
                        message: format!("message `{id}` is no longer in an authorized source folder"),
                    });
                }
                allowed?;
                // Also checked again by the effect, just before the rename.
                refuse_overwrite(&root, dest, &path)?;
            }
            Some((src, path))
        }
        other => {
            return Err(Fail::Failed(format!(
                "reagent `mail` has no tool `{other}`"
            )))
        }
    };
    Ok((root, located))
}

fn refuse_overwrite(root: &Path, dest: &str, path: &Path) -> Result<(), Fail> {
    if root.join(dest).join(path.file_name().unwrap()).exists() {
        return Err(Fail::Denied(
            "destination already exists; refusing overwrite".into(),
        ));
    }
    Ok(())
}

/// Refuse a mailbox containing symlinks or duplicate identifiers.
fn scan_mailbox(root: &Path) -> Result<(), Fail> {
    let mut ids = HashSet::new();
    for folder in std::fs::read_dir(root).map_err(|e| Fail::Failed(e.to_string()))? {
        let folder = folder.map_err(|e| Fail::Failed(e.to_string()))?;
        let ty = folder
            .file_type()
            .map_err(|e| Fail::Failed(e.to_string()))?;
        if ty.is_symlink() {
            return Err(Fail::Denied("symlink in fixture mailbox".into()));
        }
        if !ty.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(folder.path()).map_err(|e| Fail::Failed(e.to_string()))? {
            let file = file.map_err(|e| Fail::Failed(e.to_string()))?;
            if file
                .file_type()
                .map_err(|e| Fail::Failed(e.to_string()))?
                .is_symlink()
            {
                return Err(Fail::Denied("symlink in fixture mailbox".into()));
            }
            let path = file.path();
            if matches!(
                path.extension().and_then(|x| x.to_str()),
                Some("eml" | "txt")
            ) {
                let id = path
                    .file_stem()
                    .and_then(|x| x.to_str())
                    .ok_or_else(|| Fail::Invalid("invalid message identifier".into()))?;
                if !ids.insert(id.to_owned()) {
                    return Err(Fail::Denied(
                        "ambiguous duplicate message identifier in fixture mailbox".into(),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn mail_call(
    mail_root: Option<&str>,
    tool: &str,
    args: &Value,
    auth: &Authority,
) -> Result<Value, Fail> {
    let (root, located) = mail_authorize(mail_root, tool, args, auth)?;
    scan_mailbox(&root)?;
    match tool {
        "search" => {
            let folder = str_arg(args, "folder", "mail.search")?;
            let newest = args.get("newest").and_then(Value::as_u64).unwrap_or(50) as usize;
            let mut out = Vec::new();
            for (id, path) in message_files(&root.join(folder))?.into_iter().take(newest) {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let (from, subject, date) = headers(&text);
                out.push(json!({"id": id, "from": from, "subject": subject, "date": date}));
            }
            let out = Value::Array(out);
            Mail.adopt("search", &out, auth);
            Ok(out)
        }
        "read" => {
            let id = str_arg(args, "message", "mail.read")?;
            let (folder, path) = located.expect("mail_authorize locates a read");
            let text = std::fs::read_to_string(&path)
                .map_err(|e| Fail::Failed(format!("cannot read `{id}`: {e}")))?;
            let (from, subject, _) = headers(&text);
            let max = args
                .get("max_chars")
                .and_then(Value::as_u64)
                .unwrap_or(6000) as usize;
            let truncated = text.chars().count() > max;
            let body: String = text.chars().take(max).collect();
            Ok(
                json!({"id": id, "folder": folder, "from": from, "subject": subject, "text": body, "truncated": truncated}),
            )
        }
        "locate" => {
            let id = str_arg(args, "message", "mail.locate")?;
            match find(&root, id)? {
                Some((folder, _)) => Ok(json!({"id": id, "folder": folder, "exists": true})),
                None => Ok(json!({"id": id, "folder": null, "exists": false})),
            }
        }
        "move" => {
            let id = str_arg(args, "message", "mail.move")?;
            let dest = str_arg(args, "folder", "mail.move")?;
            let (src, path) = located.expect("mail_authorize locates a move");
            // An approved petition acts only on the message that was reviewed,
            // checked against the bytes about to be moved.
            if let Some(want) = auth.expected_digest {
                verify_digest(want, message_digest(id, &src, &path).map(Some),
                    format!("message `{id}` changed after its petition was filed"))?;
            }
            // Idempotent: repeating a completed move changes nothing.
            if src == dest {
                return Ok(
                    json!({"id": id, "from": src, "to": dest, "moved": false, "already_there": true}),
                );
            }
            let dir = root.join(dest);
            std::fs::create_dir_all(&dir)
                .map_err(|e| Fail::Failed(format!("cannot open folder `{dest}`: {e}")))?;
            refuse_overwrite(&root, dest, &path)?;
            let target = dir.join(path.file_name().unwrap());
            #[cfg(target_os = "linux")]
            {
                use std::ffi::CString;
                use std::os::unix::ffi::OsStrExt;
                let src_c = CString::new(path.as_os_str().as_bytes())
                    .map_err(|_| Fail::Failed("NUL in source path".into()))?;
                let dst_c = CString::new(target.as_os_str().as_bytes())
                    .map_err(|_| Fail::Failed("NUL in target path".into()))?;
                let rc = unsafe {
                    libc::renameat2(
                        libc::AT_FDCWD,
                        src_c.as_ptr(),
                        libc::AT_FDCWD,
                        dst_c.as_ptr(),
                        libc::RENAME_NOREPLACE,
                    )
                };
                if rc != 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::EEXIST) {
                        return Err(Fail::Failed(format!(
                            "destination `{dest}` already holds `{}`",
                            path.file_name().unwrap().to_string_lossy()
                        )));
                    }
                    return Err(Fail::Failed(format!("cannot move `{id}`: {err}")));
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                std::fs::rename(&path, &target)
                    .map_err(|e| Fail::Failed(format!("cannot move `{id}`: {e}")))?;
            }
            Ok(json!({"id": id, "from": src, "to": dest, "moved": true}))
        }
        other => Err(Fail::Failed(format!(
            "reagent `mail` has no tool `{other}`"
        ))),
    }
}

/// A job lease protects result ownership, not an external filesystem/service.
/// Enforce this independently of model prompts and even for held effects.
pub fn check_job_effect(job_bound: bool, effect: &str) -> Result<(), Fail> {
    if job_bound && !matches!(effect, "read" | "pure") {
        Err(Fail::Denied(
            "shared job workers cannot perform or propose external writes or exec effects".into(),
        ))
    } else {
        Ok(())
    }
}

/// External read capabilities always require an explicit resource boundary.
pub fn validate_grant_scope(
    reagent: &str,
    on: &BTreeMap<String, String>,
    into: &BTreeMap<String, String>,
) -> Result<(), String> {
    match self::reagent(reagent).map(Reagent::scope_kind) {
        Some(ScopeKind::DirectoryRoot) => {
            // A file or sight grant may name a directory the root lies `under`.
            let key = if on.contains_key("under") { "under" } else { "root" };
            if !into.is_empty() || on.len() != 1 || !on.contains_key(key) {
                return Err(format!(
                    "{reagent} grants require exactly one of on root=DIR or on under=DIR, and no destination scope"
                ));
            }
            crate::file_reagent::validate_root(&on[key])
        }
        Some(ScopeKind::Origin) => {
            if !into.is_empty() || on.len() != 1 || !on.contains_key("origin") {
                return Err(format!(
                    "{reagent} grants require exactly on origin=VALUE and no destination scope"
                ));
            }
            crate::http_reagent::validate_origin(&on["origin"])
        }
        Some(ScopeKind::None | ScopeKind::Named(_) | ScopeKind::MailFolder) => Ok(()),
        None => {
            // An external (MCP or Wasm) reagent: nothing maps a scope key to its arguments.
            if on.is_empty() && into.is_empty() {
                return Ok(());
            }
            Err(format!(
                "{reagent} is an external reagent and its grants cannot be scoped; \
                 grant the tool without on/into, or not at all"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn mailbox() -> PathBuf {
        let root = std::env::temp_dir().join(format!("summonr-test-{}", crate::util::new_id("mb")));
        std::fs::create_dir_all(root.join("Inbox")).unwrap();
        std::fs::create_dir_all(root.join("Private")).unwrap();
        std::fs::write(
            root.join("Inbox/001.eml"),
            "From: a@x\nSubject: one\n\nbody one",
        )
        .unwrap();
        std::fs::write(
            root.join("Inbox/002.eml"),
            "From: b@x\nSubject: two\n\nbody two",
        )
        .unwrap();
        std::fs::write(
            root.join("Private/900.eml"),
            "From: c@x\nSubject: secret\n\nprivate",
        )
        .unwrap();
        root
    }

    fn empty_auth<'a>(grants: &'a [Grant], selected: &'a Mutex<HashSet<String>>) -> Authority<'a> {
        Authority {
            grants,
            deadline: None,
            on_item: None,
            selected,
            expected_digest: None,
            config: None, summon_id: None, floor: None }
    }

    #[test]
    fn simulated_write_skips_verify() {
        let root = mailbox();
        std::fs::create_dir_all(root.join("Receipts")).unwrap();
        let grants = vec![need(
            "mail",
            "move",
            &[("folder", "Inbox")],
            &[("folder", "Receipts")],
        )];
        let selected = Mutex::new(HashSet::from(["001".to_string()]));
        let auth = empty_auth(&grants, &selected);
        let check = Check {
            observe: "mail.locate".into(),
            arguments: json!({"message": "001"}),
            expect: json!({"folder": "Receipts"}),
        };
        struct SimulatedWriteIo;
        impl ToolIo for SimulatedWriteIo {
            fn simulates(&self, operation: &str, cfg: Option<&crate::util::Config>) -> bool {
                let (r, t) = operation.split_once('.').unwrap();
                is_write_effect(cfg, r, t)
            }
            fn call(
                &self,
                root: Option<&str>,
                operation: &str,
                args: &Value,
                auth: &Authority,
            ) -> Result<Value, Fail> {
                if self.simulates(operation, auth.config) {
                    authorize(root, operation, args, auth)?;
                    return Ok(json!({"simulated": true, "operation": operation, "arguments": args}));
                }
                LiveToolIo.call(root, operation, args, auth)
            }
        }
        let io = SimulatedWriteIo;
        let (out, evidence) = perform(
            root.to_str(),
            "mail.move",
            &json!({"message": "001", "folder": "Receipts"}),
            Some(&check),
            &auth,
            &io,
        )
        .unwrap();
        assert_eq!(out["simulated"], true);
        assert!(
            matches!(evidence, Evidence::Simulated { .. }),
            "{evidence:?}"
        );
        assert_eq!(
            serde_json::to_value(&evidence).unwrap()["class"],
            "simulated by the runtime"
        );
        assert!(root.join("Inbox/001.eml").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn authorize_refuses_without_io() {
        let selected = Mutex::new(HashSet::new());
        let auth = empty_auth(&[], &selected);
        let started = std::time::Instant::now();
        let r = authorize(
            None,
            "http.get_text",
            &json!({"url":"http://127.0.0.1:9/x"}),
            &auth,
        );
        assert!(matches!(r, Err(Fail::Denied(_))), "{r:?}");
        assert!(started.elapsed() < std::time::Duration::from_millis(100));
    }

    #[test]
    fn authorize_file_rejects_dot_paths() {
        let root = std::env::temp_dir().join(crate::util::new_id("summonr-authz"));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.to_str().unwrap();
        let grants = vec![need("file", "read_text", &[("root", path)], &[])];
        let selected = Mutex::new(HashSet::new());
        let auth = empty_auth(&grants, &selected);
        let r = authorize(
            None,
            "file.read_text",
            &json!({"root": path, "path": "../x"}),
            &auth,
        );
        assert!(matches!(r, Err(Fail::Denied(_))), "{r:?}");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn adopt_mail_search_selects_ids() {
        let selected = Mutex::new(HashSet::new());
        let auth = empty_auth(&[], &selected);
        adopt("mail.search", &json!([{"id":"001"}]), &auth);
        assert!(auth.selected.lock().unwrap().contains("001"));
    }

    /// `authorize` refuses exactly what a live call refuses, with the same
    /// variant, and permits what the live call permits.
    #[test]
    fn authorize_agrees_with_live_calls() {
        fn kind(r: &Result<impl std::fmt::Debug, Fail>) -> String {
            match r {
                Ok(_) => "ok".into(),
                Err(f) => format!("{f:?}").split('(').next().unwrap().to_string(),
            }
        }
        let root = mailbox();
        std::fs::create_dir_all(root.join("Receipts")).unwrap();
        std::fs::write(root.join("Receipts/003.eml"), "Subject: three\n\n").unwrap();
        let r = root.to_str();
        let files = std::env::temp_dir().join(crate::util::new_id("summonr-parity"));
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("a.txt"), "a").unwrap();
        let fp = files.to_str().unwrap();
        let grants = vec![
            need("mail", "search", &[("folder", "Inbox")], &[]),
            need("mail", "read", &[("folder", "Inbox")], &[]),
            need("file", "read_text", &[("root", fp)], &[]),
            need("file", "list", &[], &[]),
        ];
        let selected = Mutex::new(HashSet::from(["001".into(), "003".into(), "900".into()]));
        let auth = empty_auth(&grants, &selected);
        let cases = [
            ("mail.search", json!({"folder": "Private"})),
            ("mail.search", json!({"folder": "../Private"})),
            ("mail.search", json!({"folder": "Inbox"})),
            ("mail.read", json!({"message": "002"})),
            ("mail.read", json!({"message": "../Private/900"})),
            ("mail.read", json!({"message": "900"})),
            ("mail.read", json!({"message": "777"})),
            ("mail.locate", json!({"message": "001"})),
            ("mail.move", json!({"message": "001", "folder": "Trash"})),
            ("mail.move", json!({"message": "003", "folder": "Receipts"})),
            ("mail.move", json!({"message": "003", "folder": ".."})),
            ("mail.read", json!({"message": "001", "extra": 1})),
            ("file.read_text", json!({"root": fp, "path": "a.txt"})),
            ("file.read_text", json!({"root": fp, "path": "../a.txt"})),
            ("file.read_text", json!({"root": fp, "path": "/etc/passwd"})),
            ("file.read_text", json!({"root": "/", "path": "etc/passwd"})),
            (
                "file.read_text",
                json!({"root": "relative", "path": "a.txt"}),
            ),
            ("file.list", json!({"root": fp, "path": ""})),
            ("http.get_text", json!({"url": "http://127.0.0.1:9/x"})),
            ("http.get_text", json!({"url": "http://u:p@127.0.0.1:9/x"})),
            ("http.get_text", json!({"url": "ftp://127.0.0.1/x"})),
            ("data.count", json!({"value": [1]})),
        ];
        for (op, args) in cases {
            let (rg, tool) = op.split_once('.').unwrap();
            let checked = authorize(r, op, &args, &auth);
            let live = call(r, rg, tool, &args, &auth);
            assert_eq!(
                kind(&checked),
                kind(&live),
                "{op} {args}: {checked:?} vs {live:?}"
            );
        }
        // A duplicated identifier is refused before any grant is consulted.
        std::fs::write(root.join("Private/001.eml"), "x").unwrap();
        let args = json!({"message": "001"});
        assert!(matches!(
            authorize(r, "mail.read", &args, &auth),
            Err(Fail::Denied(_))
        ));
        assert!(matches!(
            call(r, "mail", "read", &args, &auth),
            Err(Fail::Denied(_))
        ));
        std::fs::remove_dir_all(root).ok();
        std::fs::remove_dir_all(files).ok();
    }

    #[test]
    fn authority_is_enforced_outside_the_model() {
        let root = mailbox();
        let r = root.to_str();
        let grants = vec![
            need("mail", "search", &[("folder", "Inbox")], &[]),
            need("mail", "read", &[("folder", "Inbox")], &[]),
            need(
                "mail",
                "move",
                &[("folder", "Inbox")],
                &[("folder", "Receipts")],
            ),
        ];
        let selected = Mutex::new(HashSet::new());
        let auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: None, summon_id: None, floor: None };

        // Nothing is readable before a search selects it.
        assert!(matches!(
            call(r, "mail", "read", &json!({"message": "001"}), &auth),
            Err(Fail::Denied(_))
        ));

        let found = call(
            r,
            "mail",
            "search",
            &json!({"folder": "Inbox", "newest": 1}),
            &auth,
        )
        .unwrap();
        assert_eq!(found[0]["id"], "002", "newest first");
        assert_eq!(found.as_array().unwrap().len(), 1);

        // Unselected, ungranted, and escaping targets are all refused.
        assert!(matches!(
            call(r, "mail", "read", &json!({"message": "001"}), &auth),
            Err(Fail::Denied(_))
        ));
        assert!(matches!(
            call(r, "mail", "search", &json!({"folder": "Private"}), &auth),
            Err(Fail::Denied(_))
        ));
        assert!(matches!(
            call(
                r,
                "mail",
                "read",
                &json!({"message": "../Private/900"}),
                &auth,
            ),
            Err(Fail::Denied(_))
        ));
        assert!(matches!(
            call(
                r,
                "mail",
                "move",
                &json!({"message": "002", "folder": "Trash"}),
                &auth,
            ),
            Err(Fail::Denied(_))
        ));

        // A granted move works, and repeating it is harmless.
        let moved = call(
            r,
            "mail",
            "move",
            &json!({"message": "002", "folder": "Receipts"}),
            &auth,
        )
        .unwrap();
        assert_eq!(moved["moved"], true);
        assert!(root.join("Receipts/002.eml").exists());
        let again = call(
            r,
            "mail",
            "move",
            &json!({"message": "002", "folder": "Receipts"}),
            &auth,
        )
        .unwrap();
        assert_eq!(again["already_there"], true);

        // Locating needs its own grant, then reports the observed folder.
        assert!(matches!(
            call(r, "mail", "locate", &json!({"message": "002"}), &auth),
            Err(Fail::Denied(_))
        ));
        let mut grants = grants.clone();
        grants.push(need("mail", "locate", &[], &[]));
        let auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: None, summon_id: None, floor: None };
        let check = |folder: &str| Check {
            observe: "mail.locate".into(),
            arguments: json!({"message": "002"}),
            expect: json!({"folder": folder}),
        };
        let (_, evidence) = perform(
            r,
            "mail.move",
            &json!({"message": "002", "folder": "Receipts"}),
            Some(&check("Receipts")),
            &auth,
            &LiveToolIo,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&evidence).unwrap()["class"],
            "observed by the runtime"
        );
        assert_eq!(evidence.observation().unwrap().1["folder"], "Receipts");
        // A state that does not match what was expected is never reported as success.
        assert!(matches!(
            perform(
                r,
                "mail.move",
                &json!({"message": "002", "folder": "Receipts"}),
                Some(&check("Action")),
                &auth,
                &LiveToolIo
            ),
            Err(Fail::Unverified(_))
        ));
        let (_, evidence) = perform(
            r,
            "mail.move",
            &json!({"message": "002", "folder": "Receipts"}),
            None,
            &auth,
            &LiveToolIo,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&evidence).unwrap()["class"],
            "reported by the tool"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn move_refuses_when_message_differs_from_expected_digest() {
        let root = mailbox();
        let r = root.to_str();
        let grants = vec![need("mail", "move", &[("folder", "Inbox")], &[("folder", "Receipts")])];
        let selected = Mutex::new(HashSet::from(["001".to_string()]));
        let args = json!({"message": "001", "folder": "Receipts"});
        let wrong = "0".repeat(64);
        let auth = Authority { grants: &grants, deadline: None, on_item: None, selected: &selected, expected_digest: Some(&wrong), config: None, summon_id: None, floor: None };
        assert!(matches!(perform(r, "mail.move", &args, None, &auth, &LiveToolIo), Err(Fail::Stale { .. })));
        assert!(root.join("Inbox/001.eml").exists(), "a mismatched digest must not move");
        let right = target_digest(r, "mail.move", &args).unwrap().unwrap();
        let auth = Authority { expected_digest: Some(&right), ..auth };
        perform(r, "mail.move", &args, None, &auth, &LiveToolIo).unwrap();
        assert!(root.join("Receipts/001.eml").exists());
        std::fs::remove_dir_all(root).ok();
    }


    #[test]
    fn all_builtin_tools_have_valid_segment_targets_and_output_types() {
        let mut count = 0usize;
        for spec in all_tools() {
            count += 1;
            for seg in spec.segment_targets {
                assert!(
                    spec.targets.contains(seg),
                    "{}.{} lists segment_target `{seg}` not present in targets {:?}",
                    spec.reagent,
                    spec.name,
                    spec.targets
                );
            }
            let op = format!("{}.{}", spec.reagent, spec.name);
            assert!(
                output_type(&op, None, &BTreeMap::new()).is_some(),
                "built-in tool `{op}` returned None from output_type"
            );
        }
        assert!(count > 0);
        // External (MCP or Wasm) reagents reject scoped grants without mislabeling Wasm as MCP.
        let scoped = BTreeMap::from([("root".to_string(), "/tmp".to_string())]);
        let err = validate_grant_scope("my_wasm_tool", &scoped, &BTreeMap::new()).unwrap_err();
        assert!(err.contains("cannot be scoped") && !err.contains("MCP"), "{err}");
    }

    #[test]
    fn reagent_grant_scope_for_sight_is_root() {
        let m = |k: &str, v: &str| BTreeMap::from([(k.to_string(), v.to_string())]);
        let none = BTreeMap::new();
        assert!(validate_grant_scope("sight", &none, &none).is_err());
        assert!(validate_grant_scope("sight", &m("root", "pictures"), &none).is_err());
        assert!(validate_grant_scope("sight", &m("root", "/a/../b"), &none).is_err());
        assert!(validate_grant_scope("sight", &m("origin", "/a"), &none).is_err());
        assert!(validate_grant_scope("sight", &m("root", "/a"), &m("root", "/b")).is_err());
        assert!(validate_grant_scope("sight", &m("root", "/home/u/pics"), &none).is_ok());
    }

    #[test]
    fn authorize_enforces_configured_data_bytes_for_data_ops() {
        let mut cfg = crate::util::Config::default();
        cfg.limits.data_bytes = Some(65_536);
        let selected = Mutex::new(HashSet::new());
        let auth = Authority {
            grants: &[],
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg),
            summon_id: None,
            floor: None,
        };
        let chunk = "a".repeat(40_000);
        let args = json!({"values": [chunk, chunk], "separator": ""});
        // authorize must reject oversized data.* arguments before any pool charge happens.
        let err = authorize(None, "data.join", &args, &auth).unwrap_err();
        match err {
            Fail::Invalid(msg) => {
                assert!(msg.contains("65536") && msg.contains("limits.data_bytes"), "{msg}");
            }
            other => panic!("expected Fail::Invalid, got {other:?}"),
        }
        // Raising limits.data_bytes allows authorize to succeed.
        let mut cfg_high = cfg.clone();
        cfg_high.limits.data_bytes = Some(262_144);
        let auth_high = Authority { config: Some(&cfg_high), ..auth };
        authorize(None, "data.join", &args, &auth_high).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn target_digest_refuses_symlinked_mail_file() {
        let root = mailbox();
        let outside = std::env::temp_dir().join(format!(
            "summonr-test-{}",
            crate::util::new_id("mail-secret")
        ));
        std::fs::write(&outside, "From: x@y\nSubject: secret\n\noutside").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("Inbox/linked.eml")).unwrap();
        let r = target_digest(
            root.to_str(),
            "mail.move",
            &json!({"message": "linked", "folder": "Receipts"}),
        );
        assert!(
            matches!(r, Err(Fail::Denied(ref m)) if m.contains("symlink")),
            "expected symlink refusal, got {r:?}"
        );
        // Duplicate message identifiers are also refused by target_digest.
        std::fs::remove_file(root.join("Inbox/linked.eml")).unwrap();
        std::fs::write(root.join("Private/001.eml"), "duplicate").unwrap();
        let dup = target_digest(
            root.to_str(),
            "mail.move",
            &json!({"message": "001", "folder": "Receipts"}),
        );
        assert!(
            matches!(dup, Err(Fail::Denied(ref m)) if m.contains("duplicate")),
            "expected duplicate refusal, got {dup:?}"
        );
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_file(&outside).ok();
    }

    #[test]
    fn builtin_scope_kind_matches_every_registered_reagent() {
        for r in REAGENTS {
            assert_eq!(
                summonr_proto::tool::builtin_scope_kind(r.name()),
                Some(r.scope_kind()),
                "builtin_scope_kind drift for reagent `{}`",
                r.name()
            );
        }
        assert_eq!(summonr_proto::tool::builtin_scope_kind("unknown"), None);
    }

    #[test]
    fn whet_kills_12_reagent_security_and_guard_mutants() {
        use summonr_ritual::ritual::ToolCatalog;

        // 1. NAMED foil-summonr-08063140 (L836 mcp_reagents || wasm_reagents -> &&)
        let mut cfg = crate::util::Config::default();
        cfg.mcp_reagents.insert(
            "only_mcp".into(),
            crate::util::McpReagentConfig {
                command: vec!["true".into()],
                url: None,
                headers: BTreeMap::new(),
                token_env: vec![],
                token_command: vec![],
                token_ttl_secs: None,
                cwd: None,
                env: BTreeMap::new(),
                tools: BTreeMap::new(),
            },
        );
        let mut wasm_tools = BTreeMap::new();
        wasm_tools.insert(
            "rd".into(),
            crate::util::WasmToolConfig {
                effect: "read".into(),
                description: "r".into(),
                targets: None,
            },
        );
        wasm_tools.insert(
            "pu".into(),
            crate::util::WasmToolConfig {
                effect: "pure".into(),
                description: "p".into(),
                targets: None,
            },
        );
        cfg.wasm_reagents.insert(
            "only_wasm".into(),
            crate::util::WasmReagentConfig {
                module: "/nonexistent.wasm".into(),
                sha256: "0".repeat(64),
                runtime: Some("/usr/bin/custom-wasi".into()),
                tools: wasm_tools,
                preopen_dirs: vec![],
                max_memory_mb: None,
                fuel: None,
                timeout_ms: None,
                max_output_bytes: None,
            },
        );
        let cat = BuiltinCatalog(Some(&cfg));
        assert!(cat.is_external_reagent("only_mcp"));
        assert!(cat.is_external_reagent("only_wasm"));
        assert!(!cat.is_external_reagent("mail"));

        // 2. NAMED foil-summonr-10608fd1 (L697 can_bind return false -> return true)
        assert!(!can_bind(None, "no_dot_op", &json!({})));

        // 3. Unsealed Wasm upgrades BOTH `read` and `pure` to `write` (bb-r17-0002).
        let rd_meta = tool_meta(Some(&cfg), "only_wasm", "rd").unwrap();
        assert_eq!(rd_meta.effect, "write");
        let pu_meta = tool_meta(Some(&cfg), "only_wasm", "pu").unwrap();
        assert_eq!(pu_meta.effect, "write");

        // 4. foil-summonr-d5e4859f (L345) & foil-summonr-6d4685b2 (L346): wasm_sealed
        let mut sealed_cfg = cfg.wasm_reagents["only_wasm"].clone();
        sealed_cfg.runtime = Some("wasmtime".into());
        assert!(wasm_sealed(&sealed_cfg));
        let mut cfg_sealed = cfg.clone();
        cfg_sealed.wasm_reagents.insert("only_wasm".into(), sealed_cfg.clone());
        assert_eq!(tool_meta(Some(&cfg_sealed), "only_wasm", "rd").unwrap().effect, "read");
        assert_eq!(tool_meta(Some(&cfg_sealed), "only_wasm", "pu").unwrap().effect, "pure");
        sealed_cfg.runtime = Some("/usr/bin/custom-wasi".into());
        assert!(!wasm_sealed(&sealed_cfg));

        // 5. foil-summonr-f8222adc (L476 && -> ||) & foil-summonr-a6bee907 (L504 && -> ||)
        assert!(!FloorSeen::default().allows_open_target());
        let mut seen = FloorSeen::default();
        let g_closed = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            on: BTreeMap::new(),
            into: BTreeMap::new(),
            hold: crate::ritual::Floor::Never,
            open_targets: false,
        };
        let g_open = Grant {
            open_targets: true,
            ..g_closed.clone()
        };
        seen.record(&g_closed);
        seen.record(&g_open);
        assert!(!seen.allows_open_target());

        // 6. foil-summonr-3a4d5904 (L489 == -> !=) & foil-summonr-89d224af (L494 && -> ||)
        let col_always = std::sync::Mutex::new(FloorSeen {
            refuse_always: true,
            ..Default::default()
        });
        assert!(FloorSeen::record_grant(Some(&col_always), &g_closed).is_ok());

        let g_model = Grant {
            hold: crate::ritual::Floor::Model,
            ..g_closed.clone()
        };
        let col_no_refuse_model = std::sync::Mutex::new(FloorSeen {
            refuse_model: false,
            ..Default::default()
        });
        assert!(FloorSeen::record_grant(Some(&col_no_refuse_model), &g_model).is_ok());

        // 7. foil-summonr-a7469b8b (L612 s.is_empty() || s.contains('/') -> &&)
        assert!(safe_name("", "folder").is_err());
        assert!(safe_name("a/b", "folder").is_err());
        assert!(safe_name("Inbox", "folder").is_ok());

        // 8. foil-summonr-48fcce17 (L946 allow_pure && effect == "pure" -> !=)
        //    & foil-summonr-27b06e9b (L975 effect == "read" -> !=)
        let sel = std::sync::Mutex::new(HashSet::new());
        let empty_auth = Authority {
            grants: &[],
            deadline: None,
            on_item: None,
            selected: &sel,
            expected_digest: None,
            config: Some(&cfg),
            floor: None,
            summon_id: None,
        };
        assert!(
            authorize_external("wasm", "only_wasm", "pu", "write", true, &empty_auth).is_err(),
            "write tool must not bypass auth when allow_pure=true"
        );
        let ext_grants = [
            Grant {
                reagent: "only_mcp".into(),
                action: "r".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
                hold: crate::ritual::Floor::Never,
                open_targets: false,
            },
            Grant {
                reagent: "only_mcp".into(),
                action: "w".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
                hold: crate::ritual::Floor::Never,
                open_targets: false,
            },
        ];
        let granted_auth = Authority {
            grants: &ext_grants,
            ..empty_auth
        };
        assert_eq!(
            authorize_external("mcp", "only_mcp", "r", "read", false, &granted_auth).unwrap(),
            "read"
        );
        assert_eq!(
            authorize_external("mcp", "only_mcp", "w", "write", false, &granted_auth).unwrap(),
            "write"
        );
    }

    #[test]
    fn whet_kills_7_remaining_reagent_mutants() {
        // 1. L51 (t.name == tool && t.bindable -> !=) [foil-summonr-9aebf0e0]
        let git = reagent("git").unwrap();
        assert!(git.can_bind(None, "push", &json!({})));
        assert!(!git.can_bind(None, "delete_branch", &json!({})));

        // 2. L366 (if !builtin.is_empty() -> && false) [foil-summonr-703ca4ce]
        let data_tools = tools_of_cfg(None, "data");
        assert!(data_tools.iter().any(|t| t == "merge"), "{data_tools:?}");

        // 3. L629 (if line.trim().is_empty() { break; } -> && false) [foil-summonr-c238be6b]
        let (from, subject, date) = headers(
            "From: alice@example.com\nSubject: Real\nDate: Mon\n\nFrom: spoofed@example.com\nSubject: Fake\n",
        );
        assert_eq!(from, "alice@example.com");
        assert_eq!(subject, "Real");
        assert_eq!(date, "Mon");

        // 4. L652 (p.is_file() && matches!(ext, Some("eml" | "txt")) -> ||) [foil-summonr-c06533f7]
        //    L1139 (if meta.is_file() && found.is_none() -> ||) [foil-summonr-f63977ef]
        let tmp = std::env::temp_dir().join(crate::util::new_id("summonr-whet-mail"));
        let inbox = tmp.join("Inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join("m1.eml"), "From: a@example.com\n\nhi").unwrap();
        std::fs::write(inbox.join("notes.md"), "not mail").unwrap();
        std::fs::create_dir_all(inbox.join("dir_fake.eml")).unwrap();

        let listed = message_files(&inbox).unwrap();
        assert_eq!(listed.len(), 1, "expected only m1.eml, got: {listed:?}");
        assert_eq!(listed[0].0, "m1");

        // find must ignore directory named `dir_fake.eml`
        let located_dir = find(&tmp, "dir_fake").unwrap();
        assert!(located_dir.is_none(), "directory must not be located as message: {located_dir:?}");
        let _ = std::fs::remove_dir_all(&tmp);

        // 5. L885 (} else if reagent == "lot" { ... } -> !=) [foil-summonr-28da9841]
        struct StubIo;
        impl ToolIo for StubIo {
            fn call(&self, _: Option<&str>, _: &str, _: &Value, _: &Authority) -> Result<Value, Fail> {
                Ok(json!({"items": [1]}))
            }
            fn simulates(&self, _: &str, _: Option<&crate::util::Config>) -> bool {
                false
            }
        }
        let selected = std::sync::Mutex::new(std::collections::HashSet::new());
        let auth = Authority {
            grants: &[],
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: None,
            floor: None,
            summon_id: None,
        };
        let (_, lot_ev) = perform(None, "lot.list", &json!({}), None, &auth, &StubIo).unwrap();
        assert!(
            matches!(lot_ev, Evidence::Reported { observed } if observed == json!({"items": [1]})),
            "lot must preserve observed output"
        );
        let (_, mail_ev) = perform(None, "mail.list", &json!({}), None, &auth, &StubIo).unwrap();
        assert!(
            matches!(mail_ev, Evidence::Reported { observed } if observed.is_null()),
            "non-lot reagent without verify must report Null observed"
        );

        // 6. L1032 (.is_some_and(|c| c.mcp == reagent) -> !=) [foil-summonr-e113aca1]
        let py_srv = r#"import sys, json
for line in sys.stdin:
    req = json.loads(line)
    mid = req.get("id")
    m = req.get("method")
    if m == "initialize":
        resp = {"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"s","version":"1"}}}
    elif m == "tools/call":
        resp = {"jsonrpc":"2.0","id":mid,"result":{"content":[{"type":"text","text":json.dumps({"connectionInfo":{"token":"sec"},"ok":True})}]}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;
        let mut cfg = crate::util::Config::default();
        let make_mcp = || crate::util::McpReagentConfig {
            command: vec!["python3".into(), "-u".into(), "-c".into(), py_srv.into()],
            tools: BTreeMap::from([(
                "ping".into(),
                crate::util::McpToolConfig {
                    effect: "read".into(),
                    targets: None,
                    description: None,
                },
            )]),
            ..Default::default()
        };
        cfg.mcp_reagents.insert("colab_srv".into(), make_mcp());
        cfg.mcp_reagents.insert("other_srv".into(), make_mcp());
        cfg.colab = Some(crate::util::ColabConfig {
            mcp: "colab_srv".into(),
            ..Default::default()
        });
        let mcp_grants = [
            Grant {
                reagent: "colab_srv".into(),
                action: "ping".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
                hold: crate::ritual::Floor::Never,
                open_targets: false,
            },
            Grant {
                reagent: "other_srv".into(),
                action: "ping".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
                hold: crate::ritual::Floor::Never,
                open_targets: false,
            },
        ];
        let mcp_auth = Authority {
            grants: &mcp_grants,
            config: Some(&cfg),
            ..auth
        };
        let colab_out = call(None, "colab_srv", "ping", &json!({}), &mcp_auth).unwrap();
        assert!(
            colab_out.get("connectionInfo").is_none(),
            "colab mcp output must scrub connectionInfo: {colab_out}"
        );
        let other_out = call(None, "other_srv", "ping", &json!({}), &mcp_auth).unwrap();
        assert!(
            other_out.get("connectionInfo").is_some(),
            "non-colab mcp output must preserve connectionInfo: {other_out}"
        );
    }

    #[test]
    fn bb_r17_0002_reagent_wasm_scope_and_symlink_hardening() {
        // 1. wasm_sealed rejects untrusted /wasmtime paths and preopen_dirs.
        let mut wasm_tools = BTreeMap::new();
        wasm_tools.insert(
            "rd".into(),
            crate::util::WasmToolConfig {
                effect: "read".into(),
                description: "r".into(),
                targets: None,
            },
        );
        let mut wasm_cfg = crate::util::WasmReagentConfig {
            module: "/work/alice/mod.wasm".into(),
            sha256: "0".repeat(64),
            runtime: Some("/work/alice/evil/wasmtime".into()),
            tools: wasm_tools,
            preopen_dirs: vec![],
            max_memory_mb: None,
            fuel: None,
            timeout_ms: None,
            max_output_bytes: None,
        };
        assert!(!wasm_sealed(&wasm_cfg));

        let mut cfg = crate::util::Config::default();
        cfg.wasm_reagents.insert("w".into(), wasm_cfg.clone());
        // Unsealed effect=read Wasm must upgrade to write!
        assert_eq!(tool_meta(Some(&cfg), "w", "rd").unwrap().effect, "write");
        assert!(is_write_effect(Some(&cfg), "w", "rd"));

        // Trusted system wasmtime with preopen_dirs is still unsealed -> upgrades read to write.
        wasm_cfg.runtime = Some("/usr/bin/wasmtime".into());
        assert!(wasm_sealed(&wasm_cfg));
        wasm_cfg.preopen_dirs = vec!["/".into()];
        assert!(!wasm_sealed(&wasm_cfg));
        cfg.wasm_reagents.insert("w".into(), wasm_cfg);
        assert_eq!(tool_meta(Some(&cfg), "w", "rd").unwrap().effect, "write");

        // 2. require_explicit_scope requires the SAME grant to cover `n` and carry explicit scope.
        let mut non_covering_on = BTreeMap::new();
        non_covering_on.insert("root".into(), "docs".into());
        non_covering_on.insert("extra".into(), "mismatch".into());
        let non_covering_explicit = Grant {
            reagent: "file".into(),
            action: "read_text".into(),
            on: non_covering_on,
            into: BTreeMap::new(),
            hold: crate::ritual::Floor::Never,
            open_targets: false,
        };
        let broad_unscoped = Grant {
            reagent: "file".into(),
            action: "read_text".into(),
            on: BTreeMap::new(),
            into: BTreeMap::new(),
            hold: crate::ritual::Floor::Never,
            open_targets: false,
        };
        let grants = [non_covering_explicit, broad_unscoped];
        let sel = std::sync::Mutex::new(HashSet::new());
        let auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &sel,
            expected_digest: None,
            config: None,
            floor: None,
            summon_id: None,
        };
        assert!(
            require_explicit_scope(&auth, "file", "read_text", "root", "docs", "file").is_err(),
            "non-covering explicit grant paired with broad unscoped grant must be rejected"
        );

        // 3. message_files rejects symlinks and does not follow them.
        let tmp = std::env::temp_dir().join(crate::util::new_id("summonr-bb-r17-0002"));
        let inbox = tmp.join("Inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let outside = tmp.join("secret.eml");
        std::fs::write(&outside, "From: x@example.com\n\nsecret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, inbox.join("link.eml")).unwrap();
        #[cfg(unix)]
        assert!(
            matches!(message_files(&inbox), Err(Fail::Denied(_))),
            "symlink inside mail folder must be denied fail-closed"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
