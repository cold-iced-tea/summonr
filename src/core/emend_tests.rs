//! Petition corrections (`petition emend`): a denial that keeps the right answer.
use super::test_home::Home;
use super::*;

fn category_schema() -> Value {
    json!({"type": "object",
           "properties": {
               "category": {"type": "string", "enum": ["dining", "groceries", "travel"]},
               "confidence": {"type": "integer"},
               "because": {"type": "string"}},
           "required": ["category", "because"]})
}

/// A ritual whose held write depends on one model step (`classify`), or, with
/// `second`, on two (`classify` and `tag`).
fn sorter(h: &Home, name: &str, second: bool) -> std::path::PathBuf {
    let out = h.root.join(format!("{name}-out"));
    std::fs::create_dir_all(&out).unwrap();
    let root = out.to_str().unwrap();
    let mut steps = vec![json!({"id": "classify", "model": {"prompt": "${inputs.text}", "schema": category_schema()}})];
    let mut text = "${steps.classify.output.category}".to_string();
    if second {
        steps.push(json!({"id": "tag", "model": {"prompt": "${inputs.text}", "schema": {
            "type": "object", "properties": {"tag": {"type": "string"}}, "required": ["tag"]}}}));
        text.push_str(" ${steps.tag.output.tag}");
    }
    steps.push(json!({"id": "save", "operation": "file.write_text", "hold": true,
                      "arguments": {"root": root, "path": "${inputs.path}", "text": text}}));
    h.inscribe_def(
        json!({"ritual": name, "model": "mock/keyword",
               "inputs": {"text": {"type": "string"}, "path": {"type": "string"}},
               "mana": {"requests": 4, "tokens": 20000, "time": "1m"},
               "reagents": {"file": {"select": ["write_text"]}},
               "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
               "steps": steps,
               "return": {"v": "${steps.save.output}"}}),
        false,
    );
    h.call("grant", json!({"ritual": name, "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}}))
        .unwrap();
    out
}

/// Run `ritual` once and return its pending petition's ID.
fn hold(h: &Home, ritual: &str, path: &str) -> String {
    let run = h.run(json!({"target": ritual, "args": {"text": "dinner at the travel inn", "path": path}}));
    let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    pending
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["summon"] == run["id"])
        .unwrap_or_else(|| panic!("no petition for {run}: {pending}"))["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn emend(h: &Home, ids: &[&str], fields: Value) -> Result<Value, RpcErr> {
    h.call("petition_decide", json!({"permit": false, "ids": ids, "correction": fields}))
}

fn status(h: &Home, id: &str) -> (String, Option<String>) {
    h.core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT status, correction FROM petitions WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
}

fn audit_rows(h: &Home, action: &str) -> Vec<(String, Value)> {
    let db = h.core.db.lock().unwrap();
    let mut st = db.prepare("SELECT target, detail FROM audit_log WHERE action=?1 ORDER BY seq").unwrap();
    st.query_map([action], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .map(|r| {
            let (t, d) = r.unwrap();
            (t, serde_json::from_str(&d).unwrap())
        })
        .collect()
}

fn export(h: &Home, ritual: &str) -> Vec<Value> {
    let file = h.path(&format!("{ritual}.jsonl"));
    h.call("dataset_export", json!({"file": file, "ritual": ritual})).unwrap();
    std::fs::read_to_string(&file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn a_valid_correction_is_stored_audited_sealed_and_exported_and_nothing_is_written() {
    let h = Home::new("");
    let out = sorter(&h, "sort", false);
    let id = hold(&h, "sort", "a.txt");
    let plain = hold(&h, "sort", "b.txt");

    let done = emend(&h, &[&id], json!({"category": "groceries"})).unwrap();
    let d = &done["decided"][0];
    assert_eq!(d["status"], "denied", "{done}");
    assert_eq!(d["correction"]["step"], "classify", "{done}");
    assert_eq!(d["correction"]["fields"], json!({"category": "groceries"}), "{done}");
    assert_eq!(d["correction"]["by"], "owner", "{done}");
    assert!(d["correction"]["at"].as_i64().is_some(), "{done}");
    assert!(!out.join("a.txt").exists(), "an emended petition writes nothing");

    // Stored and listed.
    let (st, stored) = status(&h, &id);
    assert_eq!(st, "denied");
    let stored: Value = serde_json::from_str(&stored.unwrap()).unwrap();
    assert_eq!(stored, d["correction"]);
    let all = h.call("petitions", json!({"status": "all"})).unwrap();
    let listed = all.as_array().unwrap().iter().find(|p| p["id"] == id.as_str()).unwrap();
    assert_eq!(listed["correction"], stored, "{listed}");

    // Audited as an emend, with the correction.
    let rows = audit_rows(&h, "petition.emended");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, id);
    assert_eq!(rows[0].1["correction"], stored);

    // Sealed: the epitaph marks the decision as corrected and the chain verifies.
    let body: String = h.core.db.lock().unwrap()
        .query_row("SELECT body FROM epitaphs WHERE run=?1", [format!("petition:{id}")], |r| r.get(0))
        .unwrap();
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["corrected"], true, "{body}");
    assert_eq!(body["status"], "denied", "{body}");

    // A plain denial alongside carries no correction.
    h.call("petition_decide", json!({"permit": false, "ids": [plain]})).unwrap();
    assert_eq!(status(&h, &plain).1, None);
    let v = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(v["ok"], true, "{v}");

    // Exported: the corrected denial carries the correction; the plain one doesn't.
    let lines = export(&h, "sort");
    assert_eq!(lines.len(), 2, "{lines:?}");
    let label = |line: &Value| line["labels"]["petitions"][0].clone();
    let corrected = lines.iter().map(label).find(|l| l.get("correction").is_some()).expect("a corrected label");
    assert_eq!(corrected["status"], "denied");
    assert_eq!(corrected["correction"], stored);
    let bare = lines.iter().map(label).find(|l| l.get("correction").is_none()).expect("a plain label");
    assert_eq!(bare["status"], "denied");
}

#[test]
fn a_group_of_petitions_is_corrected_at_once_and_values_follow_the_schema_type() {
    let h = Home::new("");
    sorter(&h, "sort", false);
    let a = hold(&h, "sort", "a.txt");
    let b = hold(&h, "sort", "b.txt");
    let done = emend(&h, &[&a, &b], json!({"category": "dining", "confidence": "3"})).unwrap();
    for d in done["decided"].as_array().unwrap() {
        assert_eq!(d["status"], "denied", "{done}");
        assert_eq!(d["correction"]["fields"], json!({"category": "dining", "confidence": 3}), "{done}");
    }
    assert_eq!(audit_rows(&h, "petition.emended").len(), 2);
}

#[test]
fn invalid_value_unknown_field_and_reasoning_field_are_refused_with_nothing_changed() {
    let h = Home::new("");
    sorter(&h, "sort", false);
    let id = hold(&h, "sort", "a.txt");
    for (fields, needle) in [
        (json!({"category": "shoes"}), "schema"),
        (json!({"confidence": "high"}), "schema"),
        (json!({"colour": "red"}), "colour"),
        (json!({"because": "it was a restaurant"}), "reasoning"),
        (json!({"reason": "x"}), "reasoning"),
        (json!({"basis": "x"}), "reasoning"),
        (json!({}), "field"),
    ] {
        let e = emend(&h, &[&id], fields.clone()).expect_err(&fields.to_string());
        assert_eq!(e.exit, 2, "{fields}: {e:?}");
        assert!(e.message.contains(needle), "{fields}: {e:?}");
        assert!(e.message.contains("nothing was decided"), "{fields}: {e:?}");
        assert_eq!(status(&h, &id), ("pending".to_string(), None), "{fields}");
    }
    assert!(audit_rows(&h, "petition.emended").is_empty());
    assert!(audit_rows(&h, "petition.decide").is_empty());
}

#[test]
fn a_refused_correction_in_a_group_decides_none_of_the_group() {
    let h = Home::new("");
    sorter(&h, "sort", false);
    sorter(&h, "pair", true);
    let a = hold(&h, "sort", "a.txt");
    let b = hold(&h, "pair", "b.txt");
    let e = emend(&h, &[&a, &b], json!({"category": "dining"})).unwrap_err();
    assert!(e.message.contains(&b), "{e:?}");
    assert_eq!(status(&h, &a).0, "pending");
    assert_eq!(status(&h, &b).0, "pending");
}

#[test]
fn only_a_pending_petition_may_be_emended() {
    let h = Home::new("");
    sorter(&h, "sort", false);
    let denied = hold(&h, "sort", "a.txt");
    let permitted = hold(&h, "sort", "b.txt");
    let stale = hold(&h, "sort", "c.txt");
    h.call("petition_decide", json!({"permit": false, "ids": [denied]})).unwrap();
    let applied = h.call("petition_decide", json!({"permit": true, "ids": [permitted]})).unwrap();
    assert_eq!(applied["decided"][0]["status"], "applied", "{applied}");
    h.core.db.lock().unwrap().execute("UPDATE petitions SET status='stale' WHERE id=?1", [&stale]).unwrap();
    for id in [&denied, &permitted, &stale] {
        let e = emend(&h, &[id], json!({"category": "dining"})).unwrap_err();
        assert_eq!(e.exit, 3, "{id}: {e:?}");
        assert!(e.message.contains("not a pending petition"), "{e:?}");
        assert_eq!(status(&h, id).1, None);
    }
    // A second emend of the same petition is refused too.
    let fresh = hold(&h, "sort", "d.txt");
    emend(&h, &[&fresh], json!({"category": "dining"})).unwrap();
    assert_eq!(emend(&h, &[&fresh], json!({"category": "travel"})).unwrap_err().exit, 3);
    let stored: Value = serde_json::from_str(&status(&h, &fresh).1.unwrap()).unwrap();
    assert_eq!(stored["fields"]["category"], "dining");
}

#[test]
fn a_correction_is_only_a_denial() {
    let h = Home::new("");
    sorter(&h, "sort", false);
    let id = hold(&h, "sort", "a.txt");
    for params in [
        json!({"permit": true, "ids": [id], "correction": {"category": "dining"}}),
        json!({"permit": false, "all": true, "correction": {"category": "dining"}}),
        json!({"permit": false, "all": true, "through": id, "correction": {"category": "dining"}}),
    ] {
        let e = h.call("petition_decide", params.clone()).unwrap_err();
        assert_eq!(e.exit, 2, "{params}: {e:?}");
    }
    assert_eq!(status(&h, &id), ("pending".to_string(), None));
}

#[test]
fn a_write_that_depends_on_no_model_step_has_nothing_to_correct() {
    let h = Home::new("");
    let out = h.root.join("plain-out");
    std::fs::create_dir_all(&out).unwrap();
    let root = out.to_str().unwrap();
    h.inscribe_def(
        json!({"ritual": "w", "inputs": {"path": {"type": "string"}},
               "reagents": {"file": {"select": ["write_text"]}},
               "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
               "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                          "arguments": {"root": root, "path": "${inputs.path}", "text": "ok"}}],
               "return": {"v": "${steps.w.output}"}}),
        false,
    );
    h.call("grant", json!({"ritual": "w", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}})).unwrap();
    let run = h.run(json!({"target": "w", "args": {"path": "one.txt"}}));
    let id = h.call("petitions", json!({"status": "pending"})).unwrap()[0]["id"].as_str().unwrap().to_string();
    assert_eq!(h.call("petitions", json!({"status": "pending"})).unwrap()[0]["summon"], run["id"]);
    let e = emend(&h, &[&id], json!({"category": "dining"})).unwrap_err();
    assert_eq!(e.exit, 2, "{e:?}");
    assert!(e.message.contains("no model step"), "{e:?}");
    assert_eq!(status(&h, &id), ("pending".to_string(), None));
}

#[test]
fn two_model_steps_need_the_step_named() {
    let h = Home::new("");
    sorter(&h, "pair", true);
    let id = hold(&h, "pair", "a.txt");
    let e = emend(&h, &[&id], json!({"category": "dining"})).unwrap_err();
    assert_eq!(e.exit, 2, "{e:?}");
    assert!(e.message.contains("classify") && e.message.contains("tag"), "{e:?}");
    assert!(e.message.contains("classify.category=dining") || e.message.contains("STEP.FIELD"), "{e:?}");
    assert_eq!(status(&h, &id).0, "pending");
    // A step the write does not depend on is refused, too.
    let e = emend(&h, &[&id], json!({"save.category": "dining"})).unwrap_err();
    assert!(e.message.contains("save"), "{e:?}");
    // Two different steps in one correction are refused.
    let e = emend(&h, &[&id], json!({"classify.category": "dining", "tag.tag": "x"})).unwrap_err();
    assert!(e.message.contains("one step"), "{e:?}");

    let done = emend(&h, &[&id], json!({"classify.category": "dining"})).unwrap();
    assert_eq!(done["decided"][0]["correction"]["step"], "classify", "{done}");
    assert_eq!(done["decided"][0]["correction"]["fields"], json!({"category": "dining"}), "{done}");
}

#[test]
fn editing_a_stored_correction_breaks_verification() {
    let h = Home::new("");
    sorter(&h, "sort", false);
    let id = hold(&h, "sort", "a.txt");
    emend(&h, &[&id], json!({"category": "groceries"})).unwrap();
    assert_eq!(h.call("chain_verify", json!({})).unwrap()["ok"], true);
    h.core.db.lock().unwrap()
        .execute("UPDATE petitions SET correction=replace(correction, 'groceries', 'travel') WHERE id=?1", [&id])
        .unwrap();
    let v = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(v["ok"], false, "{v}");
    assert!(v["problem"]["reason"].to_string().contains(&id) || v.to_string().contains(&id), "{v}");
}

#[test]
fn removing_a_correction_or_adding_one_to_a_plain_denial_breaks_verification() {
    for remove in [true, false] {
        let h = Home::new("");
        sorter(&h, "sort", false);
        let id = hold(&h, "sort", "a.txt");
        if remove {
            emend(&h, &[&id], json!({"category": "groceries"})).unwrap();
            h.core.db.lock().unwrap().execute("UPDATE petitions SET correction=NULL WHERE id=?1", [&id]).unwrap();
        } else {
            h.call("petition_decide", json!({"permit": false, "ids": [id]})).unwrap();
            let forged = json!({"step": "classify", "fields": {"category": "travel"}, "by": "owner", "at": 1});
            h.core.db.lock().unwrap()
                .execute("UPDATE petitions SET correction=?2 WHERE id=?1", params![id, forged.to_string()])
                .unwrap();
        }
        let v = h.call("chain_verify", json!({})).unwrap();
        assert_eq!(v["ok"], false, "remove={remove}: {v}");
    }
}
