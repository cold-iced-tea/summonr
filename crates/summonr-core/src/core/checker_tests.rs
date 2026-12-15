//! The bug-scan rituals end to end: the diff-mode checkers run with no grant
//! at all, and the directory sweep never reports a partial read as clear.
use super::test_home::{repo, Home};
use super::*;

const FLAG_RS: &str = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,2 @@\n x\n+let n = s.parse::<u32>().unwrap();\n";
const CLEAR_PY: &str = "diff --git a/app/m.py b/app/m.py\n--- a/app/m.py\n+++ b/app/m.py\n@@ -1 +1,2 @@\n x = 1\n+y = x + 1\n";
const FLAG_PY: &str =
    "diff --git a/app/m.py b/app/m.py\n--- a/app/m.py\n+++ b/app/m.py\n@@ -1 +1,2 @@\n x = 1\n+subprocess.run(cmd, shell=True)  # hunter2\n";
const UNKNOWN_JS: &str = "diff --git a/web/a.js b/web/a.js\n--- a/web/a.js\n+++ b/web/a.js\n@@ -1 +1,2 @@\n x\n+eval(y)\n";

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
        assert_eq!(reagents, ["data"], "{name} must use only pure data operations");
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
        assert!(!py.to_string().contains("hunter2"), "findings must not echo added text: {py}");
        let js = scan(&h, name, UNKNOWN_JS);
        assert_eq!(js["verdict"], "unknown", "{js}");
        assert_eq!(js["reasons"], json!(["unsupported_language"]));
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
