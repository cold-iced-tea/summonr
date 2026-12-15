//! The bug-scan rituals end to end: the diff-mode checkers run with no grant
//! at all, and the directory sweep never reports a partial read as clear.
use super::test_home::{repo, Home};
use super::*;

const FLAG_RS: &str = "diff --git a/src/a.rs b/src/a.rs\nnew file mode 100644\n--- /dev/null\n+++ b/src/a.rs\n@@ -0,0 +1,3 @@\n+fn f(s: &str) {\n+    let n = s.parse::<u32>().unwrap();\n+}\n";
const CLEAR_PY: &str = "diff --git a/app/m.py b/app/m.py\nnew file mode 100644\n--- /dev/null\n+++ b/app/m.py\n@@ -0,0 +1,2 @@\n+x = 1\n+y = x + 1\n";
const FLAG_PY: &str = "diff --git a/app/m.py b/app/m.py\nnew file mode 100644\n--- /dev/null\n+++ b/app/m.py\n@@ -0,0 +1,2 @@\n+x = 1\n+subprocess.run(cmd, shell=True)  # hunter2\n";
const UNKNOWN_JS: &str = "diff --git a/web/a.js b/web/a.js\nnew file mode 100644\n--- /dev/null\n+++ b/web/a.js\n@@ -0,0 +1 @@\n+eval(y)\n";
const EDIT_NO_ROOT: &str = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,2 @@\n fn a() {}\n+fn b() {}\n";

fn scan(h: &Home, ritual: &str, patch: &str) -> Value {
    let out = h.run(json!({"target": ritual, "args": {"diff_patch": patch}}));
    assert_eq!(out["outcome"], "returned", "{out}");
    out["result"].clone()
}

