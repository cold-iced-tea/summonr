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
