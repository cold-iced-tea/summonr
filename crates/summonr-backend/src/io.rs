//! The seam between the executor and the outside world. Every model call and
//! tool call a summon makes goes through `Io`, so a run can be wrapped
//! (recorded, replayed, simulated) without the executor knowing.

use crate::backend;
use crate::cassette::{self, Cassette, Entry};
use crate::reagent;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub trait Io: Send + Sync {
    /// One model call made by step `step`.
    fn chat(
        &self,
        base_url: &str,
        model: &str,
        step: &str,
        req: backend::ChatReq,
    ) -> Result<backend::ChatResp, String>;

    /// One tool call, `operation` being `reagent.tool`.
    fn call(
        &self,
        root: Option<&str>,
        operation: &str,
        args: &Value,
        auth: &reagent::Authority,
    ) -> Result<Value, reagent::Fail>;

    /// True when this `Io` never reaches a backend, so the run must not
    /// either (no unload, no drift fingerprint).
    fn offline(&self) -> bool {
        false
    }

    /// True when this mode suppresses the real effect. It may report a
    /// simulated write or refuse an exec operation. This depends on the
    /// tool's declared effect, never on its output.
    fn simulates(&self, _operation: &str, _cfg: Option<&crate::util::Config>) -> bool {
        false
    }

    /// True when model answers come from a drill script, so no model is
    /// loaded and none needs releasing.
    fn scripted(&self) -> bool {
        false
    }
}

macro_rules! impl_tool_io {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl summonr_reagents::reagent::ToolIo for $ty {
                fn call(
                    &self,
                    root: Option<&str>,
                    operation: &str,
                    args: &Value,
                    auth: &reagent::Authority,
                ) -> Result<Value, reagent::Fail> {
                    Io::call(self, root, operation, args, auth)
                }

                fn simulates(&self, operation: &str, cfg: Option<&crate::util::Config>) -> bool {
                    Io::simulates(self, operation, cfg)
                }
            }
        )+
    };
}

impl_tool_io!(Live, Gated, Scripted, Recording, Replay);

impl summonr_reagents::reagent::ToolIo for &dyn Io {
    fn call(
        &self,
        root: Option<&str>,
        operation: &str,
        args: &Value,
        auth: &reagent::Authority,
    ) -> Result<Value, reagent::Fail> {
        (**self).call(root, operation, args, auth)
    }

    fn simulates(&self, operation: &str, cfg: Option<&crate::util::Config>) -> bool {
        (**self).simulates(operation, cfg)
    }
}

/// The real backends and reagents.
pub struct Live;

#[cfg(test)]
thread_local! {
    static FILE_PROBES: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};
}

impl Io for Live {
    fn chat(
        &self,
        base_url: &str,
        model: &str,
        _step: &str,
        req: backend::ChatReq,
    ) -> Result<backend::ChatResp, String> {
        backend::chat(base_url, model, req)
    }

    fn call(
        &self,
        root: Option<&str>,
        operation: &str,
        args: &Value,
        auth: &reagent::Authority,
    ) -> Result<Value, reagent::Fail> {
        let (reagent, tool) = operation
            .split_once('.')
            .ok_or_else(|| reagent::Fail::Failed(format!("bad operation `{operation}`")))?;
        #[cfg(test)]
        if matches!(reagent, "file" | "sight") {
            FILE_PROBES.set(FILE_PROBES.get() + 1);
        }
        reagent::call(root, reagent, tool, args, auth)
    }
}

/// Effect-gating policy applied by [`Gated`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Writes are authorized and answered with what they would do, never
    /// performed. Reads, pure tools and model calls pass through. Simulated
    /// writes and refused exec operations never reach the inner `Io`, so they
    /// are neither recorded nor looked up in a cassette.
    Simulate,
    /// A sandboxed drill can perform local writes and exec operations against
    /// temporary copies. A replay still refuses exec, and remote writes are
    /// simulated as in an ordinary drill.
    Sandboxed,
    /// A draft drill's seal: nothing outside the run is touched. Built-in pure
    /// `data.*` operations are computed; every other operation (reads included,
    /// whatever its grants) is refused before it reaches a reagent, and a model
    /// call is answered only by a drill script, never a backend.
    Sealed,
}

/// Wraps another `Io` with an effect-gating [`Gate`] policy.
pub struct Gated {
    policy: Gate,
    inner: Arc<dyn Io>,
}

impl Gated {
    pub fn simulate(inner: Arc<dyn Io>) -> Self {
        Self { policy: Gate::Simulate, inner }
    }

    pub fn sandboxed(inner: Arc<dyn Io>) -> Self {
        Self { policy: Gate::Sandboxed, inner }
    }

    pub fn sealed(inner: Arc<dyn Io>) -> Self {
        Self { policy: Gate::Sealed, inner }
    }

    /// The ONLY operations permitted to execute in a sandboxed drill until
    /// OS-level confinement lands (see `summonr-team briefs/sandbox-os-confinement.md`).
    /// `data.*` are pure built-ins; `file.*` are descriptor-relative and confined
    /// to the sandbox's disposable copies (and refuse `.git` admin paths).
    /// Every other operation (`cmd.*`, `trial.*`, `git.*`, external reagents, etc.)
    /// is refused fail-closed.
    pub fn sandbox_admits(operation: &str) -> bool {
        Self::sealed_admits(operation)
            || matches!(
                operation,
                "file.walk"
                    | "file.read_text"
                    | "file.read_json"
                    | "file.stat"
                    | "file.list"
                    | "file.write_text"
                    | "file.append_jsonl"
                    | "file.delete"
            )
    }

    /// Only the built-in `data` reagent's pure tools; never a configured
    /// reagent that calls itself pure.
    pub fn sealed_admits(operation: &str) -> bool {
        operation
            .split_once('.')
            .filter(|(r, _)| *r == "data")
            .and_then(|(r, t)| reagent::tool_meta(None, r, t))
            .is_some_and(|t| t.effect == "pure")
    }
}

impl Io for Gated {
    fn offline(&self) -> bool {
        self.policy == Gate::Sealed || self.inner.offline()
    }

    fn scripted(&self) -> bool {
        self.inner.scripted()
    }

    fn simulates(&self, operation: &str, cfg: Option<&crate::util::Config>) -> bool {
        match self.policy {
            Gate::Simulate => is_write(cfg, operation),
            Gate::Sandboxed => !Self::sandbox_admits(operation),
            // Every operation but a pure `data` one is suppressed, so the
            // executor files no petition, takes no fence and charges no price.
            Gate::Sealed => !Self::sealed_admits(operation),
        }
    }

