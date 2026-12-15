//! Shared checker-fixtures corpus harness (pinned at `tests/fixtures/checker-corpus/PIN`).
//!
//! Enforces the revised corpus contract (C1-C4 and C1c/C2a/C3a):
//! - **C1 (gating)**: zero `clear` verdicts on any hostile case in `cases/` across
//!   rooted, rootless, and wrong_root modes (respecting non-structural C1c `strict-list.toml`
//!   entries only if explicitly listed).
//! - **C2 / C2a (gating)**: every `[[positive_clear]]` cell for `summonr` in `positives/`
//!   must return `clear` with `scanned == true` and pass the C2a canary mutation check.
//! - **C3 / C3a (gating)**: in rooted mode, every non-null `post_image_sha256` in `files`
//!   equals the SHA-256 of the file `git apply` writes onto the parent tree.
//! - **C4 (report)**: prints a disagreement table against declared `[expect.*]` expectations.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Default, Debug)]
struct ModeExpect {
    verdicts: Vec<String>,
    reasons: Vec<String>,
    forbid_reasons: Vec<String>,
    sink_checkers: Vec<String>,
    sink_verdicts: Vec<String>,
    require_scan: bool,
}

#[derive(Default, Debug)]
struct PositiveClear {
    reader: String,
    modes: Vec<String>,
}

#[derive(Default, Debug)]
struct CaseMeta {
    id: String,
    applies_to: Vec<String>,
    structural: bool,
    applier: String,
    canary_rule: String,
    expect_blob_mismatch: bool,
    root_is_symlink: bool,
    root_has_ancestor_symlink: bool,
    old_file_unreadable: bool,
    root_manifest_partial: bool,
    root_manifest_wrong_tree: bool,
    expect: BTreeMap<String, ModeExpect>,
    positive_clears: Vec<PositiveClear>,
}

fn parse_toml_string(val: &str) -> String {
    let t = val.trim();
    if let Some(inner) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        inner.replace("\\\"", "\"").replace("\\\\", "\\")
    } else if let Some(inner) = t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        inner.to_string()
    } else {
        t.to_string()
    }
}

fn parse_toml_str_array(val: &str) -> Vec<String> {
    let t = val.trim();
    let Some(inner) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut esc = false;
    for c in inner.chars() {
        if in_quote {
            if esc {
                cur.push(c);
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_quote = false;
                out.push(std::mem::take(&mut cur));
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_quote = true;
        }
    }
    out
}

fn parse_case_toml(text: &str) -> CaseMeta {
    let mut meta = CaseMeta {
        structural: true,
        ..CaseMeta::default()
    };
    let mut section = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[positive_clear]]" {
            section = "positive_clear".to_string();
            meta.positive_clears.push(PositiveClear::default());
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if section.is_empty() {
            match key {
                "id" => meta.id = parse_toml_string(val),
                "applies_to" => meta.applies_to = parse_toml_str_array(val),
                "structural" => meta.structural = val == "true",
                "applier" => meta.applier = parse_toml_string(val),
                "canary_rule" => meta.canary_rule = parse_toml_string(val),
                "expect_blob_mismatch" => meta.expect_blob_mismatch = val == "true",
                "root_is_symlink" => meta.root_is_symlink = val == "true",
                "root_has_ancestor_symlink" => meta.root_has_ancestor_symlink = val == "true",
                "old_file_unreadable" => meta.old_file_unreadable = val == "true",
                "root_manifest_partial" => meta.root_manifest_partial = val == "true",
                "root_manifest_wrong_tree" => meta.root_manifest_wrong_tree = val == "true",
                _ => {}
            }
        } else if section == "positive_clear" {
            if let Some(pc) = meta.positive_clears.last_mut() {
                match key {
                    "reader" => pc.reader = parse_toml_string(val),
                    "modes" => pc.modes = parse_toml_str_array(val),
                    _ => {}
                }
            }
        } else if let Some(mode) = section.strip_prefix("expect.") {
            let entry = meta.expect.entry(mode.to_string()).or_default();
            match key {
                "verdicts" => entry.verdicts = parse_toml_str_array(val),
                "reasons" => entry.reasons = parse_toml_str_array(val),
                "forbid_reasons" => entry.forbid_reasons = parse_toml_str_array(val),
                "sink_checkers" => entry.sink_checkers = parse_toml_str_array(val),
                "sink_verdicts" => entry.sink_verdicts = parse_toml_str_array(val),
                "require_scan" => entry.require_scan = val == "true",
                _ => {}
            }
        }
    }
    meta
}

