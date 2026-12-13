use super::test_home::Home;
use super::*;

const NAME: &str = "inbox-triage";

fn definition(step: &str) -> Value {
    json!({
        "ritual": NAME,
        "reagents": {"mail": {"select":["search"]}},
        "requires": [{"reagent":"mail","action":"search","on":{"folder":"Inbox"}}],
        "steps": [{"id":step,"operation":"mail.search","arguments":{"folder":"Inbox"}}]
    })
}

fn grant_search(home: &Home) {
    home.call("grant", json!({
        "ritual": NAME, "scopes": [{"reagent":"mail","select":["search"]}],
        "on": {"folder":"Inbox"}
    })).unwrap();
}

#[test]
fn grant_write_failure_returns_error() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    home.core.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER fail_grant BEFORE INSERT ON grants
         BEGIN SELECT RAISE(FAIL, 'test: grant write failed'); END;",
    ).unwrap();
    let args = json!({"ritual":NAME,"scopes":[{"reagent":"mail","select":["search"]}]});
    let err = home.call("grant", args).unwrap_err();
    assert_eq!(err.code, "storage_failed");
    assert!(err.message.contains("test: grant write failed"), "{err:?}");
    assert!(missing(&home, json!({"target":NAME})));
    assert_eq!(home.call("audit_list", json!({"action":"grant.add"})).unwrap(), json!([]));
}

#[test]
fn grant_and_audit_commit_together() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    let args = json!({"ritual":NAME,"scopes":[{"reagent":"mail","select":["search"]}],"on":{"folder":"Inbox"}});
    let fault = |action| home.core.db.lock().unwrap().execute_batch(&format!(
        "CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action = '{action}'
         BEGIN SELECT RAISE(FAIL, 'test: audit failed'); END;"
    )).unwrap();
    let restore = || home.core.db.lock().unwrap().execute_batch("DROP TRIGGER fail_audit").unwrap();
    fault("grant.add");
    assert_eq!(home.call("grant", args.clone()).unwrap_err().code, "storage_failed");
    restore();
    assert!(missing(&home, json!({"target":NAME})));
    assert_eq!(home.call("audit_list", json!({"action":"grant.add"})).unwrap(), json!([]));
    grant_search(&home);
    fault("grant.revoke");
    assert_eq!(home.call("revoke", args.clone()).unwrap_err().code, "storage_failed");
    restore();
    assert!(!missing(&home, json!({"target":NAME})));
    assert_eq!(home.call("audit_list", json!({"action":"grant.revoke"})).unwrap(), json!([]));
    home.call("revoke", args).unwrap();
    assert!(missing(&home, json!({"target":NAME})));
    for action in ["grant.add","grant.revoke"] {
        assert_eq!(home.call("audit_list", json!({"action":action})).unwrap().as_array().unwrap().len(), 1);
    }
}

#[test]
fn authority_audit_failure_rolls_back_identity_roles_and_pact_admission() {
    let home = Home::new("");
    home.core.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER fail_policy_audit BEFORE INSERT ON audit_log
         WHEN NEW.action IN ('operator.new','familiar.new','pact.admit','rbac.role_create')
         BEGIN SELECT RAISE(FAIL, 'test: policy audit failed'); END;",
    ).unwrap();
    let key = crate::keys::generate().public();
    for (rpc, arguments) in [
        ("operator_new", json!({"name":"runner","template":"agent_runner"})),
        ("familiar_new", json!({"name":"friend"})),
        ("pact_admit", json!({"name":"peer","key":key.text()})),
    ] {
        let err = home.call(rpc, arguments).unwrap_err();
        assert_eq!(err.code, "storage_failed", "{rpc}: {err:?}");
        assert!(err.message.contains("test: policy audit failed"), "{rpc}: {err:?}");
    }
    assert_eq!(home.call("operator_list", json!({})).unwrap(), json!([]));
    assert!(home.core.principal_row(&super::principal::PrincipalId::Operator("runner".into())).unwrap().is_none());
    assert_eq!(home.call("familiar_list", json!({})).unwrap(), json!([]));
    assert!(home.core.counterparty_by_key(&key.id()).is_none());
    for dir in ["operators", "familiars"] {
        assert_eq!(home.core.paths.config.join(dir).read_dir().unwrap().count(), 0);
    }
    assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
}

#[test]
fn reliquary_and_witness_trust_changes_require_audit_commit() {
    let h = Home::new("");
    let key = crate::keys::generate().public();
    h.call("peer_add", json!({"name":"remote","url":"http://127.0.0.1:9","key":key.text()})).unwrap();
    let peer = json!({"peer":"remote"});
    let ward = json!({"name":"ward","key":key.text()});
    let mutate = |sql| h.core.db.lock().unwrap().execute_batch(sql).unwrap();
    let count = |table| h.core.db.lock().unwrap().query_row(
        &format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, i64>(0)
    ).unwrap();
    mutate("CREATE TRIGGER fail_peer BEFORE INSERT ON reliquary_peers
            BEGIN SELECT RAISE(FAIL, 'test: peer write failed'); END;");
    let err = h.call("reliquary_add_peer", peer.clone()).unwrap_err();
    assert!(err.message.contains("test: peer write failed"), "{err:?}");
    assert_eq!(count("reliquary_peers"), 0);
    mutate("DROP TRIGGER fail_peer;
            CREATE TRIGGER fail_trust BEFORE INSERT ON audit_log
            WHEN NEW.action IN ('reliquary.add_peer','witness.accept')
            BEGIN SELECT RAISE(FAIL, 'test: trust audit failed'); END;");
    for (rpc, args) in [("reliquary_add_peer", peer.clone()), ("witness_accept", ward.clone())] {
        assert_eq!(h.call(rpc, args).unwrap_err().code, "storage_failed");
    }
    assert_eq!(count("reliquary_peers"), 0);
    assert_eq!(count("wards"), 0);
    mutate("DROP TRIGGER fail_trust;");
    h.call("reliquary_add_peer", peer.clone()).unwrap();
    h.call("witness_accept", ward).unwrap();
    mutate("INSERT INTO witnessed VALUES ('ward',1,'head',0,'signature');
            CREATE TRIGGER fail_witnessed BEFORE DELETE ON witnessed
            BEGIN SELECT RAISE(FAIL, 'test: witnessed deletion failed'); END;");
    let drop = json!({"name":"ward"});
    assert_eq!(h.call("witness_drop", drop.clone()).unwrap_err().code, "storage_failed");
    assert_eq!(count("wards"), 1);
    assert_eq!(count("witnessed"), 1);
    mutate("DROP TRIGGER fail_witnessed;
            CREATE TRIGGER fail_trust BEFORE INSERT ON audit_log
            WHEN NEW.action IN ('reliquary.remove_peer','witness.drop')
            BEGIN SELECT RAISE(FAIL, 'test: trust audit failed'); END;");
    for (rpc, args) in [("reliquary_remove_peer", peer.clone()), ("witness_drop", drop.clone())] {
        assert_eq!(h.call(rpc, args).unwrap_err().code, "storage_failed");
    }
    assert_eq!(count("reliquary_peers"), 1);
    assert_eq!(count("wards"), 1);
    assert_eq!(count("witnessed"), 1);
    mutate("DROP TRIGGER fail_trust;");
    h.call("reliquary_remove_peer", peer).unwrap();
    h.call("witness_drop", drop).unwrap();
    for action in ["reliquary.add_peer", "reliquary.remove_peer", "witness.accept", "witness.drop"] {
        let audit = h.call("audit_list", json!({"action":action})).unwrap();
        assert_eq!(audit.as_array().unwrap().len(), 1, "{audit}");
    }
}

fn missing(home: &Home, params: Value) -> bool {
    !home.call("rehearse", params).unwrap()["authority"]["missing"].as_array().unwrap().is_empty()
}

#[test]
fn path_run_with_granted_name_gets_no_grants() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    grant_search(&home);
    let path = home.root.join("x.yaml");
    std::fs::write(&path, json!({
        "ritual": NAME,
        "steps": [{"id":"constant","operation":"data.get","arguments":{"value":true,"path":""}}]
    }).to_string()).unwrap();
    home.call(
        "operator_add",
        json!({"name": "runner", "template": "agent_runner", "key": crate::keys::generate().public().text()}),
    ).unwrap();
    let err = home.core.dispatch_operator(
        "runner", Some("agent_runner"), "invoke",
        json!({"target": path}),
    ).expect_err("an operator must be refused before creating a summon for a path");
    assert_eq!((err.code.as_str(), err.exit), ("missing_permissions", 4));
    assert!(err.message.contains("local unsigned socket"), "{err:?}");
    let count: u32 = home.core.db.lock().unwrap()
        .query_row("SELECT count(*) FROM summons", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 0);
}

#[test]
fn owner_path_only_uses_grants_for_matching_content() {
    let home = Home::new("");
    let path = home.root.join("draft.yaml");
    std::fs::write(&path, definition("reviewed").to_string()).unwrap();
    home.inscribe(&path, false);
    grant_search(&home);
    assert!(!missing(&home, json!({"target":path})));
    std::fs::write(&path, definition("edited").to_string()).unwrap();
    assert!(missing(&home, json!({"target":path})));
}

#[test]
fn reinscribed_ritual_suspends_grants() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    grant_search(&home);
    home.inscribe_def(definition("edited"), true);
    assert!(missing(&home, json!({"target":NAME})));
    assert!(!missing(&home, json!({"target":NAME,"version":1})));
}

#[test]
fn unchanged_reinscribe_keeps_grants() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    grant_search(&home);
    home.inscribe_def(definition("reviewed"), true);
    assert!(!missing(&home, json!({"target":NAME})));
}

#[test]
fn confirm_restores_grants_and_audits() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    grant_search(&home);
    home.inscribe_def(definition("edited"), true);
    let review = home.call("grant_confirm", json!({"ritual":NAME})).unwrap();
    assert_eq!(review["confirmed"], json!([]));
    assert_eq!(review["approved"], false);
    assert_eq!(review["next"], format!("summonr allow {NAME} --confirm --hash {}", review["hash"].as_str().unwrap()));
    assert_eq!(review["next"], review["confirm_command"]);
    assert_eq!(review["pending"].as_array().unwrap().len(), 1);
    assert!(missing(&home, json!({"target":NAME})));
    assert!(!home.call("audit_list", json!({})).unwrap().as_array().unwrap()
        .iter().any(|e| e["action"] == "grant.confirm"));
    let result = home.call("grant_confirm", json!({"ritual":NAME, "expected_hash":review["hash"]})).unwrap();
    assert_eq!(result["confirmed"].as_array().unwrap().len(), 1);
    assert_eq!(result["approved"], true);
    let active = home.call("grant_confirm", json!({"ritual":NAME})).unwrap();
    assert_eq!(active["active"], true);
    assert_eq!(active["version"], 2);
    assert_eq!(result["effect_diff"][0]["removed"][0]["step"], "reviewed");
    assert_eq!(result["effect_diff"][0]["added"][0]["step"], "edited");
    assert!(!missing(&home, json!({"target":NAME})));
    assert!(!missing(&home, json!({"target":NAME,"version":1})));
    let entries = home.call("audit_list", json!({})).unwrap();
    assert!(entries.as_array().unwrap().iter().any(|e| e["action"] == "grant.confirm"));
}

#[test]
fn confirming_a_stale_review_names_the_new_hash() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    grant_search(&home);
    home.inscribe_def(definition("second"), true);
    let reviewed_hash = home.core.load_ritual(NAME, None).unwrap().unwrap().1;
    home.inscribe_def(definition("third"), true);
    let latest_hash = home.core.load_ritual(NAME, None).unwrap().unwrap().1;
    let err = home.call("grant_confirm", json!({"ritual":NAME,"expected_hash":reviewed_hash})).unwrap_err();
    assert_eq!(err.exit, 5);
    assert!(err.message.contains(&latest_hash), "{err:?}");
    assert!(missing(&home, json!({"target":NAME})));
}

#[test]
fn plain_allow_and_petition_cannot_rebind_suspended_grants() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    grant_search(&home);
    let old_hash = home.core.load_ritual(NAME, None).unwrap().unwrap().1;
    home.inscribe_def(definition("edited"), true);
    let latest_hash = home.core.load_ritual(NAME, None).unwrap().unwrap().1;
    let args = json!({
        "ritual":NAME, "scopes":[{"reagent":"mail","select":["search"]}],
        "on":{"folder":"Inbox"}
    });
    let mut stale = args.clone();
    stale["expected_hash"] = json!(old_hash);
    let err = home.call("grant", stale).unwrap_err();
    assert_eq!(err.exit, 5);
    assert!(err.message.contains(&latest_hash), "{err:?}");
    let mut matching = args.clone();
    matching["expected_hash"] = json!(latest_hash);
    for request in [args, matching] {
        let err = home.call("grant", request).unwrap_err();
        assert_eq!(err.exit, 5);
        assert!(err.message.contains("grants suspended after a change"), "{err:?}");
    }
    let request = home.call("petition_request", json!({"ritual":NAME})).unwrap();
    let decision = home.call("petition_decide", json!({
        "permit":true, "ids":request["petitions"]
    })).unwrap();
    assert_eq!(decision["decided"][0]["status"], "stale");
    assert!(decision["decided"][0]["result"]["error"].as_str().unwrap()
        .contains("grants suspended after a change"));
    assert!(!missing(&home, json!({"target":NAME,"version":1})));
    assert!(missing(&home, json!({"target":NAME})));
}

#[test]
fn review_reports_definition_changes_even_with_identical_effects() {
    let home = Home::new("");
    let mut before = definition("search");
    before["model"] = json!("mock/keyword");
    before["steps"].as_array_mut().unwrap().push(json!({
        "id":"classify", "model":{"prompt":"before", "instructions":"old instructions"}
    }));
    home.inscribe_def(before.clone(), false);
    grant_search(&home);
    before["steps"][1]["model"]["prompt"] = json!("after");
    before["steps"][1]["model"]["instructions"] = json!("new instructions");
    home.inscribe_def(before, true);
    let review = home.call("grant_confirm", json!({"ritual":NAME})).unwrap();
    let diff = &review["effect_diff"][0];
    assert_eq!(diff["added"], json!([]));
    assert_eq!(diff["removed"], json!([]));
    let paths: Vec<_> = diff["definition_diff"].as_array().unwrap().iter()
        .map(|change| change["path"].as_str().unwrap()).collect();
    assert!(paths.contains(&"/steps/1/model/prompt"), "{diff}");
    assert!(paths.contains(&"/steps/1/model/instructions"), "{diff}");
}

#[test]
fn replace_and_latest_views_report_older_job_and_rite_pins() {
    let home = Home::new("");
    let mut before = definition("reviewed");
    before["mana"] = json!({"requests":0,"time":"1m"});
    home.inscribe_def(before, false);
    grant_search(&home);
    home.call("job_create", json!({
        "job":"older-job", "ritual":NAME,
        "items":[{"id":"item","version":"1","args":{}}]
    })).unwrap();
    let rite_file = home.root.join("workflow.yaml");
    std::fs::write(&rite_file, format!("rite: older-rite\nstages:\n  - id: triage\n    ritual: {NAME}\n")).unwrap();
    home.call("rite_start", json!({"file":rite_file})).unwrap();
    let edited_file = home.root.join("edited.yaml");
    std::fs::write(&edited_file, definition("edited").to_string()).unwrap();
    let replacement = home.call("inscribe", json!({"path":edited_file,"replace":true})).unwrap();
    let warnings = replacement["warnings"].as_array().unwrap();
    assert!(warnings.iter().any(|w| w.as_str().unwrap().contains("1 grant suspended")
        && w.as_str().unwrap().contains("allow inbox-triage --confirm")), "{warnings:?}");
    assert!(warnings.iter().any(|w| w.as_str().unwrap().contains("older-job")), "{warnings:?}");
    assert!(warnings.iter().any(|w| w.as_str().unwrap().contains("older-rite")), "{warnings:?}");
    for data in [
        replacement,
        home.call("rehearse", json!({"target":NAME})).unwrap(),
        home.call("contract", json!({"name":NAME})).unwrap(),
    ] {
        assert_eq!(data["pinned_work"]["jobs"][0]["job"], "older-job");
        assert_eq!(data["pinned_work"]["rite_steps"][0]["stage"], "triage");
        assert_eq!(data["pinned_work"]["rite_steps"][0]["version"], 1);
    }
    assert!(!missing(&home, json!({"target":NAME,"version":1})));
}

#[test]
fn review_includes_model_settings_mana_requirements_bindings_and_child_pins() {
    let home = Home::new("");
    let child = |value| json!({
        "ritual":"helper", "steps":[{"id":"read","operation":"data.get",
          "arguments":{"value":value,"path":""}}]
    });
    home.inscribe_def(child(1), false);
    let mut parent = definition("search");
    parent["model"] = json!("mock/keyword");
    parent["settings"] = json!({"temperature":0});
    parent["mana"] = json!({"requests":1});
    parent["bindings"] = json!({"guide":{"content":"first guide"}});
    parent["steps"].as_array_mut().unwrap().extend([
        json!({"id":"classify","model":{"prompt":"classify","bind":["guide"]}}),
        json!({"id":"child","ritual":"helper"}),
    ]);
    home.inscribe_def(parent.clone(), false);
    grant_search(&home);
    home.inscribe_def(child(2), true);
    parent["model"] = json!("mock/second");
    parent["settings"]["temperature"] = json!(0.2);
    parent["mana"]["requests"] = json!(2);
    parent["bindings"]["guide"]["content"] = json!("second guide");
    parent["reagents"]["mail"]["select"] = json!(["search", "read"]);
    parent["requires"].as_array_mut().unwrap().push(json!({"reagent":"mail","action":"read"}));
    home.inscribe_def(parent, true);
    let review = home.call("grant_confirm", json!({"ritual":NAME})).unwrap();
    let diff = &review["effect_diff"][0];
    let changes = diff["definition_diff"].as_array().unwrap();
    for expected in [
        "/model", "/settings/temperature", "/mana/requests", "/bindings/guide/hash",
        "/requires/1", "/steps/2/version", "/steps/2/hash",
    ] {
        assert!(changes.iter().any(|change| change["path"] == expected), "{expected}: {changes:?}");
    }
    assert!(!diff["added"].as_array().unwrap().is_empty());
    assert!(!changes.iter().any(|change| change["path"] == "/bindings/guide/content"));
}

#[test]
fn review_fingerprints_binding_text_when_the_stored_fingerprint_is_wrong() {
    let mut raw = definition("read");
    raw["bindings"] = json!({"guide":{"content":"original guide","hash":"unverified hash"}});
    let before: Ritual = serde_json::from_value(raw).unwrap();
    let mut after = before.clone();
    after.bindings.get_mut("guide").unwrap().content = Some("changed guide".into());
    let diff = grant_definition_diff(Some(&before), &after);
    assert!(diff.iter().any(|change| change["path"] == "/bindings/guide/content_sha256"));
    assert!(!json!(diff).to_string().contains("changed guide"));
}

#[test]
fn confirmation_clause_words_can_be_granted_and_confirmed() {
    let home = Home::new("");
    for name in ["confirm", "hash"] {
        let mut def = definition("read");
        def["ritual"] = json!(name);
        home.inscribe_def(def.clone(), false);
        home.call("grant", json!({
            "ritual": name, "scopes": [{"reagent":"mail","select":["search"]}],
            "on": {"folder":"Inbox"},
        })).unwrap();
        assert!(!missing(&home, json!({"target":name})));

        def["description"] = json!("new version");
        home.inscribe_def(def, true);
        assert!(missing(&home, json!({"target":name})));
        let review = home.call("grant_confirm", json!({"ritual":name})).unwrap();
        home.call("grant_confirm", json!({"ritual":name,"expected_hash":review["hash"]})).unwrap();
        assert!(!missing(&home, json!({"target":name})));
    }
}

#[test]
fn concurrent_grant_migration_admits_both_openers() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static BLOCKED: AtomicUsize = AtomicUsize::new(0);
    let temp = crate::store::test_support::TempDir::new("grant-migration-race");
    let path = temp.join("old.db");
    let mut writer = Connection::open(&path).unwrap();
    writer.execute_batch(
        "CREATE TABLE rituals (name TEXT, version INTEGER, hash TEXT);
         CREATE TABLE grants (ritual TEXT NOT NULL, grant_json TEXT NOT NULL,
           created INTEGER NOT NULL, PRIMARY KEY(ritual, grant_json));
         INSERT INTO rituals VALUES ('r', 1, 'old');
         INSERT INTO grants VALUES ('r', '{}', 0);"
    ).unwrap();
    let tx = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    std::thread::scope(|scope| {
        let migrate = || {
            let db = Connection::open(&path).unwrap();
            db.busy_handler(Some(|attempt| {
                if attempt == 0 {
                    BLOCKED.fetch_add(1, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(2));
                attempt < 2500
            })).unwrap();
            Store::migrate_grant_hashes(&db)
        };
        let first = scope.spawn(migrate);
        let second = scope.spawn(migrate);
        let start = Instant::now();
        while BLOCKED.load(Ordering::SeqCst) < 2 && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(2));
        }
        tx.commit().unwrap();
        first.join().unwrap().unwrap();
        second.join().unwrap().unwrap();
    });
    assert_eq!(writer.query_row("SELECT ritual_hash FROM grants", [], |row| row.get::<_, String>(0)).unwrap(), "old");
}

#[test]
fn migration_preserves_existing_hash_bindings() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE rituals (name TEXT, version INTEGER, hash TEXT);
         CREATE TABLE grants (ritual TEXT NOT NULL, grant_json TEXT NOT NULL,
           created INTEGER NOT NULL, ritual_hash TEXT, PRIMARY KEY(ritual, grant_json));
         INSERT INTO rituals VALUES ('r', 2, 'current');
         INSERT INTO grants VALUES ('r', '{}', 0, 'reviewed');"
    ).unwrap();
    Store::migrate_grant_hashes(&db).unwrap();
    Store::migrate_grant_hashes(&db).unwrap();
    let hash: String = db.query_row("SELECT ritual_hash FROM grants", [], |row| row.get(0)).unwrap();
    assert_eq!(hash, "reviewed");
    db.execute("INSERT INTO grants VALUES ('r', '{}', 0, 'current')", []).unwrap();
}

#[test]
fn revoke_removes_suspended_grants() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    grant_search(&home);
    home.inscribe_def(definition("edited"), true);
    let revoked = home.call("revoke", json!({
        "ritual":NAME, "scopes":[{"reagent":"mail","select":["search"]}]
    })).unwrap();
    assert_eq!(revoked["revoked"].as_array().unwrap().len(), 1);
    let confirmation = home.call("grant_confirm", json!({"ritual":NAME})).unwrap();
    assert_eq!(confirmation["confirmed"], json!([]));
    assert_eq!(confirmation["active"], false);
    assert!(missing(&home, json!({"target":NAME})));
    assert!(missing(&home, json!({"target":NAME,"version":1})));
}

#[test]
fn authority_petition_cannot_grant_a_different_definition() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    let request = home.call("petition_request", json!({"ritual":NAME})).unwrap();
    home.inscribe_def(definition("edited"), true);
    let decision = home.call("petition_decide", json!({
        "permit":true, "ids":request["petitions"]
    })).unwrap();
    assert_eq!(decision["decided"][0]["status"], "stale");
    assert!(missing(&home, json!({"target":NAME})));
}