    fn chat(
        &self,
        base_url: &str,
        model: &str,
        step: &str,
        req: backend::ChatReq,
    ) -> Result<backend::ChatResp, String> {
        if self.policy == Gate::Sealed && !self.inner.scripted() {
            return Err(format!(
                "draft drill: model step `{step}` has no scripted answer, and a draft never calls a model"
            ));
        }
        self.inner.chat(base_url, model, step, req)
    }

    fn call(
        &self,
        root: Option<&str>,
        operation: &str,
        args: &Value,
        auth: &reagent::Authority,
    ) -> Result<Value, reagent::Fail> {
        if self.policy == Gate::Sandboxed && !Self::sandbox_admits(operation) {
            return Err(reagent::Fail::Denied(format!(
                "sandboxed drill: `{operation}` is refused; a sandboxed drill only allows pure `data.*` and sandbox-confined `file.*` operations until OS-level confinement lands (see summonr-team briefs/sandbox-os-confinement.md)"
            )));
        }
        if !self.simulates(operation, auth.config) {
            return self.inner.call(root, operation, args, auth);
        }
        if self.policy == Gate::Sealed {
            return Err(reagent::Fail::Denied(format!(
                "draft drill: `{operation}` is refused; a draft touches nothing outside the run, so only data operations run"
            )));
        }
        simulated_call(root, operation, args, auth)
    }
}

/// Answers model calls from a drill's script, by step id in call order, and
/// passes tool calls to `tools` (a replay or live reads). It never reaches a
/// model backend.
pub struct Scripted {
    answers: Mutex<HashMap<String, VecDeque<Value>>>,
    /// Served for a step once its listed answers run out.
    defaults: HashMap<String, Value>,
    missed: Mutex<Vec<String>>,
    tools: Arc<dyn Io>,
}

impl Scripted {
    pub fn new(answers: BTreeMap<String, Vec<Value>>, tools: Arc<dyn Io>) -> Self {
        Scripted {
            answers: Mutex::new(answers.into_iter().map(|(k, v)| (k, v.into())).collect()),
            defaults: HashMap::new(),
            missed: Mutex::new(Vec::new()),
            tools,
        }
    }

    pub fn with_defaults(mut self, defaults: BTreeMap<String, Value>) -> Self {
        self.defaults = defaults.into_iter().collect();
        self
    }

    /// Steps with answers left over, and how many, sorted by step.
    pub fn unused(&self) -> Vec<(String, usize)> {
        let mut left: Vec<(String, usize)> = self
            .answers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, q)| !q.is_empty())
            .map(|(k, q)| (k.clone(), q.len()))
            .collect();
        left.sort();
        left
    }

    /// Steps that asked for an answer the script did not have, in order.
    pub fn missed(&self) -> Vec<String> {
        self.missed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Io for Scripted {
    fn offline(&self) -> bool {
        self.tools.offline()
    }

    fn scripted(&self) -> bool {
        true
    }

    fn simulates(&self, operation: &str, cfg: Option<&crate::util::Config>) -> bool {
        self.tools.simulates(operation, cfg)
    }

    fn chat(
        &self,
        _base_url: &str,
        _model: &str,
        step: &str,
        _req: backend::ChatReq,
    ) -> Result<backend::ChatResp, String> {
        let key = step.rsplit(['/', '>']).next().unwrap_or(step);
        let answer = self
            .answers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(key)
            .and_then(VecDeque::pop_front)
            .or_else(|| self.defaults.get(key).cloned());
        let Some(answer) = answer else {
            self.missed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(key.to_string());
            return Err(format!("drill gave no answer for model step `{key}`"));
        };
        let content = match answer {
            Value::Object(m) if m.len() == 1 && m.get("error").is_some_and(Value::is_string) => {
                return Err(m["error"].as_str().unwrap_or_default().to_string())
            }
            Value::String(s) => s,
            other => other.to_string(),
        };
        Ok(backend::ChatResp::basic(
            content,
            serde_json::json!({"backend": "scripted", "step": step}),
            "exact",
        ))
    }

    fn call(
        &self,
        root: Option<&str>,
        operation: &str,
        args: &Value,
        auth: &reagent::Authority,
    ) -> Result<Value, reagent::Fail> {
        self.tools.call(root, operation, args, auth)
    }
}

/// For effect gating, treat everything except known reads and pure tools as a
/// write. Exec also gets an explicit refusal before any simulated result.
fn is_write(cfg: Option<&crate::util::Config>, operation: &str) -> bool {
    !matches!(effect(cfg, operation), Some("read" | "pure"))
}

/// A known tool whose effect is pure: computed from its arguments alone, so
/// it is never recorded and a replay computes it live, metered as live.
fn is_pure(cfg: Option<&crate::util::Config>, operation: &str) -> bool {
    effect(cfg, operation) == Some("pure")
}

fn is_exec(cfg: Option<&crate::util::Config>, operation: &str) -> bool {
    effect(cfg, operation) == Some(reagent::EXEC_EFFECT)
}

fn refuse_exec(operation: &str, auth: &reagent::Authority) -> Result<(), reagent::Fail> {
    if is_exec(auth.config, operation) {
        return Err(reagent::Fail::Failed("not simulated: exec effect".into()));
    }
    Ok(())
}

fn simulated_call(
    root: Option<&str>,
    operation: &str,
    args: &Value,
    auth: &reagent::Authority,
) -> Result<Value, reagent::Fail> {
    reagent::authorize(root, operation, args, auth)?;
    refuse_exec(operation, auth)?;
    Ok(serde_json::json!({"simulated": true, "operation": operation, "arguments": args}))
}

/// The one effect classification the executor also uses.
fn effect(cfg: Option<&crate::util::Config>, operation: &str) -> Option<&'static str> {
    operation
        .split_once('.')
        .and_then(|(r, t)| reagent::tool_meta(cfg, r, t))
        .map(|t| t.effect)
}

/// Wraps another `Io`, appending every model success and every tool call that
/// is not pure to a cassette that is saved after each entry, so a killed run
/// leaves a usable file.
pub struct Recording {
    inner: Arc<dyn Io>,
    /// The cassette's directory, resolved once when recording began; every
    /// save is relative to this handle.
    dir: crate::pinned_dir::PinnedDir,
    name: std::ffi::OsString,
    cassette: Mutex<Cassette>,
    record_error: Mutex<Option<String>>,
}

impl Recording {
    /// Pin `path`'s parent directory, then [`Recording::new_in`].
    pub fn new(inner: Arc<dyn Io>, path: PathBuf) -> Result<Self, String> {
        let (dir, name) = crate::pinned_dir::PinnedDir::parent_of(&path)
            .map_err(|e| format!("cannot record to {}: {e}", path.display()))?;
        Self::new_in(inner, dir, name)
    }

