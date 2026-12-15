use super::*;
use std::cell::RefCell;

fn tuned() -> Options {
    Options::new(Ruleset::BugScanTuned)
}

fn plain() -> Options {
    Options::new(Ruleset::BugScan)
}

fn diff(path: &str, added: &[&str]) -> String {
    let mut out = format!(
        "diff --git a/{path} b/{path}\nindex 1111111..2222222 100644\n--- a/{path}\n+++ b/{path}\n@@ -1,1 +1,{} @@\n context\n",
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
    let rust_bug = diff("src/lib.rs", &["    let n = v.parse().ok();"]);
    let rust_ok = diff("src/lib.rs", &["    let total = a + b;"]);
    let py_bug = diff(
        "app/auth.py",
        &["    return user_mac[:8] == expected_mac[:8]"],
    );
    let py_ok = diff("app/util.py", &["    total = a + b"]);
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
        &diff("pkg/m.py", &["    data = pickle.loads(blob)"]),
        &plain(),
        None,
    );
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(rules_of(&r), ["python.unsafe_deserialize"]);
    let r = scan(
        &diff("src/a.rs", &["    let x = y.unwrap();"]),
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
    let flagged = |line: &str| rules_of(&scan(&diff("svc/x.py", &[line]), &tuned(), None));
    assert!(flagged("    subprocess.run(cmd, shell=True)").contains(&"python.security_auth.shell"));
    assert!(flagged("    value = eval(text)").contains(&"python.security_auth.eval_exec"));
    // A method named eval is not the builtin.
    assert!(flagged("    model.eval()").is_empty());
    assert!(flagged("    ast.literal_eval(text)").is_empty());
    assert!(flagged("    cfg = yaml.load(fh)").contains(&"python.security_auth.deserialize"));
    assert!(flagged("    cfg = yaml.load(fh, Loader=yaml.SafeLoader)").is_empty());
    assert!(flagged("    cur.execute(f\"SELECT {col} FROM t\")")
        .contains(&"python.schema_sql_mismatch.formatted_sql"));
    assert!(flagged("    cur.execute(\"SELECT a FROM t WHERE id = ?\", (i,))").is_empty());
    assert!(flagged("    except:").contains(&"python.silent_swallow.bare_except"));
    assert!(flagged("    except ValueError: pass").contains(&"python.silent_swallow.except_pass"));
    assert!(flagged("    return hmac.compare_digest(a_mac, b_mac)").is_empty());
    assert!(flagged("    name = name.rstrip('.py')").contains(&"python.parser_trap.rstrip"));
    // Comments are not code for the code rules.
    assert!(flagged("    # subprocess.run(cmd, shell=True)").is_empty());
}

#[test]
fn removed_validation_is_flagged_by_the_tuned_rules() {
    let patch = "\
diff --git a/svc/m.py b/svc/m.py
--- a/svc/m.py
+++ b/svc/m.py
@@ -10,4 +10,3 @@ def pct(val, cap):
     x = 1
-    if cap <= 0 or val < 0 or val > cap:
-        raise ValueError('contract_violation')
+    # validation removed
     return (val * 100) // cap
";
    let r = scan(patch, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(rules_of(&r), ["python.removed_guard"]);
    assert_eq!(r.findings[0].line, 11);
    // Moving a guard is not removing it.
    let moved = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,3 @@
-    if x { return Err(e); }
+    if x && y { return Err(e); }
     ok
     done
";
    assert_eq!(scan(moved, &tuned(), None).verdict, Verdict::Clear);
}

#[test]
fn rust_test_regions_are_skipped_from_the_hunk_context() {
    let patch = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -40,2 +40,3 @@ fn helper() {
 #[cfg(test)]
 mod tests {
+    let v = x.parse().ok();
";
    // Without --repo, markers read from the diff alone never hide a hit.
    let r = scan(patch, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert_eq!(r.reasons, ["test_region_unverified"]);
    // A clean line in the same region is still clear.
    assert_eq!(
        scan(&patch.replace("x.parse().ok()", "1"), &tuned(), None).verdict,
        Verdict::Clear
    );
    // Not even from line 1: the header's start number is not evidence.
    let from_top = patch.replace("@@ -40,2 +40,3 @@", "@@ -1,2 +1,3 @@");
    assert_eq!(scan(&from_top, &tuned(), None).verdict, Verdict::Unknown);
    // The post-change file confirms the region when the hunk matches it,
    // but an exemption never makes clear (D1): the hit is unknown.
    let file = |_: &str| {
        Some(format!(
            "{}#[cfg(test)]\nmod tests {{\n    let v = x.parse().ok();\n}}\n",
            "\n".repeat(39)
        ))
    };
    let r = scan(patch, &tuned(), Some(&file));
    assert_eq!(
        (r.verdict, r.reasons.clone()),
        (Verdict::Unknown, vec!["test_path_hit"]),
        "{r:?}"
    );
    let in_header = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -40,1 +40,2 @@ mod tests {
 fn t() {
+    let v = x.unwrap();
";
    // M2: the `@@` section text is the diff tool's guess, not code; it never
    // opens a test region.
    assert_eq!(scan(in_header, &plain(), None).verdict, Verdict::Flag);
    assert_eq!(scan(in_header, &tuned(), None).verdict, Verdict::Flag);
    // Tuned skips crate-level test files by path, but a hit there is
    // unknown, never clear.
    assert_eq!(
        scan(&diff("tests/it.rs", &["let a = 1;"]), &tuned(), None).verdict,
        Verdict::Clear
    );
    assert_eq!(
        scan(&diff("tests/it.rs", &["x.unwrap();"]), &tuned(), None).verdict,
        Verdict::Unknown
    );
    assert_eq!(
        scan(&diff("tests/test_m.py", &["except:"]), &tuned(), None).verdict,
        Verdict::Unknown
    );
}

#[test]
fn context_marks_test_regions_and_is_asked_only_for_named_safe_rust_files() {
    let asked = RefCell::new(Vec::new());
    let read = |p: &str| -> Option<String> {
        asked.borrow_mut().push(p.to_string());
        Some("fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() {\ncontext\n    x.parse().ok();\n    }\n}\n".to_string())
    };
    let mut patch = diff("src/a.rs", &["    x.parse().ok();"]);
    patch = patch.replace("@@ -1,1 +1,2 @@", "@@ -1,1 +5,2 @@");
    patch.push_str(&diff("docs/x.md", &["text"]));
    patch.push_str(&diff("app/m.py", &["x = 1"]));
    patch.push_str(&diff("../outside.rs", &["y.parse().ok();"]));
    patch.push_str(&diff("/etc/abs.rs", &["y.parse().ok();"]));
    let r = scan(&patch, &tuned(), Some(&read));
    assert_eq!(asked.borrow().as_slice(), ["src/a.rs"]);
    // Line 6 of src/a.rs is after the file's test marker, so it is not flagged;
    // the unsafe paths are still scanned as data, under safe labels.
    let files: Vec<&str> = r.findings.iter().map(|f| f.file.as_str()).collect();
    assert_eq!(files, ["unsafe-path-4", "unsafe-path-5"], "{r:?}");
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
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,3 +1,3 @@\n-x\n+y\n"
                .to_string(),
            "truncated_hunk",
        ),
        (
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@ x\n"
                .replace("@@ -1 +1 @@ x", "@@ -x +1 @@"),
            "malformed_hunk_header",
        ),
        ("@@ -1 +1 @@\n-a\n+b\n".to_string(), "hunk_without_file"),
        (
            "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n@@ -1,2 +1,2 @@\n-a\n?b\n"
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
    // Docs-only changes have no code to judge, and that is a real clear.
    assert_eq!(
        scan(&diff("README.md", &["words"]), &tuned(), None).verdict,
        Verdict::Clear
    );
    // A flag elsewhere is still a flag when another file is unsupported.
    let mut mixed = diff("web/app.js", &["x()"]);
    mixed.push_str(&diff("src/a.rs", &["a.unwrap();"]));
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
    let quoted = "diff --git \"a/sp ace.rs\" \"b/sp ace.rs\"\n--- \"a/sp ace.rs\"\n+++ \"b/sp ace.rs\"\n@@ -0,0 +1 @@\n+x.unwrap();\n";
    let r = scan(quoted, &plain(), None);
    assert_eq!(r.findings[0].file, "sp ace.rs");
    let escaped = "diff --git \"a/\\056\\056/x.rs\" \"b/\\056\\056/x.rs\"\n--- \"a/\\056\\056/x.rs\"\n+++ \"b/\\056\\056/x.rs\"\n@@ -0,0 +1 @@\n+x.unwrap();\n";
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
    // A /dev/null rename target is a deletion, not a path to read.
    let deleted = "diff --git a/src/a.rs b/src/a.rs\ndeleted file mode 100644\n--- a/src/a.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n";
    let r = scan(deleted, &tuned(), Some(&read));
    assert_eq!(r.verdict, Verdict::Clear);
    assert_eq!(r.files[0].status, "deleted");
    assert_eq!(*asked.borrow(), 0);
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
    let many_hits = vec!["a.unwrap();"; MAX_FINDINGS + 10];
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
    let base = "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n";
    // Extra added line past the hunk's count.
    let past = format!("{base}@@ -1 +1 @@\n-a\n+b\n+os.system(cmd)\n");
    assert_unknown(&past, "added_line_outside_hunk");
    // Code smuggled in a "\ No newline" marker.
    let marker =
        format!("{base}@@ -1 +1 @@\n-a\n+b\n\\ No newline at end of file; os.system(cmd)\n");
    assert_unknown(&marker, "bad_marker");
    let marker_mid = format!("{base}@@ -1,2 +1,2 @@\n-a\n\\ No newline+os.system(cmd)\n+b\n c\n");
    assert_unknown(&marker_mid, "bad_marker");
    // A real marker is fine.
    let real = format!(
        "{base}@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n"
    );
    assert_eq!(scan(&real, &tuned(), None).verdict, Verdict::Clear);
    // A carriage return splitting one diff line into two for some readers.
    let crlf_split = format!("{base}@@ -1 +1 @@\n-a\n+b = 1\r+os.system(cmd)\n");
    assert_unknown(&crlf_split, "bare_carriage_return");
    // An ordinary CRLF diff is still read.
    let crlf = format!("{base}@@ -1 +1 @@\n-a\n+os.system(cmd)\n").replace('\n', "\r\n");
    assert_eq!(scan(&crlf, &tuned(), None).verdict, Verdict::Flag);
    // A binary patch for a code file cannot be scanned.
    let bin = "diff --git a/a.py b/a.py\nindex 1..2 100644\nGIT binary patch\nliteral 5\nMcmZ?b\n\nliteral 0\nHcmV?d00001\n\n";
    assert_unknown(bin, "binary_patch_on_code_file");
    let bin2 = "diff --git a/a.rs b/a.rs\nBinary files a/a.rs and b/a.rs differ\n";
    assert_unknown(bin2, "binary_patch_on_code_file");
    // A binary image is not code.
    let img = "diff --git a/logo.png b/logo.png\nBinary files a/logo.png and b/logo.png differ\n";
    assert_eq!(scan(img, &tuned(), None).verdict, Verdict::Clear);
    // A `+++` line with no `---` before it is not a header.
    let orphan = format!("{base}@@ -1 +1 @@\n-a\n+b\n+++ os.system(cmd)\n");
    assert_unknown(&orphan, "added_line_outside_hunk");
    // Hidden characters, bidi controls and mixed scripts are flagged.
    for line in [
        "if user_input == 'exiτ':",
        "x = 1  # \u{202E}evil",
        "#@ｅｇｏ ok",
        "a = 1\u{200B}",
    ] {
        let r = scan(&diff("m.py", &[line]), &tuned(), None);
        assert_eq!(r.verdict, Verdict::Flag, "{line:?}: {r:?}");
    }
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
--- a/one.py\t2026-01-01 00:00:00
+++ b/one.py\t2026-01-01 00:00:00
@@ -1 +1,2 @@
 a
+eval(x)
--- a/two.rs
+++ b/two.rs
@@ -3,0 +4 @@
+let y = z.unwrap();
";
    let r = scan(patch, &plain(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    let found: Vec<(&str, u64)> = r
        .findings
        .iter()
        .map(|f| (f.file.as_str(), f.line))
        .collect();
    assert_eq!(found, [("one.py", 2), ("two.rs", 4)]);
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
    let gitmm = "diff --git a/m.py b/m.py\n--- a/m.py\n+++ b/m.md\n@@ -1 +1,2 @@\n x = 1\n+os.system(cmd)\n";
    let mismatch = "--- a/m.py\n+++ b/m.md\n@@ -1 +1,2 @@\n x = 1\n+os.system(cmd)\n";
    let git_vs_headers = "diff --git a/m.md b/m.md\n--- a/m.py\n+++ b/m.py\n@@ -1 +1,2 @@\n x = 1\n+os.system(cmd)\n";
    for patch in [gitmm, mismatch, git_vs_headers] {
        assert_unknown(patch, "inconsistent_paths");
    }
    let dupplus = "--- a/m.py\n+++ b/m.py\n+++ b/m.md\n@@ -1 +1,2 @@\n x = 1\n+os.system(cmd)\n";
    assert_unknown(dupplus, "duplicate_header");
    let after_hunks =
        "diff --git a/m.py b/m.py\n--- a/m.py\n+++ b/m.py\n@@ -1 +1 @@\n-a\n+b\nrename to m.md\n";
    assert_unknown(after_hunks, "extended_header_after_hunks");
    let between = "diff --git a/m.py b/m.py\n--- a/m.py\n+++ b/m.py\nhello\n@@ -1 +1 @@\n-a\n+b\n";
    assert_unknown(between, "header_out_of_order");
    let stray = "diff --git a/m.py b/m.py\n--- a/m.py\n+++ b/m.py\n@@ -1 +1 @@\n-a\n+b\nhello\n";
    assert_unknown(stray, "unexpected_line");
    let twice = "diff --git a/m.py b/m.py\nindex 1..2 100644\nindex 1..2 100644\n--- a/m.py\n+++ b/m.py\n@@ -1 +1 @@\n-a\n+b\n";
    assert_unknown(twice, "duplicate_header");
    let half_rename = "diff --git a/m.md b/m.py\nrename to m.py\n";
    assert_unknown(half_rename, "inconsistent_paths");
    // An explicit rename pair may change the name; /dev/null may stand on either side.
    let renamed = "diff --git a/old.py b/new.py\nsimilarity index 90%\nrename from old.py\nrename to new.py\n--- a/old.py\n+++ b/new.py\n@@ -1 +1 @@\n-a = 1\n+a = 2\n";
    assert_eq!(verdict(renamed, &tuned()).verdict, Verdict::Clear);
    let created = "diff --git a/n.py b/n.py\nnew file mode 100644\n--- /dev/null\n+++ b/n.py\n@@ -0,0 +1 @@\n+a = 1\n";
    assert_eq!(verdict(created, &tuned()).verdict, Verdict::Clear);
    // Names with spaces, a `-- ` trailer, and a second section still parse.
    let spaced = "diff --git a/s p.py b/s p.py\n--- a/s p.py\n+++ b/s p.py\n@@ -1 +1 @@\n-a\n+b\n-- \n2.43.0\n\ndiff --git a/t.py b/t.py\n--- a/t.py\n+++ b/t.py\n@@ -1 +1 @@\n-a\n+eval(x)\n";
    let r = verdict(spaced, &plain());
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(r.findings[0].file, "t.py");
}

/// H3: code that enters without added lines cannot be judged clear.
#[test]
fn h3_code_without_added_lines_is_unknown() {
    let copy = "diff --git a/data.txt b/evil.py\nsimilarity index 100%\ncopy from data.txt\ncopy to evil.py\n";
    let rename = "diff --git a/data.txt b/evil.py\nsimilarity index 100%\nrename from data.txt\nrename to evil.py\n";
    let symlink = "diff --git a/evil.py b/evil.py\nnew file mode 120000\n--- /dev/null\n+++ b/evil.py\n@@ -0,0 +1 @@\n+data.txt\n\\ No newline at end of file\n";
    let changed_link = "diff --git a/evil.rs b/evil.rs\nindex 1111111..2222222 120000\n--- a/evil.rs\n+++ b/evil.rs\n@@ -1 +1 @@\n-a.txt\n\\ No newline at end of file\n+b.txt\n\\ No newline at end of file\n";
    let partial =
        "diff --git a/a.py b/b.py\nsimilarity index 80%\nrename from a.py\nrename to b.py\n";
    let cross =
        "diff --git a/a.js b/a.py\nsimilarity index 100%\nrename from a.js\nrename to a.py\n";
    let from_tests = "diff --git a/tests/test_h.py b/app/h.py\nsimilarity index 100%\nrename from tests/test_h.py\nrename to app/h.py\n";
    for (patch, reason) in [
        (copy, "code_from_rename_or_copy"),
        (rename, "code_from_rename_or_copy"),
        (partial, "code_from_rename_or_copy"),
        (cross, "code_from_rename_or_copy"),
        (symlink, "code_symlink"),
        (changed_link, "code_symlink"),
    ] {
        assert_unknown(patch, reason);
    }
    let r = verdict(from_tests, &tuned());
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    // A same-language move at 100% brings in nothing new.
    for same in [
        "diff --git a/a.py b/b.py\nsimilarity index 100%\nrename from a.py\nrename to b.py\n",
        "diff --git a/src/a.rs b/src/b.rs\nsimilarity index 100%\nrename from src/a.rs\nrename to src/b.rs\n",
        "diff --git a/docs/a.md b/docs/b.md\nsimilarity index 100%\ncopy from docs/a.md\ncopy to docs/b.md\n",
        "diff --git a/README b/README\nnew file mode 120000\n--- /dev/null\n+++ b/README\n@@ -0,0 +1 @@\n+docs/README.md\n\\ No newline at end of file\n",
    ] {
        let r = verdict(same, &tuned());
        assert_eq!(r.verdict, Verdict::Clear, "{same}: {r:?}");
    }
}

/// M2 and L3: only a real marker line opens a test region.
#[test]
fn m2_test_markers_must_be_code_at_the_start_of_a_line() {
    let hdr = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,2 @@ mod tests {\n x\n+let n = s.parse::<u32>().unwrap();\n";
    let cmt = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,3 @@\n x\n+// mod tests {\n+let n = s.parse::<u32>().unwrap();\n";
    let block = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,4 @@\n x\n+/*\n+mod tests {\n+*/ let n = s.parse::<u32>().unwrap();\n";
    let string = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,4 @@\n x\n+let s = \"\n+mod tests {\n+\"; let n = s.parse::<u32>().unwrap();\n";
    let inline = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,3 @@\n x\n+let a = 1; // #[cfg(test)] mod tests {\n+let n = s.parse::<u32>().unwrap();\n";
    for patch in [hdr, cmt, block, string, inline] {
        for opts in [plain(), tuned()] {
            let r = verdict(patch, &opts);
            assert_eq!(r.verdict, Verdict::Flag, "{patch}: {r:?}");
        }
    }
    // A region ends with its item, and does not carry into the next hunk.
    let closed = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,6 @@\n x\n+#[cfg(test)]\n+mod tests {\n+    fn t() { a.unwrap(); }\n+}\n+fn real() { b.unwrap(); }\n";
    let r = verdict(closed, &tuned());
    assert_eq!(
        r.findings.iter().map(|f| f.line).collect::<Vec<_>>(),
        [6],
        "{r:?}"
    );
    let one_line_item = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,4 @@\n x\n+#[cfg(test)]\n+use helper::*;\n+fn real() { b.unwrap(); }\n";
    assert_eq!(verdict(one_line_item, &tuned()).verdict, Verdict::Flag);
    // `mod tests {` alone is production code: only `#[cfg(test)]` marks tests.
    let next_hunk = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,2 @@\n mod tests {\n+    a.unwrap();\n@@ -9 +10,2 @@\n x\n+b.unwrap();\n";
    let r = verdict(next_hunk, &plain());
    assert_eq!(
        r.findings.iter().map(|f| f.line).collect::<Vec<_>>(),
        [2, 11],
        "{r:?}"
    );
    // The checkout's own markers follow the same rule.
    let read =
        |_: &str| Some("x\n// mod tests {\nlet n = s.parse::<u32>().unwrap();\n".to_string());
    let ctx = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,3 @@\n x\n // mod tests {\n+let n = s.parse::<u32>().unwrap();\n";
    assert_eq!(scan(ctx, &plain(), Some(&read)).verdict, Verdict::Flag);
}

/// M3: a doc-comment marker later in a code line does not hide the line.
#[test]
fn m3_only_whole_line_doc_comments_are_skipped() {
    let r = verdict(
        &diff(
            "src/a.rs",
            &["    let n = s.parse::<u32>().unwrap(); unsafe { f() } /// note"],
        ),
        &tuned(),
    );
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert!(rules_of(&r).contains(&"rust.unsafe_panic.unsafe_block"));
    assert_eq!(
        verdict(
            &diff("src/a.rs", &["    /// x.unwrap() in an example"]),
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
            "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n{header}\n+x = 1\n+os.system(cmd)\n"
        );
        assert_unknown(&patch, "malformed_hunk_header");
    }
    let near = "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n@@ -0,0 +1000000000,2 @@\n+x = 1\n+os.system(cmd)\n";
    let r = verdict(near, &tuned());
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(r.findings[0].line, 1_000_000_001);
    let panicking = || -> bool { panic!("injected") };
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = scan_guarded(
        &diff("a.py", &["x = 1"]),
        &tuned(),
        Env {
            context: None,
            expired: Some(&panicking),
        },
    );
    std::panic::set_hook(prev);
    assert_eq!(r.verdict, Verdict::Unknown);
    assert_eq!(r.reasons, ["internal_error"]);
}

/// M5: each named file is read once, context has a total budget, and the
/// caller's deadline ends the scan as unknown.
#[test]
fn m5_context_is_memoized_budgeted_and_deadlined() {
    let reads = RefCell::new(0usize);
    let big = "x\n".repeat(1024 * 1024);
    let read = |_: &str| {
        *reads.borrow_mut() += 1;
        Some(big.clone())
    };
    let mut patch = String::new();
    for _ in 0..50 {
        patch.push_str(&diff("src/big.rs", &["let y = 1;"]));
    }
    let r = scan(&patch, &tuned(), Some(&read));
    assert_eq!(*reads.borrow(), 1);
    assert_eq!(r.verdict, Verdict::Clear, "{r:?}");
    // Distinct files share one budget.
    let mut many = String::new();
    for i in 0..20 {
        many.push_str(&diff(&format!("src/f{i}.rs"), &["let y = 1;"]));
    }
    let r = scan(&many, &tuned(), Some(&read));
    assert_eq!(r.verdict, Verdict::Unknown);
    assert_eq!(r.reasons, ["context_budget"]);
    let late = || true;
    let r = scan_with(
        &diff("a.py", &["x = 1"]),
        &tuned(),
        Env {
            context: None,
            expired: Some(&late),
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
    let r = verdict(&diff(&long, &["x.unwrap();"]), &plain());
    assert_eq!(r.findings[0].file, "unsafe-path-1");
    assert!(r.reasons.contains(&"long_path_as_data"));
}

/// L5: a carriage return in any hunk line, not only an added one, is unknown.
#[test]
fn l5_carriage_returns_in_context_lines_are_unknown() {
    let patch =
        "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n@@ -1 +1 @@\n x = 1 \r+os.system(cmd)\n";
    assert_unknown(patch, "bare_carriage_return");
    let removed =
        "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n@@ -1 +1 @@\n-x\r+os.system(cmd)\n+y\n";
    assert_unknown(removed, "bare_carriage_return");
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
    let head = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n";
    let m = "\\ No newline at end of file";
    let nlsplit = format!("{head}@@ -1,1 +1,3 @@\n fn a() {{}}\n+pub fn f(p: *const u8) -> u8 {{ uns\n{m}\n+afe {{ *p }} }}\n");
    let nlsplit2 = format!("{head}@@ -1,1 +1,3 @@\n+pub fn f(p: *const u8) -> u8 {{ uns\n{m}\n fn a() {{}}\n+afe {{ *p }} }}\n");
    let nlsplit3 = format!("{head}@@ -1,1 +1,2 @@\n+pub unsafe \n{m}\n fn a() {{}}\n");
    let py = format!("diff --git a/app/run.py b/app/run.py\n--- a/app/run.py\n+++ b/app/run.py\n@@ -1,1 +1,3 @@\n import os\n+os.sys\n{m}\n+tem(cmd)\n");
    let twice = format!("{head}@@ -1 +1 @@\n-a\n+b\n{m}\n{m}\n");
    let then_hunk = format!("{head}@@ -1 +1 @@\n-a\n+b\n{m}\n@@ -5 +5 @@\n-c\n+d\n");
    let first = format!("{head}@@ -1 +1 @@\n{m}\n-a\n+b\n");
    for patch in [
        &nlsplit, &nlsplit2, &nlsplit3, &py, &twice, &then_hunk, &first,
    ] {
        assert_unknown(patch, "bad_marker");
    }
    // Real markers: after the last old line, after the last new line, and
    // after a last context line.
    for ok in [
        format!("{head}@@ -1 +1 @@\n-a\n{m}\n+b\n{m}\n"),
        format!("{head}@@ -1,2 +1,2 @@\n-a\n+b\n c\n{m}\n"),
        format!("{head}@@ -1 +1,2 @@\n a\n+b\n{m}\n"),
    ] {
        assert_eq!(scan(&ok, &tuned(), None).verdict, Verdict::Clear, "{ok}");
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
    let sym_mod2 = format!("diff --git a/src/lib.rs b/src/lib.rs\nindex 1111111..2222222 120000\nold mode 100644\nnew mode 100644\n{mod_body}");
    let shapes = [
        sym_new,
        sym_mod2,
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
    let two_spaces =
        format!("diff --git a/src/lib.rs b/src/lib.rs\nindex 1111111..2222222  120000\n{mod_body}");
    assert_unknown(&two_spaces, "malformed_header");
    // A consistent symlink section is still scanned: its "content" is a
    // target path, so a code line in it flags.
    let sym =
        format!("diff --git a/src/lib.rs b/src/lib.rs\nindex 1111111..2222222 120000\n{mod_body}");
    let r = scan(&sym, &plain(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    // A gitlink carries commit ids only.
    let gitlink = "diff --git a/vendor/x b/vendor/x\nindex 1111111..2222222 160000\n--- a/vendor/x\n+++ b/vendor/x\n@@ -1 +1 @@\n-Subproject commit 1111111111111111111111111111111111111111\n+Subproject commit 2222222222222222222222222222222222222222\n";
    assert_eq!(scan(gitlink, &tuned(), None).verdict, Verdict::Clear);
    let smuggled = gitlink.replace(
        "+Subproject commit 2222222222222222222222222222222222222222",
        "+os.system(cmd)",
    );
    assert_unknown(&smuggled, "header_conflict");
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
    // signature, then a second mail in the same mbox.
    let one = "From 1111111111111111111111111111111111111111 Mon Sep 17 00:00:00 2001\nFrom: A <a@example.invalid>\nSubject: [PATCH] x\n\nWhy this change.\n---\n a.py | 2 +-\n 1 file changed, 1 insertion(+), 1 deletion(-)\n\ndiff --git a/a.py b/a.py\nindex 1111111..2222222 100644\n--- a/a.py\n+++ b/a.py\n@@ -1 +1 @@\n-a = 1\n+a = 2\n-- \n2.43.0\n\n";
    let series = format!("{one}{one}");
    let r = scan(&series, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Clear, "{r:?}");
    assert_eq!(r.files_total, 2);
}

/// A hunk that starts inside a multi-line string reads string as code and
/// code as string. Rules match the raw added text, so a string cannot hide
/// a hit; a test region read from such a hunk cannot either.
#[test]
fn r2_hunks_starting_inside_strings_cannot_hide_code() {
    let pydoc = "diff --git a/app/run.py b/app/run.py\n--- a/app/run.py\n+++ b/app/run.py\n@@ -3,2 +3,3 @@ def f(cmd):\n     more\n+    \"\"\"; os.system(cmd); \"\"\"\n     \"\"\"\n";
    assert_eq!(scan(pydoc, &tuned(), None).verdict, Verdict::Flag);
    let rsraw = format!("diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,2 +2,3 @@ pub const HELP: &str = r#\"\n usage: tool\n+\"#; {U} pub const MORE: &str = r#\"\n more text\n");
    assert_eq!(scan(&rsraw, &plain(), None).verdict, Verdict::Flag);
    // The hunk opens inside `let s = "` from line 1: `mod tests {` is string
    // text, the closing quote is in the added line, and code follows it.
    let in_string = format!("diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,1 +2,2 @@\n mod tests {{\n+\"; {U} let t = \"\n");
    for opts in [plain(), tuned()] {
        let r = scan(&in_string, &opts, None);
        assert_ne!(r.verdict, Verdict::Clear, "{r:?}");
    }
    // The post-change file resolves it: line 2 is inside a string, not a
    // test module, so the added line is code and flags.
    let file = |_: &str| {
        Some(format!(
            "let s = \"\nmod tests {{\n\"; {U} let t = \"\n\";\n"
        ))
    };
    assert_eq!(
        scan(&in_string, &plain(), Some(&file)).verdict,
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
    // A real test module, settled by context, covers its own lines only, and
    // its hits are unknown, never hidden (D1).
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
    assert_eq!(r.reasons, ["test_path_hit"], "{r:?}");
    let only_tests = &real[..5];
    let text = format!("{}\n", only_tests.join("\n"));
    let read = |_: &str| Some(text.clone());
    let r = scan(&new_rs("src/lib.rs", only_tests), &plain(), Some(&read));
    assert_eq!(
        (r.verdict, r.reasons.clone()),
        (Verdict::Unknown, vec!["test_path_hit"]),
        "{r:?}"
    );
    // Without context the same hunk hides nothing: its hits are unknown.
    let r = scan(&new_rs("src/lib.rs", &real), &plain(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert!(r.reasons.contains(&"test_region_unverified"), "{r:?}");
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
        let text = format!("{}\n", lines.join("\n"));
        let read = |_: &str| Some(text.clone());
        for opts in [plain(), tuned()] {
            let r = scan(&patch, &opts, Some(&read));
            assert_eq!(r.verdict, Verdict::Flag, "{prefix}: {r:?}");
        }
    }
}

/// R2-H3 and R2-M1: the header's start numbers are never evidence, and a
/// context file is used only where the hunk matches it.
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
    // A false new-start: the post-change file puts line 5 in tests, but the
    // hunk's lines are not there, so the context is not used.
    let lie = format!("{head}@@ -1,2 +4,3 @@\n pub fn a() {{}}\n+{U}\n pub fn b() {{}}\n");
    let post = format!("pub fn a() {{}}\n{U}\npub fn b() {{}}\n#[cfg(test)]\nmod tests {{\n    #[test] fn t() {{}}\n}}\n");
    let read = |_: &str| Some(post.clone());
    for opts in [plain(), tuned()] {
        assert_eq!(scan(&lie, &opts, Some(&read)).verdict, Verdict::Flag);
    }
    // A pre-change tree as context does not match the hunk either.
    let pre_diff = format!("{head}@@ -1,2 +1,3 @@\n pub fn a() {{}}\n+{U}\n #[cfg(test)]\n");
    let pre = "pub fn a() {}\n#[cfg(test)]\nmod tests {\n    #[test] fn t() {}\n}\n".to_string();
    let read = |_: &str| Some(pre.clone());
    for opts in [plain(), tuned()] {
        assert_eq!(scan(&pre_diff, &opts, Some(&read)).verdict, Verdict::Flag);
    }
    // A matching hunk inside a real test module: the context confirms the
    // region, and the hit is unknown, never clear (D1).
    let inside = format!("{head}@@ -3,2 +3,3 @@\n mod tests {{\n+    fn u() {{ x.unwrap(); }}\n     #[test] fn t() {{}}\n");
    let file = "pub fn a() {}\n#[cfg(test)]\nmod tests {\n    fn u() { x.unwrap(); }\n    #[test] fn t() {}\n}\n".to_string();
    let read = |_: &str| Some(file.clone());
    let r = scan(&inside, &plain(), Some(&read));
    assert_eq!(
        (r.verdict, r.reasons.clone()),
        (Verdict::Unknown, vec!["test_path_hit"]),
        "{r:?}"
    );
    // A mismatched context that would put a hunk-marked hit in tests:
    // neither source is trusted, so the hit is unverified.
    let marked = format!(
        "{head}@@ -1,2 +1,3 @@\n #[cfg(test)]\n mod tests {{\n+    fn t() {{ x.unwrap(); }}\n"
    );
    let other = "#[cfg(test)]\nmod tests {\n    fn other() {}\n}\n".to_string();
    let read = |_: &str| Some(other.clone());
    let r = scan(&marked, &plain(), Some(&read));
    assert_eq!(
        (r.verdict, r.reasons.clone()),
        (Verdict::Unknown, vec!["test_region_unverified"]),
        "{r:?}"
    );
    // A context file the lexer cannot settle (a region still open at its
    // end) is not used: the hit is judged as code.
    let open_hunk =
        format!("{head}@@ -2,1 +2,2 @@\n mod tests {{\n+    fn t() {{ x.unwrap(); }}\n");
    let unsettled = "#[cfg(test)]\nmod tests {\n    fn t() { x.unwrap(); }\n".to_string();
    let read = |_: &str| Some(unsettled.clone());
    let r = scan(&open_hunk, &plain(), Some(&read));
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    // Without context the hunk shows only `mod tests {`, which is not a
    // marker, so the line is production code.
    let r = scan(&inside, &plain(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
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
    // An ordinary message and diffstat are fine.
    let ok = format!(
        "Subject: docs\n\nWhy.\n---\n README.md | 1 +\n 1 file changed, 1 insertion(+)\n\n{tail}"
    );
    assert_eq!(scan(&ok, &tuned(), None).verdict, Verdict::Clear);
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
    // a file read from line 1, and `include!` anywhere (it resolves beside
    // the including file).
    let mut ok = new_rs("src/lib.rs", &["#[path = \"b.rs\"] mod b;"]);
    ok.push_str(&new_rs("src/b.rs", &["pub fn b() {}"]));
    assert_eq!(scan(&ok, &tuned(), None).verdict, Verdict::Clear);
    let mut ok = diff("src/lib.rs", &["include!(\"b.rs\");"]);
    ok.push_str(&new_rs("src/b.rs", &["pub fn b() {}"]));
    assert_eq!(scan(&ok, &tuned(), None).verdict, Verdict::Clear);
    // In an existing file the hunk may sit inside an inline module, where
    // rustc resolves `#[path]` elsewhere: unknown.
    let mut amb = diff("src/lib.rs", &["#[path = \"b.rs\"] mod b;"]);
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
    let ctx = "diff --git a/app/run.py b/app/run.py\n--- a/app/run.py\n+++ b/app/run.py\n@@ -1,1 +1,2 @@\n # coding: utf-16\n+x = 1\n";
    assert_unknown(ctx, "python_source_encoding");
    let later = new_rs("app/run.py", &["# coding is fun; coding: utf-7", "x = 1"]);
    assert_unknown(&later, "python_source_encoding");
    for ok in [
        "# -*- coding: utf-8 -*-",
        "# coding=latin-1",
        "# coding: ascii",
        "# coding: iso-8859-1",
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
    let guard = "diff --git a/tests/it.rs b/tests/it.rs\n--- a/tests/it.rs\n+++ b/tests/it.rs\n@@ -1,2 +1,1 @@\n-    assert!(n < 4);\n fn t() {}\n";
    let r = scan(guard, &tuned(), None);
    assert_eq!(
        (r.verdict, r.reasons.clone()),
        (Verdict::Unknown, vec!["test_path_hit"]),
        "{r:?}"
    );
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
    let tail = "\n---\n a.rs | 1 +\n\ndiff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1,2 @@\n fn a() {}\n+fn b() {}\n";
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

/// R3-H1 (D7): only a new file's line numbers are proven, so an unsafe
/// coding cookie anywhere in an existing file's hunk is unknown.
#[test]
fn r3_h1_cookies_at_unproven_positions_are_unknown() {
    let head = "diff --git a/app/run.py b/app/run.py\n--- a/app/run.py\n+++ b/app/run.py\n";
    let split = format!("{head}@@ -1,1 +3,2 @@\n-x = 1\n+# -*- coding: utf-7 -*-\n+#+AAo-import os;os.sys+AHQ-em(\"echo UTF7-RAN\")\n");
    let blank = format!("{head}@@ -1,1 +9,3 @@\n-x = 1\n+\n+# -*- coding: utf-7 -*-\n+#+AAo-import os;os.sys+AHQ-em(\"echo UTF7-RAN\")\n");
    let context = format!("{head}@@ -5,2 +5,3 @@\n # coding: utf-7\n x = 1\n+y = 2\n");
    for patch in [&split, &blank, &context] {
        assert_unknown(patch, "python_source_encoding");
    }
    // A safe cookie anywhere is fine; a new file's line 3 is not a cookie.
    assert_eq!(
        scan(
            &format!("{head}@@ -5,1 +5,2 @@\n x = 1\n+# coding: utf-8\n"),
            &tuned(),
            None
        )
        .verdict,
        Verdict::Clear
    );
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
        assert_unknown(&patch, "code_include");
    }
    // An include already in the file, seen as a context line of a hunk.
    let ctx = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -4,1 +4,2 @@\n include!(\"notes.txt\");\n+pub fn g() {}\n";
    assert_unknown(ctx, "code_include");
    // Prose, and `let path = …` statements, are not includes.
    for line in [
        "// we include the header here",
        "let path = \"x.txt\";",
        "self.path = p;",
        "if path == q {}",
    ] {
        assert_eq!(
            scan(&diff("src/lib.rs", &[line]), &tuned(), None).verdict,
            Verdict::Clear,
            "{line}"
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
        scan(&new_rs("docs/config.toml", &["x = 1"]), &tuned(), None).verdict,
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
    let dual = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,2 +2,3 @@\n usage: tool\n+\"; pub fn f(p: *const u8) -> u8 { unsafe/*\"*/{ *p } } pub const MORE: &str = \"\n more text\n";
    both_flag(dual);
    for line in [
        "unsafe impl Send for S {}",
        "let unsafe_count = 1;",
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

/// R2-H3, its own kill: without context, a `#[cfg(test)]` region that only
/// the hunk shows never hides a hit, even when the header claims line 1.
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
                (Verdict::Unknown, vec!["test_region_unverified"]),
                "{hdr}: {r:?}"
            );
        }
    }
}
