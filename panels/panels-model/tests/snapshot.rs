use panels_model::{build_realm, parse_realm, Envelopes};
use serde_json::{json, Value};
use std::path::PathBuf;

fn env_fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/envelopes")
        .join(name);
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

fn realm_fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/realm")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn captured_envelopes() -> Envelopes {
    Envelopes {
        familiars: env_fixture("familiars.json"),
        active: env_fixture("active.json"),
        ended: env_fixture("ended.json"),
        petitions: env_fixture("petitions.json"),
        chain: env_fixture("chain.json"),
        status: env_fixture("status.json"),
    }
}

#[test]
fn plain_mode_lists_every_familiar_in_creation_order() {
    let mut env = captured_envelopes();
    // Put out-of-order created timestamps to prove sorting by `created`.
    env.familiars["data"] = json!([
        {"name": "second", "kind": "local", "id": "b", "key": "ed25519:b", "created": 200, "revoked": null, "allowed": []},
        {"name": "first",  "kind": "local", "id": "a", "key": "ed25519:a", "created": 100, "revoked": null, "allowed": ["write-note"]},
    ]);

    let realm = build_realm(&env, None);
    assert!(realm.plain);
    assert_eq!(realm.title, "Summonr");
    let names: Vec<&str> = realm.slots.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["first", "second"]);
    assert!(realm
        .slots
        .iter()
        .all(|s| s.twin.is_none() && s.motif.is_none()));
    assert!(realm.slots.iter().all(|s| !s.revoked));
}

#[test]
fn realm_office_without_familiar_is_absent() {
    let env = captured_envelopes();
    let rf = parse_realm(&realm_fixture("pandaemonium.yaml")).unwrap();
    let realm = build_realm(&env, Some(Ok(rf)));

    assert!(!realm.plain);
    assert_eq!(realm.title, "Pandæmonium");
    assert_eq!(realm.slots.len(), 2);
    assert_eq!(realm.slots[0].name, "Lilith");
    assert!(!realm.slots[0].revoked);
    assert_eq!(realm.slots[1].name, "Seere");
    assert!(!realm.slots[1].revoked);
    assert!(realm.slots.iter().all(|s| s.name != "Marbas"));
}

#[test]
fn familiar_missing_from_realm_is_appended_plainly() {
    let mut env = captured_envelopes();
    env.familiars["data"].as_array_mut().unwrap().push(json!({
        "name": "stranger",
        "kind": "local",
        "id": "z",
        "key": "ed25519:z",
        "created": 9999999999999_i64,
        "revoked": null,
        "allowed": ["extra-ritual"]
    }));
    let rf = parse_realm(&realm_fixture("pandaemonium.yaml")).unwrap();
    let realm = build_realm(&env, Some(Ok(rf)));

    assert_eq!(realm.slots.len(), 3);
    let last = realm.slots.last().unwrap();
    assert_eq!(last.name, "stranger");
    assert_eq!(last.familiar, "stranger");
    assert!(!last.revoked);
    assert!(last.motif.is_none());
    assert!(last.twin.is_none());
    assert_eq!(last.granted, vec!["extra-ritual"]);
}

#[test]
fn revoked_familiar_is_present_and_marked_revoked() {
    let mut env = captured_envelopes();
    env.familiars["data"][1]["revoked"] = json!(1796691860000_i64);
    let rf = parse_realm(&realm_fixture("pandaemonium.yaml")).unwrap();
    let realm = build_realm(&env, Some(Ok(rf)));

    let seere = realm.slots.iter().find(|s| s.familiar == "seere").unwrap();
    assert!(seere.revoked);

    let plain = build_realm(&env, None);
    let plain_seere = plain.slots.iter().find(|s| s.familiar == "seere").unwrap();
    assert!(plain_seere.revoked);
}

