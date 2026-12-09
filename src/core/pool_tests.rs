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
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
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
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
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
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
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
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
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
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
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
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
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
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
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
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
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
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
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

#[test]
fn watermarks_fire_once_per_window_in_events_audit_log_and_pool_list() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (_t, c, f) = core_priced(
        10.0,
        "pools:\n  reqs:\n    requests: 4\n    every: 1h\n",
    );
    // Run 1: 1/4 = 25% -> no watermark yet.
    let r1 = run(&c, &f);
    assert_eq!(r1["outcome"], "returned", "{r1}");
    let ev1 = c.dispatch("events", json!({"summon": r1["id"]})).unwrap();
    assert!(!ev1.as_array().unwrap().iter().any(|e| e["kind"] == "pool.watermark"));

    // Run 2: 2/4 = 50% -> crosses 50% watermark once.
    let r2 = run(&c, &f);
    assert_eq!(r2["outcome"], "returned", "{r2}");
    let ev2 = c.dispatch("events", json!({"summon": r2["id"]})).unwrap();
    let wm2: Vec<_> = ev2
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "pool.watermark")
        .collect();
    assert_eq!(wm2.len(), 1, "{ev2}");
    assert_eq!(wm2[0]["data"]["threshold_pct"], 50);
    assert_eq!(wm2[0]["data"]["dimension"], "requests");

    // Run 3: 3/4 = 75% -> 50% must not re-fire, 80% not yet reached.
    let r3 = run(&c, &f);
    assert_eq!(r3["outcome"], "returned", "{r3}");
    let ev3 = c.dispatch("events", json!({"summon": r3["id"]})).unwrap();
    assert!(!ev3.as_array().unwrap().iter().any(|e| e["kind"] == "pool.watermark"));

    // Run 4: 4/4 = 100% -> crosses 80% watermark.
    let r4 = run(&c, &f);
    assert_eq!(r4["outcome"], "returned", "{r4}");
    let ev4 = c.dispatch("events", json!({"summon": r4["id"]})).unwrap();
    let wm4: Vec<_> = ev4
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "pool.watermark")
        .collect();
    assert_eq!(wm4.len(), 1, "{ev4}");
    assert_eq!(wm4[0]["data"]["threshold_pct"], 80);

    // Run 5: pool is dry -> still ends exhausted (watermarks never alter behaviour).
    let r5 = run(&c, &f);
    assert_eq!(r5["outcome"], "exhausted", "{r5}");

    // Audit log recorded exactly two pool.watermark warnings (50% and 80%).
    let audit = c
        .dispatch("audit_list", json!({"action": "pool.watermark"}))
        .unwrap();
    let entries = audit.as_array().unwrap();
    assert_eq!(entries.len(), 2, "{audit}");

    // pool_list exposes both crossed watermarks.
    let pools = c.dispatch("pool_list", json!({})).unwrap();
    let wms = pools[0]["watermarks"].as_array().unwrap();
    assert_eq!(wms.len(), 2, "{pools}");
    assert_eq!(wms[0]["threshold_pct"], 50);
    assert_eq!(wms[1]["threshold_pct"], 80);
    assert_eq!(pools[0]["requests"]["remaining"], 0);
}