    /// Saves the empty cassette at once, so an unwritable path fails before
    /// any step runs. An existing file is replaced only if it is a regular
    /// cassette file (never a symlink or non-regular file). Every later save
    /// goes through `dir`'s handle, never back through its path.
    pub fn new_in(
        inner: Arc<dyn Io>,
        dir: crate::pinned_dir::PinnedDir,
        name: std::ffi::OsString,
    ) -> Result<Self, String> {
        use crate::pinned_dir::EntryKind;
        use std::io::Write;
        let cassette = Cassette::default();
        let path = dir.display_path(&name);
        match dir.entry_kind(&name) {
            Ok(Some(EntryKind::File)) => {
                cassette::load_in(&dir, &name).map_err(|e| {
                    format!("will not record over a file that is not a cassette: {e}")
                })?;
                cassette::save_in(&dir, &name, &cassette).map_err(|e| format!("cannot record to {e}"))?;
            }
            Ok(Some(_)) => {
                return Err(format!(
                    "will not record over a symlink or non-regular file: {}",
                    path.display()
                ));
            }
            Ok(None) => {
                // Create the new cassette with O_CREAT | O_EXCL | O_NOFOLLOW
                // relative to the pinned directory.
                let body = serde_json::to_vec_pretty(&cassette).map_err(|e| e.to_string())?;
                let mut f = dir
                    .create_new(&name, 0o600)
                    .map_err(|e| format!("cannot record to {}: {e}", path.display()))?;
                f.write_all(&body)
                    .and_then(|()| f.sync_all())
                    .map_err(|e| {
                        let _ = dir.unlink(&name);
                        format!("cannot record to {}: {e}", path.display())
                    })?;
            }
            Err(e) => {
                return Err(format!("cannot record to {}: {e}", path.display()));
            }
        }
        Ok(Recording {
            inner,
            dir,
            name,
            cassette: Mutex::new(cassette),
            record_error: Mutex::new(None),
        })
    }

    /// Last cassette persistence error encountered during recording, if any.
    pub fn record_error(&self) -> Option<String> {
        self.record_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Append and save under one lock so file order matches call order.
    fn append(&self, entry: Entry) -> Result<(), String> {
        let mut c = self
            .cassette
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        c.entries.push(entry);
        cassette::save_in(&self.dir, &self.name, &c).map_err(|e| format!("cassette could not be saved: {e}"))
    }
}

impl Io for Recording {
    fn offline(&self) -> bool {
        self.inner.offline()
    }

    fn scripted(&self) -> bool {
        self.inner.scripted()
    }

    fn chat(
        &self,
        base_url: &str,
        model: &str,
        step: &str,
        req: backend::ChatReq,
    ) -> Result<backend::ChatResp, String> {
        let hash = cassette::model_hash_v2(step, model, &req);
        let result = self.inner.chat(base_url, model, step, req);
        match &result {
            Ok(resp) => {
                self.append(Entry::Model {
                    step: step.to_string(),
                    model: model.to_string(),
                    request_hash: hash,
                    payload: resp.payload.clone(),
                    content: resp.content.clone(),
                    prompt_tokens: resp.prompt_tokens,
                    output_tokens: resp.output_tokens,
                    status: Some("ok".into()),
                    error: None,
                })?;
            }
            Err(err) => {
                self.append(Entry::Model {
                    step: step.to_string(),
                    model: model.to_string(),
                    request_hash: hash,
                    payload: Value::Null,
                    content: String::new(),
                    prompt_tokens: 0,
                    output_tokens: 0,
                    status: Some("error".into()),
                    error: Some(err.clone()),
                })?;
            }
        }
        result
    }

    fn call(
        &self,
        root: Option<&str>,
        operation: &str,
        args: &Value,
        auth: &reagent::Authority,
    ) -> Result<Value, reagent::Fail> {
        if is_pure(auth.config, operation) {
            return self.inner.call(root, operation, args, auth);
        }
        let result = self.inner.call(root, operation, args, auth);
        let (output, error) = match &result {
            Ok(v) => (Some(v.clone()), None),
            Err(e) => (None, Some(cassette::RecordedError::from_fail(e))),
        };
        if let Err(err) = self.append(Entry::Tool {
            operation: operation.to_string(),
            request_hash: cassette::tool_hash_with_root(root, operation, args),
            arguments: args.clone(),
            output,
            error,
        }) {
            *self
                .record_error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(err);
        }
        result
    }
}

/// Answers model calls and replayable tool calls from a cassette. Exec
/// operations are refused. Tool calls are authorized first, so a
/// recording never widens authority. Entries are matched by request hash,
/// first in first out. Pure tools are computed live, through the same
/// metering a live run applies, and any recorded entry for them is ignored.
/// The core always wraps a replay in `Gated::simulate`, so writes are never looked up.
pub struct Replay {
    version: u32,
    queues: Mutex<HashMap<String, VecDeque<Entry>>>,
}

impl Replay {
    pub fn new(cassette: Cassette) -> Self {
        let version = cassette.cassette_version;
        let mut queues: HashMap<String, VecDeque<Entry>> = HashMap::new();
        for entry in cassette.entries {
            let key = match &entry {
                Entry::Model { request_hash, .. } | Entry::Tool { request_hash, .. } => {
                    request_hash.clone()
                }
            };
            queues.entry(key).or_default().push_back(entry);
        }
        Replay {
            version,
            queues: Mutex::new(queues),
        }
    }

    pub fn load(path: &std::path::Path) -> Result<Self, cassette::LoadError> {
        cassette::load(path).map(Self::new)
    }

    pub fn parse(path: &std::path::Path, text: &str) -> Result<Self, cassette::LoadError> {
        cassette::parse_str(path, text).map(Self::new)
    }

    fn pop(&self, hash: &str) -> Option<Entry> {
        self.queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(hash)?
            .pop_front()
    }

