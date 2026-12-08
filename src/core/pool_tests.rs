//! Spending pools: a standing cost budget across runs, declared by the owner.
use super::*;

fn paths() -> (crate::store::test_support::TempDir, Paths) {
    let root = crate::store::test_support::TempDir::new("summonr-pool-test");
    let paths = Paths {
        runtime: root.join("run"),
        state: root.join("state"),
        config: root.join("config"),
    };
    (root, paths)
}

fn core_with(pools: &str) -> (crate::store::test_support::TempDir, Arc<Core>, std::path::PathBuf) {
    core_priced(10000.0, pools)
}

/// `rate` is USD per million tokens for `mock/keyword`, input and output alike.
fn core_priced(rate: f64, pools: &str) -> (crate::store::test_support::TempDir, Arc<Core>, std::path::PathBuf) {
    let (temp, p) = paths();
    std::fs::create_dir_all(&p.config).unwrap();
    let priced = format!("pricing:\n  \"mock/keyword\":\n    input_per_mtok_usd: {rate:?}\n    output_per_mtok_usd: {rate:?}\n");
    std::fs::write(p.config.join("config.yaml"), format!("{priced}{pools}")).unwrap();
    let c = Core::open(p.clone()).unwrap();
    let f = p.state.parent().unwrap().join("ask.yaml");
    std::fs::write(
        &f,
        r#"
ritual: pooled
model: mock/keyword
mana: {requests: 1, cost: "$1", time: 1m}
steps:
  - id: ask
    model:
      instructions: "pick"
      prompt: "hello world this has several tokens"
      schema:
        type: object
        properties: {choice: {type: string, enum: [hello, other]}}
        required: [choice]
return:
  choice: "${steps.ask.output.choice}"
"#,
    )
    .unwrap();
    (temp, c, f)
}

fn run(c: &Arc<Core>, f: &std::path::Path) -> Value {
    let started = c.dispatch("invoke", json!({"target": f.to_str().unwrap()})).unwrap();
    c.dispatch("wait", json!({"summon": started["summon"], "timeout_ms": 10_000})).unwrap()
}

#[test]
fn a_pool_lowers_a_runs_cost_ceiling_below_its_own() {
    // One request costs well over 100 µ$; the pool holds 50 µ$.
    let (_t, c, f) = core_with("pools:\n  tight:\n    cost: \"$0.00005\"\n    every: 30d\n    rituals: [pooled]\n");
    let ended = run(&c, &f);
    assert_eq!(ended["outcome"], "exhausted", "{ended}");
    let events = c.dispatch("events", json!({"summon": ended["id"]})).unwrap();
    let start = events.as_array().unwrap().iter().find(|e| e["kind"] == "summon.start").unwrap();
    assert_eq!(start["data"]["pools"][0]["pool"], "tight", "{start}");
    assert_eq!(start["data"]["pools"][0]["reserved_microusd"], 50, "{start}");
}

#[test]
fn spending_across_runs_exhausts_the_pool() {
    // At $10 per million tokens a run costs a few hundred µ$; the pool holds 1000.
    let (_t, c, f) = core_priced(10.0, "pools:\n  month:\n    cost: \"$0.001\"\n    every: 30d\n");
    let mut returned = 0;
    let mut refused = None;
    for _ in 0..40 {
        let ended = run(&c, &f);
        match (ended["outcome"].as_str(), ended["requests"].as_u64()) {
            (Some("returned"), _) => returned += ended["cost_microusd"].as_u64().unwrap(),
            // The last affordable request may overrun the remainder: Summonr knows a
            // prompt's size only after inference ("Not built yet": exact ceilings).
            (Some("exhausted"), Some(1)) => {}
            (Some("exhausted"), Some(0)) => {
                refused = Some(ended);
                break;
            }
            _ => panic!("unexpected: {ended}"),
        }
    }
    let refused = refused.expect("the pool must run dry");
    assert!(returned > 0 && returned <= 1000, "returned runs stayed within the pool: {returned}");
    assert!(refused["error"].as_str().unwrap_or("").contains("cost limit"), "{refused}");
    let pools = c.dispatch("pool_list", json!({})).unwrap();
    assert_eq!(pools[0]["name"], "month");
    assert_eq!(pools[0]["budget_microusd"], 1000);
    assert_eq!(pools[0]["reserved_microusd"], 0, "nothing running: {pools}");
    assert_eq!(pools[0]["remaining_microusd"], 0, "{pools}");
}

