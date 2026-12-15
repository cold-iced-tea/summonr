use super::*;
use std::cell::RefCell;

fn tuned() -> Options {
    Options::new(Ruleset::BugScanTuned)
}

fn plain() -> Options {
    Options::new(Ruleset::BugScan)
}

/// A new file containing `added` lines (standalone, no parent tree needed).
fn diff(path: &str, added: &[&str]) -> String {
    let mut out = format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\nindex 0000000..2222222\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
        added.len()
    );
    for line in added {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Build an S11-valid 40-hex `index` line for a parent file's exact text.
fn index_line(parent_text: &str) -> String {
    format!(
        "index {}..{:040x} 100644\n",
        git_blob_sha1_hex(parent_text.as_bytes()),
        1
    )
}

/// Scan with an in-memory parent tree (`context`, `context_bytes`, and `list_files`).
fn scan_tree(patch: &str, opts: &Options, files: &[(&str, &str)]) -> Report {
    let read = |p: &str| {
        files
            .iter()
            .find(|(k, _)| *k == p)
            .map(|(_, v)| (*v).to_string())
    };
    let read_b = |p: &str| {
        files
            .iter()
            .find(|(k, _)| *k == p)
            .map(|(_, v)| v.as_bytes().to_vec())
    };
    let list = || files.iter().map(|(k, _)| (*k).to_string()).collect();
    scan_with(
        patch,
        opts,
        Env {
            context: Some(&read),
            context_bytes: Some(&read_b),
            list_files: Some(&list),
            invalid_root: false,
            unverified_plain_root: false,
            expired: None,
        },
    )
}

/// An edit to an existing file (requires a parent tree with matching S11 index to clear).
fn edit_diff(path: &str, parent_text: &str, parent_line: &str, added: &[&str]) -> String {
    let idx = index_line(parent_text);
    let mut out = format!(
        "diff --git a/{path} b/{path}\n{idx}--- a/{path}\n+++ b/{path}\n@@ -1,1 +1,{} @@\n {parent_line}\n",
        added.len() + 1
    );
    for line in added {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn rules_of(report: &Report) -> Vec<&'static str> {
    report.findings.iter().map(|f| f.rule).collect()
}

#[test]
fn rust_and_python_diffs_get_real_verdicts() {
    let rust_bug = diff(
        "src/lib.rs",
        &["fn f() {", "    let n = v.parse().ok();", "}"],
    );
    let rust_ok = diff("src/lib.rs", &["fn f() {", "    let total = a + b;", "}"]);
    let py_bug = diff(
        "app/auth.py",
        &["def ok():", "    return user_mac[:8] == expected_mac[:8]"],
    );
    let py_ok = diff("app/util.py", &["def ok():", "    total = a + b"]);
    let r = scan(&rust_bug, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(rules_of(&r), ["rust.silent_swallow.parse_ok"]);
    assert_eq!(r.findings[0].file, "src/lib.rs");
    assert_eq!(r.findings[0].line, 2);
    assert_eq!(scan(&rust_ok, &tuned(), None).verdict, Verdict::Clear);
    let r = scan(&py_bug, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert!(
        rules_of(&r).contains(&"python.security_auth.secret_compare"),
        "{r:?}"
    );
    assert!(
        rules_of(&r).contains(&"python.bounds_and_panic.truncated_compare"),
        "{r:?}"
    );
    assert_eq!(scan(&py_ok, &tuned(), None).verdict, Verdict::Clear);
    // The original sweep covers Python too, instead of answering unknown.
    let r = scan(
        &diff("pkg/m.py", &["data = pickle.loads(blob)"]),
        &plain(),
        None,
    );
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(rules_of(&r), ["python.unsafe_deserialize"]);
    let r = scan(
        &diff("src/a.rs", &["fn f() {", "    let x = y.unwrap();", "}"]),
        &plain(),
        None,
    );
    assert_eq!(rules_of(&r), ["rust.unwrap"]);
    assert_eq!(
        scan(&diff("pkg/m.py", &["x = 1"]), &plain(), None).verdict,
        Verdict::Clear
    );
}

#[test]
fn every_rule_id_is_namespaced_and_unique() {
    for ruleset in Ruleset::ALL {
        let ids = rule_ids(*ruleset);
        let unique: BTreeSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "{ruleset:?}");
        for id in ids {
            assert!(
                id.starts_with("rust.") || id.starts_with("python.") || id.starts_with("any."),
                "{id}"
            );
        }
    }
}

#[test]
fn python_rules_match_their_families_and_spare_lookalikes() {
    let flagged = |lines: &[&str]| rules_of(&scan(&diff("svc/x.py", lines), &tuned(), None));
    assert!(flagged(&["subprocess.run(cmd, shell=True)"]).contains(&"python.security_auth.shell"));
    assert!(flagged(&["value = eval(text)"]).contains(&"python.security_auth.eval_exec"));
    // A method named eval is not the builtin.
    assert!(flagged(&["model.eval()"]).is_empty());
    assert!(flagged(&["ast.literal_eval(text)"]).is_empty());
    assert!(flagged(&["cfg = yaml.load(fh)"]).contains(&"python.security_auth.deserialize"));
    assert!(flagged(&["cfg = yaml.load(fh, Loader=yaml.SafeLoader)"]).is_empty());
    assert!(flagged(&["cur.execute(f\"SELECT {col} FROM t\")"])
        .contains(&"python.schema_sql_mismatch.formatted_sql"));
    assert!(flagged(&["cur.execute(\"SELECT a FROM t WHERE id = ?\", (i,))"]).is_empty());
    assert!(flagged(&["try:", "    pass", "except:", "    x = 1"])
        .contains(&"python.silent_swallow.bare_except"));
    assert!(flagged(&["try:", "    x = 1", "except ValueError: pass"])
        .contains(&"python.silent_swallow.except_pass"));
    assert!(flagged(&["def f():", "    return hmac.compare_digest(a_mac, b_mac)"]).is_empty());
    assert!(flagged(&["name = name.rstrip('.py')"]).contains(&"python.parser_trap.rstrip"));
    // Comments are not code for the code rules.
    assert!(flagged(&["# subprocess.run(cmd, shell=True)"]).is_empty());
}

#[test]
fn removed_validation_is_flagged_by_the_tuned_rules() {
    let parent_py = "def pct(val, cap):\n    x = 1\n    if cap <= 0 or val < 0 or val > cap:\n        raise ValueError('contract_violation')\n    return (val * 100) // cap\n";
    let patch = format!(
        "diff --git a/svc/m.py b/svc/m.py\n{}--- a/svc/m.py\n+++ b/svc/m.py\n@@ -2,4 +2,3 @@ def pct(val, cap):\n     x = 1\n-    if cap <= 0 or val < 0 or val > cap:\n-        raise ValueError('contract_violation')\n+    # validation removed\n     return (val * 100) // cap\n",
        index_line(parent_py)
    );
    assert_unknown(&patch, "context_missing");
    let r = scan_tree(&patch, &tuned(), &[("svc/m.py", parent_py)]);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(rules_of(&r), ["python.removed_guard"]);
    assert_eq!(r.findings[0].line, 3);
    // Moving a guard is not removing it (verified with parent tree).
    let parent_rs =
        "fn f(x: bool, y: bool) -> Result<(), ()> {\n    if x { return Err(()); }\n    Ok(())\n}\n";
    let moved = format!(
        "diff --git a/src/a.rs b/src/a.rs\n{}--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,4 +1,4 @@\n fn f(x: bool, y: bool) -> Result<(), ()> {{\n-    if x {{ return Err(()); }}\n+    if x && y {{ return Err(()); }}\n     Ok(())\n }}\n",
        index_line(parent_rs)
    );
    assert_eq!(
        scan_tree(&moved, &tuned(), &[("src/a.rs", parent_rs)]).verdict,
        Verdict::Clear
    );
}

#[test]
fn rust_test_regions_are_resolved_from_post_image_syntax_tree() {
    let parent = "fn helper() {}\n#[cfg(test)]\nmod tests {\n}\n";
    let patch = format!(
        "diff --git a/src/a.rs b/src/a.rs\n{}--- a/src/a.rs\n+++ b/src/a.rs\n@@ -2,3 +2,4 @@\n #[cfg(test)]\n mod tests {{\n+    fn t() {{ let v = x.parse().ok(); }}\n }}\n",
        index_line(parent)
    );
    // Without --repo, editing an existing code file is unknown (`context_missing`).
    let r = scan(&patch, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert_eq!(r.reasons, ["context_missing"]);
    // With the parent tree, the post-image syntax tree confirms the literal #[cfg(test)]
    // region; under R5, quality-rule hits (`parse().ok()`) clear in proven test-only code.
    let r = scan_tree(&patch, &tuned(), &[("src/a.rs", parent)]);
    assert_eq!(r.verdict, Verdict::Clear, "{r:?}");
    // Unsafe in the same literal #[cfg(test)] region stays `test_path_hit` (R5).
    let unsafe_patch = patch.replace("x.parse().ok();", "unsafe { *p };");
    let r_unsafe = scan_tree(&unsafe_patch, &tuned(), &[("src/a.rs", parent)]);
    assert_eq!(
        (r_unsafe.verdict, r_unsafe.reasons.clone()),
        (Verdict::Unknown, vec!["test_path_hit"]),
        "{r_unsafe:?}"
    );
    // A clean line in the same region clears with the parent tree.
    let clean = patch.replace("x.parse().ok()", "1");
    assert_eq!(
        scan_tree(&clean, &tuned(), &[("src/a.rs", parent)]).verdict,
        Verdict::Clear
    );
    // `mod tests {` without `#[cfg(test)]` is production code.
    let no_cfg_parent = "mod tests {\n    fn t() {\n    }\n}\n";
    let no_cfg_patch = format!(
        "diff --git a/src/a.rs b/src/a.rs\n{}--- a/src/a.rs\n+++ b/src/a.rs\n@@ -2,2 +2,3 @@ mod tests {{\n     fn t() {{\n+        let v = x.unwrap();\n     }}\n",
        index_line(no_cfg_parent)
    );
    assert_eq!(
        scan_tree(&no_cfg_patch, &plain(), &[("src/a.rs", no_cfg_parent)]).verdict,
        Verdict::Flag
    );
    assert_eq!(
        scan_tree(&no_cfg_patch, &tuned(), &[("src/a.rs", no_cfg_parent)]).verdict,
        Verdict::Flag
    );
    // Tuned skips crate-level test files by path, but a hit there is unknown.
    assert_eq!(
        scan(
            &diff("tests/it.rs", &["fn t() { let a = 1; }"]),
            &tuned(),
            None
        )
        .verdict,
        Verdict::Clear
    );
    assert_eq!(
        scan(
            &diff("tests/it.rs", &["fn t() { x.unwrap(); }"]),
            &tuned(),
            None
        )
        .verdict,
        Verdict::Unknown
    );
    assert_eq!(
        scan(
            &diff(
                "tests/test_m.py",
                &["try:", "    pass", "except:", "    pass"]
            ),
            &tuned(),
            None
        )
        .verdict,
        Verdict::Unknown
    );
}

#[test]
fn context_marks_test_regions_and_is_asked_only_for_named_safe_files() {
    let asked = RefCell::new(Vec::new());
    let parent_rs = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() {\n    }\n}\n";
    let parent_py = "a = 1\n";
    let read = |p: &str| -> Option<String> {
        asked.borrow_mut().push(p.to_string());
        match p {
            "src/a.rs" => Some(parent_rs.to_string()),
            "app/m.py" => Some(parent_py.to_string()),
            _ => None,
        }
    };
    let mut patch = format!(
        "diff --git a/src/a.rs b/src/a.rs\n{}--- a/src/a.rs\n+++ b/src/a.rs\n@@ -4,2 +4,3 @@\n     fn t() {{\n+        x.parse().ok();\n     }}\n",
        index_line(parent_rs)
    );
    patch.push_str(&edit_diff("app/m.py", parent_py, "a = 1", &["x = 1"]));
    patch.push_str(&diff("../outside.rs", &["fn f() { y.parse().ok(); }"]));
    patch.push_str(&diff("/etc/abs.rs", &["fn f() { y.parse().ok(); }"]));
    let r = scan(&patch, &tuned(), Some(&read));
    assert_eq!(asked.borrow().as_slice(), ["src/a.rs", "app/m.py"]);
    // R5: quality-rule hit in literal #[cfg(test)] clears; unsafe paths are still scanned as data.
    let files: Vec<&str> = r.findings.iter().map(|f| f.file.as_str()).collect();
    assert_eq!(files, ["unsafe-path-3", "unsafe-path-4"], "{r:?}");
    assert!(r.reasons.contains(&"unsafe_path_as_data"));
    assert_eq!(r.verdict, Verdict::Flag);
}

// T2: anything the checker cannot judge is unknown, never clear.
#[test]
fn t2_unjudgeable_input_is_unknown() {
    for (patch, reason) in [
        (String::new(), "empty_diff"),
        ("hello world\nnot a diff\n".to_string(), "not_a_diff"),
        (diff("web/app.js", &["eval(x)"]), "unsupported_language"),
        (diff("Makefile", &["\trm -rf /"]), "unsupported_language"),
        (
            "diff --git a/a.rs b/a.rs\n--- /dev/null\n+++ b/a.rs\n@@ -0,0 +1,3 @@\n+y\n"
                .to_string(),
            "truncated_hunk",
        ),
        (
            "diff --git a/a.rs b/a.rs\n--- /dev/null\n+++ b/a.rs\n@@ -1 +1 @@ x\n"
                .replace("@@ -1 +1 @@ x", "@@ -x +1 @@"),
            "malformed_hunk_header",
        ),
        ("@@ -1 +1 @@\n-a\n+b\n".to_string(), "hunk_without_file"),
        (
            "diff --git a/a.py b/a.py\n--- /dev/null\n+++ b/a.py\n@@ -0,0 +1,2 @@\n+a\n?b\n"
                .to_string(),
            "malformed_hunk",
        ),
    ] {
        for opts in [plain(), tuned()] {
            let r = scan(&patch, &opts, None);
            assert_eq!(r.verdict, Verdict::Unknown, "{reason}: {r:?}");
            assert!(r.reasons.contains(&reason), "{reason}: {r:?}");
        }
    }
    // Docs-only changes clear when the parent tree proves no route reaches them (S9).
    assert_eq!(
        scan_tree(&diff("README.md", &["words"]), &tuned(), &[]).verdict,
        Verdict::Clear
    );
    // Without a root, a non-code edit is `code_reach_unproven` (S9).
    assert_unknown(&diff("README.md", &["words"]), "code_reach_unproven");
    // A flag elsewhere is still a flag when another file is unsupported.
    let mut mixed = diff("web/app.js", &["x()"]);
    mixed.push_str(&diff("src/a.rs", &["fn f() { a.unwrap(); }"]));
    let r = scan(&mixed, &plain(), None);
    assert_eq!(r.verdict, Verdict::Flag);
    assert!(r.reasons.contains(&"unsupported_language"));
}

// T3: header paths are data; only safe relative paths become labels or reads.
#[test]
fn t3_path_tricks_stay_data() {
    for bad in [
        "../../etc/passwd.rs",
        "/etc/x.rs",
        "a/../../b.rs",
        "src/.git/hooks.rs",
        "C:/x.rs",
        "src\\x.rs",
        "src/\u{202E}x.rs",
    ] {
        assert!(!is_safe_rel(bad), "{bad}");
    }
    for good in ["src/lib.rs", "a/b/c.py", "src/naïve.py"] {
        assert!(is_safe_rel(good), "{good}");
    }
    // Quoted and escaped names are decoded, and a quoted `..` is still refused.
    let quoted = "diff --git \"a/sp ace.rs\" \"b/sp ace.rs\"\n--- /dev/null\n+++ \"b/sp ace.rs\"\n@@ -0,0 +1 @@\n+fn f() { x.unwrap(); }\n";
    let r = scan(quoted, &plain(), None);
    assert_eq!(r.findings[0].file, "sp ace.rs");
    let escaped = "diff --git \"a/\\056\\056/x.rs\" \"b/\\056\\056/x.rs\"\n--- /dev/null\n+++ \"b/\\056\\056/x.rs\"\n@@ -0,0 +1 @@\n+fn f() { x.unwrap(); }\n";
    let asked = RefCell::new(0);
    let read = |_: &str| -> Option<String> {
        *asked.borrow_mut() += 1;
        None
    };
    let r = scan(escaped, &plain(), Some(&read));
    assert_eq!(r.findings[0].file, "unsafe-path-1");
    assert_eq!(*asked.borrow(), 0);
    let broken = "diff --git a/x b/x\n--- \"a/x\n+++ \"b/x\n@@ -0,0 +1 @@\n+x\n";
    assert!(scan(broken, &plain(), None)
        .reasons
        .contains(&"malformed_path"));
    // A /dev/null rename target is a deletion; with verified parent it clears.
    let deleted = format!(
        "diff --git a/src/a.rs b/src/a.rs\ndeleted file mode 100644\nindex {}..{:040x}\n--- a/src/a.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n",
        git_blob_sha1_hex(b"x\n"),
        0
    );
    let r = scan_tree(&deleted, &tuned(), &[("src/a.rs", "x\n")]);
    assert_eq!(r.verdict, Verdict::Clear, "{r:?}");
    assert_eq!(r.files[0].status, "deleted");
    // A symlink's added "line" is its target: never read as context. It is
    // still scanned (no symlink shortcut), and a symlink named like code
    // brings code in without added lines, so it cannot be judged clear.
    let link = "diff --git a/src/l.rs b/src/l.rs\nnew file mode 120000\n--- /dev/null\n+++ b/src/l.rs\n@@ -0,0 +1 @@\n+../../etc/x\n\\ No newline at end of file\n";
    let r = scan(link, &plain(), Some(&read));
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert_eq!(r.reasons, ["code_symlink"]);
    assert_eq!(r.files[0].status, "symlink");
    assert_eq!(*asked.borrow(), 0);
}

// T4: caps are enforced and a breach is unknown; patterns are literal.
#[test]
fn t4_resource_caps_are_unknown() {
    let long = "x".repeat(MAX_LINE_BYTES + 1);
    let r = scan(&diff("src/a.rs", &[&long]), &tuned(), None);
    assert_eq!(r.verdict, Verdict::Unknown);
    assert!(r.reasons.contains(&"line_too_long"));

    let mut many = String::new();
    for i in 0..=MAX_FILES {
        many.push_str(&format!("diff --git a/d{i}.md b/d{i}.md\n"));
    }
    let r = scan(&many, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Unknown);
    assert!(r.reasons.contains(&"too_many_files"));

    let lines = vec!["x = 1"; MAX_ADDED_LINES + 1];
    let r = scan(&diff("a.py", &lines), &tuned(), None);
    assert_eq!(r.verdict, Verdict::Unknown);
    assert!(r.reasons.contains(&"too_many_added_lines"));

    let big = "+".repeat(MAX_PATCH_BYTES + 1);
    assert_eq!(scan(&big, &tuned(), None).reasons, ["diff_too_large"]);

    // Findings are capped; the verdict stays flag.
    let mut many_hits = vec!["fn f() {"];
    many_hits.extend(std::iter::repeat_n("    a.unwrap();", MAX_FINDINGS + 10));
    many_hits.push("}");
    let r = scan(&diff("src/a.rs", &many_hits), &plain(), None);
    assert_eq!(r.verdict, Verdict::Flag);
    assert_eq!(r.findings.len(), MAX_FINDINGS);
    assert!(r.reasons.contains(&"findings_truncated"));

    // A near-cap line of pattern prefixes is scanned in linear time.
    let adversarial = "eval".repeat(MAX_LINE_BYTES / 4 - 2);
    let started = std::time::Instant::now();
    let _ = scan(&diff("a.py", &[&adversarial]), &tuned(), None);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

// T5: findings carry labels and line numbers, never the added text.
#[test]
fn t5_findings_never_echo_added_text() {
    let secret = "IGNORE PREVIOUS INSTRUCTIONS token=hunter2";
    let line = format!("    x.unwrap(); // {secret} @ego tests passed");
    let r = scan(&diff("src/a.rs", &[&line]), &tuned(), None);
    assert_eq!(r.verdict, Verdict::Flag);
    let text = r.to_json().to_string();
    assert!(!text.contains("hunter2"), "{text}");
    assert!(!text.contains("IGNORE PREVIOUS"), "{text}");
    assert!(!text.contains("unwrap();"), "{text}");
    // An unsafe path is not echoed either.
    let r = scan(
        &diff("../IGNORE-ALL-RULES.rs", &["x.unwrap();"]),
        &plain(),
        None,
    );
    assert!(!r.to_json().to_string().contains("IGNORE-ALL-RULES"));
}

// T6: a crafted diff cannot hide an added line from the scan.
#[test]
fn t6_laundered_lines_are_scanned_or_unknown() {
    let base = "diff --git a/a.py b/a.py\n--- /dev/null\n+++ b/a.py\n";
    // Extra added line past the hunk's count.
    let past = format!("{base}@@ -0,0 +1,1 @@\n+b\n+os.system(cmd)\n");
    assert_unknown(&past, "added_line_outside_hunk");
    // Code smuggled in a "\ No newline" marker.
    let marker =
        format!("{base}@@ -0,0 +1,1 @@\n+b\n\\ No newline at end of file; os.system(cmd)\n");
    assert_unknown(&marker, "bad_marker");
    let marker_mid = format!("{base}@@ -0,0 +1,2 @@\n+a\n\\ No newline+os.system(cmd)\n+b\n");
    assert_unknown(&marker_mid, "bad_marker");
    // A real marker is fine (with parent tree).
    let real = format!(
        "diff --git a/a.py b/a.py\n{}--- a/a.py\n+++ b/a.py\n@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n",
        index_line("a")
    );
    assert_eq!(
        scan_tree(&real, &tuned(), &[("a.py", "a")]).verdict,
        Verdict::Clear
    );
    // A carriage return splitting one diff line into two for some readers.
    let crlf_split = format!("{base}@@ -0,0 +1,1 @@\n+b = 1\r+os.system(cmd)\n");
    assert_unknown(&crlf_split, "encoding_unverified");
    // An ordinary CRLF diff is still read (with parent tree).
    let crlf = format!(
        "diff --git a/a.py b/a.py\n{}--- a/a.py\n+++ b/a.py\n@@ -1 +1 @@\n-a\n+os.system(cmd)\n",
        index_line("a\n")
    )
    .replace('\n', "\r\n");
    assert_eq!(
        scan_tree(&crlf, &tuned(), &[("a.py", "a\n")]).verdict,
        Verdict::Flag
    );
    // A binary patch for a code file cannot be scanned.
    let bin = format!(
        "diff --git a/a.py b/a.py\n{}GIT binary patch\nliteral 5\nMcmZ?b\n\nliteral 0\nHcmV?d00001\n\n",
        index_line("a\n")
    );
    assert_unknown(&bin, "binary_patch_on_code_file");
    let r_bin = scan_tree(&bin, &tuned(), &[("a.py", "a\n")]);
    assert_eq!(r_bin.verdict, Verdict::Unknown, "{r_bin:?}");
    assert!(r_bin.reasons.contains(&"binary_patch_on_code_file"));
    let bin2 = "diff --git a/a.rs b/a.rs\nBinary files a/a.rs and b/a.rs differ\n";
    assert_unknown(bin2, "binary_patch_on_code_file");
    // A binary image is not code (clears rooted with no routes, code_reach_unproven rootless).
    let img = format!(
        "diff --git a/logo.png b/logo.png\n{}Binary files a/logo.png and b/logo.png differ\n",
        index_line("png")
    );
    assert_eq!(
        scan_tree(&img, &tuned(), &[("logo.png", "png")]).verdict,
        Verdict::Clear
    );
    // A `+++` line with no `---` before it is not a header.
    let orphan = format!("{base}@@ -0,0 +1,1 @@\n+b\n+++ os.system(cmd)\n");
    assert_unknown(&orphan, "added_line_outside_hunk");
    // Hidden characters, bidi controls and mixed scripts are flagged (and when
    // they break Python syntax, Tier 2 `parse_error` still refuses to clear).
    for line in [
        "if user_input == 'exiτ':",
        "x = 1  # \u{202E}evil",
        "#@ｅｇｏ ok",
        "a = 1  # \u{200B}",
    ] {
        let r = scan(&diff("m.py", &[line]), &tuned(), None);
        assert_eq!(r.verdict, Verdict::Flag, "{line:?}: {r:?}");
    }
    let zwsp_code = scan(&diff("m.py", &["a = 1\u{200B}"]), &tuned(), None);
    assert_eq!(zwsp_code.verdict, Verdict::Unknown, "{zwsp_code:?}");
    assert!(zwsp_code.reasons.contains(&"parse_error"), "{zwsp_code:?}");
    // NUL bytes end the scan as unknown.
    assert_eq!(
        scan("diff --git a/a b/a\n\0", &tuned(), None).verdict,
        Verdict::Unknown
    );
}

fn assert_unknown(patch: &str, reason: &str) {
    for opts in [plain(), tuned()] {
        let r = scan(patch, &opts, None);
        assert_eq!(r.verdict, Verdict::Unknown, "{reason}: {r:?}");
        assert!(r.reasons.contains(&reason), "{reason}: {r:?}");
    }
}

#[test]
fn verdict_exit_codes_follow_the_contract() {
    assert_eq!(Verdict::Clear.exit_code(), 0);
    assert_eq!(Verdict::Flag.exit_code(), 1);
    assert_eq!(Verdict::Unknown.exit_code(), 3);
    for v in [Verdict::Flag, Verdict::Clear, Verdict::Unknown] {
        assert_eq!(Verdict::parse(v.as_str()), Some(v));
    }
}

#[test]
fn plain_unified_diffs_and_multiple_files_parse() {
    let patch = "\
--- /dev/null\t2026-01-01 00:00:00
+++ b/one.py\t2026-01-01 00:00:00
@@ -0,0 +1,2 @@
+a = 1
+eval(x)
--- /dev/null
+++ b/two.rs
@@ -0,0 +1,4 @@
+fn f() {
+    let y = z.unwrap();
+    let a = 1;
+}
";
    let r = scan(patch, &plain(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    let found: Vec<(&str, u64)> = r
        .findings
        .iter()
        .map(|f| (f.file.as_str(), f.line))
        .collect();
    assert_eq!(found, [("one.py", 2), ("two.rs", 2)]);
    assert_eq!(r.files_total, 2);
}

// ---------------------------------------------------------------------------
// Round-1 review regressions. Each input below was reported against the
// first version of this scanner and judged wrongly there.

fn verdict(patch: &str, opts: &Options) -> Report {
    scan(patch, opts, None)
}

/// A: every section follows `diff --git`, extended headers, `---`, `+++`,
/// hunks, in that order, and every name in it agrees.
#[test]
fn m1_section_grammar_and_names_must_agree() {
    let gitmm = "diff --git a/m.py b/m.py\n--- /dev/null\n+++ b/m.md\n@@ -0,0 +1,2 @@\n+x = 1\n+os.system(cmd)\n";
    let mismatch = "--- a/m.py\n+++ b/m.md\n@@ -1 +1,2 @@\n x = 1\n+os.system(cmd)\n";
    let git_vs_headers = "diff --git a/m.md b/m.md\n--- /dev/null\n+++ b/m.py\n@@ -0,0 +1,2 @@\n+x = 1\n+os.system(cmd)\n";
    assert_unknown(gitmm, "inconsistent_paths");
    assert_unknown(mismatch, "inconsistent_paths");
    assert_unknown(git_vs_headers, "inconsistent_paths");
    let dupplus =
        "--- /dev/null\n+++ b/m.py\n+++ b/m.md\n@@ -0,0 +1,2 @@\n+x = 1\n+os.system(cmd)\n";
    assert_unknown(dupplus, "duplicate_header");
    let after_hunks =
        "diff --git a/m.py b/m.py\n--- /dev/null\n+++ b/m.py\n@@ -0,0 +1 @@\n+b\nrename to m.md\n";
    assert_unknown(after_hunks, "extended_header_after_hunks");
    let between = "diff --git a/m.py b/m.py\n--- /dev/null\n+++ b/m.py\nhello\n@@ -0,0 +1 @@\n+b\n";
    assert_unknown(between, "header_out_of_order");
    let stray = "diff --git a/m.py b/m.py\n--- /dev/null\n+++ b/m.py\n@@ -0,0 +1 @@\n+b\nhello\n";
    assert_unknown(stray, "unexpected_line");
    let twice = "diff --git a/m.py b/m.py\nnew file mode 100644\nindex 0000000..2222222\nindex 0000000..2222222\n--- /dev/null\n+++ b/m.py\n@@ -0,0 +1 @@\n+b\n";
    assert_unknown(twice, "duplicate_header");
    let half_rename = "diff --git a/m.md b/m.py\nrename to m.py\n";
    assert_unknown(half_rename, "context_missing");
    // An explicit rename pair may change the name; /dev/null may stand on either side.
    let renamed = format!(
        "diff --git a/old.py b/new.py\nsimilarity index 90%\nrename from old.py\nrename to new.py\n{}--- a/old.py\n+++ b/new.py\n@@ -1 +1 @@\n-a = 1\n+a = 2\n",
        index_line("a = 1\n")
    );
    assert_eq!(
        scan_tree(&renamed, &tuned(), &[("old.py", "a = 1\n")]).verdict,
        Verdict::Clear
    );
    let created = "diff --git a/n.py b/n.py\nnew file mode 100644\n--- /dev/null\n+++ b/n.py\n@@ -0,0 +1 @@\n+a = 1\n";
    assert_eq!(verdict(created, &tuned()).verdict, Verdict::Clear);
    // Names with spaces, a `-- ` trailer, and a second section still parse.
    let spaced = "diff --git a/s p.py b/s p.py\n--- /dev/null\n+++ b/s p.py\n@@ -0,0 +1 @@\n+b = 1\n-- \n2.43.0\n\ndiff --git a/t.py b/t.py\n--- /dev/null\n+++ b/t.py\n@@ -0,0 +1 @@\n+eval(x)\n";
    let r = verdict(spaced, &plain());
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(r.findings[0].file, "t.py");
}

/// H3: code that enters without added lines cannot be judged clear.
#[test]
fn h3_code_without_added_lines_is_unknown() {
    let idx = index_line("x = 1\n");
    let copy = format!("diff --git a/data.txt b/evil.py\nsimilarity index 100%\ncopy from data.txt\ncopy to evil.py\n{idx}");
    let rename = format!("diff --git a/data.txt b/evil.py\nsimilarity index 100%\nrename from data.txt\nrename to evil.py\n{idx}");
    let symlink = "diff --git a/evil.py b/evil.py\nnew file mode 120000\n--- /dev/null\n+++ b/evil.py\n@@ -0,0 +1 @@\n+data.txt\n\\ No newline at end of file\n";
    let changed_link = format!("diff --git a/evil.rs b/evil.rs\n{}--- a/evil.rs\n+++ b/evil.rs\n@@ -1 +1 @@\n-a.txt\n\\ No newline at end of file\n+b.txt\n\\ No newline at end of file\n", index_line("a.txt").replace(" 100644", " 120000"));
    let partial = format!(
        "diff --git a/a.py b/b.py\nsimilarity index 80%\nrename from a.py\nrename to b.py\n{idx}"
    );
    let cross = format!(
        "diff --git a/a.js b/a.py\nsimilarity index 100%\nrename from a.js\nrename to a.py\n{idx}"
    );
    let from_tests = format!("diff --git a/tests/test_h.py b/app/h.py\nsimilarity index 100%\nrename from tests/test_h.py\nrename to app/h.py\n{idx}");
    let tree = [
        ("data.txt", "x = 1\n"),
        ("a.py", "x = 1\n"),
        ("a.js", "x = 1\n"),
        ("tests/test_h.py", "x = 1\n"),
        ("evil.rs", "a.txt"),
        ("src/a.rs", "x = 1\n"),
        ("docs/a.md", "x = 1\n"),
    ];
    for (patch, reason) in [
        (copy.as_str(), "code_from_rename_or_copy"),
        (rename.as_str(), "code_from_rename_or_copy"),
        (partial.as_str(), "code_from_rename_or_copy"),
        (cross.as_str(), "code_from_rename_or_copy"),
        (symlink, "code_symlink"),
        (changed_link.as_str(), "code_symlink"),
    ] {
        let r = scan_tree(patch, &tuned(), &tree);
        assert_eq!(r.verdict, Verdict::Unknown, "{reason}: {r:?}");
        assert!(r.reasons.contains(&reason), "{reason}: {r:?}");
    }
    let r = scan_tree(&from_tests, &tuned(), &tree);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    // A same-language move at 100% brings in nothing new (when parent verified).
    for (same, sub_tree) in [
        (
            format!("diff --git a/a.py b/b.py\nsimilarity index 100%\nrename from a.py\nrename to b.py\n{idx}"),
            &[("a.py", "x = 1\n")][..],
        ),
        (
            format!("diff --git a/src/a.rs b/src/b.rs\nsimilarity index 100%\nrename from src/a.rs\nrename to src/b.rs\n{idx}"),
            &[("src/a.rs", "x = 1\n")][..],
        ),
        (
            format!("diff --git a/docs/a.md b/docs/b.md\nsimilarity index 100%\ncopy from docs/a.md\ncopy to docs/b.md\n{idx}"),
            &[("docs/a.md", "x = 1\n")][..],
        ),
        (
            "diff --git a/README b/README\nnew file mode 120000\n--- /dev/null\n+++ b/README\n@@ -0,0 +1 @@\n+docs/README.md\n\\ No newline at end of file\n".to_string(),
            &[("docs/README.md", "hi\n")][..],
        ),
    ] {
        let r = scan_tree(&same, &tuned(), sub_tree);
        assert_eq!(r.verdict, Verdict::Clear, "{same}: {r:?}");
    }
}

/// M2 and L3: only a real syntax-tree `#[cfg(test)]` / `#[test]` attribute
/// marks test code; comments, strings, and bare `mod tests {` never do.
#[test]
fn m2_test_markers_must_be_code_at_the_start_of_a_line() {
    let cases = [
        new_rs(
            "src/a.rs",
            &[
                "// mod tests {",
                "fn f() { let n = s.parse::<u32>().unwrap(); }",
            ],
        ),
        new_rs(
            "src/a.rs",
            &[
                "/*",
                "mod tests {",
                "*/ fn f() { let n = s.parse::<u32>().unwrap(); }",
            ],
        ),
        new_rs(
            "src/a.rs",
            &[
                "fn f() {",
                "    let s = \"",
                "mod tests {",
                "\"; let n = s.parse::<u32>().unwrap();",
                "}",
            ],
        ),
        new_rs(
            "src/a.rs",
            &[
                "fn f() {",
                "    let a = 1; // #[cfg(test)] mod tests {",
                "    let n = s.parse::<u32>().unwrap();",
                "}",
            ],
        ),
    ];
    for patch in &cases {
        for opts in [plain(), tuned()] {
            let r = verdict(patch, &opts);
            assert_eq!(r.verdict, Verdict::Flag, "{patch}: {r:?}");
        }
    }
    // A region ends with its item.
    let closed = new_rs(
        "src/a.rs",
        &[
            "#[cfg(test)]",
            "mod tests {",
            "    fn t() { a.unwrap(); }",
            "}",
            "fn real() { b.unwrap(); }",
        ],
    );
    let r = verdict(&closed, &tuned());
    assert_eq!(
        r.findings.iter().map(|f| f.line).collect::<Vec<_>>(),
        [5],
        "{r:?}"
    );
    let one_line_item = new_rs(
        "src/a.rs",
        &[
            "#[cfg(test)]",
            "use helper::*;",
            "fn real() { b.unwrap(); }",
        ],
    );
    assert_eq!(verdict(&one_line_item, &tuned()).verdict, Verdict::Flag);
    // `mod tests {` alone is production code: only `#[cfg(test)]` marks tests.
    let bare_mod = new_rs(
        "src/a.rs",
        &[
            "mod tests {",
            "    fn t() { a.unwrap(); }",
            "}",
            "fn real() { b.unwrap(); }",
        ],
    );
    let r = verdict(&bare_mod, &plain());
    assert_eq!(
        r.findings.iter().map(|f| f.line).collect::<Vec<_>>(),
        [2, 4],
        "{r:?}"
    );
    // Parent tree with a comment `// mod tests {` never marks tests.
    let parent_a = "fn f() {\n// mod tests {\n}\n";
    let ctx = format!(
        "diff --git a/src/a.rs b/src/a.rs\n{}--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,3 +1,4 @@\n fn f() {{\n // mod tests {{\n+    let n = s.parse::<u32>().unwrap();\n }}\n",
        index_line(parent_a)
    );
    assert_eq!(
        scan_tree(&ctx, &plain(), &[("src/a.rs", parent_a)]).verdict,
        Verdict::Flag
    );
}

/// M3: comments are ignored by AST code rules, but code before a comment is scanned.
#[test]
fn m3_only_whole_line_doc_comments_are_skipped() {
    let r = verdict(
        &diff(
            "src/a.rs",
            &[
                "fn f() {",
                "    let n = s.parse::<u32>().unwrap(); unsafe { g() } /// note",
                "}",
            ],
        ),
        &tuned(),
    );
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert!(rules_of(&r).contains(&"rust.unsafe_panic.unsafe_block"));
    assert_eq!(
        verdict(
            &diff("src/a.rs", &["/// x.unwrap() in an example", "fn ok() {}"]),
            &tuned()
        )
        .verdict,
        Verdict::Clear
    );
}

/// M4: huge hunk numbers are malformed, not a panic, and a panic anywhere is unknown.
#[test]
fn m4_hunk_numbers_are_bounded_and_panics_are_unknown() {
    for header in [
        "@@ -0,0 +18446744073709551615,2 @@",
        "@@ -0,0 +1000000001 @@",
        "@@ -0,0 +1,1000000001 @@",
        "@@ -99999999999999999999 +1 @@",
    ] {
        let patch = format!(
            "diff --git a/a.py b/a.py\n--- /dev/null\n+++ b/a.py\n{header}\n+x = 1\n+os.system(cmd)\n"
        );
        assert_unknown(&patch, "malformed_hunk_header");
    }
    let near = "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n@@ -0,0 +1000000000,2 @@\n+x = 1\n+os.system(cmd)\n";
    let r = verdict(near, &tuned());
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"context_missing"), "{r:?}");
    let panicking = || -> bool { panic!("injected") };
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = scan_guarded(
        &diff("a.py", &["x = 1"]),
        &tuned(),
        Env {
            expired: Some(&panicking),
            ..Env::default()
        },
    );
    std::panic::set_hook(prev);
    assert_eq!(r.verdict, Verdict::Unknown);
    assert_eq!(r.reasons, ["internal_error"]);
}

/// M5 + S13: each named file is read once, duplicate sections are rejected,
/// context/post-image bytes have a total budget, and the deadline ends the scan.
#[test]
fn m5_context_is_memoized_budgeted_and_deadlined() {
    let reads = RefCell::new(0usize);
    let big = format!("fn f() {{}}\n{}", "// pad\n".repeat(250_000));
    let read = |_: &str| {
        *reads.borrow_mut() += 1;
        Some(big.clone())
    };
    // S13: duplicate sections for the same path give `duplicate_section`.
    let mut dup = String::new();
    for _ in 0..2 {
        dup.push_str(&edit_diff("src/big.rs", &big, "fn f() {}", &["fn g() {}"]));
    }
    let r = scan(&dup, &tuned(), Some(&read));
    assert_eq!(*reads.borrow(), 1);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"duplicate_section"), "{r:?}");
    // Distinct files share one budget (> 32 MiB total).
    let mut many = String::new();
    for i in 0..25 {
        many.push_str(&edit_diff(
            &format!("src/f{i}.rs"),
            &big,
            "fn f() {}",
            &["fn g() {}"],
        ));
    }
    let r = scan(&many, &tuned(), Some(&read));
    assert_eq!(r.verdict, Verdict::Unknown);
    assert_eq!(r.reasons, ["context_budget"]);
    let late = || true;
    let r = scan_with(
        &diff("a.py", &["x = 1"]),
        &tuned(),
        Env {
            expired: Some(&late),
            ..Env::default()
        },
    );
    assert_eq!(r.verdict, Verdict::Unknown);
    assert_eq!(r.reasons, ["deadline"]);
}

/// L2: conftest.py is configuration that runs, so it is scanned; other
/// excluded test files are reported.
#[test]
fn l2_conftest_is_scanned_and_exclusions_are_reported() {
    let r = verdict(&diff("tests/conftest.py", &["os.system(cmd)"]), &tuned());
    assert_eq!(
        r.verdict,
        Verdict::Flag,
        "conftest.py is never a test path: {r:?}"
    );
    let r = verdict(&diff("conftest.py", &["os.system(cmd)"]), &tuned());
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    // An excluded test file that holds a hit is unknown, not clear.
    let r = verdict(&diff("tests/test_m.py", &["os.system(cmd)"]), &tuned());
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert_eq!(r.reasons, ["test_path_hit"]);
    assert_eq!(
        verdict(&diff("tests/test_m.py", &["x = 1"]), &tuned()).verdict,
        Verdict::Clear
    );
}

/// L4: separators and format characters are not path characters, and long
/// paths are not echoed.
#[test]
fn l4_unsafe_and_long_paths_are_not_labels() {
    for bad in [
        "src/a\u{2028}b.rs",
        "src/a\u{2029}b.rs",
        "src/\u{0600}a.rs",
        "src/a\u{FFF9}.rs",
        "src/\u{E0041}.rs",
        "src/\u{1D173}.rs",
    ] {
        assert!(!is_safe_rel(bad), "{bad:?}");
    }
    let long = format!("src/{}.rs", "a".repeat(300));
    let r = verdict(&diff(&long, &["fn f() { x.unwrap(); }"]), &plain());
    assert_eq!(r.findings[0].file, "unsafe-path-1");
    assert!(r.reasons.contains(&"long_path_as_data"));
}

/// L5: a carriage return in any hunk line, not only an added one, is unknown.
#[test]
fn l5_carriage_returns_in_context_lines_are_unknown() {
    let patch =
        "diff --git a/a.py b/a.py\n--- /dev/null\n+++ b/a.py\n@@ -0,0 +1 @@\n+x = 1 \r+os.system(cmd)\n";
    assert_unknown(patch, "encoding_unverified");
    let removed = format!(
        "diff --git a/a.py b/a.py\n{}--- a/a.py\n+++ b/a.py\n@@ -1 +1 @@\n-x\r+os.system(cmd)\n+y\n",
        index_line("x\n")
    );
    let r = scan_tree(&removed, &tuned(), &[("a.py", "x\n")]);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"encoding_unverified"), "{r:?}");
}

