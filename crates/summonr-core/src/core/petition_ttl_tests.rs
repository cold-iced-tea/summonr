//! Per-step petition expiry: a held write may set `petition_ttl`, never past
//! the owner's global `petition_ttl` ceiling.
use super::test_home::Home;
use super::*;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

fn home(config: &str) -> Home {
    let cwd = std::env::temp_dir().join("summonr-test-ttl-cwd");
    let _ = std::fs::create_dir_all(&cwd);
    Home::new(&format!(
        "commands:\n  poke: {{program: /bin/true, cwd: '{}', effect: write}}\n{config}",
        cwd.display()
    ))
}

fn def(step: Value) -> Value {
    let mut s = json!({"id": "p", "operation": "cmd.write",
                       "arguments": {"command": "poke", "params": {}}});
    for (k, v) in step.as_object().unwrap() {
        s[k] = v.clone();
    }
    json!({"ritual": "poke", "reagents": {"cmd": {"select": ["write"]}},
           "requires": [{"reagent": "cmd", "action": "write", "on": {"command": "poke"}}],
           "steps": [s], "return": {"ok": true}})
}

fn inscribe(h: &Home, step: Value) -> Result<Value, RpcErr> {
    let path = h.root.join(format!("{}.json", new_id("r")));
    std::fs::write(&path, def(step).to_string()).unwrap();
    h.call("inscribe", json!({"path": path.to_str().unwrap(), "replace": false}))
}

/// Run the held ritual and return the petition's lifetime (`expires - created`).
fn held_lifetime(h: &Home, step: Value) -> Option<i64> {
    inscribe(h, step).unwrap();
    h.call("grant", json!({"ritual": "poke", "scopes": [{"reagent": "cmd", "select": ["write"]}],
                           "on": {"command": "poke"}})).unwrap();
    let out = h.run(json!({"target": "poke"}));
    assert_eq!(h.petitions(), 1, "{out}");
    let (created, expires): (i64, Option<i64>) = h.core.db.lock().unwrap()
        .query_row("SELECT created, expires FROM petitions", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    expires.map(|e| e - created)
}

fn refused(h: &Home, step: Value, needle: &str) {
    let err = inscribe(h, step).expect_err("must be refused at compile time");
    assert!(err.message.contains(needle), "{}", err.message);
}

#[test]
fn a_step_petition_ttl_overrides_the_global_one() {
    let h = home("petition_ttl: \"24h\"\n");
    let life = held_lifetime(&h, json!({"hold": true, "unbound": true, "petition_ttl": "10m"}));
    assert_eq!(life, Some(10 * MINUTE));
}

#[test]
fn a_step_petition_ttl_applies_without_a_global_one() {
    let h = home("");
    let life = held_lifetime(&h, json!({"hold": true, "unbound": true, "petition_ttl": "90s"}));
    assert_eq!(life, Some(90_000));
}

#[test]
fn a_step_petition_ttl_may_equal_the_ceiling() {
    let h = home("petition_ttl: \"1h\"\n");
    let life = held_lifetime(&h, json!({"hold": true, "unbound": true, "petition_ttl": "60m"}));
    assert_eq!(life, Some(HOUR));
}

#[test]
fn without_a_step_petition_ttl_the_global_one_applies() {
    let h = home("petition_ttl: \"24h\"\n");
    assert_eq!(held_lifetime(&h, json!({"hold": true, "unbound": true})), Some(24 * HOUR));
    let h = home("");
    assert_eq!(held_lifetime(&h, json!({"hold": true, "unbound": true})), None);
}

#[test]
fn a_step_petition_ttl_above_the_global_ceiling_is_refused() {
    let h = home("petition_ttl: \"1h\"\n");
    refused(&h, json!({"hold": true, "unbound": true, "petition_ttl": "2h"}), "exceeds the configured global petition_ttl");
    refused(&h, json!({"hold": true, "unbound": true, "petition_ttl": "3600001ms"}), "exceeds");
}

#[test]
fn a_step_petition_ttl_needs_a_step_that_can_hold() {
    let h = home("");
    refused(&h, json!({"petition_ttl": "10m"}), "applies only to a step that can hold");
    refused(&h, json!({"hold": false, "petition_ttl": "10m"}), "applies only to a step that can hold");
    let path = h.root.join("model.json");
    std::fs::write(&path, json!({"ritual": "m", "model": "mock/keyword",
        "steps": [{"id": "m", "model": {"prompt": "x"}, "petition_ttl": "10m"}],
        "return": {"ok": true}}).to_string()).unwrap();
    let err = h.call("inscribe", json!({"path": path.to_str().unwrap(), "replace": false})).unwrap_err();
    assert!(err.message.contains("do not apply to its kind"), "{}", err.message);
}

#[test]
fn a_malformed_step_petition_ttl_is_refused() {
    let h = home("");
    for (bad, why) in [("10", "needs a unit"), ("ten minutes", "whole number"),
                       ("10d", "unknown unit"), ("0s", "greater than zero"), ("", "needs a unit")] {
        refused(&h, json!({"hold": true, "unbound": true, "petition_ttl": bad}), why);
    }
}
