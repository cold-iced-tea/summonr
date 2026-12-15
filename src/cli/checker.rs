//! `summonr checker`: offline code-change checkers that read a unified diff
//! as data and print one verdict object.
//!
//! ```text
//! summonr checker bug-scan CHANGE.diff [--repo DIR]
//! summonr checker bug-scan-tuned --arg-file diff_patch=CHANGE.diff
//! summonr checker list [--json]
//! ```
//!
//! Output is one JSON object on stdout,
//! `{"checker", "verdict": "flag"|"clear"|"unknown", "findings": [{"file", "line", "rule", "message"}], "reasons", "timing_ms"}`,
//! and the exit code always agrees with the verdict: 0 clear, 1 flag,
//! 3 unknown, 2 a usage error (with nothing on stdout). Messages go to stderr.
//!
//! No core, grant, network or model is involved. The diff is never applied
//! to disk. `--repo DIR` is optional read-only context and names the
//! **parent** tree (the checkout before the diff is applied): the checker
//! reads only safe relative paths with no symlink anywhere along them,
//! verifies `index <old>..<new>` blob ids against the parent file, and
//! applies hunks in memory at exact old-start with no offset and no fuzz.

use crate::grammar::Op;
use serde_json::{json, Value};
use std::io::Read;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use summonr_ritual::diff_scan::{
    self, ContextBytesFn, ContextFn, Env, ListFilesFn, Options, Report, Ruleset, Verdict,
};

/// Exit code for a usage error, per the checker contract.
pub(crate) const USAGE: i32 = 2;
/// Largest context file read from `--repo`.
const MAX_CONTEXT_BYTES: u64 = 2 * 1024 * 1024;
/// Most files enumerated from `--repo` for S4/S7/S9 parent-tree checks.
const MAX_TREE_FILES: usize = 10_000;
/// Wall-clock budget for one scan, context reads included.
const SCAN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// Commands that are not code-change checkers, with the reason each one is
/// reported as not applicable rather than scored.
pub(crate) const NOT_A_CODE_CHECKER: &[(&str, &str)] = &[
    (
        "transmutation-gate",
        "its inputs are tune statistics, not a diff",
    ),
    (
        "pool-kill",
        "it stops a spending pool; it does not check a change",
    ),
];

/// The list of checkers, for `checker list`.
pub(crate) fn list() -> Value {
    json!({
        "code_checkers": Ruleset::ALL.iter().map(|r| json!({
            "name": r.name(),
            "rules": diff_scan::rule_ids(*r),
            "languages": ["rust", "python"],
        })).collect::<Vec<_>>(),
        "not_a_code_checker": NOT_A_CODE_CHECKER
            .iter()
            .map(|(name, reason)| json!({"name": name, "reason": reason}))
            .collect::<Vec<_>>(),
    })
}

/// Run one checker and return the process exit code.
pub(crate) fn command(op: &Op) -> i32 {
    match run(op) {
        Ok((out, verdict)) => {
            println!("{out}");
            verdict.exit_code()
        }
        Err(msg) => {
            eprintln!("summonr checker: {msg}");
            USAGE
        }
    }
}