#[test]
fn token_request_and_time_pools_enforce_and_reserve_in_parallel() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    // 1. Parallel reservation for tokens and requests under one lock:
    let (_t, c, _f) = core_with(
        "pools:\n  cap:\n    tokens: 1000\n    requests: 3\n    time: 60s\n    every: 1h\n",
    );
    let own = pools::PoolCaps {
        cost_microusd: None,
        tokens: Some(600),
        requests: Some(2),
        time_ms: Some(40_000),
    };
    let (first, _) =
        c.draw_pools_caps("s-1", "r", "", "", own, crate::util::PoolKind::Production);
    let (second, _) =
        c.draw_pools_caps("s-2", "r", "", "", own, crate::util::PoolKind::Production);
    let (third, _) =
        c.draw_pools_caps("s-3", "r", "", "", own, crate::util::PoolKind::Production);
    assert_eq!((first.tokens, second.tokens, third.tokens), (Some(600), Some(400), Some(0)));
    assert_eq!((first.requests, second.requests, third.requests), (Some(2), Some(1), Some(0)));
    assert_eq!((first.time_ms, second.time_ms, third.time_ms), (Some(40_000), Some(20_000), Some(0)));

    // 2. End-to-end request-only pool (no `cost:` declared):
    let (_t2, c2, f2) = core_with("pools:\n  req_only:\n    requests: 2\n    every: 1h\n");
    assert_eq!(run(&c2, &f2)["outcome"], "returned");
    assert_eq!(run(&c2, &f2)["outcome"], "returned");
    let third_run = run(&c2, &f2);
    assert_eq!(third_run["outcome"], "exhausted", "{third_run}");
    assert!(
        third_run["error"].as_str().unwrap_or("").contains("request limit"),
        "{third_run}"
    );

    // 3. End-to-end token-only pool:
    let (_t3, c3, f3) = core_with("pools:\n  tok_only:\n    tokens: 5\n    every: 1h\n");
    let tok_run = run(&c3, &f3);
    assert_eq!(tok_run["outcome"], "exhausted", "{tok_run}");
    assert!(
        tok_run["error"].as_str().unwrap_or("").contains("token"),
        "{tok_run}"
    );

    // 4. End-to-end time-only pool:
    let (_t4, c4, f4) = core_with("pools:\n  time_only:\n    time: 0ms\n    every: 1h\n");
    let time_run = run(&c4, &f4);
    assert_eq!(time_run["outcome"], "exhausted", "{time_run}");
    assert!(
        time_run["error"].as_str().unwrap_or("").contains("time limit"),
        "{time_run}"
    );
}

#[test]
fn pool_config_rejects_empty_budgets_and_bad_warn_at() {
    for bad in [
        "pools:\n  p:\n    every: 1d\n",
        "pools:\n  p:\n    requests: 10\n    every: 1d\n    warn_at: [0]\n",
        "pools:\n  p:\n    requests: 10\n    every: 1d\n    warn_at: [101]\n",
        "pools:\n  p:\n    requests: 10\n    every: 1d\n    warn_at: [50, 50]\n",
    ] {
        let (_t, p) = paths();
        std::fs::create_dir_all(&p.config).unwrap();
        std::fs::write(p.config.join("config.yaml"), bad).unwrap();
        let err = Config::load(&p).unwrap_err();
        assert!(err.contains("pools.p"), "{bad}: {err}");
    }
}

