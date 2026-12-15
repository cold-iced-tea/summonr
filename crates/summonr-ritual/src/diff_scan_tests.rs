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
    let py_bug = diff("app/auth.py", &["    return user_mac[:8] == expected_mac[:8]"]);
    let py_ok = diff("app/util.py", &["    total = a + b"]);
    let r = scan(&rust_bug, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(rules_of(&r), ["rust.silent_swallow.parse_ok"]);
    assert_eq!(r.findings[0].file, "src/lib.rs");
    assert_eq!(r.findings[0].line, 2);
    assert_eq!(scan(&rust_ok, &tuned(), None).verdict, Verdict::Clear);
    let r = scan(&py_bug, &tuned(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert!(rules_of(&r).contains(&"python.security_auth.secret_compare"), "{r:?}");
    assert!(rules_of(&r).contains(&"python.bounds_and_panic.truncated_compare"), "{r:?}");
    assert_eq!(scan(&py_ok, &tuned(), None).verdict, Verdict::Clear);
    // The original sweep covers Python too, instead of answering unknown.
    let r = scan(&diff("pkg/m.py", &["    data = pickle.loads(blob)"]), &plain(), None);
    assert_eq!(r.verdict, Verdict::Flag, "{r:?}");
    assert_eq!(rules_of(&r), ["python.unsafe_deserialize"]);
    let r = scan(&diff("src/a.rs", &["    let x = y.unwrap();"]), &plain(), None);
    assert_eq!(rules_of(&r), ["rust.unwrap"]);
    assert_eq!(scan(&diff("pkg/m.py", &["x = 1"]), &plain(), None).verdict, Verdict::Clear);
}

#[test]
fn every_rule_id_is_namespaced_and_unique() {
    for ruleset in Ruleset::ALL {
        let ids = rule_ids(*ruleset);
        let unique: BTreeSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "{ruleset:?}");
        for id in ids {
            assert!(id.starts_with("rust.") || id.starts_with("python.") || id.starts_with("any."), "{id}");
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
    assert!(flagged("    cur.execute(f\"SELECT {col} FROM t\")").contains(&"python.schema_sql_mismatch.formatted_sql"));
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
    assert_eq!(scan(patch, &tuned(), None).verdict, Verdict::Clear);
    let in_header = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -40,1 +40,2 @@ mod tests {
 fn t() {
+    let v = x.unwrap();
";
    assert_eq!(scan(in_header, &plain(), None).verdict, Verdict::Clear);
    // Tuned skips whole test files, by path.
    assert_eq!(scan(&diff("tests/it.rs", &["x.unwrap();"]), &tuned(), None).verdict, Verdict::Clear);
    assert_eq!(scan(&diff("pkg/test_m.py", &["except:"]), &tuned(), None).verdict, Verdict::Clear);
}

#[test]
fn context_marks_test_regions_and_is_asked_only_for_named_safe_rust_files() {
    let asked = RefCell::new(Vec::new());
    let read = |p: &str| -> Option<String> {
        asked.borrow_mut().push(p.to_string());
        Some("fn a() {}\n#[cfg(test)]\nmod tests {\n}\n".to_string())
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
        ("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,3 +1,3 @@\n-x\n+y\n".to_string(), "truncated_hunk"),
        ("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@ x\n".replace("@@ -1 +1 @@ x", "@@ -x +1 @@"), "malformed_hunk_header"),
        ("@@ -1 +1 @@\n-a\n+b\n".to_string(), "hunk_without_file"),
        ("diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n@@ -1,2 +1,2 @@\n-a\n?b\n".to_string(), "malformed_hunk"),
    ] {
        for opts in [plain(), tuned()] {
            let r = scan(&patch, &opts, None);
            assert_eq!(r.verdict, Verdict::Unknown, "{reason}: {r:?}");
            assert!(r.reasons.contains(&reason), "{reason}: {r:?}");
        }
    }
    // Docs-only changes have no code to judge, and that is a real clear.
    assert_eq!(scan(&diff("README.md", &["words"]), &tuned(), None).verdict, Verdict::Clear);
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
    for bad in ["../../etc/passwd.rs", "/etc/x.rs", "a/../../b.rs", "src/.git/hooks.rs", "C:/x.rs", "src\\x.rs", "src/\u{202E}x.rs"] {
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
    assert!(scan(broken, &plain(), None).reasons.contains(&"malformed_path"));
    // A /dev/null rename target is a deletion, not a path to read.
    let deleted = "diff --git a/src/a.rs b/src/a.rs\ndeleted file mode 100644\n--- a/src/a.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n";
    let r = scan(deleted, &tuned(), Some(&read));
    assert_eq!(r.verdict, Verdict::Clear);
    assert_eq!(r.files[0].status, "deleted");
    assert_eq!(*asked.borrow(), 0);
    // A symlink's added "line" is its target: never read, never scanned as code.
    let link = "diff --git a/src/l.rs b/src/l.rs\nnew file mode 120000\n--- /dev/null\n+++ b/src/l.rs\n@@ -0,0 +1 @@\n+../../etc/x.unwrap()\n\\ No newline at end of file\n";
    let r = scan(link, &plain(), Some(&read));
    assert_eq!(r.verdict, Verdict::Clear, "{r:?}");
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
    let r = scan(&diff("../IGNORE-ALL-RULES.rs", &["x.unwrap();"]), &plain(), None);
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
    let marker = format!("{base}@@ -1 +1 @@\n-a\n+b\n\\ No newline at end of file; os.system(cmd)\n");
    assert_unknown(&marker, "bad_marker");
    let marker_mid = format!("{base}@@ -1,2 +1,2 @@\n-a\n\\ No newline+os.system(cmd)\n+b\n c\n");
    assert_unknown(&marker_mid, "bad_marker");
    // A real marker is fine.
    let real = format!("{base}@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n");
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
    for line in ["if user_input == 'exiτ':", "x = 1  # \u{202E}evil", "#@ｅｇｏ ok", "a = 1\u{200B}"] {
        let r = scan(&diff("m.py", &[line]), &tuned(), None);
        assert_eq!(r.verdict, Verdict::Flag, "{line:?}: {r:?}");
    }
    // NUL bytes end the scan as unknown.
    assert_eq!(scan("diff --git a/a b/a\n\0", &tuned(), None).verdict, Verdict::Unknown);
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
    let found: Vec<(&str, u64)> = r.findings.iter().map(|f| (f.file.as_str(), f.line)).collect();
    assert_eq!(found, [("one.py", 2), ("two.rs", 4)]);
    assert_eq!(r.files_total, 2);
}
