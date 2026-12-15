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
    // The hunk starts at line 40, so it may open inside a string or comment:
    // its markers alone cannot hide a hit.
    let r = scan(patch, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Unknown, "{r:?}");
    assert_eq!(r.reasons, ["test_region_unverified"]);
    // A clean line in the same region is still clear.
    assert_eq!(
        scan(&patch.replace("x.parse().ok()", "1"), &tuned(), None).verdict,
        Verdict::Clear
    );
    // From line 1 the lexer's start is known, and the region holds.
    let from_top = patch.replace("@@ -40,2 +40,3 @@", "@@ -1,2 +1,3 @@");
    assert_eq!(scan(&from_top, &tuned(), None).verdict, Verdict::Clear);
    // The post-change file settles it.
    let file = |_: &str| {
        Some(format!(
            "{}#[cfg(test)]\nmod tests {{\n    let v = x.parse().ok();\n}}\n",
            "\n".repeat(39)
        ))
    };
    assert_eq!(scan(patch, &tuned(), Some(&file)).verdict, Verdict::Clear);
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
    // Tuned skips whole test files, by path.
    assert_eq!(
        scan(&diff("tests/it.rs", &["x.unwrap();"]), &tuned(), None).verdict,
        Verdict::Clear
    );
    assert_eq!(
        scan(&diff("pkg/test_m.py", &["except:"]), &tuned(), None).verdict,
        Verdict::Clear
    );
}

#[test]
fn context_marks_test_regions_and_is_asked_only_for_named_safe_rust_files() {
    let asked = RefCell::new(Vec::new());
    let read = |p: &str| -> Option<String> {
        asked.borrow_mut().push(p.to_string());
        Some("fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() {\n    context\n    x.parse().ok();\n    }\n}\n".to_string())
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
    let from_tests = "diff --git a/tests/h.py b/app/h.py\nsimilarity index 100%\nrename from tests/h.py\nrename to app/h.py\n";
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
    let next_hunk = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,2 @@\n mod tests {\n+    a.unwrap();\n@@ -9 +10,2 @@\n x\n+b.unwrap();\n";
    let r = verdict(next_hunk, &plain());
    assert_eq!(
        r.findings.iter().map(|f| f.line).collect::<Vec<_>>(),
        [11],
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
        Verdict::Clear,
        "under tests/ it is a test path: {r:?}"
    );
    let r = verdict(&diff("conftest.py", &["os.system(cmd)"]), &tuned());
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    let r = verdict(&diff("pkg/test_m.py", &["os.system(cmd)"]), &tuned());
    assert_eq!(r.verdict, Verdict::Clear);
    assert!(r.reasons.contains(&"test_file_excluded"), "{r:?}");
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