#[test]
fn long_running_open_reservation_survives_rolling_window() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (_t, c, _f) = core_with(
        "pools:\n  tight:\n    cost: \"$0.01\"\n    tokens: 1000\n    requests: 2\n    time: 60s\n    every: 1h\n",
    );
    let now = crate::util::now_ms();
    let old_at = now - 2 * 3_600_000; // outside the 1h rolling window

    // Insert an open (still-running) summon and an ended summon at the same old timestamp.
    {
        let db = c.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, started, ended, requests, tokens, cost_microusd)
             VALUES ('s-open', 'pooled', 1, 'h1', 'running', ?1, NULL, 0, 0, NULL)",
            params![old_at],
        )
        .unwrap();
        db.execute(
            "INSERT INTO pool_draws (summon, pool, reserved, at, reserved_tokens, reserved_requests, reserved_time_ms)
             VALUES ('s-open', 'tight', 10000, ?1, 1000, 2, 60000)",
            params![old_at],
        )
        .unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, outcome, started, ended, requests, tokens, cost_microusd)
             VALUES ('s-ended', 'pooled', 1, 'h1', 'ended', 'returned', ?1, ?2, 2, 500, 5000)",
            params![old_at, old_at + 1000],
        )
        .unwrap();
        db.execute(
            "INSERT INTO pool_draws (summon, pool, reserved, at, reserved_tokens, reserved_requests, reserved_time_ms)
             VALUES ('s-ended', 'tight', 10000, ?1, 1000, 2, 60000)",
            params![old_at],
        )
        .unwrap();
    }

    // While `s-open` is still running, its reservation must still reduce available budget
    // even though `d.at` is older than the 1h window; `s-ended` has aged out.
    let status = c.dispatch("pool_list", json!({})).unwrap();
    assert_eq!(status[0]["spent_microusd"], 0, "{status}");
    assert_eq!(status[0]["reserved_microusd"], 10000, "{status}");
    assert_eq!(status[0]["remaining_microusd"], 0, "{status}");
    assert_eq!(status[0]["requests"]["spent"], 0, "{status}");
    assert_eq!(status[0]["requests"]["reserved"], 2, "{status}");
    assert_eq!(status[0]["requests"]["remaining"], 0, "{status}");

    // A second run must NOT be able to overspend the pool while `s-open` is still running.
    let own = pools::PoolCaps {
        cost_microusd: Some(5000),
        tokens: Some(500),
        requests: Some(1),
        time_ms: Some(10_000),
    };
    let (capped, _) = c.draw_pools_caps("s-next", "pooled", "", "", own, crate::util::PoolKind::Production);
    assert_eq!(capped.requests, Some(0), "second run must not overspend open reservation");
    assert_eq!(capped.cost_microusd, Some(0));
    assert_eq!(capped.tokens, Some(0));
    assert_eq!(capped.time_ms, Some(0));

    // Once `s-open` ends at `now` (inside the 1h window), its reservation becomes its
    // realized spend counted by end time, even though it started outside the window.
    c.db.lock()
        .unwrap()
        .execute(
            "UPDATE summons SET status='ended', outcome='returned', ended=?1, requests=1, tokens=250, cost_microusd=3000 WHERE id='s-open'",
            params![now],
        )
        .unwrap();
    let after_end = c.dispatch("pool_list", json!({})).unwrap();
    assert_eq!(after_end[0]["requests"]["reserved"], 0, "{after_end}");
    assert_eq!(after_end[0]["requests"]["spent"], 1, "{after_end}");
    assert_eq!(after_end[0]["requests"]["remaining"], 1, "{after_end}");
    assert_eq!(after_end[0]["spent_microusd"], 3000, "{after_end}");
    assert_eq!(after_end[0]["tokens"]["spent"], 250, "{after_end}");

    // Even if `s-open` is pruned while its epitaph records `ended = now`, its spend still counts.
    {
        let mut db = c.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        crate::core::epitaphs::write_epitaph(&tx, &c.key, "s-open").unwrap();
        tx.execute("DELETE FROM summons WHERE id='s-open'", []).unwrap();
        tx.commit().unwrap();
    }
    let after_prune = c.dispatch("pool_list", json!({})).unwrap();
    assert_eq!(after_prune[0]["requests"]["spent"], 1, "{after_prune}");
    assert_eq!(after_prune[0]["requests"]["remaining"], 1, "{after_prune}");
    assert_eq!(after_prune[0]["spent_microusd"], 3000, "{after_prune}");

    // Only once an ended run's end time falls outside the window does it age out.
    let aged_body = json!({
        "v": 1, "run": "s-open", "started": old_at, "ended": old_at + 1000,
        "outcome": "returned", "usage": {"requests": 1, "tokens": 250, "cost_microusd": 3000}
    });
    c.db.lock()
        .unwrap()
        .execute(
            "UPDATE epitaphs SET body=?1 WHERE run='s-open'",
            params![aged_body.to_string()],
        )
        .unwrap();
    let after_age = c.dispatch("pool_list", json!({})).unwrap();
    assert_eq!(after_age[0]["requests"]["spent"], 0, "{after_age}");
    assert_eq!(after_age[0]["requests"]["remaining"], 2, "{after_age}");
}