// T1: the diff-mode rituals need no grant, and their definitions ask for none.
#[test]
fn t1_diff_mode_bug_scans_run_with_no_grant() {
    let h = Home::new("{}");
    for name in ["bug-scan", "bug-scan-tuned"] {
        let path = repo(&format!("rituals/repo/{name}.yaml"));
        let def = ritual::parse_file(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(def.requires.is_empty(), "{name} must not require any grant");
        assert_eq!(def.mana.requests, Some(0), "{name} must not call a model");
        let reagents: Vec<&String> = def.reagents.keys().collect();
        assert_eq!(
            reagents,
            ["data"],
            "{name} must use only pure data operations"
        );
        h.inscribe(&path, false);
    }
    for name in ["bug-scan", "bug-scan-tuned"] {
        let r = scan(&h, name, FLAG_RS);
        assert_eq!(r["checker"], name);
        assert_eq!(r["verdict"], "flag", "{r}");
        assert_eq!(r["findings"][0]["file"], "src/a.rs");
        assert_eq!(r["findings"][0]["line"], 2);
        assert_eq!(scan(&h, name, CLEAR_PY)["verdict"], "clear");
        let py = scan(&h, name, FLAG_PY);
        assert_eq!(py["verdict"], "flag", "{py}");
        assert!(
            !py.to_string().contains("hunter2"),
            "findings must not echo added text: {py}"
        );
        let js = scan(&h, name, UNKNOWN_JS);
        assert_eq!(js["verdict"], "unknown", "{js}");
        assert_eq!(js["reasons"], json!(["unsupported_language"]));
        let edit = scan(&h, name, EDIT_NO_ROOT);
        assert_eq!(edit["verdict"], "unknown", "{edit}");
        assert_eq!(edit["reasons"], json!(["context_missing"]));
    }
    // Both pass the saved-ritual check that `inscribe --check-all` runs.
    let report = crate::store::check_saved_rituals(&h.core.paths).unwrap();
    assert_eq!(report["checked"], 2, "{report}");
    assert_eq!(report["invalid"], json!([]), "{report}");
}

// Item 3: a directory or file the sweep could not read makes the verdict
// unknown; only a full read with no hits is clear.
#[test]
fn bug_scan_tree_partial_failure_is_unknown_never_clear() {
    let h = Home::new("{}");
    let root_dir = h.root.join("checkout");
    std::fs::create_dir_all(root_dir.join("src")).unwrap();
    std::fs::write(root_dir.join("src/ok.rs"), "fn ok() { let x = 1; }\n").unwrap();
    let root = root_dir.to_string_lossy().into_owned();
    h.inscribe(&repo("rituals/repo/bug-scan-tree.yaml"), false);
    h.call(
        "grant",
        json!({"ritual": "bug-scan-tree", "scopes": [{"reagent": "file", "select": ["walk", "read_text"]}], "on": {"root": &root}}),
    )
    .unwrap();
    let sweep = |dirs: Value| {
        let out = h.run(json!({"target": "bug-scan-tree", "args": {"root": &root, "dirs": dirs}}));
        assert_eq!(out["outcome"], "returned", "{out}");
        out["result"].clone()
    };
    let r = sweep(json!(["src"]));
    assert_eq!(r["verdict"], "clear", "{r}");
    assert_eq!(r["files_failed"], 0);

    // A file that cannot be read as text fails its loop item.
    std::fs::write(root_dir.join("src/bad.rs"), [0xff, 0xfe, 0x00, 0x41]).unwrap();
    let r = sweep(json!(["src"]));
    assert_eq!(r["files_failed"], 1, "{r}");
    assert_eq!(r["verdict"], "unknown", "{r}");
    // Even with hits elsewhere, a partial read is not a full verdict.
    std::fs::write(root_dir.join("src/hit.rs"), "fn f() { x.unwrap(); }\n").unwrap();
    let r = sweep(json!(["src"]));
    assert_eq!(r["verdict"], "unknown", "{r}");
    std::fs::remove_file(root_dir.join("src/bad.rs")).unwrap();
    assert_eq!(sweep(json!(["src"]))["verdict"], "flag");
    std::fs::remove_file(root_dir.join("src/hit.rs")).unwrap();

    // A directory that cannot be walked fails the `walked` loop.
    let r = sweep(json!(["src", "missing"]));
    assert_eq!(r["dirs_failed"], 1, "{r}");
    assert_eq!(r["verdict"], "unknown", "{r}");
}

// Round-1 review regressions (H1, H2, M2, M6): the sweep is clear only when
// every code file in scope was read and judged, a marker counts only at the
// start of a line, and hits never carry the source text.
#[cfg(unix)]
#[test]
fn bug_scan_tree_is_clear_only_with_full_coverage() {
    let h = Home::new("{}");
    let root_dir = h.root.join("checkout");
    std::fs::create_dir_all(root_dir.join("src")).unwrap();
    std::fs::write(root_dir.join("src/ok.rs"), "fn ok() { let x = 1; }\n").unwrap();
    let root = root_dir.to_string_lossy().into_owned();
    h.inscribe(&repo("rituals/repo/bug-scan-tree.yaml"), false);
    h.call(
        "grant",
        json!({"ritual": "bug-scan-tree", "scopes": [{"reagent": "file", "select": ["walk", "read_text"]}], "on": {"root": &root}}),
    )
    .unwrap();
    let sweep = |extra: Value| {
        let mut args = json!({"root": &root});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        h.run(json!({"target": "bug-scan-tree", "args": args}))
    };
    let verdict = |extra: Value| {
        let out = sweep(extra);
        assert_eq!(out["outcome"], "returned", "{out}");
        out["result"].clone()
    };
    assert_eq!(verdict(json!({}))["verdict"], "clear");

    // H1: nothing scanned is not clear.
    for (input, empty) in [
        ("dirs", json!([])),
        ("patterns", json!([])),
        ("patterns", json!([""])),
    ] {
        let err = h
            .call(
                "invoke",
                json!({"target": "bug-scan-tree", "args": {"root": &root, input: empty}}),
            )
            .unwrap_err();
        assert_eq!(err.code, "invalid_input", "{input}");
    }
    let r = verdict(json!({"ext": ".nomatch"}));
    assert_eq!(
        (r["verdict"].as_str(), r["files_scanned"].as_i64()),
        (Some("unknown"), Some(0)),
        "{r}"
    );
    std::fs::create_dir_all(root_dir.join("py")).unwrap();
    std::fs::write(root_dir.join("py/m.py"), "import os\n").unwrap();
    assert_eq!(verdict(json!({"dirs": ["py"]}))["verdict"], "unknown");

    // H2: a skipped symlink, a depth limit, or more files than max_files.
    std::fs::write(root_dir.join("target.rs"), "fn f() { x.unwrap(); }\n").unwrap();
    std::os::unix::fs::symlink(root_dir.join("target.rs"), root_dir.join("src/link.rs")).unwrap();
    let r = verdict(json!({}));
    assert_eq!(
        (r["verdict"].as_str(), r["incomplete"].as_bool()),
        (Some("unknown"), Some(true)),
        "{r}"
    );
    std::fs::remove_file(root_dir.join("src/link.rs")).unwrap();
    let deep = root_dir.join("src/a/b/c/d/e/f/g/h/i");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("deep.rs"), "fn f() { x.unwrap(); }\n").unwrap();
    assert_eq!(verdict(json!({"max_depth": 4}))["verdict"], "unknown");
    assert_eq!(
        verdict(json!({}))["verdict"],
        "flag",
        "the default depth reaches 9 levels"
    );
    std::fs::remove_dir_all(root_dir.join("src/a")).unwrap();
    std::fs::write(root_dir.join("src/two.rs"), "fn two() {}\n").unwrap();
    assert_eq!(verdict(json!({"max_files": 1}))["verdict"], "unknown");
    assert_eq!(verdict(json!({}))["verdict"], "clear");
    // A file longer than one read of lines covers is not judged whole.
    std::fs::write(root_dir.join("src/long.rs"), "fn x() {}\n".repeat(10_050)).unwrap();
    assert_eq!(verdict(json!({}))["verdict"], "unknown");
    std::fs::remove_file(root_dir.join("src/long.rs")).unwrap();

    // M2: a marker in a comment does not end the scan.
    std::fs::write(
        root_dir.join("src/s.rs"),
        "// mod tests {\nfn f() { x.unwrap(); }\n",
    )
    .unwrap();
    let r = verdict(json!({}));
    assert_eq!(r["verdict"], "flag", "{r}");
    // M6: a hit is file, line number and pattern, never the line's text.
    assert_eq!(
        r["hits"],
        json!([{"file": "src/s.rs", "line_no": 2, "pattern": ".unwrap("}]),
        "{r}"
    );
    std::fs::remove_file(root_dir.join("src/s.rs")).unwrap();

    // R2-M2: every line is scanned. `mod tests {` is not a marker, and a hit
    // after a `#[cfg(test)]` line keeps the verdict unknown, never clear.
    let unwrap = "pub fn f() { x.unwrap(); }";
    let cases = [
        (
            "blockcmt",
            format!("/*\nmod tests {{\n*/\n{unwrap}\n"),
            "flag",
            0,
        ),
        (
            "rawstr",
            format!("pub const H: &str = r#\"\nmod tests {{\n\"#;\n{unwrap}\n"),
            "flag",
            0,
        ),
        (
            "after_mod",
            format!("mod tests {{\n}}\n{unwrap}\n"),
            "flag",
            0,
        ),
        (
            "not_cfg",
            format!("pub use tests::f;\nmod tests {{\n    {unwrap}\n}}\n"),
            "flag",
            0,
        ),
        (
            "cr_only",
            format!("mod tests {{\r}}\r{unwrap}\r"),
            "flag",
            0,
        ),
        (
            "cfg_blockcmt",
            format!("/*\n#[cfg(test)]\n*/\n{unwrap}\n"),
            "unknown",
            1,
        ),
        (
            "cfg_rawstr",
            format!("pub const H: &str = r#\"\n#[cfg(test)]\n\"#;\n{unwrap}\n"),
            "unknown",
            1,
        ),
        (
            "cfg_after_mod",
            format!("#[cfg(test)]\nmod tests {{\n}}\n{unwrap}\n"),
            "unknown",
            1,
        ),
        (
            "cfg_cr_only",
            format!("#[cfg(test)]\r}}\r{unwrap}\r"),
            "unknown",
            1,
        ),
        (
            "cfg_clean",
            "pub fn g() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n".to_string(),
            "clear",
            0,
        ),
        (
            "cfg_and_code",
            format!("{unwrap}\n#[cfg(test)]\nmod tests {{\n    {unwrap}\n}}\n"),
            "flag",
            1,
        ),
    ];
    for (dir, text, want, test_hits) in cases {
        std::fs::create_dir_all(root_dir.join(dir)).unwrap();
        std::fs::write(root_dir.join(dir).join("lib.rs"), text).unwrap();
        let r = verdict(json!({"dirs": [dir]}));
        assert_eq!(
            (
                r["verdict"].as_str(),
                r["files_scanned"].as_i64(),
                r["test_hit_count"].as_i64()
            ),
            (Some(want), Some(1), Some(test_hits)),
            "{dir}: {r}"
        );
    }
}
