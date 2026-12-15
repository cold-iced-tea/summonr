//! Priced operations: the owner declares what an operation costs (renting a
//! machine, acquiring a runtime) and Summonr charges it against the run's cost
//! ceiling and pools before the operation runs or is held.
use super::test_home::Home;
use super::*;

fn priced_home(extra: &str) -> Home {
    let cwd = std::env::temp_dir().join("summonr-test-priced-cwd");
    let _ = std::fs::create_dir_all(&cwd);
    let h = Home::new(&format!(
        "commands:\n  poke: {{program: /bin/true, cwd: '{0}', effect: write}}\n  other: {{program: /bin/true, cwd: '{0}', effect: write}}\ncosts:\n  \"cmd:poke\": \"$0.30\"\n  \"cmd:other\": \"$0.30\"\n{extra}",
        cwd.display()
    ));
    h
}

fn pokes(h: &Home, steps: usize, mana: Value, hold: bool) {
    let steps: Vec<Value> = (0..steps)
        .map(|i| {
            let mut s = json!({"id": format!("p{i}"), "operation": "cmd.write",
                               "arguments": {"command": "poke", "params": {}}});
            if hold {
                s["hold"] = json!(true);
                s["unbound"] = json!(true);
            }
            s
        })
        .collect();
    h.inscribe_def(
        json!({"ritual": "poke", "reagents": {"cmd": {"select": ["write"]}},
               "requires": [{"reagent": "cmd", "action": "write", "on": {"command": "poke"}}],
               "mana": mana, "steps": steps, "return": {"ok": true}}),
        false,
    );
}

fn grant(h: &Home) {
    h.call("grant", json!({"ritual": "poke", "scopes": [{"reagent": "cmd", "select": ["write"]}],
                           "on": {"command": "poke"}})).unwrap();
}

#[test]
fn a_priced_operation_is_charged_and_refused_past_the_ceiling() {
    let h = priced_home("");
    pokes(&h, 2, json!({"cost": "$0.50"}), false);
    grant(&h);
    let out = h.run(json!({"target": "poke"}));
    assert_eq!(out["outcome"], "exhausted", "{out}");
    assert_eq!(out["cost_microusd"], 300_000, "only the first poke ran: {out}");
    assert!(out["error"].as_str().unwrap_or("").contains("cmd:poke"), "{out}");
}

#[test]
fn a_priced_operation_is_charged_when_held() {
    let h = priced_home("");
    pokes(&h, 1, json!({"cost": "$1"}), true);
    grant(&h);
    let out = h.run(json!({"target": "poke"}));
    assert_eq!(out["cost_microusd"], 300_000, "{out}");
    assert_eq!(h.petitions(), 1);
}

#[test]
fn an_unauthorized_priced_operation_is_not_charged() {
    // The grant covers `poke`; the step calls `other`, which is priced too.
    let h = priced_home("");
    h.inscribe_def(
        json!({"ritual": "poke", "reagents": {"cmd": {"select": ["write"]}},
               "requires": [{"reagent": "cmd", "action": "write", "on": {"command": "poke"}}],
               "mana": {"cost": "$1"},
               "steps": [{"id": "x", "operation": "cmd.write", "arguments": {"command": "other", "params": {}}}],
               "return": {"ok": true}}),
        false,
    );
    grant(&h);
    let out = h.run(json!({"target": "poke"}));
    assert_ne!(out["outcome"], "returned", "{out}");
    assert_eq!(out["cost_microusd"].as_u64().unwrap_or(0), 0, "{out}");
}

#[test]
fn priced_operations_draw_from_pools() {
    let h = priced_home("pools:\n  ops:\n    cost: \"$0.50\"\n    every: 1d\n    rituals: [poke]\n");
    pokes(&h, 2, json!({}), false);
    grant(&h);
    let out = h.run(json!({"target": "poke"}));
    assert_eq!(out["outcome"], "exhausted", "{out}");
    assert_eq!(out["cost_microusd"], 300_000, "{out}");
}

#[test]
fn a_refused_priced_operation_leaves_the_pool_untouched() {
    let h = priced_home("pools:\n  ops:\n    cost: \"$0.20\"\n    every: 1d\n    rituals: [poke]\n");
    pokes(&h, 1, json!({}), false);
    grant(&h);
    for _ in 0..2 {
        let out = h.run(json!({"target": "poke"}));
        assert_eq!(out["outcome"], "exhausted", "{out}");
    }
    let pools = h.call("pool_list", json!({})).unwrap();
    assert_eq!(pools[0]["spent_microusd"], 0, "{pools}");
    assert_eq!(pools[0]["remaining_microusd"], 200_000, "{pools}");
}

#[test]
fn malformed_costs_fail_config_load() {
    for bad in [
        "costs:\n  \"cmd:missing\": \"$1\"\n",
        "costs:\n  \"cmd.write\": \"cheap\"\n",
        "costs:\n  \"nonsense\": \"$1\"\n",
    ] {
        let dir = crate::store::test_support::TempDir::new("summonr-costs");
        let p = Paths { runtime: dir.join("run"), state: dir.join("state"), config: dir.join("config") };
        std::fs::create_dir_all(&p.config).unwrap();
        std::fs::write(p.config.join("config.yaml"), bad).unwrap();
        let err = crate::util::load_config(&p).unwrap_err();
        assert!(err.contains("costs"), "{bad}: {err}");
    }
}