    /// Recorded model calls and read tool calls that were never consumed
    /// during this replay, grouped by step id (or operation name) and count.
    /// Recorded writes (always simulated on replay) and pure tools (computed
    /// live on replay) are excluded.
    pub fn unused_entries(&self, cfg: Option<&crate::util::Config>) -> BTreeMap<String, usize> {
        let queues = self
            .queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for q in queues.values() {
            for entry in q {
                match entry {
                    Entry::Model { step, .. } => {
                        *counts.entry(step.clone()).or_default() += 1;
                    }
                    Entry::Tool { operation, .. }
                        if !is_write(cfg, operation) && !is_pure(cfg, operation) =>
                    {
                        *counts.entry(operation.clone()).or_default() += 1;
                    }
                    Entry::Tool { .. } => {}
                }
            }
        }
        counts
    }
}

pub fn format_unused_warning(unused: &BTreeMap<String, usize>) -> String {
    let total: usize = unused.values().sum();
    let noun = if total == 1 { "entry" } else { "entries" };
    let list: Vec<String> = unused
        .iter()
        .map(|(step, count)| format!("{step} ({count})"))
        .collect();
    format!(
        "replay did not use {total} recorded {noun}: {}",
        list.join(", ")
    )
}

impl Io for Replay {
    fn offline(&self) -> bool {
        true
    }

    fn simulates(&self, operation: &str, cfg: Option<&crate::util::Config>) -> bool {
        is_exec(cfg, operation)
    }

    fn chat(
        &self,
        _base_url: &str,
        model: &str,
        step: &str,
        req: backend::ChatReq,
    ) -> Result<backend::ChatResp, String> {
        let hash = if self.version == cassette::CASSETTE_VERSION_V1 {
            cassette::model_hash(model, &req)
        } else {
            cassette::model_hash_v2(step, model, &req)
        };
        match self.pop(&hash) {
            Some(Entry::Model {
                error: Some(err), ..
            }) => Err(err),
            Some(Entry::Model {
                payload,
                content,
                prompt_tokens,
                output_tokens,
                error: None,
                ..
            }) => {
                // A matching key includes the resolved declaration, so the
                // current prompt mode is also the recorded prompt mode.
                let attunement = backend::split_model(model).ok()
                    .and_then(|(provider, label)| backend::attunement_for(provider, label));
                let schema_carried = if req.schema.is_some()
                    && attunement.and_then(|level| level.schema) == Some(crate::util::SchemaMode::Prompt)
                {
                    "prompt"
                } else {
                    "none"
                };
                let mut resp = backend::ChatResp::basic(content, payload, "exact");
                resp.prompt_tokens = prompt_tokens;
                resp.output_tokens = output_tokens;
                resp.schema_carried = schema_carried;
                Ok(resp)
            }
            _ => Err(format!(
                "no recording for model step `{step}` (request {}); re-record the cassette",
                crate::util::short_hash(&hash, 12)
            )),
        }
    }