#[test]
fn runs_outside_a_pools_selectors_do_not_draw() {
    let (_t, c, f) = core_with("pools:\n  other:\n    cost: \"$0\"\n    every: 1h\n    rituals: [something-else]\n    familiars: [nobody]\n");
    let ended = run(&c, &f);
    assert_eq!(ended["outcome"], "returned", "{ended}");
    let pools = c.dispatch("pool_list", json!({})).unwrap();
    assert_eq!(pools[0]["spent_microusd"], 0);
}

#[test]
fn running_runs_reserve_so_parallel_runs_cannot_overspend() {
    let (_t, c, _f) = core_with("pools:\n  shared:\n    cost: \"$0.001\"\n    every: 1h\n");
    // Two runs start before either finishes; the second sees the first's reservation.
    let (first, _) = c.draw_pools("s-a", "r", "", Some(600));
    let (second, _) = c.draw_pools("s-b", "r", "", Some(600));
    assert_eq!((first, second), (Some(600), Some(400)));
    let (third, draws) = c.draw_pools("s-c", "r", "", None);
    assert_eq!(third, Some(0), "nothing left: {draws:?}");
}

#[test]
fn familiar_selector_matches_the_caller() {
    let (_t, c, _f) = core_with("pools:\n  seere:\n    cost: \"$1\"\n    every: 1d\n    familiars: [seere]\n");
    assert_eq!(c.draw_pools("s-1", "r", "familiar:seere", None).0, Some(1_000_000));
    assert_eq!(c.draw_pools("s-2", "r", "familiar:lilith", None).0, None);
    assert_eq!(c.draw_pools("s-3", "r", "", Some(5)).0, None);
}

#[test]
fn malformed_pools_fail_config_load() {
    for bad in [
        "pools:\n  p:\n    cost: \"cheap\"\n    every: 1d\n",
        "pools:\n  p:\n    cost: \"$1\"\n    every: forever\n",
        "pools:\n  p:\n    cost: \"$1\"\n    every: 0h\n",
        "pools:\n  p:\n    cost: \"$1\"\n    every: 1d\n    teams: [x]\n",
    ] {
        let (_t, p) = paths();
        std::fs::create_dir_all(&p.config).unwrap();
        std::fs::write(p.config.join("config.yaml"), bad).unwrap();
        let err = Config::load(&p).unwrap_err();
        assert!(err.contains("pools") || err.contains("unknown field"), "{bad}: {err}");
    }
}

#[test]
fn pool_windows_accept_days() {
    assert_eq!(crate::util::parse_window("30d").unwrap(), 30 * 86_400_000);
    assert_eq!(crate::util::parse_window("12h").unwrap(), 12 * 3_600_000);
    assert!(crate::util::parse_window("0d").is_err());
}

#[test]
fn exploration_pool_separates_sweeps_from_production_pools() {
    let (_t, c, f) = core_priced(
        10.0,
        "pools:\n  prod:\n    cost: \"$1\"\n    every: 30d\n    rituals: [pooled]\n  rd:\n    cost: \"$1\"\n    every: 7d\n    kind: exploration\n    rituals: [exp-only]\n",
    );
    // Inscribe both `pooled` (matches prod) and `exp-only` (matches exploration only).
    c.dispatch("inscribe", json!({"path": f.to_str().unwrap()})).unwrap();
    let exp_path = f.parent().unwrap().join("exp-only.yaml");
    std::fs::write(
        &exp_path,
        r#"
ritual: exp-only
model: mock/keyword
mana: {requests: 1, cost: "$1", time: 1m}
steps:
  - id: ask
    model:
      instructions: "pick"
      prompt: "hello world this has several tokens"
      schema:
        type: object
        properties: {choice: {type: string, enum: [hello, other]}}
        required: [choice]
return:
  choice: "${steps.ask.output.choice}"
"#,
    )
    .unwrap();
    c.dispatch("inscribe", json!({"path": exp_path.to_str().unwrap()})).unwrap();

    // Ordinary run of `exp-only` does NOT draw from the exploration pool.
    let ordinary = run(&c, &exp_path);
    assert_eq!(ordinary["outcome"], "returned", "{ordinary}");
    let pools = c.dispatch("pool_list", json!({})).unwrap();
    let rd = pools.as_array().unwrap().iter().find(|p| p["name"] == "rd").unwrap();
    assert_eq!(rd["kind"], "exploration");
    assert_eq!(rd["spent_microusd"], 0);

    // `experiment_sweep` refuses `pooled` because it matches production pool `prod`.
    let err = c
        .dispatch(
            "experiment_sweep",
            json!({"ritual": "pooled", "models": ["mock/keyword"]}),
        )
        .unwrap_err();
    assert!(err.message.contains("production pool"), "{}", err.message);

    // `experiment_sweep` of `exp-only` draws from exploration pool `rd`.
    let sweep = c
        .dispatch(
            "experiment_sweep",
            json!({"ritual": "exp-only", "models": ["mock/keyword"]}),
        )
        .unwrap();
    assert_eq!(sweep["trial_count"], 1);
    let pools = c.dispatch("pool_list", json!({})).unwrap();
    let rd = pools.as_array().unwrap().iter().find(|p| p["name"] == "rd").unwrap();
    assert!(rd["spent_microusd"].as_u64().unwrap() > 0, "{rd}");
}

