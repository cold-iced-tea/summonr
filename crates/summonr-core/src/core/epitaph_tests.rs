//! Epitaphs are written when runs end, chained, and hold no contents.
use super::test_home::{repo, Home};
use super::*;

const ZEROS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// (seq, run, link, body, sig, hash) for every epitaph, in chain order.
pub(super) fn epitaphs(core: &Core) -> Vec<(i64, String, String, String, String, String)> {
    let db = core.db.lock().unwrap();
    let mut q = db.prepare("SELECT seq, run, link, body, sig, hash FROM epitaphs ORDER BY seq").unwrap();
    let rows = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
        .unwrap();
    rows.collect::<Result<Vec<_>, _>>().unwrap()
}

fn receipt(h: &Home, text: &str) -> String {
    let done = h.run(json!({"target": "total-receipt", "args": {"text": text}}));
    done["id"].as_str().unwrap().to_string()
}

fn home() -> Home {
    let h = Home::new("");
    h.inscribe(&repo("tests/fixtures/rituals/total-receipt.yaml"), false);
    h
}

#[test]
fn every_run_gets_one_epitaph() {
    let h = home();
    let id = receipt(&h, r#"{"amounts_minor":[1,2]}"#);
    let all = epitaphs(&h.core);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].1, id);
    let body: Value = serde_json::from_str(&all[0].3).unwrap();
    assert_eq!(body["outcome"], "returned");
    assert_eq!(body["ritual"]["name"], "total-receipt");
    assert_eq!(body["run"], id.as_str());
    assert!(body["fingerprints"]["events"]["count"].as_i64().unwrap() > 0);
}

