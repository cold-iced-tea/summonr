//! Effacing saved rituals: what is removed, what refuses, and what history keeps.
use super::test_home::{repo, Home};
use super::*;
use crate::envelope::{new_nonce, open_reply, seal_request};

const RECEIPT: &str = "total-receipt";

fn receipt_home() -> Home {
    let h = Home::new("");
    h.inscribe(&repo("tests/fixtures/rituals/total-receipt.yaml"), false);
    h
}

/// Save another version of total-receipt with a different description.
fn new_version(h: &Home, description: &str) -> u32 {
    let (_, _, mut def) = h.core.load_ritual(RECEIPT, None).unwrap().unwrap();
    def.description = description.into();
    let path = h.root.join(format!("{}.json", new_id("r")));
    std::fs::write(&path, serde_json::to_string(&def).unwrap()).unwrap();
    let saved = h.call("inscribe", json!({"path": path.to_str().unwrap(), "replace": true})).unwrap();
    saved["version"].as_u64().unwrap() as u32
}

fn run_receipt(h: &Home) -> String {
    let run = h.run(json!({"target": RECEIPT, "args": {"text": "{\"amounts_minor\":[100,25]}"}}));
    assert_eq!(run["outcome"], "returned", "{run}");
    run["id"].as_str().unwrap().to_string()
}