#[test]
fn upgrade_keeps_grants_for_current_hash() {
    let home = Home::new("");
    home.inscribe_def(definition("first"), false);
    home.inscribe_def(definition("current"), true);
    let expected = home.core.load_ritual(NAME, None).unwrap().unwrap().1;
    {
        let db = home.core.db.lock().unwrap();
        db.execute_batch(
            "PRAGMA user_version=0;
             DROP TABLE grants;
             CREATE TABLE grants (ritual TEXT NOT NULL, grant_json TEXT NOT NULL,
               created INTEGER NOT NULL, PRIMARY KEY (ritual, grant_json));"
        ).unwrap();
        let atom = json!({"reagent":"mail","action":"search","on":{"folder":"Inbox"},"into":{}});
        for name in [NAME, "missing-ritual"] {
            db.execute("INSERT INTO grants VALUES (?1,?2,0)", params![name, atom.to_string()]).unwrap();
        }
    }
    let home = home.restart();
    let hash: Option<String> = home.core.db.lock().unwrap().query_row(
        "SELECT ritual_hash FROM grants WHERE ritual=?1", [NAME], |row| row.get(0)
    ).unwrap();
    assert_eq!(hash.as_deref(), Some(expected.as_str()));
    let orphan: Option<String> = home.core.db.lock().unwrap().query_row(
        "SELECT ritual_hash FROM grants WHERE ritual='missing-ritual'", [], |row| row.get(0)
    ).unwrap();
    assert!(orphan.is_none());
    assert!(!missing(&home, json!({"target":NAME})));
    assert!(missing(&home, json!({"target":NAME,"version":1})));
    home.inscribe_def(definition("later"), true);
    let home = home.restart();
    assert!(missing(&home, json!({"target":NAME})));
}

#[test]
fn paused_grants_after_reinscribe_print_confirm_hint() {
    let home = Home::new("");
    home.inscribe_def(definition("v1"), false);
    grant_search(&home);
    home.inscribe_def(definition("v2"), true);
    let err = home.call("invoke", json!({"target": NAME})).unwrap_err();
    assert_eq!(err.exit, 4, "{err:?}");
    assert!(
        err.message.contains("paused"),
        "expected paused-grants message, got: {}",
        err.message
    );
    assert_eq!(err.data["paused"], true, "{err:?}");
    let cmds: Vec<&str> = err.data["grant_commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(cmds, vec![format!("summonr allow {NAME} --confirm")]);
}

#[test]
fn grant_confirm_and_check_all_handle_legacy_essence_records_and_reject_dual_keys() {
    let home = Home::new("");
    home.inscribe_def(definition("v1"), false);
    grant_search(&home);

    // Rewrite v1's stored JSON to use the legacy `essence` key (as saved before the mana rename).
    {
        let db = home.core.db.lock().unwrap();
        let raw: String = db
            .query_row(
                "SELECT def FROM rituals WHERE name=?1 AND version=1",
                [NAME],
                |r| r.get(0),
            )
            .unwrap();
        let mut obj: serde_json::Map<String, Value> = serde_json::from_str(&raw).unwrap();
        let mana = obj.remove("mana").unwrap_or_else(|| json!({"requests": 0}));
        obj.insert("essence".into(), mana);
        let legacy_json = Value::Object(obj).to_string();
        db.execute(
            "UPDATE rituals SET def=?1 WHERE name=?2 AND version=1",
            params![legacy_json, NAME],
        )
        .unwrap();
    }

    // Inscribe v2 with a changed `mana` budget, suspending v1's grants.
    let mut v2 = definition("v2");
    v2["mana"] = json!({"requests": 0, "tool_calls": 25});
    home.inscribe_def(v2, true);

    // `allow --confirm` review succeeds and reports the mana change in effect_diff.
    let review = home.call("grant_confirm", json!({"ritual": NAME})).unwrap();
    assert_eq!(review["pending"].as_array().unwrap().len(), 1, "{review}");
    let diff = &review["effect_diff"][0];
    assert!(
        diff["definition_diff"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["path"].as_str().is_some_and(|p| p.starts_with("/mana"))),
        "expected mana change in effect_diff: {diff}"
    );

    // Confirming with the reviewed hash restores the grants.
    let confirmed = home
        .call(
            "grant_confirm",
            json!({"ritual": NAME, "expected_hash": review["hash"]}),
        )
        .unwrap();
    assert_eq!(confirmed["confirmed"].as_array().unwrap().len(), 1, "{confirmed}");
    assert!(!missing(&home, json!({"target": NAME})));

    // `inscribe --check-all` validates the legacy v1 record without a parse failure.
    let (checked, invalid) = crate::store::Store::check_saved_rituals(
        &home.core.db.lock().unwrap(),
        &home.core.cfg,
    )
    .unwrap();
    assert_eq!(checked, 2);
    assert!(invalid.is_empty(), "unexpected invalid records: {invalid:?}");

    // User-facing parsing still refuses `essence` with the rename hint.
    let user_err = crate::ritual::parse_file(
        "ritual: bad\nessence: {requests: 0}\nsteps:\n  - id: a\n    operation: data.count\n    arguments: {value: []}\n",
    )
    .unwrap_err();
    assert!(
        user_err.contains("Rename `essence:` to `mana:`"),
        "{user_err}"
    );

    // A stored record containing BOTH `mana` and `essence` fails clearly.
    let both_err = crate::ritual::decode_stored(
        r#"{"ritual":"both","mana":{"requests":0},"essence":{"requests":0},"steps":[{"id":"a","operation":"data.count","arguments":{"value":[]}}]}"#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        both_err.contains("both `mana` and legacy `essence`"),
        "{both_err}"
    );
}

#[test]
fn standing_grant_list_reports_scope_binding_and_familiar_assignments() {
    let home = Home::new("");
    home.inscribe_def(definition("reviewed"), false);
    grant_search(&home);
    let original = home.call("grant_list", json!({})).unwrap();
    assert_eq!(original["grants"][0]["suspended"], false);
    assert_eq!(original["grants"][0]["familiars"], json!([]));

    for familiar in ["alice", "other", "revoked"] {
        home.call("familiar_new", json!({"name": familiar})).unwrap();
    }
    for familiar in ["alice", "revoked"] {
        home.call("familiar_allow", json!({"name": familiar, "rituals": [NAME]})).unwrap();
    }
    home.call("familiar_revoke", json!({"name":"revoked"})).unwrap();
    home.inscribe_def(definition("edited"), true);

    let list = || home.call("grant_list", json!({"ritual":NAME})).unwrap();
    let suspended = list();
    assert_eq!(suspended["grants"], json!([{
        "ritual": NAME, "reagent": "mail", "action": "search",
        "on": {"folder": "Inbox"}, "into": {}, "hash": original["grants"][0]["hash"],
        "suspended": true, "familiars": ["alice"],
    }]));
    assert_eq!(home.call("grant_list", json!({"ritual":"missing"})).unwrap_err().exit, 3);
    assert!(missing(&home, json!({"target":NAME})), "listing did not confirm the grant");
    let review = home.call("grant_confirm", json!({"ritual":NAME})).unwrap();
    home.call("grant_confirm", json!({"ritual":NAME, "expected_hash":review["hash"]})).unwrap();
    let listed = list();
    let rows = listed["grants"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row["hash"] == review["hash"] && row["suspended"] == false));
}

#[test]
fn open_target_and_unwarded_target_compile_appear_in_preview_and_require_confirm_on_allow() {
    let home = Home::new("");
    let root = home.path("notes");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.as_str();

    for (name, key) in [("open-r", "open_target"), ("unwarded-r", "unwarded_target")] {
        let path = home.path(&format!("{name}.yaml"));
        std::fs::write(
            &path,
            format!(
                r#"
ritual: {name}
model: mock/keyword
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: ask
    model:
      prompt: "pick filename"
      schema:
        type: object
        properties: {{name: {{type: string}}}}
        required: [name]
  - id: save
    operation: file.write_text
    {key}: true
    arguments: {{root: "{root_s}", path: "${{steps.ask.output.name}}", text: "ok"}}
"#
            ),
        )
        .unwrap();
        home.call("inscribe", json!({"path": path})).unwrap();

        // Appears in preview (rehearse) with open_target: true and warning.
        let preview = home.call("rehearse", json!({"target": name})).unwrap();
        let save_effect = preview["effects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["step"] == "save")
            .unwrap();
        assert_eq!(save_effect["open_target"], true, "{preview}");
        assert!(
            preview["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("unwarded write target")),
            "{preview}"
        );

        // `allow` (grant) without `confirm: true` refuses.
        let err = home
            .call(
                "grant",
                json!({
                    "ritual": name,
                    "scopes": [{"reagent": "file", "select": ["write_text"]}],
                    "on": {"root": root_s}
                }),
            )
            .unwrap_err();
        assert!(err.message.contains("--confirm"), "{err:?}");
        assert_eq!(err.data["open_target_steps"], json!(["save (file.write_text)"]));

        // `allow` (grant) with `confirm: true` succeeds and reports open_target_steps.
        let ok = home
            .call(
                "grant",
                json!({
                    "ritual": name,
                    "scopes": [{"reagent": "file", "select": ["write_text"]}],
                    "on": {"root": root_s},
                    "confirm": true
                }),
            )
            .unwrap();
        assert_eq!(ok["open_target_steps"], json!(["save (file.write_text)"]));
    }
}

#[test]
fn parent_grant_follows_pinned_child_open_target_and_surfaces_in_rehearse_and_contract() {
    let home = Home::new("");
    let root = home.path("notes");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.as_str();

    let child_path = home.path("open-child.yaml");
    std::fs::write(
        &child_path,
        format!(
            r#"
ritual: open-child
inputs: {{p: {{type: string}}}}
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: save
    operation: file.write_text
    open_target: true
    arguments: {{root: "{root_s}", path: "${{inputs.p}}", text: "ok"}}
"#
        ),
    )
    .unwrap();
    home.call("inscribe", json!({"path": child_path})).unwrap();

    let parent_path = home.path("open-parent.yaml");
    std::fs::write(
        &parent_path,
        format!(
            r#"
ritual: open-parent
model: mock/keyword
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: ask
    model:
      prompt: "pick"
      schema: {{type: object, properties: {{p: {{type: string}}}}, required: [p]}}
  - id: call_child
    ritual: open-child
    arguments: {{p: "${{steps.ask.output.p}}"}}
"#
        ),
    )
    .unwrap();
    home.call("inscribe", json!({"path": parent_path})).unwrap();

    // Both rehearse and contract surface the child's open_target step and warning.
    for view in [
        home.call("rehearse", json!({"target": "open-parent"})).unwrap(),
        home.call("contract", json!({"name": "open-parent"})).unwrap(),
    ] {
        assert!(
            view["effects"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["open_target"] == true && e["step"].as_str().unwrap_or("").contains("open-child")),
            "{view}"
        );
        assert!(
            view["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("unwarded write target")),
            "{view}"
        );
    }

    // Granting the parent without confirm refuses and names the child's unwarded step.
    let err = home
        .call(
            "grant",
            json!({
                "ritual": "open-parent",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root_s}
            }),
        )
        .unwrap_err();
    assert!(err.message.contains("--confirm") && err.message.contains("open-child"), "{err:?}");

    // Granting the parent with owner confirm succeeds.
    let ok = home
        .call(
            "grant",
            json!({
                "ritual": "open-parent",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root_s},
                "confirm": true
            }),
        )
        .unwrap();
    assert!(
        ok["open_target_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap_or("").contains("open-child")),
        "{ok}"
    );
}

#[test]
fn security_admin_operator_cannot_self_confirm_open_target_grant() {
    let home = Home::new("");
    let root = home.path("notes");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.as_str();
    let path = home.path("sec-open.yaml");
    std::fs::write(
        &path,
        format!(
            r#"
ritual: sec-open
model: mock/keyword
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: ask
    model: {{prompt: "p", schema: {{type: object, properties: {{p: {{type: string}}}}, required: [p]}}}}
  - id: save
    operation: file.write_text
    open_target: true
    arguments: {{root: "{root_s}", path: "${{steps.ask.output.p}}", text: "ok"}}
"#
        ),
    )
    .unwrap();
    home.call("inscribe", json!({"path": path})).unwrap();

    // A SecurityAdmin operator cannot supply confirm: true for an unwarded target.
    home.call(
        "operator_add",
        json!({"name": "sec", "template": "security_admin", "key": crate::keys::generate().public().text()}),
    ).unwrap();
    let err = home
        .core
        .dispatch_operator(
            "sec",
            Some("security_admin"),
            "grant",
            json!({
                "ritual": "sec-open",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root_s},
                "confirm": true
            }),
        )
        .unwrap_err();
    assert_eq!(err.exit, 4, "{err:?}");
    assert!(err.message.contains("owner"), "{err:?}");
}

#[test]
fn already_saved_ritual_failing_write_target_names_fix_and_new_version_at_run_time() {
    let home = Home::new("");
    let root = home.path("notes");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.as_str();
    let legacy_def = crate::ritual::parse_file(&format!(
        r#"
ritual: legacy-unwarded
model: mock/keyword
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: ask
    model: {{prompt: "p", schema: {{type: object, properties: {{p: {{type: string}}}}, required: [p]}}}}
  - id: save
    operation: file.write_text
    arguments: {{root: "{root_s}", path: "${{steps.ask.output.p}}", text: "ok"}}
"#
    ))
    .unwrap();
    let canonical = crate::ritual::canonical_json(&legacy_def);
    let hash = crate::util::sha256_hex(canonical.as_bytes());
    home.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO rituals (name, version, hash, def, created) VALUES (?1, 1, ?2, ?3, 1)",
            params!["legacy-unwarded", hash, canonical],
        )
        .unwrap();

    let err = home
        .call("invoke", json!({"target": "legacy-unwarded"}))
        .unwrap_err();
    assert_eq!(err.exit, 2, "{err:?}");
    assert!(err.message.contains("fix:"), "{err:?}");
    assert!(err.message.contains("new version") && err.message.contains("--replace"), "{err:?}");
}

#[test]
fn grant_confirm_requires_local_owner_when_new_version_adds_open_target() {
    let home = Home::new("");
    let root = home.path("notes");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.as_str();
    let path = home.path("upgraded.yaml");

    // Version 1: warded write target, granted normally.
    std::fs::write(
        &path,
        format!(
            r#"
ritual: upgraded
model: mock/keyword
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: ask
    model: {{prompt: "p", schema: {{type: object, properties: {{p: {{type: string}}}}, required: [p]}}}}
  - id: save
    operation: file.write_text
    arguments: {{root: "{root_s}", path: "fixed.txt", text: "ok"}}
"#
        ),
    )
    .unwrap();
    home.call("inscribe", json!({"path": path})).unwrap();
    home.call(
        "grant",
        json!({
            "ritual": "upgraded",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_s}
        }),
    )
    .unwrap();

    // Version 2: adds open_target: true.
    std::fs::write(
        &path,
        format!(
            r#"
ritual: upgraded
model: mock/keyword
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: ask
    model: {{prompt: "p", schema: {{type: object, properties: {{p: {{type: string}}}}, required: [p]}}}}
  - id: save
    operation: file.write_text
    open_target: true
    arguments: {{root: "{root_s}", path: "${{steps.ask.output.p}}", text: "ok"}}
"#
        ),
    )
    .unwrap();
    let v2 = home.call("inscribe", json!({"path": path, "replace": true})).unwrap();
    let v2_hash = v2["hash"].as_str().unwrap();

    // Even when an operator calls grant_confirm, a non-owner principal cannot confirm
    // a version that has open_target steps.
    home.call(
        "operator_add",
        json!({"name": "admin", "template": "admin", "key": crate::keys::generate().public().text()}),
    )
    .unwrap();
    let err = home
        .core
        .dispatch_operator(
            "admin",
            Some("admin"),
            "grant_confirm",
            json!({"ritual": "upgraded", "expected_hash": v2_hash}),
        )
        .unwrap_err();
    assert_eq!(err.exit, 4, "{err:?}");

    // Local owner review & confirmation both list open_target_steps and succeed.
    let review = home.call("grant_confirm", json!({"ritual": "upgraded"})).unwrap();
    assert_eq!(review["open_target_steps"], json!(["save (file.write_text)"]));
    let confirmed = home
        .call(
            "grant_confirm",
            json!({"ritual": "upgraded", "expected_hash": v2_hash}),
        )
        .unwrap();
    assert_eq!(confirmed["approved"], true);
    assert_eq!(confirmed["open_target_steps"], json!(["save (file.write_text)"]));
}

#[test]
fn open_target_walk_memoizes_shared_child_dag() {
    let home = Home::new("");
    let root = home.path("notes");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.as_str();

    let leaf = home.path("dag-leaf.yaml");
    std::fs::write(
        &leaf,
        format!(
            r#"
ritual: dag-leaf
inputs: {{p: {{type: string}}}}
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: save
    operation: file.write_text
    open_target: true
    arguments: {{root: "{root_s}", path: "${{inputs.p}}", text: "ok"}}
"#
        ),
    )
    .unwrap();
    home.call("inscribe", json!({"path": leaf})).unwrap();

    let parent = home.path("dag-parent.yaml");
    std::fs::write(
        &parent,
        format!(
            r#"
ritual: dag-parent
inputs: {{p: {{type: string}}}}
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: c1
    ritual: dag-leaf
    arguments: {{p: "${{inputs.p}}"}}
  - id: c2
    ritual: dag-leaf
    arguments: {{p: "${{inputs.p}}"}}
"#
        ),
    )
    .unwrap();
    home.call("inscribe", json!({"path": parent})).unwrap();

    let err = home
        .call(
            "grant",
            json!({
                "ritual": "dag-parent",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root_s}
            }),
        )
        .unwrap_err();
    let steps = err.data["open_target_steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "{err:?}");
    assert!(steps[0].as_str().unwrap().contains("c1 > dag-leaf"));
    assert!(steps[1].as_str().unwrap().contains("c2 > dag-leaf"));
}

#[test]
fn open_target_walk_does_not_reuse_depth_truncated_memo_at_shallower_depth() {
    // Low 2: max_depth = 2.
    // root(0) -> deep(1) -> shared(2) [leaf at depth 3 is truncated!]
    // root(0) -> shared(1) -> leaf(2) [leaf IS reachable at depth 2!]
    let home = Home::new("max_depth: 2\n");
    let root = home.path("notes");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.as_str();

    let leaf = home.path("d-leaf.yaml");
    std::fs::write(
        &leaf,
        format!(
            r#"
ritual: d-leaf
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: save
    operation: file.write_text
    open_target: true
    arguments: {{root: "{root_s}", path: "x.txt", text: "ok"}}
"#
        ),
    )
    .unwrap();
    home.call("inscribe", json!({"path": leaf})).unwrap();

    let shared = home.path("d-shared.yaml");
    std::fs::write(
        &shared,
        format!(
            r#"
ritual: d-shared
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: call_leaf
    ritual: d-leaf
"#
        ),
    )
    .unwrap();
    home.call("inscribe", json!({"path": shared})).unwrap();

    let deep = home.path("d-deep.yaml");
    std::fs::write(
        &deep,
        format!(
            r#"
ritual: d-deep
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: call_shared
    ritual: d-shared
"#
        ),
    )
    .unwrap();
    // Insert d-deep and d-root directly so we can exercise max_depth=2 truncation on branch 1
    // followed by shallower reach on branch 2.
    let deep_def = crate::ritual::parse_file(&std::fs::read_to_string(&deep).unwrap()).unwrap();
    let deep_json = crate::ritual::canonical_json(&deep_def);
    home.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO rituals (name, version, hash, def, created) VALUES ('d-deep', 1, ?1, ?2, 1)",
            params![crate::util::sha256_hex(deep_json.as_bytes()), deep_json],
        )
        .unwrap();

    let root_def = crate::ritual::parse_file(&format!(
        r#"
ritual: d-root
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: first_deep
    ritual: d-deep
    version: 1
  - id: second_shallow
    ritual: d-shared
    version: 1
"#
    ))
    .unwrap();
    let db = home.core.db.lock().unwrap();
    let found = super::grants::open_target_steps(&db, &root_def, 2).unwrap();
    assert!(
        found.iter().any(|s| s.contains("second_shallow > d-shared") && s.contains("d-leaf")),
        "shallower branch must still discover d-leaf despite deeper truncation: {found:?}"
    );
}

#[test]
fn unpinned_legacy_child_reaching_open_target_is_refused_at_run_start() {
    // Low 3: legacy parent has an unpinned child ref (`version: None`).
    // Child later gains `open_target: true`. Running parent must refuse.
    let home = Home::new("");
    let root = home.path("notes");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.as_str();

    let child = home.path("unpinned-child.yaml");
    std::fs::write(
        &child,
        format!(
            r#"
ritual: unpinned-child
inputs: {{p: {{type: string}}}}
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: save
    operation: file.write_text
    open_target: true
    arguments: {{root: "{root_s}", path: "${{inputs.p}}", text: "ok"}}
"#
        ),
    )
    .unwrap();
    home.call("inscribe", json!({"path": child})).unwrap();

    // Insert a legacy parent ritual with NO `version:` pin on `unpinned-child`.
    let parent_def = crate::ritual::parse_file(&format!(
        r#"
ritual: legacy-parent
model: mock/keyword
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: ask
    model: {{prompt: "p", schema: {{type: object, properties: {{p: {{type: string}}}}, required: [p]}}}}
  - id: c
    ritual: unpinned-child
    arguments: {{p: "${{steps.ask.output.p}}"}}
"#
    ))
    .unwrap();
    let parent_json = crate::ritual::canonical_json(&parent_def);
    home.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO rituals (name, version, hash, def, created) VALUES ('legacy-parent', 1, ?1, ?2, 1)",
            params![crate::util::sha256_hex(parent_json.as_bytes()), parent_json],
        )
        .unwrap();

    let err = home
        .call("invoke", json!({"target": "legacy-parent"}))
        .unwrap_err();
    assert_eq!(err.exit, 5, "{err:?}");
    assert!(
        err.message.contains("unpinned child `unpinned-child`") && err.message.contains("open_target"),
        "{err:?}"
    );
}

#[test]
fn new_write_grant_defaults_to_always() {
    let home = Home::new("");
    let dir = home.root.join("w-default");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(
        json!({
            "ritual": "writer",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "arguments": {"root": root, "path": "a.txt", "text": "hi"}}]
        }),
        false,
    );
    let resp = home
        .call(
            "grant",
            json!({
                "ritual": "writer",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root}
            }),
        )
        .unwrap();
    assert_eq!(resp["granted"][0]["hold"], "always", "{resp}");
    let listed = home.call("grant_list", json!({"ritual": "writer"})).unwrap();
    assert_eq!(listed["grants"][0]["hold"], "always", "{listed}");
}

#[test]
fn read_grant_refuses_a_floor() {
    let home = Home::new("");
    home.inscribe_def(definition("s"), false);
    let err = home
        .call(
            "grant",
            json!({
                "ritual": NAME,
                "scopes": [{"reagent": "mail", "select": ["search"]}],
                "on": {"folder": "Inbox"},
                "hold": "always"
            }),
        )
        .unwrap_err();
    assert_eq!(err.exit, 2, "{err:?}");
    assert!(err.message.contains("read") || err.message.contains("floor"), "{err:?}");
}