fn run(op: &Op) -> Result<(Value, Verdict), String> {
    let started = std::time::Instant::now();
    let name = op
        .positionals
        .first()
        .map(String::as_str)
        .unwrap_or_default();
    let Some(ruleset) = Ruleset::parse(name) else {
        if let Some((_, reason)) = NOT_A_CODE_CHECKER.iter().find(|(n, _)| *n == name) {
            return Err(format!("`{name}` is not a code-change checker: {reason}"));
        }
        let names: Vec<&str> = Ruleset::ALL.iter().map(|r| r.name()).collect();
        return Err(format!(
            "unknown checker `{name}`; checkers: {}, or `list`",
            names.join(", ")
        ));
    };
    if !op.args.is_empty() {
        return Err("checkers take no `--arg` inputs; give the diff as FILE or `--arg-file diff_patch=FILE`".into());
    }
    if let Some(other) = op.arg_files.keys().find(|k| k.as_str() != "diff_patch") {
        return Err(format!(
            "unknown input `{other}`; the only input is `diff_patch`"
        ));
    }
    let path = match (op.positionals.get(1), op.arg_files.get("diff_patch")) {
        (Some(p), None) if op.positionals.len() == 2 => p.clone(),
        (None, Some(p)) => p.clone(),
        (Some(_), Some(_)) => {
            return Err("give the diff once: FILE or `--arg-file diff_patch=FILE`, not both".into())
        }
        _ => return Err("give the diff as FILE or `--arg-file diff_patch=FILE`".into()),
    };
    if op.root_manifest.is_some() && op.demo_repo.is_none() {
        return Err("--root-manifest requires --repo".into());
    }
    let (root, invalid_root, unverified_plain_root) = match &op.demo_repo {
        Some(dir) => {
            let p = Path::new(dir);
            if root_has_symlink_component(p) {
                (None, true, false)
            } else if !std::fs::metadata(p).is_ok_and(|m| m.is_dir()) {
                return Err(format!("--repo {dir}: not a readable directory"));
            } else {
                let canon = std::fs::canonicalize(p)
                    .ok()
                    .filter(|c| c.is_dir())
                    .ok_or_else(|| format!("--repo {dir}: not a readable directory"))?;
                // R15: a rooted clear requires proof that the root is the whole parent tree:
                // either `--root-manifest <path>` verified file by file, or a clean git work tree.
                if let Some(mp) = &op.root_manifest {
                    if verify_root_manifest(&canon, Path::new(mp), started) {
                        (Some(canon), false, false)
                    } else {
                        (None, true, false)
                    }
                } else if canon.join(".git").exists() {
                    if verify_git_worktree_clean(&canon) {
                        (Some(canon), false, false)
                    } else {
                        (None, true, false)
                    }
                } else {
                    (None, false, true)
                }
            }
        }
        None => (None, false, false),
    };
    let report = match read_diff(&path)? {
        Ok(bytes) => {
            let opts = Options::new(ruleset);
            let expired = || started.elapsed() > SCAN_DEADLINE;
            let read = |rel: &str| root.as_deref().and_then(|root| read_context(root, rel));
            let read_bytes = |rel: &str| {
                root.as_deref()
                    .and_then(|root| read_context_bytes(root, rel))
            };
            let list_files = || {
                root.as_deref()
                    .map(|r| list_tree_files(r, started))
                    .unwrap_or_default()
            };
            let env = Env {
                context: root.as_ref().map(|_| &read as ContextFn<'_>),
                context_bytes: root.as_ref().map(|_| &read_bytes as ContextBytesFn<'_>),
                list_files: root.as_ref().map(|_| &list_files as ListFilesFn<'_>),
                invalid_root,
                unverified_plain_root,
                expired: Some(&expired),
            };
            diff_scan::scan_bytes_guarded(&bytes, &opts, env)
        }
        Err(reason) => diff_scan::unknown_report(reason),
    };
    Ok(contract(
        ruleset.name(),
        &report,
        started.elapsed().as_millis(),
    ))
}

/// The contract object, and the verdict its exit code must agree with.
pub(crate) fn contract(checker: &str, report: &Report, timing_ms: u128) -> (Value, Verdict) {
    let out = json!({
        "checker": checker,
        "verdict": report.verdict.as_str(),
        "findings": report.findings_json(),
        "reasons": report.reasons,
        "files": report.reader_files_json(),
        "rule_hits": report.rule_hits_json(),
        "timing_ms": u64::try_from(timing_ms).unwrap_or(u64::MAX),
    });
    (out, report.verdict)
}

/// Read the diff file. A missing or unreadable file is a usage error; a diff
/// Read raw diff bytes (R20: `not_utf8` is handled per-file inside `diff_scan`
/// so the full section inventory is preserved).
fn read_diff(path: &str) -> Result<Result<Vec<u8>, &'static str>, String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("{path}: cannot read: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{path}: cannot read: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{path}: not a regular file"));
    }
    let cap = diff_scan::MAX_PATCH_BYTES as u64;
    let mut bytes = Vec::new();
    file.take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{path}: cannot read: {e}"))?;
    if bytes.len() as u64 > cap {
        return Ok(Err("diff_too_large"));
    }
    Ok(Ok(bytes))
}

/// S12: check every component of the `--repo` path with `symlink_metadata`
/// before canonicalizing. Any symlinked component returns `true`.
pub(crate) fn root_has_symlink_component(path: &Path) -> bool {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        return true;
    };
    let mut acc = std::path::PathBuf::new();
    for comp in full.components() {
        acc.push(comp);
        if matches!(
            comp,
            std::path::Component::RootDir | std::path::Component::Prefix(_)
        ) {
            continue;
        }
        match std::fs::symlink_metadata(&acc) {
            Ok(meta) if meta.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(_) => return true,
        }
    }
    false
}