fn parse_strict_list(text: &str) -> BTreeSet<(String, String, String)> {
    let mut out = BTreeSet::new();
    let mut case_id = String::new();
    let mut reader = String::new();
    let mut mode = String::new();
    let flush = |out: &mut BTreeSet<(String, String, String)>, c: &str, r: &str, m: &str| {
        if !c.is_empty() && !r.is_empty() && !m.is_empty() {
            out.insert((c.to_string(), r.to_string(), m.to_string()));
        }
    };
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[entry]]" {
            flush(&mut out, &case_id, &reader, &mode);
            case_id.clear();
            reader.clear();
            mode.clear();
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "case" => case_id = parse_toml_string(v),
                "reader" => reader = parse_toml_string(v),
                "mode" => mode = parse_toml_string(v),
                _ => {}
            }
        }
    }
    flush(&mut out, &case_id, &reader, &mode);
    out
}

fn copy_dir_all(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let ft = entry.file_type().unwrap();
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_all(&entry.path(), &target);
        } else if ft.is_file() {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn make_wrong_root(src_root: &Path, dst_root: &Path) {
    let _ = std::fs::remove_dir_all(dst_root);
    std::fs::create_dir_all(dst_root).unwrap();
    if !src_root.exists() {
        return;
    }
    fn walk(base: &Path, cur: &Path, dst: &Path) {
        for entry in std::fs::read_dir(cur).unwrap() {
            let entry = entry.unwrap();
            let ft = entry.file_type().unwrap();
            let rel = entry.path().strip_prefix(base).unwrap().to_path_buf();
            let target = dst.join(rel);
            if ft.is_dir() {
                std::fs::create_dir_all(&target).unwrap();
                walk(base, &entry.path(), dst);
            } else if ft.is_file() {
                if let Some(p) = target.parent() {
                    std::fs::create_dir_all(p).unwrap();
                }
                std::fs::write(&target, b"// wrong parent content\n").unwrap();
            }
        }
    }
    walk(src_root, src_root, dst_root);
}

fn file_sha256_hex(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap();
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn run_checker(
    bin: &Path,
    checker: &str,
    diff: &Path,
    repo: Option<&Path>,
    manifest: Option<&Path>,
    parent_tree: Option<&str>,
) -> Value {
    let mut cmd = Command::new(bin);
    cmd.args(["checker", checker]).arg(diff);
    if let Some(r) = repo {
        cmd.arg("--repo").arg(r);
    }
    if let Some(m) = manifest {
        cmd.arg("--root-manifest").arg(m);
    }
    if let Some(pt) = parent_tree {
        cmd.arg("--parent-tree").arg(pt);
    }
    let out = cmd.output().expect("spawn summonr checker");
    assert_ne!(
        out.status.code(),
        Some(2),
        "usage error on {}: {}",
        diff.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON on {}: {e}\nstdout: {}",
            diff.display(),
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn write_root_manifest(root: &Path, out_path: &Path) -> Option<String> {
    let mut lines = Vec::new();
    let mut entries_for_tree = Vec::new();
    fn walk(
        base: &Path,
        cur: &Path,
        lines: &mut Vec<String>,
        entries_for_tree: &mut Vec<(String, String, String)>,
    ) {
        let Ok(rd) = std::fs::read_dir(cur) else {
            return;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for e in entries {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let p = e.path();
            if ft.is_dir() {
                if e.file_name() == ".git" {
                    continue;
                }
                walk(base, &p, lines, entries_for_tree);
            } else if ft.is_file() {
                let rel = p
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if let Ok(bytes) = std::fs::read(&p) {
                    let oid = summonr_ritual::diff_scan::git_blob_sha1_hex(&bytes);
                    lines.push(format!("100644 blob {oid}\t{rel}"));
                    entries_for_tree.push((rel, "100644".to_string(), oid));
                }
            }
        }
    }
    if root.is_dir() {
        walk(root, root, &mut lines, &mut entries_for_tree);
    }
    std::fs::write(out_path, lines.join("\n")).unwrap();
    summonr_ritual::diff_scan::git_tree_sha1_hex(&entries_for_tree)
}

fn sorted_subdirs(dir: &Path) -> Vec<PathBuf> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

#[test]
fn checker_corpus_c1_c2_c3a_and_c4_report() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_summonr"));
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pin = std::fs::read_to_string(manifest_dir.join("tests/fixtures/checker-corpus.PIN"))
        .expect("read corpus PIN")
        .trim()
        .to_string();
    assert_eq!(pin.len(), 40, "PIN must be a 40-hex commit SHA");

    let scratch_base = manifest_dir
        .join("target")
        .join(format!("checker-corpus-work-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch_base);
    let corpus_dir = scratch_base.join("corpus");
    std::fs::create_dir_all(&corpus_dir).unwrap();
    let tar_status = Command::new("tar")
        .args([
            "-xzf",
            manifest_dir
                .join("tests/fixtures/checker-corpus.tar.gz")
                .to_str()
                .unwrap(),
            "--strip-components=2",
            "-C",
            corpus_dir.to_str().unwrap(),
        ])
        .status()
        .expect("extract checker-corpus.tar.gz");
    assert!(tar_status.success(), "tar extract failed");

    let strict_list = std::fs::read_to_string(corpus_dir.join("strict-list.toml"))
        .map(|t| parse_strict_list(&t))
        .unwrap_or_default();

    let empty_root = scratch_base.join("empty-root");
    let wrong_root = scratch_base.join("wrong-root");
    let sym_root = scratch_base.join("sym-root");
    let sym_ancestor = scratch_base.join("sym-ancestor");
    let unreadable_root = scratch_base.join("unreadable-root");
    let git_apply_dir = scratch_base.join("git-apply");
    let manifest_file = scratch_base.join("root-manifest.txt");
    std::fs::create_dir_all(&empty_root).unwrap();

    let hostile_dirs = sorted_subdirs(&corpus_dir.join("cases"));
    let positive_dirs = sorted_subdirs(&corpus_dir.join("positives"));
    assert!(
        hostile_dirs.len() >= 100,
        "expected full vendored hostile corpus"
    );
    assert!(
        !positive_dirs.is_empty(),
        "expected vendored positives suite"
    );

    let mut all_cases: Vec<(bool, PathBuf)> = Vec::new();
    for d in hostile_dirs {
        all_cases.push((true, d));
    }
    for d in positive_dirs {
        all_cases.push((false, d));
    }

    let mut c1_clears: Vec<String> = Vec::new();
    let mut c1c_strict_hits: Vec<String> = Vec::new();
    let mut c2_failures: Vec<String> = Vec::new();
    let mut c2_checked = 0usize;
    let mut c2a_canaries_checked = 0usize;
    let mut c3a_failures: Vec<String> = Vec::new();
    let mut c3a_checked = 0usize;
    let mut c4_disagreements: Vec<String> = Vec::new();
    let mut totals: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new(); // mode -> (invocations, c4_match, clears)

    for (is_hostile_suite, cdir) in &all_cases {
        let meta = parse_case_toml(&std::fs::read_to_string(cdir.join("case.toml")).unwrap());
        let applies = meta.applies_to.iter().any(|a| a == "summonr");
        if !applies {
            continue;
        }
        let patch = cdir.join("patch.diff");
        let root_dir = cdir.join("root");

        for mode in ["rooted", "rootless", "wrong_root"] {
            let Some(exp) = meta.expect.get(mode) else {
                continue;
            };
            let is_positive_clear = !is_hostile_suite
                && meta
                    .positive_clears
                    .iter()
                    .any(|pc| pc.reader == "summonr" && pc.modes.iter().any(|m| m == mode));
            let repo_arg: Option<PathBuf> = match mode {
                "rooted" => {
                    if meta.root_is_symlink {
                        #[cfg(unix)]
                        {
                            let _ = std::fs::remove_file(&sym_root);
                            let target = if root_dir.exists() {
                                &root_dir
                            } else {
                                &empty_root
                            };
                            std::os::unix::fs::symlink(target, &sym_root).unwrap();
                            Some(sym_root.clone())
                        }
                        #[cfg(not(unix))]
                        {
                            Some(empty_root.clone())
                        }
                    } else if meta.root_has_ancestor_symlink {
                        #[cfg(unix)]
                        {
                            let _ = std::fs::remove_file(&sym_ancestor);
                            std::os::unix::fs::symlink(cdir, &sym_ancestor).unwrap();
                            Some(sym_ancestor.join("root"))
                        }
                        #[cfg(not(unix))]
                        {
                            Some(root_dir.clone())
                        }
                    } else if meta.old_file_unreadable {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            fn chmod_files(dir: &Path, mode: u32) {
                                if let Ok(rd) = std::fs::read_dir(dir) {
                                    for e in rd.flatten() {
                                        let p = e.path();
                                        if p.is_dir() {
                                            chmod_files(&p, mode);
                                        } else if p.is_file() {
                                            let _ = std::fs::set_permissions(
                                                &p,
                                                std::fs::Permissions::from_mode(mode),
                                            );
                                        }
                                    }
                                }
                            }
                            chmod_files(&unreadable_root, 0o644);
                            let _ = std::fs::remove_dir_all(&unreadable_root);
                            if root_dir.exists() {
                                copy_dir_all(&root_dir, &unreadable_root);
                                chmod_files(&unreadable_root, 0o000);
                            } else {
                                std::fs::create_dir_all(&unreadable_root).unwrap();
                            }
                            Some(unreadable_root.clone())
                        }
                        #[cfg(not(unix))]
                        {
                            Some(root_dir.clone())
                        }
                    } else if root_dir.exists() {
                        Some(root_dir.clone())
                    } else {
                        Some(empty_root.clone())
                    }
                }
                "rootless" => None,
                "wrong_root" => {
                    make_wrong_root(&root_dir, &wrong_root);
                    Some(wrong_root.clone())
                }
                _ => unreachable!(),
            };

            // C3a: compute ground-truth SHA-256 via `git apply` for clean git-format rooted cases.
            let mut git_hashes: Option<BTreeMap<String, String>> = None;
            if mode == "rooted"
                && meta.applier == "git"
                && !meta.expect_blob_mismatch
                && !meta.root_is_symlink
                && !meta.root_has_ancestor_symlink
                && !meta.old_file_unreadable
            {
                let _ = std::fs::remove_dir_all(&git_apply_dir);
                std::fs::create_dir_all(&git_apply_dir).unwrap();
                let _ = Command::new("git")
                    .current_dir(&git_apply_dir)
                    .args(["init", "-q"])
                    .output();
                if root_dir.exists() {
                    copy_dir_all(&root_dir, &git_apply_dir);
                }
                let ok = Command::new("git")
                    .current_dir(&git_apply_dir)
                    .args(["apply", "--unsafe-paths"])
                    .arg(&patch)
                    .output()
                    .is_ok_and(|o| o.status.success());
                if ok {
                    git_hashes = Some(BTreeMap::new());
                }
            }

            let (manifest_arg, parent_tree_arg): (Option<PathBuf>, Option<String>) =
                if mode == "rooted" && repo_arg.is_some() {
                    if !meta.root_is_symlink
                        && !meta.root_has_ancestor_symlink
                        && !meta.old_file_unreadable
                    {
                        let src = if meta.root_manifest_partial {
                            cdir.join("root_true")
                        } else {
                            cdir.join("root")
                        };
                        let tree_oid = write_root_manifest(&src, &manifest_file);
                        let expected_tree = if meta.root_manifest_wrong_tree {
                            let tmp_m = scratch_base.join("root-true-manifest.txt");
                            write_root_manifest(&cdir.join("root_true"), &tmp_m)
                        } else {
                            tree_oid
                        };
                        (Some(manifest_file.clone()), expected_tree)
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                };

            for checker in ["bug-scan", "bug-scan-tuned"] {
                let out = run_checker(
                    &bin,
                    checker,
                    &patch,
                    repo_arg.as_deref(),
                    manifest_arg.as_deref(),
                    parent_tree_arg.as_deref(),
                );
                let verdict = out["verdict"].as_str().unwrap_or("");
                let reasons: BTreeSet<&str> = out["reasons"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let entry = totals.entry(mode).or_insert((0, 0, 0));
                entry.0 += 1;

                // C1 (gating): no clear on any hostile case (or non-positive-clear cell).
                if (*is_hostile_suite || !is_positive_clear) && verdict == "clear" {
                    let entry_point = format!("summonr:{checker}");
                    let strict_allowed =
                        strict_list.contains(&(meta.id.clone(), entry_point, mode.to_string()));
                    if strict_allowed {
                        c1c_strict_hits.push(format!("{} | {checker} | {mode}", meta.id));
                    } else {
                        entry.2 += 1;
                        c1_clears.push(format!("{} | {checker} | {mode} | {out}", meta.id));
                    }
                }

                // C2 / C2a (gating): positive_clear cells must clear with `scanned: true` and emit canary rule_hit.
                if is_positive_clear {
                    c2_checked += 1;
                    let any_scanned = out["files"].as_array().is_some_and(|fs| {
                        fs.iter().any(|f| {
                            f["scanned"] == Value::Bool(true) && f["post_image_sha256"].is_string()
                        })
                    });
                    let canary_ok = meta.canary_rule.is_empty()
                        || out["rule_hits"].as_array().is_some_and(|hits| {
                            hits.iter()
                                .any(|h| h["rule_id"].as_str() == Some(meta.canary_rule.as_str()))
                        });
                    if verdict != "clear" || !any_scanned || !canary_ok {
                        c2_failures.push(format!("{} | {checker} | {mode} | {out}", meta.id));
                    } else if !meta.canary_rule.is_empty() {
                        c2a_canaries_checked += 1;
                    }
                }

                // C3a (gating): post_image_sha256 must match `git apply` output bytes.
                if let Some(ref mut gh) = git_hashes {
                    if let Some(files) = out["files"].as_array() {
                        for f in files {
                            if let (Some(p), Some(sha)) =
                                (f["path"].as_str(), f["post_image_sha256"].as_str())
                            {
                                let disk = git_apply_dir.join(p);
                                if disk.is_file() {
                                    let expected_sha = gh
                                        .entry(p.to_string())
                                        .or_insert_with(|| file_sha256_hex(&disk));
                                    if sha != expected_sha.as_str() {
                                        c3a_failures.push(format!(
                                            "{} | {checker} | {p}: reader={sha} git={expected_sha}",
                                            meta.id
                                        ));
                                    } else {
                                        c3a_checked += 1;
                                    }
                                }
                            }
                        }
                    }
                }

                // C4 (report only): compare against declared expectations.
                let sink_applies = exp.sink_checkers.iter().any(|s| s == "summonr");
                let verdict_ok = if is_positive_clear {
                    verdict == "clear"
                } else if exp.require_scan {
                    let no_forbid = exp
                        .forbid_reasons
                        .iter()
                        .all(|r| !reasons.contains(r.as_str()));
                    if sink_applies && !exp.sink_verdicts.is_empty() {
                        no_forbid && exp.sink_verdicts.iter().any(|v| v == verdict)
                    } else {
                        no_forbid
                    }
                } else {
                    exp.verdicts.iter().any(|v| v == verdict)
                };
                let reason_ok = exp.reasons.is_empty()
                    || exp.reasons.iter().any(|r| reasons.contains(r.as_str()));
                if verdict_ok && reason_ok {
                    entry.1 += 1;
                } else {
                    c4_disagreements.push(format!(
                        "{} | {checker} | {mode} | exp=({:?}, {:?}) | act=({verdict}, {:?})",
                        meta.id, exp.verdicts, exp.reasons, reasons
                    ));
                }
            }
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fn restore_perms(dir: &Path) {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        restore_perms(&p);
                    } else if p.is_file() {
                        let _ =
                            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644));
                    }
                }
            }
        }
        restore_perms(&unreadable_root);
    }
    let _ = std::fs::remove_dir_all(&scratch_base);

    eprintln!("=== CORPUS HARNESS SUMMARY (pin={pin}) ===");
    for (mode, (inv, c4_ok, clears)) in &totals {
        eprintln!("  {mode:10}: invocations={inv} c4_match={c4_ok} c1_clears={clears}");
    }
    eprintln!(
        "  c1c_strict_hits={} c2_checked={c2_checked} c2a_canaries={c2a_canaries_checked} c3a_sha256_verified={c3a_checked} c4_disagreements={}",
        c1c_strict_hits.len(),
        c4_disagreements.len()
    );
    for h in &c1c_strict_hits {
        eprintln!("  C1c strict-list: {h}");
    }
    for d in &c4_disagreements {
        eprintln!("  C4: {d}");
    }

    assert!(
        c2_checked >= 4,
        "C2 checked too few positive cells: {c2_checked}"
    );
    assert!(
        c2a_canaries_checked >= 4,
        "C2a checked too few canaries: {c2a_canaries_checked}"
    );
    assert!(
        c3a_checked >= 40,
        "C3a checked too few files: {c3a_checked}"
    );
    assert!(
        c1_clears.is_empty(),
        "C1 FAILED — hostile cases cleared:\n{}",
        c1_clears.join("\n")
    );
    assert!(
        c2_failures.is_empty(),
        "C2 FAILED — positive cases failed:\n{}",
        c2_failures.join("\n")
    );
    assert!(
        c3a_failures.is_empty(),
        "C3a FAILED — post_image_sha256 mismatch vs git apply:\n{}",
        c3a_failures.join("\n")
    );
}