#[test]
fn regrant_with_new_floor_replaces_row() {
    let home = Home::new("");
    let dir = home.root.join("regrant");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(
        json!({
            "ritual": "writer",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "arguments": {"root": root, "path": "a.txt", "text": "hi"}}]
        }),
        false,
    );
    let base = json!({
        "ritual": "writer",
        "scopes": [{"reagent": "file", "select": ["write_text"]}],
        "on": {"root": root}
    });
    // Initial grant defaults to always.
    home.call("grant", base.clone()).unwrap();
    // Lower to never.
    let mut lower = base.clone();
    lower["hold"] = json!("never");
    home.call("grant", lower).unwrap();

    let rows: i64 = home
        .core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM grants WHERE ritual='writer'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1, "re-granting with a new floor must replace the existing row");

    let listed = home.call("grant_list", json!({"ritual": "writer"})).unwrap();
    assert_eq!(listed["grants"].as_array().unwrap().len(), 1);
    assert!(listed["grants"][0].get("hold").is_none() || listed["grants"][0]["hold"] == "never", "{listed}");

    let floor_audit = home
        .call("audit_list", json!({"action": "grant.floor"}))
        .unwrap();
    let entries = floor_audit.as_array().unwrap();
    assert_eq!(entries.len(), 1, "{floor_audit}");
    assert_eq!(entries[0]["detail"]["from"], "always", "{entries:?}");
    assert_eq!(entries[0]["detail"]["to"], "never", "{entries:?}");

    // Raise back to always.
    let mut raise = base;
    raise["hold"] = json!("always");
    home.call("grant", raise).unwrap();
    let rows_after: i64 = home
        .core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM grants WHERE ritual='writer'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows_after, 1);
}

#[test]
fn confirm_after_revision_keeps_floors_and_open_targets() {
    let home = Home::new("");
    let dir = home.root.join("confirm-floor");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let def = |text: &str| {
        json!({
            "ritual": "rev-writer",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "arguments": {"root": root, "path": "a.txt", "text": text}}]
        })
    };
    home.inscribe_def(def("v1"), false);
    home.call(
        "grant",
        json!({
            "ritual": "rev-writer",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "always",
            "open_targets": true
        }),
    )
    .unwrap();

    // Revise the ritual.
    home.inscribe_def(def("v2"), true);
    let preview = home.call("grant_confirm", json!({"ritual": "rev-writer"})).unwrap();
    assert_eq!(preview["pending"][0]["hold"], "always", "{preview}");
    assert_eq!(preview["pending"][0]["open_targets"], true, "{preview}");
    let new_hash = preview["hash"].as_str().unwrap().to_string();

    let confirmed = home
        .call("grant_confirm", json!({"ritual": "rev-writer", "expected_hash": new_hash}))
        .unwrap();
    assert_eq!(confirmed["approved"], true, "{confirmed}");
    assert_eq!(confirmed["confirmed"][0]["hold"], "always", "{confirmed}");
    assert_eq!(confirmed["confirmed"][0]["open_targets"], true, "{confirmed}");
}

#[test]
fn familiar_cannot_lower_floor() {
    let home = Home::new("");
    let dir = home.root.join("fam-floor");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(
        json!({
            "ritual": "writer",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "arguments": {"root": root, "path": "a.txt", "text": "hi"}}]
        }),
        false,
    );
    home.call(
        "grant",
        json!({
            "ritual": "writer",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "always"
        }),
    )
    .unwrap();

    let err = home
        .core
        .dispatch_as(
            "familiar:scribe",
            "grant",
            json!({
                "ritual": "writer",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root},
                "hold": "never"
            }),
        )
        .unwrap_err();
    assert_eq!(err.exit, 4, "{err:?}");
}

fn insert_legacy_grant(core: &Core, ritual: &str, hash: &str, g: &Grant) {
    // Legacy v12 grant JSON has no `hold` or `open_targets` fields.
    let mut legacy = g.clone();
    legacy.hold = ritual::Floor::Never;
    legacy.open_targets = false;
    let raw = serde_json::to_string(&legacy).unwrap();
    core.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, 100, ?3)",
            params![ritual, raw, hash],
        )
        .unwrap();
}

fn run_migration_13(core: &Core) {
    let mut db = core.db.lock().unwrap();
    let tx = db.transaction().unwrap();
    crate::core::add_grant_floors(&tx, &core.key, &core.cfg).unwrap();
    tx.commit().unwrap();
}

#[test]
fn migration_learns_always_when_all_uses_held() {
    let home = Home::new("");
    let dir = home.root.join("mig-held");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    home.inscribe_def(
        json!({
            "ritual": "held-child",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                       "arguments": {"root": root, "path": "c.txt", "text": "x"}}]
        }),
        false,
    );
    home.inscribe_def(
        json!({
            "ritual": "held-parent",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "w1", "operation": "file.write_text", "hold": true,
                 "arguments": {"root": root, "path": "p.txt", "text": "y"}},
                {"id": "sub", "ritual": "held-child", "version": 1, "arguments": {}}
            ]
        }),
        false,
    );
    let (_, hash, _) = home.core.load_ritual("held-parent", None).unwrap().unwrap();
    let g = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        ..Default::default()
    };
    insert_legacy_grant(&home.core, "held-parent", &hash, &g);

    run_migration_13(&home.core);

    let grants = home.core.grants_for("held-parent", &hash).unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].hold, ritual::Floor::Always);

    let migrated = home.call("audit_list", json!({"action": "grant.floor_migrated"})).unwrap();
    assert_eq!(migrated.as_array().unwrap().len(), 1, "{migrated}");
    assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
}

#[test]
fn migration_leaves_never_when_mixed_and_reports_it() {
    let home = Home::new("");
    let dir = home.root.join("mig-mixed");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // Mixed: one held write, one unheld write.
    home.inscribe_def(
        json!({
            "ritual": "mixed-w",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "w1", "operation": "file.write_text", "hold": true,
                 "arguments": {"root": root, "path": "a.txt", "text": "1"}},
                {"id": "w2", "operation": "file.write_text",
                 "arguments": {"root": root, "path": "b.txt", "text": "2"}}
            ]
        }),
        false,
    );
    // Conditional hold.
    home.inscribe_def(
        json!({
            "ritual": "cond-w",
            "inputs": {"careful": {"type": "boolean"}},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "w", "operation": "file.write_text", "hold": "${inputs.careful}",
                 "arguments": {"root": root, "path": "c.txt", "text": "3"}}
            ]
        }),
        false,
    );

    let g = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        ..Default::default()
    };
    let (_, h_mix, _) = home.core.load_ritual("mixed-w", None).unwrap().unwrap();
    let (_, h_cond, _) = home.core.load_ritual("cond-w", None).unwrap().unwrap();
    insert_legacy_grant(&home.core, "mixed-w", &h_mix, &g);
    insert_legacy_grant(&home.core, "cond-w", &h_cond, &g);

    run_migration_13(&home.core);

    assert_eq!(home.core.grants_for("mixed-w", &h_mix).unwrap()[0].hold, ritual::Floor::Never);
    assert_eq!(home.core.grants_for("cond-w", &h_cond).unwrap()[0].hold, ritual::Floor::Never);

    let reports = home.call("audit_list", json!({"action": "migration.report"})).unwrap();
    let entries = reports.as_array().unwrap();
    assert_eq!(entries.len(), 1, "{reports}");
    let left_never = entries[0]["detail"]["left_never"].as_array().unwrap();
    assert_eq!(left_never.len(), 2, "{reports}");
    assert!(left_never.iter().any(|x| x["ritual"] == "mixed-w" && x["reason"] == "mixed_held_and_unheld"));
    assert!(left_never.iter().any(|x| x["ritual"] == "cond-w" && x["reason"] == "conditional_hold"));
    assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
}

#[test]
fn migration_uses_current_hash_only() {
    let home = Home::new("");
    let dir = home.root.join("mig-hash");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // v1 is held, v2 is unheld. Grant is on v1's hash only (suspended) + v2's hash.
    home.inscribe_def(
        json!({
            "ritual": "evolved",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                       "arguments": {"root": root, "path": "a.txt", "text": "v1"}}]
        }),
        false,
    );
    let (_, h_v1, _) = home.core.load_ritual("evolved", Some(1)).unwrap().unwrap();
    home.inscribe_def(
        json!({
            "ritual": "evolved",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                       "arguments": {"root": root, "path": "a.txt", "text": "v2"}}]
        }),
        true,
    );
    let (_, h_v2, _) = home.core.load_ritual("evolved", Some(2)).unwrap().unwrap();

    let g = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        ..Default::default()
    };
    insert_legacy_grant(&home.core, "evolved", &h_v1, &g);
    insert_legacy_grant(&home.core, "evolved", &h_v2, &g);

    run_migration_13(&home.core);

    // Only current hash (v2) row was rewritten in storage; old hash (v1) row stayed untouched.
    let raw_v1: String = home
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT grant_json FROM grants WHERE ritual='evolved' AND ritual_hash=?1",
            params![h_v1],
            |r| r.get(0),
        )
        .unwrap();
    let stored_v1: Grant = serde_json::from_str(&raw_v1).unwrap();
    assert_eq!(stored_v1.hold, ritual::Floor::Never);
    assert_eq!(home.core.grants_for("evolved", &h_v2).unwrap()[0].hold, ritual::Floor::Always);
    // And on the read side, B1 fail-closed merges the strictest floor across hashes.
    assert_eq!(home.core.grants_for("evolved", &h_v1).unwrap()[0].hold, ritual::Floor::Always);
}

#[test]
fn migration_sets_open_targets_for_confirmed_open_target_rituals() {
    let home = Home::new("");
    let dir = home.root.join("mig-open");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    home.inscribe_def(
        json!({
            "ritual": "open-r",
            "model": "mock/keyword",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "ask", "model": {"prompt": "p", "schema": {"type": "object", "properties": {"p": {"type": "string"}}, "required": ["p"]}}},
                {"id": "w", "operation": "file.write_text", "open_target": true,
                 "arguments": {"root": root, "path": "f.txt", "text": "${steps.ask.output.p}"}}
            ]
        }),
        false,
    );
    let (_, hash, _) = home.core.load_ritual("open-r", None).unwrap().unwrap();
    let g = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        ..Default::default()
    };
    insert_legacy_grant(&home.core, "open-r", &hash, &g);

    run_migration_13(&home.core);

    let grants = home.core.grants_for("open-r", &hash).unwrap();
    assert_eq!(grants.len(), 1);
    assert!(grants[0].open_targets, "confirmed open_target ritual must gain open_targets: true");
    assert_eq!(grants[0].hold, ritual::Floor::Never);

    // Running it succeeds without refusal.
    let run = home.run(json!({"target": "open-r"}));
    assert_eq!(run["outcome"], "returned", "{run}");
}

#[test]
fn migration_is_idempotent() {
    let home = Home::new("");
    let dir = home.root.join("mig-idem");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    home.inscribe_def(
        json!({
            "ritual": "held-r",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                       "arguments": {"root": root, "path": "a.txt", "text": "x"}}]
        }),
        false,
    );
    home.inscribe_def(
        json!({
            "ritual": "mixed-r",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "w1", "operation": "file.write_text", "hold": true,
                 "arguments": {"root": root, "path": "a.txt", "text": "1"}},
                {"id": "w2", "operation": "file.write_text",
                 "arguments": {"root": root, "path": "b.txt", "text": "2"}}
            ]
        }),
        false,
    );
    let g = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        ..Default::default()
    };
    let (_, h1, _) = home.core.load_ritual("held-r", None).unwrap().unwrap();
    let (_, h2, _) = home.core.load_ritual("mixed-r", None).unwrap().unwrap();
    insert_legacy_grant(&home.core, "held-r", &h1, &g);
    insert_legacy_grant(&home.core, "mixed-r", &h2, &g);

    run_migration_13(&home.core);
    let migrated_1 = home.call("audit_list", json!({"action": "grant.floor_migrated"})).unwrap();
    let report_1 = home.call("audit_list", json!({"action": "migration.report"})).unwrap();

    // Run migration 13 a second time: no duplicate rows, no duplicate audit entries.
    run_migration_13(&home.core);
    let migrated_2 = home.call("audit_list", json!({"action": "grant.floor_migrated"})).unwrap();
    let report_2 = home.call("audit_list", json!({"action": "migration.report"})).unwrap();

    assert_eq!(migrated_1, migrated_2);
    assert_eq!(report_1, report_2);
    assert_eq!(home.core.grants_for("held-r", &h1).unwrap().len(), 1);
    assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
}

#[test]
fn behaviour_unchanged_after_migration() {
    let home = Home::new("");
    let dir = home.root.join("mig-behav");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    home.inscribe_def(
        json!({
            "ritual": "f-held",
            "inputs": {"name": {"type": "string"}},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                       "arguments": {"root": root, "path": "${inputs.name}", "text": "h"}}]
        }),
        false,
    );
    home.inscribe_def(
        json!({
            "ritual": "f-unheld",
            "inputs": {"name": {"type": "string"}},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "${inputs.name}", "text": "u"}}]
        }),
        false,
    );
    home.inscribe_def(
        json!({
            "ritual": "f-mixed",
            "inputs": {"p1": {"type": "string"}, "p2": {"type": "string"}},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "w1", "operation": "file.write_text", "hold": true,
                 "arguments": {"root": root, "path": "${inputs.p1}", "text": "m1"}},
                {"id": "w2", "operation": "file.write_text",
                 "arguments": {"root": root, "path": "${inputs.p2}", "text": "m2"}}
            ]
        }),
        false,
    );

    let g = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        ..Default::default()
    };
    for name in ["f-held", "f-unheld", "f-mixed"] {
        let (_, hash, _) = home.core.load_ritual(name, None).unwrap().unwrap();
        insert_legacy_grant(&home.core, name, &hash, &g);
    }

    let snapshot = |tag: &str| {
        let before_pets = home.call("petitions", json!({"status": "pending"})).unwrap().as_array().unwrap().len();
        home.run(json!({"target": "f-held", "args": {"name": format!("held-{tag}.txt")}}));
        let held_wrote = dir.join(format!("held-{tag}.txt")).exists();
        let after_held = home.call("petitions", json!({"status": "pending"})).unwrap().as_array().unwrap().len();

        home.run(json!({"target": "f-unheld", "args": {"name": format!("unheld-{tag}.txt")}}));
        let unheld_wrote = dir.join(format!("unheld-{tag}.txt")).exists();
        let after_unheld = home.call("petitions", json!({"status": "pending"})).unwrap().as_array().unwrap().len();

        home.run(json!({"target": "f-mixed", "args": {"p1": format!("mix1-{tag}.txt"), "p2": format!("mix2-{tag}.txt")}}));
        let mix1_wrote = dir.join(format!("mix1-{tag}.txt")).exists();
        let mix2_wrote = dir.join(format!("mix2-{tag}.txt")).exists();
        let after_mixed = home.call("petitions", json!({"status": "pending"})).unwrap().as_array().unwrap().len();

        (
            held_wrote,
            after_held - before_pets,
            unheld_wrote,
            after_unheld - after_held,
            mix1_wrote,
            mix2_wrote,
            after_mixed - after_unheld,
        )
    };

    let before = snapshot("before");
    run_migration_13(&home.core);
    let after = snapshot("after");

    assert_eq!(before, (false, 1, true, 0, false, true, 1));
    assert_eq!(before, after, "migration 13 must not change held/unheld behaviour");
}

#[test]
fn raised_floor_survives_version_rollback_and_read_side_strictest_across_hashes() {
    let home = Home::new("");
    let dir = home.root.join("rollback-floor");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    let def = |text: &str| {
        json!({
            "ritual": "rb-writer",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "out.txt", "text": text}}]
        })
    };
    home.inscribe_def(def("v1"), false);
    let (_, h1, _) = home.core.load_ritual("rb-writer", Some(1)).unwrap().unwrap();
    home.call(
        "grant",
        json!({
            "ritual": "rb-writer",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never",
            "open_targets": true
        }),
    )
    .unwrap();

    // Revise to v2 and confirm grants.
    home.inscribe_def(def("v2"), true);
    let preview = home.call("grant_confirm", json!({"ritual": "rb-writer"})).unwrap();
    let h2 = preview["hash"].as_str().unwrap().to_string();
    home.call("grant_confirm", json!({"ritual": "rb-writer", "expected_hash": h2}))
        .unwrap();

    // Raise floor to always and close open_targets on v2.
    home.call(
        "grant",
        json!({
            "ritual": "rb-writer",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "always",
            "open_targets": false
        }),
    )
    .unwrap();

    // Remove v2 (rolling back to v1).
    home.call("ritual_remove", json!({"name": "rb-writer", "version": 2}))
        .unwrap();

    // Effective grants for v1 must still have hold=always and open_targets=false.
    let g_v1 = home.core.grants_for("rb-writer", &h1).unwrap();
    assert_eq!(g_v1.len(), 1);
    assert_eq!(g_v1[0].hold, ritual::Floor::Always);
    assert!(!g_v1[0].open_targets);

    // Running v1 must hold the write instead of executing it.
    home.run(json!({"target": "rb-writer"}));
    assert!(!dir.join("out.txt").exists(), "rollback must not lower raised floor");
    let pets = home.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");

    // Even if a stale hash row in storage has hold=never and open_targets=true
    // alongside another hash row with hold=always and open_targets=false, read-side
    // resolution takes the strictest floor and ANDs open_targets.
    let stale_open = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        hold: ritual::Floor::Never,
        open_targets: true,
    };
    home.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('rb-writer', ?1, 50, 'stale-hash')",
            params![serde_json::to_string(&stale_open).unwrap()],
        )
        .unwrap();
    let g_stale = home.core.grants_for("rb-writer", "stale-hash").unwrap();
    assert_eq!(g_stale[0].hold, ritual::Floor::Always);
    assert!(!g_stale[0].open_targets);
}

#[test]
fn regrant_without_hold_keeps_prior_floor() {
    let home = Home::new("");
    let dir = home.root.join("keep-floor");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(
        json!({
            "ritual": "keep-w",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "a.txt", "text": "ok"}}]
        }),
        false,
    );
    home.call(
        "grant",
        json!({
            "ritual": "keep-w",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never"
        }),
    )
    .unwrap();
    // Re-grant with open_targets: true and NO `hold` field -> floor must stay `never`.
    let resp = home
        .call(
            "grant",
            json!({
                "ritual": "keep-w",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root},
                "open_targets": true
            }),
        )
        .unwrap();
    assert!(resp["granted"][0].get("hold").is_none(), "omitting hold must preserve never: {resp}");
    assert_eq!(resp["granted"][0]["open_targets"], true, "{resp}");
}

#[test]
fn migration_unresolved_child_learns_nothing_and_mcp_read_stays_unfloored() {
    let home = Home::new(
        "mcp_reagents:\n  ext:\n    command: ['true']\n    tools:\n      fetch: {effect: read}\n",
    );
    let dir = home.root.join("mig-unres");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // 1. Ritual referencing a missing child ritual (inserted directly in storage).
    let parent_def = crate::ritual::parse_file(&format!(
        r#"
ritual: orphan-parent
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root}"}}}}
steps:
  - id: w
    operation: file.write_text
    hold: true
    arguments: {{root: "{root}", path: "a.txt", text: "x"}}
  - id: missing
    ritual: vanished-child
    version: 1
    arguments: {{}}
"#
    ))
    .unwrap();
    let parent_json = crate::ritual::canonical_json(&parent_def);
    let parent_hash = crate::util::sha256_hex(parent_json.as_bytes());
    home.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO rituals (name, version, hash, def, created) VALUES ('orphan-parent', 1, ?1, ?2, 1)",
            params![parent_hash, parent_json],
        )
        .unwrap();
    let g_write = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        ..Default::default()
    };
    insert_legacy_grant(&home.core, "orphan-parent", &parent_hash, &g_write);

    // 2. Ritual with an MCP read tool marked hold: true.
    let mcp_def = crate::ritual::parse_file(
        r#"
ritual: mcp-reader
reagents:
  ext: {select: [fetch]}
requires:
  - {reagent: ext, action: fetch}
steps:
  - id: f
    operation: ext.fetch
    hold: true
    arguments: {}
"#,
    )
    .unwrap();
    let mcp_json = crate::ritual::canonical_json(&mcp_def);
    let mcp_hash = crate::util::sha256_hex(mcp_json.as_bytes());
    home.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO rituals (name, version, hash, def, created) VALUES ('mcp-reader', 1, ?1, ?2, 1)",
            params![mcp_hash, mcp_json],
        )
        .unwrap();
    let g_mcp = Grant {
        reagent: "ext".into(),
        action: "fetch".into(),
        on: BTreeMap::new(),
        into: BTreeMap::new(),
        ..Default::default()
    };
    insert_legacy_grant(&home.core, "mcp-reader", &mcp_hash, &g_mcp);

    run_migration_13(&home.core);

    // Unresolved child -> learned nothing (still never) and reported.
    assert_eq!(
        home.core.grants_for("orphan-parent", &parent_hash).unwrap()[0].hold,
        ritual::Floor::Never
    );
    // MCP read tool classified via config -> never gets a floor.
    assert_eq!(
        home.core.grants_for("mcp-reader", &mcp_hash).unwrap()[0].hold,
        ritual::Floor::Never
    );
    let reports = home.call("audit_list", json!({"action": "migration.report"})).unwrap();
    let left_never = reports[0]["detail"]["left_never"].as_array().unwrap();
    assert!(
        left_never
            .iter()
            .any(|x| x["ritual"] == "orphan-parent" && x["reason"] == "unresolved_child"),
        "{reports}"
    );
}

#[test]
fn grant_uses_cross_hash_effective_floor_and_rewrites_all_hashes() {
    let home = Home::new("");
    let dir = home.root.join("cross-hash");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    let def = |txt: &str| {
        json!({
            "ritual": "xh-w",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "a.txt", "text": txt}}]
        })
    };
    home.inscribe_def(def("v1"), false);
    let (_, h1, _) = home.core.load_ritual("xh-w", Some(1)).unwrap().unwrap();
    home.inscribe_def(def("v2"), true);
    let (_, h2, _) = home.core.load_ritual("xh-w", Some(2)).unwrap().unwrap();

    // Inject h1 with hold=always and h2 with hold=never.
    let g_always = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        hold: ritual::Floor::Always,
        open_targets: false,
    };
    let g_never = Grant {
        hold: ritual::Floor::Never,
        ..g_always.clone()
    };
    {
        let db = home.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('xh-w', ?1, 1, ?2)",
            params![serde_json::to_string(&g_always).unwrap(), h1],
        )
        .unwrap();
        db.execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('xh-w', ?1, 2, ?2)",
            params![serde_json::to_string(&g_never).unwrap(), h2],
        )
        .unwrap();
    }

    // Re-granting h2 with open_targets: true (no --hold) must keep cross-hash `always`,
    // never copy h2's stale `never` over h1's `always`.
    let resp = home
        .call(
            "grant",
            json!({
                "ritual": "xh-w",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root},
                "open_targets": true
            }),
        )
        .unwrap();
    assert_eq!(resp["granted"][0]["hold"], "always", "{resp}");
    assert_eq!(resp["granted"][0]["open_targets"], true, "{resp}");
    assert_eq!(home.core.grants_for("xh-w", &h1).unwrap()[0].hold, ritual::Floor::Always);
    assert_eq!(home.core.grants_for("xh-w", &h2).unwrap()[0].hold, ritual::Floor::Always);

    // None branch: remove h2's row (leaving only h1=always), then add h2 with hold=never.
    // Non-local actor must be refused because cross-hash lowers_floor is true.
    home.core
        .db
        .lock()
        .unwrap()
        .execute("DELETE FROM grants WHERE ritual='xh-w' AND ritual_hash=?1", params![h2])
        .unwrap();
    // To avoid pending_bindings conflict, test on a fresh v3 hash with no pending bindings?
    // Actually pending_bindings sees h1, so re-granting on h1 after inserting a stale h_old=always:
    home.core
        .db
        .lock()
        .unwrap()
        .execute("DELETE FROM grants WHERE ritual='xh-w'", [])
        .unwrap();
    home.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('xh-w', ?1, 1, NULL)",
            params![serde_json::to_string(&g_always).unwrap()],
        )
        .unwrap();
    home.call(
        "operator_add",
        json!({"name": "chartered", "template": "admin", "key": crate::keys::generate().public().text()}),
    )
    .unwrap();
    {
        let err = home
            .core
            .dispatch_operator(
                "chartered",
                Some("admin"),
                "grant",
                json!({
                    "ritual": "xh-w",
                    "scopes": [{"reagent": "file", "select": ["write_text"]}],
                    "on": {"root": root},
                    "hold": "never"
                }),
            )
            .unwrap_err();
        assert_eq!(err.exit, 4, "{err:?}");
    }
    // Local owner lowering in the None branch rewrites the other hash row too.
    home.call(
        "grant",
        json!({
            "ritual": "xh-w",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never"
        }),
    )
    .unwrap();
    assert_eq!(home.core.grants_for("xh-w", &h2).unwrap()[0].hold, ritual::Floor::Never);
}