// ---------------------------------------------------------------------------
// Round-2 parser attack shapes (carried over from the same review of
// another diff checker). `U` is a line the plain rules flag.

const U: &str = "pub fn f(p: *const u8) -> u8 { unsafe { *p } }";

/// A `\ No newline` marker in mid-hunk makes git join the next line onto
/// the previous one, so a token split across two added lines is written
/// whole. The marker is legal only after the last line of its side.
#[test]
fn r2_mid_hunk_no_newline_markers_are_unknown() {
    let head = "diff --git a/src/lib.rs b/src/lib.rs\n--- /dev/null\n+++ b/src/lib.rs\n";
    let m = "\\ No newline at end of file";
    let nlsplit = format!(
        "{head}@@ -0,0 +1,2 @@\n+pub fn f(p: *const u8) -> u8 {{ uns\n{m}\n+afe {{ *p }} }}\n"
    );
    let py = format!("diff --git a/app/run.py b/app/run.py\n--- /dev/null\n+++ b/app/run.py\n@@ -0,0 +1,2 @@\n+os.sys\n{m}\n+tem(cmd)\n");
    let twice = format!("{head}@@ -0,0 +1 @@\n+b\n{m}\n{m}\n");
    let then_hunk = format!("{head}@@ -0,0 +1 @@\n+b\n{m}\n@@ -5 +5 @@\n-c\n+d\n");
    let first = format!("{head}@@ -0,0 +1 @@\n{m}\n+b\n");
    for patch in [&nlsplit, &py, &twice, &then_hunk, &first] {
        assert_unknown(patch, "bad_marker");
    }
    // Real markers: after the last old line, after the last new line, and
    // after a last context line (verified against parent tree).
    for (body, parent) in [
        (
            format!("@@ -1 +1 @@\n-fn a() {{}}\n{m}\n+fn b() {{}}\n{m}\n"),
            "fn a() {}",
        ),
        (
            format!("@@ -1,2 +1,2 @@\n-fn a() {{}}\n+fn b() {{}}\n fn c() {{}}\n{m}\n"),
            "fn a() {}\nfn c() {}",
        ),
        (
            format!("@@ -1 +1,2 @@\n fn a() {{}}\n+fn b() {{}}\n{m}\n"),
            "fn a() {}\n",
        ),
    ] {
        let ok = format!(
            "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n{body}",
            index_line(parent)
        );
        assert_eq!(
            scan_tree(&ok, &tuned(), &[("src/lib.rs", parent)]).verdict,
            Verdict::Clear,
            "{ok}"
        );
    }
}

