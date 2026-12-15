//! Cassettes: a recorded run's model and tool traffic.

use crate::backend::ChatReq;
use crate::reagent::Fail;
use crate::util::canonical_sha256;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use crate::pinned_dir::{EntryKind, PinnedDir};
use std::ffi::OsStr;

pub const CASSETTE_VERSION_V1: u32 = 1;
pub const CASSETTE_VERSION_CURRENT: u32 = 2;
pub const MAX_CASSETTE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct Cassette {
    pub cassette_version: u32,
    pub entries: Vec<Entry>,
}

impl Default for Cassette {
    fn default() -> Self {
        Cassette {
            cassette_version: CASSETTE_VERSION_CURRENT,
            entries: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Entry {
    Model {
        step: String,
        model: String,
        request_hash: String,
        #[serde(default)]
        payload: Value,
        #[serde(default)]
        content: String,
        #[serde(default)]
        prompt_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Tool {
        operation: String,
        request_hash: String,
        arguments: Value,
        output: Option<Value>,
        error: Option<RecordedError>,
    },
}

/// A tool failure as recorded; `kind` maps 1:1 onto `reagent::Fail`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecordedError {
    pub kind: ErrorKind,
    pub message: String,
}

/// The closed set of recorded failure kinds; any other kind fails the load.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Exhausted,
    Cancelled,
    Invalid,
    Denied,
    Failed,
    Unverified,
}

/// Why a cassette could not be loaded: the file is missing or unreadable
/// (not found), or it does not parse as a cassette (invalid).
#[derive(Debug, Clone, PartialEq)]
pub enum LoadError {
    Unreadable(String),
    Invalid(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Unreadable(m) | LoadError::Invalid(m) => f.write_str(m),
        }
    }
}

impl RecordedError {
    pub fn from_fail(f: &Fail) -> Self {
        let (kind, message) = match f {
            Fail::Exhausted(m) => (ErrorKind::Exhausted, m.clone()),
            Fail::Cancelled => (ErrorKind::Cancelled, String::new()),
            Fail::Invalid(m) => (ErrorKind::Invalid, m.clone()),
            Fail::Denied(m) => (ErrorKind::Denied, m.clone()),
            Fail::Failed(m) | Fail::Withheld(m) => (ErrorKind::Failed, m.clone()),
            Fail::Unverified(m) => (ErrorKind::Unverified, m.clone()),
            Fail::Stale { message, .. } => (ErrorKind::Failed, message.clone()),
        };
        RecordedError { kind, message }
    }