#[test]
fn expired_and_killed_pools_stop_new_draws() {
    let (_t, c, f) = core_with(
        "pools:\n  old:\n    cost: \"$10\"\n    every: 30d\n    expires: \"2020-01-01\"\n    rituals: [pooled]\n",
    );
    let err = c
        .dispatch("invoke", json!({"target": f.to_str().unwrap()}))
        .unwrap_err();
    assert_eq!(err.exit, 10);
    assert!(err.message.contains("expired"), "{}", err.message);
    let draws = c.dispatch("pool_draws", json!({"pool": "old"})).unwrap();
    assert_eq!(draws.as_array().unwrap().len(), 0);

    // Now test `pool_kill` on an active pool.
    let (_t2, c2, f2) = core_with("pools:\n  live:\n    cost: \"$10\"\n    every: 30d\n");
    let killed = c2.dispatch("pool_kill", json!({"pool": "live"})).unwrap();
    assert_eq!(killed["killed"], true);
    let list = c2.dispatch("pool_list", json!({})).unwrap();
    assert_eq!(list[0]["killed"], true);
    assert_eq!(list[0]["remaining_microusd"], 0);
    let err = c2
        .dispatch("invoke", json!({"target": f2.to_str().unwrap()}))
        .unwrap_err();
    assert!(err.message.contains("killed"), "{}", err.message);
}

#[test]
fn pool_draws_record_cadastral_metadata_and_epitaph_hash() {
    let (_t, c, f) = core_priced(
        10.0,
        "pools:\n  ops:\n    cost: \"$5\"\n    every: 30d\n    owner: team-ops\n    cost_center: cc-42\n",
    );
    let ended = run(&c, &f);
    assert_eq!(ended["outcome"], "returned", "{ended}");
    let draws = c
        .dispatch("pool_draws", json!({"cost_center": "cc-42"}))
        .unwrap();
    let arr = draws.as_array().unwrap();
    assert_eq!(arr.len(), 1, "{draws}");
    let d = &arr[0];
    assert_eq!(d["pool"], "ops");
    assert_eq!(d["owner"], "team-ops");
    assert_eq!(d["cost_center"], "cc-42");
    assert_eq!(d["ritual"], "pooled");
    assert_eq!(d["ritual_hash"], ended["hash"]);
    assert_eq!(d["epitaph_hash"].as_str().unwrap_or("").len(), 64);
    assert_eq!(d["cost_microusd"], ended["cost_microusd"]);
}