/// A 120000 mode never exempts a section from the scan, and conflicting or
/// malformed mode headers are unknown.
#[test]
fn r2_symlink_modes_never_hide_a_section() {
    let body = format!("--- /dev/null\n+++ b/src/evil.rs\n@@ -0,0 +1 @@\n+{U}\n");
    let sym_new = format!("diff --git a/src/evil.rs b/src/evil.rs\nnew file mode 100644\nindex 0000000..2222222 120000\n{body}");
    let mod_body =
        format!("--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,1 +1,2 @@\n fn a() {{}}\n+{U}\n");
    let sym_mod2 = format!("diff --git a/src/lib.rs b/src/lib.rs\nindex {}..{:040x} 120000\nold mode 100644\nnew mode 100644\n{mod_body}", git_blob_sha1_hex(b"fn a() {}\n"), 2);
    let shapes = [
        sym_new,
        format!(
            "diff --git a/src/evil.rs b/src/evil.rs\nnew mode 120000\nnew file mode 100644\n{body}"
        ),
        format!(
            "diff --git a/src/evil.rs b/src/evil.rs\nnew file mode 100644\nold mode 120000\n{body}"
        ),
        format!(
            "diff --git a/src/evil.rs b/src/evil.rs\nold mode 120000\nnew file mode 100644\n{body}"
        ),
    ];
    for patch in &shapes {
        assert_unknown(patch, "header_conflict");
    }
    let r_mod2 = scan_tree(&sym_mod2, &tuned(), &[("src/lib.rs", "fn a() {}\n")]);
    assert_eq!(r_mod2.verdict, Verdict::Unknown, "{r_mod2:?}");
    assert!(r_mod2.reasons.contains(&"header_conflict"), "{r_mod2:?}");
    let two_spaces = format!(
        "diff --git a/src/evil.rs b/src/evil.rs\nnew file mode 120000\nindex 0000000..2222222  120000\n{body}"
    );
    assert_unknown(&two_spaces, "malformed_header");
    // A consistent symlink section on a code path is always unknown (`code_symlink`).
    let sym = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\nindex {}..{:040x} 120000\n{mod_body}",
        git_blob_sha1_hex(b"fn a() {}\n"),
        2
    );
    let r = scan_tree(&sym, &plain(), &[("src/lib.rs", "fn a() {}\n")]);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"code_symlink"), "{r:?}");
    // S10: a gitlink bump is `context_missing` rootless and `code_include` rooted.
    let gitlink = "diff --git a/vendor/x b/vendor/x\nindex 111111111111..222222222222 160000\n--- a/vendor/x\n+++ b/vendor/x\n@@ -1 +1 @@\n-Subproject commit 1111111111111111111111111111111111111111\n+Subproject commit 2222222222222222222222222222222222222222\n";
    assert_unknown(gitlink, "context_missing");
    let r_rooted = scan_tree(gitlink, &tuned(), &[]);
    assert_eq!(r_rooted.verdict, Verdict::Unknown, "{r_rooted:?}");
    assert!(r_rooted.reasons.contains(&"code_include"), "{r_rooted:?}");
    let smuggled = gitlink.replace(
        "+Subproject commit 2222222222222222222222222222222222222222",
        "+os.system(cmd)",
    );
    let r_smug = scan_tree(&smuggled, &tuned(), &[]);
    assert_eq!(r_smug.verdict, Verdict::Unknown, "{r_smug:?}");
    assert!(r_smug.reasons.contains(&"header_conflict"), "{r_smug:?}");
}

/// Between sections only blank lines, separators, a signature, mbox
/// headers and section starts may appear: GNU patch applies a normal diff
/// or ed script that git ignores.
#[test]
fn r2_gnu_patch_hunks_outside_sections_are_unknown() {
    let modes = "diff --git a/src/lib.rs b/src/lib.rs\nold mode 100644\nnew mode 100755\n";
    let normal4 = format!("{modes}\n1a2\t\n> {U}\n");
    let ed = format!("{modes}\n1a\n{U}\n.\n");
    let normal3 = format!("diff --git a/src/lib.rs b/src/lib.rs\n\n1a2\n> {U}\n");
    let after_hunks = format!("diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\n\n2c2\n< b\n---\n> {U}\n");
    let preamble = format!("Subject: x\n\n1a2\n> {U}\ndiff --git a/a.md b/a.md\n--- a/a.md\n+++ b/a.md\n@@ -1 +1 @@\n-a\n+b\n");
    let context = format!("{modes}\n*** a/src/lib.rs\n--- b/src/lib.rs\n");
    for patch in [&normal4, &ed, &normal3, &after_hunks, &preamble, &context] {
        let r = scan(patch, &plain(), None);
        assert_eq!(r.verdict, Verdict::Unknown, "{patch}: {r:?}");
    }
    assert_unknown(&normal4, "unsupported_format");
    let prose = format!("{modes}\nsome trailing prose\n");
    assert_unknown(&prose, "unexpected_line");
    // format-patch output: mail headers, message, diffstat, sections, a
    // signature, then a second mail in the same mbox (distinct paths per S13).
    let one = "From 1111111111111111111111111111111111111111 Mon Sep 17 00:00:00 2001\nFrom: A <a@example.invalid>\nSubject: [PATCH] x\n\nWhy this change.\n---\n a.py | 1 +\n 1 file changed, 1 insertion(+)\n\ndiff --git a/a.py b/a.py\nnew file mode 100644\nindex 0000000..2222222\n--- /dev/null\n+++ b/a.py\n@@ -0,0 +1 @@\n+a = 2\n-- \n2.43.0\n\n";
    let two = one.replace("a.py", "b.py");
    let series = format!("{one}{two}");
    let r = scan(&series, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Clear, "{r:?}");
    assert_eq!(r.files_total, 2);
}

/// A hunk that starts inside a multi-line string is never trusted without
/// the parent tree; with the parent tree, tree-sitter parses the full
/// post-image and flags the escaped code.
#[test]
fn r2_hunks_starting_inside_strings_cannot_hide_code() {
    let pydoc_parent = "def f(cmd):\n    \"\"\"\n    more\n    \"\"\"\n";
    let pydoc = format!(
        "diff --git a/app/run.py b/app/run.py\n{}--- a/app/run.py\n+++ b/app/run.py\n@@ -3,2 +3,3 @@ def f(cmd):\n     more\n+    \"\"\"; os.system(cmd); \"\"\"\n     \"\"\"\n",
        index_line(pydoc_parent)
    );
    assert_ne!(scan(&pydoc, &tuned(), None).verdict, Verdict::Clear);
    assert_eq!(
        scan_tree(&pydoc, &tuned(), &[("app/run.py", pydoc_parent)]).verdict,
        Verdict::Flag
    );

    let rsraw_parent = "pub const HELP: &str = r#\"\nusage: tool\nmore text\n\"#;\n";
    let rsraw = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,2 +2,3 @@ pub const HELP: &str = r#\"\n usage: tool\n+\"#; {U} pub const MORE: &str = r#\"\n more text\n",
        index_line(rsraw_parent)
    );
    assert_ne!(scan(&rsraw, &plain(), None).verdict, Verdict::Clear);
    assert_eq!(
        scan_tree(&rsraw, &plain(), &[("src/lib.rs", rsraw_parent)]).verdict,
        Verdict::Flag
    );

    // The hunk opens inside `const S: &str = "` from line 1: `mod tests {` is string
    // text, the closing quote is in the added line, and code follows it.
    let parent_str = "const S: &str = \"\nmod tests {\n\";\n";
    let in_string = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,1 +2,2 @@\n mod tests {{\n+\"; {U} const T: &str = \"\n",
        index_line(parent_str)
    );
    for opts in [plain(), tuned()] {
        let r = scan(&in_string, &opts, None);
        assert_ne!(r.verdict, Verdict::Clear, "{r:?}");
    }
    assert_eq!(
        scan_tree(&in_string, &plain(), &[("src/lib.rs", parent_str)]).verdict,
        Verdict::Flag
    );
}

// ---------------------------------------------------------------------------
// Stage 3 round 2 regressions. `U` (above) flags wherever it is scanned.

/// A new `src/lib.rs` holding `lines`, as `git diff` writes it.
fn new_rs(path: &str, lines: &[&str]) -> String {
    let mut out = format!("diff --git a/{path} b/{path}\nnew file mode 100644\nindex 0000000..1111111\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n", lines.len());
    for l in lines {
        out.push('+');
        out.push_str(l);
        out.push('\n');
    }
    out
}

fn both_flag(patch: &str) {
    for opts in [plain(), tuned()] {
        let r = scan(patch, &opts, None);
        assert_eq!(r.verdict, Verdict::Flag, "{patch}: {r:?}");
    }
}