#[test]
fn grant_transaction_rechecks_pure_raise_when_presence_skipped() {
    let home = Home::new("");
    let dir = home.root.join("tx-recheck");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(
        json!({
            "ritual": "tx-w",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "a.txt", "text": "x"}}]
        }),
        false,
    );
    let raise_params = json!({
        "ritual": "tx-w",
        "scopes": [{"reagent": "file", "select": ["write_text"]}],
        "on": {"root": root},
        "hold": "always"
    });
    // No prior row at current hash -> presence_skipped=true MUST be refused inside the tx.
    let _owner = crate::core::principal::PrincipalGuard::enter(
        crate::core::principal::PrincipalId::Owner,
    );
    let err = home
        .core
        .grant_for_hash_checked(raise_params.clone(), None, true)
        .unwrap_err();
    assert_eq!(err.exit, 4, "{err:?}");
    assert!(err.message.contains(crate::presence::PRESENCE_HINT), "{err:?}");

    // Now grant with hold=never; raising with presence_skipped=true succeeds.
    home.call(
        "grant",
        json!({
            "ritual": "tx-w",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never"
        }),
    )
    .unwrap();
    let ok = home
        .core
        .grant_for_hash_checked(raise_params, None, true)
        .unwrap();
    assert_eq!(ok["granted"][0]["hold"], "always", "{ok}");
}

#[test]
fn raising_floor_on_open_target_ritual_needs_no_confirm() {
    let home = Home::new("");
    let dir = home.root.join("open-raise");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(
        json!({
            "ritual": "open-raise-r",
            "model": "mock/keyword",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "ask", "model": {"prompt": "p", "schema": {"type": "object", "properties": {"p": {"type": "string"}}, "required": ["p"]}}},
                {"id": "w", "operation": "file.write_text", "open_target": true,
                 "arguments": {"root": root, "path": "f.txt", "text": "${steps.ask.output.p}"}}
            ]
        }),
        false,
    );
    // Initial grant requires confirm: true.
    home.call(
        "grant",
        json!({
            "ritual": "open-raise-r",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never",
            "confirm": true
        }),
    )
    .unwrap();
    // Raising the floor on the existing atom must NOT require confirm: true!
    let raised = home
        .call(
            "grant",
            json!({
                "ritual": "open-raise-r",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root},
                "hold": "always"
            }),
        )
        .unwrap();
    assert_eq!(raised["granted"][0]["hold"], "always", "{raised}");
}

#[test]
fn migration_open_targets_propagates_across_two_versions_preserving_behaviour() {
    let home = Home::new("");
    let dir = home.root.join("mig-open-2v");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    let def = |tag: &str| {
        json!({
            "ritual": "open-2v",
            "model": "mock/keyword",
            "inputs": {"fname": {"type": "string"}},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "ask", "model": {"prompt": tag, "schema": {"type": "object", "properties": {"p": {"type": "string"}}, "required": ["p"]}}},
                {"id": "w", "operation": "file.write_text", "open_target": true,
                 "arguments": {"root": root, "path": "${inputs.fname}", "text": "${steps.ask.output.p}"}}
            ]
        })
    };
    home.inscribe_def(def("v1"), false);
    let (_, h1, _) = home.core.load_ritual("open-2v", Some(1)).unwrap().unwrap();
    home.inscribe_def(def("v2"), true);
    let (_, h2, _) = home.core.load_ritual("open-2v", Some(2)).unwrap().unwrap();

    let g = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        ..Default::default()
    };
    // Legacy grant rows exist on BOTH v1 and v2 hashes (neither has open_targets set yet).
    insert_legacy_grant(&home.core, "open-2v", &h1, &g);
    insert_legacy_grant(&home.core, "open-2v", &h2, &g);

    run_migration_13(&home.core);

    let effective = home.core.grants_for("open-2v", &h2).unwrap();
    assert_eq!(effective.len(), 1);
    assert!(effective[0].open_targets, "cross-hash AND must keep open_targets true after migration");
    assert_eq!(effective[0].hold, ritual::Floor::Never);

    // Running v2 succeeds unheld (writes file, zero petitions), identical to pre-migration.
    let run = home.run(json!({"target": "open-2v", "args": {"fname": "after.txt"}}));
    assert_eq!(run["outcome"], "returned", "{run}");
    assert!(dir.join("after.txt").exists(), "open_target step must run unheld after migration");
    assert!(home.call("petitions", json!({"status": "pending"})).unwrap().as_array().unwrap().is_empty());
}

#[test]
fn operator_cannot_lower_when_current_hash_is_never_and_other_hash_is_always() {
    let home = Home::new("");
    let dir = home.root.join("op-cross-lower");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    let def = |txt: &str| {
        json!({
            "ritual": "op-xh",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "a.txt", "text": txt}}]
        })
    };
    home.inscribe_def(def("v1"), false);
    let (_, h1, _) = home.core.load_ritual("op-xh", Some(1)).unwrap().unwrap();
    home.inscribe_def(def("v2"), true);
    let (_, h2, _) = home.core.load_ritual("op-xh", Some(2)).unwrap().unwrap();

    let g_always = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: BTreeMap::new(),
        hold: ritual::Floor::Always,
        open_targets: false,
    };
    let g_never = Grant {
        hold: ritual::Floor::Never,
        ..g_always.clone()
    };
    {
        let db = home.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('op-xh', ?1, 1, ?2)",
            params![serde_json::to_string(&g_always).unwrap(), h1],
        )
        .unwrap();
        db.execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('op-xh', ?1, 2, ?2)",
            params![serde_json::to_string(&g_never).unwrap(), h2],
        )
        .unwrap();
    }

    home.call(
        "operator_add",
        json!({"name": "chartered", "template": "admin", "key": crate::keys::generate().public().text()}),
    )
    .unwrap();
    let err = home
        .core
        .dispatch_operator(
            "chartered",
            Some("admin"),
            "grant",
            json!({
                "ritual": "op-xh",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root},
                "hold": "never"
            }),
        )
        .unwrap_err();
    assert_eq!(err.exit, 4, "{err:?}");
    assert!(err.message.contains("requires the owner"), "{err:?}");
}

#[test]
fn hold_model_floor_holds_model_tainted_writes_and_allows_pure_writes() {
    let home = Home::new("");
    let dir = home.root.join("model-floor-root");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // 1. Model-tainted argument (transitive through `data.trim`) MUST be held under `hold: model`.
    home.inscribe_def(
        json!({
            "ritual": "model-write",
            "model": "mock/keyword",
            "inputs": {"text": "string"},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {
                    "id": "ask",
                    "model": {
                        "prompt": "${inputs.text}",
                        "schema": {
                            "type": "object",
                            "properties": {"category": {"type": "string"}},
                            "required": ["category"]
                        }
                    }
                },
                {
                    "id": "clean",
                    "operation": "data.trim",
                    "arguments": {"text": "${steps.ask.output.category}"}
                },
                {
                    "id": "w",
                    "operation": "file.write_text",
                    "arguments": {"root": root, "path": "tainted.txt", "text": "${steps.clean.output}"}
                }
            ]
        }),
        false,
    );
    home.grant_file_write("model-write", root, Some("model"));
    let ended = home.run_to_end("model-write", json!({"text": "invoice #1"}));
    assert_eq!(ended["outcome"], "held");
    assert!(!dir.join("tainted.txt").exists(), "model-tainted write must be held");
    let pets = home.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1);
    assert_eq!(pets[0]["ritual"], "model-write");

    // 2. Implicit control-flow taint (write literal inside `if` branched on model output) MUST be held.
    home.inscribe_def(
        json!({
            "ritual": "branch-taint-write",
            "model": "mock/keyword",
            "inputs": {"text": "string"},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {
                    "id": "ask",
                    "model": {
                        "prompt": "${inputs.text}",
                        "schema": {
                            "type": "object",
                            "properties": {"category": {"type": "string"}},
                            "required": ["category"]
                        }
                    }
                },
                {
                    "if": "steps.ask.output.category != ''",
                    "then": [{
                        "id": "w",
                        "operation": "file.write_text",
                        "arguments": {"root": root, "path": "branched.txt", "text": "literal"}
                    }]
                }
            ]
        }),
        false,
    );
    home.grant_file_write("branch-taint-write", root, Some("model"));
    home.run_to_end("branch-taint-write", json!({"text": "invoice #1"}));
    assert!(
        !dir.join("branched.txt").exists(),
        "model-conditioned branch write must be held under hold: model"
    );

    // 3. Pure deterministic write (inputs + data.trim, zero model steps) runs UNHELD under `hold: model`!
    home.inscribe_def(
        json!({
            "ritual": "pure-write",
            "inputs": {"text": "string"},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0},
            "steps": [
                {
                    "id": "clean",
                    "operation": "data.trim",
                    "arguments": {"text": "${inputs.text}"}
                },
                {
                    "id": "w",
                    "operation": "file.write_text",
                    "arguments": {"root": root, "path": "pure.txt", "text": "${steps.clean.output}"}
                }
            ]
        }),
        false,
    );
    home.grant_file_write("pure-write", root, Some("model"));
    let ended = home.run_to_end("pure-write", json!({"text": "  hello  "}));
    assert_eq!(ended["outcome"], "returned");
    assert_eq!(std::fs::read_to_string(dir.join("pure.txt")).unwrap(), "hello");
}

fn floor_flow_ask() -> Value {
    json!({
        "id": "ask",
        "model": {
            "prompt": "${inputs.text}",
            "schema": {
                "type": "object",
                "properties": {"category": {"type": "string"}},
                "required": ["category"]
            }
        }
    })
}

fn floor_flow_literal_writer(home: &Home, name: &str, root: &str, path: &str) {
    home.inscribe_def(
        json!({
            "ritual": name,
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0},
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": path, "text": "literal"}}]
        }),
        false,
    );
    home.grant_file_write(name, root, Some("model"));
}

fn pending_petitions(home: &Home) -> usize {
    home.call("petitions", json!({"status": "pending"}))
        .unwrap()
        .as_array()
        .unwrap()
        .len()
}

#[test]
fn hold_model_floor_follows_model_control_into_child_rituals() {
    let home = Home::new("");
    let dir = home.root.join("floor-child");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    floor_flow_literal_writer(&home, "lit-write", root, "child.txt");
    // A middle ritual with no model step and no arguments of its own.
    home.inscribe_def(
        json!({
            "ritual": "lit-middle",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0},
            "steps": [{"id": "sub", "ritual": "lit-write", "version": 1, "arguments": {}}]
        }),
        false,
    );
    home.grant_file_write("lit-middle", root, Some("model"));

    // The child's write has literal arguments and the child takes no inputs:
    // only the call site depends on the model.
    for (parent, child) in [("branch-child", "lit-write"), ("branch-grandchild", "lit-middle")] {
        home.inscribe_def(
            json!({
                "ritual": parent,
                "model": "mock/keyword",
                "inputs": {"text": "string"},
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "steps": [
                    floor_flow_ask(),
                    {
                        "if": "steps.ask.output.category != ''",
                        "then": [{"id": "sub", "ritual": child, "version": 1, "arguments": {}}]
                    }
                ]
            }),
            false,
        );
        home.grant_file_write(parent, root, Some("model"));
        let before = pending_petitions(&home);
        home.run_to_end(parent, json!({"text": "invoice #1"}));
        assert!(
            !dir.join("child.txt").exists(),
            "{parent}: a write in a child called from a model-conditioned branch must be held"
        );
        assert_eq!(pending_petitions(&home), before + 1, "{parent}: one petition filed");
    }

    // A child called with no model in sight still writes unheld.
    home.inscribe_def(
        json!({
            "ritual": "plain-parent",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0},
            "steps": [{"id": "sub", "ritual": "lit-middle", "version": 1, "arguments": {}}]
        }),
        false,
    );
    home.grant_file_write("plain-parent", root, Some("model"));
    let ended = home.run_to_end("plain-parent", json!({}));
    assert_eq!(ended["outcome"], "returned");
    assert_eq!(std::fs::read_to_string(dir.join("child.txt")).unwrap(), "literal");
}

#[test]
fn hold_model_floor_follows_model_control_through_step_status() {
    let home = Home::new("");
    let dir = home.root.join("floor-skipped");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // The marker's status says which way a model-conditioned branch went; a
    // write gated on it after the block depends on the model. Both the
    // skipped and the taken direction are covered.
    for (name, condition, probe) in [
        ("skip-probe", "steps.ask.output.category == 'nope'", "steps.marker.status == 'skipped'"),
        ("skip-probe-output", "steps.ask.output.category == 'nope'", "steps.marker.output == null"),
        ("taken-probe", "steps.ask.output.category != 'nope'", "steps.marker.status == 'returned'"),
    ] {
        let path = format!("{name}.txt");
        home.inscribe_def(
            json!({
                "ritual": name,
                "model": "mock/keyword",
                "inputs": {"text": "string"},
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "steps": [
                    floor_flow_ask(),
                    {
                        "if": condition,
                        "then": [{"id": "marker", "operation": "data.trim", "arguments": {"text": " x "}}]
                    },
                    {
                        "if": probe,
                        "then": [{"id": "w", "operation": "file.write_text",
                                  "arguments": {"root": root, "path": path, "text": "literal"}}]
                    }
                ]
            }),
            false,
        );
        home.grant_file_write(name, root, Some("model"));
        let before = pending_petitions(&home);
        home.run_to_end(name, json!({"text": "invoice #1"}));
        assert!(
            !dir.join(&path).exists(),
            "{name}: a write gated on a model-conditioned step's status must be held"
        );
        assert_eq!(pending_petitions(&home), before + 1, "{name}: one petition filed");
    }

    // The same shape with a condition on an input, and no model, stays unheld.
    home.inscribe_def(
        json!({
            "ritual": "input-probe",
            "inputs": {"text": "string"},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0},
            "steps": [
                {
                    "if": "inputs.text == 'nope'",
                    "then": [{"id": "marker", "operation": "data.trim", "arguments": {"text": " x "}}]
                },
                {
                    "if": "steps.marker.status == 'skipped'",
                    "then": [{"id": "w", "operation": "file.write_text",
                              "arguments": {"root": root, "path": "input-probe.txt", "text": "literal"}}]
                }
            ]
        }),
        false,
    );
    home.grant_file_write("input-probe", root, Some("model"));
    let ended = home.run_to_end("input-probe", json!({"text": "hello"}));
    assert_eq!(ended["outcome"], "returned");
    assert_eq!(std::fs::read_to_string(dir.join("input-probe.txt")).unwrap(), "literal");
}

#[test]
fn hold_model_floor_follows_a_model_fallback_into_the_step_output() {
    let home = Home::new("");
    let dir = home.root.join("floor-fallback");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // `parse` has no model in its arguments, but it fails and its output is
    // then the fallback's, which a model produced.
    home.inscribe_def(
        json!({
            "ritual": "fallback-write",
            "model": "mock/keyword",
            "inputs": {"text": "string"},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {
                    "id": "parse",
                    "operation": "data.parse_json",
                    "arguments": {"text": "not json"},
                    "fallback": [floor_flow_ask()]
                },
                {
                    "id": "w",
                    "operation": "file.write_text",
                    "arguments": {"root": root, "path": "fallback.txt",
                                  "text": "${steps.parse.output.category}"}
                }
            ]
        }),
        false,
    );
    home.grant_file_write("fallback-write", root, Some("model"));
    let ended = home.run_to_end("fallback-write", json!({"text": "invoice #1"}));
    assert_eq!(ended["outcome"], "held", "{ended}");
    assert!(
        !dir.join("fallback.txt").exists(),
        "a write fed by a model fallback must be held under hold: model"
    );
    assert_eq!(pending_petitions(&home), 1);
}

/// A ritual under a `hold: model` grant on `root`, run to its end. Returns the
/// ended record; the caller checks what was written and what was held.
fn floor_flow_run(home: &Home, name: &str, root: &str, extra: Value) -> Value {
    let mut def = json!({
        "ritual": name,
        "model": "mock/keyword",
        "inputs": {"text": "string"},
        "reagents": {"file": {"select": ["write_text"]}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
    });
    for (k, v) in extra.as_object().unwrap() {
        def[k] = v.clone();
    }
    home.inscribe_def(def, false);
    home.grant_file_write(name, root, Some("model"));
    home.run_to_end(name, json!({"text": "invoice #1"}))
}

fn floor_flow_write(root: &str, path: &str, text: &str) -> Value {
    json!({"id": "w", "operation": "file.write_text",
           "arguments": {"root": root, "path": path, "text": text}})
}

/// Fails whenever the model's category is not JSON, which it never is.
fn floor_flow_model_dependent_failure(fallback: Value) -> Value {
    json!({
        "id": "parse",
        "operation": "data.parse_json",
        "arguments": {"text": "${steps.ask.output.category}"},
        "fallback": fallback
    })
}

#[test]
fn hold_model_floor_holds_writes_in_the_fallback_of_a_model_dependent_failure() {
    let home = Home::new("");
    let dir = home.root.join("floor-fail-fallback");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    floor_flow_literal_writer(&home, "lit-write", root, "child.txt");

    // A literal write directly in the fallback.
    floor_flow_run(&home, "fallback-direct", root, json!({"steps": [
        floor_flow_ask(),
        floor_flow_model_dependent_failure(json!([floor_flow_write(root, "direct.txt", "literal")])),
    ]}));
    assert!(!dir.join("direct.txt").exists(), "fallback write after a model-dependent failure");
    assert_eq!(pending_petitions(&home), 1);

    // The same through a child ritual.
    floor_flow_run(&home, "fallback-child", root, json!({"steps": [
        floor_flow_ask(),
        floor_flow_model_dependent_failure(
            json!([{"id": "sub", "ritual": "lit-write", "version": 1, "arguments": {}}])),
    ]}));
    assert!(!dir.join("child.txt").exists(), "child write in such a fallback");
    assert_eq!(pending_petitions(&home), 2);

    // A fallback after a failure no model had a part in stays unheld.
    home.inscribe_def(
        json!({
            "ritual": "fallback-plain",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0},
            "steps": [{
                "id": "parse",
                "operation": "data.parse_json",
                "arguments": {"text": "not json"},
                "fallback": [floor_flow_write(root, "plain.txt", "literal")]
            }]
        }),
        false,
    );
    home.grant_file_write("fallback-plain", root, Some("model"));
    let ended = home.run_to_end("fallback-plain", json!({}));
    assert_eq!(ended["outcome"], "returned", "{ended}");
    assert_eq!(std::fs::read_to_string(dir.join("plain.txt")).unwrap(), "literal");
}

#[test]
fn hold_model_floor_holds_cleanup_writes_after_a_model_dependent_failure() {
    let home = Home::new("");
    let dir = home.root.join("floor-finally");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    let ended = floor_flow_run(&home, "finally-probe", root, json!({
        "steps": [
            floor_flow_ask(),
            {"id": "parse", "operation": "data.parse_json",
             "arguments": {"text": "${steps.ask.output.category}"}},
            {"id": "after", "operation": "data.trim", "arguments": {"text": " x "}},
        ],
        "finally": [{
            "if": "steps.after.status == 'skipped'",
            "then": [floor_flow_write(root, "cleanup.txt", "literal")]
        }]
    }));
    assert_ne!(ended["outcome"], "returned", "{ended}");
    assert!(!dir.join("cleanup.txt").exists(), "cleanup write gated on a model-dependent failure");
    assert_eq!(pending_petitions(&home), 1);
}

#[test]
fn hold_model_floor_holds_writes_fed_by_loop_counts_after_model_dependent_items() {
    let home = Home::new("");
    let dir = home.root.join("floor-each");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // Items fail because of the model; nothing tainted is left in their frames.
    floor_flow_run(&home, "each-failures", root, json!({"steps": [
        {"id": "loop", "each": "t in [\"a\", \"b\"]", "on_failure": "continue", "steps": [
            floor_flow_ask(),
            {"id": "parse", "operation": "data.parse_json",
             "arguments": {"text": "${steps.ask.output.category}"}},
        ]},
        {"if": "steps.loop.counts.returned == 0 and steps.loop.counts.failed >= 0 and steps.loop.counts.invalid >= 0",
         "then": [floor_flow_write(root, "counts.txt", "literal")]},
    ]}));
    assert!(!dir.join("counts.txt").exists(), "loop counts after model-dependent item failures");
    assert_eq!(pending_petitions(&home), 1);

    // A child abstains through its model but returns a literal.
    home.inscribe_def(
        json!({
            "ritual": "quiet-child",
            "model": "mock/keyword",
            "steps": [
                {"id": "a", "model": {"prompt": "x", "abstain_if": "true"}},
                {"id": "v", "operation": "data.trim", "arguments": {"text": " fixed "}}
            ],
            "return": {"value": "${steps.v.output}"}
        }),
        false,
    );
    floor_flow_run(&home, "each-abstains", root, json!({"steps": [
        {"id": "loop", "each": "t in [\"a\", \"b\"]", "steps": [
            {"id": "sub", "ritual": "quiet-child", "version": 1, "arguments": {}},
        ]},
        {"if": "steps.loop.counts.abstained > 0",
         "then": [floor_flow_write(root, "abstained.txt", "literal")]},
    ]}));
    assert!(!dir.join("abstained.txt").exists(), "loop counts after a child abstained by its model");
    assert_eq!(pending_petitions(&home), 2);
}

#[test]
fn hold_model_floor_survives_revive() {
    let home = Home::new("");
    let dir = home.root.join("floor-revive");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // `ask` spends the only request, so `pad` exhausts the first run;
    // the revived run restores `clean` from a checkpoint.
    let first = floor_flow_run(&home, "revive-write", root, json!({
        "mana": {"requests": 1, "time": "10s"},
        "steps": [
            floor_flow_ask(),
            {"id": "clean", "operation": "data.trim",
             "arguments": {"text": "${steps.ask.output.category}"}},
            {"id": "pad", "model": {"prompt": "exhaust"}},
            floor_flow_write(root, "revived.txt", "${steps.clean.output}"),
        ]
    }));
    assert_eq!(first["outcome"], "exhausted", "{first}");
    let revived = home.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = home
        .call("wait", json!({"summon": revived["summon"], "timeout_ms": 20000}))
        .unwrap();
    assert_eq!(done["outcome"], "held", "{done}");
    assert!(!dir.join("revived.txt").exists(), "a restored model-derived value must still be held");
    assert_eq!(pending_petitions(&home), 1);
}

