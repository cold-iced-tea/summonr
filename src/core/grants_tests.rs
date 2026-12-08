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
        ("operator_new", json!({"name":"runner","role":"agent_runner"})),
        ("familiar_new", json!({"name":"friend"})),
        ("pact_admit", json!({"name":"peer","key":key.text()})),
        ("rbac_role_create", json!({"name":"custom"})),
    ] {
        let err = home.call(rpc, arguments).unwrap_err();
        assert_eq!(err.code, "storage_failed", "{rpc}: {err:?}");
        assert!(err.message.contains("test: policy audit failed"), "{rpc}: {err:?}");
    }
    assert_eq!(home.call("operator_list", json!({})).unwrap(), json!([]));
    assert!(home.core.actor_context_for("operator:runner").roles.is_empty());
    assert_eq!(home.call("familiar_list", json!({})).unwrap(), json!([]));
    assert!(home.core.counterparty_by_key(&key.id()).is_none());
    assert!(home.call("rbac_list", json!({})).unwrap()["roles"].as_array().unwrap()
        .iter().all(|role| role["name"] != "custom"));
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
    let err = home.core.dispatch_operator(
        "runner", operators::OperatorRole::AgentRunner, "invoke",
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
    let err = home
        .core
        .dispatch_operator(
            "sec",
            super::operators::OperatorRole::SecurityAdmin,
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

    // Even when an operator calls grant_confirm, a non-local actor cannot confirm
    // a version that has open_target steps.
    let err = {
        let _guard = super::audit::ActorGuard::enter("operator:admin".into());
        home.call(
            "grant_confirm",
            json!({"ritual": "upgraded", "expected_hash": v2_hash}),
        )
    }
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