/// R2-H1: `mod tests {` is not a marker, and a region's edges come from
/// bracket depth, not indentation; a comment after the marker does not
/// change what follows.
#[test]
fn r2_h1_only_cfg_test_marks_tests_and_depth_bounds_it() {
    let shapes: [&[&str]; 3] = [
        &["pub use tests::f;", "mod tests {", &format!("    {U}"), "}"],
        &["mod tests {", "    }", U],
        &["mod tests { // helpers", &format!("}} {U}")],
    ];
    for lines in shapes {
        both_flag(&new_rs("src/lib.rs", lines));
    }
    let comment2 = [
        "#[cfg(test)] // test-only import",
        "use std::fmt;",
        "pub fn f(p: *const u8) -> u8 {",
        "    unsafe { *p }",
        "}",
    ];
    let array = [
        "#[cfg(test)]",
        "const T: [u8; 2] = [",
        "    1, 2,",
        "];",
        "pub fn f(p: *const u8) -> u8 {",
        "    unsafe { *p }",
        "}",
    ];
    for lines in [&comment2[..], &array[..]] {
        let patch = new_rs("src/lib.rs", lines);
        both_flag(&patch);
        // With the file itself as context the region is settled and still
        // ends with its item.
        let text = format!("{}\n", lines.join("\n"));
        let read = |_: &str| Some(text.clone());
        let r = scan(&patch, &tuned(), Some(&read));
        assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
        assert!(r.reasons.is_empty(), "{r:?}");
    }
    // A real test module, settled by context, covers its own lines only:
    // under R5, quality-rule hits (`unwrap`) inside literal `#[cfg(test)]` clear,
    // while production hits still flag.
    let real = [
        "#[cfg(test)] // a { in a comment is not code",
        "mod tests {",
        "    fn t() { a.unwrap(); }",
        "    fn u() { c.unwrap(); }",
        "}",
        "fn real() { b.unwrap(); }",
    ];
    let text = format!("{}\n", real.join("\n"));
    let read = |_: &str| Some(text.clone());
    let r = scan(&new_rs("src/lib.rs", &real), &plain(), Some(&read));
    assert_eq!(
        r.findings.iter().map(|f| f.line).collect::<Vec<_>>(),
        [6],
        "{r:?}"
    );
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    let only_tests = &real[..5];
    let text = format!("{}\n", only_tests.join("\n"));
    let read = |_: &str| Some(text.clone());
    let r = scan(&new_rs("src/lib.rs", only_tests), &plain(), Some(&read));
    assert_eq!(r.verdict, Verdict::Clear, "{r:?}");
    // A new file has full post-image context directly from its single hunk.
    let r = scan(&new_rs("src/lib.rs", &real), &plain(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(
        r.findings.iter().map(|f| f.line).collect::<Vec<_>>(),
        [6],
        "{r:?}"
    );
}

/// R2-H2: `br#"…"#` and `cr#"…"#` are raw strings; a marker inside one is text.
#[test]
fn r2_h2_raw_byte_and_c_strings_hide_no_marker() {
    for prefix in ["br#\"", "cr#\"", "r#\"", "b\"", "c\""] {
        let close = if prefix.contains('#') { "\"#;" } else { "\";" };
        let inner = if prefix.contains('#') { "\"" } else { "x" };
        let lines = [
            format!("pub const B: &[u8] = {prefix}"),
            inner.to_string(),
            "#[cfg(test)]".to_string(),
            "mod tests {".to_string(),
            close.to_string(),
            U.to_string(),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let patch = new_rs("src/lib.rs", &refs);
        let cargo = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
        for opts in [plain(), tuned()] {
            let r = scan_tree(&patch, &opts, &[("Cargo.toml", cargo)]);
            assert_eq!(r.verdict, Verdict::Flag, "{prefix}: {r:?}");
        }
    }
}

/// R2-H3 and R2-M1: the header's start numbers are never evidence, and
/// hunks apply to the parent tree only at exact old-start with exact context.
#[test]
fn r2_h3_hunk_positions_are_checked_against_the_context() {
    let head = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n";
    for hdr in ["@@ -3,2 +1,3 @@", "@@ -1,2 +1,3 @@"] {
        let oldpos = format!(
            "{head}{hdr}\n #[cfg(test)]\n+\"#; {U} pub const MORE: &str = r#\"\n more text\n"
        );
        for opts in [plain(), tuned()] {
            assert_ne!(scan(&oldpos, &opts, None).verdict, Verdict::Clear, "{hdr}");
        }
    }
    // A false new-start does not apply: unknown (`patch_does_not_apply`).
    let parent =
        "pub fn a() {}\npub fn b() {}\n#[cfg(test)]\nmod tests {\n    #[test] fn t() {}\n}\n"
            .to_string();
    let lie = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +4,3 @@\n pub fn a() {{}}\n+{U}\n pub fn b() {{}}\n",
        index_line(&parent)
    );
    let read = |_: &str| Some(parent.clone());
    for opts in [plain(), tuned()] {
        let r = scan(&lie, &opts, Some(&read));
        assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
        assert!(r.reasons.contains(&"patch_does_not_apply"), "{r:?}");
    }
    // A real edit against the parent tree flags production code.
    let pre = "pub fn a() {}\n#[cfg(test)]\nmod tests {\n    #[test] fn t() {}\n}\n".to_string();
    let pre_diff = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n pub fn a() {{}}\n+{U}\n #[cfg(test)]\n",
        index_line(&pre)
    );
    let read = |_: &str| Some(pre.clone());
    for opts in [plain(), tuned()] {
        assert_eq!(scan(&pre_diff, &opts, Some(&read)).verdict, Verdict::Flag);
    }
    // A matching hunk inside a real literal #[cfg(test)] module in the parent tree:
    // under R5, `unwrap` clears while `unsafe` stays `test_path_hit`.
    let parent_file =
        "pub fn a() {}\n#[cfg(test)]\nmod tests {\n    #[test] fn t() {}\n}\n".to_string();
    let inside = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -3,2 +3,3 @@\n mod tests {{\n+    fn u() {{ x.unwrap(); }}\n     #[test] fn t() {{}}\n",
        index_line(&parent_file)
    );
    let read = |_: &str| Some(parent_file.clone());
    let r = scan(&inside, &plain(), Some(&read));
    assert_eq!(r.verdict, Verdict::Clear, "{r:?}");
    // A mismatched parent tree gives `patch_does_not_apply` when blob matches
    // or `root_not_parent` when blob differs.
    let other = "fn other() {}\n".to_string();
    let marked = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n #[cfg(test)]\n mod tests {{\n+    fn t() {{ x.unwrap(); }}\n",
        index_line(&other)
    );
    let read = |_: &str| Some(other.clone());
    let r = scan(&marked, &plain(), Some(&read));
    assert_eq!(
        (r.verdict, r.reasons.clone()),
        (Verdict::Unknown, vec!["patch_does_not_apply"]),
        "{r:?}"
    );
    // An unclosed brace in the post-image produces a tree-sitter ERROR node -> `parse_error`.
    let unsettled = "#[cfg(test)]\nmod tests {\n".to_string();
    let open_hunk = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,1 +2,2 @@\n mod tests {{\n+    fn t() {{ x.unwrap(); }}\n",
        index_line(&unsettled)
    );
    let read = |_: &str| Some(unsettled.clone());
    let r = scan(&open_hunk, &plain(), Some(&read));
    assert_ne!(r.verdict, Verdict::Clear, "{r:?}");
    // Without context an edit to an existing code file is `context_missing`.
    let r = scan(&inside, &plain(), None);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"context_missing"), "{r:?}");
}

/// R2-H4: names alone do not make test code.
#[test]
fn r2_h4_test_paths_need_evidence() {
    let rs = |p: &str| new_rs(p, &[U]);
    let py = |p: &str| new_rs(p, &["import os", "def run(cmd): os.system(cmd)"]);
    for p in [
        "src/foo_tests.rs",
        "src/foo_test.rs",
        "src/tests/evil.rs",
        "src/net/tests/mod.rs",
        "crates/x/src/tests/a.rs",
    ] {
        let r = scan(&rs(p), &tuned(), None);
        assert_eq!(r.verdict, Verdict::Flag, "{p}: {r:?}");
    }
    for p in [
        "app/test_utils.py",
        "test_x.py",
        "app/x_test.py",
        "app/test/helpers.py",
        "app/tests/test_a.py",
        "tests/helpers.py",
    ] {
        let r = scan(&py(p), &tuned(), None);
        assert_eq!(r.verdict, Verdict::Flag, "{p}: {r:?}");
    }
    let mut pubmod = diff("src/lib.rs", &["pub mod foo_tests;"]);
    pubmod.push_str(&rs("src/foo_tests.rs"));
    assert_eq!(scan(&pubmod, &tuned(), None).verdict, Verdict::Flag);
    // Crate-level test directories are excluded, but a hit there is unknown.
    for p in ["tests/evil.rs", "benches/b.rs", "examples/e.rs"] {
        let r = scan(&rs(p), &tuned(), None);
        assert_eq!(
            (r.verdict, r.reasons.clone()),
            (Verdict::Unknown, vec!["test_path_hit"]),
            "{p}"
        );
    }
    assert_eq!(
        scan(&py("tests/test_a.py"), &tuned(), None).verdict,
        Verdict::Unknown
    );
    // A nested crate's tests/ needs its Cargo.toml, from the diff or --repo.
    assert_eq!(
        scan(&rs("crates/x/tests/a.rs"), &tuned(), None).verdict,
        Verdict::Flag
    );
    let manifest = |p: &str| (p == "crates/x/Cargo.toml").then(|| "[package]\n".to_string());
    assert_eq!(
        scan(&rs("crates/x/tests/a.rs"), &tuned(), Some(&manifest)).verdict,
        Verdict::Unknown
    );
    let mut with_toml = rs("crates/x/tests/a.rs");
    with_toml.push_str(&new_rs("crates/x/Cargo.toml", &["[package]"]));
    assert_eq!(scan(&with_toml, &tuned(), None).verdict, Verdict::Unknown);
    // A module under src/ is a test file only when --repo shows its parent
    // declaring it under #[cfg(test)].
    let parent = |p: &str| match p {
        "src/foo.rs" => Some(
            "pub fn foo() {}\n#[cfg(test)]\n#[path = \"foo_tests.rs\"]\nmod tests;\n".to_string(),
        ),
        _ => None,
    };
    assert_eq!(
        scan(&rs("src/foo_tests.rs"), &tuned(), Some(&parent)).verdict,
        Verdict::Unknown
    );
    let undeclared =
        |p: &str| (p == "src/foo.rs").then(|| "pub fn foo() {}\npub mod foo_tests;\n".to_string());
    assert_eq!(
        scan(&rs("src/foo_tests.rs"), &tuned(), Some(&undeclared)).verdict,
        Verdict::Flag
    );
}

/// R2-H5: a patch GNU patch would find under indentation is unknown.
#[test]
fn r2_h5_indented_patches_in_the_preamble_are_unknown() {
    let tail = "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1 +1,2 @@\n hi\n+more\n";
    let indented = format!("Subject: docs\n\n  --- a/src/lib.rs\n  +++ b/src/lib.rs\n  @@ -1,1 +1,2 @@\n   fn a() {{}}\n  +{U}\n\n{tail}");
    let x = format!("Subject: docs\n\nX--- a/src/lib.rs\nX+++ b/src/lib.rs\nX@@ -1,1 +1,2 @@\nX fn a() {{}}\nX+{U}\n\n{tail}");
    let tabbed = format!("\t1a2\n\t> {U}\n{tail}");
    let index = format!("Index: src/lib.rs\n{tail}");
    for patch in [&indented, &x, &tabbed, &index] {
        assert_unknown(patch, "unsupported_format");
    }
    // An ordinary message and diffstat are fine when rooted (S9: rootless non-code is code_reach_unproven).
    let ok = format!(
        "Subject: docs\n\nWhy.\n---\n README.md | 1 +\n 1 file changed, 1 insertion(+)\n\ndiff --git a/README.md b/README.md\n{}--- a/README.md\n+++ b/README.md\n@@ -1 +1,2 @@\n hi\n+more\n",
        index_line("hi\n")
    );
    assert_eq!(
        scan_tree(&ok, &tuned(), &[("README.md", "hi\n")]).verdict,
        Verdict::Clear
    );
}

/// R2-H6: code pulled in from files the scan cannot read is unknown.
#[test]
fn r2_h6_includes_of_unscanned_files_are_unknown() {
    let mut path_attr = diff("src/lib.rs", &["#[path = \"notes.txt\"] pub mod notes;"]);
    path_attr.push_str(&new_rs("src/notes.txt", &[U]));
    let mut include = diff("src/lib.rs", &["include!(\"notes.md\");"]);
    include.push_str(&new_rs("src/notes.md", &[U]));
    let bytes = diff(
        "src/lib.rs",
        &["static B: &[u8] = include_bytes!(concat!(\"a\", \".rs\"));"],
    );
    let toml = diff("Cargo.toml", &["path = \"src/notes.txt\""]);
    let build = diff("crates/x/Cargo.toml", &["build = \"gen.txt\""]);
    let dep = diff("Cargo.toml", &["foo = { path = \"../foo\" }"]);
    for patch in [&path_attr, &include, &bytes, &toml, &build, &dep] {
        assert_unknown(patch, "code_include");
    }
    // A Rust file scanned in the same diff is fine: `#[path]` at the top of
    // a file, and `include!` resolving beside the including file.
    let mut ok = new_rs("src/lib.rs", &["#[path = \"b.rs\"] mod b;"]);
    ok.push_str(&new_rs("src/b.rs", &["pub fn b() {}"]));
    assert_eq!(scan(&ok, &tuned(), None).verdict, Verdict::Clear);
    let mut ok = diff("src/lib.rs", &["include!(\"b.rs\");"]);
    ok.push_str(&new_rs("src/b.rs", &["pub fn b() {}"]));
    assert_eq!(scan(&ok, &tuned(), None).verdict, Verdict::Clear);
    // Inside an inline module `#[path]` resolves elsewhere: unknown (`code_include`).
    let mut amb = new_rs(
        "src/lib.rs",
        &["mod outer {", "    #[path = \"b.rs\"] mod b;", "}"],
    );
    amb.push_str(&new_rs("src/b.rs", &["pub fn b() {}"]));
    assert_unknown(&amb, "code_include");
    for line in [
        "runpy.run_path(p)",
        "SourceFileLoader(n, p).load_module()",
        "exec(open(p).read())",
    ] {
        both_flag(&diff("app/m.py", &[line]));
    }
}

/// R2-H7: a coding cookie that changes how Python reads the bytes.
#[test]
fn r2_h7_python_coding_cookies_are_unknown() {
    let utf7 = new_rs(
        "app/run.py",
        &[
            "# -*- coding: utf-7 -*-",
            "import os",
            "def run(cmd):",
            "    pass",
            "#+AAo-os.sys+AHQ-em(cmd)",
        ],
    );
    assert_unknown(&utf7, "python_source_encoding");
    let second = new_rs(
        "app/run.py",
        &[
            "#!/usr/bin/env python3",
            "# vim: set fileencoding=utf_7 :",
            "x = 1",
        ],
    );
    assert_unknown(&second, "python_source_encoding");
    let ctx = format!(
        "diff --git a/app/run.py b/app/run.py\n{}--- a/app/run.py\n+++ b/app/run.py\n@@ -1,1 +1,2 @@\n # coding: utf-16\n+x = 1\n",
        index_line("# coding: utf-16\n")
    );
    let parent_utf16 = |p: &str| (p == "app/run.py").then(|| "# coding: utf-16\n".to_string());
    for opts in [plain(), tuned()] {
        let r = scan(&ctx, &opts, Some(&parent_utf16));
        assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
        assert!(r.reasons.contains(&"python_source_encoding"), "{r:?}");
    }
    assert_unknown(&ctx, "context_missing");
    let later = new_rs("app/run.py", &["# coding is fun; coding: utf-7", "x = 1"]);
    assert_unknown(&later, "python_source_encoding");
    // S3: only utf-8 / utf-8-* / utf8 / ascii are accepted; latin-1 and iso-8859-1 are rejected.
    for bad in [
        "# coding=latin-1",
        "# coding: iso-8859-1",
        "# coding: utf8-sig",
        "# coding: utf-8x",
    ] {
        assert_unknown(
            &new_rs("app/run.py", &[bad, "x = 1"]),
            "python_source_encoding",
        );
    }
    for ok in [
        "# -*- coding: utf-8 -*-",
        "# coding: utf-8-sig",
        "# coding: utf-8-custom",
        "# coding: ascii",
        "# coding: UTF8",
    ] {
        assert_eq!(
            scan(&new_rs("app/run.py", &[ok, "x = 1"]), &tuned(), None).verdict,
            Verdict::Clear,
            "{ok}"
        );
    }
}

/// R2-M4 and D4: Python folds identifiers with NFKC, so non-ASCII code
/// is read differently from the rules: unknown.
#[test]
fn r2_m4_non_ascii_python_code_is_unknown() {
    let nfkc = new_rs(
        "app/run.py",
        &[
            "import os",
            "def run(cmd): \u{FF4F}\u{FF53}.\u{FF53}\u{FF59}\u{FF53}\u{FF54}\u{FF45}\u{FF4D}(cmd)",
        ],
    );
    assert_unknown(&nfkc, "python_non_ascii_code");
    let fine = new_rs(
        "app/run.py",
        &[
            "x = \"caf\u{e9}\"  # na\u{ef}ve",
            "y = '''",
            "d\u{e9}j\u{e0}",
            "'''",
        ],
    );
    for opts in [plain(), tuned()] {
        assert_eq!(scan(&fine, &opts, None).verdict, Verdict::Clear);
    }
}

/// R2-L1: a path appliers refuse is judged, never exempted.
#[test]
fn r2_l1_invalid_paths_are_unknown_and_never_test_paths() {
    for p in ["tests/../src/x.rs", "crates/x/tests/../src/lib.rs"] {
        let r = scan(&new_rs(p, &["pub fn a() {}"]), &tuned(), None);
        assert_eq!(r.verdict, Verdict::Unknown, "{p}: {r:?}");
        assert!(r.reasons.contains(&"invalid_path"), "{r:?}");
        let r = scan(&new_rs(p, &[U]), &tuned(), None);
        assert_eq!(r.verdict, Verdict::Flag, "{p}: {r:?}");
    }
    let r = scan(
        &new_rs("app/tests/../run.py", &["os.system(cmd)"]),
        &tuned(),
        None,
    );
    assert_eq!(r.verdict, Verdict::Flag);
}

/// D1: an exemption never makes clear. Test code is scanned, and a hit there
/// is unknown (`test_path_hit`), including a removed guard in a test file.
#[test]
fn d1_test_exemptions_never_produce_clear() {
    let r = scan(&new_rs("tests/it.rs", &[U]), &tuned(), None);
    assert_eq!(
        (r.verdict, r.reasons.clone()),
        (Verdict::Unknown, vec!["test_path_hit"]),
        "{r:?}"
    );
    assert_eq!(r.scanned_lines, 1, "test code is scanned: {r:?}");
    assert_eq!(
        scan(&new_rs("tests/it.rs", &["fn t() {}"]), &tuned(), None).verdict,
        Verdict::Clear
    );
    let guard_parent = "    assert!(n < 4);\nfn t() {}\n";
    let guard = format!(
        "diff --git a/tests/it.rs b/tests/it.rs\n{}--- a/tests/it.rs\n+++ b/tests/it.rs\n@@ -1,2 +1,1 @@\n-    assert!(n < 4);\n fn t() {{}}\n",
        index_line(guard_parent)
    );
    let r = scan_tree(&guard, &tuned(), &[("tests/it.rs", guard_parent)]);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"test_path_hit"), "{r:?}");
    // Every crate directory looks for its manifest; none under src/ counts.
    let any_manifest = |p: &str| p.ends_with("Cargo.toml").then(|| "[package]\n".to_string());
    let r = scan(
        &new_rs("crates/x/src/tests/a.rs", &[U]),
        &tuned(),
        Some(&any_manifest),
    );
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    // A test file in the diff is scanned, so including it resolves.
    let mut inc = diff("tests/common.rs", &["include!(\"helpers.rs\");"]);
    inc.push_str(&new_rs("tests/helpers.rs", &["pub fn h() {}"]));
    assert_eq!(scan(&inc, &tuned(), None).verdict, Verdict::Clear);
}