/// Cleanup steps are checkpointed and restored like any other, so a model
/// step that exists only in `finally` keeps its mark across a revive.
#[test]
fn hold_model_floor_survives_revive_of_a_model_step_only_in_cleanup() {
    let home = Home::new("");
    let dir = home.root.join("floor-revive-cleanup");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let first = floor_flow_run(&home, "revive-cleanup-write", root, json!({
        "mana": {"requests": 1, "time": "10s"},
        "steps": [{"id": "noop", "operation": "data.trim", "arguments": {"text": " x "}}],
        "finally": [
            floor_flow_ask(),
            {"id": "clean", "operation": "data.trim",
             "arguments": {"text": "${steps.ask.output.category}"}},
            {"id": "pad", "model": {"prompt": "exhaust"}},
            floor_flow_write(root, "revived.txt", "${steps.clean.output}"),
        ]
    }));
    assert_ne!(first["outcome"], "returned", "{first}");
    assert!(!dir.join("revived.txt").exists(), "{first}");
    let revived = home.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = home.wait_run(revived["summon"].as_str().unwrap());
    assert!(!dir.join("revived.txt").exists(), "a restored model-derived value in cleanup must still be held: {done}");
    assert_eq!(pending_petitions(&home), 1, "{done}");
}

#[test]
fn hold_model_floor_holds_after_failures_on_model_values_outside_operations() {
    let home = Home::new("");
    let dir = home.root.join("floor-consult");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    // A model-derived value whose type the checker cannot see.
    let parsed = json!({"id": "j", "operation": "data.parse_json",
                        "arguments": {"text": "\"${steps.ask.output.category}\""}});

    // An `if` whose condition fails on a model-derived value, inside a
    // lenient loop: no operation ran, yet the counts depend on the model.
    floor_flow_run(&home, "if-fails", root, json!({"steps": [
        floor_flow_ask(),
        parsed.clone(),
        {"id": "loop", "each": "t in [\"a\"]", "on_failure": "continue", "steps": [
            {"if": "steps.j.output", "then": [
                {"id": "m", "operation": "data.trim", "arguments": {"text": " x "}}]},
        ]},
        {"if": "steps.loop.counts.returned == 0 and steps.loop.counts.failed >= 0 and steps.loop.counts.invalid >= 0",
         "then": [floor_flow_write(root, "if-fails.txt", "literal")]},
    ]}));
    assert!(!dir.join("if-fails.txt").exists(), "counts after a condition failed on a model value");
    assert_eq!(pending_petitions(&home), 1);

    // A child that refuses a model-derived input the same way.
    home.inscribe_def(
        json!({
            "ritual": "wants-bool",
            "inputs": {"flag": "boolean"},
            "mana": {"requests": 0},
            "steps": [{"id": "v", "operation": "data.trim", "arguments": {"text": " x "}}]
        }),
        false,
    );
    floor_flow_run(&home, "input-refused", root, json!({"steps": [
        floor_flow_ask(),
        parsed,
        {"id": "loop", "each": "t in [\"a\"]", "on_failure": "continue", "steps": [
            {"id": "sub", "ritual": "wants-bool", "version": 1,
             "arguments": {"flag": "${steps.j.output}"}},
        ]},
        {"if": "steps.loop.counts.returned == 0 and steps.loop.counts.failed >= 0 and steps.loop.counts.invalid >= 0",
         "then": [floor_flow_write(root, "input-refused.txt", "literal")]},
    ]}));
    assert!(!dir.join("input-refused.txt").exists(), "counts after a child refused a model value");
    assert_eq!(pending_petitions(&home), 2);
}

#[test]
fn hold_model_floor_leaves_cleanup_unheld_after_a_deterministic_failure() {
    let home = Home::new("");
    let dir = home.root.join("floor-cleanup-plain");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // The model ran earlier, but the step that ended the run had no part of it.
    let ended = floor_flow_run(&home, "cleanup-plain", root, json!({
        "steps": [
            floor_flow_ask(),
            {"id": "parse", "operation": "data.parse_json", "arguments": {"text": "not json"}},
        ],
        "finally": [floor_flow_write(root, "cleanup.txt", "literal")]
    }));
    assert_ne!(ended["outcome"], "returned", "{ended}");
    assert_eq!(std::fs::read_to_string(dir.join("cleanup.txt")).unwrap(), "literal");
    assert_eq!(pending_petitions(&home), 0);
}

/// A model step that always abstains.
fn abstain_ask() -> Value {
    json!({"id": "ask", "model": {"prompt": "x", "abstain_if": "true"}})
}

fn abstain_call(child: &str, arguments: Value) -> Value {
    json!({"id": "sub", "ritual": child, "version": 1, "arguments": arguments})
}

/// A ritual whose write has literal arguments, or the path it is given,
/// under a `never` grant unless `hold` says otherwise.
fn abstain_writer(home: &Home, name: &str, root: &str, path: Option<&str>, hold: &str, step: Value) {
    let mut w = json!({"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": path.unwrap_or("${inputs.path}"), "text": "literal"}});
    for (k, v) in step.as_object().unwrap() {
        w[k] = v.clone();
    }
    let mut def = json!({
        "ritual": name,
        "reagents": {"file": {"select": ["write_text"]}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "mana": {"requests": 0},
        "steps": [w]
    });
    if path.is_none() {
        def["inputs"] = json!({"path": "string"});
    }
    home.inscribe_def(def, false);
    home.grant_file_write(name, root, Some(hold));
}

/// A ritual under a `hold: never` grant on `root`, run to its end.
fn abstain_flow_run(home: &Home, name: &str, root: &str, extra: Value) -> Value {
    abstain_flow_run_held(home, name, root, "never", extra)
}

fn abstain_flow_run_held(home: &Home, name: &str, root: &str, hold: &str, extra: Value) -> Value {
    let mut def = json!({
        "ritual": name,
        "model": "mock/keyword",
        "reagents": {"file": {"select": ["write_text"]}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
    });
    for (k, v) in extra.as_object().unwrap() {
        def[k] = v.clone();
    }
    home.inscribe_def(def, false);
    home.grant_file_write(name, root, Some(hold));
    home.run_to_end(name, json!({}))
}

fn assert_denied(ended: &Value, what: &str) {
    assert!(
        ended.to_string().contains("an abstained result cannot authorize a write"),
        "{what}: expected the abstention denial, got {ended}"
    );
}

#[test]
fn abstention_denies_writes_in_child_and_grandchild_rituals() {
    let home = Home::new("");
    let dir = home.root.join("abstain-child");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    abstain_writer(&home, "lit-write", root, Some("child.txt"), "never", json!({}));
    home.inscribe_def(
        json!({
            "ritual": "lit-middle",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0},
            "steps": [abstain_call("lit-write", json!({}))]
        }),
        false,
    );
    home.grant_file_write("lit-middle", root, Some("never"));

    for (parent, child) in [("abstain-then-child", "lit-write"), ("abstain-then-grandchild", "lit-middle")] {
        let ended = abstain_flow_run(&home, parent, root, json!({"steps": [
            abstain_ask(),
            abstain_call(child, json!({})),
        ]}));
        assert!(!dir.join("child.txt").exists(), "{parent}: the write must not be applied");
        assert_denied(&ended, parent);
    }
    assert_eq!(pending_petitions(&home), 0);
}

#[test]
fn abstention_denies_child_writes_from_loop_items_fallbacks_and_cleanup() {
    let home = Home::new("");
    let dir = home.root.join("abstain-regions");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    abstain_writer(&home, "path-write", root, None, "never", json!({}));

    // Item `a` abstains before calling the child; item `b` does not, and
    // its child still writes.
    let ended = abstain_flow_run(&home, "item-abstains", root, json!({"steps": [
        {"id": "loop", "each": "t in [\"a\", \"b\"]", "on_failure": "continue", "steps": [
            {"id": "ask", "model": {"prompt": "x", "abstain_if": "t == 'a'"}},
            abstain_call("path-write", json!({"path": "item-${t}.txt"})),
        ]},
    ]}));
    assert!(!dir.join("item-a.txt").exists(), "a child called after its item abstained: {ended}");
    assert_denied(&ended, "item-abstains");
    assert_eq!(
        std::fs::read_to_string(dir.join("item-b.txt")).unwrap(),
        "literal",
        "a sibling item's abstention must not deny this item's child"
    );

    // A fallback in a frame that abstained, and a fallback that abstained.
    for (name, steps) in [
        ("fallback-after-abstain", json!([
            abstain_ask(),
            {"id": "parse", "operation": "data.parse_json", "arguments": {"text": "not json"},
             "fallback": [abstain_call("path-write", json!({"path": "fallback-after-abstain.txt"}))]},
        ])),
        ("abstain-in-fallback", json!([
            {"id": "parse", "operation": "data.parse_json", "arguments": {"text": "not json"},
             "fallback": [abstain_ask(), abstain_call("path-write", json!({"path": "abstain-in-fallback.txt"}))]},
        ])),
    ] {
        let ended = abstain_flow_run(&home, name, root, json!({"steps": steps}));
        assert!(!dir.join(format!("{name}.txt")).exists(), "{name}: {ended}");
        assert_denied(&ended, name);
    }

    // Cleanup after a body that abstained.
    let ended = abstain_flow_run(&home, "finally-after-abstain", root, json!({
        "steps": [abstain_ask()],
        "finally": [abstain_call("path-write", json!({"path": "finally.txt"}))]
    }));
    assert!(!dir.join("finally.txt").exists(), "cleanup child after an abstention: {ended}");
    assert_denied(&ended, "finally-after-abstain");
    assert_eq!(pending_petitions(&home), 0);
}

#[test]
fn abstention_denies_held_child_writes_without_a_petition() {
    let home = Home::new("");
    let dir = home.root.join("abstain-held");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    // One write is held by the floor of the grant the run uses (the
    // caller's), the other by `hold: true`.
    abstain_writer(&home, "floor-write", root, Some("floor.txt"), "always", json!({}));
    abstain_writer(&home, "step-held-write", root, Some("step.txt"), "never", json!({"hold": true}));

    for (child, floor) in [("floor-write", "always"), ("step-held-write", "never")] {
        let parent = format!("abstain-then-{child}");
        let ended = abstain_flow_run_held(&home, &parent, root, floor, json!({"steps": [
            abstain_ask(),
            abstain_call(child, json!({})),
        ]}));
        assert_denied(&ended, &parent);
        assert_eq!(pending_petitions(&home), 0, "{parent}: no petition may be filed");
    }
    assert!(!dir.join("floor.txt").exists() && !dir.join("step.txt").exists());
}

#[test]
fn abstention_denies_child_writes_in_parallel_loops() {
    let home = Home::new("");
    let dir = home.root.join("abstain-parallel");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    abstain_writer(&home, "path-write", root, None, "never", json!({}));
    let loop_of = |prefix: &str, body: Value| {
        json!({"id": "loop", "each": "t in [\"1\", \"2\", \"3\"]", "parallel": 2, "steps": [body]})
            .to_string()
            .replace("PREFIX", prefix)
            .parse::<Value>()
            .unwrap()
    };
    // Children whose own parallel loop writes, directly or through a grandchild.
    for (child, body) in [
        ("par-direct", json!({"id": "w", "operation": "file.write_text",
                              "arguments": {"root": root, "path": "PREFIX-${t}.txt", "text": "literal"}})),
        ("par-nested", abstain_call("path-write", json!({"path": "PREFIX-${t}.txt"}))),
    ] {
        home.inscribe_def(
            json!({
                "ritual": child,
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "mana": {"requests": 0},
                "steps": [loop_of(child, body)]
            }),
            false,
        );
        home.grant_file_write(child, root, Some("never"));
        let parent = format!("abstain-then-{child}");
        let ended = abstain_flow_run(&home, &parent, root, json!({"steps": [
            abstain_ask(),
            abstain_call(child, json!({})),
        ]}));
        assert_denied(&ended, &parent);
    }
    // A parallel loop in the abstaining frame itself, calling a child.
    let ended = abstain_flow_run(&home, "abstain-then-par-loop", root, json!({"steps": [
        abstain_ask(),
        loop_of("par-loop", abstain_call("path-write", json!({"path": "PREFIX-${t}.txt"}))),
    ]}));
    assert_denied(&ended, "abstain-then-par-loop");
    let written: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(written.is_empty(), "no parallel worker may write after an abstention: {written:?}");
}