#[test]
fn pruning_settled_run_preserves_pool_remainder_and_next_ceiling() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (_t, c, _f) = core_priced(
        10.0,
        "pools:\n  cap:\n    cost: \"$1\"\n    tokens: 10000\n    requests: 10\n    time: 60s\n    every: 1h\n",
    );
    let ritual_file = c.paths.state.parent().unwrap().join("reserve10-use1.yaml");
    std::fs::write(
        &ritual_file,
        r#"
ritual: reserve10-use1
model: mock/keyword
mana: {requests: 10, tokens: 5000, cost: "$0.50", time: 30s}
steps:
  - id: ask
    model:
      instructions: "pick"
      prompt: "hello world"
      schema:
        type: object
        properties: {choice: {type: string, enum: [hello, other]}}
        required: [choice]
return:
  choice: "${steps.ask.output.choice}"
"#,
    )
    .unwrap();

    let ended = run(&c, &ritual_file);
    assert_eq!(ended["outcome"], "returned", "{ended}");
    assert_eq!(ended["requests"], 1, "{ended}");

    let before = c.dispatch("pool_list", json!({})).unwrap();
    assert_eq!(before[0]["requests"]["spent"], 1, "{before}");
    assert_eq!(before[0]["requests"]["remaining"], 9, "{before}");

    // Prune the ended summon row (`days: 0`), leaving its epitaph intact.
    let pruned = c.dispatch("audit_prune", json!({"days": 0})).unwrap();
    assert_eq!(pruned["pruned"], 1, "{pruned}");
    let summon_count: i64 = c
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM summons", [], |r| r.get(0))
        .unwrap();
    assert_eq!(summon_count, 0);

    // Pool remainder across every dimension must be unchanged by pruning.
    let after = c.dispatch("pool_list", json!({})).unwrap();
    assert_eq!(after[0]["spent_microusd"], before[0]["spent_microusd"], "{after}");
    assert_eq!(after[0]["remaining_microusd"], before[0]["remaining_microusd"], "{after}");
    for dim in ["requests", "tokens", "time_ms"] {
        assert_eq!(
            after[0][dim]["spent"],
            before[0][dim]["spent"],
            "dim {dim} spent changed after prune: before={before} after={after}"
        );
        assert_eq!(
            after[0][dim]["remaining"],
            before[0][dim]["remaining"],
            "dim {dim} remaining changed after prune: before={before} after={after}"
        );
    }

    // The next run's request ceiling must still be 9 (not 0).
    let own = pools::PoolCaps {
        cost_microusd: Some(500_000),
        tokens: Some(5000),
        requests: Some(10),
        time_ms: Some(30_000),
    };
    let (next_caps, _) =
        c.draw_pools_caps("s-after-prune", "reserve10-use1", "", "", own, crate::util::PoolKind::Production);
    assert_eq!(next_caps.requests, Some(9));
}

#[test]
fn crash_recovery_finalizes_pool_draw_with_epitaph_hash() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (_temp, p) = paths();
    std::fs::create_dir_all(&p.config).unwrap();
    std::fs::write(
        p.config.join("config.yaml"),
        "pools:\n  ops:\n    requests: 4\n    every: 1h\n    warn_at: [50, 80]\n",
    )
    .unwrap();
    let now = crate::util::now_ms();
    {
        let c = Core::open(p.clone()).unwrap();
        let db = c.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, started, requests, tokens)
             VALUES ('s-crashed', 'pooled', 1, 'h1', 'running', ?1, 3, 100)",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO pool_draws (summon, pool, reserved, at, reserved_requests)
             VALUES ('s-crashed', 'ops', 1000, ?1, 4)",
            params![now],
        )
        .unwrap();
    }

    // Reopen triggers startup crash recovery for `s-crashed`.
    let recovered = Core::open(p).unwrap();
    let ep_hash: String = recovered
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM epitaphs WHERE run='s-crashed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!ep_hash.is_empty());

    let audit_entries = recovered.audit_list(json!({"limit": 50})).unwrap();
    let finished = audit_entries
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "summon.finished" && e["target"] == "s-crashed")
        .expect("summon.finished audit entry for interrupted run");
    assert_eq!(finished["detail"]["epitaph_hash"], ep_hash);

    let draws = recovered.pool_draws(json!({"pool": "ops"})).unwrap();
    let draw = draws
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["summon"] == "s-crashed")
        .expect("pool draw for interrupted run");
    assert_eq!(draw["epitaph_hash"], ep_hash, "crash recovery must link pool draw to epitaph: {draw}");

    // Crash recovery also evaluates pool watermarks (3/4 requests = 75% crosses 50%).
    let status = recovered.dispatch("pool_list", json!({})).unwrap();
    let watermarks = status[0]["watermarks"].as_array().unwrap();
    assert!(
        watermarks.iter().any(|w| w["dimension"] == "requests" && w["threshold_pct"] == 50),
        "crash recovery must record crossed pool watermark: {status}"
    );
    let events = recovered.dispatch("events", json!({"summon": "s-crashed"})).unwrap();
    assert!(
        events.as_array().unwrap().iter().any(|e| e["kind"] == "pool.watermark"),
        "crash recovery must append pool.watermark event before sealing epitaph: {events}"
    );
    assert!(
        audit_entries
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "pool.watermark" && e["target"] == "ops"),
        "crash recovery must audit pool.watermark: {audit_entries}"
    );
}
