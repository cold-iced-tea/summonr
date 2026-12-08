//! Draft drills: an unsaved definition drilled with no real effect. Model
//! steps are answered only by the script, pure `data` operations run, and
//! every other operation is refused, whatever grants a saved twin holds.
use super::test_home::Home;
use super::*;
use std::net::TcpListener;

struct Bench {
    h: Home,
    /// A directory holding `secret.txt`; the saved twins are granted on it.
    files: PathBuf,
    /// Created only if a configured command runs.
    marker: PathBuf,
    /// Stands in for a model backend; it must never be connected to.
    backend: TcpListener,
}

impl Bench {
    fn new() -> Self {
        let backend = TcpListener::bind("127.0.0.1:0").unwrap();
        backend.set_nonblocking(true).unwrap();
        let port = backend.local_addr().unwrap().port();
        let scratch = crate::store::test_support::TempDir::new("summonr-draft-drill");
        let dir = scratch.to_path_buf();
        let files = dir.join("files");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("secret.txt"), "owner-secret-77").unwrap();
        let marker = dir.join("marker");
        let config = format!(
            "ollama_url: \"http://127.0.0.1:{port}\"\ncommands:\n  mark: {{program: /usr/bin/touch, args: [\"{m}\"], cwd: \"{d}\", effect: read}}\n  markw: {{program: /usr/bin/touch, args: [\"{m}\"], cwd: \"{d}\", effect: write}}\n",
            m = marker.display(),
            d = dir.display(),
        );
        let h = Home::new_in(scratch, &config);
        Bench { h, files, marker, backend }
    }

    fn root(&self) -> &str {
        self.files.to_str().unwrap()
    }

    fn no_backend_contact(&self) {
        assert!(self.backend.accept().is_err(), "a draft drill connected to the model backend");
    }

    fn draft(&self, def: &Value, cases: Value) -> Result<Value, RpcErr> {
        self.h.call("drill_draft", json!({"definition": def.to_string(), "cases": cases}))
    }

    /// Every event of the given summons, as text.
    fn events_of(&self, out: &Value) -> String {
        let db = self.h.core.db.lock().unwrap();
        let mut all = String::new();
        for c in out["cases"].as_array().unwrap() {
            let id = c["summon"].as_str().unwrap();
            let mut st = db.prepare("SELECT data FROM events WHERE summon=?1").unwrap();
            for row in st.query_map(params![id], |r| r.get::<_, String>(0)).unwrap() {
                all.push_str(&row.unwrap());
            }
        }
        all
    }
}

fn one_case(ritual: &str, case: Value) -> Value {
    let mut c = json!({"id": "c1", "inputs": {}, "expect": {"outcome": "returned"}});
    for (k, v) in case.as_object().unwrap() {
        c[k] = v.clone();
    }
    json!({"drill": "d", "ritual": ritual, "cases": [c]})
}

fn reader(root: &str, at: &str, path: &str) -> Value {
    json!({"ritual": "reader",
           "reagents": {"file": {"select": ["read_text"]}},
           "requires": [{"reagent": "file", "action": "read_text", "on": {"root": at}}],
           "steps": [{"id": "r", "operation": "file.read_text", "arguments": {"root": root, "path": path}}],
           "return": {"text": "${steps.r.output}"}})
}

fn refused(out: &Value, op: &str) {
    let case = &out["cases"][0];
    assert_ne!(case["outcome"], "returned", "{out}");
    assert_eq!(case["passed"], false, "{out}");
    let err = case["error"].as_str().unwrap_or_default();
    assert!(err.contains(op) && err.contains("refused"), "{out}");
}