    pub fn to_fail(&self) -> Fail {
        let m = self.message.clone();
        match self.kind {
            ErrorKind::Exhausted => Fail::Exhausted(m),
            ErrorKind::Cancelled => Fail::Cancelled,
            ErrorKind::Invalid => Fail::Invalid(m),
            ErrorKind::Denied => Fail::Denied(m),
            ErrorKind::Failed => Fail::Failed(m),
            ErrorKind::Unverified => Fail::Unverified(m),
        }
    }
}

/// Identify the recorded input and its declared capabilities (v1 format,
/// without step/item identity). Timeout and token cap are excluded so tighter
/// execution budgets can still replay.
pub fn model_hash(model: &str, req: &ChatReq) -> String {
    model_hash_inner(None, model, req)
}

/// Identify the recorded input, its declared capabilities, and its step/item
/// site (v2 format). Including `step` (e.g. `batch[2]/ask`) ensures parallel
/// `each` items with identical prompts never swap recorded answers.
pub fn model_hash_v2(step: &str, model: &str, req: &ChatReq) -> String {
    model_hash_inner(Some(step), model, req)
}

fn model_hash_inner(step: Option<&str>, model: &str, req: &ChatReq) -> String {
    let mut v = json!({
        "model": model,
        "system": req.system,
        "user": req.user,
        "schema": req.schema,
        "settings": req.settings,
    });
    if let Some(step) = step {
        v["step"] = json!(step);
    }
    if !req.images.is_empty() {
        v["images"] = json!(req.images.iter().map(|i| &i.sha256).collect::<Vec<_>>());
    }
    if let Ok((provider, label)) = crate::backend::split_model(model) {
        if let Some(level) = crate::backend::attunement_for(provider, label) {
            v["attunement"] = json!(level);
        }
    }
    canonical_sha256(&v)
}

pub fn tool_hash(operation: &str, args: &Value) -> String {
    canonical_sha256(&json!({"operation": operation, "arguments": args}))
}

/// Hash a tool call bound to its workspace `root` when present, preventing
/// cross-workspace cassette replay while staying identical to `tool_hash`
/// when `root` is `None`.
pub fn tool_hash_with_root(root: Option<&str>, operation: &str, args: &Value) -> String {
    match root {
        Some(r) => canonical_sha256(&json!({"root": r, "operation": operation, "arguments": args})),
        None => tool_hash(operation, args),
    }
}

pub fn load(path: &Path) -> Result<Cassette, LoadError> {
    let (dir, name) = PinnedDir::parent_of(path)
        .map_err(|e| LoadError::Unreadable(format!("{}: {e}", path.display())))?;
    load_in(&dir, &name)
}

/// Load the cassette `name` from a pinned directory, refusing a symlink or
/// non-regular file, without re-resolving the directory's path.
pub fn load_in(dir: &PinnedDir, name: &OsStr) -> Result<Cassette, LoadError> {
    let path = dir.display_path(name);
    match dir.entry_kind(name) {
        Ok(Some(EntryKind::File)) => {}
        Ok(Some(EntryKind::Symlink)) => {
            return Err(LoadError::Invalid(format!("{}: refusing to read symlink", path.display())));
        }
        Ok(Some(_)) => {
            return Err(LoadError::Invalid(format!(
                "{}: refusing to read non-regular file",
                path.display()
            )));
        }
        Ok(None) => {
            return Err(LoadError::Unreadable(format!("{}: No such file or directory", path.display())));
        }
        Err(e) => return Err(LoadError::Unreadable(format!("{}: {e}", path.display()))),
    }
    let file = dir
        .open_read(name)
        .map_err(|e| LoadError::Unreadable(format!("{}: {e}", path.display())))?;
    let fd_meta = file
        .metadata()
        .map_err(|e| LoadError::Unreadable(format!("{}: {e}", path.display())))?;
    if !fd_meta.is_file() {
        return Err(LoadError::Invalid(format!(
            "{}: refusing to read non-regular file",
            path.display()
        )));
    }
    let mut buf = Vec::new();
    file.take(MAX_CASSETTE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| LoadError::Unreadable(format!("{}: {e}", path.display())))?;
    if buf.len() as u64 > MAX_CASSETTE_BYTES {
        return Err(LoadError::Invalid(format!(
            "{}: exceeds maximum cassette size ({MAX_CASSETTE_BYTES} bytes)",
            path.display()
        )));
    }
    let text = String::from_utf8(buf)
        .map_err(|e| LoadError::Invalid(format!("{}: invalid UTF-8: {e}", path.display())))?;
    parse_str(&path, &text)
}

pub fn parse_str(path: &Path, text: &str) -> Result<Cassette, LoadError> {
    let invalid = |e: String| LoadError::Invalid(format!("{}: {e}", path.display()));
    let yaml = matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("yaml" | "yml")
    );
    let c: Cassette = if yaml {
        serde_yaml::from_str(text).map_err(|e| invalid(e.to_string()))?
    } else {
        serde_json::from_str(text).map_err(|e| invalid(e.to_string()))?
    };
    if !matches!(c.cassette_version, CASSETTE_VERSION_V1 | CASSETTE_VERSION_CURRENT) {
        return Err(invalid(format!(
            "unsupported cassette_version {}",
            c.cassette_version
        )));
    }
    for entry in &c.entries {
        if let Entry::Model { status, error, .. } = entry {
            if c.cassette_version == CASSETTE_VERSION_V1
                && (status.is_some() || error.is_some())
            {
                return Err(invalid(
                    "cassette_version 1 cannot contain v2 model status/error fields".into(),
                ));
            }
            match (status.as_deref(), error.as_ref()) {
                (Some("error"), None) => {
                    return Err(invalid(
                        "model entry with status `error` requires an `error` message".into(),
                    ));
                }
                (Some("ok"), Some(_)) => {
                    return Err(invalid(
                        "model entry with status `ok` cannot also carry an `error`".into(),
                    ));
                }
                (Some(other), _) if other != "ok" && other != "error" => {
                    return Err(invalid(format!(
                        "unknown model entry status `{other}`"
                    )));
                }
                _ => {}
            }
        }
    }
    Ok(c)
}

/// Write a unique temp file (mode 0600 from creation, `O_CREAT | O_EXCL | O_NOFOLLOW`),
/// fsync, and rename over `path`. The parent is resolved once.
pub fn save(path: &Path, c: &Cassette) -> Result<(), String> {
    let (dir, name) = PinnedDir::parent_of(path).map_err(|e| format!("{}: {e}", path.display()))?;
    save_in(&dir, &name, c)
}