#[test]
fn epitaph_verifies_with_core_key() {
    let h = home();
    receipt(&h, r#"{"amounts_minor":[1]}"#);
    let (_, _, link, body, sig, hash) = epitaphs(&h.core).remove(0);
    let parsed = crate::epitaph::check_link(&link, &sig, &h.core.key.public()).unwrap();
    crate::epitaph::check_body(&parsed, &body).unwrap();
    assert_eq!(hash, crate::epitaph::hash(&link));
}

#[test]
fn chain_links_in_order() {
    let h = home();
    for n in 1..=3 {
        receipt(&h, &format!(r#"{{"amounts_minor":[{n}]}}"#));
    }
    let all = epitaphs(&h.core);
    assert_eq!(all.iter().map(|e| e.0).collect::<Vec<_>>(), [1, 2, 3]);
    let prevs: Vec<String> = all
        .iter()
        .map(|e| serde_json::from_str::<Value>(&e.2).unwrap()["prev"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(prevs[0], ZEROS);
    assert_eq!(prevs[1], all[0].5);
    assert_eq!(prevs[2], all[1].5);
}

#[test]
fn children_are_listed_by_parent() {
    let (h, _mail) = Home::triage();
    let done = h.run(json!({"target":"inbox-triage","model":"mock/keyword","args":{"count":1,"apply":false}}));
    let parent = done["id"].as_str().unwrap().to_string();
    let all = epitaphs(&h.core);
    let parent_body: Value = serde_json::from_str(&all.iter().find(|e| e.1 == parent).unwrap().3).unwrap();
    let child_hashes: Vec<String> = all.iter().filter(|e| e.1 != parent).map(|e| e.5.clone()).collect();
    assert!(!child_hashes.is_empty(), "inbox-triage runs a child ritual");
    assert_eq!(parent_body["children"], json!(child_hashes));
    let parent_seq = all.iter().find(|e| e.1 == parent).unwrap().0;
    assert!(all.iter().filter(|e| e.1 != parent).all(|e| e.0 < parent_seq), "children end first");
}

#[test]
fn epitaph_holds_no_contents() {
    let h = home();
    receipt(&h, r#"{"amounts_minor":[1],"note":"MARKER-7f3a"}"#);
    for e in epitaphs(&h.core) {
        assert!(!e.2.contains("MARKER-7f3a") && !e.3.contains("MARKER-7f3a"), "contents leaked into an epitaph");
    }
}

#[test]
fn interrupted_runs_get_epitaphs_and_large_batches_stay_small() {
    let root = crate::store::test_support::TempDir::new("summonr-epitaph-recover");
    let p = Paths { runtime: root.join("run"), state: root.join("state"), config: root.join("config") };
    drop(Core::open(p.clone()).unwrap());
    {
        // A run the core was in the middle of, with a thousand events.
        let db = rusqlite::Connection::open(p.db()).unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, started, inputs, essence) VALUES ('s-big', 'r', 1, 'h', 'running', 1, '{}', '{}')",
            [],
        )
        .unwrap();
        for seq in 1..=1000 {
            db.execute(
                "INSERT INTO events (summon, seq, ts, kind, text, data) VALUES ('s-big', ?1, 1, 'op', 'x', '{\"n\":1}')",
                params![seq],
            )
            .unwrap();
        }
    }
    let c = Core::open(p.clone()).unwrap();
    let all = epitaphs(&c);
    assert_eq!(all.len(), 1);
    let body: Value = serde_json::from_str(&all[0].3).unwrap();
    assert_eq!(body["outcome"], "interrupted");
    assert_eq!(body["fingerprints"]["events"]["count"], 1001, "a thousand events plus the recovery's end");
    assert!(all[0].3.len() < 4096, "body is {} bytes", all[0].3.len());
    drop(c);
}

// ------------------------------------------------------------------ verify

fn four_runs() -> (Home, Vec<String>) {
    let h = home();
    let ids = (1..=4).map(|n| receipt(&h, &format!(r#"{{"amounts_minor":[{n}]}}"#))).collect();
    (h, ids)
}

fn problem_seq(h: &Home) -> i64 {
    let v = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(v["ok"], false, "{v}");
    v["problem"]["seq"].as_i64().unwrap()
}

fn exec(h: &Home, sql: &str) {
    h.core.db.lock().unwrap().execute_batch(sql).unwrap();
}

#[test]
fn chain_verify_ok_on_an_honest_chain() {
    let (h, _) = four_runs();
    let v = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["checked"], 4);
    assert_eq!(v["not_checkable"], json!([]));
}

#[test]
fn altered_link_is_caught() {
    let (h, _) = four_runs();
    exec(&h, "UPDATE epitaphs SET link = replace(link, '\"chain\":1', '\"chain\":1 ') WHERE seq = 3");
    assert_eq!(problem_seq(&h), 3);
}

#[test]
fn deleted_middle_epitaph_is_caught() {
    let (h, _) = four_runs();
    exec(&h, "DELETE FROM epitaphs WHERE seq = 2");
    assert_eq!(problem_seq(&h), 2);
}

#[test]
fn reordered_epitaphs_are_caught() {
    let (h, _) = four_runs();
    exec(&h, "UPDATE epitaphs SET seq = 99 WHERE seq = 2; UPDATE epitaphs SET seq = 2 WHERE seq = 3; UPDATE epitaphs SET seq = 3 WHERE seq = 99;");
    assert_eq!(problem_seq(&h), 2);
}

#[test]
fn edited_elegy_event_is_caught() {
    let (h, ids) = four_runs();
    exec(&h, &format!("UPDATE events SET data = '{{\"edited\":true}}' WHERE summon = '{}' AND seq = 1", ids[1]));
    assert_eq!(problem_seq(&h), 2);
}

#[test]
fn deleted_elegy_without_prune_fails_verification() {
    let (h, ids) = four_runs();
    exec(&h, &format!("DELETE FROM events WHERE summon = '{0}'; DELETE FROM summons WHERE id = '{0}';", ids[2]));
    let v = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["not_checkable"], json!([ids[2]]));
    assert_eq!(v["checked"], 4);
}

/// Rewrite the whole chain with the real key, as a dishonest owner could.
fn reseal_all(h: &Home, change_first: impl Fn(&mut Value)) {
    reseal_all_core(&h.core, change_first);
}

pub(super) fn reseal_all_core(core: &Core, change_first: impl Fn(&mut Value)) {
    let rows = epitaphs(core);
    let mut prev = ZEROS.to_string();
    for (i, (seq, run, _, body, _, _)) in rows.iter().enumerate() {
        let mut body: Value = serde_json::from_str(body).unwrap();
        if i == 0 {
            change_first(&mut body);
        }
        let s = crate::epitaph::seal(&core.key, *seq, &prev, &body);
        core.db.lock().unwrap().execute(
            "UPDATE epitaphs SET link=?2, body=?3, sig=?4, hash=?5 WHERE seq=?1",
            params![seq, s.link, s.body, s.sig, s.hash],
        ).unwrap();
        let _ = run;
        prev = s.hash;
    }
}

#[test]
fn old_records_and_epitaphs_keep_their_data_and_verify_with_new_receipts() {
    let h = Home::new("");
    let (name, version) = ("total-receipt", 1);
    let source = std::fs::read_to_string(repo("tests/fixtures/rituals/total-receipt.yaml")).unwrap();
    let def = ritual::parse_file(&source).unwrap();
    let raw_definition = ritual::canonical_value(&def, true).to_string();
    let hash = sha256_hex(raw_definition.as_bytes());
    h.core.db.lock().unwrap().execute(
        "INSERT INTO rituals (name, version, hash, def, created) VALUES (?1, ?2, ?3, ?4, 0)",
        params![name, version, hash, raw_definition],
    ).unwrap();

    let old = receipt(&h, r#"{"amounts_minor":[1,2]}"#);
    h.core.db.lock().unwrap().execute(
        "UPDATE epitaph_salts SET part='essence' WHERE run=?1 AND part='mana'",
        [&old],
    ).unwrap();
    reseal_all(&h, |body| {
        let fields = body["fingerprints"].as_object_mut().unwrap();
        let fingerprint = fields.remove("mana").unwrap();
        fields.insert("essence".into(), fingerprint);
    });
    let signed_old = epitaphs(&h.core).remove(0);
    let new = receipt(&h, r#"{"amounts_minor":[3]}"#);

    let old_record = h.call("get", json!({"summon":old})).unwrap();
    assert_eq!(old_record["hash"], hash);
    assert_eq!(old_record["mana"]["requests"], 0);
    let check = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(check["ok"], true, "{check}");
    assert_eq!(check["checked"], 2, "{check}");
    for (run, part) in [(&old, "essence"), (&new, "mana")] {
        let result = h.call("epitaph_reveal", json!({"run":run,"part":part})).unwrap();
        let body: Value = serde_json::from_str(result["epitaph"]["body"].as_str().unwrap()).unwrap();
        crate::epitaph::verify_reveal(&body, &result["reveal"]).unwrap();
    }
    assert_eq!(epitaphs(&h.core).remove(0), signed_old);
}

#[test]
fn mark_survives_appends_and_fails_after_rewrite() {
    let (h, _) = four_runs();
    let head = h.call("chain_head", json!({})).unwrap();
    let mark = crate::epitaph::mark(2, epitaphs(&h.core)[1].5.as_str());
    assert_eq!(head["seq"], 4);
    receipt(&h, r#"{"amounts_minor":[9]}"#);
    let ok = h.call("chain_verify", json!({"mark": mark})).unwrap();
    assert_eq!(ok["mark"]["added_since"], 3, "{ok}");
    // Every epitaph re-signed after editing the first: the chain itself verifies...
    reseal_all(&h, |b| b["outcome"] = json!("failed"));
    let v = h.call("chain_verify", json!({"mark": mark})).unwrap();
    // ...but the mark shared earlier no longer matches.
    assert_eq!(v["ok"], false, "{v}");
    assert!(v["mark"]["error"].as_str().unwrap().contains("seq 2"), "{v}");
}

#[test]
fn reveal_verifies_and_changed_value_fails() {
    let (h, ids) = four_runs();
    for part in ["inputs", "mana", "event:2"] {
        let r = h.call("epitaph_reveal", json!({"run": ids[0], "part": part})).unwrap();
        let e = &r["epitaph"];
        let link = crate::epitaph::check_link(e["link"].as_str().unwrap(), e["sig"].as_str().unwrap(), &h.core.key.public()).unwrap();
        let body = crate::epitaph::check_body(&link, e["body"].as_str().unwrap()).unwrap();
        crate::epitaph::verify_reveal(&body, &r["reveal"]).unwrap();
        let mut forged = r["reveal"].clone();
        forged["bytes"] = json!("{\"amounts_minor\":[999]}");
        assert!(crate::epitaph::verify_reveal(&body, &forged).is_err(), "{part}");
        let mut wrong_salt = r["reveal"].clone();
        wrong_salt["salt"] = json!("00".repeat(16));
        assert!(crate::epitaph::verify_reveal(&body, &wrong_salt).is_err(), "{part}");
    }
}

#[test]
fn export_verifies_offline_with_only_the_key() {
    let (h, _) = four_runs();
    let export = h.call("epitaph_export", json!({"from": 1, "to": 4})).unwrap();
    assert_eq!(crate::epitaph::verify_export(&export, &h.core.key.public()), Ok(4));
    assert_eq!(crate::epitaph::verify_export(&export, &crate::keys::generate().public()).unwrap_err().0, 1);
    let mut cut = export.clone();
    cut["epitaphs"].as_array_mut().unwrap().remove(1);
    assert_eq!(crate::epitaph::verify_export(&cut, &h.core.key.public()).unwrap_err().0, 2, "the missing epitaph is named");
    let mark = crate::epitaph::mark(2, epitaphs(&h.core)[1].5.as_str());
    assert_eq!(crate::epitaph::verify_mark(&export, &crate::epitaph::parse_mark(&mark).unwrap()), Ok(2));
}

#[test]
fn epitaph_get_shows_one_run() {
    let (h, ids) = four_runs();
    let e = h.call("epitaph_get", json!({"run": ids[3]})).unwrap();
    assert_eq!(e["seq"], 4);
    assert_eq!(e["verifies"], true);
    assert_eq!(e["core_key"], h.core.key.public().text());
    assert_eq!(h.call("epitaph_get", json!({"run": "s-none"})).unwrap_err().exit, 3);
}

// ------------------------------------------------------ final-review fixes

#[test]
fn a_null_piece_written_later_is_caught() {
    let (h, ids) = four_runs();
    exec(&h, &format!("UPDATE summons SET error = 'forged failure' WHERE id = '{}'", ids[1]));
    assert_eq!(problem_seq(&h), 2);
}

#[test]
fn the_runs_recorded_claims_must_match_its_epitaph() {
    for (field, value) in [("outcome", "'failed'"), ("ritual", "'other'"), ("version", "99"), ("ended", "1"), ("familiar", "'familiar:x'")] {
        let (h, ids) = four_runs();
        exec(&h, &format!("UPDATE summons SET {field} = {value} WHERE id = '{}'", ids[2]));
        assert_eq!(problem_seq(&h), 3, "{field}");
    }
}

#[test]
fn relabelling_an_epitaphs_run_is_caught() {
    let (h, ids) = four_runs();
    exec(&h, &format!("UPDATE epitaphs SET run = 'nope' WHERE seq = 2; UPDATE summons SET result = '{{}}' WHERE id = '{}'", ids[1]));
    assert_eq!(problem_seq(&h), 2);
}

#[test]
fn deleting_every_event_of_a_present_run_is_tampering() {
    let (h, ids) = four_runs();
    exec(&h, &format!("DELETE FROM events WHERE summon = '{}'", ids[1]));
    assert_eq!(problem_seq(&h), 2);
}

#[test]
fn a_malformed_salt_is_a_problem_not_a_crash() {
    let (h, ids) = four_runs();
    exec(&h, &format!("UPDATE epitaph_salts SET salt = 'ab' WHERE run = '{}' AND part = 'inputs'", ids[0]));
    assert_eq!(problem_seq(&h), 1);
    assert!(h.call("chain_head", json!({})).is_ok(), "the core keeps working");
}

#[test]
fn child_epitaphs_record_who_asked_for_the_root() {
    let (h, _mail) = Home::triage();
    let started = h.call("invoke", json!({"target":"inbox-triage","model":"mock/keyword","caller":"agent","args":{"count":1,"apply":false}})).unwrap();
    h.wait_run(started["summon"].as_str().unwrap());
    let all = epitaphs(&h.core);
    assert!(all.len() > 1);
    for e in &all {
        let body: Value = serde_json::from_str(&e.3).unwrap();
        assert_eq!(body["caller"], "agent", "{}", e.1);
    }
    assert_eq!(h.call("chain_verify", json!({})).unwrap()["ok"], true);
}

#[test]
fn an_event_reveal_binds_its_number() {
    let (h, ids) = four_runs();
    let r = h.call("epitaph_reveal", json!({"run": ids[0], "part": "event:2"})).unwrap();
    let e = &r["epitaph"];
    let link = crate::epitaph::check_link(e["link"].as_str().unwrap(), e["sig"].as_str().unwrap(), &h.core.key.public()).unwrap();
    let body = crate::epitaph::check_body(&link, e["body"].as_str().unwrap()).unwrap();
    // Relabel: claim event 2's bytes are event 3, swapping the labels on their fingerprints.
    let mut relabelled = r["reveal"].clone();
    relabelled["part"] = json!("event:3");
    // Keep the fingerprints in order (so the root still matches) and swap only their labels.
    let fps = relabelled["fps"].as_array_mut().unwrap();
    fps[1]["seq"] = json!(3);
    fps[2]["seq"] = json!(2);
    assert!(crate::epitaph::verify_reveal(&body, &relabelled).is_err());
}

#[test]
fn a_recovered_parent_lists_its_recovered_children() {
    let root = crate::store::test_support::TempDir::new("summonr-epitaph-tree");
    let p = Paths { runtime: root.join("run"), state: root.join("state"), config: root.join("config") };
    drop(Core::open(p.clone()).unwrap());
    {
        // A parent inserted before its child, both cut off by a crash.
        let db = rusqlite::Connection::open(p.db()).unwrap();
        db.execute_batch(
            "INSERT INTO summons (id, ritual, version, hash, status, started, inputs, essence) VALUES ('s-a-parent', 'r', 1, 'h', 'running', 1, '{}', '{}');
             INSERT INTO summons (id, parent, ritual, version, hash, status, started, inputs, essence) VALUES ('s-b-child', 's-a-parent', 'c', 1, 'h', 'running', 2, '{}', '{}');",
        )
        .unwrap();
    }
    let c = Core::open(p.clone()).unwrap();
    let all = epitaphs(&c);
    let child = all.iter().find(|e| e.1 == "s-b-child").unwrap().clone();
    let parent = all.iter().find(|e| e.1 == "s-a-parent").unwrap().clone();
    let body: Value = serde_json::from_str(&parent.3).unwrap();
    assert_eq!(body["children"], json!([child.5]), "the child is sealed first and listed");
    assert!(child.0 < parent.0);
    drop(c);
}

#[test]
fn a_marks_count_comes_from_signed_positions() {
    let (h, _) = four_runs();
    let mut export = h.call("epitaph_export", json!({"from": 1, "to": 4})).unwrap();
    // Relabel the unsigned positions in the file.
    for e in export["epitaphs"].as_array_mut().unwrap() {
        e["seq"] = json!(e["seq"].as_i64().unwrap() + 100);
    }
    let mark = crate::epitaph::parse_mark(&crate::epitaph::mark(2, epitaphs(&h.core)[1].5.as_str())).unwrap();
    assert_eq!(crate::epitaph::verify_mark(&export, &mark), Ok(2));
}

#[test]
fn post_run_petition_decisions_are_sealed_in_the_epitaph_chain() {
    let h = Home::new("");
    let dir = h.root.join("files");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    h.inscribe_def(json!({
        "ritual": "held-move",
        "reagents": {"file": {"select": ["write_text"]}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "steps": [{
            "id": "m",
            "operation": "file.write_text",
            "arguments": {"root": root, "path": "note.txt", "text": "hi"},
            "hold": true
        }]
    }), false);
    h.call("grant", json!({"ritual": "held-move", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}})).unwrap();
    let run = h.run(json!({"target": "held-move", "args": {}}));
    assert_eq!(run["outcome"], "held");
    let before = epitaphs(&h.core);
    assert_eq!(before.len(), 1);

    let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid = pending[0]["id"].as_str().unwrap().to_string();
    h.call("petition_decide", json!({"ids": [pid], "permit": true})).unwrap();

    let after = epitaphs(&h.core);
    assert_eq!(after.len(), 2);
    assert_eq!(after[1].1, format!("petition:{pid}"));
    let verify = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(verify["ok"], true, "{verify}");

    // chain_verify uses a separate WAL reader, so changes must be committed.
    for field in [
        "operation",
        "digest",
        "unbound",
        "held_by",
        "evidence_digests",
        "arguments",
    ] {
        let previous: rusqlite::types::Value = h
            .core
            .db
            .lock()
            .unwrap()
            .query_row(
                &format!("SELECT {field} FROM petitions WHERE id=?1"),
                [&pid],
                |r| r.get(0),
            )
            .unwrap();
        let update = format!("UPDATE petitions SET {field}=?1 WHERE id=?2");
        h.core
            .db
            .lock()
            .unwrap()
            .execute(&update, params![1, pid])
            .unwrap();
        let check = h.call("chain_verify", json!({})).unwrap();
        h.core
            .db
            .lock()
            .unwrap()
            .execute(&update, params![previous, pid])
            .unwrap();
        assert_eq!(check["ok"], false, "{field}");
        assert_eq!(h.call("chain_verify", json!({})).unwrap()["ok"], true);
    }
    // Tampering with the stored petition status is caught by chain_verify.
    h.core.db.lock().unwrap().execute(
        "UPDATE petitions SET status='denied' WHERE id=?1",
        rusqlite::params![pid],
    ).unwrap();
    let tampered = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(tampered["ok"], false, "{tampered}");
    assert_eq!(tampered["problem"]["seq"], 2);
}

#[test]
fn merkle_inclusion_proofs_verify_and_detect_tampering() {
    let (h, runs) = four_runs();
    let head = h.call("chain_head", json!({})).unwrap();
    let root = head["merkle_root"].as_str().unwrap();
    assert_eq!(head["count"], 4);

    for run in &runs {
        let p = h.call("epitaph_prove", json!({"run": run})).unwrap();
        let leaf = p["leaf_hash"].as_str().unwrap();
        let proof: Vec<crate::epitaph::MerkleStep> =
            serde_json::from_value(p["proof"].clone()).unwrap();
        assert!(crate::epitaph::verify_merkle_proof(leaf, root, &proof));
        assert!(!crate::epitaph::verify_merkle_proof(
            "0000000000000000000000000000000000000000000000000000000000000000",
            root,
            &proof
        ));
    }
}

#[test]
fn brief_wait_and_get_drop_the_bulk_but_keep_the_result() {
    let (h, _mail) = Home::triage();
    let started = h.call("invoke", json!({"target":"inbox-triage","model":"mock/keyword","args":{"count":1,"apply":false}})).unwrap();
    let full = h.wait_run(started["summon"].as_str().unwrap());
    assert!(full.get("effects").is_some());
    for brief in [
        h.call("wait", json!({"summon": started["summon"], "timeout_ms": 10000, "brief": true})).unwrap(),
        h.call("get", json!({"summon": started["summon"], "brief": true})).unwrap(),
    ] {
        assert_eq!(brief["id"], full["id"]);
        assert_eq!(brief["outcome"], full["outcome"]);
        assert_eq!(brief["result"], full["result"]);
        assert_eq!(brief["requests"], full["requests"]);
        assert!(brief.get("effects").is_none(), "{brief}");
        assert!(brief.get("children").is_some(), "child run ids are listed");
    }
}

#[test]
fn chain_verification_can_finish_while_the_writer_connection_is_locked() {
    let (h, _) = four_runs();
    let c = h.core.clone();
    let hold = h.core.db.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        tx.send(c.dispatch("chain_verify", json!({}))).unwrap();
    });
    let verified = rx.recv_timeout(Duration::from_secs(2));
    drop(hold);
    worker.join().unwrap();
    assert_eq!(verified.expect("verification used the writer mutex").unwrap()["ok"], true);
}

#[test]
fn a_retained_mark_identifies_tail_loss_that_local_verification_cannot() {
    let (h, _) = four_runs();
    let rows = epitaphs(&h.core);
    let (seq, _, _, _, _, hash) = rows.last().unwrap();
    let mark = crate::epitaph::mark(*seq, hash);
    exec(&h, &format!("DELETE FROM epitaphs WHERE seq={seq}"));
    let local = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(local["ok"], true, "{local}");
    let anchored = h.call("chain_verify", json!({"mark":mark})).unwrap();
    assert_eq!(anchored["ok"], false, "{anchored}");
}

#[test]
fn epitaph_and_subscribe_accept_unique_prefix_and_refuse_ambiguity() {
    let (h, ids) = four_runs();
    let full = &ids[0];
    let pref_s = &full[..10];
    let pref_hex = &full[2..10];

    // epitaph_get, epitaph_reveal, and epitaph_prove accept unique 8+ hex prefixes (with or without `s-`).
    let got = h.call("epitaph_get", json!({"run": pref_s})).unwrap();
    assert_eq!(got["run"], *full);
    let got2 = h.call("epitaph_get", json!({"run": pref_hex})).unwrap();
    assert_eq!(got2["run"], *full);

    let rev = h.call("epitaph_reveal", json!({"run": pref_hex, "part": "inputs"})).unwrap();
    assert_eq!(rev["epitaph"]["run"], *full);
    assert_eq!(rev["reveal"]["run"], *full);

    let proof = h.call("epitaph_prove", json!({"run": pref_s})).unwrap();
    assert_eq!(proof["run"], *full);

    // serve_subscribe resolves unique prefix and streams backlog events for the full summon ID.
    let (mut client_end, mut server_end) = std::os::unix::net::UnixStream::pair().unwrap();
    client_end.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let core_for_sub = h.core.clone();
    let pref_owned = pref_hex.to_string();
    let sub_thread = std::thread::spawn(move || {
        core_for_sub.serve_subscribe(
            &mut server_end,
            json!(1),
            &json!({"summon": pref_owned, "after": 0, "slim": true}),
        );
    });
    let ack = crate::rpc::read_frame(&mut client_end).unwrap().unwrap();
    assert_eq!(ack["result"]["subscribed"], true, "{ack}");
    let ev = crate::rpc::read_frame(&mut client_end).unwrap().unwrap();
    assert_eq!(ev["params"]["summon"], *full, "{ev}");
    drop(client_end);
    sub_thread.join().unwrap();

    // Ambiguous prefix is refused on epitaph_get, epitaph_prove, and serve_subscribe.
    exec(
        &h,
        "INSERT INTO epitaphs (seq, run, link, body, sig, hash) VALUES
           (901, 's-deadbeef000000000000000000000001', '{}', '{}', '', 'h1'),
           (902, 's-deadbeef000000000000000000000002', '{}', '{}', '', 'h2');
         INSERT INTO summons (id, ritual, version, hash, model, status, outcome, started, ended, done, total, requests, tokens, inputs, essence) VALUES
           ('s-deadbeef000000000000000000000001', 'r', 1, 'h', 'mock/keyword', 'ended', 'returned', 1, 2, 1, 1, 0, 0, '{}', '{}'),
           ('s-deadbeef000000000000000000000002', 'r', 1, 'h', 'mock/keyword', 'ended', 'returned', 1, 2, 1, 1, 0, 0, '{}', '{}');",
    );
    let err = h.call("epitaph_get", json!({"run": "deadbeef"})).unwrap_err();
    assert_eq!(err.code, "invalid_input", "{err:?}");
    assert!(err.message.contains("s-deadbeef000000000000000000000001"));
    assert!(err.message.contains("s-deadbeef000000000000000000000002"));

    let err = h.call("epitaph_prove", json!({"run": "s-deadbeef"})).unwrap_err();
    assert_eq!(err.code, "invalid_input", "{err:?}");

    let (mut client_end, mut server_end) = std::os::unix::net::UnixStream::pair().unwrap();
    client_end.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let core_for_sub = h.core.clone();
    let sub_thread = std::thread::spawn(move || {
        core_for_sub.serve_subscribe(
            &mut server_end,
            json!(2),
            &json!({"summon": "deadbeef", "after": 0, "slim": true}),
        );
    });
    let reply = crate::rpc::read_frame(&mut client_end).unwrap().unwrap();
    assert_eq!(reply["error"]["data"]["code"], "invalid_input", "{reply}");
    assert!(reply["error"]["message"].as_str().unwrap_or("").contains("s-deadbeef000000000000000000000001"));
    drop(client_end);
    sub_thread.join().unwrap();
}

#[test]
fn w07_epitaphs_anchor_audit_log_head_and_detect_resigned_audit_deletion() {
    let h = Home::new("");
    h.inscribe_pure("pure-w07");
    // Run 1 seals epitaph #1 anchoring audit_log after inscribe.
    let s1 = h.call("invoke", json!({"target": "pure-w07", "cwd": "/"})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&s1);
    // Add an audit mutation between runs (e.g., familiar_add), then run 2.
    let fam = crate::keys::generate();
    h.call("familiar_add", json!({"name": "scout", "key": fam.public().text()})).unwrap();
    let s2 = h.call("invoke", json!({"target": "pure-w07", "cwd": "/"})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&s2);

    // Honest chain + offline evidence bundle verify cleanly.
    let v_ok = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(v_ok["ok"], true, "{v_ok}");
    let ep2 = h.call("epitaph_get", json!({"run": s2})).unwrap();
    let ep2_body: Value = serde_json::from_str(ep2["body"].as_str().unwrap()).unwrap();
    assert_eq!(ep2_body["v"], 2);
    let anchored_seq = ep2_body["audit_head"]["seq"].as_i64().unwrap();
    assert!(anchored_seq >= 2, "expected anchored audit seq >= 2, got {ep2_body}");

    let bundle_path = h.root.join("w07.bundle.json");
    h.call("audit_export", json!({"file": bundle_path})).unwrap();
    let bv = super::audit::verify_evidence_bundle(
        bundle_path.to_str().unwrap(),
        &h.core.key.public(),
    )
    .unwrap();
    assert_eq!(bv["ok"], true, "{bv}");

    // Simulate a key-holding attacker deleting the middle `familiar.add` audit_log row
    // and re-signing every remaining audit_log entry with the core's own Ed25519 key.
    {
        let db = h.core.db.lock().unwrap();
        let rows: Vec<(i64, String, String, String, String, String)> = {
            let mut st = db
                .prepare("SELECT ts, actor, action, target, outcome, detail FROM audit_log WHERE action != 'familiar.add' ORDER BY seq")
                .unwrap();
            st.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
        };
        db.execute("DROP TRIGGER IF EXISTS audit_log_no_delete", []).unwrap();
        db.execute("DELETE FROM audit_log", []).unwrap();
        let mut prev = super::epitaphs::ZEROS.to_string();
        for (i, (ts, actor, action, target, outcome, detail_s)) in rows.into_iter().enumerate() {
            let seq = (i + 1) as i64;
            let detail: Value = serde_json::from_str(&detail_s).unwrap_or(Value::Null);
            let payload = crate::util::canonical_json(&json!({
                "v": 1, "seq": seq, "prev": prev, "ts": ts,
                "actor": actor, "action": action, "target": target,
                "outcome": outcome, "detail": detail,
            }));
            let hash = crate::util::sha256_hex(payload.as_bytes());
            let sig = base64::Engine::encode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                h.core.key.sign(super::audit::AUDIT_DOMAIN, payload.as_bytes()),
            );
            db.execute(
                "INSERT INTO audit_log (seq, ts, actor, action, target, outcome, detail, prev_hash, hash, sig)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![seq, ts, actor, action, target, outcome, detail_s, prev, hash, sig],
            )
            .unwrap();
            prev = hash;
        }
    }

    // audit_log alone looks self-consistent, but chain_verify catches the mismatch against epitaph #2!
    assert_eq!(h.call("audit_verify", json!({})).unwrap()["ok"], true);
    let v_bad = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(v_bad["ok"], false, "chain_verify must fail when anchored audit_log was rewritten: {v_bad}");
    assert!(
        v_bad["problem"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("audit_log"),
        "{v_bad}"
    );
}

#[test]
fn w10_chain_verify_distinguishes_logged_prune_from_unexplained_deletion() {
    let h = Home::new("");
    h.inscribe_pure("pure-w10");
    let s1 = h.call("invoke", json!({"target": "pure-w10", "cwd": "/"})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&s1);
    let s2 = h.call("invoke", json!({"target": "pure-w10", "cwd": "/"})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&s2);

    // Push s1 back in time so days=1 prunes ONLY s1, leaving s2.
    {
        let db = h.core.db.lock().unwrap();
        db.execute("UPDATE summons SET ended = 1000 WHERE id=?1", params![s1]).unwrap();
    }
    let pruned = h.call("audit_prune", json!({"days": 1})).unwrap();
    assert_eq!(pruned["pruned"], 1, "{pruned}");

    // Manually delete s2 without logging an elegy.pruned entry.
    {
        let db = h.core.db.lock().unwrap();
        db.execute("DELETE FROM events WHERE summon=?1", params![s2]).unwrap();
        db.execute("DELETE FROM summons WHERE id=?1", params![s2]).unwrap();
    }

    let cv = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(cv["ok"], false, "{cv}");
    assert_eq!(cv["pruned"], json!([s1]), "{cv}");
    assert_eq!(cv["unexplained_missing"], json!([s2]), "{cv}");
    assert_eq!(cv["not_checkable"].as_array().unwrap().len(), 2, "{cv}");
}

#[test]
fn legacy_decisions_survive_v19_upgrade_and_match_fresh_columns() {
    fn columns(h: &Home) -> Vec<(String, String, bool)> {
        let db = h.core.db.lock().unwrap();
        let mut q = db
            .prepare("SELECT name,type,[notnull] FROM pragma_table_info('petitions') ORDER BY name")
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
    let fresh = columns(&Home::new(""));
    for migrated in [false, true] {
        let h = Home::new("");
        if migrated {
            exec(
                &h,
                "ALTER TABLE petitions DROP COLUMN evidence_digests; PRAGMA user_version=19;",
            );
        }
        let mut prev = ZEROS.to_string();
        for v in [1, 2] {
            let pid = format!("p-{v}");
            let run = format!("petition:{pid}");
            let mut payload =
                json!({"id":pid,"summon":"s","status":"denied","decided":42,"result":{}});
            let mut body = json!({"v":v,"kind":"petition","run":run,"petition":pid,"summon":"s","status":"denied","decided":42});
            if v == 2 {
                payload["decided_by"] = json!("owner");
                body["decided_by"] = json!("owner");
                body["audit_head"] = json!({"seq":0,"hash":ZEROS});
            }
            let fp = crate::epitaph::fingerprint(&[0; 16], payload.to_string().as_bytes());
            body["fingerprint"] = json!(fp);
            let signed = crate::epitaph::seal(&h.core.key, v, &prev, &body);
            let db = h.core.db.lock().unwrap();
            db.execute("INSERT INTO petitions(id,summon,ritual,step,operation,effect,arguments,selection,because,status,created,decided,decided_by,result) VALUES (?1,'s','r','w','file.write_text','write','{}','[]','{}','denied',1,42,'owner','{}')",[&pid]).unwrap();
            db.execute(
                "INSERT INTO epitaph_salts(run,part,salt,fp) VALUES (?1,'decision',?2,?3)",
                params![run, "00".repeat(16), fp],
            )
            .unwrap();
            db.execute(
                "INSERT INTO epitaphs(seq,run,link,body,sig,hash) VALUES (?1,?2,?3,?4,?5,?6)",
                params![v, run, signed.link, signed.body, signed.sig, signed.hash],
            )
            .unwrap();
            prev = signed.hash;
        }
        let h = h.restart();
        let verify = h.call("chain_verify", json!({})).unwrap();
        assert_eq!(verify["ok"], true, "{verify}");
        assert_eq!(verify["checked"], 2);
        assert_eq!(columns(&h), fresh);
        assert_eq!(
            h.call("petitions", json!({"status":"all"}))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}

#[test]
fn concurrent_finishes_verify_both_audit_anchors() {
    let h = home();
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| receipt(&h, r#"{"amounts_minor":[1,2]}"#));
        }
    });
    assert_eq!(epitaphs(&h.core).len(), 6);
    for method in ["audit_verify", "chain_verify"] {
        let report = h.call(method, json!({})).unwrap();
        assert_eq!(report["ok"], true, "{report}");
    }
}

#[test]
fn idle_subscription_releases_disconnected_client() {
    let h = Home::new("");
    let (mut client, mut server) = std::os::unix::net::UnixStream::pair().unwrap();
    let core = h.core.clone();
    let (done, finished) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        core.serve_subscribe(&mut server, json!(1), &json!({}));
        done.send(()).unwrap();
    });
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let ack = crate::rpc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(ack["result"]["subscribed"], true);
    drop(client);
    let closed = finished.recv_timeout(Duration::from_secs(2));
    if closed.is_err() {
        h.core.event_subs.lock().unwrap().clear();
    }
    worker.join().unwrap();
    assert!(h.core.event_subs.lock().unwrap().is_empty());
    assert!(
        closed.is_ok(),
        "idle subscription still running after peer closed"
    );
}

// ------------------------------------------- epitaphs written before Wave 3

/// The pre-Wave-3 (scheme 1) events root, exactly as 3330490 computed it:
/// no length framing.
fn pre_wave3_events_root(fps: &[String]) -> String {
    let mut m = b"summonr-events-v1\0".to_vec();
    for fp in fps {
        m.extend_from_slice(fp.as_bytes());
    }
    crate::util::sha256_hex(&m)
}

/// The pre-Wave-3 (scheme 1) Merkle root, exactly as 3330490 computed it.
fn pre_wave3_merkle_root(hashes: &[String]) -> String {
    if hashes.is_empty() {
        return ZEROS.to_string();
    }
    let h = |parts: &[&str]| {
        let mut m = Vec::new();
        for p in parts {
            m.extend_from_slice(p.as_bytes());
        }
        crate::util::sha256_hex(&m)
    };
    let mut layer: Vec<String> = hashes.iter().map(|x| h(&["summonr-merkle-leaf-v1\0", x])).collect();
    while layer.len() > 1 {
        layer = layer
            .chunks(2)
            .map(|p| if p.len() == 2 { h(&["summonr-merkle-node-v1\0", &p[0], &p[1]]) } else { p[0].clone() })
            .collect();
    }
    layer.pop().unwrap()
}

/// Rewrite every run epitaph the way a pre-Wave-3 core wrote it (no
/// `hash_scheme`, an unframed events root), re-sealed in order with the
/// core's own key, as an upgraded database holds them.
fn rewrite_chain_as_pre_wave3(h: &Home) {
    let rows = epitaphs(&h.core);
    let mut prev = ZEROS.to_string();
    for (seq, run, _, body, _, _) in rows {
        let mut body: Value = serde_json::from_str(&body).unwrap();
        body.as_object_mut().unwrap().remove("hash_scheme");
        let fps: Vec<String> = {
            let db = h.core.db.lock().unwrap();
            let mut q = db
                .prepare("SELECT fp FROM epitaph_salts WHERE run=?1 AND part LIKE 'event:%' ORDER BY CAST(substr(part, 7) AS INTEGER)")
                .unwrap();
            let rows = q.query_map(params![run], |r| r.get::<_, String>(0)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(body["fingerprints"]["events"]["count"], fps.len());
        body["fingerprints"]["events"]["root"] = json!(pre_wave3_events_root(&fps));
        let sealed = crate::epitaph::seal(&h.core.key, seq, &prev, &body);
        h.core
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE epitaphs SET link=?2, body=?3, sig=?4, hash=?5 WHERE seq=?1",
                params![seq, sealed.link, sealed.body, sealed.sig, sealed.hash],
            )
            .unwrap();
        prev = sealed.hash;
    }
}

#[test]
fn p1_pre_wave3_epitaph_chain_still_verifies_and_tampering_is_caught() {
    let (h, ids) = four_runs();
    // An old evidence bundle (no hash_scheme, old Merkle root over the same
    // links) still verifies. It is exported before the chain is rewritten so
    // the audit log's anchors to epitaph hashes stay as they were written.
    let dir = summonr_test_support::TempDir::new("pre-wave3-bundle");
    let file = dir.join("old.bundle.json");
    h.call("audit_export", json!({"file": file.to_str().unwrap()})).unwrap();
    let mut env: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let hashes: Vec<String> = env["bundle"]["epitaphs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["hash"].as_str().unwrap().to_string())
        .collect();
    env["bundle"].as_object_mut().unwrap().remove("hash_scheme");
    env["bundle"]["epitaph_merkle_root"] = json!(pre_wave3_merkle_root(&hashes));
    let canonical = crate::util::canonical_json(&env["bundle"]);
    env["bundle_hash"] = json!(crate::util::sha256_hex(canonical.as_bytes()));
    env["signature"] = json!(base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        h.core.key.sign(super::audit::BUNDLE_DOMAIN, canonical.as_bytes())
    ));
    std::fs::write(&file, serde_json::to_string(&env).unwrap()).unwrap();
    super::audit::verify_evidence_bundle(file.to_str().unwrap(), &h.core.key.public())
        .expect("a pre-Wave-3 evidence bundle verifies");

    rewrite_chain_as_pre_wave3(&h);
    let body: Value = serde_json::from_str(&epitaphs(&h.core)[1].3).unwrap();
    assert!(body.get("hash_scheme").is_none());

    // The upgraded core verifies the old chain with the old rule.
    let v = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(v["ok"], true, "a pre-Wave-3 chain must not read as tampered: {v}");
    assert_eq!(v["checked"], 4);

    // An old elegy reveal of an event still checks against its old epitaph.
    let (kind, data, salt): (String, String, String) = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT e.kind, COALESCE(e.data, ''), s.salt FROM events e JOIN epitaph_salts s
             ON s.run = e.summon AND s.part = 'event:1' WHERE e.summon=?1 AND e.seq=1",
            params![ids[1]],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let fps: Vec<Value> = {
        let db = h.core.db.lock().unwrap();
        let mut q = db
            .prepare("SELECT CAST(substr(part, 7) AS INTEGER), fp FROM epitaph_salts WHERE run=?1 AND part LIKE 'event:%' ORDER BY 1")
            .unwrap();
        let rows = q.query_map(params![ids[1]], |r| Ok(json!({"seq": r.get::<_, i64>(0)?, "fp": r.get::<_, String>(1)?}))).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    };
    let bytes = String::from_utf8(crate::epitaph::event_bytes(1, &kind, &data)).unwrap();
    let reveal = json!({"run": ids[1], "part": "event:1", "salt": salt, "bytes": bytes, "fps": fps});
    crate::epitaph::verify_reveal(&body, &reveal).expect("old reveal verifies");

    // Tampering with an old run's events is still caught.
    exec(&h, &format!("UPDATE events SET data = '{{\"edited\":true}}' WHERE summon = '{}' AND seq = 1", ids[1]));
    assert_eq!(problem_seq(&h), 2);
}

#[test]
fn p1_new_epitaphs_declare_their_hash_scheme_and_unknown_schemes_fail() {
    let (h, _) = four_runs();
    let body: Value = serde_json::from_str(&epitaphs(&h.core)[0].3).unwrap();
    assert_eq!(body["hash_scheme"], crate::epitaph::HASH_SCHEME);
    // A body declaring the current scheme is held to it: the unframed root fails.
    let (h2, _) = four_runs();
    let rows = epitaphs(&h2.core);
    let mut prev = ZEROS.to_string();
    for (seq, run, _, body, _, _) in rows {
        let mut body: Value = serde_json::from_str(&body).unwrap();
        if seq == 3 {
            let fps: Vec<String> = {
                let db = h2.core.db.lock().unwrap();
                let mut q = db.prepare("SELECT fp FROM epitaph_salts WHERE run=?1 AND part LIKE 'event:%' ORDER BY CAST(substr(part, 7) AS INTEGER)").unwrap();
                let rows = q.query_map(params![run], |r| r.get::<_, String>(0)).unwrap();
                rows.collect::<Result<Vec<_>, _>>().unwrap()
            };
            body["fingerprints"]["events"]["root"] = json!(pre_wave3_events_root(&fps));
        }
        if seq == 4 {
            body["hash_scheme"] = json!(99);
        }
        let sealed = crate::epitaph::seal(&h2.core.key, seq, &prev, &body);
        h2.core
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE epitaphs SET link=?2, body=?3, sig=?4, hash=?5 WHERE seq=?1",
                params![seq, sealed.link, sealed.body, sealed.sig, sealed.hash],
            )
            .unwrap();
        prev = sealed.hash;
    }
    assert_eq!(problem_seq(&h2), 3, "scheme 2 bodies must use the framed root");
    let reason = h2.call("chain_verify", json!({})).unwrap()["problem"]["reason"].to_string();
    assert!(reason.contains("events differ"), "{reason}");
}

#[test]
fn p1_merkle_roots_and_proofs_name_their_hash_scheme() {
    let (h, runs) = four_runs();
    let head = h.call("chain_head", json!({})).unwrap();
    assert_eq!(head["hash_scheme"], crate::epitaph::HASH_SCHEME, "{head}");
    let p = h.call("epitaph_prove", json!({"run": runs[0]})).unwrap();
    assert_eq!(p["hash_scheme"], crate::epitaph::HASH_SCHEME, "{p}");
    let ndjson = h.call("audit_export", json!({"format": "ndjson"})).unwrap();
    let manifest: Value =
        serde_json::from_str(ndjson["ndjson"].as_str().unwrap().lines().last().unwrap()).unwrap();
    assert_eq!(manifest["epitaph_hash_scheme"], crate::epitaph::HASH_SCHEME, "{manifest}");
    // An empty chain says it too.
    let empty = Home::new("");
    assert_eq!(empty.call("chain_head", json!({})).unwrap()["hash_scheme"], crate::epitaph::HASH_SCHEME);
}

#[test]
fn p1_a_run_id_never_stops_its_epitaph_or_the_core() {
    // The seal used to error on a foil marker in the run id, which latched a
    // storage error and stopped the core. No id decides whether a run is sealed.
    let h = Home::new("");
    let mut db = h.core.db.lock().unwrap();
    let tx = db.transaction().unwrap();
    tx.execute(
        "INSERT INTO summons (id, ritual, version, hash, status, outcome, started, ended, requests, tokens, inputs, result)
         VALUES ('s-@foil-sim', 'r', 1, 'h1', 'ended', 'returned', 1000, 1001, 0, 0, '{}', '{}')",
        [],
    )
    .unwrap();
    let sealed = super::epitaphs::write_epitaph(&tx, &h.core.key, "s-@foil-sim").map(|_| ());
    tx.commit().unwrap();
    drop(db);
    sealed.expect("the run is sealed");
    assert_eq!(h.call("chain_verify", json!({})).unwrap()["ok"], true);
}

#[test]
fn r2_foil_shaped_run_id_seals_through_seal_summon_end_tx_and_core_stays_healthy() {
    // Low A-3: drive a foil-shaped run id through `seal_summon_end_tx` (not
    // `write_epitaph` directly) and confirm storage_health stays ok and a
    // subsequent invoke succeeds.
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "plain-pure",
            "inputs": {"text": "string"},
            "steps": [{"id": "t", "operation": "data.trim", "arguments": {"text": "${inputs.text}"}}],
            "return": {"out": "${steps.t.output}"}
        }),
        false,
    );
    let mut db = h.core.db.lock().unwrap();
    let tx = db.transaction().unwrap();
    tx.execute(
        "INSERT INTO summons (id, ritual, version, hash, status, started, requests, tokens, inputs)
         VALUES ('s-@foil-end-tx', 'plain-pure', 1, 'h1', 'running', 1000, 0, 0, '{}')",
        [],
    )
    .unwrap();
    let res = json!({"out": "ok"});
    let proof = json!({});
    let n = h
        .core
        .seal_summon_end_tx(
            &tx,
            "s-@foil-end-tx",
            "returned",
            "done",
            &json!({}),
            None,
            Some((&res, &proof, Some(1))),
            || "owner".to_string(),
        )
        .expect("seal_summon_end_tx must not error on foil-shaped run id");
    assert_eq!(n, 1);
    tx.commit().unwrap();
    drop(db);
    assert!(h.core.storage_health().is_ok(), "storage health must stay ok");
    assert_eq!(h.call("chain_verify", json!({})).unwrap()["ok"], true);
    let follow_up = h.run(json!({"target": "plain-pure", "args": {"text": "  hi  "}}));
    assert_eq!(follow_up["outcome"], "returned", "{follow_up}");
    assert_eq!(follow_up["result"]["out"], "hi");
}