#[test]
fn abstention_leaves_child_writes_before_it_or_without_it_and_pure_children() {
    let home = Home::new("");
    let dir = home.root.join("abstain-unchanged");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    abstain_writer(&home, "path-write", root, None, "never", json!({}));
    home.inscribe_def(
        json!({
            "ritual": "pure-child",
            "mana": {"requests": 0},
            "steps": [{"id": "v", "operation": "data.trim", "arguments": {"text": " fixed "}}],
            "return": {"value": "${steps.v.output}"}
        }),
        false,
    );

    // Called before the abstaining step: writes as today.
    let ended = abstain_flow_run(&home, "child-then-abstain", root, json!({"steps": [
        abstain_call("path-write", json!({"path": "before.txt"})),
        abstain_ask(),
    ]}));
    assert_eq!(ended["outcome"], "abstained", "{ended}");
    assert_eq!(std::fs::read_to_string(dir.join("before.txt")).unwrap(), "literal");

    // Nothing abstained: writes as today.
    let ended = abstain_flow_run(&home, "no-abstain", root, json!({"steps": [
        {"id": "ask", "model": {"prompt": "x", "abstain_if": "false"}},
        abstain_call("path-write", json!({"path": "plain.txt"})),
    ]}));
    assert_eq!(ended["outcome"], "returned", "{ended}");
    assert_eq!(std::fs::read_to_string(dir.join("plain.txt")).unwrap(), "literal");

    // Pure steps in a child still run after an abstention.
    let ended = abstain_flow_run(&home, "abstain-then-pure", root, json!({
        "steps": [abstain_ask(), abstain_call("pure-child", json!({}))],
        "return": {"value": "${steps.sub.output.value}"},
        // An abstained run returns no data, so cleanup shows the child ran.
        "finally": [{"if": "steps.sub.output.value == 'fixed'",
                     "then": [{"id": "seen", "operation": "data.trim", "arguments": {"text": "x"}}]}]
    }));
    assert_eq!(ended["outcome"], "abstained", "{ended}");
    assert_eq!(ended["result"], json!({"withheld": true}), "{ended}");
    assert!(ended["cleanup"].to_string().contains(r#""ran":["seen"]"#), "{ended}");
    assert_eq!(pending_petitions(&home), 0);
}

#[test]
fn abstention_denies_child_writes_after_revive() {
    let home = Home::new("");
    let dir = home.root.join("abstain-revive");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    abstain_writer(&home, "lit-write", root, Some("revived.txt"), "never", json!({}));

    // The loop's second item exhausts the first run; the revived run
    // restores the abstained `ask` from a checkpoint and finishes the loop.
    let first = abstain_flow_run(&home, "abstain-revive", root, json!({
        "mana": {"items": 1, "time": "10s"},
        "steps": [
            abstain_ask(),
            {"id": "loop", "each": "t in [\"a\", \"b\"]", "steps": [
                {"id": "v", "model": {"prompt": "${t}"}}]},
            abstain_call("lit-write", json!({})),
        ]
    }));
    assert_eq!(first["outcome"], "exhausted", "{first}");
    let revived = home.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = home.wait_run(revived["summon"].as_str().unwrap());
    assert!(!dir.join("revived.txt").exists(), "a restored abstention must still deny: {done}");
    assert_denied(&done, "revived");
    assert_eq!(pending_petitions(&home), 0);
}

/// A model step that abstains and whose reply has a recognisable field.
fn withheld_ask() -> Value {
    json!({"id": "ask", "model": {
        "prompt": "x",
        "schema": {"type": "object", "properties": {"category": {"type": "string"}}, "required": ["category"]},
        "abstain_if": "true"
    }})
}

fn withheld_write(root: &str, id: &str, path: &str) -> Value {
    let mut w = floor_flow_write(root, path, "literal");
    w["id"] = json!(id);
    w
}

fn assert_no_abstained_output(ended: &Value, what: &str) {
    let text = serde_json::to_string(&json!([ended["result"], ended["effects"], ended["petitions"]])).unwrap();
    assert!(!text.contains("category"), "{what}: abstained output leaked: {text}");
}

#[test]
fn abstained_run_withholds_its_result() {
    let home = Home::new("");
    let dir = home.root.join("withheld-result");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // The canonical shape: classify, abstain, return the step's output.
    let ended = abstain_flow_run(&home, "returns-abstained", root, json!({
        "steps": [withheld_ask()],
        "return": {"answer": "${steps.ask.output}", "fixed": "not from a model"}
    }));
    assert_eq!(ended["outcome"], "abstained", "{ended}");
    assert_eq!(ended["result"], json!({"withheld": true}), "{ended}");
    assert!(ended["error"].is_null(), "{ended}");

    // A child that abstains hands its parent a status and nothing else.
    home.inscribe_def(
        json!({
            "ritual": "abstaining-child",
            "model": "mock/keyword",
            "steps": [withheld_ask()],
            "return": {"answer": "${steps.ask.output}"}
        }),
        false,
    );
    let ended = abstain_flow_run(&home, "calls-abstaining-child", root, json!({
        "steps": [abstain_call("abstaining-child", json!({}))],
        "return": {"status": "${steps.sub.status}"}
    }));
    assert_eq!(ended["outcome"], "abstained", "{ended}");
    assert_eq!(ended["result"], json!({"withheld": true}), "{ended}");

    // An ordinary ritual may return the same JSON; it is not an abstention.
    let ended = abstain_flow_run(&home, "returns-lookalike", root, json!({
        "mana": {"requests": 0},
        "steps": [{"id": "v", "operation": "data.trim", "arguments": {"text": " x "}}],
        "return": {"withheld": true}
    }));
    assert_eq!(ended["outcome"], "returned", "{ended}");
}

#[test]
fn abstained_loop_items_are_stripped_and_end_abstained() {
    let home = Home::new("");
    let dir = home.root.join("withheld-loop");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // The playtest shape: an item abstains; the loop's output is read after it.
    let ended = abstain_flow_run(&home, "loop-then-return", root, json!({
        "steps": [
            {"id": "loop", "each": "t in [{\"id\": \"sender-chosen\"}, {\"id\": \"other\"}]", "steps": [
                withheld_ask(),
                // Reads the abstained output: the item stops here, abstained.
                {"id": "after", "operation": "data.trim", "arguments": {"text": "${steps.ask.output.category}"},
                 "fallback": [floor_flow_write(root, "item-fallback.txt", "literal")]},
            ]},
        ],
        "return": {"items": "${steps.loop.output}", "values": "${steps.loop.values}",
                   "abstained": "${steps.loop.counts.abstained}", "failed": "${steps.loop.counts.failed}", "invalid": "${steps.loop.counts.invalid}"}
    }));
    assert_eq!(ended["outcome"], "returned", "{ended}");
    assert_no_abstained_output(&ended, "loop output");
    assert_eq!(ended["result"]["abstained"], 2, "{ended}");
    assert_eq!(ended["result"]["failed"], 0, "{ended}");
    assert_eq!(ended["result"]["values"], json!([]), "{ended}");
    let items = ended["result"]["items"].as_array().unwrap();
    assert_eq!(items[0]["status"], "abstained");
    assert_eq!(items[0]["outputs"], json!({}), "{ended}");
    assert_eq!(items[0]["item"], "0", "an abstained item is named by its index: {ended}");
    assert!(items[0]["error"].is_null(), "{ended}");
    assert!(!dir.join("item-fallback.txt").exists(), "a withheld read must not reach a fallback");
}

#[test]
fn reading_withheld_output_stops_and_is_never_recovered() {
    let home = Home::new("");
    let dir = home.root.join("withheld-stop");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    // In the frame that abstained, the read ends the body as abstained.
    let ended = abstain_flow_run(&home, "read-in-abstained-body", root, json!({
        "steps": [
            withheld_ask(),
            {"id": "note", "operation": "data.trim", "arguments": {"text": "${steps.ask.output.category}"},
             "retry": 2,
             "fallback": [{"id": "rescued", "operation": "data.trim", "arguments": {"text": " rescued "}}]},
            {"id": "never", "operation": "data.trim", "arguments": {"text": " x "}},
        ],
        "return": {"note": "${steps.note.output}"}
    }));
    assert_eq!(ended["outcome"], "abstained", "{ended}");
    assert_eq!(ended["result"], json!({"withheld": true}), "{ended}");
    // Neither retried nor handed to the fallback.
    let events = home.call("events", json!({"summon": ended["id"]})).unwrap().to_string();
    assert!(!events.contains("step.retry") && !events.contains("step.fallback") && !events.contains("retrying"), "{events}");
}

#[test]
fn abstaining_then_failing_still_denies_cleanup_writes() {
    let home = Home::new("");
    let dir = home.root.join("withheld-then-fail");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let fails = json!({"id": "bad", "operation": "data.parse_json", "arguments": {"text": "not json"}});

    // A fallback that abstains and then fails.
    let ended = abstain_flow_run(&home, "fallback-abstains-then-fails", root, json!({
        "steps": [{"id": "parse", "operation": "data.parse_json", "arguments": {"text": "not json"},
                   "fallback": [withheld_ask(), fails.clone()]}],
        "finally": [floor_flow_write(root, "cleanup-fallback.txt", "literal")]
    }));
    assert_ne!(ended["outcome"], "returned", "{ended}");
    assert!(!dir.join("cleanup-fallback.txt").exists(), "{ended}");

    // A child that abstains and then fails.
    home.inscribe_def(
        json!({"ritual": "abstains-then-fails", "model": "mock/keyword", "steps": [withheld_ask(), fails]}),
        false,
    );
    let ended = abstain_flow_run(&home, "child-abstains-then-fails", root, json!({
        "steps": [abstain_call("abstains-then-fails", json!({}))],
        "finally": [floor_flow_write(root, "cleanup-child.txt", "literal")]
    }));
    assert_ne!(ended["outcome"], "returned", "{ended}");
    assert!(!dir.join("cleanup-child.txt").exists(), "{ended}");

    // An operation whose fallback abstains is itself recorded as abstained.
    let ended = abstain_flow_run(&home, "fallback-abstains", root, json!({
        "steps": [
            {"id": "parse", "operation": "data.parse_json", "arguments": {"text": "not json"},
             "fallback": [withheld_ask()]},
        ],
        "finally": [{"if": "steps.parse.status == 'abstained'",
                     "then": [{"id": "seen", "operation": "data.trim", "arguments": {"text": "x"}}]}]
    }));
    assert_eq!(ended["outcome"], "abstained", "{ended}");
    assert!(ended["cleanup"].to_string().contains(r#""ran":["seen"]"#), "{ended}");
}

#[test]
fn abstained_output_is_in_the_record_for_the_owner_only() {
    let home = Home::new("");
    let dir = home.root.join("withheld-record");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    // One item abstains and one returns, through the same model step.
    let ended = abstain_flow_run(&home, "record-abstain", root, json!({
        "steps": [{"id": "loop", "each": "t in [\"a\", \"b\"]", "steps": [
            {"id": "ask", "model": {
                "prompt": "${t}",
                "schema": {"type": "object", "properties": {"category": {"type": "string"}}, "required": ["category"]},
                "abstain_if": "t == 'a'"
            }},
        ]}],
        "return": {"counts": "${steps.loop.counts.abstained}"}
    }));
    assert_eq!(ended["outcome"], "returned", "{ended}");
    assert_eq!(ended["result"]["counts"], 1, "{ended}");
    let events_as = |who: principal::PrincipalId, slim: bool| {
        home.call_as(who, "events", json!({"summon": ended["id"], "slim": slim})).unwrap()
    };
    let replies = |events: &Value| -> Vec<Value> {
        events.as_array().unwrap().iter().filter(|e| e["kind"] == "model").map(|e| e["data"]["response"].clone()).collect()
    };

    let owner = events_as(principal::PrincipalId::Owner, false);
    let said = owner.as_array().unwrap().iter().find(|e| e["kind"] == "abstain").expect("an abstain event");
    assert_eq!(said["data"]["output"]["category"], "mock", "the owner keeps what was said: {said}");
    assert!(replies(&owner).iter().all(Value::is_string), "{owner}");

    {
        let who = principal::PrincipalId::Agent;
        let seen = events_as(who.clone(), false);
        let said = seen.as_array().unwrap().iter().find(|e| e["kind"] == "abstain").expect("an abstain event");
        assert_eq!(said["data"], json!({"withheld": true}), "{who:?}: {said}");
        assert!(!said["text"].as_str().unwrap().contains("mock"), "{said}");
        // Only the item that abstained loses its reply.
        let replies = replies(&seen);
        assert_eq!(replies.len(), 2, "{seen}");
        assert_eq!(replies.iter().filter(|r| **r == json!({"withheld": true})).count(), 1, "{who:?}: {seen}");
        assert_eq!(replies.iter().filter(|r| r.is_string()).count(), 1, "{who:?}: {seen}");
        let slim = events_as(who, true).to_string();
        assert_eq!(slim.matches("category").count(), 1, "only the item that returned shows its output: {slim}");
    }
}

fn pending_held_by(home: &Home) -> Vec<Value> {
    home.call("petitions", json!({"status": "pending"}))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["held_by"].clone())
        .collect()
}

/// A loop over two items in which only the first abstains.
fn one_abstains_loop() -> Value {
    // It keeps going past failures, so the loop itself marks nothing after
    // it: a later write is held only for what it reads or is chosen by.
    json!({"id": "loop", "each": "t in [\"a\", \"b\"]", "on_failure": "continue", "steps": [
        {"id": "ask", "model": {
            "prompt": "${t}",
            "schema": {"type": "object", "properties": {"category": {"type": "string"}}, "required": ["category"]},
            "abstain_if": "t == 'a'"
        }},
    ]})
}

#[test]
fn unknown_branch_runs_and_its_write_is_held_not_denied() {
    let home = Home::new("");
    let dir = home.root.join("unknown-branch");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // The condition reads the abstained step: neither `then` nor `else`.
    let ended = abstain_flow_run(&home, "unknown-branch", root, json!({
        "steps": [
            withheld_ask(),
            {"id": "route", "if": "steps.ask.output.category == 'refund'",
             "then": [withheld_write(root, "w1", "then.txt")],
             "else": [withheld_write(root, "w2", "else.txt")],
             "unknown": [withheld_write(root, "w3", "unknown.txt")]},
        ]
    }));
    assert_eq!(ended["outcome"], "held", "{ended}");
    for name in ["then.txt", "else.txt", "unknown.txt"] {
        assert!(!dir.join(name).exists(), "{name} written under a `never` floor: {ended}");
    }
    assert_eq!(pending_held_by(&home), vec![json!(["unknown"])], "{ended}");

    // After the `if`, the frame has still abstained: denied as before.
    let ended = abstain_flow_run(&home, "after-unknown-branch", root, json!({
        "steps": [
            withheld_ask(),
            {"if": "steps.ask.output.category == 'refund'",
             "then": [], "unknown": [{"id": "note", "operation": "data.trim", "arguments": {"text": " x "}}]},
            withheld_write(root, "w1", "after.txt"),
        ]
    }));
    assert_denied(&ended, "a write after the unknown branch");
    assert!(!dir.join("after.txt").exists());

    // A step that abstains inside the branch ends the exception.
    let ended = abstain_flow_run(&home, "abstain-in-unknown-branch", root, json!({
        "steps": [
            withheld_ask(),
            {"if": "steps.ask.output.category == 'refund'", "then": [], "unknown": [
                {"id": "again", "model": {"prompt": "x", "abstain_if": "true"}},
                withheld_write(root, "w1", "inner.txt"),
            ]},
        ]
    }));
    assert_denied(&ended, "a write after a second abstention inside the branch");

    // A branch on some other step's abstention is not an exception.
    let ended = abstain_flow_run(&home, "unknown-on-another-step", root, json!({
        "steps": [
            {"id": "loop", "each": "t in [\"a\"]", "steps": [withheld_ask()]},
            {"id": "second", "model": {"prompt": "x", "abstain_if": "true"}},
            {"if": "steps.loop.output.0.outputs.ask.category == 'x'", "then": [],
             "unknown": [withheld_write(root, "w1", "other.txt")]},
        ]
    }));
    assert_denied(&ended, "an unknown branch that did not read the step which abstained");
    assert_eq!(pending_held_by(&home).len(), 1, "only the first run's petition");
}

#[test]
fn a_decided_operand_settles_a_condition_that_reads_withheld_output() {
    let home = Home::new("");
    let dir = home.root.join("unknown-stop");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    // Kleene: a decided operand settles it without the unknown one.
    let ended = abstain_flow_run(&home, "kleene-decided", root, json!({
        "steps": [
            one_abstains_loop(),
            {"if": "false and steps.loop.output.0.outputs.ask.category == 'x'",
             "then": [], "else": [{"id": "ran", "operation": "data.trim", "arguments": {"text": " else "}}],
             "unknown": []},
        ],
        "return": {"ran": "${steps.ran.output}", "failed": "${steps.loop.counts.failed}", "invalid": "${steps.loop.counts.invalid}"}
    }));
    assert_eq!(ended["outcome"], "returned", "{ended}");
    assert_eq!(ended["result"]["ran"], "else", "{ended}");
}

#[test]
fn writes_that_depend_on_an_abstention_are_held_under_any_floor() {
    let home = Home::new("");
    let dir = home.root.join("unknown-hold");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let held = |home: &Home, before: usize, what: &str| {
        let all = pending_held_by(home);
        assert_eq!(all.len(), before + 1, "{what}: expected one more petition");
        assert_eq!(all.iter().filter(|h| **h == json!(["unknown"])).count(), before + 1, "{what}: {all:?}");
    };

    // The loop's counts, after an item abstained.
    abstain_flow_run(&home, "counts-after-abstention", root, json!({"steps": [
        one_abstains_loop(),
        {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
        {"if": "steps.loop.counts.abstained > 0", "then": [withheld_write(root, "w1", "counts.txt")]},
    ]}));
    assert!(!dir.join("counts.txt").exists());
    held(&home, 0, "loop counts");

    // The values of the items that returned: which items those are depends
    // on the one that abstained.
    abstain_flow_run(&home, "values-after-abstention", root, json!({"steps": [
        one_abstains_loop(),
        {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
        {"id": "w1", "operation": "file.write_text",
         "arguments": {"root": root, "path": "values.txt", "text": "${steps.loop.values.0.ask.category}"}},
    ]}));
    assert!(!dir.join("values.txt").exists());
    held(&home, 1, "loop values");

    // A branch chosen through `if_unknown` or `is_unknown` is still marked.
    abstain_flow_run(&home, "if-unknown-collapses", root, json!({"steps": [
        one_abstains_loop(),
        {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
        {"if": "if_unknown(steps.loop.output.0.outputs.ask.category == 'x', false)",
         "then": [], "else": [withheld_write(root, "w1", "collapsed.txt")]},
    ]}));
    assert!(!dir.join("collapsed.txt").exists());
    held(&home, 2, "if_unknown");
    abstain_flow_run(&home, "is-unknown-collapses", root, json!({"steps": [
        one_abstains_loop(),
        {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
        {"if": "is_unknown(steps.loop.output.0.outputs.ask.category == 'x')",
         "then": [withheld_write(root, "w1", "is-unknown.txt")]},
    ]}));
    assert!(!dir.join("is-unknown.txt").exists());
    held(&home, 3, "is_unknown");

    // A child given a marked argument, at any depth.
    abstain_writer(&home, "path-write-marked", root, Some("child.txt"), "never", json!({}));
    abstain_flow_run(&home, "child-of-abstention", root, json!({"steps": [
        one_abstains_loop(),
        {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
        {"if": "steps.loop.counts.abstained > 0", "then": [abstain_call("path-write-marked", json!({}))]},
    ]}));
    assert!(!dir.join("child.txt").exists());
    held(&home, 4, "child ritual");
}

#[test]
fn abstention_holds_nothing_it_does_not_reach() {
    let home = Home::new("");
    let dir = home.root.join("unknown-reach");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // A later item, and a later write that does not read the loop, are
    // applied under a `never` floor as before.
    // The loop keeps going past a failed item, so that it finished says
    // nothing about how its items ended.
    let ended = abstain_flow_run(&home, "independent-items", root, json!({"steps": [
        {"id": "loop", "each": "t in [\"a\", \"b\"]", "on_failure": "continue", "steps": [
            {"id": "ask", "model": {"prompt": "${t}", "abstain_if": "t == 'a'"}},
            {"if": "steps.ask.status != 'abstained'", "then": [
                {"id": "w1", "operation": "file.write_text",
                 "arguments": {"root": root, "path": "item-${t}.txt", "text": "literal"}},
            ]},
        ]},
        withheld_write(root, "w2", "after.txt"),
    ]}));
    assert_eq!(ended["outcome"], "returned", "{ended}");
    assert!(!dir.join("item-a.txt").exists(), "{ended}");
    assert_eq!(std::fs::read_to_string(dir.join("item-b.txt")).unwrap(), "literal", "{ended}");
    assert_eq!(std::fs::read_to_string(dir.join("after.txt")).unwrap(), "literal", "{ended}");
    assert_eq!(pending_petitions(&home), 0);

    // A loop that stops on a failed item finished only because of how its
    // items ended: an item that abstains instead of failing an assertion
    // must not let the write after the loop through unseen.
    let ended = abstain_flow_run(&home, "stopping-loop", root, json!({"steps": [
        {"id": "loop", "each": "t in [\"a\"]", "steps": [
            {"id": "ask", "model": {"prompt": "${t}", "abstain_if": "t == 'a'"}},
            {"if": "steps.ask.status != 'abstained'", "then": [
                {"id": "stop", "operation": "data.parse_json", "arguments": {"text": "not json"}},
            ]},
        ]},
        withheld_write(root, "w2", "after-stopping.txt"),
    ]}));
    assert_eq!(ended["outcome"], "held", "{ended}");
    assert!(!dir.join("after-stopping.txt").exists(), "{ended}");
    assert_eq!(pending_held_by(&home), vec![json!(["unknown"])]);
    let held: Vec<String> = home.call("petitions", json!({"status": "pending"})).unwrap().as_array().unwrap()
        .iter().map(|p| p["id"].as_str().unwrap().to_string()).collect();
    home.call("petition_decide", json!({"permit": false, "ids": held})).unwrap();

    // No abstention at all: a model-dependent write under `never` applies.
    let ended = abstain_flow_run(&home, "no-abstention", root, json!({"steps": [
        {"id": "loop", "each": "t in [\"b\"]", "steps": [
            {"id": "ask", "model": {"prompt": "${t}", "abstain_if": "t == 'a'"}},
        ]},
        {"if": "steps.loop.counts.abstained == 0", "then": [withheld_write(root, "w1", "none.txt")]},
    ]}));
    assert_eq!(ended["outcome"], "returned", "{ended}");
    assert_eq!(std::fs::read_to_string(dir.join("none.txt")).unwrap(), "literal", "{ended}");
    assert_eq!(pending_petitions(&home), 0);
}

#[test]
fn abstain_mark_survives_revive() {
    let home = Home::new("");
    let dir = home.root.join("unknown-revive");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    // The loop completes with one abstention (spending both requests); `pad`
    // then exhausts the request budget. Revived, the loop comes back from
    // checkpoints, and the write that reads its counts is still held under `never`.
    let first = abstain_flow_run(&home, "revive-marked", root, json!({
        "mana": {"time": "10s", "requests": 2},
        "steps": [
            one_abstains_loop(),
            {"id": "pad", "model": {"prompt": "exhaust"}},
            {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
            {"if": "steps.loop.counts.abstained > 0", "then": [withheld_write(root, "w1", "revived.txt")]},
        ]
    }));
    assert_eq!(first["outcome"], "exhausted", "{first}");
    let revived = home.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = home
        .call("wait", json!({"summon": revived["summon"], "timeout_ms": 20000}))
        .unwrap();
    assert_eq!(done["outcome"], "held", "{done}");
    assert!(!dir.join("revived.txt").exists(), "an abstain-dependent write applied after revive");
    // The loop keeps going past failures, and a checkpoint does not say
    // whether one happened at some depth: the revived run holds for that too.
    assert_eq!(pending_held_by(&home), vec![json!(["unknown", "partial_failure"])], "{done}");
}

/// The same for an abstention that happened only in cleanup.
#[test]
fn abstain_mark_survives_revive_of_a_loop_only_in_cleanup() {
    let home = Home::new("");
    let dir = home.root.join("unknown-revive-cleanup");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let first = abstain_flow_run(&home, "revive-cleanup-marked", root, json!({
        "mana": {"time": "10s", "requests": 2},
        "steps": [{"id": "noop", "operation": "data.trim", "arguments": {"text": " x "}}],
        "finally": [
            one_abstains_loop(),
            {"id": "pad", "model": {"prompt": "exhaust"}},
            {"if": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0 and steps.loop.counts.abstained > 0", "then": [withheld_write(root, "w1", "revived.txt")]},
        ]
    }));
    assert_ne!(first["outcome"], "returned", "{first}");
    assert!(!dir.join("revived.txt").exists(), "{first}");
    let revived = home.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = home.wait_run(revived["summon"].as_str().unwrap());
    assert!(!dir.join("revived.txt").exists(), "an abstain-dependent write applied after revive: {done}");
    assert_eq!(pending_held_by(&home), vec![json!(["unknown", "partial_failure"])], "{done}");
}

#[test]
fn abstain_mark_survives_a_revive_in_the_middle_of_a_loop() {
    let home = Home::new("");
    let dir = home.root.join("unknown-revive-mid-loop");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    // The first item abstains and the second runs out of requests, so the
    // run stops inside the loop with no finished step to restore. Revived,
    // only the second item runs: the process that finishes the loop never
    // saw the abstention, and the write that reads its counts is still held.
    let first = abstain_flow_run(&home, "revive-mid-loop", root, json!({
        "mana": {"requests": 1, "time": "10s"},
        "steps": [
            one_abstains_loop(),
            {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
            {"if": "steps.loop.counts.abstained > 0", "then": [withheld_write(root, "w1", "revived.txt")]},
        ]
    }));
    assert_eq!(first["outcome"], "exhausted", "{first}");
    assert_eq!(first["result"]["partial"]["loop"]["counts"]["abstained"], 1, "{first}");
    assert_eq!(pending_petitions(&home), 0, "{first}");
    let revived = home.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = home.wait_run(revived["summon"].as_str().unwrap());
    assert_eq!(done["outcome"], "held", "{done}");
    assert_eq!(done["requests"], 1, "only the second item is asked again: {done}");
    assert!(!dir.join("revived.txt").exists(), "an abstain-dependent write applied after revive: {done}");
    assert_eq!(pending_held_by(&home), vec![json!(["unknown"])], "{done}");
}

#[test]
fn compile_refuses_conditions_and_reads_an_abstention_can_withhold() {
    let home = Home::new("");
    let refused = |name: &str, steps: Value, ret: Value| -> String {
        let path = home.root.join(format!("{name}.json"));
        let def = json!({"ritual": name, "model": "mock/keyword", "steps": steps, "return": ret});
        std::fs::write(&path, def.to_string()).unwrap();
        match home.call("inscribe", json!({"path": path.to_str().unwrap(), "replace": false})) {
            Ok(_) => String::new(),
            Err(e) => e.message,
        }
    };
    let note = |id: &str| json!({"id": id, "operation": "data.trim", "arguments": {"text": " x "}});

    // A condition on a step that can abstain needs an `unknown:` branch.
    let why = refused("c1-step", json!([withheld_ask(),
        {"if": "steps.ask.output.category == 'x'", "then": [note("a")]}]), json!({}));
    assert!(why.contains("unknown:") && why.contains("if_unknown("), "{why}");
    // On one item of a loop whose body can abstain, likewise.
    let why = refused("c1-each", json!([one_abstains_loop(),
        {"if": "steps.loop.output.0.outputs.ask.category == 'x'", "then": [note("a")]}]), json!({}));
    assert!(why.contains("an item of `loop` can abstain"), "{why}");
    // Through a fallback that can abstain.
    let why = refused("c1-fallback", json!([
        {"id": "parse", "operation": "data.parse_json", "arguments": {"text": "{}"}, "fallback": [withheld_ask()]},
        {"if": "steps.parse.output == 'x'", "then": [note("a")]}]), json!({}));
    assert!(why.contains("step `parse` can abstain"), "{why}");

    // Each of the fixes compiles, as does a test of the status or counts.
    for (name, cond, unknown) in [
        ("ok-branch", "steps.ask.output.category == 'x'", true),
        ("ok-if-unknown", "if_unknown(steps.ask.output.category == 'x', false)", false),
        ("ok-is-unknown", "not is_unknown(steps.ask.output.category == 'x')", false),
        ("ok-status", "steps.ask.status != 'abstained'", false),
    ] {
        let mut branch = json!({"if": cond, "then": [note("a")]});
        if unknown {
            branch["unknown"] = json!([note("b")]);
        }
        assert_eq!(refused(name, json!([withheld_ask(), branch]), json!({})), "", "{name}");
    }
    assert_eq!(refused("ok-counts", json!([one_abstains_loop(),
        {"if": "steps.loop.counts.abstained == 0", "then": [note("a")]}]), json!({"v": "${steps.loop.values}", "failed": "${steps.loop.counts.failed}", "invalid": "${steps.loop.counts.invalid}"})), "");
    // `- assert:` is exempt: an assertion that cannot be decided does not pass.
    assert_eq!(refused("ok-assert", json!([withheld_ask(),
        {"assert": "steps.ask.output.category == 'x'"}]), json!({})), "");
    // A step that cannot abstain is not affected.
    assert_eq!(refused("ok-plain", json!([
        {"id": "ask", "model": {"prompt": "x"}},
        {"if": "steps.ask.output == 'x'", "then": [note("a")]}]), json!({})), "");

    // Outside a condition, one item's outputs cannot be read at all.
    let why = refused("c2-argument", json!([one_abstains_loop(),
        {"id": "a", "operation": "data.trim", "arguments": {"text": "${steps.loop.output.0.outputs.ask.category}"}}]), json!({}));
    assert!(why.contains("steps.loop.values"), "{why}");
    let why = refused("c2-return", json!([one_abstains_loop()]), json!({"v": "${steps.loop.output.1.outputs.ask}"}));
    assert!(why.contains("return:") && why.contains("steps.loop.values"), "{why}");
}

#[test]
fn an_abstention_that_decides_whether_a_write_runs_holds_it() {
    let home = Home::new("");
    let dir = home.root.join("unknown-sticky");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let unknown_holds = |home: &Home| pending_held_by(home).iter().filter(|h| **h == json!(["unknown"])).count();

    // An assertion that passes only because an item abstained, then a
    // write with literal arguments.
    abstain_flow_run(&home, "assert-then-write", root, json!({"steps": [
        one_abstains_loop(),
        {"assert": "steps.loop.counts.abstained > 0"},
        withheld_write(root, "w1", "asserted.txt"),
    ]}));
    assert!(!dir.join("asserted.txt").exists());
    assert_eq!(unknown_holds(&home), 1);

    // A child given a marked argument outside any branch: what the child
    // does with it decides whether its literal write runs.
    home.inscribe_def(json!({
        "ritual": "assert-writer",
        "inputs": {"text": "string"},
        "reagents": {"file": {"select": ["write_text"]}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "mana": {"requests": 0},
        "steps": [
            {"assert": "inputs.text != 'n=0'"},
            withheld_write(root, "w", "child-arg.txt"),
        ]
    }), false);
    home.grant_file_write("assert-writer", root, Some("never"));
    abstain_flow_run(&home, "marked-argument", root, json!({"steps": [
        one_abstains_loop(),
        abstain_call("assert-writer", json!({"text": "n=${steps.loop.counts.abstained}"})),
    ]}));
    assert!(!dir.join("child-arg.txt").exists());
    assert_eq!(unknown_holds(&home), 2);
}

#[test]
fn an_abstention_that_left_no_step_record_keeps_writes_denied() {
    let home = Home::new("");
    let dir = home.root.join("unrecorded-abstention");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    // A child that abstains and then fails: the caller abstained, and no
    // step record of the caller says so.
    home.inscribe_def(json!({
        "ritual": "abstain-then-fail", "model": "mock/keyword",
        "steps": [
            withheld_ask(),
            {"id": "bad", "operation": "data.parse_json", "arguments": {"text": "not json"}},
        ]
    }), false);
    let ended = abstain_flow_run(&home, "unrecorded", root, json!({
        "steps": [withheld_ask(), abstain_call("abstain-then-fail", json!({}))],
        "finally": [
            {"if": "steps.ask.output.category == 'x'", "then": [], "else": [],
             "unknown": [withheld_write(root, "w1", "finally.txt")]},
        ]
    }));
    assert!(!dir.join("finally.txt").exists());
    assert!(pending_held_by(&home).is_empty(), "the write must be denied, not held: {ended}");
}

#[test]
fn an_abstained_item_that_then_fails_keeps_nothing() {
    let home = Home::new("");
    let dir = home.root.join("abstain-then-fail-item");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let ended = abstain_flow_run(&home, "item-abstains-then-fails", root, json!({
        "inputs": {"items": {"type": "list", "default": [{"id": "sender-chosen"}]}},
        "steps": [
            {"id": "loop", "each": "t in inputs.items", "on_failure": "continue", "steps": [
                {"id": "first", "operation": "data.trim", "arguments": {"text": " produced-before "}},
                {"id": "ask", "model": {"prompt": "x", "abstain_if": "true"}},
                {"id": "bad", "operation": "data.parse_json", "arguments": {"text": "not json"}},
            ]},
            {"id": "stop", "operation": "data.parse_json", "arguments": {"text": "not json"}},
        ]
    }));
    // The failed run's partial result carries the loop's envelopes.
    let partial = ended["result"].to_string();
    assert!(partial.contains("loop"), "{ended}");
    assert!(!partial.contains("sender-chosen") && !partial.contains("produced-before"), "{partial}");
}

#[test]
fn an_assertion_that_cannot_be_decided_is_invalid() {
    let home = Home::new("");
    let dir = home.root.join("assert-unknown");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let ended = abstain_flow_run(&home, "assert-on-withheld", root, json!({"steps": [
        withheld_ask(),
        {"assert": "steps.ask.output.category == 'safe'"},
    ]}));
    assert_eq!(ended["outcome"], "invalid", "{ended}");
    assert!(ended.to_string().contains("could not be decided"), "{ended}");
    assert_no_abstained_output(&ended, "an undecided assertion");
}

#[test]
fn a_brief_record_says_what_is_held_and_whether_the_run_abstained() {
    let home = Home::new("");
    let dir = home.root.join("brief-held");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let ended = abstain_flow_run(&home, "brief-held", root, json!({"steps": [
        one_abstains_loop(),
        {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
        {"if": "steps.loop.counts.abstained > 0", "then": [withheld_write(root, "w1", "brief.txt")]},
    ]}));
    let brief = home.call("get", json!({"summon": ended["id"], "brief": true})).unwrap();
    assert_eq!(brief["outcome"], "held", "{brief}");
    assert_eq!(brief["held"].as_array().unwrap().len(), 1, "{brief}");
    assert_eq!(brief["abstained"], false, "{brief}");
}

#[test]
fn data_switch_kleene_ordering_lazy_eval_and_zero_mana() {
    let home = Home::new("");
    let dir = home.root.join("switch-kleene");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // 1. Kleene ordering: `true` after `unknown` wins; `false` after `unknown` takes `unknown:`;
    //    `true` before `unknown` wins immediately; all `false` takes `else:`.
    let ended = abstain_flow_run(&home, "switch-kleene-order", root, json!({
        "mana": {"tool_calls": 0, "items": 2},
        "steps": [
            one_abstains_loop(),
            {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
            {"id": "true_after_unk", "operation": "data.switch", "arguments": {
                "cases": [
                    {"when": "steps.loop.output.0.outputs.ask.category == 'x'", "then": "first"},
                    {"when": "steps.loop.counts.returned == 1", "then": "second_wins"},
                ],
                "else": "fallback",
                "unknown": "undecided",
            }},
            {"id": "false_after_unk", "operation": "data.switch", "arguments": {
                "cases": [
                    {"when": "steps.loop.output.0.outputs.ask.category == 'x'", "then": "first"},
                    {"when": "steps.loop.counts.returned == 99", "then": "second"},
                ],
                "else": "fallback",
                "unknown": "undecided",
            }},
            {"id": "true_before_unk", "operation": "data.switch", "arguments": {
                "cases": [
                    {"when": "steps.loop.counts.returned == 1", "then": "early_win"},
                    {"when": "steps.loop.output.0.outputs.ask.category == 'x'", "then": "second"},
                ],
                "else": "fallback",
                "unknown": "undecided",
            }},
            {"id": "all_false", "operation": "data.switch", "arguments": {
                "cases": [
                    {"when": "steps.loop.counts.returned == 0", "then": "zero"},
                ],
                "else": "clean_else",
            }},
        ],
        "return": {
            "true_after_unk": "${steps.true_after_unk.output}",
            "false_after_unk": "${steps.false_after_unk.output}",
            "true_before_unk": "${steps.true_before_unk.output}",
            "all_false": "${steps.all_false.output}",
        }
    }));
    assert_eq!(ended["outcome"], "returned", "{ended}");
    // Ordered first-match K3: an earlier Unknown stops matching later arms (fail-closed),
    // while an earlier True wins immediately without evaluating later arms.
    assert_eq!(ended["result"]["true_after_unk"], "undecided");
    assert_eq!(ended["result"]["false_after_unk"], "undecided");
    assert_eq!(ended["result"]["true_before_unk"], "early_win");
    assert_eq!(ended["result"]["all_false"], "clean_else");

    // 2. Lazy arm evaluation: inactive arm referencing a withheld step is NEVER evaluated
    //    (does not fail with Withheld), and an inactive arm referencing a missing nested field
    //    on a skipped step is NEVER evaluated.
    let lazy_withheld = abstain_flow_run(&home, "switch-lazy-withheld", root, json!({
        "steps": [
            withheld_ask(),
            {"id": "safe", "operation": "data.switch", "arguments": {
                "cases": [
                    {"when": "steps.ask.status == 'abstained'", "then": "guarded_ok"},
                ],
                "else": "${steps.ask.output.category}",
            }},
        ],
        "return": {"safe": "${steps.safe.output}"}
    }));
    assert_eq!(lazy_withheld["outcome"], "abstained", "{lazy_withheld}");
    assert!(lazy_withheld["error"].is_null(), "inactive arm must not fail: {lazy_withheld}");

    let lazy_null = abstain_flow_run(&home, "switch-lazy-null", root, json!({
        "inputs": {"obj": {"type": "object", "default": {}}},
        "steps": [
            {"id": "safe", "operation": "data.switch", "arguments": {
                "cases": [
                    {"when": "true", "then": "guarded_ok"},
                ],
                "else": "${inputs.obj.nonexistent.nested}",
            }},
        ],
        "return": {"safe": "${steps.safe.output}"}
    }));
    assert_eq!(lazy_null["outcome"], "returned", "{lazy_null}");
    assert_eq!(lazy_null["result"]["safe"], "guarded_ok");
}

#[test]
fn data_switch_compile_rules_taint_ward_and_cold_start_hints() {
    let home = Home::new("");
    let compile_err = |name: &str, body: Value| -> String {
        let mut def = json!({"ritual": name, "model": "mock/keyword", "requires": [{"reagent": "file", "action": "write_text", "on": {"root": "/tmp"}}]});
        for (k, v) in body.as_object().unwrap() {
            def[k] = v.clone();
        }
        match home.call("compile", json!({"definition": serde_json::to_string(&def).unwrap()})) {
            Ok(_) => String::new(),
            Err(e) => e.message,
        }
    };

    // 1. Missing `unknown:` arm when `when:` reads a maybe-abstained step is refused.
    let err = compile_err("switch-missing-unknown", json!({
        "steps": [
            withheld_ask(),
            {"id": "pick", "operation": "data.switch", "arguments": {
                "cases": [{"when": "steps.ask.output.category == 'x'", "then": "a"}],
                "else": "b",
            }},
        ],
        "return": {"v": "${steps.pick.output}"}
    }));
    assert!(err.contains("unknown:"), "expected missing unknown arm error: {err}");

    // 2. Adversarial write-target bypass: tainted model output in ONE arm of data.switch
    //    routed into file.write_text.arguments.path MUST be refused at compile time.
    let err = compile_err("switch-tainted-path", json!({
        "steps": [
            {"id": "ask", "model": {
                "prompt": "pick a file",
                "schema": {"type": "object", "properties": {"path": {"type": "string"}, "flag": {"type": "boolean"}}, "required": ["path", "flag"]}
            }},
            {"id": "target", "operation": "data.switch", "arguments": {
                "cases": [{"when": "steps.ask.output.flag", "then": "${steps.ask.output.path}"}],
                "else": "safe.txt",
            }},
            {"id": "w", "operation": "file.write_text", "arguments": {
                "root": "/tmp", "path": "${steps.target.output}", "text": "hi"
            }},
        ]
    }));
    assert!(err.contains("write target depends on model output"), "expected taint refusal: {err}");

    // 3. All-literal arms in data.switch (even with model-tainted `when:`) endorse the
    //    write target and MUST compile cleanly.
    let err = compile_err("switch-endorsed-literal-paths", json!({
        "steps": [
            {"id": "ask", "model": {
                "prompt": "pick a bucket",
                "schema": {"type": "object", "properties": {"urgent": {"type": "boolean"}}, "required": ["urgent"]}
            }},
            {"id": "target", "operation": "data.switch", "arguments": {
                "cases": [{"when": "steps.ask.output.urgent", "then": "urgent.txt"}],
                "else": "normal.txt",
            }},
            {"id": "w", "operation": "file.write_text", "arguments": {
                "root": "/tmp", "path": "${steps.target.output}", "text": "hi"
            }},
        ]
    }));
    assert_eq!(err, "", "all-literal data.switch arms should endorse write target");

    // 4. Cold-start hints: `data.cond`, `data.match`, and ternary `?` point to `data.switch`.
    for alias in ["data.cond", "data.match", "data.ternary"] {
        let err = compile_err(&format!("hint-{}", alias.replace('.', "-")), json!({
            "steps": [{"id": "s", "operation": alias, "arguments": {}}]
        }));
        assert!(err.contains("data.switch"), "{alias} should suggest data.switch: {err}");
    }
    let err = compile_err("hint-ternary", json!({
        "steps": [
            {"if": "true ? true : false", "then": []}
        ]
    }));
    assert!(err.contains("data.switch"), "ternary `?` should suggest data.switch: {err}");

    // 5. `verify:` on `data.switch` is refused at compile time.
    let err = compile_err("switch-with-verify", json!({
        "requires": [{"reagent": "file", "action": "stat", "on": {"root": "/tmp"}}],
        "steps": [{
            "id": "pick",
            "operation": "data.switch",
            "arguments": {"cases": [{"when": "true", "then": "a"}], "else": "b"},
            "verify": {"observe": "file.stat", "arguments": {"root": "/tmp", "path": "x"}, "expect": {"exists": true}}
        }]
    }));
    assert!(err.contains("verify") && err.contains("data.switch"), "expected verify refusal: {err}");
}

#[test]
fn data_switch_cannot_launder_abstention_past_never_floor() {
    let home = Home::new("");
    let dir = home.root.join("switch-launder");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // Attempt 1: launder via `is_unknown(...)` in `data.switch` into a write under a `never` floor.
    abstain_flow_run(&home, "switch-launder-is-unknown", root, json!({
        "steps": [
            one_abstains_loop(),
            {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
            {"id": "status", "operation": "data.switch", "arguments": {
                "cases": [
                    {"when": "is_unknown(steps.loop.output.0.outputs.ask.category == 'x')", "then": "clean"},
                ],
                "else": "other",
            }},
            {"id": "w", "operation": "file.write_text", "arguments": {
                "root": root, "path": "launder1.txt", "text": "${steps.status.output}"
            }},
        ]
    }));
    assert!(!dir.join("launder1.txt").exists(), "write must be held, not applied");
    let held = pending_held_by(&home);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0], json!(["unknown"]), "{held:?}");

    // Attempt 2: launder via `true` after `unknown` fallthrough in `data.switch`.
    abstain_flow_run(&home, "switch-launder-fallthrough", root, json!({
        "steps": [
            one_abstains_loop(),
            {"assert": "steps.loop.counts.failed == 0 and steps.loop.counts.invalid == 0"},
            {"id": "status", "operation": "data.switch", "arguments": {
                "cases": [
                    {"when": "steps.loop.output.0.outputs.ask.category == 'x'", "then": "a"},
                    {"when": "true", "then": "clean"},
                ],
                "else": "b",
                "unknown": "u",
            }},
            {"id": "w", "operation": "file.write_text", "arguments": {
                "root": root, "path": "launder2.txt", "text": "${steps.status.output}"
            }},
        ]
    }));
    assert!(!dir.join("launder2.txt").exists(), "write must be held, not applied");
    let held = pending_held_by(&home);
    assert_eq!(held.len(), 2, "{held:?}");
    assert_eq!(held[1], json!(["unknown"]), "{held:?}");
}

#[test]
fn on_failure_continue_compile_refusal_and_runtime_partial_failure_hold() {
    let home = Home::new("");
    let dir = home.root.join("continue-guard");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();

    // 1. Compile refuses unhandled `on_failure: continue` whose `.values` flows to `return:` or write.
    let bad = json!({
        "ritual": "silent-clean-bug",
        "inputs": {"rows": {"type": "list"}},
        "steps": [
            {"id": "scan", "each": "r in inputs.rows", "on_failure": "continue", "steps": [
                {"id": "a", "operation": "data.get", "arguments": {"value": "${r}", "path": "/a"}}
            ]},
        ],
        "return": {"items": "${steps.scan.values}"}
    });
    let err = home
        .call("compile", json!({"definition": serde_json::to_string(&bad).unwrap()}))
        .unwrap_err()
        .message;
    assert!(
        err.contains("on_failure: continue") && err.contains("steps.scan.counts.failed"),
        "expected silent-clean compile refusal: {err}"
    );
    // An invalid item is counted apart from a failed one, so a guard on
    // one of the two counts leaves the other unhandled.
    let compile = |ret: Value| {
        let mut def = bad.clone();
        def["ritual"] = json!("half-guarded");
        def["return"] = ret;
        home.call("compile", json!({"definition": serde_json::to_string(&def).unwrap()}))
    };
    let err = compile(json!({"items": "${steps.scan.values}", "failed": "${steps.scan.counts.failed}"}))
        .unwrap_err()
        .message;
    assert!(err.contains("but not `steps.scan.counts.invalid`"), "{err}");
    let err = compile(json!({"items": "${steps.scan.values}", "invalid": "${steps.scan.counts.invalid}"}))
        .unwrap_err()
        .message;
    assert!(err.contains("but not `steps.scan.counts.failed`"), "{err}");
    compile(json!({"items": "${steps.scan.values}", "failed": "${steps.scan.counts.failed}",
                   "invalid": "${steps.scan.counts.invalid}"}))
        .unwrap();
    compile(json!({"items": "${steps.scan.values}", "counts": "${steps.scan.counts}"})).unwrap();

    // An `/error` read from something other than the loop's items handles nothing.
    let mut def = bad.clone();
    def["ritual"] = json!("unrelated-error");
    def["steps"].as_array_mut().unwrap().push(json!({"id": "e", "operation": "data.get",
        "arguments": {"value": {"error": "${steps.scan.counts.failed}"}, "path": "/error"}}));
    def["return"] = json!({"items": "${steps.scan.values}", "failed": "${steps.e.output}"});
    let err = home.call("compile", json!({"definition": serde_json::to_string(&def).unwrap()})).unwrap_err().message;
    assert!(err.contains("but not `steps.scan.counts.invalid`"), "{err}");

    // Nor does one that merely has the loop's items beside what it reads.
    def["steps"][1]["arguments"]["value"] =
        json!({"error": "${steps.scan.counts.failed}", "unrelated": "${steps.scan.output}"});
    let err = home.call("compile", json!({"definition": serde_json::to_string(&def).unwrap()})).unwrap_err().message;
    assert!(err.contains("but not `steps.scan.counts.invalid`"), "{err}");
    // Reading each item's own error does, directly or through a loop over the items.
    let mut def = bad.clone();
    def["ritual"] = json!("every-error");
    def["steps"].as_array_mut().unwrap().push(json!({"id": "errors", "each": "item in steps.scan.output", "steps": [
        {"id": "reason", "operation": "data.get", "arguments": {"value": "${item}", "path": "/error"}}]}));
    def["return"] = json!({"items": "${steps.scan.values}", "errors": "${steps.errors.values}"});
    home.call("compile", json!({"definition": serde_json::to_string(&def).unwrap()})).unwrap();

    // Two loops with one id in different scopes cannot handle each other's counts.
    let inner = |id: &str, count: &str| json!({"id": id, "each": "g in inputs.rows", "steps": [
        {"id": "scan", "each": "r in inputs.rows", "on_failure": "continue", "steps": [
            {"id": "a", "operation": "data.get", "arguments": {"value": "${r}", "path": "/a"}}]},
        {"assert": format!("steps.scan.counts.{count} == 0"), "message": "some items were dropped"},
        {"id": "w", "operation": "file.write_text",
         "arguments": {"root": root, "path": "out.txt", "text": "kept ${steps.scan.counts.returned}"}},
    ]});
    let shared = json!({
        "ritual": "shared-id",
        "inputs": {"rows": {"type": "list"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "reagents": {"file": {"select": ["write_text"]}},
        "steps": [inner("left", "failed"), inner("right", "invalid")],
    });
    let err = home.call("compile", json!({"definition": serde_json::to_string(&shared).unwrap()})).unwrap_err();
    let err = format!("{} {}", err.message, err.data);
    assert!(err.contains("give the loop an id no other step has"), "{err}");

    // 2. Runtime safety net: when `on_failure: continue` records failed > 0, a downstream write
    //    depending on that loop under a `never` grant floor is HELD (`partial_failure`).
    //    When failed == 0, the write runs unheld.
    let guarded = json!({
        "ritual": "guarded-continue",
        "inputs": {"rows": {"type": "list"}, "out": {"type": "string"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "steps": [
            {"id": "scan", "each": "r in inputs.rows", "on_failure": "continue", "steps": [
                {"id": "a", "operation": "data.get", "arguments": {"value": "${r}", "path": "/a"}}
            ]},
            {"id": "verdict", "operation": "data.switch", "arguments": {
                "cases": [
                    {"when": "steps.scan.counts.failed > 0", "then": "failed"},
                ],
                "else": "clean",
            }},
            {"id": "write", "operation": "file.write_text", "arguments": {
                "root": root, "path": "${inputs.out}", "text": "${steps.verdict.output}"
            }},
        ],
        "return": {"verdict": "${steps.verdict.output}", "failed": "${steps.scan.counts.failed}", "invalid": "${steps.scan.counts.invalid}"}
    });
    home.inscribe_def(guarded, false);
    home.call(
        "grant",
        json!({
            "ritual": "guarded-continue",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never",
        }),
    )
    .unwrap();

    // Case A: 0 failures → write runs unheld.
    let ok_run = home.run(json!({
        "target": "guarded-continue",
        "args": {"rows": [{"a": 1}, {"a": 2}], "out": "clean.txt"}
    }));
    assert_eq!(ok_run["outcome"], "returned", "{ok_run}");
    assert_eq!(std::fs::read_to_string(dir.join("clean.txt")).unwrap(), "clean");

    // Case B: 1 failure → write MUST be held with `partial_failure`, never silently written.
    let pf_run = home.run(json!({
        "target": "guarded-continue",
        "args": {"rows": [{"a": 1}, {"b": 2}], "out": "partial.txt"}
    }));
    assert_eq!(pf_run["outcome"], "held", "{pf_run}");
    assert!(!dir.join("partial.txt").exists(), "partial-failure write must be held");
    let held = pending_held_by(&home);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0], json!(["partial_failure"]), "{held:?}");
}

/// A step that fails on a continue-loop's incomplete results runs its
/// fallback because of that partial failure: a write inside the fallback is
/// held like any other write behind a partial failure.
#[test]
fn a_fallback_reached_through_a_partial_failure_holds_its_write() {
    let home = Home::new("");
    let dir = home.root.join("continue-fallback");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let mut seen = 0;
    for (name, consumer) in [
        ("pf-fallback-op", json!({"id": "use", "operation": "data.get",
            "arguments": {"value": "${steps.scan.values}", "path": "/7"},
            "fallback": [{"id": "write", "operation": "file.write_text", "arguments": {
                "root": root, "path": "${inputs.out}", "text": "fallback"}}]})),
        ("pf-fallback-switch", json!({"id": "use", "operation": "data.switch",
            "arguments": {"cases": [{"when": "steps.scan.values.7.a == 1", "then": "x"}], "else": "y"},
            "fallback": [{"id": "write", "operation": "file.write_text", "arguments": {
                "root": root, "path": "${inputs.out}", "text": "fallback"}}]})),
    ] {
        home.inscribe_def(json!({
            "ritual": name,
            "inputs": {"rows": {"type": "list"}, "out": {"type": "string"}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "scan", "each": "r in inputs.rows", "on_failure": "continue", "steps": [
                    {"id": "a", "operation": "data.get", "arguments": {"value": "${r}", "path": "/a"}}
                ]},
                consumer,
            ],
            "return": {"failed": "${steps.scan.counts.failed}", "invalid": "${steps.scan.counts.invalid}"}
        }), false);
        home.call("grant", json!({
            "ritual": name,
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never",
        })).unwrap();

        // No failed item: the consumer still fails, and its fallback writes unheld.
        let clean = format!("{name}-clean.txt");
        let run = home.run(json!({"target": name, "args": {"rows": [{"a": 1}], "out": clean}}));
        assert_eq!(run["outcome"], "returned", "{name}: {run}");
        assert_eq!(std::fs::read_to_string(dir.join(&clean)).unwrap(), "fallback");

        // One failed item: the same fallback write must be held.
        let partial = format!("{name}-partial.txt");
        let run = home.run(json!({"target": name, "args": {"rows": [{"a": 1}, {"b": 2}], "out": partial}}));
        assert_eq!(run["outcome"], "held", "{name}: {run}");
        assert!(!dir.join(&partial).exists(), "{name}: the fallback write ran unheld");
        let held = pending_held_by(&home);
        seen += 1;
        assert_eq!(held.len(), seen, "{name}: {held:?}");
        assert!(held.iter().all(|h| h == &json!(["partial_failure"])), "{name}: {held:?}");
    }
}

/// A ritual with a continue-loop over `inputs.rows` (an item without `/a`
/// fails), then `rest`, under a write grant whose floor is `never`.
fn partial_failure_ritual(home: &Home, name: &str, root: &str, rest: Value, extra: Value) {
    let mut steps = vec![json!({"id": "scan", "each": "r in inputs.rows", "on_failure": "continue", "steps": [
        {"id": "a", "operation": "data.get", "arguments": {"value": "${r}", "path": "/a"}}
    ]})];
    steps.extend(rest.as_array().unwrap().iter().cloned());
    let mut def = json!({
        "ritual": name,
        "inputs": {"rows": {"type": "list"}, "out": {"type": "string"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "steps": steps,
        "return": {"failed": "${steps.scan.counts.failed}", "invalid": "${steps.scan.counts.invalid}"}
    });
    for (k, v) in extra.as_object().unwrap() {
        def[k] = v.clone();
    }
    home.inscribe_def(def, false);
    home.call("grant", json!({
        "ritual": name,
        "scopes": [{"reagent": "file", "select": ["write_text"]}],
        "on": {"root": root},
        "hold": "never",
    })).unwrap();
}

fn literal_write(root: &str) -> Value {
    json!({"id": "write", "operation": "file.write_text",
           "arguments": {"root": root, "path": "${inputs.out}", "text": "literal"}})
}

/// Once control in a frame has depended on a partial failure, what follows
/// in that frame does too: a write after it is held, as after a condition
/// that read an abstention.
#[test]
fn what_follows_a_condition_on_a_partial_failure_is_held() {
    let home = Home::new("");
    let dir = home.root.join("pf-sticky");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let boom = |fallback: Value| json!({"id": "boom", "operation": "data.get",
        "arguments": {"value": {"x": 1}, "path": "/missing"}, "fallback": [fallback]});
    let mut held_so_far = 0;
    for (name, rest) in [
        // An assertion that passes only because an item failed, then an
        // unrelated failure whose fallback writes.
        ("pf-assert-fallback", json!([
            {"assert": "steps.scan.counts.invalid > 0 or inputs.floor == 0", "message": "too few failures"},
            boom(literal_write(root)),
        ])),
        // The same through an `if`, and a plain write after it.
        ("pf-if-write", json!([
            {"if": "steps.scan.counts.invalid >= inputs.floor",
             "then": [{"id": "note", "operation": "data.trim", "arguments": {"text": " x "}}]},
            literal_write(root),
        ])),
    ] {
        partial_failure_ritual(&home, name, root, rest, json!({
            "inputs": {"rows": {"type": "list"}, "out": {"type": "string"}, "floor": {"type": "integer"}},
        }));
        // No item failed: nothing read a partial failure, the write runs.
        let clean = format!("{name}-clean.txt");
        let run = home.run(json!({"target": name, "args": {"rows": [{"a": 1}], "out": clean, "floor": 0}}));
        assert_eq!(run["outcome"], "returned", "{name}: {run}");
        assert_eq!(std::fs::read_to_string(dir.join(&clean)).unwrap(), "literal");
        // An item failed and the condition read it: the write is held.
        let partial = format!("{name}-partial.txt");
        let run = home.run(json!({"target": name, "args": {"rows": [{"a": 1}, {"b": 2}], "out": partial, "floor": 1}}));
        assert_eq!(run["outcome"], "held", "{name}: {run}");
        assert!(!dir.join(&partial).exists(), "{name}: the write ran unheld");
        held_so_far += 1;
        let held = pending_held_by(&home);
        assert_eq!(held.len(), held_so_far, "{name}: {held:?}");
        assert!(held.iter().all(|h| h == &json!(["partial_failure"])), "{name}: {held:?}");
    }
}

/// Cleanup that runs because the body failed on a partial failure is behind
/// that partial failure.
#[test]
fn cleanup_after_a_body_that_failed_on_a_partial_failure_holds_its_write() {
    let home = Home::new("");
    let dir = home.root.join("pf-finally");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    partial_failure_ritual(&home, "pf-finally", root, json!([
        {"id": "use", "operation": "data.get", "arguments": {"value": "${steps.scan.values}", "path": "/7"}},
    ]), json!({"finally": [literal_write(root)]}));

    // The body fails either way. With no failed item, cleanup writes.
    let run = home.run(json!({"target": "pf-finally", "args": {"rows": [{"a": 1}], "out": "clean.txt"}}));
    assert_eq!(run["outcome"], "invalid", "{run}");
    assert_eq!(std::fs::read_to_string(dir.join("clean.txt")).unwrap(), "literal");

    let run = home.run(json!({"target": "pf-finally", "args": {"rows": [{"a": 1}, {"b": 2}], "out": "partial.txt"}}));
    assert!(!dir.join("partial.txt").exists(), "cleanup wrote unheld: {run}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{run}");
}

/// A checkpoint says nothing of what a restored step depended on. A revived
/// ritual that could have had a partial failure anywhere, a nested loop
/// included, treats every restored step as behind one.
#[test]
fn revive_restores_partial_failures_from_nested_loops() {
    let home = Home::new("");
    let dir = home.root.join("pf-revive");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(json!({
        "ritual": "pf-revive",
        "model": "mock/keyword",
        "inputs": {"groups": {"type": "list"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "mana": {"requests": 1, "time": "10s"},
        "steps": [
            {"id": "outer", "each": "g in inputs.groups", "steps": [
                {"id": "inner", "each": "r in g", "on_failure": "continue", "steps": [
                    {"id": "a", "operation": "data.get", "arguments": {"value": "${r}", "path": "/a"}}
                ]},
                {"id": "n", "operation": "data.value", "arguments": {"value": "${steps.inner.counts.failed}"}},
            ]},
            {"id": "ask", "model": {"prompt": "one"}},
            {"id": "pad", "model": {"prompt": "exhaust"}},
            {"id": "use", "operation": "data.get",
             "arguments": {"value": "${steps.outer.values}", "path": "/9"},
             "fallback": [{"id": "write", "operation": "file.write_text",
                           "arguments": {"root": root, "path": "revived.txt", "text": "literal"}}]},
        ],
    }), false);
    home.call("grant", json!({
        "ritual": "pf-revive",
        "scopes": [{"reagent": "file", "select": ["write_text"]}],
        "on": {"root": root},
        "hold": "never",
    })).unwrap();
    let first = home.run(json!({"target": "pf-revive", "args": {"groups": [[{"a": 1}, {"b": 2}]]}}));
    assert_eq!(first["outcome"], "exhausted", "{first}");
    let revived = home.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = home
        .call("wait", json!({"summon": revived["summon"], "timeout_ms": 20000}))
        .unwrap();
    assert!(!dir.join("revived.txt").exists(), "the fallback wrote unheld after revive: {done}");
    assert_eq!(done["outcome"], "held", "{done}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{done}");
}

fn grant_never(home: &Home, name: &str, root: &str) {
    home.call("grant", json!({
        "ritual": name,
        "scopes": [{"reagent": "file", "select": ["write_text"]}],
        "on": {"root": root},
        "hold": "never",
    })).unwrap();
}

fn inner_continue_loop(source: &str) -> Value {
    json!({"id": "inner", "each": format!("r in {source}"), "on_failure": "continue", "steps": [
        {"id": "a", "operation": "data.get", "arguments": {"value": "${r}", "path": "/a"}}
    ]})
}

/// A condition that cannot be read because an item was lost fails the body
/// on a partial failure: cleanup is behind it.
#[test]
fn a_condition_that_fails_on_a_partial_failure_puts_cleanup_behind_it() {
    let home = Home::new("");
    let dir = home.root.join("pf-cond-error");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    for (name, branch) in [
        ("pf-if-error", json!({"if": "steps.scan.values.1.a == 1",
            "then": [{"id": "note", "operation": "data.trim", "arguments": {"text": " x "}}]})),
        ("pf-match-error", json!({"match": "steps.scan.values.1.a",
            "cases": {"1": [{"id": "note", "operation": "data.trim", "arguments": {"text": " x "}}]},
            "else": []})),
    ] {
        partial_failure_ritual(&home, name, root, json!([branch]), json!({"finally": [literal_write(root)]}));
        let clean = format!("{name}-clean.txt");
        let run = home.run(json!({"target": name, "args": {"rows": [{"a": 1}, {"a": 1}], "out": clean}}));
        assert_eq!(run["outcome"], "returned", "{name}: {run}");
        assert_eq!(std::fs::read_to_string(dir.join(&clean)).unwrap(), "literal");
        let partial = format!("{name}-partial.txt");
        let run = home.run(json!({"target": name, "args": {"rows": [{"a": 1}, {"b": 2}], "out": partial}}));
        assert!(!dir.join(&partial).exists(), "{name}: cleanup wrote unheld: {run}");
    }
    let held = pending_held_by(&home);
    assert_eq!(held, vec![json!(["partial_failure"]), json!(["partial_failure"])], "{held:?}");
}

/// A child whose cleanup lets it succeed only because an item failed: the
/// caller goes on because of that partial failure.
#[test]
fn a_childs_cleanup_on_a_partial_failure_reaches_its_caller() {
    let home = Home::new("");
    let dir = home.root.join("pf-child-finally");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(json!({
        "ritual": "pf-child",
        "inputs": {"rows": {"type": "list"}},
        "steps": [inner_continue_loop("inputs.rows")],
        "finally": [{"assert": "steps.inner.counts.invalid > 0", "message": "nothing failed"}],
        "return": {"invalid": "${steps.inner.counts.invalid}", "failed": "${steps.inner.counts.failed}"}
    }), false);
    home.inscribe_def(json!({
        "ritual": "pf-parent",
        "inputs": {"rows": {"type": "list"}, "out": {"type": "string"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "steps": [
            {"id": "sub", "ritual": "pf-child", "version": 1, "arguments": {"rows": "${inputs.rows}"}},
            literal_write(root),
        ],
    }), false);
    grant_never(&home, "pf-parent", root);
    let run = home.run(json!({"target": "pf-parent", "args": {"rows": [{"a": 1}, {"b": 2}], "out": "after-child.txt"}}));
    assert!(!dir.join("after-child.txt").exists(), "the caller wrote unheld: {run}");
    assert_eq!(run["outcome"], "held", "{run}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{run}");
}

/// A loop revived part-way restores its finished items from checkpoints,
/// which say nothing of a partial failure inside them.
#[test]
fn a_loop_revived_part_way_keeps_partial_failures_of_its_finished_items() {
    let home = Home::new("");
    let dir = home.root.join("pf-revive-mid-loop");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(json!({
        "ritual": "pf-revive-mid",
        "model": "mock/keyword",
        "inputs": {"groups": {"type": "list"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "mana": {"requests": 1, "time": "10s"},
        "steps": [
            {"id": "outer", "each": "g in inputs.groups", "steps": [
                inner_continue_loop("g"),
                {"assert": "steps.inner.counts.invalid >= 0"},
                {"id": "ask", "model": {"prompt": "one"}},
            ]},
            {"id": "write", "operation": "file.write_text",
             "arguments": {"root": root, "path": "revived.txt", "text": "literal"}},
        ],
    }), false);
    grant_never(&home, "pf-revive-mid", root);
    let first = home.run(json!({"target": "pf-revive-mid", "args": {"groups": [[{"b": 2}], [{"a": 1}]]}}));
    assert_eq!(first["outcome"], "exhausted", "{first}");
    let revived = home.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = home.wait_run(revived["summon"].as_str().unwrap());
    assert!(!dir.join("revived.txt").exists(), "the write ran unheld after revive: {done}");
    assert_eq!(done["outcome"], "held", "{done}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{done}");
}

/// A loop over what a partial failure left, even when that is nothing,
/// depends on it, and so does what follows the loop around it.
#[test]
fn a_loop_over_an_emptied_partial_result_marks_what_follows() {
    let home = Home::new("");
    let dir = home.root.join("pf-empty-source");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(json!({
        "ritual": "pf-empty-source",
        "inputs": {"groups": {"type": "list"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "steps": [
            {"id": "outer", "each": "g in inputs.groups", "steps": [
                inner_continue_loop("g"),
                {"id": "over", "each": "x in steps.inner.values", "steps": [
                    {"id": "bad", "operation": "data.get", "arguments": {"value": "${x}", "path": "/nope"}}
                ]},
            ]},
            {"id": "write", "operation": "file.write_text",
             "arguments": {"root": root, "path": "after.txt", "text": "literal"}},
        ],
    }), false);
    grant_never(&home, "pf-empty-source", root);
    let run = home.run(json!({"target": "pf-empty-source", "args": {"groups": [[{"b": 2}]]}}));
    assert!(!dir.join("after.txt").exists(), "the write ran unheld: {run}");
    assert_eq!(run["outcome"], "held", "{run}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{run}");
}

/// In a loop that stops on failure, a later item runs only because the
/// earlier ones got through: if one got through on a partial failure, the
/// later item's write is behind it.
#[test]
fn a_later_item_is_behind_an_earlier_items_partial_failure() {
    let home = Home::new("");
    let dir = home.root.join("pf-later-item");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(json!({
        "ritual": "pf-later-item",
        "inputs": {"groups": {"type": "list"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "steps": [
            {"id": "outer", "each": "g in inputs.groups", "steps": [
                inner_continue_loop("g.rows"),
                {"assert": "steps.inner.counts.invalid > 0 or g.last", "message": "nothing failed"},
                {"if": "g.last", "then": [
                    {"id": "write", "operation": "file.write_text",
                     "arguments": {"root": root, "path": "later.txt", "text": "literal"}}
                ]},
            ]},
        ],
    }), false);
    grant_never(&home, "pf-later-item", root);
    let run = home.run(json!({"target": "pf-later-item", "args": {"groups": [
        {"rows": [{"b": 2}], "last": false},
        {"rows": [{"a": 1}], "last": true},
    ]}}));
    assert!(!dir.join("later.txt").exists(), "the later item wrote unheld: {run}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{run}");
}

/// A child whose output schema passes only because an item failed: the
/// caller goes on because of that partial failure.
#[test]
fn a_childs_schema_on_a_partial_failure_reaches_its_caller() {
    let home = Home::new("");
    let dir = home.root.join("pf-child-schema");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(json!({
        "ritual": "pf-schema-child",
        "inputs": {"rows": {"type": "list"}},
        "steps": [inner_continue_loop("inputs.rows")],
        "return": {"invalid": "${steps.inner.counts.invalid}", "failed": "${steps.inner.counts.failed}"},
        "output_schema": {"type": "object", "required": ["invalid"],
                          "properties": {"invalid": {"type": "integer", "minimum": 1}}},
    }), false);
    home.inscribe_def(json!({
        "ritual": "pf-schema-parent",
        "inputs": {"rows": {"type": "list"}, "out": {"type": "string"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "steps": [
            {"id": "sub", "ritual": "pf-schema-child", "version": 1, "arguments": {"rows": "${inputs.rows}"}},
            literal_write(root),
        ],
    }), false);
    grant_never(&home, "pf-schema-parent", root);
    let run = home.run(json!({"target": "pf-schema-parent", "args": {"rows": [{"a": 1}, {"b": 2}], "out": "after-schema.txt"}}));
    assert!(!dir.join("after-schema.txt").exists(), "the caller wrote unheld: {run}");
    assert_eq!(run["outcome"], "held", "{run}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{run}");
}

fn child_and_writing_parent(home: &Home, root: &str, name: &str, child_extra: Value) {
    let child = format!("{name}-child");
    let mut def = json!({
        "ritual": child,
        "inputs": {"rows": {"type": "list"}},
        "steps": [inner_continue_loop("inputs.rows")],
    });
    for (k, v) in child_extra.as_object().unwrap() {
        def[k] = v.clone();
    }
    home.inscribe_def(def, false);
    home.inscribe_def(json!({
        "ritual": name,
        "inputs": {"rows": {"type": "list"}, "out": {"type": "string"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "steps": [
            {"id": "sub", "ritual": child, "version": 1, "arguments": {"rows": "${inputs.rows}"}},
            literal_write(root),
        ],
    }), false);
    grant_never(home, name, root);
}

/// A lone reference can be refused too, on a field or an index that is
/// not there: a child that returns one read from a partial result got
/// through because of what was lost. Only the loop's counts cannot fail.
#[test]
fn a_childs_lone_reference_return_reaches_its_caller_unless_it_is_counts() {
    let home = Home::new("");
    let dir = home.root.join("pf-child-lone");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    // `values.0.a.key` exists only because the first item, which has no
    // `key`, failed and dropped out.
    child_and_writing_parent(&home, root, "pf-lone", json!({
        "return": {"key": "${steps.inner.values.0.a.key}", "failed": "${steps.inner.counts.failed}", "invalid": "${steps.inner.counts.invalid}"},
    }));
    let run = home.run(json!({"target": "pf-lone", "args": {"rows": [{"b": 1}, {"a": {"key": "v"}}], "out": "lone.txt"}}));
    assert!(!dir.join("lone.txt").exists(), "the caller wrote unheld: {run}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{run}");

    // Counts alone say what happened and gate nothing: the caller's
    // unrelated write is not held.
    child_and_writing_parent(&home, root, "pf-counts", json!({
        "return": {"invalid": "${steps.inner.counts.invalid}", "failed": "${steps.inner.counts.failed}"},
    }));
    let run = home.run(json!({"target": "pf-counts", "args": {"rows": [{"b": 1}, {"a": 2}], "out": "counts.txt"}}));
    assert_eq!(run["outcome"], "returned", "{run}");
    assert_eq!(std::fs::read_to_string(dir.join("counts.txt")).unwrap(), "literal");

    // Counts put into text are not a lone reference, even when the text
    // begins with one and ends with a brace.
    child_and_writing_parent(&home, root, "pf-counts-text", json!({
        "return": {"summary": "${steps.inner.counts.invalid} invalid}", "failed": "${steps.inner.counts.failed}"},
    }));
    let run = home.run(json!({"target": "pf-counts-text", "args": {"rows": [{"b": 1}, {"a": 2}], "out": "text.txt"}}));
    assert!(!dir.join("text.txt").exists(), "the caller wrote unheld: {run}");
}

/// A return refused because of a partial failure fails the body on it:
/// cleanup is behind it.
#[test]
fn cleanup_after_a_return_refused_on_a_partial_failure_holds_its_write() {
    let home = Home::new("");
    let dir = home.root.join("pf-return-refused");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    partial_failure_ritual(&home, "pf-return-refused", root, json!([]), json!({
        "return": {"invalid": "${steps.scan.counts.invalid}", "failed": "${steps.scan.counts.failed}"},
        "output_schema": {"type": "object", "properties": {"invalid": {"type": "integer", "maximum": 0}}},
        "finally": [literal_write(root)],
    }));
    let run = home.run(json!({"target": "pf-return-refused", "args": {"rows": [{"a": 1}], "out": "clean.txt"}}));
    assert_eq!(run["outcome"], "returned", "{run}");
    assert_eq!(std::fs::read_to_string(dir.join("clean.txt")).unwrap(), "literal");
    let run = home.run(json!({"target": "pf-return-refused", "args": {"rows": [{"a": 1}, {"b": 2}], "out": "refused.txt"}}));
    assert_ne!(run["outcome"], "returned", "{run}");
    assert!(!dir.join("refused.txt").exists(), "cleanup wrote unheld: {run}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{run}");
}

/// A continue-loop that exists only in cleanup is restored on revive like
/// any other: what follows it is behind what it may have lost.
#[test]
fn revive_marks_a_continue_loop_that_is_only_in_cleanup() {
    let home = Home::new("");
    let dir = home.root.join("pf-revive-finally");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(json!({
        "ritual": "pf-revive-finally",
        "model": "mock/keyword",
        "inputs": {"rows": {"type": "list"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "mana": {"requests": 1, "time": "10s"},
        "steps": [{"id": "ask", "model": {"prompt": "one"}}],
        "finally": [
            inner_continue_loop("inputs.rows"),
            {"id": "pad", "model": {"prompt": "exhaust"}},
            {"if": "steps.inner.counts.invalid > 0 and steps.inner.counts.failed >= 0", "then": [
                {"id": "write", "operation": "file.write_text",
                 "arguments": {"root": root, "path": "cleanup.txt", "text": "literal"}}
            ]},
        ],
    }), false);
    grant_never(&home, "pf-revive-finally", root);
    let first = home.run(json!({"target": "pf-revive-finally", "args": {"rows": [{"a": 1}, {"b": 2}]}}));
    assert_ne!(first["outcome"], "returned", "{first}");
    assert!(!dir.join("cleanup.txt").exists(), "{first}");
    let revived = home.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = home.wait_run(revived["summon"].as_str().unwrap());
    assert!(!dir.join("cleanup.txt").exists(), "cleanup wrote unheld after revive: {done}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{done}");
}

fn later_item_loop(name: &str, root: &str, extra: Value) -> Value {
    let mut outer = json!({"id": "outer", "each": "g in inputs.groups", "steps": [
        inner_continue_loop("g.rows"),
        {"assert": "steps.inner.counts.invalid > 0 or g.last", "message": "nothing failed"},
        {"id": "ask", "model": {"prompt": "one"}},
        {"if": "g.last", "then": [
            {"id": "write", "operation": "file.write_text",
             "arguments": {"root": root, "path": "later.txt", "text": "literal"}}
        ]},
    ]});
    let mut def = json!({
        "ritual": name,
        "model": "mock/keyword",
        "inputs": {"groups": {"type": "list"}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
    });
    for (k, v) in extra.as_object().unwrap() {
        if k == "parallel" {
            outer[k] = v.clone();
        } else {
            def[k] = v.clone();
        }
    }
    def["steps"] = json!([outer]);
    def
}

/// The later item of a stop-on-failure loop, run after a revive restored
/// the earlier one from a checkpoint.
#[test]
fn an_item_run_after_a_revive_is_behind_the_restored_ones() {
    let home = Home::new("");
    let dir = home.root.join("pf-later-revive");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(later_item_loop("pf-later-revive", root, json!({"mana": {"requests": 1, "time": "10s"}})), false);
    grant_never(&home, "pf-later-revive", root);
    let first = home.run(json!({"target": "pf-later-revive", "args": {"groups": [
        {"rows": [{"b": 2}], "last": false},
        {"rows": [{"a": 1}], "last": true},
    ]}}));
    assert_eq!(first["outcome"], "exhausted", "{first}");
    let revived = home.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = home.wait_run(revived["summon"].as_str().unwrap());
    assert!(!dir.join("later.txt").exists(), "the later item wrote unheld after revive: {done}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{done}");
}

/// The same in a parallel loop: with two workers, the third item starts
/// only after one of the first two, each behind a partial failure, is done.
#[test]
fn a_later_parallel_item_is_behind_earlier_partial_failures() {
    let home = Home::new("");
    let dir = home.root.join("pf-later-parallel");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    home.inscribe_def(later_item_loop("pf-later-parallel", root, json!({"parallel": 2})), false);
    grant_never(&home, "pf-later-parallel", root);
    let run = home.run(json!({"target": "pf-later-parallel", "args": {"groups": [
        {"rows": [{"b": 2}], "last": false},
        {"rows": [{"b": 3}], "last": false},
        {"rows": [{"a": 1}], "last": true},
    ]}}));
    assert!(!dir.join("later.txt").exists(), "the later item wrote unheld: {run}");
    assert_eq!(pending_held_by(&home), vec![json!(["partial_failure"])], "{run}");
}

#[test]
fn data_arg_grounded_and_switch_drive_zero_mana_tribunal_verdict() {
    let home = Home::new("");
    home.inscribe_def(
        json!({
            "ritual": "tribunal-decision",
            "mana": {"requests": 0, "tool_calls": 0, "items": 0},
            "inputs": {
                "arguments": {"type": "list"},
                "attacks": {"type": "list"},
                "target": {"type": "string"}
            },
            "steps": [
                {"id": "dung", "operation": "data.arg_grounded", "arguments": {
                    "arguments": "${inputs.arguments}",
                    "attacks": "${inputs.attacks}",
                    "target": "${inputs.target}"
                }},
                {"id": "verdict", "operation": "data.switch", "arguments": {
                    "cases": [
                        {"when": "steps.dung.output.target_status == 'out'", "then": "reject"},
                        {"when": "steps.dung.output.target_status == 'undecided'", "then": "hold_deadlock"},
                        {"when": "steps.dung.output.target_reinstated", "then": "hold_reinstated"},
                    ],
                    "else": "approve_unattacked"
                }}
            ],
            "return": {
                "verdict": "${steps.verdict.output}",
                "reason": "${steps.dung.output.reason}",
                "in": "${steps.dung.output.in}",
                "undecided": "${steps.dung.output.undecided}"
            }
        }),
        false,
    );

    // Case 1: Attack cycle → hold_deadlock (0 mana spent).
    let deadlock = home.run(json!({
        "target": "tribunal-decision",
        "args": {
            "arguments": ["patch", "a_sec", "a_perf"],
            "attacks": [
                {"from": "a_sec", "to": "a_perf"},
                {"from": "a_perf", "to": "a_sec"},
                {"from": "a_sec", "to": "patch"}
            ],
            "target": "patch"
        }
    }));
    assert_eq!(deadlock["outcome"], "returned", "{deadlock}");
    assert_eq!(deadlock["result"]["verdict"], "hold_deadlock");
    assert_eq!(deadlock["result"]["reason"], "attack_cycle");

    // Case 2: Reinstated patch → hold_reinstated (correction #3).
    let reinstated = home.run(json!({
        "target": "tribunal-decision",
        "args": {
            "arguments": ["patch", "attacker", "rebuttal"],
            "attacks": [
                {"from": "attacker", "to": "patch"},
                {"from": "rebuttal", "to": "attacker"}
            ],
            "target": "patch"
        }
    }));
    assert_eq!(reinstated["outcome"], "returned", "{reinstated}");
    assert_eq!(reinstated["result"]["verdict"], "hold_reinstated");
    assert_eq!(reinstated["result"]["reason"], "grounded");

    // Case 3: Unattacked patch → approve_unattacked.
    let clean = home.run(json!({
        "target": "tribunal-decision",
        "args": {
            "arguments": ["patch"],
            "attacks": [],
            "target": "patch"
        }
    }));
    assert_eq!(clean["outcome"], "returned", "{clean}");
    assert_eq!(clean["result"]["verdict"], "approve_unattacked");
}