#[test]
fn a_draft_cannot_read_a_file_even_when_its_saved_twin_can() {
    let b = Bench::new();
    let root = b.root().to_string();
    let def = reader(&root, &root, "secret.txt");
    b.h.inscribe_def(def.clone(), false);
    b.h.call("grant", json!({"ritual": "reader", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": root}}))
        .unwrap();

    // The same text hashes the same as the granted saved ritual; the draft
    // still holds no grant and reads nothing.
    let out = b.draft(&def, one_case("reader", json!({}))).unwrap();
    refused(&out, "file.read_text");
    assert!(!out.to_string().contains("owner-secret"), "{out}");
    assert!(!b.events_of(&out).contains("owner-secret"));
    assert_eq!(out["version"], 0, "{out}");

    // The root of the filesystem, too.
    let out = b.draft(&reader("/", "/", "etc/hostname"), one_case("reader", json!({}))).unwrap();
    refused(&out, "file.read_text");

    // The control: a saved-ritual drill reads for real under its grants.
    let saved = b.h.call("drill_inline", json!({"ritual": "reader", "cases": one_case("reader", json!({}))})).unwrap();
    assert!(saved.to_string().contains("owner-secret-77"), "{saved}");
    b.no_backend_contact();
}

#[test]
fn a_draft_cannot_write_hold_or_run_a_command() {
    let b = Bench::new();
    let root = b.root().to_string();
    let write = json!({"ritual": "writer",
        "reagents": {"file": {"select": ["write_text"]}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "steps": [{"id": "w", "operation": "file.write_text", "arguments": {"root": root, "path": "new.txt", "text": "x"}}],
        "return": {"ok": true}});
    b.h.inscribe_def(write.clone(), false);
    b.h.call("grant", json!({"ritual": "writer", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}}))
        .unwrap();
    let out = b.draft(&write, one_case("writer", json!({}))).unwrap();
    refused(&out, "file.write_text");
    assert!(!b.files.join("new.txt").exists());

    // A held write files no petition.
    let mut held = write.clone();
    held["steps"][0]["hold"] = json!(true);
    let out = b.draft(&held, one_case("writer", json!({}))).unwrap();
    refused(&out, "file.write_text");
    assert_eq!(b.h.petitions(), 0);
    assert!(!b.files.join("new.txt").exists());

    for (op, cmd) in [("cmd.read", "mark"), ("cmd.write", "markw")] {
        let tool = op.split_once('.').unwrap().1;
        let def = json!({"ritual": "commander",
            "reagents": {"cmd": {"select": [tool]}},
            "requires": [{"reagent": "cmd", "action": tool, "on": {"command": cmd}}],
            "steps": [{"id": "c", "operation": op, "arguments": {"command": cmd, "params": {}}}],
            "return": {"ok": true}});
        let out = b.draft(&def, one_case("commander", json!({}))).unwrap();
        refused(&out, op);
        assert!(!b.marker.exists(), "{op} ran");
    }
    // No fence was taken for any of them.
    let fences: i64 = b.h.core.db.lock().unwrap()
        .query_row("SELECT COUNT(*) FROM effect_fence", [], |r| r.get(0)).unwrap();
    assert_eq!(fences, 0);
    b.no_backend_contact();
}

#[test]
fn a_draft_model_step_is_answered_only_by_its_script() {
    let b = Bench::new();
    let def = json!({"ritual": "asker", "model": "ollama/m",
        "steps": [{"id": "ask", "model": {"prompt": "say hi", "schema": {"type": "object", "properties": {"hi": {"type": "string"}}, "required": ["hi"]}}},
                  {"id": "n", "operation": "data.trim", "arguments": {"text": "${steps.ask.output.hi}"}}],
        "return": {"hi": "${steps.n.output}"}});
    // Scripted: it passes, and the data step really runs.
    let out = b.draft(&def, one_case("asker", json!({"model": {"ask": [{"hi": "  hello "}]},
        "expect": {"outcome": "returned", "result": {"hi": "hello"}, "model_calls": 1}}))).unwrap();
    assert_eq!(out["passed"], 1, "{out}");
    // Unscripted: it fails without reaching the backend.
    let out = b.draft(&def, one_case("asker", json!({}))).unwrap();
    assert_eq!(out["passed"], 0, "{out}");
    assert!(out["cases"][0]["reasons"].to_string().contains("no answer for model step `ask`"), "{out}");
    b.no_backend_contact();
}

#[test]
fn a_draft_refuses_live_helpers_and_caps_its_size_and_mana() {
    let b = Bench::new();
    let echo = json!({"ritual": "echo", "steps": [{"id": "s", "operation": "data.trim", "arguments": {"text": "x"}}],
                      "return": {"v": "${steps.s.output}"}});
    b.h.inscribe_def(echo.clone(), false);
    for (field, value) in [
        ("touchstone", json!("echo")),
        ("sandbox", json!(true)),
    ] {
        let mut cases = one_case("echo", json!({}));
        cases[field] = value;
        let e = b.draft(&echo, cases).unwrap_err();
        assert_eq!(e.code, "invalid_input", "{field}: {}", e.message);
    }
    let e = b.draft(&echo, one_case("echo", json!({"cassette": "/etc/passwd"}))).unwrap_err();
    assert!(e.message.contains("cassette"), "{}", e.message);
    // Host bindings are never read.
    let mut bound = echo.clone();
    bound["bindings"] = json!({"doc": {"document": "/etc/passwd"}});
    assert!(b.draft(&bound, one_case("echo", json!({}))).is_err());
    // Size and case count.
    let big = json!({"definition": "x".repeat(requests::MAX_PROPOSAL_DEFINITION_BYTES + 1), "cases": one_case("echo", json!({}))});
    assert!(b.h.call("drill_draft", big).is_err());
    let many: Vec<Value> = (0..=requests::MAX_DRAFT_DRILL_CASES)
        .map(|i| json!({"id": format!("c{i}"), "inputs": {}, "expect": {"outcome": "returned"}}))
        .collect();
    let e = b.draft(&echo, json!({"drill": "d", "ritual": "echo", "cases": many})).unwrap_err();
    assert!(e.message.contains("at most"), "{}", e.message);

    // Mana: a draft asking for more requests than the cap is stopped there.
    let n = drills::DRAFT_MAX_REQUESTS + 6;
    let greedy = json!({"ritual": "greedy", "model": "ollama/m", "mana": {"requests": n * 10},
        "steps": [{"id": "loop", "each": format!("i in {:?}", (0..n).collect::<Vec<_>>()),
                   "steps": [{"id": "ask", "model": {"prompt": "hi", "schema": {"type": "object"}}}]}],
        "return": {"ok": true}});
    let out = b.draft(&greedy, one_case("greedy", json!({"model_default": {"ask": {}}}))).unwrap();
    assert_eq!(out["cases"][0]["outcome"], "exhausted", "{out}");
    assert_eq!(out["cases"][0]["model_calls"], drills::DRAFT_MAX_REQUESTS, "{out}");
    b.no_backend_contact();
}