#[test]
fn owner_runs_and_petitions_belong_to_the_magus() {
    let mut env = captured_envelopes();
    // Add one active owner run (familiar: null) and one active lilith run.
    env.active["data"] = json!([
        {"id": "s-owner-active", "ritual": "write-note", "status": "running", "started": 1796691850300_i64, "familiar": null},
        {"id": "s-lilith-active", "ritual": "write-note", "status": "running", "started": 1796691850310_i64, "familiar": "familiar:lilith", "parent": "s-owner-active"}
    ]);
    let rf = parse_realm(&realm_fixture("pandaemonium.yaml")).unwrap();
    let realm = build_realm(&env, Some(Ok(rf)));

    assert_eq!(realm.magus.active_runs, 1);
    assert_eq!(realm.active_runs.len(), 2);
    assert_eq!(
        realm.active_runs[1].parent.as_deref(),
        Some("s-owner-active")
    );
    assert_eq!(realm.active_runs[1].familiar.as_deref(), Some("lilith"));
    assert_eq!(realm.magus.petitions_total, 2);
    // Captured petitions.json has 1 lilith petition + 1 owner (familiar: null) petition.
    let slot_petition_sum: u32 = realm.slots.iter().map(|s| s.petitions).sum();
    assert_eq!(slot_petition_sum, 1);
    let lilith = realm.slots.iter().find(|s| s.familiar == "lilith").unwrap();
    assert_eq!(lilith.active_runs, 1);
    assert_eq!(lilith.petitions, 1);
}

#[test]
fn slot_petitions_counted_by_familiar() {
    let env = captured_envelopes();
    let realm = build_realm(&env, None);

    let lilith = realm.slots.iter().find(|s| s.familiar == "lilith").unwrap();
    let seere = realm.slots.iter().find(|s| s.familiar == "seere").unwrap();
    assert_eq!(lilith.petitions, 1);
    assert_eq!(seere.petitions, 0);
    assert_eq!(realm.magus.petitions_total, 2);
    assert_eq!(realm.chain.count, 2);
    assert_eq!(realm.chain.graveyard, 2);
    assert_eq!(realm.graveyard_runs.len(), 2);
    assert_eq!(realm.graveyard_runs[0].tokens, 11);
    assert_eq!(realm.graveyard_runs[1].familiar.as_deref(), Some("lilith"));
    assert!(!realm.chain.head.is_empty());
    assert!(!realm.feed.is_empty());
    assert!(realm.feed.len() <= 12);
    assert!(realm.feed.windows(2).all(|w| w[0].at_ms >= w[1].at_ms));
}

#[test]
fn bad_realm_falls_back_to_plain_with_notice() {
    let env = captured_envelopes();
    let bad = parse_realm(&realm_fixture("bad-motif.yaml"));
    let err_text = bad.as_ref().unwrap_err().to_string();
    let realm = build_realm(&env, Some(bad));

    assert!(realm.plain);
    assert_eq!(realm.title, "Summonr");
    assert!(
        realm
            .notice
            .as_deref()
            .is_some_and(|n| n.contains(&err_text)),
        "notice should include RealmError: {:?}",
        realm.notice
    );
    assert_eq!(realm.slots.len(), 2);
}

#[test]
fn snapshot_from_failed_envelope() {
    let mut env = captured_envelopes();
    env.familiars = json!({
        "schema_version": 1,
        "ok": false,
        "data": null,
        "error": {"code": "core_unavailable", "message": "connection refused"},
        "warnings": []
    });
    let rf = parse_realm(&realm_fixture("pandaemonium.yaml")).unwrap();
    let realm = build_realm(&env, Some(Ok(rf)));

    assert!(realm.slots.is_empty());
    assert_eq!(
        realm.notice.as_deref(),
        Some("core unreachable: connection refused")
    );
}

#[test]
fn granted_lists_actual_allowed_rituals() {
    let env = captured_envelopes();
    let rf = parse_realm(&realm_fixture("pandaemonium.yaml")).unwrap();
    let realm = build_realm(&env, Some(Ok(rf)));

    let lilith = realm.slots.iter().find(|s| s.familiar == "lilith").unwrap();
    let seere = realm.slots.iter().find(|s| s.familiar == "seere").unwrap();
    assert_eq!(lilith.granted, vec!["write-note"]);
    assert!(seere.granted.is_empty());
}
