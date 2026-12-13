//! First-class `delete_scan` shrink-only reagent.
//!
//! Strictly read-only and bounded: scans a granted `root` directory for
//! shrink-only deletion candidates (dead/obsolete files, unused scratch
//! artifacts, or lines matching caller-supplied dead-code markers). It can
//! never write, delete, or expand authority outside its granted root.

use crate::reagent::{Authority, Fail, Reagent, ScopeKind, ToolSpec};
use summonr_ritual::ritual::{closed_obj, Ty};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

const MAX_SCAN_FILES: usize = 500;
const MAX_FILE_BYTES: u64 = 256 * 1024;

const TOOLS: &[ToolSpec] = &[ToolSpec::read(
    "delete_scan",
    "scan",
    "Bounded shrink-only read scan for deletion candidates under a granted root; never writes or expands authority",
)];

pub struct DeleteScan;

fn check_root_grant(root: &str, auth: &Authority) -> Result<PathBuf, Fail> {
    if root.trim().is_empty() {
        return Err(Fail::Invalid("delete_scan.scan requires a non-empty `root`".into()));
    }
    let path = Path::new(root);
    if !path.is_absolute() {
        return Err(Fail::Invalid(
            "delete_scan.scan `root` must be an absolute path".into(),
        ));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(Fail::Denied(
                "delete_scan.scan refuses `..` traversal in root".into(),
            ));
        }
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| Fail::Failed(format!("cannot inspect root `{root}`: {e}")))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(Fail::Denied(
            "delete_scan.scan refuses symlink or non-directory root".into(),
        ));
    }
    let canonical_path = std::fs::canonicalize(path)
        .map_err(|e| Fail::Failed(format!("cannot canonicalize root `{root}`: {e}")))?;

    let mut allowed = false;
    for g in auth.grants {
        if g.reagent != "delete_scan" || g.action != "scan" {
            continue;
        }
        let Some(granted_str) = g.on.get("root") else {
            continue;
        };
        let granted_path = Path::new(granted_str);
        let Ok(canonical_granted) = std::fs::canonicalize(granted_path) else {
            continue;
        };
        if !canonical_path.starts_with(&canonical_granted) {
            continue;
        }
        // Walk every intermediate component from `granted` to `path` verifying no symlinks.
        let (base, rel) = if let Ok(r) = path.strip_prefix(granted_path) {
            (granted_path, r)
        } else if let Ok(r) = path.strip_prefix(&canonical_granted) {
            (canonical_granted.as_path(), r)
        } else {
            continue;
        };
        let mut cur = base.to_path_buf();
        let mut has_symlink = false;
        for comp in rel.components() {
            cur.push(comp);
            match std::fs::symlink_metadata(&cur) {
                Ok(m) if !m.file_type().is_symlink() => {}
                _ => {
                    has_symlink = true;
                    break;
                }
            }
        }
        if !has_symlink {
            allowed = true;
            break;
        }
    }
    if !allowed {
        return Err(Fail::Denied(format!(
            "delete_scan.scan not granted on root={root}"
        )));
    }
    Ok(canonical_path)
}

fn collect_candidates(
    base: &Path,
    dir: &Path,
    markers: &[String],
    max_files: usize,
    scanned: &mut usize,
    candidates: &mut Vec<Value>,
) -> Result<(), Fail> {
    if *scanned >= max_files {
        return Ok(());
    }
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| Fail::Failed(format!("read_dir failed: {e}")))?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        if *scanned >= max_files {
            break;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" || name == "target" || name == "node_modules" {
            continue;
        }
        if meta.is_dir() {
            collect_candidates(base, &path, markers, max_files, scanned, candidates)?;
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        *scanned += 1;
        let rel = path
            .strip_prefix(base)
            .unwrap_or(&path)
            .to_string_lossy()
            .to_string();
        if name.ends_with(".orig")
            || name.ends_with(".bak")
            || name.ends_with(".tmp")
            || name.ends_with('~')
        {
            candidates.push(json!({
                "path": rel,
                "reason": "stale_backup_artifact",
                "bytes": meta.len(),
            }));
            continue;
        }
        if meta.len() <= MAX_FILE_BYTES && !markers.is_empty() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                for marker in markers {
                    if !marker.is_empty() && text.contains(marker.as_str()) {
                        candidates.push(json!({
                            "path": rel,
                            "reason": format!("marker:{marker}"),
                            "bytes": meta.len(),
                        }));
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

impl Reagent for DeleteScan {
    fn name(&self) -> &'static str {
        "delete_scan"
    }

    fn tools(&self) -> &'static [ToolSpec] {
        TOOLS
    }

    fn scope_kind(&self) -> ScopeKind {
        ScopeKind::DirectoryRoot
    }

    fn schema(&self, name: &str) -> Option<Value> {
        match name {
            "scan" => Some(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["root"],
                "properties": {
                    "root": {"type": "string", "minLength": 1},
                    "max_files": {"type": "integer", "minimum": 1, "maximum": MAX_SCAN_FILES},
                    "markers": {"type": "array", "items": {"type": "string"}}
                }
            })),
            _ => None,
        }
    }

    fn output_type(
        &self,
        tool: &str,
        _args: Option<&BTreeMap<String, Value>>,
        _arg_types: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        match tool {
            "scan" => Some(closed_obj([
                ("root", Ty::Str),
                ("scanned_files", Ty::Int),
                ("shrink_only", Ty::Bool),
                ("candidates", Ty::List(Box::new(Ty::Any))),
            ])),
            _ => None,
        }
    }

    fn authorize(
        &self,
        _root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<(), Fail> {
        if name != "scan" {
            return Err(Fail::Denied(format!(
                "delete_scan is shrink-only and has no operation `{name}`"
            )));
        }
        let root = args
            .get("root")
            .and_then(Value::as_str)
            .ok_or_else(|| Fail::Invalid("delete_scan.scan requires `root`".into()))?;
        check_root_grant(root, auth)?;
        Ok(())
    }

    fn call(
        &self,
        _root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail> {
        if name != "scan" {
            return Err(Fail::Denied(format!(
                "delete_scan is shrink-only and has no operation `{name}`"
            )));
        }
        let root_str = args
            .get("root")
            .and_then(Value::as_str)
            .ok_or_else(|| Fail::Invalid("delete_scan.scan requires `root`".into()))?;
        let dir = check_root_grant(root_str, auth)?;
        let max_files = args
            .get("max_files")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).min(MAX_SCAN_FILES))
            .unwrap_or(MAX_SCAN_FILES);
        let markers: Vec<String> = args
            .get("markers")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_else(|| vec!["DEPRECATED_DELETE_ME".to_string()]);
        let mut scanned = 0usize;
        let mut candidates = Vec::new();
        collect_candidates(&dir, &dir, &markers, max_files, &mut scanned, &mut candidates)?;
        Ok(json!({
            "root": dir.to_string_lossy(),
            "scanned_files": scanned,
            "shrink_only": true,
            "candidates": candidates,
        }))
    }
}