fn versions(h: &Home, name: &str) -> Vec<u32> {
    let db = h.core.db.lock().unwrap();
    let mut q = db.prepare("SELECT version FROM rituals WHERE name=?1 ORDER BY version").unwrap();
    q.query_map([name], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

fn grant_count(h: &Home, name: &str) -> i64 {
    h.core.db.lock().unwrap()
        .query_row("SELECT COUNT(*) FROM grants WHERE ritual=?1", [name], |r| r.get(0))
        .unwrap()
}

#[test]
fn removes_one_version_and_never_reuses_its_number() {
    let h = receipt_home();
    assert_eq!(new_version(&h, "second"), 2);
    assert_eq!(new_version(&h, "third"), 3);
    let out = h.call("ritual_remove", json!({"name": RECEIPT, "version": 2})).unwrap();
    assert_eq!(out["removed"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(out["removed"][0]["version"], 2);
    assert_eq!(out["remaining"], json!([1, 3]));
    assert_eq!(versions(&h, RECEIPT), [1, 3]);
    let err = h.call("ritual_read", json!({"name": RECEIPT, "version": 2})).unwrap_err();
    assert_eq!(err.exit, 3);

    // Removing the latest leaves the previous version latest; the next save
    // is version 4, not a second version 3.
    let out = h.call("ritual_remove", json!({"name": RECEIPT, "version": 3})).unwrap();
    assert_eq!(out["latest"], 1, "{out}");
    assert_eq!(h.call("ritual_read", json!({"name": RECEIPT})).unwrap()["version"], 1);
    assert_eq!(new_version(&h, "fourth"), 4);

    let err = h.call("ritual_remove", json!({"name": RECEIPT, "version": 3})).unwrap_err();
    assert_eq!(err.exit, 3, "{err:?}");
    assert!(err.message.contains("no version 3"), "{err:?}");
}

#[test]
fn removes_every_version_and_a_fresh_save_continues_the_numbering() {
    let h = receipt_home();
    new_version(&h, "second");
    let out = h.call("ritual_remove", json!({"name": RECEIPT})).unwrap();
    let removed: Vec<_> = out["removed"].as_array().unwrap().iter().map(|r| r["version"].clone()).collect();
    assert_eq!(removed, [json!(1), json!(2)]);
    assert_eq!(out["remaining"], json!([]));
    assert_eq!(out["latest"], Value::Null);
    assert!(versions(&h, RECEIPT).is_empty());
    assert_eq!(h.call("rituals", json!({})).unwrap(), json!([]));
    assert_eq!(h.call("ritual_remove", json!({"name": RECEIPT})).unwrap_err().exit, 3);
    assert_eq!(h.call("ritual_remove", json!({"name": "never-saved"})).unwrap_err().exit, 3);

    h.inscribe(&repo("tests/fixtures/rituals/total-receipt.yaml"), false);
    assert_eq!(versions(&h, RECEIPT), [3], "removed version numbers are never reused");
}

#[test]
fn refused_while_a_run_is_in_flight() {
    let h = receipt_home();
    let hash = h.core.load_ritual(RECEIPT, None).unwrap().unwrap().1;
    h.core.db.lock().unwrap().execute(
        "INSERT INTO summons (id, ritual, version, hash, status, started) VALUES ('s-inflight', ?1, 1, ?2, 'running', 0)",
        params![RECEIPT, hash],
    ).unwrap();
    for params in [json!({"name": RECEIPT}), json!({"name": RECEIPT, "version": 1})] {
        let err = h.call("ritual_remove", params).unwrap_err();
        assert_eq!(err.exit, 5, "{err:?}");
        assert!(err.message.contains("s-inflight"), "{err:?}");
    }
    assert_eq!(versions(&h, RECEIPT), [1]);

    // A run of a different version does not hold this one.
    new_version(&h, "second");
    h.call("ritual_remove", json!({"name": RECEIPT, "version": 2})).unwrap();
}

#[test]
fn refused_while_a_saved_ritual_calls_it_until_the_caller_is_removed() {
    let (h, _mail) = Home::triage();
    let err = h.call("ritual_remove", json!({"name": "classify-message"})).unwrap_err();
    assert_eq!(err.exit, 5, "{err:?}");
    assert!(err.message.contains("inbox-triage v1"), "{err:?}");
    assert_eq!(err.data["callers"], json!([{"ritual": "inbox-triage", "version": 1}]), "{err:?}");
    assert_eq!(h.call("ritual_remove", json!({"name": "classify-message", "version": 1})).unwrap_err().exit, 5);
    assert_eq!(versions(&h, "classify-message"), [1]);

    h.call("ritual_remove", json!({"name": "inbox-triage"})).unwrap();
    h.call("ritual_remove", json!({"name": "classify-message"})).unwrap();
    assert!(versions(&h, "classify-message").is_empty());
}

#[test]
fn grants_and_familiar_allowances_go_with_it() {
    let (h, _mail) = Home::triage();
    h.call("familiar_new", json!({"name": "codex"})).unwrap();
    h.call("familiar_allow", json!({"name": "codex", "rituals": ["inbox-triage", "classify-message"]})).unwrap();
    assert!(grant_count(&h, "inbox-triage") > 0);

    let out = h.call("ritual_remove", json!({"name": "inbox-triage"})).unwrap();
    assert!(!out["grants_removed"].as_array().unwrap().is_empty(), "{out}");
    assert_eq!(out["familiars"], json!(["codex"]));
    assert_eq!(grant_count(&h, "inbox-triage"), 0);
    assert_eq!(h.call("familiar_list", json!({})).unwrap()[0]["allowed"], json!(["classify-message"]));
    assert_eq!(h.call("grant_list", json!({})).unwrap()["grants"], json!([]));
}

#[test]
fn removing_one_version_keeps_grants_another_version_still_uses() {
    let h = Home::new("");
    let def = |description: &str| json!({
        "ritual": "searcher", "description": description,
        "reagents": {"mail": {"select": ["search"]}},
        "requires": [{"reagent": "mail", "action": "search", "on": {"folder": "Inbox"}}],
        "steps": [{"id": "s", "operation": "mail.search", "arguments": {"folder": "Inbox"}}]
    });
    h.inscribe_def(def("one"), false);
    h.call("grant", json!({"ritual": "searcher", "scopes": [{"reagent": "mail", "select": ["search"]}], "on": {"folder": "Inbox"}})).unwrap();
    h.inscribe_def(def("two"), true);
    let hash = h.core.load_ritual("searcher", None).unwrap().unwrap().1;
    h.call("grant_confirm", json!({"ritual": "searcher", "expected_hash": hash})).unwrap();
    // Version 3 has version 1's content again, so they share one grant binding.
    h.inscribe_def(def("one"), true);
    assert_eq!(versions(&h, "searcher"), [1, 2, 3]);
    let before = grant_count(&h, "searcher");

    let out = h.call("ritual_remove", json!({"name": "searcher", "version": 1})).unwrap();
    assert_eq!(out["grants_removed"], json!([]), "version 3 still uses this binding: {out}");
    assert_eq!(grant_count(&h, "searcher"), before);

    let out = h.call("ritual_remove", json!({"name": "searcher", "version": 2})).unwrap();
    assert_eq!(out["grants_removed"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(grant_count(&h, "searcher"), before - 1);
}

#[test]
fn past_runs_still_verify_and_read_after_removal() {
    let h = receipt_home();
    let run = run_receipt(&h);
    let epitaph_before = h.call("epitaph_get", json!({"run": run})).unwrap();
    let head_before = h.call("chain_head", json!({})).unwrap();

    h.call("ritual_remove", json!({"name": RECEIPT})).unwrap();

    let chain = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(chain["ok"], true, "{chain}");
    assert_eq!(h.call("chain_head", json!({})).unwrap(), head_before, "the epitaph chain is untouched");
    let epitaph = h.call("epitaph_get", json!({"run": run})).unwrap();
    assert_eq!(epitaph, epitaph_before);
    let record = h.call("get", json!({"summon": run})).unwrap();
    assert_eq!(record["ritual"], RECEIPT);
    assert_eq!(record["outcome"], "returned");
    assert_eq!(record["result"]["total_minor"], 125, "{record}");
    let events = h.call("events", json!({"summon": run})).unwrap();
    assert!(!events.as_array().unwrap().is_empty(), "{events}");
    let history = h.call("list", json!({"scope": "ended"})).unwrap();
    assert_eq!(history[0]["id"], run.as_str(), "{history}");
    assert_eq!(h.call("audit_verify", json!({})).unwrap()["ok"], true);

    // A restarted core still verifies the same history.
    let h = h.restart();
    assert_eq!(h.call("chain_verify", json!({})).unwrap()["ok"], true);
    assert_eq!(h.call("get", json!({"summon": run})).unwrap()["outcome"], "returned");
}

#[test]
fn removal_is_audited_and_refused_writes_leave_no_row() {
    let h = receipt_home();
    new_version(&h, "second");
    h.call("ritual_remove", json!({"name": RECEIPT, "version": 1})).unwrap();
    let rows = h.call("audit_list", json!({"action": "ritual.remove"})).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
    assert_eq!(rows[0]["target"], RECEIPT);
    assert_eq!(rows[0]["outcome"], "ok");
    assert_eq!(rows[0]["detail"]["removed"][0]["version"], 1, "{rows}");
    assert_eq!(h.call("audit_verify", json!({})).unwrap()["ok"], true);

    // A failed audit write rolls the removal back.
    h.core.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action = 'ritual.remove'
         BEGIN SELECT RAISE(FAIL, 'test: audit failed'); END;",
    ).unwrap();
    assert_eq!(h.call("ritual_remove", json!({"name": RECEIPT})).unwrap_err().code, "storage_failed");
    assert_eq!(versions(&h, RECEIPT), [2]);
}

#[test]
fn only_the_owner_may_remove() {
    let h = receipt_home();
    h.call("familiar_new", json!({"name": "alpha"})).unwrap();
    h.call("familiar_allow", json!({"name": "alpha", "rituals": [RECEIPT]})).unwrap();
    let key = crate::keys::load(&h.core.paths.config.join("familiars/alpha.key")).unwrap();
    let nonce = new_nonce();
    let frame = seal_request(&key, &h.core.key.public().id(), "ritual_remove", &json!({"name": RECEIPT}), now_ms(), &nonce);
    let reply = h.core.handle_signed(&frame);
    let err = open_reply(&reply, &h.core.key.public(), &nonce).unwrap().unwrap_err();
    assert_eq!(err.exit, 4, "{err:?}");
    assert_eq!(versions(&h, RECEIPT), [1]);

    // Both `ritual_remove` and `revoke` are Conditional (fail-closed without DB;
    // open at runtime when they do not lower any approval floor).
    assert!(super::presence::method_requires_presence("ritual_remove", &json!({"name": RECEIPT})));
    assert_eq!(
        super::presence::method_requires_presence("ritual_remove", &json!({})),
        super::presence::method_requires_presence("revoke", &json!({})),
    );
    assert!(crate::scope::template("security_admin").unwrap().allows_rpc("ritual_remove"));
    assert!(!crate::scope::template("author").unwrap().allows_rpc("ritual_remove"));
}

#[test]
fn a_removed_name_cannot_be_claimed_by_a_proposal() {
    let h = receipt_home();
    h.call("ritual_remove", json!({"name": RECEIPT})).unwrap();
    let occupied: bool = h.core.db.lock().unwrap().query_row(
        "SELECT EXISTS (SELECT 1 FROM ritual_removals WHERE name=?1)", [RECEIPT], |r| r.get(0),
    ).unwrap();
    assert!(occupied, "the removal leaves a tombstone that keeps version numbers monotonic");
}

#[test]
fn a_caller_pinned_to_another_version_does_not_hold_this_one() {
    let (h, _mail) = Home::triage();
    let path = h.root.join("classify-v2.yaml");
    let text = std::fs::read_to_string(repo("tests/fixtures/rituals/classify-message.yaml")).unwrap();
    std::fs::write(&path, text.replace("Classify one email", "Classify one message")).unwrap();
    std::fs::copy(repo("tests/fixtures/rituals/rules.md"), h.root.join("rules.md")).unwrap();
    h.inscribe(&path, true);
    // inbox-triage v1 pins classify-message v1, so v2 may go.
    h.call("ritual_remove", json!({"name": "classify-message", "version": 2})).unwrap();
    assert_eq!(versions(&h, "classify-message"), [1]);
}

#[test]
fn refused_while_a_pact_in_force_pins_it() {
    let h = receipt_home();
    let hash = h.core.load_ritual(RECEIPT, None).unwrap().unwrap().1;
    let terms = json!({"ritual": {"name": RECEIPT, "hash": hash}}).to_string();
    h.core.db.lock().unwrap().execute(
        "INSERT INTO pacts (id, name, peer, side, terms, state, created) VALUES ('pc-1', 'receipts', 'peer', 'callee', ?1, 'agreed', 0)",
        [&terms],
    ).unwrap();
    let err = h.call("ritual_remove", json!({"name": RECEIPT})).unwrap_err();
    assert_eq!(err.exit, 5, "{err:?}");
    assert!(err.message.contains("receipts"), "{err:?}");
    h.core.db.lock().unwrap().execute("UPDATE pacts SET state='ended' WHERE id='pc-1'", []).unwrap();
    h.call("ritual_remove", json!({"name": RECEIPT})).unwrap();
}

/// Removing the latest version makes the one before it current, with the
/// grants made for it: the removal says so.
#[test]
fn removing_the_latest_version_says_which_grants_apply_again() {
    let h = Home::new("");
    let dir = h.root.join("efface-back");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let save = |text: &str, replace: bool| {
        let def = json!({
            "ritual": "back-again",
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "out.txt", "text": text}}],
        });
        let path = h.root.join(format!("{}.json", new_id("r")));
        std::fs::write(&path, def.to_string()).unwrap();
        h.call("inscribe", json!({"path": path.to_str().unwrap(), "replace": replace})).unwrap()
    };
    let first = save("first", false);
    h.grant_file_write("back-again", root, None);
    let second = save("second", true);
    assert!(h.core.grants_for("back-again", second["hash"].as_str().unwrap()).unwrap().is_empty());

    let out = h.call("ritual_remove", json!({"name": "back-again", "version": 2})).unwrap();
    assert_eq!(out["latest"], 1, "{out}");
    assert_eq!(out["reactivated_grants"], 1, "{out}");
    assert!(
        out["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("applies again")),
        "{out}"
    );
    assert_eq!(h.core.grants_for("back-again", first["hash"].as_str().unwrap()).unwrap().len(), 1);

    // The same content saved again and that copy removed: the grant was in
    // force throughout, so nothing applies "again".
    save("second", true);
    save("first", true);
    h.call("ritual_remove", json!({"name": "back-again", "version": 3})).unwrap();
    let out = h.call("ritual_remove", json!({"name": "back-again", "version": 4})).unwrap();
    assert_eq!(out["latest"], 1, "{out}");
    assert_eq!(out["reactivated_grants"], 0, "{out}");
}

/// Removing an older version changes nothing about which grants apply.
#[test]
fn removing_an_older_version_reactivates_nothing() {
    let h = receipt_home();
    assert_eq!(new_version(&h, "second"), 2);
    let out = h.call("ritual_remove", json!({"name": RECEIPT, "version": 1})).unwrap();
    assert_eq!(out["reactivated_grants"], 0, "{out}");
}