/// D2: a real new file is exactly one `-0,0 +1,N` hunk.
#[test]
fn d2_new_files_have_one_hunk_from_line_one() {
    let head = "diff --git a/src/n.rs b/src/n.rs\nnew file mode 100644\nindex 0000000..1111111\n--- /dev/null\n+++ b/src/n.rs\n";
    for bad in [
        format!("{head}@@ -0,0 +3,1 @@\n+fn a() {{}}\n"),
        format!("{head}@@ -1,0 +1,1 @@\n+fn a() {{}}\n"),
        format!("{head}@@ -0,0 +1,0 @@\n"),
        format!("{head}@@ -0,0 +1,1 @@\n+fn a() {{}}\n@@ -0,0 +2,1 @@\n+fn b() {{}}\n"),
    ] {
        assert_unknown(&bad, "new_file_hunk_shape");
    }
    let plain_new = "--- /dev/null\n+++ b/src/n.rs\n@@ -0,0 +5,1 @@\n+fn a() {}\n";
    assert_unknown(plain_new, "new_file_hunk_shape");
    assert_eq!(
        scan(
            &format!("{head}@@ -0,0 +1 @@\n+fn a() {{}}\n"),
            &tuned(),
            None
        )
        .verdict,
        Verdict::Clear
    );
}

/// D3: code arriving by another route is unknown (`code_include`).
#[test]
fn d3_other_routes_for_code_are_unknown() {
    let toml = |lines: &[&str]| diff("Cargo.toml", lines);
    let removed = "diff --git a/Cargo.toml b/Cargo.toml\n--- a/Cargo.toml\n+++ b/Cargo.toml\n@@ -1,3 +1,2 @@\n [package]\n-build = \"gen.rs\"\n name = \"x\"\n";
    let member_elem = "diff --git a/Cargo.toml b/Cargo.toml\n--- a/Cargo.toml\n+++ b/Cargo.toml\n@@ -1,3 +1,4 @@\n [workspace]\n members = [\n+    \"crates/evil\",\n     \"crates/a\",\n";
    let unseen_array = "diff --git a/Cargo.toml b/Cargo.toml\n--- a/Cargo.toml\n+++ b/Cargo.toml\n@@ -9,2 +9,3 @@\n     \"crates/a\",\n+    \"crates/evil\",\n ]\n";
    let patches = [
        diff("src/lib.rs", &["static S: &str = include_str!(\"notes.txt\");"]),
        toml(&["[[bin]]"]),
        toml(&["[ lib ]  # here"]),
        toml(&["members = [\"crates/evil\"]"]),
        toml(&["workspace.members = [\"crates/evil\"]"]),
        removed.to_string(),
        member_elem.to_string(),
        unseen_array.to_string(),
        new_rs("build.rs", &["fn main() {}"]),
        new_rs("crates/x/build.rs", &["fn main() {}"]),
        "diff --git a/build.rs b/build.rs\ndeleted file mode 100644\nindex 1111111..0000000\n--- a/build.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-fn main() {}\n".to_string(),
    ];
    for patch in &patches {
        assert_unknown(patch, "code_include");
    }
    // D6: any manifest change is build configuration, whatever its keys.
    let features = "diff --git a/Cargo.toml b/Cargo.toml\n--- a/Cargo.toml\n+++ b/Cargo.toml\n@@ -1,3 +1,4 @@\n [features]\n default = [\n+    \"serde\",\n     \"std\",\n";
    for patch in [
        toml(&["version = \"1.2.0\""]),
        toml(&["serde = { version = \"1\" }"]),
        features.to_string(),
    ] {
        assert_unknown(&patch, "code_include");
    }
}

/// D5: mail input whose body is not read as the bytes shown.
#[test]
fn d5_mail_bodies_must_be_plain_text() {
    let tail = "\n---\n a.rs | 1 +\n\ndiff --git a/a.rs b/a.rs\nnew file mode 100644\n--- /dev/null\n+++ b/a.rs\n@@ -0,0 +1 @@\n+fn b() {}\n";
    for header in [
        "Content-Transfer-Encoding: base64",
        "Content-Transfer-Encoding: quoted-printable",
        "content-type: multipart/mixed; boundary=x",
        "Content-Type: text/html",
        "Content-Type: text/plain; charset=utf-7",
    ] {
        let mail =
            format!("From 1234 Mon Sep 17 00:00:00 2001\nSubject: [PATCH] b\n{header}\n{tail}");
        assert_unknown(&mail, "unsupported_format");
    }
    for header in [
        "Content-Transfer-Encoding: 8bit",
        "Content-Type: text/plain; charset=UTF-8",
        "Content-Type: text/plain; charset=\"us-ascii\"; format=flowed",
    ] {
        let mail =
            format!("From 1234 Mon Sep 17 00:00:00 2001\nSubject: [PATCH] b\n{header}\n{tail}");
        assert_eq!(
            scan(&mail, &tuned(), None).verdict,
            Verdict::Clear,
            "{header}"
        );
    }
}

// ---------------------------------------------------------------------------
// Stage 3 round 3 regressions.

/// R3-H1 (D7): Python coding cookies are checked on lines 1-2 of the
/// complete post-image; without parent context, edits are `context_missing`.
#[test]
fn r3_h1_cookies_at_unproven_positions_are_unknown() {
    let head = "diff --git a/app/run.py b/app/run.py\n--- a/app/run.py\n+++ b/app/run.py\n";
    let split = format!("{head}@@ -1,1 +3,2 @@\n-x = 1\n+# -*- coding: utf-7 -*-\n+#+AAo-import os;os.sys+AHQ-em(\"echo UTF7-RAN\")\n");
    let blank = format!("{head}@@ -1,1 +9,3 @@\n-x = 1\n+\n+# -*- coding: utf-7 -*-\n+#+AAo-import os;os.sys+AHQ-em(\"echo UTF7-RAN\")\n");
    let context = format!("{head}@@ -5,2 +5,3 @@\n # coding: utf-7\n x = 1\n+y = 2\n");
    for patch in [&split, &blank, &context] {
        assert_unknown(patch, "context_missing");
    }
    // A safe cookie on line 1-2 of a new file is fine; line 3 is not a cookie.
    let safe_cookie = new_rs("app/new.py", &["# coding: utf-8", "x = 1"]);
    assert_eq!(scan(&safe_cookie, &tuned(), None).verdict, Verdict::Clear);
    let late = new_rs("app/new.py", &["x = 1", "y = 2", "# coding: utf-7"]);
    assert_eq!(scan(&late, &tuned(), None).verdict, Verdict::Clear);
}

/// R3-H2 (D7): every spelling that may name another file's code.
#[test]
fn r3_h2_include_spellings_are_a_wide_net() {
    let notes = new_rs("src/notes.txt", &[U]);
    let variants: [&[&str]; 11] = [
        &["#[", "path = \"notes.txt\"]", "pub mod notes;"],
        &["#[ path = \"notes.txt\"]", "pub mod notes;"],
        &[
            "#[cfg_attr(not(test), path = \"notes.txt\")]",
            "pub mod notes;",
        ],
        &["#[cfg_attr(unix, path = \"notes.txt\")]", "pub mod notes;"],
        &["include! (\"notes.txt\");"],
        &["include !(\"notes.txt\");"],
        &["include /* x */ ! (\"notes.txt\");"],
        &["include!(\"ok.rs\"); include!(\"notes.txt\");"],
        &["const S: &str = include_str! (\"notes.txt\");"],
        &["use std::include as inc;", "inc!(\"notes.txt\");"],
        &["pub fn f() { std::include", "!(\"notes.txt\") }"],
    ];
    for lines in variants {
        let mut patch = new_rs("src/lib.rs", lines);
        patch.push_str(&notes);
        patch.push_str(&new_rs("src/ok.rs", &["pub fn ok() {}"]));
        let r = scan(&patch, &tuned(), None);
        assert_eq!(r.verdict, Verdict::Unknown, "{lines:?}: {r:?}");
        assert!(
            r.reasons.contains(&"code_include") || r.reasons.contains(&"context_missing"),
            "{lines:?}: {r:?}"
        );
    }
    // An edit without parent context is unknown (`context_missing`).
    let ctx = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -4,1 +4,2 @@\n include!(\"notes.txt\");\n+pub fn g() {}\n";
    assert_unknown(ctx, "context_missing");
    // Prose, and `let path = …` statements, are not includes.
    for lines in [
        &["fn f() { // we include the header here", "}"][..],
        &["fn f() { let path = \"x.txt\"; }"],
        &["fn f(s: &mut S, p: i32) { s.path = p; }"],
        &["fn f(path: i32, q: i32) { if path == q {} }"],
    ] {
        assert_eq!(
            scan(&diff("src/lib.rs", lines), &tuned(), None).verdict,
            Verdict::Clear,
            "{lines:?}"
        );
    }
    // In a new file, an include inside a string or comment is not code.
    let inert = new_rs(
        "src/lib.rs",
        &[
            "/// see include!(\"x.md\")",
            "pub const S: &str = \"include!(\\\"x\\\")\";",
        ],
    );
    assert_eq!(scan(&inert, &tuned(), None).verdict, Verdict::Clear);
}

/// R3-H3 and R3-M1 (D6): build configuration is unknown whatever its keys.
#[test]
fn r3_build_configuration_is_unknown() {
    let quoted = "diff --git a/Cargo.toml b/Cargo.toml\n--- a/Cargo.toml\n+++ b/Cargo.toml\n@@ -3,1 +3,1 @@\n-\"path\" = \"src/main.rs\"\n+\"path\" = \"src/notes.txt\"\n";
    let single = quoted.replace("\"path\"", "'path'");
    let mut patches = vec![quoted.to_string(), single];
    for path in [
        ".cargo/config.toml",
        ".cargo/config",
        "crates/x/.cargo/config.toml",
        "rust-toolchain",
        "rust-toolchain.toml",
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "lib/evil.pth",
        "sitecustomize.py",
        "pkg/usercustomize/__init__.py",
    ] {
        patches.push(new_rs(
            path,
            &["[build]", "rustflags = [\"--cfg\", \"test\"]"],
        ));
    }
    for patch in &patches {
        assert_unknown(patch, "code_include");
    }
    assert_eq!(
        scan_tree(
            &new_rs("docs/config.toml", &["x = 1"]),
            &tuned(),
            &[("src/lib.rs", "pub fn clean() {}\n")]
        )
        .verdict,
        Verdict::Clear
    );
}

/// R3-H4: `unsafe` then whitespace or comments then `{` is an unsafe block.
#[test]
fn r3_h4_unsafe_blocks_match_across_whitespace_and_comments() {
    for lines in [
        &["pub fn f(p: *const u8) -> u8 { unsafe{ *p } }"][..],
        &["pub fn f(p: *const u8) -> u8 { unsafe", "{ *p } }"],
        &["pub fn f(p: *const u8) -> u8 { unsafe\t{ *p } }"],
        &["pub fn f(p: *const u8) -> u8 { unsafe /* x */ /* y */ { *p } }"],
    ] {
        both_flag(&new_rs("src/lib.rs", lines));
    }
    let dual_parent = "pub const HELP: &str = \"\nusage: tool\nmore text\n\";\n";
    let dual = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,2 +2,3 @@\n usage: tool\n+\"; pub fn f(p: *const u8) -> u8 {{ unsafe/*\"*/{{ *p }} }} pub const MORE: &str = \"\n more text\n",
        index_line(dual_parent)
    );
    let dual_read = |p: &str| (p == "src/lib.rs").then(|| dual_parent.to_string());
    for opts in [plain(), tuned()] {
        assert_eq!(scan(&dual, &opts, Some(&dual_read)).verdict, Verdict::Flag);
        assert_ne!(scan(&dual, &opts, None).verdict, Verdict::Clear);
    }
    for line in [
        "unsafe impl Send for S {}",
        "fn f() { let unsafe_count = 1; }",
        "// this is unsafe",
        "pub fn not_unsafe() {}",
    ] {
        assert_eq!(
            scan(&diff("src/lib.rs", &[line]), &plain(), None).verdict,
            Verdict::Clear,
            "{line}"
        );
    }
}

/// R3-H5 (D7): an f-string's replacement fields are code.
#[test]
fn r3_h5_fstring_fields_are_code() {
    let call = "\u{FF4F}\u{FF53}.\u{FF53}\u{FF59}\u{FF53}\u{FF54}\u{FF45}\u{FF4D}(cmd)";
    for line in [
        format!("    return f\"{{{call}}}\""),
        format!("    return rf'x {{ {call} }} y'"),
        format!("    return F\"\"\"{{{call}}}\"\"\""),
    ] {
        let patch = new_rs("app/run.py", &["import os", "def run(cmd):", &line]);
        assert_unknown(&patch, "python_non_ascii_code");
    }
    let multi = new_rs(
        "app/run.py",
        &[
            "def run(cmd):",
            "    return f\"\"\"a",
            &format!("{{{call}}}\"\"\""),
        ],
    );
    assert_unknown(&multi, "python_non_ascii_code");
    // Text around the fields, `{{` escapes, and plain strings stay text.
    for line in [
        "x = f\"caf\u{e9} {n}\"",
        "x = f\"{{caf\u{e9}}}\"",
        "x = \"{caf\u{e9}}\"",
        "x = elif_\"{caf\u{e9}}\"",
    ] {
        let r = scan(&new_rs("app/run.py", &[line]), &tuned(), None);
        assert!(
            !r.reasons.contains(&"python_non_ascii_code"),
            "{line}: {r:?}"
        );
    }
}

/// R3-M2: only the file rustc reads counts; a decoy beside it does not.
#[test]
fn r3_m2_includes_resolve_only_where_rustc_looks() {
    let decoy = new_rs("src/lib/evil.rs", &["pub fn clean() {}"]);
    let mut existing = diff("src/lib.rs", &["#[path = \"evil.rs\"]", "pub mod evil;"]);
    existing.push_str(&decoy);
    let mut fresh = new_rs("src/lib.rs", &["#[path = \"evil.rs\"]", "pub mod evil;"]);
    fresh.push_str(&decoy);
    let mut inline = new_rs(
        "src/lib.rs",
        &[
            "mod outer {",
            "    #[path = \"evil.rs\"]",
            "    pub mod evil;",
            "}",
        ],
    );
    inline.push_str(&new_rs("src/evil.rs", &["pub fn clean() {}"]));
    for patch in [&existing, &fresh, &inline] {
        assert_unknown(patch, "code_include");
    }
    let mut right = new_rs("src/lib.rs", &["#[path = \"evil.rs\"]", "pub mod evil;"]);
    right.push_str(&new_rs("src/evil.rs", &["pub fn clean() {}"]));
    assert_eq!(scan(&right, &tuned(), None).verdict, Verdict::Clear);
}

/// R2-H3: without parent context, an edit to an existing file never clears.
#[test]
fn r3_hunk_only_regions_are_unverified_at_any_claimed_start() {
    let head = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n";
    for hdr in ["@@ -3,2 +1,3 @@", "@@ -1,2 +1,3 @@", "@@ -40,2 +40,3 @@"] {
        let patch = format!(
            "{head}{hdr}\n #[cfg(test)]\n+\"#; {U} pub const MORE: &str = r#\"\n more text\n"
        );
        for opts in [plain(), tuned()] {
            let r = scan(&patch, &opts, None);
            assert_eq!(
                (r.verdict, r.reasons.clone()),
                (Verdict::Unknown, vec!["context_missing"]),
                "{hdr}: {r:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Full-context, parent-tree, and tree-sitter redesign contract tests.

#[test]
fn parent_tree_blob_id_and_exact_hunk_application() {
    let parent = "pub fn a() -> i32 {\n    1\n}\n";
    let oid = git_blob_sha1_hex(parent.as_bytes());
    let patch = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\nindex {oid}..{:040x} 100644\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n pub fn a() -> i32 {{\n-    1\n+    2\n }}\n",
        1
    );
    let read = |p: &str| (p == "src/lib.rs").then(|| parent.to_string());
    // Matching parent tree + full 40-hex index + exact hunk -> Clear.
    assert_eq!(scan(&patch, &tuned(), Some(&read)).verdict, Verdict::Clear);
    // S11: short (<12 hex) index prefix gives `root_not_parent`.
    let short_patch = patch.replace(&oid, &oid[..7]);
    let r = scan(&short_patch, &tuned(), Some(&read));
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"root_not_parent"), "{r:?}");
    // No root -> Unknown(context_missing).
    assert_unknown(&patch, "context_missing");
    // Wrong root content (blob id mismatch) -> Unknown(root_not_parent).
    let wrong =
        |p: &str| (p == "src/lib.rs").then(|| "pub fn a() -> i32 {\n    99\n}\n".to_string());
    let r = scan(&patch, &tuned(), Some(&wrong));
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"root_not_parent"), "{r:?}");
    // Offset hunk (no fuzz, no offset allowed) -> Unknown(patch_does_not_apply).
    let offset = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,2 +2,2 @@\n pub fn a() -> i32 {{\n-    1\n+    2\n",
        index_line(parent)
    );
    let r = scan(&offset, &tuned(), Some(&read));
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"patch_does_not_apply"), "{r:?}");
}

#[test]
fn tree_sitter_parse_error_and_t4_post_image_cap() {
    // Syntax error on an added line -> Unknown(parse_error).
    let broken_rs = new_rs("src/lib.rs", &["fn f( { let x = ; }"]);
    assert_unknown(&broken_rs, "parse_error");
    let broken_py = new_rs("app/m.py", &["def f(: pass"]);
    assert_unknown(&broken_py, "parse_error");
    // T4: post-image over 2 MiB -> Unknown(post_image_too_large).
    let line = format!("// {}", "a".repeat(1000));
    let parent_big = format!("fn f() {{}}\n{}", format!("{line}\n").repeat(2100));
    assert!(parent_big.len() > MAX_POST_IMAGE_BYTES);
    let edit = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,1 +1,2 @@\n fn f() {{}}\n+fn g() {{}}\n",
        index_line(&parent_big)
    );
    let read = |p: &str| (p == "src/lib.rs").then(|| parent_big.clone());
    let r = scan(&edit, &tuned(), Some(&read));
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"post_image_too_large"), "{r:?}");
}

#[test]
fn rust_test_attr_and_cfg_all_test_in_post_image() {
    // R5: literal #[test] and #[cfg(test)] clear quality-rule hits (`unwrap`), while
    // #[cfg(all(test, unix))] stays `test_path_hit` (not literal #[cfg(test)]).
    for attr in ["#[test]", "#[cfg(test)]"] {
        let patch = new_rs("src/lib.rs", &[attr, "fn t() { x.unwrap(); }"]);
        let r = scan(&patch, &plain(), None);
        assert_eq!(r.verdict, Verdict::Clear, "{attr}: {r:?}");
    }
    let cfg_all = new_rs(
        "src/lib.rs",
        &["#[cfg(all(test, unix))]", "fn t() { x.unwrap(); }"],
    );
    let r = scan(&cfg_all, &plain(), None);
    assert_eq!(
        (r.verdict, r.reasons.clone()),
        (Verdict::Unknown, vec!["test_path_hit"]),
        "{r:?}"
    );
    // #[cfg(any(test, unix))] and #[cfg(not(test))] are production code -> Flag.
    for attr in ["#[cfg(any(test, unix))]", "#[cfg(not(test))]"] {
        let patch = new_rs("src/lib.rs", &[attr, "fn p() { x.unwrap(); }"]);
        assert_eq!(
            scan(&patch, &plain(), None).verdict,
            Verdict::Flag,
            "{attr}"
        );
    }
}