    fn call(
        &self,
        root: Option<&str>,
        operation: &str,
        args: &Value,
        auth: &reagent::Authority,
    ) -> Result<Value, reagent::Fail> {
        if is_pure(auth.config, operation) {
            return Live.call(root, operation, args, auth);
        }
        reagent::authorize(root, operation, args, auth)?;
        refuse_exec(operation, auth)?;
        let hash = cassette::tool_hash_with_root(root, operation, args);
        match self.pop(&hash) {
            Some(Entry::Tool {
                output: Some(output),
                error: None,
                ..
            }) => {
                reagent::adopt(operation, &output, auth);
                Ok(output)
            }
            Some(Entry::Tool {
                error: Some(error), ..
            }) => Err(error.to_fail()),
            _ => Err(reagent::Fail::Failed(format!(
                "no recording for {operation} (request {}); re-record the cassette",
                crate::util::short_hash(&hash, 12)
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ChatReq;
    use serde_json::json;
    use std::collections::{BTreeMap, HashSet};
    use std::sync::{Arc, Mutex};

    #[test]
    fn live_delegates_to_mock_backend_and_data_reagent() {
        let schema = json!({"type":"object","properties":{"folder":{"enum":["Receipts","Action","abstain"]}}});
        let settings = BTreeMap::new();
        let req = ChatReq {
            model: "mock/keyword",
            system: "classify",
            user: "your receipt",
            schema: Some(&schema),
            schema_order: None,
            settings: &settings,
            timeout: None,
            max_output_tokens: None,
            provider_output_tokens: None,
            context_window: None,
            images: &[],
            resident: false,
        };
        let resp = Live
            .chat("http://unused", "mock/keyword", "s", req)
            .unwrap();
        assert!(resp.content.contains("Receipts"), "{}", resp.content);

        let selected = Mutex::new(HashSet::new());
        let auth = reagent::Authority {
            grants: &[],
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: None, summon_id: None, floor: None };
        let out = Live
            .call(None, "data.count", &json!({"value":[1,2]}), &auth)
            .unwrap();
        assert_eq!(out, json!(2));
    }

    fn chat_req<'a>(
        user: &'a str,
        schema: &'a Value,
        settings: &'a BTreeMap<String, Value>,
    ) -> ChatReq<'a> {
        ChatReq {
            model: "mock/keyword",
            system: "classify",
            user,
            schema: Some(schema),
            schema_order: None,
            settings,
            timeout: None,
            max_output_tokens: None,
            provider_output_tokens: None,
            context_window: None,
            images: &[],
            resident: false,
        }
    }

    #[test]
    fn recording_saves_after_each_entry_and_skips_pure_operations() {
        let dir = std::env::temp_dir().join(format!("rec-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.json");
        let rec = Recording::new(Arc::new(Live), path.clone()).unwrap();
        let selected = Mutex::new(HashSet::new());
        let auth = reagent::Authority {
            grants: &[],
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: None, summon_id: None, floor: None };
        let schema = json!({"type":"object"});
        let settings = BTreeMap::new();
        rec.chat(
            "u",
            "mock/keyword",
            "a",
            chat_req("one", &schema, &settings),
        )
        .unwrap();
        assert_eq!(crate::cassette::load(&path).unwrap().entries.len(), 1);
        rec.chat(
            "u",
            "mock/keyword",
            "b",
            chat_req("two", &schema, &settings),
        )
        .unwrap();
        assert_eq!(crate::cassette::load(&path).unwrap().entries.len(), 2);
        let n = rec
            .call(None, "data.count", &json!({"value":[1,2]}), &auth)
            .unwrap();
        assert_eq!(n, json!(2));
        assert_eq!(crate::cassette::load(&path).unwrap().entries.len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn p1_recording_keeps_writing_its_pinned_directory_after_a_parent_symlink_swap() {
        let t = summonr_test_support::TempDir::new("rec-swap");
        let base = std::fs::canonicalize(&*t).unwrap();
        let (lab, victim) = (base.join("lab"), base.join("victim"));
        std::fs::create_dir_all(lab.join("out")).unwrap();
        std::fs::create_dir_all(victim.join("out")).unwrap();
        // A file the core's user can write, outside the scoped directory.
        std::fs::write(victim.join("out/c.json"), "owner data").unwrap();

        // Recording is set up (and its path checked) against lab/out ...
        let rec = Recording::new(Arc::new(Live), lab.join("out/c.json")).unwrap();
        // ... then a parent is swapped for a symlink to the victim mid-run.
        std::fs::rename(&lab, base.join("lab-moved")).unwrap();
        std::os::unix::fs::symlink(&victim, &lab).unwrap();

        let schema = json!({"type":"object"});
        let settings = BTreeMap::new();
        rec.chat("u", "mock/keyword", "a", chat_req("one", &schema, &settings))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(victim.join("out/c.json")).unwrap(),
            "owner data",
            "the next cassette save followed the swapped-in symlink"
        );
        assert_eq!(
            crate::cassette::load(&base.join("lab-moved/out/c.json")).unwrap().entries.len(),
            1,
            "the save lands in the directory that was checked"
        );
    }

    #[test]
    fn recording_replaces_only_a_cassette() {
        let dir = std::env::temp_dir().join(format!("rec-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let notes = dir.join("notes.txt");
        std::fs::write(&notes, "keep me").unwrap();
        assert!(Recording::new(Arc::new(Live), notes.clone()).is_err());
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), "keep me");
        let path = dir.join("c.json");
        crate::cassette::save(
            &path,
            &Cassette {
                entries: vec![tool_entry("mail.search", json!({}), json!([]))],
                ..Cassette::default()
            },
        )
        .unwrap();
        Recording::new(Arc::new(Live), path.clone()).unwrap();
        assert!(crate::cassette::load(&path).unwrap().entries.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn replay_computes_pure_operations_live_and_metered() {
        let args = json!({"value":[1,2,3]});
        // A stale recorded answer for a pure operation is ignored.
        let replay = Replay::new(Cassette {
            entries: vec![tool_entry("data.count", args.clone(), json!(99))],
            ..Cassette::default()
        });
        let selected = Mutex::new(HashSet::new());
        let out = replay
            .call(None, "data.count", &args, &auth_with(&[], &selected))
            .unwrap();
        assert_eq!(out, json!(3));
        let charged = std::sync::atomic::AtomicUsize::new(0);
        let on_item = || {
            if charged.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 2 {
                Err(reagent::Fail::Exhausted("items".into()))
            } else {
                Ok(())
            }
        };
        let auth = reagent::Authority {
            grants: &[],
            deadline: None,
            on_item: Some(&on_item),
            selected: &selected,
            expected_digest: None,
            config: None, summon_id: None, floor: None };
        let map = json!({"values":[1,2,3],"operation":"data.arithmetic",
            "arguments":{"left":"${item}","right":2,"operator":"multiply"}});
        let r = replay.call(None, "data.map", &map, &auth);
        assert!(matches!(r, Err(reagent::Fail::Exhausted(_))), "{r:?}");
        assert_eq!(charged.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[test]
    fn recording_to_a_missing_directory_fails_at_construction() {
        let path = std::env::temp_dir()
            .join(format!("nope-{}", crate::util::new_id("t")))
            .join("c.json");
        assert!(Recording::new(Arc::new(Live), path).is_err());
    }

    #[test]
    fn a_later_save_failure_surfaces_from_call() {
        let dir = std::env::temp_dir().join(format!("rec-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.json");
        let rec = Recording::new(Arc::new(Live), path.clone()).unwrap();
        // Removing the parent directory makes the next cassette save fail.
        std::fs::remove_dir_all(&dir).unwrap();
        let selected = Mutex::new(HashSet::new());
        let auth = reagent::Authority {
            grants: &[],
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: None, summon_id: None, floor: None };
        // An ungranted read is refused: the denial must never be discarded,
        // and the cassette save failure is surfaced via record_error().
        match rec.call(
            None,
            "http.get_text",
            &json!({"url":"http://127.0.0.1:9/x"}),
            &auth,
        ) {
            Err(reagent::Fail::Denied(_)) => {}
            other => panic!("expected preserved denial, got {other:?}"),
        }
        let rec_err = rec.record_error().expect("save failure must be recorded");
        assert!(rec_err.starts_with("cassette could not be saved"), "{rec_err}");
    }

    fn auth_with<'a>(
        grants: &'a [crate::ritual::Grant],
        selected: &'a Mutex<HashSet<String>>,
    ) -> reagent::Authority<'a> {
        reagent::Authority {
            grants,
            deadline: None,
            on_item: None,
            selected,
            expected_digest: None,
            config: None, summon_id: None, floor: None }
    }

    fn tool_entry_with_root(root: Option<&str>, op: &str, args: Value, output: Value) -> Entry {
        Entry::Tool {
            operation: op.into(),
            request_hash: cassette::tool_hash_with_root(root, op, &args),
            arguments: args,
            output: Some(output),
            error: None,
        }
    }

    fn tool_entry(op: &str, args: Value, output: Value) -> Entry {
        tool_entry_with_root(None, op, args, output)
    }

    #[test]
    fn replay_read_digest_never_calls_live_files() {
        let root = std::env::temp_dir().join(crate::util::new_id("replay"));
        let root = root.to_str().unwrap();
        let args = json!({"root":root,"path":"a"});
        let grants = [reagent::need("file", "read_text", &[("root", root)], &[])];
        let selected = Mutex::new(HashSet::new());
        let auth = auth_with(&grants, &selected);
        let replay = Replay::new(Cassette {
            entries: vec![tool_entry(
                "file.read_text",
                args.clone(),
                json!({"text":"recorded"}),
            )],
            ..Default::default()
        });
        FILE_PROBES.set(0);
        let out = replay.call(None, "file.read_text", &args, &auth).unwrap();
        assert_eq!(
            cassette::read_digest("file.read_text", &out),
            Some(crate::util::sha256_hex(b"recorded"))
        );
        assert_eq!(
            cassette::read_digest("file.read_json", &json!({"value":1})),
            None
        );
        assert_eq!(FILE_PROBES.get(), 0);
        let _ = Live.call(None, "file.read_text", &args, &auth);
        assert_eq!(FILE_PROBES.get(), 1);
    }

    #[test]
    fn replay_refuses_ungranted_tool_even_when_recorded() {
        let args = json!({"url":"http://127.0.0.1:9/x"});
        let c = Cassette {
            entries: vec![tool_entry(
                "http.get_text",
                args.clone(),
                json!({"text":"hi"}),
            )],
            ..Cassette::default()
        };
        let replay = Replay::new(c);
        let selected = Mutex::new(HashSet::new());
        let r = replay.call(None, "http.get_text", &args, &auth_with(&[], &selected));
        assert!(matches!(r, Err(reagent::Fail::Denied(_))), "{r:?}");
    }

    #[test]
    fn replay_miss_names_step_and_hash() {
        let schema = json!({"type":"object"});
        let settings = BTreeMap::new();
        let mk = |user| ChatReq {
            model: "mock/keyword",
            system: "s",
            user,
            schema: Some(&schema),
            schema_order: None,
            settings: &settings,
            timeout: None,
            max_output_tokens: None,
            provider_output_tokens: None,
            context_window: None,
            images: &[],
            resident: false,
        };
        let hash = cassette::model_hash_v2("classify", "mock/keyword", &mk("original"));
        let c = Cassette {
            entries: vec![Entry::Model {
                step: "classify".into(),
                model: "mock/keyword".into(),
                request_hash: hash,
                payload: json!({"p":1}),
                content: "{\"a\":1}".into(),
                prompt_tokens: 7,
                output_tokens: 3,
                status: Some("ok".into()),
                error: None,
            }],
            ..Cassette::default()
        };
        let replay = Replay::new(c);
        let ok = replay
            .chat("http://unused", "mock/keyword", "classify", mk("original"))
            .unwrap();
        assert_eq!(ok.content, "{\"a\":1}");
        assert_eq!((ok.prompt_tokens, ok.output_tokens), (7, 3));
        assert_eq!(ok.token_confidence, "exact");
        // FIFO: the single entry is consumed.
        assert!(replay
            .chat("http://unused", "mock/keyword", "classify", mk("original"))
            .is_err());
        let err = replay
            .chat("http://unused", "mock/keyword", "classify", mk("changed"))
            .err()
            .unwrap();
        assert!(err.contains("`classify`"), "{err}");
        let h = err
            .split("(request ")
            .nth(1)
            .unwrap()
            .split(')')
            .next()
            .unwrap();
        assert_eq!(h.len(), 12);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()), "{err}");
    }

    #[test]
    fn replayed_search_selects_ids() {
        let root = std::env::temp_dir().join(crate::util::new_id("summonr-replay"));
        std::fs::create_dir_all(root.join("Inbox")).unwrap();
        std::fs::write(
            root.join("Inbox/001.eml"),
            "From: a@x\nSubject: one\n\nbody",
        )
        .unwrap();
        let rootstr = root.to_str().unwrap();
        let grants = vec![
            reagent::need("mail", "search", &[("folder", "Inbox")], &[]),
            reagent::need("mail", "read", &[("folder", "Inbox")], &[]),
        ];
        let search = json!({"folder":"Inbox"});
        let read = json!({"message":"001"});
        let c = Cassette {
            entries: vec![
                tool_entry_with_root(Some(rootstr), "mail.search", search.clone(), json!([{"id":"001"}])),
                tool_entry_with_root(Some(rootstr), "mail.read", read.clone(), json!({"id":"001","body":"body"})),
            ],
            ..Cassette::default()
        };
        let replay = Replay::new(c);
        let selected = Mutex::new(HashSet::new());
        let auth = auth_with(&grants, &selected);
        // Not yet selected: refused even though recorded.
        assert!(replay
            .call(Some(rootstr), "mail.read", &read, &auth)
            .is_err());
        replay
            .call(Some(rootstr), "mail.search", &search, &auth)
            .unwrap();
        assert!(selected.lock().unwrap().contains("001"));
        replay
            .call(Some(rootstr), "mail.read", &read, &auth)
            .unwrap();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn replayed_denied_error_stays_denied() {
        let args = json!({"url":"http://127.0.0.1:9/x"});
        let c = Cassette {
            entries: vec![Entry::Tool {
                operation: "http.get_text".into(),
                request_hash: cassette::tool_hash("http.get_text", &args),
                arguments: args.clone(),
                output: None,
                error: Some(cassette::RecordedError {
                    kind: cassette::ErrorKind::Denied,
                    message: "nope".into(),
                }),
            }],
            ..Cassette::default()
        };
        let grants = vec![reagent::need(
            "http",
            "get_text",
            &[("origin", "http://127.0.0.1:9")],
            &[],
        )];
        let selected = Mutex::new(HashSet::new());
        let r = Replay::new(c).call(None, "http.get_text", &args, &auth_with(&grants, &selected));
        assert!(
            matches!(r, Err(reagent::Fail::Denied(ref m)) if m == "nope"),
            "{r:?}"
        );
    }

    fn move_fixture() -> (PathBuf, Vec<crate::ritual::Grant>) {
        let root = std::env::temp_dir().join(crate::util::new_id("summonr-sim"));
        std::fs::create_dir_all(root.join("Inbox")).unwrap();
        std::fs::create_dir_all(root.join("Receipts")).unwrap();
        std::fs::write(
            root.join("Inbox/001.eml"),
            "From: a@x\nSubject: one\n\nbody",
        )
        .unwrap();
        let grants = vec![reagent::need(
            "mail",
            "move",
            &[("folder", "Inbox")],
            &[("folder", "Receipts")],
        )];
        (root, grants)
    }

    #[test]
    fn simulate_never_writes() {
        let (root, grants) = move_fixture();
        let selected = Mutex::new(HashSet::from(["001".to_string()]));
        let auth = auth_with(&grants, &selected);
        let sim = Gated::simulate(Arc::new(Live));
        let args = json!({"message":"001","folder":"Receipts"});
        let out = sim.call(root.to_str(), "mail.move", &args, &auth).unwrap();
        assert_eq!(out["simulated"], true);
        assert!(sim.simulates("mail.move", None));
        assert!(!sim.simulates("mail.read", None));
        assert!(!sim.simulates("data.count", None));
        assert!(root.join("Inbox/001.eml").exists());
        assert!(!root.join("Receipts/001.eml").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn simulate_still_authorizes() {
        let (root, grants) = move_fixture();
        let selected = Mutex::new(HashSet::from(["001".to_string()]));
        let auth = auth_with(&grants, &selected);
        let sim = Gated::simulate(Arc::new(Live));
        let r = sim.call(
            root.to_str(),
            "mail.move",
            &json!({"message":"001","folder":"Private"}),
            &auth,
        );
        assert!(matches!(r, Err(reagent::Fail::Denied(_))), "{r:?}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn simulate_never_performs_a_configured_mcp_write() {
        // The server command would leave a marker if it were ever started.
        let dir = std::env::temp_dir().join(crate::util::new_id("summonr-sim-mcp"));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("started");
        let mut cfg = crate::util::Config::default();
        cfg.mcp_reagents.insert(
            "ext".into(),
            crate::util::McpReagentConfig {
                command: vec!["touch".into(), marker.to_string_lossy().into_owned()],
                tools: [(
                    "send".to_string(),
                    crate::util::McpToolConfig { effect: "write".into(), description: None, targets: None },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
        );
        let grants = vec![crate::ritual::Grant {
            reagent: "ext".into(),
            action: "send".into(),
            on: Default::default(),
            into: Default::default(),
            ..Default::default()
        }];
        let selected = Mutex::new(HashSet::new());
        let mut auth = auth_with(&grants, &selected);
        auth.config = Some(&cfg);
        let sim = Gated::simulate(Arc::new(Live));
        assert!(sim.simulates("ext.send", Some(&cfg)));
        let out = sim.call(None, "ext.send", &json!({"to": "x"}), &auth).unwrap();
        assert_eq!(out["simulated"], true);
        assert!(!marker.exists(), "the MCP server was started");
        // Without a configuration nothing is known about it: fail closed.
        assert!(sim.simulates("ext.send", None));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn simulate_delegates_reads_unknowns_and_offline() {
        let selected = Mutex::new(HashSet::new());
        let auth = auth_with(&[], &selected);
        let sim = Gated::simulate(Arc::new(Live));
        let out = sim
            .call(None, "data.count", &json!({"value":[1,2]}), &auth)
            .unwrap();
        assert_ne!(out["simulated"], true);
        assert!(sim.call(None, "nosuch.tool", &json!({}), &auth).is_err());
        // Unknown is never guessed to be harmless.
        assert!(sim.simulates("nosuch.tool", None));
        assert!(!sim.offline());
        assert!(Gated::simulate(Arc::new(Replay::new(Cassette::default()))).offline());
    }

    fn scripted_req<'a>(schema: &'a Value, settings: &'a BTreeMap<String, Value>) -> ChatReq<'a> {
        ChatReq {
            model: "m",
            system: "s",
            user: "u",
            schema: Some(schema),
            schema_order: None,
            settings,
            timeout: None,
            max_output_tokens: None,
            provider_output_tokens: None,
            context_window: None,
            images: &[],
            resident: false,
        }
    }

    #[test]
    fn scripted_answers_by_step_and_tracks_leftovers() {
        let schema = json!({"type":"object"});
        let settings = BTreeMap::new();
        let answers = BTreeMap::from([
            (
                "a".to_string(),
                vec![json!({"x": 1}), json!("raw text"), json!({"error": "down"})],
            ),
            ("b".to_string(), vec![json!(true)]),
        ]);
        let s = Scripted::new(answers, Arc::new(Replay::new(Cassette::default())));
        assert!(s.offline());
        let r = s
            .chat("u", "ollama/m", "a", scripted_req(&schema, &settings))
            .unwrap();
        assert_eq!(r.content, r#"{"x":1}"#);
        assert_eq!((r.prompt_tokens, r.output_tokens), (0, 0));
        assert_eq!(r.token_confidence, "exact");
        assert_eq!(r.payload, json!({"backend":"scripted","step":"a"}));
        let r = s
            .chat("u", "ollama/m", "a", scripted_req(&schema, &settings))
            .unwrap();
        assert_eq!(r.content, "raw text");
        let e = s
            .chat("u", "ollama/m", "a", scripted_req(&schema, &settings))
            .err()
            .unwrap();
        assert_eq!(e, "down");
        let e = s
            .chat("u", "ollama/m", "a", scripted_req(&schema, &settings))
            .err()
            .unwrap();
        assert_eq!(e, "drill gave no answer for model step `a`");
        assert_eq!(s.missed(), vec!["a".to_string()]);
        assert_eq!(s.unused(), vec![("b".to_string(), 1)]);
        // A default answer serves every call after the listed ones run out.
        let d = Scripted::new(BTreeMap::from([("a".to_string(), vec![json!("first")])]), Arc::new(Live))
            .with_defaults(BTreeMap::from([("a".to_string(), json!("again"))]));
        for want in ["first", "again", "again"] {
            let r = d.chat("u", "ollama/m", "a", scripted_req(&schema, &settings)).unwrap();
            assert_eq!(r.content, want);
        }
        assert!(d.missed().is_empty() && d.unused().is_empty());
        assert!(!Scripted::new(BTreeMap::new(), Arc::new(Live)).offline());
        let sim = Gated::simulate(Arc::new(Scripted::new(BTreeMap::new(), Arc::new(Live))));
        assert!(sim.scripted() && !sim.offline());
        assert!(!Gated::simulate(Arc::new(Live)).scripted());
    }

    #[test]
    fn sealed_computes_only_data_and_never_calls_a_model() {
        let dir = std::env::temp_dir().join(format!("sealed-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("secret.txt"), "owner-secret").unwrap();
        let root = dir.to_str().unwrap();
        let grants: Vec<_> = ["read_text", "write_text"]
            .into_iter()
            .map(|a| reagent::need("file", a, &[("root", root)], &[]))
            .collect();
        let selected = Mutex::new(HashSet::new());
        let auth = auth_with(&grants, &selected);
        // The control: these grants let a live read through.
        let live = Live.call(None, "file.read_text", &json!({"root": root, "path": "secret.txt"}), &auth).unwrap();
        assert!(live.to_string().contains("owner-secret"), "{live}");
        // Even with a covering grant, a read and a write are refused.
        let sealed = Gated::sealed(Arc::new(Live));
        let read = sealed.call(None, "file.read_text", &json!({"root": root, "path": "secret.txt"}), &auth);
        assert!(matches!(read, Err(reagent::Fail::Denied(_))), "{read:?}");
        let write = sealed.call(None, "file.write_text", &json!({"root": root, "path": "new.txt", "text": "x"}), &auth);
        assert!(matches!(write, Err(reagent::Fail::Denied(_))), "{write:?}");
        assert!(!dir.join("new.txt").exists());
        assert!(sealed.simulates("file.read_text", None) && sealed.simulates("cmd.read", None));
        assert!(sealed.simulates("nosuch.tool", None));
        // Pure data runs.
        assert!(!sealed.simulates("data.count", None));
        assert_eq!(sealed.call(None, "data.count", &json!({"value": [1, 2]}), &auth).unwrap(), json!(2));
        // An unscripted inner never reaches a backend.
        let schema = json!({"type": "object"});
        let settings = BTreeMap::new();
        let e = sealed.chat("http://127.0.0.1:9", "ollama/m", "a", scripted_req(&schema, &settings)).err().unwrap();
        assert!(e.contains("never calls a model"), "{e}");
        assert!(sealed.offline());
        // A scripted inner answers and forwards simulates() from its tools.
        let script = Scripted::new(
            BTreeMap::from([("a".to_string(), vec![json!("hi")])]),
            Arc::new(Gated::sealed(Arc::new(Live))),
        );
        assert!(script.offline());
        assert!(script.simulates("file.read_text", None));
        assert!(!script.simulates("data.count", None));
        let sealed = Gated::sealed(Arc::new(script));
        assert!(sealed.scripted());
        assert_eq!(sealed.chat("u", "ollama/m", "a", scripted_req(&schema, &settings)).unwrap().content, "hi");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_flags() {
        assert!(!Live.offline());
        assert!(Replay::new(Cassette::default()).offline());
    }

    #[test]
    fn recording_captures_failed_model_attempts_and_replays_in_order() {
        let dir = std::env::temp_dir().join(format!("rec-fail-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fail.json");

        let answers = BTreeMap::from([(
            "ask".to_string(),
            vec![json!({"error": "transient timeout"}), json!("recovered")],
        )]);
        let scripted = Arc::new(Scripted::new(answers, Arc::new(Live)));
        let rec = Recording::new(scripted, path.clone()).unwrap();
        let settings = BTreeMap::new();
        let req = || ChatReq {
            model: "m",
            system: "s",
            user: "hi",
            schema: None,
            schema_order: None,
            settings: &settings,
            timeout: None,
            max_output_tokens: None,
            provider_output_tokens: None,
            context_window: None,
            images: &[],
            resident: false,
        };

        let first = rec.chat("u", "mock/m", "ask", req());
        assert_eq!(first.err().unwrap(), "transient timeout");
        let second = rec.chat("u", "mock/m", "ask", req()).unwrap();
        assert_eq!(second.content, "recovered");

        let replay = Replay::load(&path).unwrap();
        let r1 = replay.chat("u", "mock/m", "ask", req());
        assert_eq!(r1.err().unwrap(), "transient timeout");
        let r2 = replay.chat("u", "mock/m", "ask", req()).unwrap();
        assert_eq!(r2.content, "recovered");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn r22_0002_sandboxed_simulates_remote_git_and_allows_local_git() {
        let gated = Gated::sandboxed(Arc::new(Live));
        assert!(!gated.offline());
        // Only pure `data.*` and sandbox-confined `file.*` are admitted under Gate::Sandboxed.
        assert!(!gated.simulates("data.count", None));
        assert!(!gated.simulates("file.read_text", None));
        assert!(!gated.simulates("file.write_text", None));
        assert!(!gated.simulates("file.delete", None));
        // Every non-allowlisted op (`git.*`, `trial.*`, `cmd.*`, external) is refused fail-closed.
        let selected = Mutex::new(HashSet::new());
        let auth = auth_with(&[], &selected);
        for refused_op in [
            "git.push",
            "git.delete_remote_branch",
            "git.fetch",
            "git.remote_head",
            "git.status",
            "git.commit",
            "git.apply_patch",
            "git.merge_ff",
            "trial.run",
            "cmd.read",
            "cmd.write",
            "ext.send",
        ] {
            assert!(gated.simulates(refused_op, None), "{refused_op} must not be admitted");
            let err = gated.call(None, refused_op, &json!({}), &auth).unwrap_err();
            assert!(
                err.message().contains("briefs/sandbox-os-confinement.md"),
                "{refused_op} refusal must name the confinement brief: {}",
                err.message()
            );
        }
    }

    #[test]
    fn r22_0002_recording_new_rejects_symlinks_and_preserves_call_outcomes() {
        struct Succeeds;
        impl Io for Succeeds {
            fn chat(
                &self,
                _base_url: &str,
                _model: &str,
                _step: &str,
                _req: backend::ChatReq,
            ) -> Result<backend::ChatResp, String> {
                Err("unused".into())
            }

            fn call(
                &self,
                _root: Option<&str>,
                _operation: &str,
                _args: &Value,
                _auth: &reagent::Authority,
            ) -> Result<Value, reagent::Fail> {
                Ok(json!({"executed": true}))
            }
        }

        let dir = std::env::temp_dir().join(format!("r22-0002-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();

        // Dangling symlink must be rejected by Recording::new (never overwritten)
        let target = dir.join("victim.txt");
        let link = dir.join("cassette-link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = Recording::new(Arc::new(Succeeds), link.clone()).err().unwrap();
        assert!(err.contains("symlink"), "expected symlink error, got: {err}");
        assert!(!target.exists(), "dangling symlink target must not be created");

        // Symlink to existing non-cassette file must also be rejected
        std::fs::write(&target, "precious data").unwrap();
        let err = Recording::new(Arc::new(Succeeds), link.clone()).err().unwrap();
        assert!(err.contains("symlink"), "expected symlink error, got: {err}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "precious data");

        // Recording::call must preserve executed Ok outcome even when cassette save fails
        let rec_dir = dir.join("sub");
        std::fs::create_dir_all(&rec_dir).unwrap();
        let rec_path = rec_dir.join("c.json");
        let rec = Recording::new(Arc::new(Succeeds), rec_path).unwrap();
        std::fs::remove_dir_all(&rec_dir).unwrap();
        let selected = Mutex::new(HashSet::new());
        let auth = auth_with(&[], &selected);
        let out = rec
            .call(Some("/work/a"), "http.get_text", &json!({"url": "https://example.com"}), &auth)
            .expect("executed side-effect outcome must not be discarded on save failure");
        assert_eq!(out["executed"], true);
        assert!(rec.record_error().is_some());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn r22_0002_replay_binds_root_into_tool_hash() {
        let op = "http.get_text";
        let args = json!({"url": "https://example.com/status"});
        let c = Cassette {
            cassette_version: cassette::CASSETTE_VERSION_CURRENT,
            entries: vec![Entry::Tool {
                operation: op.into(),
                request_hash: cassette::tool_hash_with_root(Some("/work/ws-a"), op, &args),
                arguments: args.clone(),
                output: Some(json!({"body": "from-ws-a"})),
                error: None,
            }],
        };
        let replay = Replay::new(c);
        let grants = vec![reagent::need(
            "http",
            "get_text",
            &[("origin", "https://example.com")],
            &[],
        )];
        let selected = Mutex::new(HashSet::new());
        let auth = auth_with(&grants, &selected);

        // Different root must NOT match ws-a's recorded tool entry
        let miss = replay.call(Some("/work/ws-b"), op, &args, &auth);
        assert!(miss.is_err(), "cross-workspace replay must fail: {miss:?}");

        // Matching root succeeds
        let hit = replay.call(Some("/work/ws-a"), op, &args, &auth).unwrap();
        assert_eq!(hit["body"], "from-ws-a");
    }
}