#[test]
fn shadow_costs_are_reported_not_charged_against_pool_budget() {
    let (_t, c, _f) = core_priced(
        10.0,
        "shadow_costs:\n  petition_review_usd: 0.50\n  retry_usd: 0.05\n  validation_failure_usd: 0.25\npools:\n  ops:\n    cost: \"$1.00\"\n    every: 30d\n",
    );
    let held_path = _t.join("held.yaml");
    let out_dir = _t.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root_str = out_dir.to_str().unwrap();
    std::fs::write(
        &held_path,
        format!(
            r#"
ritual: held-pooled
model: mock/keyword
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana: {{requests: 1, tool_calls: 1, cost: "$1", time: 1m}}
steps:
  - id: ask
    model:
      instructions: "pick"
      prompt: "hello world"
      schema:
        type: object
        properties: {{choice: {{type: string, enum: [hello, other]}}}}
        required: [choice]
  - id: save
    operation: file.write_text
    arguments: {{root: "{root_str}", path: "out.txt", text: "${{steps.ask.output.choice}}"}}
    hold: true
return:
  choice: "${{steps.ask.output.choice}}"
"#
        ),
    )
    .unwrap();
    c.dispatch("inscribe", json!({"path": held_path.to_str().unwrap()})).unwrap();
    c.dispatch(
        "grant",
        json!({"ritual": "held-pooled", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root_str}}),
    )
    .unwrap();
    let started = c.dispatch("invoke", json!({"target": "held-pooled"})).unwrap();
    let ended = c
        .dispatch("wait", json!({"summon": started["summon"], "timeout_ms": 10_000}))
        .unwrap();
    assert_eq!(ended["outcome"], "returned", "{ended}");
    // 1 held petition => $0.50 = 500_000 microusd shadow cost.
    assert_eq!(ended["shadow_cost_microusd"], 500_000, "{ended}");
    let real_cost = ended["cost_microusd"].as_u64().unwrap();
    assert!(real_cost > 0 && real_cost < 500_000);

    let pools = c.dispatch("pool_list", json!({})).unwrap();
    let p = &pools[0];
    assert_eq!(p["spent_microusd"], real_cost);
    assert_eq!(p["shadow_cost_microusd"], 500_000);
    // Remaining is strictly real money (1_000_000 - real_cost), never reduced by shadow cost.
    assert_eq!(p["remaining_microusd"], 1_000_000 - real_cost);
}

#[test]
fn epitaph_seals_realized_usage_and_catches_cost_tampering() {
    let (_t, c, f) = core_priced(10.0, "");
    let ended = run(&c, &f);
    assert_eq!(ended["outcome"], "returned", "{ended}");
    let summon_id = ended["id"].as_str().unwrap();
    assert!(ended["cost_microusd"].as_u64().unwrap() > 0);

    let ok = c.dispatch("chain_verify", json!({})).unwrap();
    assert_eq!(ok["ok"], true, "{ok}");

    c.db.lock()
        .unwrap()
        .execute(
            "UPDATE summons SET cost_microusd = 0 WHERE id = ?1",
            params![summon_id],
        )
        .unwrap();
    let tampered = c.dispatch("chain_verify", json!({})).unwrap();
    assert_eq!(tampered["ok"], false, "{tampered}");
    assert!(
        tampered["problem"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("usage differs from its epitaph"),
        "{tampered}"
    );
}


#[test]
fn experiment_sweep_respects_max_cost_and_weighs_shadow_costs() {
    let (_t, c, f) = core_priced(
        10_000.0,
        "shadow_costs:\n  validation_failure_usd: 0.25\n",
    );
    c.dispatch("inscribe", json!({"path": f.to_str().unwrap()})).unwrap();
    // Each trial costs > $0.05 at $10,000/Mtok; max_cost of $0.01 stops after the first trial.
    let sweep = c
        .dispatch(
            "experiment_sweep",
            json!({
                "ritual": "pooled",
                "models": ["mock/keyword"],
                "max_cost": "$0.01",
                "cases": [
                    {"id": "c1", "expect": {"choice": "wrong"}},
                    {"id": "c2", "expect": {"choice": "hello"}},
                ],
            }),
        )
        .unwrap();
    assert_eq!(sweep["budget_stopped"], true, "{sweep}");
    assert_eq!(sweep["trial_count"], 1, "{sweep}");

    // Judge counts validation_failure_usd ($0.25 = 250_000 µ$) in shadow_cost_microusd & total_cost_microusd.
    let judged = c
        .dispatch("experiment_judge", json!({"experiment": sweep["experiment"]}))
        .unwrap();
    assert_eq!(judged["trials"][0]["shadow_cost_microusd"], 250_000, "{judged}");
    assert!(
        judged["variants"][0]["mean_total_cost_microusd"].as_f64().unwrap() >= 250_000.0,
        "{judged}"
    );
}