/// Read raw bytes of one file beneath `root` without following any symlink.
#[cfg(unix)]
pub(crate) fn read_context_bytes(root: &Path, rel: &str) -> Option<Vec<u8>> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;

    if !diff_scan::is_safe_rel(rel) {
        return None;
    }
    let open = |dir: RawFd, name: &[u8], flags: libc::c_int| -> Option<OwnedFd> {
        let name = CString::new(name).ok()?;
        // SAFETY: `name` is a valid C string and `dir` an open descriptor (or AT_FDCWD).
        let fd = unsafe {
            libc::openat(
                dir,
                name.as_ptr(),
                flags | libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        // SAFETY: a non-negative return is a new descriptor this code owns.
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    };
    let mut dir = open(
        libc::AT_FDCWD,
        root.as_os_str().as_bytes(),
        libc::O_DIRECTORY,
    )?;
    let segments: Vec<&str> = rel.split('/').collect();
    let (last, parents) = segments.split_last()?;
    for segment in parents {
        dir = open(dir.as_raw_fd(), segment.as_bytes(), libc::O_DIRECTORY)?;
    }
    let file = std::fs::File::from(open(dir.as_raw_fd(), last.as_bytes(), libc::O_NONBLOCK)?);
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_CONTEXT_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONTEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_CONTEXT_BYTES {
        return None;
    }
    Some(bytes)
}

#[cfg(not(unix))]
pub(crate) fn read_context_bytes(_root: &Path, _rel: &str) -> Option<Vec<u8>> {
    None
}

/// Read one UTF-8 file beneath `root` for context, refusing symlinks and files over the cap.
pub(crate) fn read_context(root: &Path, rel: &str) -> Option<String> {
    read_context_bytes(root, rel).and_then(|b| String::from_utf8(b).ok())
}

/// List safe relative paths of regular files beneath `root`, never following
/// symlinks, bounded by `MAX_TREE_FILES` and `SCAN_DEADLINE`.
pub(crate) fn list_tree_files(root: &Path, started: std::time::Instant) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        if out.len() >= MAX_TREE_FILES || started.elapsed() > SCAN_DEADLINE {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<_> = entries.flatten().collect();
        children.sort_by_key(std::fs::DirEntry::file_name);
        for entry in children {
            if out.len() >= MAX_TREE_FILES || started.elapsed() > SCAN_DEADLINE {
                break;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let rel = if prefix.is_empty() {
                name_str.to_string()
            } else {
                format!("{prefix}/{name_str}")
            };
            if ft.is_dir() {
                if name_str == ".git" {
                    continue;
                }
                // R8: never skip `target` by name alone; skip only when proven to be a
                // Cargo build output directory (sibling Cargo.toml + Cargo's CACHEDIR.TAG).
                if name_str == "target"
                    && dir.join("Cargo.toml").is_file()
                    && entry.path().join("CACHEDIR.TAG").is_file()
                {
                    continue;
                }
                stack.push((entry.path(), rel));
            } else if ft.is_file() && diff_scan::is_safe_rel(&rel) {
                out.push(rel);
            }
        }
    }
    out
}

/// R15: verify a plain directory root against a `git ls-tree -r --full-tree` manifest.
fn verify_root_manifest(root: &Path, manifest_path: &Path, started: std::time::Instant) -> bool {
    if root_has_symlink_component(manifest_path) {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(manifest_path) else {
        return false;
    };
    let mut expected: std::collections::BTreeMap<String, (String, String)> =
        std::collections::BTreeMap::new();
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        // Format: `<mode> <type> <oid>\t<path>` (git ls-tree -r --full-tree)
        // or `<mode> <oid> <path>`
        let (mode, oid, path) = if let Some((meta, path)) = line.split_once('\t') {
            let mut parts = meta.split_whitespace();
            let Some(m) = parts.next() else { return false };
            let Some(_ty) = parts.next() else {
                return false;
            };
            let Some(o) = parts.next() else { return false };
            (m, o, path)
        } else {
            let mut parts = line.splitn(3, ' ');
            let (Some(m), Some(o), Some(p)) = (parts.next(), parts.next(), parts.next()) else {
                return false;
            };
            (m, o, p)
        };
        if oid.len() != 40 || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        if !diff_scan::is_safe_rel(path) {
            return false;
        }
        if expected
            .insert(
                path.to_string(),
                (mode.to_string(), oid.to_ascii_lowercase()),
            )
            .is_some()
        {
            return false;
        }
    }
    // Check every expected entry exists in `root` with matching git blob SHA-1.
    for (rel, (mode, oid)) in &expected {
        if started.elapsed() > SCAN_DEADLINE {
            return false;
        }
        if mode == "160000" {
            // Gitlink: commit object, not a blob on disk.
            continue;
        }
        let Some(bytes) = read_context_bytes(root, rel) else {
            return false;
        };
        if diff_scan::git_blob_sha1_hex(&bytes) != *oid {
            return false;
        }
    }
    // Ensure no extra regular files exist in `root` that are absent from the manifest.
    let actual_files = list_tree_files(root, started);
    for f in actual_files {
        if !expected.contains_key(&f) {
            return false;
        }
    }
    true
}

/// R15: verify a git work tree has no tracked deletions or modifications.
fn verify_git_worktree_clean(root: &Path) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain=v1", "--untracked-files=no"])
        .output()
        .is_ok_and(|o| o.status.success() && o.stdout.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("summonr-checker-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn verdict_and_exit_code_agree_for_every_verdict() {
        let flag =
            "diff --git a/a.rs b/a.rs\n--- /dev/null\n+++ b/a.rs\n@@ -0,0 +1 @@\n+fn f() { x.unwrap(); }\n";
        let clear =
            "diff --git a/a.rs b/a.rs\n--- /dev/null\n+++ b/a.rs\n@@ -0,0 +1 @@\n+fn f() { let y = 1; }\n";
        let unknown =
            "diff --git a/a.js b/a.js\n--- /dev/null\n+++ b/a.js\n@@ -0,0 +1 @@\n+let y = 1;\n";
        let mut seen = Vec::new();
        for ruleset in Ruleset::ALL {
            for patch in [flag, clear, unknown, "", "not a diff"] {
                let report = diff_scan::scan(patch, &Options::new(*ruleset), None);
                let (out, verdict) = contract(ruleset.name(), &report, 0);
                let printed = Verdict::parse(out["verdict"].as_str().unwrap()).unwrap();
                assert_eq!(printed, verdict);
                let code = verdict.exit_code();
                let expected = match out["verdict"].as_str().unwrap() {
                    "clear" => 0,
                    "flag" => 1,
                    "unknown" => 3,
                    other => panic!("{other}"),
                };
                assert_eq!(code, expected, "{out}");
                assert_ne!(code, USAGE);
                seen.push(verdict);
            }
        }
        for v in [Verdict::Flag, Verdict::Clear, Verdict::Unknown] {
            assert!(seen.contains(&v), "{v:?} not exercised");
        }
        // Unreadable input is unknown, with the same agreement.
        for reason in ["diff_too_large", "not_utf8"] {
            let (out, verdict) = contract("bug-scan", &diff_scan::unknown_report(reason), 0);
            assert_eq!(out["verdict"], "unknown");
            assert_eq!(verdict.exit_code(), 3);
        }
    }

    #[test]
    fn not_a_code_checker_lists_transmutation_gate_and_pool_kill() {
        let l = list();
        let names: Vec<&str> = l["not_a_code_checker"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["transmutation-gate", "pool-kill"]);
        for e in l["not_a_code_checker"].as_array().unwrap() {
            assert!(!e["reason"].as_str().unwrap().is_empty());
        }
        let checkers: Vec<&str> = l["code_checkers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(checkers, ["bug-scan", "bug-scan-tuned"]);
    }

    // T1 and T3: context reads stay inside the root and on the files the diff
    // names, and never follow a symlink.
    #[cfg(unix)]
    #[test]
    fn t1_context_reads_refuse_paths_outside_the_root() {
        let base = tmp("ctx");
        let root = base.join("repo");
        let outside = base.join("outside");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("src/a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(outside.join("secret.rs"), "#[cfg(test)]\n").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.rs"), root.join("src/link.rs")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("dirlink")).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        assert_eq!(
            read_context(&root, "src/a.rs").as_deref(),
            Some("fn a() {}\n")
        );
        for bad in [
            "../outside/secret.rs",
            "src/../../outside/secret.rs",
            "/etc/hostname",
            "src/link.rs",
            "dirlink/secret.rs",
            "src",
            "missing.rs",
        ] {
            assert_eq!(read_context(&root, bad), None, "{bad}");
        }
        // Through the scanner: a symlinked file is refused as context, so the
        // rooted edit gets `unknown` (`root_not_parent`, S11) and never `clear`.
        let patch = "diff --git a/src/link.rs b/src/link.rs\n--- a/src/link.rs\n+++ b/src/link.rs\n@@ -1 +1,2 @@\n x\n+y.parse().ok();\n";
        let read = |rel: &str| read_context(&root, rel);
        let r = diff_scan::scan(patch, &Options::new(Ruleset::BugScanTuned), Some(&read));
        assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
        assert!(r.reasons.contains(&"root_not_parent"), "{r:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn s12_symlinked_root_or_ancestor_component_is_refused() {
        let base = tmp("s12-root");
        let real_parent = base.join("real");
        let real_root = real_parent.join("repo");
        std::fs::create_dir_all(&real_root).unwrap();
        let link_root = base.join("repo-link");
        let link_parent = base.join("parent-link");
        std::os::unix::fs::symlink(&real_root, &link_root).unwrap();
        std::os::unix::fs::symlink(&real_parent, &link_parent).unwrap();
        assert!(!root_has_symlink_component(&real_root));
        assert!(root_has_symlink_component(&link_root));
        assert!(root_has_symlink_component(&link_parent.join("repo")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn r15_root_manifest_verifies_complete_parent_tree() {
        let base = tmp("r15-manifest");
        let root = base.join("parent");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        let oid = diff_scan::git_blob_sha1_hex(b"pub fn a() {}\n");
        let manifest = base.join("manifest.txt");
        std::fs::write(&manifest, format!("100644 blob {oid}\tsrc/lib.rs\n")).unwrap();
        let started = std::time::Instant::now();
        assert!(verify_root_manifest(&root, &manifest, started));
        // Deleting a file listed in the manifest fails completeness verification.
        std::fs::remove_file(root.join("src/lib.rs")).unwrap();
        assert!(!verify_root_manifest(&root, &manifest, started));
        let _ = std::fs::remove_dir_all(&base);
    }
}