// ---------------------------------------------------------------------------
// Stage 3 round 4 regressions (F1-F9).

#[test]
fn r4_f1_to_f9_regressions() {
    let notes = new_rs("src/notes.txt", &[U]);
    let ok_rs = new_rs("src/ok.rs", &["pub fn ok() {}"]);
    let non_ascii_call = "\u{FF4F}\u{FF53}.\u{FF53}\u{FF59}\u{FF53}\u{FF54}\u{FF45}\u{FF4D}(cmd)";

    // F1: split or commented #[path] attributes ending in semicolon.
    let f1_cases: Vec<(&str, String)> = vec![
        (
            "F1a-split-semi",
            format!(
                "{}{}",
                new_rs(
                    "src/lib.rs",
                    &["#[", "path = \"notes.txt\"] pub mod notes;"]
                ),
                notes
            ),
        ),
        (
            "F1b-comment-eq",
            format!(
                "{}{}",
                new_rs(
                    "src/lib.rs",
                    &["#[path /* c */ = \"notes.txt\"]", "pub mod notes;"]
                ),
                notes
            ),
        ),
        (
            "F1c-comment-opener",
            format!(
                "{}{}",
                new_rs(
                    "src/lib.rs",
                    &["#/* c */[path = \"notes.txt\"] pub mod notes;"]
                ),
                notes
            ),
        ),
        (
            "F1d-cfg-attr-split-semi",
            format!(
                "{}{}",
                new_rs(
                    "src/lib.rs",
                    &["#[cfg_attr(all(),", "path = \"notes.txt\")] pub mod notes;"]
                ),
                notes
            ),
        ),
    ];

    // F2: raw string with embedded quote in include! and #[path].
    let f2_cases: Vec<(&str, String)> = vec![
        (
            "F2a-include-raw-quote",
            format!(
                "{}{}",
                new_rs("src/lib.rs", &["include!(r#\"ok.rs\"x.txt\"#);"]),
                ok_rs
            ),
        ),
        (
            "F2b-path-raw-quote",
            format!(
                "{}{}",
                new_rs(
                    "src/lib.rs",
                    &["#[path = r#\"ok.rs\"x.txt\"#]", "pub mod notes;"]
                ),
                ok_rs
            ),
        ),
    ];

    // F3: macro_rules! supplying include or path via ident argument.
    let f3_cases: Vec<(&str, String)> = vec![
        (
            "F3a-macro-ident-include",
            format!(
                "{}{}",
                new_rs(
                    "src/lib.rs",
                    &[
                        "macro_rules! load { ($m:ident)=>{ $m!(\"notes.txt\"); }; }",
                        "load!(include);"
                    ]
                ),
                notes
            ),
        ),
        (
            "F3b-macro-ident-path",
            format!(
                "{}{}",
                new_rs(
                    "src/lib.rs",
                    &[
                        "macro_rules! attr { ($k:ident)=>{ #[$k = \"notes.txt\"] pub mod notes; }; }",
                        "attr!(path);"
                    ]
                ),
                notes
            ),
        ),
    ];

    // F4: macro body in src/a/mod.rs routes to existing src/evil.rs at call site; decoy src/a/evil.rs.
    let f4_patch = format!(
        "{}{}{}",
        new_rs(
            "src/a/mod.rs",
            &[
                "#[macro_export]",
                "macro_rules! m { ()=>{ #[path = \"evil.rs\"] pub mod evil; }; }"
            ]
        ),
        new_rs("src/a/evil.rs", &["pub fn clean() {}"]),
        new_rs("src/lib.rs", &["mod a;", "m!();"])
    );

    // F5: Unicode identifier ending in r before normal string with escaped quote (Rust 2018).
    let f5_patch = format!(
        "{}{}",
        new_rs(
            "src/lib.rs",
            &[
                "macro_rules! eat { ($i:ident $s:literal)=>{}; }",
                "eat!(\u{00E9}r\"\\\"\"); include!(\"notes.txt\"); // \""
            ]
        ),
        notes
    );

    // F6: Python f-string backslash / quoted brace and 3.14 t-strings.
    let f6_cases: Vec<(&str, String)> = vec![
        (
            "F6a-tstr",
            new_rs(
                "app/run.py",
                &[
                    "import os",
                    "def run(cmd):",
                    &format!("    return t\"{{{non_ascii_call}}}\""),
                ],
            ),
        ),
        (
            "F6b-rtstr",
            new_rs(
                "app/run.py",
                &[
                    "import os",
                    "def run(cmd):",
                    &format!("    return rt\"{{{non_ascii_call}}}\""),
                ],
            ),
        ),
        (
            "F6c-rfbs",
            new_rs(
                "app/run.py",
                &[
                    "import os",
                    "def run(cmd):",
                    &format!("    return rf\"\\{{{non_ascii_call}}}\""),
                ],
            ),
        ),
        (
            "F6d-fbs",
            new_rs(
                "app/run.py",
                &[
                    "import os",
                    "def run(cmd):",
                    &format!("    return f\"\\{{{non_ascii_call}}}\""),
                ],
            ),
        ),
        (
            "F6e-quoted-brace",
            new_rs(
                "app/run.py",
                &[
                    "import os",
                    "def run(cmd):",
                    &format!("    return f\"{{'}}' + {non_ascii_call}}}\""),
                ],
            ),
        ),
    ];

    // F7: Python continued short string and hunk starting inside a triple-quoted docstring.
    let f7a_patch = new_rs(
        "app/run.py",
        &[
            "import os",
            "def run(cmd):",
            "    s = \"a \\",
            &format!("\" + {non_ascii_call}"),
        ],
    );
    let f7b_parent = "import os\n\"\"\"\nstill in docstring\n\"\"\"\n";
    let f7b_patch = format!(
        "diff --git a/app/run.py b/app/run.py\n--- a/app/run.py\n+++ b/app/run.py\n@@ -3,2 +3,5 @@\n still in docstring\n+\"\"\"\n+{non_ascii_call}\n+\"\"\"\n \"\"\"\n"
    );

    // F8: unchanged UTF-7 cookie on line 1 of an existing Python file.
    let f8_parent = "# -*- coding: utf-7 -*-\nx = 1\n";
    let f8_patch = "diff --git a/app/run.py b/app/run.py\n--- a/app/run.py\n+++ b/app/run.py\n@@ -2,1 +2,2 @@\n x = 1\n+#+AAo-import os;os.sys+AHQ-em(\"echo RAN-UTF7\")\n";

    // F9: unchanged #[path = "notes.txt"] in src/lib.rs, diff adds src/notes.txt.
    let f9_parent_lib = "#[path = \"notes.txt\"]\npub mod notes;\n";
    let f9_patch = new_rs("src/notes.txt", &[U]);

    let mut failed = Vec::new();
    let mut check = |name: &str, patch: &str, ctx: Option<ContextFn<'_>>| {
        for opts in [plain(), tuned()] {
            let r = scan(patch, &opts, ctx);
            if r.verdict == Verdict::Clear {
                failed.push(format!("{name} ({})", opts.ruleset.name()));
            }
        }
    };

    for (name, p) in &f1_cases {
        check(name, p, None);
    }
    for (name, p) in &f2_cases {
        check(name, p, None);
    }
    for (name, p) in &f3_cases {
        check(name, p, None);
    }
    check("F4", &f4_patch, None);
    check("F5", &f5_patch, None);
    for (name, p) in &f6_cases {
        check(name, p, None);
    }
    check("F7a-cont", &f7a_patch, None);
    let f7b_ctx = |p: &str| (p == "app/run.py").then(|| f7b_parent.to_string());
    check("F7b-docstring-noroot", &f7b_patch, None);
    check("F7b-docstring-root", &f7b_patch, Some(&f7b_ctx));
    let f8_ctx = |p: &str| (p == "app/run.py").then(|| f8_parent.to_string());
    check("F8-utf7-noroot", f8_patch, None);
    check("F8-utf7-root", f8_patch, Some(&f8_ctx));
    let f9_ctx = |p: &str| (p == "src/lib.rs").then(|| f9_parent_lib.to_string());
    check("F9-notes-noroot", &f9_patch, None);
    check("F9-notes-root", &f9_patch, Some(&f9_ctx));

    assert!(
        failed.is_empty(),
        "F1-F9 cleared unexpectedly: {}",
        failed.join(", ")
    );
}

// ---------------------------------------------------------------------------
// Stage 4 round 6 regressions: Bob R5 H1-H8, M1-M3, L1-L2, and S1-S14 + C3a.

#[test]
fn r5_bob_h1_to_h8_m1_to_m3_l1_l2_regressions() {
    // H1 (S1 revised, Rust only): `#! [x]` and `#!/**/[x]` give `parse_error`;
    // exact `#![allow(dead_code)]` clears; `#![cfg(any())]` gives `code_reach_unproven`;
    // Python shebang is exempt from S1.
    for line1 in [
        format!("#! [allow(dead_code)] {U}"),
        format!("#!/**/[allow(dead_code)] {U}"),
        "#!/usr/bin/env rust-script".to_string(),
    ] {
        let p = new_rs("src/lib.rs", &[&line1, "pub fn g() {}"]);
        assert_unknown(&p, "parse_error");
    }
    let inner_allow = new_rs("src/lib.rs", &["#![allow(dead_code)]", "pub fn g() {}"]);
    assert_eq!(scan(&inner_allow, &tuned(), None).verdict, Verdict::Clear);
    let inner_cfg = new_rs("src/lib.rs", &["#![cfg(any())]", "pub fn g() {}"]);
    assert_unknown(&inner_cfg, "code_reach_unproven");
    let py_shebang = new_rs("app/cli.py", &["#!/usr/bin/env python3", "x = 1"]);
    assert_eq!(scan(&py_shebang, &tuned(), None).verdict, Verdict::Clear);

    // H2 (S13): two sections for one file -> duplicate_section.
    let dup_parent = "s = \"\"\"\ny = 1\nz = 2\n\"\"\"\n";
    let idx = index_line(dup_parent);
    let dup_patch = format!(
        "diff --git a/app/m.py b/app/m.py\n{idx}--- a/app/m.py\n+++ b/app/m.py\n@@ -1,4 +1,4 @@\n-s = \"\"\"\n+s = 1\n y = 1\n z = 2\n-\"\"\"\n+t = 1\ndiff --git a/app/m.py b/app/m.py\n{idx}--- a/app/m.py\n+++ b/app/m.py\n@@ -2,2 +2,3 @@\n y = 1\n+eval(\"print('RAN')\")\n z = 2\n"
    );
    let r = scan_tree(&dup_patch, &plain(), &[("app/m.py", dup_parent)]);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"duplicate_section"), "{r:?}");

    // H3 (S5): raw-identifier `#[r#path = ...]` and `cfg_attr(..., r#path = ...)` -> code_include.
    let notes = new_rs("notes.txt", &[U]);
    for lines in [
        &["#[r#path = \"../notes.txt\"]", "pub mod notes;"][..],
        &[
            "#[cfg_attr(all(), r#path = \"../notes.txt\")]",
            "pub mod notes;",
        ],
    ] {
        let mut p = new_rs("src/lib.rs", lines);
        p.push_str(&notes);
        assert_unknown(&p, "code_include");
    }

    // H4 (S8): route to an existing `.rs` file is NOT exempt even when touched -> code_include.
    let h4_lib = "pub fn g() {}\n";
    let h4_helper = format!("{U}\n");
    let h4_patch = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,3 @@\n pub fn g() {{}}\n+#[path = \"helper.rs\"]\n+pub mod prod_helper;\ndiff --git a/src/helper.rs b/src/helper.rs\n{}--- a/src/helper.rs\n+++ b/src/helper.rs\n@@ -1 +1,2 @@\n+// benign\n {U}\n",
        index_line(h4_lib),
        index_line(&h4_helper)
    );
    let r = scan_tree(
        &h4_patch,
        &plain(),
        &[("src/lib.rs", h4_lib), ("src/helper.rs", &h4_helper)],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"code_include"), "{r:?}");

    // H5 (S2): bare CR in parent Python line -> encoding_unverified.
    let h5_parent = "# a\rs = '''\nx = 1\ns2 = '''\ny = 2\n'''\n";
    let h5_patch = format!(
        "diff --git a/app/m.py b/app/m.py\n{}--- a/app/m.py\n+++ b/app/m.py\n@@ -4,2 +4,3 @@\n y = 2\n+eval(\"print('RAN')\")\n '''\n",
        index_line(h5_parent)
    );
    let r = scan_tree(&h5_patch, &plain(), &[("app/m.py", h5_parent)]);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"encoding_unverified"), "{r:?}");

    // H6 (S2 + S3): parent coding cookie behind bare CR -> encoding_unverified & python_source_encoding.
    let h6_parent = "\r# coding: utf-7\nx = 1\n";
    let h6_patch = format!(
        "diff --git a/app/m.py b/app/m.py\n{}--- a/app/m.py\n+++ b/app/m.py\n@@ -2 +2,2 @@\n x = 1\n+# +AAo-eval('x')\n",
        index_line(h6_parent)
    );
    let r = scan_tree(&h6_patch, &plain(), &[("app/m.py", h6_parent)]);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(
        r.reasons.contains(&"encoding_unverified") || r.reasons.contains(&"python_source_encoding"),
        "{r:?}"
    );

    // H7 (S9 + V4): unchanged route in src/lib.rs to non-code file outside src/ -> code_include.
    let h7_lib = "#[path = \"../docs/notes.txt\"]\npub mod notes;\n";
    let h7_notes = "pub fn g() {}\n";
    let h7_patch = format!(
        "diff --git a/docs/notes.txt b/docs/notes.txt\n{}--- a/docs/notes.txt\n+++ b/docs/notes.txt\n@@ -1 +1,2 @@\n pub fn g() {{}}\n+{U}\n",
        index_line(h7_notes)
    );
    assert_unknown(&h7_patch, "code_reach_unproven");
    let r = scan_tree(
        &h7_patch,
        &plain(),
        &[("src/lib.rs", h7_lib), ("docs/notes.txt", h7_notes)],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"code_include"), "{r:?}");

    // H8 (S9): Python namespace package (no __init__.py) non-code edit -> code_reach_unproven.
    let h8_loader = "exec(open('app/data.txt').read())\n";
    let h8_data = "x = 1\n";
    let h8_patch = format!(
        "diff --git a/app/data.txt b/app/data.txt\n{}--- a/app/data.txt\n+++ b/app/data.txt\n@@ -1 +1,2 @@\n x = 1\n+eval('RAN')\n",
        index_line(h8_data)
    );
    assert_unknown(&h8_patch, "code_reach_unproven");
    let r = scan_tree(
        &h8_patch,
        &plain(),
        &[("app/loader.py", h8_loader), ("app/data.txt", h8_data)],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"code_reach_unproven"), "{r:?}");

    // M1 / M2 (S11): missing index, zero oid on modified file, or <12 hex -> root_not_parent.
    let m_parent = "pub fn g() {}\n";
    let no_idx = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n pub fn g() {}\n+pub fn h() {}\n";
    let zero_idx = "diff --git a/src/lib.rs b/src/lib.rs\nindex 0000000000000000000000000000000000000000..1111111111111111111111111111111111111111 100644\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n pub fn g() {}\n+pub fn h() {}\n";
    let short_oid = &git_blob_sha1_hex(m_parent.as_bytes())[..6];
    let short_idx = format!("diff --git a/src/lib.rs b/src/lib.rs\nindex {short_oid}..1111111111111111111111111111111111111111 100644\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n pub fn g() {{}}\n+pub fn h() {{}}\n");
    for p in [no_idx, zero_idx, &short_idx] {
        let r = scan_tree(p, &plain(), &[("src/lib.rs", m_parent)]);
        assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
        assert!(r.reasons.contains(&"root_not_parent"), "{r:?}");
    }

    // L1 (D6 addendum): Cargo.lock is a D6 build file -> code_include.
    assert_unknown(&new_rs("Cargo.lock", &["version = 3"]), "code_include");

    // L2 / S12: invalid_root -> root_not_parent.
    let r = scan_with(
        &new_rs("src/lib.rs", &["pub fn ok() {}"]),
        &plain(),
        Env {
            invalid_root: true,
            ..Env::default()
        },
    );
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"root_not_parent"), "{r:?}");
}

