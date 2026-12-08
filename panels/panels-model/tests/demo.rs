use panels_model::{
    apply_demo, build_realm, parse_demo, parse_realm, script_duration_ms, Envelopes, ImpDot,
};
use serde_json::Value;
use std::path::PathBuf;

fn env_fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/envelopes")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn realm_fixture() -> String {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/realm/pandaemonium.yaml");
    std::fs::read_to_string(path).unwrap()
}

fn demo_script_text() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("demo/pandaemonium.jsonl");
    std::fs::read_to_string(path).unwrap()
}

fn sample_realm() -> panels_model::Realm {
    let mut env = Envelopes {
        familiars: env_fixture("familiars.json"),
        active: env_fixture("active.json"),
        ended: env_fixture("ended.json"),
        petitions: env_fixture("petitions.json"),
        chain: env_fixture("chain.json"),
        status: env_fixture("status.json"),
    };
    env.familiars["data"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"name": "andromalius", "created": 1796691850000_i64}));
    let rf = parse_realm(&realm_fixture()).unwrap();
    build_realm(&env, Some(Ok(rf)))
}

#[test]
fn demo_sets_flag_and_never_changes_real_counts() {
    let script = parse_demo(&demo_script_text()).expect("parse demo script");
    let mut realm = sample_realm();

    let real_runs_before: Vec<u32> = realm.slots.iter().map(|s| s.active_runs).collect();
    let real_petitions_before: Vec<u32> = realm.slots.iter().map(|s| s.petitions).collect();
    let magus_before = realm.magus.clone();
    let real_feed_before = realm.feed.clone();

    apply_demo(&mut realm, &script, 25_000);

    assert!(realm.demo);
    assert_eq!(
        realm
            .slots
            .iter()
            .map(|s| s.active_runs)
            .collect::<Vec<_>>(),
        real_runs_before
    );
    assert_eq!(
        realm.slots.iter().map(|s| s.petitions).collect::<Vec<_>>(),
        real_petitions_before
    );
    assert_eq!(realm.magus, magus_before);
    assert_eq!(realm.feed, real_feed_before);

    let andro = realm
        .slots
        .iter()
        .find(|s| s.familiar == "andromalius")
        .unwrap();
    assert!(andro.demo_spoke_lit);
    assert_eq!(andro.demo_imps, vec![ImpDot { cap: 2, at_work: 1 }]);
    assert!(!realm.demo_feed.is_empty());
    assert_eq!(realm.demo_feed[0].who, "Andromalius");
}

#[test]
fn demo_loops() {
    let script = parse_demo(&demo_script_text()).expect("parse demo script");
    let duration = script_duration_ms(&script);
    assert!(
        (55_000..=65_000).contains(&duration),
        "expected ~60s loop, got {duration}ms"
    );

    let mut first = sample_realm();
    let mut wrapped = sample_realm();
    apply_demo(&mut first, &script, 25_000);
    apply_demo(&mut wrapped, &script, 25_000 + duration * 3);

    assert_eq!(first, wrapped);

    // At 52s (after 50s spoke-off), Andromalius's demo spoke is off again.
    let mut later = sample_realm();
    apply_demo(&mut later, &script, 52_000);
    let andro = later
        .slots
        .iter()
        .find(|s| s.familiar == "andromalius")
        .unwrap();
    assert!(!andro.demo_spoke_lit);
}