/// [`save`] into a pinned directory: the temp file is created and renamed
/// relative to the directory handle, so swapping a parent directory for a
/// symlink after it was pinned cannot redirect the write.
pub fn save_in(dir: &PinnedDir, name: &OsStr, c: &Cassette) -> Result<(), String> {
    let path = dir.display_path(name);
    match dir.entry_kind(name) {
        Ok(None | Some(EntryKind::File)) => {}
        Ok(Some(_)) => {
            return Err(format!(
                "{}: refusing to overwrite symlink or non-regular file",
                path.display()
            ));
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp = name.to_os_string();
    tmp.push(format!(".tmp.{}.{seq}", std::process::id()));
    let body = serde_json::to_vec_pretty(c).map_err(|e| e.to_string())?;
    let write = || -> std::io::Result<()> {
        let mut f = dir.create_new(&tmp, 0o600)?;
        f.write_all(&body)?;
        f.sync_all()?;
        dir.rename(&tmp, name)
    };
    write().map_err(|e| {
        let _ = dir.unlink(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// Atomically write a 0o600 owner-only sidecar JSON file under `state_dir/subdir/name.json`.
/// Enforces 0o700 on `dir`, uses a unique `PID + atomic counter` temp file with `create_new(true)`,
/// and refuses symlinked target paths.
pub fn write_sidecar_json(
    state_dir: &Path,
    subdir: &str,
    safe_name: &str,
    body: &[u8],
) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    let dir = state_dir.join(subdir);
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;

    let path = dir.join(format!("{safe_name}.json"));
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("refusing to write sidecar over symlink: {}", path.display()),
            ));
        }
    }

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{safe_name}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(body)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(path)
}

/// Use only the adapter's returned bytes or digest, even on live runs.
/// Parsed JSON cannot reconstruct the spelling of the source document.
pub fn read_digest(op: &str, out: &Value) -> Option<String> {
    if !matches!(
        op,
        "file.read_text" | "file.read_json" | "file.stat" | "sight.read_image"
    ) {
        return None;
    }
    let limit = summonr_reagents::file_reagent::PREMISE_LIMIT;
    if out["bytes"].as_u64().is_some_and(|n| n > limit) {
        return None;
    }
    let recorded = out["sha256"].as_str();
    if op == "file.read_text" {
        if let Some(text) = out["text"].as_str() {
            let actual = crate::util::sha256_hex(text.as_bytes());
            return (text.len() as u64 <= limit && recorded.is_none_or(|s| s == actual))
                .then_some(actual);
        }
    }
    recorded
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ChatReq;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    fn req<'a>(
        user: &'a str,
        settings: &'a BTreeMap<String, serde_json::Value>,
        timeout: Option<std::time::Duration>,
    ) -> ChatReq<'a> {
        ChatReq {
            model: "m",
            system: "s",
            user,
            schema: None,
            schema_order: None,
            settings,
            timeout,
            max_output_tokens: None,
            provider_output_tokens: None,
            context_window: None,
            images: &[],
            resident: false,
        }
    }

    #[test]
    fn hash_ignores_timeouts_but_not_prompts() {
        let st = BTreeMap::new();
        let a = model_hash("mock/x", &req("hi", &st, None));
        let b = model_hash(
            "mock/x",
            &req("hi", &st, Some(std::time::Duration::from_secs(3))),
        );
        let c = model_hash("mock/x", &req("ho", &st, None));
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn recorded_errors_round_trip_every_variant() {
        for f in [
            Fail::Exhausted("a".into()),
            Fail::Cancelled,
            Fail::Invalid("b".into()),
            Fail::Denied("c".into()),
            Fail::Failed("d".into()),
            Fail::Unverified("e".into()),
        ] {
            let r = RecordedError::from_fail(&f);
            let back = r.to_fail();
            assert_eq!(format!("{f:?}"), format!("{back:?}"));
            assert_eq!(r, RecordedError::from_fail(&back));
        }
        assert_eq!(RecordedError::from_fail(&Fail::Cancelled).message, "");
    }

    #[test]
    fn loads_yaml_cassettes() {
        let dir = std::env::temp_dir().join(format!("cas-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.yaml");
        std::fs::write(
            &path,
            "cassette_version: 1\nentries:\n  - kind: tool\n    operation: data.count\n    request_hash: h\n    arguments: {value: [1]}\n    output: 1\n    error: {kind: denied, message: no}\n",
        )
        .unwrap();
        let c = load(&path).unwrap();
        assert_eq!(c.entries.len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unknown_error_kinds_and_missing_files_fail_the_load() {
        let dir = std::env::temp_dir().join(format!("cas-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.yaml");
        std::fs::write(
            &path,
            "cassette_version: 1\nentries:\n  - kind: tool\n    operation: data.count\n    request_hash: h\n    arguments: {value: [1]}\n    output: null\n    error: {kind: exploded, message: no}\n",
        )
        .unwrap();
        assert!(matches!(load(&path), Err(LoadError::Invalid(ref m)) if m.contains("exploded")));
        assert!(matches!(
            load(&dir.join("missing.json")),
            Err(LoadError::Unreadable(_))
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn save_is_atomic_and_private() {
        let dir = std::env::temp_dir().join(format!("cas-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.json");
        let c = Cassette {
            cassette_version: 1,
            entries: vec![Entry::Tool {
                operation: "data.count".into(),
                request_hash: tool_hash("data.count", &json!({"value":[1]})),
                arguments: json!({"value":[1]}),
                output: Some(json!(1)),
                error: None,
            }],
        };
        save(&path, &c).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!dir.join("c.json.tmp").exists());
        let back = load(&path).unwrap();
        assert_eq!(back.entries.len(), 1);
        assert_eq!(back.cassette_version, 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn v2_hash_includes_step_and_refuses_mixed_v1_v2() {
        let st = BTreeMap::new();
        let h0 = model_hash_v2("batch[0]/ask", "mock/x", &req("same", &st, None));
        let h1 = model_hash_v2("batch[1]/ask", "mock/x", &req("same", &st, None));
        let h_other = model_hash_v2("other", "mock/x", &req("same", &st, None));
        assert_ne!(h0, h1);
        assert_ne!(h0, h_other);

        let dir = std::env::temp_dir().join(format!("cas-mix-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mixed.json");
        std::fs::write(
            &path,
            json!({
                "cassette_version": 1,
                "entries": [{
                    "kind": "model",
                    "step": "ask",
                    "model": "mock/x",
                    "request_hash": h0,
                    "status": "error",
                    "error": "boom"
                }]
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            load(&path),
            Err(LoadError::Invalid(ref m)) if m.contains("cassette_version 1")
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn load_and_save_refuse_symlinks_and_fifos() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!("cas-sec-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.json");
        save(&target, &Cassette::default()).unwrap();

        let link = dir.join("link.json");
        symlink(&target, &link).unwrap();
        assert!(matches!(
            load(&link),
            Err(LoadError::Invalid(ref m)) if m.contains("symlink")
        ));
        let save_err = save(&link, &Cassette::default()).unwrap_err();
        assert!(save_err.contains("symlink"), "{save_err}");

        let fifo = dir.join("pipe.fifo");
        let c_fifo = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            load(&fifo),
            Err(LoadError::Invalid(ref m)) if m.contains("non-regular")
        ));
        let save_fifo_err = save(&fifo, &Cassette::default()).unwrap_err();
        assert!(save_fifo_err.contains("non-regular"), "{save_fifo_err}");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn whet_r31_cassette_max_bytes_exact_and_plus_one_boundaries() {
        // Kills foil-summonr-a1611255 (L199: buf.len() as u64 > MAX_CASSETTE_BYTES -> >=)
        // Kills foil-summonr-0e8de0cc (L196: file.take(MAX_CASSETTE_BYTES + 1) -> + 0)
        let dir = std::env::temp_dir().join(format!("cas-whet-r31-{}", crate::util::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();

        let prefix = r#"{"cassette_version":2,"entries":[]}"#;
        let max = MAX_CASSETTE_BYTES as usize;
        let mut exact_bytes = Vec::with_capacity(max + 1);
        exact_bytes.extend_from_slice(prefix.as_bytes());
        exact_bytes.resize(max, b' ');

        let exact_path = dir.join("exact.json");
        std::fs::write(&exact_path, &exact_bytes).unwrap();
        let loaded = load(&exact_path).expect("cassette of exact MAX_CASSETTE_BYTES must load");
        assert_eq!(loaded.cassette_version, CASSETTE_VERSION_CURRENT);

        exact_bytes.push(b' ');
        let over_path = dir.join("over.json");
        std::fs::write(&over_path, &exact_bytes).unwrap();
        assert!(matches!(
            load(&over_path),
            Err(LoadError::Invalid(ref m)) if m.contains("exceeds maximum cassette size")
        ));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn whet_r33_v1_model_status_only_and_read_digest_exact_premise_limit() {
        // Kills foil-summonr-72170c4a (L240: status.is_some() || error.is_some() -> &&)
        let v1_status_only = r#"{
            "cassette_version": 1,
            "entries": [
                {
                    "kind": "model",
                    "step": "s1",
                    "model": "mock/keyword",
                    "request_hash": "abc",
                    "content": "hello",
                    "status": "ok"
                }
            ]
        }"#;
        let err = parse_str(Path::new("v1.json"), v1_status_only).unwrap_err();
        assert!(
            matches!(err, LoadError::Invalid(ref m) if m.contains("cannot contain v2 model status/error fields")),
            "unexpected error: {err:?}"
        );

        // Kills foil-summonr-b8d59a46 (L312: n > limit -> n >= limit)
        let limit = summonr_reagents::file_reagent::PREMISE_LIMIT;
        let digest = "a".repeat(64);
        let out = serde_json::json!({
            "bytes": limit,
            "sha256": digest,
        });
        assert_eq!(read_digest("file.stat", &out), Some(digest));
    }
}