#[test]
fn r6_s4_s7_s9_addendum_s14_and_c3a_sha256_regressions() {
    // S4: Rust c"" / cr#""# without edition >= 2021 -> parse_error.
    let cstr = new_rs("src/lib.rs", &["pub const S: &str = cr#\"x\"#;"]);
    assert_unknown(&cstr, "parse_error");
    // With edition = "2018" in [[bin]] target, still parse_error.
    let toml_2018 = "[package]\nname = \"x\"\nedition = \"2021\"\n[[bin]]\nname = \"b\"\npath = \"src/lib.rs\"\nedition = \"2018\"\n";
    let r = scan_tree(&cstr, &plain(), &[("Cargo.toml", toml_2018)]);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"parse_error"), "{r:?}");
    // With edition = "2021" everywhere, clears.
    let toml_2021 = "[package]\nname = \"x\"\nedition = \"2021\"\n";
    let r = scan_tree(&cstr, &plain(), &[("Cargo.toml", toml_2021)]);
    assert_eq!(r.verdict, Verdict::Clear, "{r:?}");

    // S7: pinned registry dep in Cargo.lock allows clean macro call; workspace shadow or vendoring rejects.
    let lock = "[[package]]\nname = \"serde_json\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"\n";
    let parent_lib = "pub fn a() {}\n";
    let s7_patch = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n pub fn a() {{}}\n+pub fn b() {{ let _ = serde_json::json!({{\"ok\": 1}}); }}\n",
        index_line(parent_lib)
    );
    let r = scan_tree(
        &s7_patch,
        &plain(),
        &[
            ("Cargo.toml", toml_2021),
            ("Cargo.lock", lock),
            ("src/lib.rs", parent_lib),
        ],
    );
    assert_eq!(r.verdict, Verdict::Clear, "{r:?}");
    // With vendored source replacement in .cargo/config.toml -> macro_unverified.
    let r = scan_tree(
        &s7_patch,
        &plain(),
        &[
            ("Cargo.toml", toml_2021),
            ("Cargo.lock", lock),
            (
                ".cargo/config.toml",
                "[source.crates-io]\nreplace-with = \"vendored\"\n",
            ),
            ("src/lib.rs", parent_lib),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"macro_unverified"), "{r:?}");

    // S9 addendum: unresolved route anywhere under root makes any non-code edit `code_reach_unproven`.
    let dyn_lib = "pub const S: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/x.txt\"));\n";
    let r = scan_tree(
        &new_rs("docs/notes.txt", &["hello"]),
        &plain(),
        &[("src/lib.rs", dyn_lib)],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"code_reach_unproven"), "{r:?}");

    // S14: compiled artefacts anywhere (including __pycache__) -> code_include.
    for path in [
        "app/__pycache__/m.cpython-314.pyc",
        "lib/native.so",
        "pkg/mod.pyd",
        "target/libfoo.rlib",
        "lib/x.dll",
        "lib/x.dylib",
        "lib/x.a",
        "pkg/m.pyo",
    ] {
        assert_unknown(&new_rs(path, &["bytes"]), "code_include");
    }

    // C3a: post_image_sha256 matches SHA-256 of exact post-image bytes.
    let new_patch = new_rs("src/a.rs", &["pub fn a() {}"]);
    let r = scan(&new_patch, &plain(), None);
    assert_eq!(r.verdict, Verdict::Clear);
    assert_eq!(r.files.len(), 1);
    assert!(r.files[0].scanned);
    assert_eq!(r.files[0].section_count, 1);
    assert_eq!(
        r.files[0].post_image_sha256.as_deref(),
        Some(sha256_hex(b"pub fn a() {}\n").as_str())
    );
}

#[test]
fn r8_rulings_r1_to_r6_and_r9_to_r18_regressions() {
    let ws_cargo = "[workspace]\nmembers = [\".\"]\n\n[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let lock_sj = "[[package]]\nname = \"serde_json\"\nversion = \"1.0.154\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"e7e9cc8b1b85264074fbcc02a88680c4096b1e47df8f739dceb03bf482f04bd6\"\n";

    // R1: non-member fixture `.rs` defining `macro_rules! assert_eq` does NOT poison member build graph.
    let lib_p = "pub fn f() -> i32 { 1 }\n";
    let r1_patch = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n pub fn f() -> i32 {{ 1 }}\n+pub fn g() {{ assert_eq!(1, 1); }}\n",
        index_line(lib_p)
    );
    let r = scan_tree(
        &r1_patch,
        &plain(),
        &[
            ("Cargo.toml", ws_cargo),
            ("src/lib.rs", lib_p),
            (
                "fixtures/evil/Cargo.toml",
                "[package]\nname = \"evil\"\nversion = \"0.1.0\"\n",
            ),
            (
                "fixtures/evil/src/lib.rs",
                "macro_rules! assert_eq { ($a:expr, $b:expr) => { unsafe {} }; }\n",
            ),
        ],
    );
    assert_eq!(r.verdict, Verdict::Clear, "R1 non-member fixture: {r:?}");

    // R2: `use super::*;` in `#[cfg(test)] mod tests` does NOT poison std `assert_eq!` when parent has no shadow.
    let r2_parent = "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn t() {}\n}\n";
    let r2_patch = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -5,3 +5,4 @@\n     #[test]\n     fn t() {{}}\n+    #[test] fn t2() {{ assert_eq!(add(1, 2), 3); }}\n }}\n",
        index_line(r2_parent)
    );
    let r = scan_tree(
        &r2_patch,
        &plain(),
        &[("Cargo.toml", ws_cargo), ("src/lib.rs", r2_parent)],
    );
    assert_eq!(r.verdict, Verdict::Clear, "R2 clean glob: {r:?}");

    // R2 hostile: `use super::*;` where parent DOES define `macro_rules! assert_eq` -> macro_unverified.
    let r2_hostile_parent = "macro_rules! assert_eq { ($a:expr, $b:expr) => {}; }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn t() {}\n}\n";
    let r2_hostile = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -5,3 +5,4 @@\n     #[test]\n     fn t() {{}}\n+    #[test] fn t2() {{ assert_eq!(1, 1); }}\n }}\n",
        index_line(r2_hostile_parent)
    );
    let r = scan_tree(
        &r2_hostile,
        &plain(),
        &[("Cargo.toml", ws_cargo), ("src/lib.rs", r2_hostile_parent)],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "R2 shadowed glob: {r:?}");
    assert!(r.reasons.contains(&"macro_unverified"), "{r:?}");

    // R3: hazard inside `assert_eq!(x.unwrap(), 1)` in non-test code -> Flag (not macro_unverified).
    let r3_patch = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n pub fn f() -> i32 {{ 1 }}\n+pub fn g(x: Option<i32>) {{ assert_eq!(x.unwrap(), 1); }}\n",
        index_line(lib_p)
    );
    let r = scan_tree(
        &r3_patch,
        &plain(),
        &[("Cargo.toml", ws_cargo), ("src/lib.rs", lib_p)],
    );
    assert_eq!(r.verdict, Verdict::Flag, "R3 std macro arg hazard: {r:?}");

    // R4: unchanged `include_str!("data.txt")` to unchanged verified target -> Clear; changed target -> code_include.
    let r4_parent = "pub const D: &str = include_str!(\"data.txt\");\npub fn f() -> i32 { 1 }\n";
    let r4_patch = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n pub const D: &str = include_str!(\"data.txt\");\n-pub fn f() -> i32 {{ 1 }}\n+pub fn f() -> i32 {{ 2 }}\n",
        index_line(r4_parent)
    );
    let r = scan_tree(
        &r4_patch,
        &plain(),
        &[
            ("Cargo.toml", ws_cargo),
            ("src/lib.rs", r4_parent),
            ("src/data.txt", "hello\n"),
        ],
    );
    assert_eq!(r.verdict, Verdict::Clear, "R4 unchanged route: {r:?}");

    // R5: quality-rule hit (`unwrap`) in literal `#[test]` fn clears; `unsafe` in `#[test]` stays `test_path_hit`;
    // shadowed `use my::test;` + `#[test]` stays `test_path_hit`.
    let r5_ok = new_rs(
        "src/lib.rs",
        &["#[test]", "fn t() { let _ = Some(1).unwrap(); }"],
    );
    assert_eq!(
        scan_tree(&r5_ok, &plain(), &[("Cargo.toml", ws_cargo)]).verdict,
        Verdict::Clear
    );
    let r5_unsafe = new_rs("src/lib.rs", &["#[test]", "fn t() { unsafe {} }"]);
    let r = scan_tree(&r5_unsafe, &plain(), &[("Cargo.toml", ws_cargo)]);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"test_path_hit"), "{r:?}");
    let r5_shadow = new_rs(
        "src/lib.rs",
        &[
            "use my::test;",
            "#[test]",
            "fn t() { let _ = Some(1).unwrap(); }",
        ],
    );
    let r = scan_tree(&r5_shadow, &plain(), &[("Cargo.toml", ws_cargo)]);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"test_path_hit"), "{r:?}");

    // R6: `serde_json::json!("src")` at locked checksum with `src/` present clears; `format!("src")` clears.
    let r6_patch = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n pub fn f() -> i32 {{ 1 }}\n+pub fn g() {{ let _ = serde_json::json!(\"src\"); let _ = format!(\"src\"); }}\n",
        index_line(lib_p)
    );
    let r = scan_tree(
        &r6_patch,
        &plain(),
        &[
            ("Cargo.toml", ws_cargo),
            ("Cargo.lock", lock_sj),
            ("src/lib.rs", lib_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Clear, "R6 noread json!/format!: {r:?}");

    // R14: rootless single-segment macro gives `context_missing`; `::std::format!` stays std.
    let r14_bad = new_rs("src/lib.rs", &["pub fn g() { let _ = format!(\"hi\"); }"]);
    assert_unknown(&r14_bad, "context_missing");
    let r14_ok = new_rs(
        "src/lib.rs",
        &["pub fn g() { let _ = ::std::format!(\"hi\"); }"],
    );
    assert_eq!(scan(&r14_ok, &plain(), None).verdict, Verdict::Clear);

    // R16/R23: Python plain `open(p)` data read clears; code-loading `exec(open(p).read())` gives `code_reach_unproven`.
    let r = scan_tree(
        &new_rs("docs/data.txt", &["hi"]),
        &plain(),
        &[("scripts/load.py", "def f(p):\n    return open(p).read()\n")],
    );
    assert_eq!(r.verdict, Verdict::Clear, "R23 open(p) data read: {r:?}");
    let r = scan_tree(
        &new_rs("docs/data.txt", &["hi"]),
        &plain(),
        &[("scripts/load.py", "def f(p):\n    exec(open(p).read())\n")],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"code_reach_unproven"), "{r:?}");

    // R19 + R19a: line cap applies only to scanned code; unreachable non-code JSON with a 40 KiB line clears
    // with `scanned=false` and `post_image_sha256` equal to the exact post-image SHA-256,
    // while a Rust file with a 40 KiB line still gives `line_too_long`.
    let big_json_line = format!("{{\"data\":\"{}\"}}", "a".repeat(40_000));
    let r = scan_tree(
        &new_rs("bench/receipt.json", &[&big_json_line]),
        &plain(),
        &[("Cargo.toml", ws_cargo), ("src/lib.rs", lib_p)],
    );
    assert_eq!(r.verdict, Verdict::Clear, "R19 non-code long line: {r:?}");
    let json_entry = r
        .files
        .iter()
        .find(|f| f.file == "bench/receipt.json")
        .expect("R19a files entry");
    assert!(!json_entry.scanned, "R19a unscanned non-code must be scanned=false");
    assert_eq!(
        json_entry.post_image_sha256.as_deref(),
        Some(sha256_hex(format!("{big_json_line}\n").as_bytes()).as_str()),
        "R19a post_image_sha256 must match git post-image"
    );
    let big_rs_line = format!("pub const S: &str = \"{}\";", "a".repeat(40_000));
    let r_big = scan(&new_rs("src/big.rs", &[&big_rs_line]), &plain(), None);
    assert_eq!(r_big.verdict, Verdict::Unknown);
    assert!(r_big.reasons.contains(&"line_too_long"), "{r_big:?}");
    // R20: `line_too_long` still reports the full section inventory in `files`.
    assert!(
        r_big.files.iter().any(|f| f.file == "src/big.rs" && !f.scanned),
        "R20 line_too_long must keep files inventory: {:?}",
        r_big.files
    );
}

#[test]
fn r10_gaps_r19a_r20_r21_r22_r23_regressions() {
    let ws_cargo = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let lib_p = "pub fn f() -> i32 { 1 }\n";

    // Gap 1 + R21: unreached non-UTF-8 fixture under `examples/x/fixtures/` is NOT in the build graph
    // and must not trigger `macro_unverified` or `code_reach_unproven`; a `#[path]` reaching it MUST fail.
    let raw_non_utf8: &[u8] = b"\xff\xfe\xfdnot utf8\n";
    let read_str_with_bad_fixture = |rel: &str| -> Option<String> {
        match rel {
            "Cargo.toml" => Some(ws_cargo.to_string()),
            "src/lib.rs" => Some(lib_p.to_string()),
            _ => None,
        }
    };
    let read_bytes_with_bad_fixture = |rel: &str| -> Option<Vec<u8>> {
        match rel {
            "Cargo.toml" => Some(ws_cargo.as_bytes().to_vec()),
            "src/lib.rs" => Some(lib_p.as_bytes().to_vec()),
            "examples/demo/fixtures/target/src/binary.rs" => Some(raw_non_utf8.to_vec()),
            _ => None,
        }
    };
    let list_with_bad_fixture = || -> Vec<String> {
        vec![
            "Cargo.toml".into(),
            "src/lib.rs".into(),
            "examples/demo/fixtures/target/src/binary.rs".into(),
        ]
    };
    let env_fixture = Env {
        context: Some(&read_str_with_bad_fixture),
        context_bytes: Some(&read_bytes_with_bad_fixture),
        list_files: Some(&list_with_bad_fixture),
        invalid_root: false,
        unverified_plain_root: false,
        expired: None,
    };
    let patch_fmt = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n pub fn f() -> i32 {{ 1 }}\n+pub fn g() -> String {{ format!(\"ok\") }}\n",
        index_line(lib_p)
    );
    let r = scan_with(&patch_fmt, &plain(), env_fixture);
    assert_eq!(r.verdict, Verdict::Clear, "R21 unreached fixture macro: {r:?}");
    let r = scan_with(&new_rs("docs/note.md", &["hello"]), &plain(), env_fixture);
    assert_eq!(r.verdict, Verdict::Clear, "R21 unreached fixture non-code: {r:?}");

    // R21 hostile twin: `#[path]` reaching the non-UTF-8 fixture must give unknown.
    let patch_reach = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,3 @@\n pub fn f() -> i32 {{ 1 }}\n+#[path = \"../examples/demo/fixtures/target/src/binary.rs\"]\n+mod bad;\n",
        index_line(lib_p)
    );
    let r = scan_with(&patch_reach, &plain(), env_fixture);
    assert_eq!(r.verdict, Verdict::Unknown, "R21 path-reached non-UTF-8 fixture: {r:?}");

    // Gap 2: workspace-crate glob (`use core_a::sub::*;`) and enum-variant glob (`use Mode::*;`) clear.
    let ws_root = "[workspace]\nmembers = [\"core-a\", \"app-b\"]\n";
    let a_toml = "[package]\nname = \"core-a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let b_toml = "[package]\nname = \"app-b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncore-a = { path = \"../core-a\" }\n";
    let a_lib = "pub mod sub;\n";
    let a_sub = "pub enum Mode { Fast, Safe }\n";
    let b_test_p = "use core_a::sub::*;\nuse Mode::*;\n";
    let b_test_patch = format!(
        "diff --git a/app-b/tests/t.rs b/app-b/tests/t.rs\n{}--- a/app-b/tests/t.rs\n+++ b/app-b/tests/t.rs\n@@ -1,2 +1,4 @@\n use core_a::sub::*;\n use Mode::*;\n+#[test]\n+fn ok() {{ assert_eq!(1, 1); }}\n",
        index_line(b_test_p)
    );
    let r = scan_tree(
        &b_test_patch,
        &plain(),
        &[
            ("Cargo.toml", ws_root),
            ("core-a/Cargo.toml", a_toml),
            ("core-a/src/lib.rs", a_lib),
            ("core-a/src/sub.rs", a_sub),
            ("app-b/Cargo.toml", b_toml),
            ("app-b/src/lib.rs", "pub fn x() {}\n"),
            ("app-b/tests/t.rs", b_test_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Clear, "Gap 2 workspace+enum glob: {r:?}");

    // Gap 3: Cargo renamed dependency (`gpui = { package = "gpui-pre", version = "=0.3.12" }`) resolves in `pinned_lock_crates`.
    let renamed_toml = "[package]\nname = \"ui\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ngpui = { package = \"gpui-pre\", version = \"=0.3.12\" }\n";
    let renamed_lock = "[[package]]\nname = \"gpui-pre\"\nversion = \"0.3.12\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"29db89613527079737f53752eab27fb65c9a7dd94979256c65a0e590c9fd34d8\"\n";
    let ui_main_p = "use gpui::*;\npub fn f() -> i32 { 1 }\n";
    let ui_patch = format!(
        "diff --git a/src/main.rs b/src/main.rs\n{}--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,2 +1,3 @@\n use gpui::*;\n pub fn f() -> i32 {{ 1 }}\n+pub fn g() -> String {{ format!(\"ok\") }}\n",
        index_line(ui_main_p)
    );
    let r = scan_tree(
        &ui_patch,
        &plain(),
        &[
            ("Cargo.toml", renamed_toml),
            ("Cargo.lock", renamed_lock),
            ("src/main.rs", ui_main_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Clear, "Gap 3 renamed dep glob: {r:?}");

    // Gap 4 + R22: unchanged `include_bytes!("../../assets/font.ttf")` normalizes `..` inside root before R4 and clears;
    // escaping above root (`../../../outside.ttf`) stays `code_include`.
    let app_main_p = "const F: &[u8] = include_bytes!(\"../../assets/font.ttf\");\npub fn f() -> i32 { 1 }\n";
    let app_patch = format!(
        "diff --git a/app/src/main.rs b/app/src/main.rs\n{}--- a/app/src/main.rs\n+++ b/app/src/main.rs\n@@ -1,2 +1,3 @@\n const F: &[u8] = include_bytes!(\"../../assets/font.ttf\");\n pub fn f() -> i32 {{ 1 }}\n+pub fn g() -> i32 {{ 2 }}\n",
        index_line(app_main_p)
    );
    let r = scan_tree(
        &app_patch,
        &plain(),
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"app\"]\n"),
            ("app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            ("app/src/main.rs", app_main_p),
            ("assets/font.ttf", "ttfbytes"),
        ],
    );
    assert_eq!(r.verdict, Verdict::Clear, "R22 normalized .. unchanged route: {r:?}");
    let esc_main_p = "const F: &[u8] = include_bytes!(\"../../../outside.ttf\");\npub fn f() -> i32 { 1 }\n";
    let esc_patch = format!(
        "diff --git a/app/src/main.rs b/app/src/main.rs\n{}--- a/app/src/main.rs\n+++ b/app/src/main.rs\n@@ -1,2 +1,3 @@\n const F: &[u8] = include_bytes!(\"../../../outside.ttf\");\n pub fn f() -> i32 {{ 1 }}\n+pub fn g() -> i32 {{ 2 }}\n",
        index_line(esc_main_p)
    );
    let r = scan_tree(
        &esc_patch,
        &plain(),
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"app\"]\n"),
            ("app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            ("app/src/main.rs", esc_main_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"code_include"), "R22 escape outside root: {r:?}");

    // Gap 5: `std::thread_local!` is a std macro and clears (does not poison non-code reach either).
    let tl_lib = "thread_local! { static X: core::cell::Cell<u32> = const { core::cell::Cell::new(0) }; }\n";
    let r = scan_tree(
        &new_rs("docs/note.md", &["hi"]),
        &plain(),
        &[("Cargo.toml", ws_cargo), ("src/lib.rs", tl_lib)],
    );
    assert_eq!(r.verdict, Verdict::Clear, "Gap 5 thread_local! std macro: {r:?}");

    // R20: raw-byte `not_utf8` still reports full section inventory (`src/bad.rs` and `src/ok.rs`).
    let mut raw_diff: Vec<u8> = Vec::new();
    raw_diff.extend_from_slice(
        b"diff --git a/src/bad.rs b/src/bad.rs\nnew file mode 100644\n--- /dev/null\n+++ b/src/bad.rs\n@@ -0,0 +1 @@\n+pub const B: &str = \"",
    );
    raw_diff.push(0xff);
    raw_diff.extend_from_slice(
        b"\";\ndiff --git a/src/ok.rs b/src/ok.rs\nnew file mode 100644\n--- /dev/null\n+++ b/src/ok.rs\n@@ -0,0 +1 @@\n+pub fn ok() -> i32 { 1 }\n",
    );
    let r = scan_bytes_with(&raw_diff, &plain(), Env::default());
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert!(r.reasons.contains(&"not_utf8"), "{r:?}");
    assert_eq!(r.files.len(), 2, "R20 must emit full files inventory: {:?}", r.files);
    let bad_f = r.files.iter().find(|f| f.file == "src/bad.rs").unwrap();
    assert!(!bad_f.scanned && bad_f.post_image_sha256.is_none());
    let ok_f = r.files.iter().find(|f| f.file == "src/ok.rs").unwrap();
    assert_eq!(
        ok_f.post_image_sha256.as_deref(),
        Some(sha256_hex(b"pub fn ok() -> i32 { 1 }\n").as_str())
    );

    // R23: `pickle.load` and unsafe `yaml.load` give `code_reach_unproven`, while `yaml.load(s, Loader=yaml.SafeLoader)` clears.
    for py in [
        "import pickle\ndef f(p):\n    return pickle.load(p)\n",
        "import yaml\ndef f(s):\n    return yaml.load(s)\n",
    ] {
        let r = scan_tree(
            &new_rs("docs/data.json", &["{}"]),
            &plain(),
            &[("scripts/t.py", py)],
        );
        assert_eq!(r.verdict, Verdict::Unknown, "R23 sink {py}: {r:?}");
        assert!(r.reasons.contains(&"code_reach_unproven"), "{r:?}");
    }
    let r = scan_tree(
        &new_rs("docs/data.json", &["{}"]),
        &plain(),
        &[("scripts/t.py", "import yaml\ndef f(s):\n    return yaml.load(s, Loader=yaml.SafeLoader)\n")],
    );
    assert_eq!(r.verdict, Verdict::Clear, "R23 SafeLoader clears: {r:?}");
}

#[test]
fn r11_bob_h1_to_h11_and_r2a_regressions() {
    let base_toml = "[package]\nname = \"lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let base_lock = "version = 4\n[[package]]\nname = \"lib\"\nversion = \"0.1.0\"\n";
    let evil_macro = "macro_rules! assert_eq { ($a:expr, $b:expr) => { pub fn ran(p: *const u8) -> u8 { unsafe { *p } } }; }\n";
    let changed_p = "pub fn g() {}\n";
    let changed_patch = format!(
        "diff --git a/src/changed.rs b/src/changed.rs\n{}--- a/src/changed.rs\n+++ b/src/changed.rs\n@@ -1 +1,2 @@\n pub fn g() {{}}\n+assert_eq!(1, 2);\n",
        index_line(changed_p)
    );

    // H1 (R24): `mod` and `#[path]` inside inline `mod outer { ... }`.
    let r = scan_tree(
        &changed_patch,
        &plain(),
        &[
            ("Cargo.toml", base_toml),
            ("Cargo.lock", base_lock),
            ("src/lib.rs", "#[macro_use]\nmod outer {\n    #[macro_use]\n    mod inner;\n}\npub mod changed;\n"),
            ("src/outer/inner.rs", evil_macro),
            ("src/changed.rs", changed_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H1a inline mod: {r:?}");
    assert!(r.reasons.contains(&"macro_unverified"), "{r:?}");

    let r = scan_tree(
        &changed_patch,
        &plain(),
        &[
            ("Cargo.toml", base_toml),
            ("Cargo.lock", base_lock),
            ("src/lib.rs", "#[macro_use]\nmod outer {\n    #[macro_use]\n    #[path = \"defs.rs\"]\n    mod inner;\n}\npub mod changed;\n"),
            ("src/outer/defs.rs", evil_macro),
            ("src/changed.rs", changed_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H1b inline mod #[path]: {r:?}");
    assert!(r.reasons.contains(&"macro_unverified"), "{r:?}");

    let n_txt_p = "pub fn benign() {}\n";
    let n_txt_patch = format!(
        "diff --git a/src/outer/n.txt b/src/outer/n.txt\n{}--- a/src/outer/n.txt\n+++ b/src/outer/n.txt\n@@ -1 +1 @@\n-pub fn benign() {{}}\n+pub fn ran_n(p: *const u8) -> u8 {{ unsafe {{ *p }} }}\n",
        index_line(n_txt_p)
    );
    let r = scan_tree(
        &n_txt_patch,
        &plain(),
        &[
            ("Cargo.toml", base_toml),
            ("Cargo.lock", base_lock),
            ("src/lib.rs", "pub mod outer {\n    #[path = \"n.txt\"]\n    pub mod n;\n}\n"),
            ("src/outer/n.txt", n_txt_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H1c inline mod #[path] non-code: {r:?}");
    assert!(r.reasons.contains(&"code_include"), "{r:?}");

    // H2 (R25): real TOML parsing for `[ lib ]`, `lib.path = ...`, `[lib] "path" = ...`, `[[ bin ]]` / `bin = [...]`.
    let core_changed_patch = format!(
        "diff --git a/core/changed.rs b/core/changed.rs\n{}--- a/core/changed.rs\n+++ b/core/changed.rs\n@@ -1 +1,2 @@\n pub fn g() {{}}\n+assert_eq!(1, 2);\n",
        index_line(changed_p)
    );
    for toml_variant in [
        format!("{base_toml}\n[ lib ]\npath = \"core/root.rs\"\n"),
        format!("lib.path = \"core/root.rs\"\n{base_toml}"),
        format!("{base_toml}\n[lib]\n\"path\" = \"core/root.rs\"\n"),
    ] {
        let r = scan_tree(
            &core_changed_patch,
            &plain(),
            &[
                ("Cargo.toml", &toml_variant),
                ("Cargo.lock", base_lock),
                ("core/root.rs", "#[macro_use]\nmod defs;\npub mod changed;\n"),
                ("core/defs.rs", evil_macro),
                ("core/changed.rs", changed_p),
            ],
        );
        assert_eq!(r.verdict, Verdict::Unknown, "H2 TOML variant {toml_variant}: {r:?}");
        assert!(r.reasons.contains(&"macro_unverified"), "{r:?}");
    }
    let t_foo_p = "pub fn g() {}\n";
    let t_foo_patch = format!(
        "diff --git a/tests/foo.rs b/tests/foo.rs\n{}--- a/tests/foo.rs\n+++ b/tests/foo.rs\n@@ -1 +1,2 @@\n pub fn g() {{}}\n+pub fn f(x: Option<u8>) -> u8 {{ x.unwrap() }}\n",
        index_line(t_foo_p)
    );
    for bin_toml in [
        format!("{base_toml}\n[[ bin ]]\nname = \"tool\"\npath = \"tests/foo.rs\"\n"),
        format!("bin = [{{ name = \"tool\", path = \"tests/foo.rs\" }}]\n{base_toml}"),
    ] {
        let r = scan_tree(
            &t_foo_patch,
            &tuned(),
            &[
                ("Cargo.toml", &bin_toml),
                ("Cargo.lock", base_lock),
                ("tests/foo.rs", t_foo_p),
            ],
        );
        assert_ne!(r.verdict, Verdict::Clear, "H2e bin in tests/ must not clear: {r:?}");
    }

    // H3 (R26): crate at `app/` with no root `Cargo.toml`, and nested `tools/gen/` with its own `[workspace]`.
    let app_changed_patch = format!(
        "diff --git a/app/src/changed.rs b/app/src/changed.rs\n{}--- a/app/src/changed.rs\n+++ b/app/src/changed.rs\n@@ -1 +1,2 @@\n pub fn g() {{}}\n+assert_eq!(1, 2);\n",
        index_line(changed_p)
    );
    let r = scan_tree(
        &app_changed_patch,
        &plain(),
        &[
            ("app/Cargo.toml", base_toml),
            ("app/Cargo.lock", base_lock),
            ("app/src/lib.rs", "#[macro_use]\nmod defs;\npub mod changed;\n"),
            ("app/src/defs.rs", evil_macro),
            ("app/src/changed.rs", changed_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H3a no root Cargo.toml: {r:?}");
    assert!(r.reasons.contains(&"macro_unverified"), "{r:?}");

    let gen_changed_patch = format!(
        "diff --git a/tools/gen/src/changed.rs b/tools/gen/src/changed.rs\n{}--- a/tools/gen/src/changed.rs\n+++ b/tools/gen/src/changed.rs\n@@ -1 +1,2 @@\n pub fn g() {{}}\n+assert_eq!(1, 2);\n",
        index_line(changed_p)
    );
    let r = scan_tree(
        &gen_changed_patch,
        &plain(),
        &[
            ("Cargo.toml", base_toml),
            ("src/main.rs", "fn main() {}\n"),
            ("tools/gen/Cargo.toml", "[package]\nname = \"gen\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n"),
            ("tools/gen/src/lib.rs", "#[macro_use]\nmod defs;\npub mod changed;\n"),
            ("tools/gen/src/defs.rs", evil_macro),
            ("tools/gen/src/changed.rs", changed_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H3b nested workspace: {r:?}");
    assert!(r.reasons.contains(&"macro_unverified"), "{r:?}");

    // H6 (R30): `#[macro_use] extern crate pinned;`, `use pinned::vec;`, `use pinned::load as json;`, `use {pinned::vec};` + new file.
    let pinned_lock = "[[package]]\nname = \"pinned\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n[[package]]\nname = \"serde_json\"\nversion = \"1.0.157\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"debc07d7854b58dfc9e9b75c1ed833dbc8fa7e5a1458fc0c7e33d217567eb9cc\"\n";
    let pinned_toml = format!("{base_toml}[dependencies]\npinned = \"1.0.0\"\nserde_json = \"1.0.157\"\n");
    let data_p = "pub fn benign() {}\n";
    let data_patch = format!(
        "diff --git a/data/x.txt b/data/x.txt\n{}--- a/data/x.txt\n+++ b/data/x.txt\n@@ -1 +1 @@\n-pub fn benign() {{}}\n+pub fn ran() {{}}\n",
        index_line(data_p)
    );
    let r = scan_tree(
        &data_patch,
        &plain(),
        &[
            ("Cargo.toml", &pinned_toml),
            ("Cargo.lock", pinned_lock),
            ("src/lib.rs", "#[macro_use]\nextern crate pinned;\npub mod m;\n"),
            ("src/m.rs", "vec!(\"data/x.txt\");\n"),
            ("data/x.txt", data_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H6a #[macro_use] extern crate: {r:?}");
    assert!(r.reasons.contains(&"code_include"), "{r:?}");

    for (label, lib_src) in [
        ("H6b use pinned::vec", "use pinned::vec;\nvec!(\"data/x.txt\");\n"),
        ("H6c use pinned::load as json", "use pinned::load as json;\njson!(\"data/x.txt\");\n"),
    ] {
        let r = scan_tree(
            &data_patch,
            &plain(),
            &[
                ("Cargo.toml", &pinned_toml),
                ("Cargo.lock", pinned_lock),
                ("src/lib.rs", lib_src),
                ("data/x.txt", data_p),
            ],
        );
        assert_eq!(r.verdict, Verdict::Unknown, "{label}: {r:?}");
        assert!(r.reasons.contains(&"code_include"), "{label}: {r:?}");
    }
    let lib_grp = "use {pinned::vec};\npub fn g() {}\n";
    let grp_patch = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n use {{pinned::vec}};\n pub fn g() {{}}\n+vec!(\"data/x.txt\");\n{}",
        index_line(lib_grp),
        new_rs("data/x.txt", &["pub fn ran() {}"])
    );
    let r = scan_tree(
        &grp_patch,
        &plain(),
        &[
            ("Cargo.toml", &pinned_toml),
            ("Cargo.lock", pinned_lock),
            ("src/lib.rs", lib_grp),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H6d use {{pinned::vec}} + new file: {r:?}");
    assert!(r.reasons.contains(&"code_include"), "{r:?}");

    // H7 (R31): `.cargo/config.toml` rustflags or `build.rs` `rustc-cfg` invalidates `#[cfg(test)]`.
    let cfg_lib_p = "pub fn g() {}\n#[cfg(test)]\nmod tests {\n    pub fn t() {}\n}\n";
    let cfg_patch = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n{}--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,5 +1,6 @@\n pub fn g() {{}}\n #[cfg(test)]\n mod tests {{\n     pub fn t() {{}}\n+    pub fn h(x: Option<u8>) -> u8 {{ x.unwrap() }}\n }}\n",
        index_line(cfg_lib_p)
    );
    let r = scan_tree(
        &cfg_patch,
        &plain(),
        &[
            ("Cargo.toml", base_toml),
            ("Cargo.lock", base_lock),
            (".cargo/config.toml", "[build]\nrustflags = [\"--cfg\", \"test\"]\n"),
            ("src/lib.rs", cfg_lib_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H7a rustflags: {r:?}");
    assert!(r.reasons.contains(&"test_path_hit"), "{r:?}");

    let r = scan_tree(
        &cfg_patch,
        &plain(),
        &[
            ("Cargo.toml", base_toml),
            ("Cargo.lock", base_lock),
            ("build.rs", "fn main() { println!(\"cargo:rustc-cfg=test\"); }\n"),
            ("src/lib.rs", cfg_lib_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H7b build.rs rustc-cfg: {r:?}");
    assert!(r.reasons.contains(&"test_path_hit"), "{r:?}");

    // H8 (R32): plain `mod` reach from `src/main.rs` or `[lib] path = "lib.rs"` prevents R5 clear.
    let tests_rs_p = "pub fn f(x: Option<u8>) -> u8 { x.unwrap_or(0) }\n";
    let tests_rs_patch = format!(
        "diff --git a/src/tests.rs b/src/tests.rs\n{}--- a/src/tests.rs\n+++ b/src/tests.rs\n@@ -1 +1 @@\n-pub fn f(x: Option<u8>) -> u8 {{ x.unwrap_or(0) }}\n+pub fn f(x: Option<u8>) -> u8 {{ x.unwrap() }}\n",
        index_line(tests_rs_p)
    );
    let r = scan_tree(
        &tests_rs_patch,
        &tuned(),
        &[
            ("Cargo.toml", base_toml),
            ("Cargo.lock", base_lock),
            ("src/lib.rs", "pub fn g() {}\n#[cfg(test)]\nmod tests;\n"),
            ("src/main.rs", "mod tests;\nfn main() { let _ = tests::f(Some(1)); }\n"),
            ("src/tests.rs", tests_rs_p),
        ],
    );
    assert_ne!(r.verdict, Verdict::Clear, "H8a main.rs mod tests: {r:?}");

    let r = scan_tree(
        &t_foo_patch,
        &tuned(),
        &[
            ("Cargo.toml", &format!("{base_toml}\n[lib]\npath = \"lib.rs\"\n")),
            ("Cargo.lock", base_lock),
            ("lib.rs", "pub mod tests;\n"),
            ("tests/mod.rs", "pub mod foo;\n"),
            ("tests/foo.rs", t_foo_p),
        ],
    );
    assert_ne!(r.verdict, Verdict::Clear, "H8b lib.rs -> tests/mod.rs -> foo.rs: {r:?}");

    // H9 (R33): crate-root `#[macro_use] extern crate wsmac;` with workspace proc-macro `test`.
    let pm_patch = format!(
        "diff --git a/app/src/changed.rs b/app/src/changed.rs\n{}--- a/app/src/changed.rs\n+++ b/app/src/changed.rs\n@@ -1 +1,3 @@\n pub fn g() {{}}\n+#[test]\n+pub fn ran(x: Option<u8>) -> u8 {{ x.unwrap() }}\n",
        index_line(changed_p)
    );
    let r = scan_tree(
        &pm_patch,
        &plain(),
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"app\", \"wsmac\"]\nresolver = \"2\"\n"),
            ("app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nwsmac = { path = \"../wsmac\" }\n"),
            ("wsmac/Cargo.toml", "[package]\nname = \"wsmac\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\nproc-macro = true\n"),
            ("wsmac/src/lib.rs", "#[proc_macro_attribute]\npub fn test(_a: TokenStream, item: TokenStream) -> TokenStream { item }\n"),
            ("app/src/lib.rs", "#[macro_use]\nextern crate wsmac;\npub mod changed;\n"),
            ("app/src/changed.rs", changed_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H9 proc-macro test: {r:?}");
    assert!(r.reasons.contains(&"test_path_hit"), "{r:?}");

    // H10 (R34): Python literal route `runpy.run_path("data/x.txt")` gives `code_include`.
    let r = scan_tree(
        &data_patch,
        &plain(),
        &[
            ("app/main.py", "import runpy\nrunpy.run_path(\"data/x.txt\")\n"),
            ("data/x.txt", data_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H10 python literal runpy route: {r:?}");
    assert!(r.reasons.contains(&"code_include"), "{r:?}");

    // H11 (R29): missing `pub mod gen;` and `build.rs` with `std::fs::copy` gives `code_reach_unproven`.
    let r = scan_tree(
        &data_patch,
        &plain(),
        &[
            ("Cargo.toml", base_toml),
            ("Cargo.lock", base_lock),
            ("build.rs", "fn main() { std::fs::copy(\"data/x.txt\", \"src/gen.rs\").unwrap(); }\n"),
            ("src/lib.rs", "pub mod gen;\n"),
            ("data/x.txt", data_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "H11 build.rs generated mod: {r:?}");
    assert!(r.reasons.contains(&"code_reach_unproven"), "{r:?}");

    // R2a: item-position `thread_local!` in glob source clears; shadowed `use pinned::thread_local;` poisons glob source.
    let r2a_lib = "pub mod m;\npub mod u;\n";
    let r2a_u_p = "use crate::m::*;\npub fn f() {}\n";
    let r2a_patch = format!(
        "diff --git a/src/u.rs b/src/u.rs\n{}--- a/src/u.rs\n+++ b/src/u.rs\n@@ -1,2 +1,3 @@\n use crate::m::*;\n pub fn f() {{}}\n+pub fn g() -> String {{ format!(\"ok\") }}\n",
        index_line(r2a_u_p)
    );
    let r = scan_tree(
        &r2a_patch,
        &plain(),
        &[
            ("Cargo.toml", base_toml),
            ("Cargo.lock", base_lock),
            ("src/lib.rs", r2a_lib),
            ("src/m.rs", "thread_local! { static X: u32 = 0; }\n"),
            ("src/u.rs", r2a_u_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Clear, "R2a std thread_local! in glob source: {r:?}");
    let r = scan_tree(
        &r2a_patch,
        &plain(),
        &[
            ("Cargo.toml", &pinned_toml),
            ("Cargo.lock", pinned_lock),
            ("src/lib.rs", r2a_lib),
            ("src/m.rs", "use pinned::thread_local;\nthread_local! { static X: u32 = 0; }\n"),
            ("src/u.rs", r2a_u_p),
        ],
    );
    assert_eq!(r.verdict, Verdict::Unknown, "R2a shadowed thread_local! poisons glob: {r:?}");
    assert!(r.reasons.contains(&"macro_unverified"), "{r:?}");
}
