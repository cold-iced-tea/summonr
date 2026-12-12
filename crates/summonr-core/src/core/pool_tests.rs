//! Spending pools: a standing cost budget across runs, declared by the owner.
use super::test_home::Home;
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

fn core_with(pools: &str) -> (Home, std::path::PathBuf) {
    core_priced(10000.0, pools)
}

/// `rate` is USD per million tokens for `mock/keyword`, input and output alike.
fn core_priced(rate: f64, pools: &str) -> (Home, std::path::PathBuf) {
    let priced = format!(
        "pricing:\n  \"mock/keyword\":\n    input_per_mtok_usd: {rate:?}\n    output_per_mtok_usd: {rate:?}\n"
    );
    let h = Home::new(&format!("{priced}{pools}"));
    let f = h.root.join("ask.yaml");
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
    (h, f)
}

fn run(h: &Home, f: &std::path::Path) -> Value {
    h.run(json!({"target": f.to_str().unwrap()}))
}

#[test]
fn a_pool_lowers_a_runs_cost_ceiling_below_its_own() {
    // One request costs well over 100 µ$; the pool holds 50 µ$.
    let (h, f) = core_with("pools:\n  tight:\n    cost: \"$0.00005\"\n    every: 30d\n    rituals: [pooled]\n");
    let ended = run(&h, &f);
    assert_eq!(ended["outcome"], "exhausted", "{ended}");
    let events = h.call("events", json!({"summon": ended["id"]})).unwrap();
    let start = events.as_array().unwrap().iter().find(|e| e["kind"] == "summon.start").unwrap();
    assert_eq!(start["data"]["pools"][0]["pool"], "tight", "{start}");
    assert_eq!(start["data"]["pools"][0]["reserved_microusd"], 50, "{start}");
}

#[test]
fn spending_across_runs_exhausts_the_pool() {
    // At $10 per million tokens a run costs a few hundred µ$; the pool holds 1000.
    let (h, f) = core_priced(10.0, "pools:\n  month:\n    cost: \"$0.001\"\n    every: 30d\n");
    let mut returned = 0;
    let mut refused = None;
    for _ in 0..40 {
        let ended = run(&h, &f);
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
    let pools = h.call("pool_list", json!({})).unwrap();
    assert_eq!(pools[0]["name"], "month");
    assert_eq!(pools[0]["budget_microusd"], 1000);
    assert_eq!(pools[0]["reserved_microusd"], 0, "nothing running: {pools}");
    assert_eq!(pools[0]["remaining_microusd"], 0, "{pools}");
}

#[test]
fn runs_outside_a_pools_selectors_do_not_draw() {
    let (h, f) = core_with("pools:\n  other:\n    cost: \"$0\"\n    every: 1h\n    rituals: [something-else]\n    familiars: [nobody]\n");
    let ended = run(&h, &f);
    assert_eq!(ended["outcome"], "returned", "{ended}");
    let pools = h.call("pool_list", json!({})).unwrap();
    assert_eq!(pools[0]["spent_microusd"], 0);
}

#[test]
fn running_runs_reserve_so_parallel_runs_cannot_overspend() {
    let (h, _f) = core_with("pools:\n  shared:\n    cost: \"$0.001\"\n    every: 1h\n");
    // Two runs start before either finishes; the second sees the first's reservation.
    let (first, _) = h.core.draw_pools("s-a", "r", "", Some(600));
    let (second, _) = h.core.draw_pools("s-b", "r", "", Some(600));
    assert_eq!((first, second), (Some(600), Some(400)));
    let (third, draws) = h.core.draw_pools("s-c", "r", "", None);
    assert_eq!(third, Some(0), "nothing left: {draws:?}");
}

#[test]
fn familiar_selector_matches_the_caller() {
    let (h, _f) = core_with("pools:\n  seere:\n    cost: \"$1\"\n    every: 1d\n    familiars: [seere]\n");
    assert_eq!(h.core.draw_pools("s-1", "r", "familiar:seere", None).0, Some(1_000_000));
    assert_eq!(h.core.draw_pools("s-2", "r", "familiar:lilith", None).0, None);
    assert_eq!(h.core.draw_pools("s-3", "r", "", Some(5)).0, None);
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
        let err = crate::util::load_config(&p).unwrap_err();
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
    let (h, f) = core_priced(
        10.0,
        "pools:\n  prod:\n    cost: \"$1\"\n    every: 30d\n    rituals: [pooled]\n  rd:\n    cost: \"$1\"\n    every: 7d\n    kind: exploration\n    rituals: [exp-only]\n",
    );
    // Inscribe both `pooled` (matches prod) and `exp-only` (matches exploration only).
    h.inscribe(&f, false);
    let exp_path = h.root.join("exp-only.yaml");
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
    h.inscribe(&exp_path, false);

    // Ordinary run of `exp-only` does NOT draw from the exploration pool.
    let ordinary = run(&h, &exp_path);
    assert_eq!(ordinary["outcome"], "returned", "{ordinary}");
    let pools = h.call("pool_list", json!({})).unwrap();
    let rd = pools.as_array().unwrap().iter().find(|p| p["name"] == "rd").unwrap();
    assert_eq!(rd["kind"], "exploration");
    assert_eq!(rd["spent_microusd"], 0);

    // `experiment_sweep` refuses `pooled` because it matches production pool `prod`.
    let err = h
        .call(
            "experiment_sweep",
            json!({"ritual": "pooled", "models": ["mock/keyword"]}),
        )
        .unwrap_err();
    assert!(err.message.contains("production pool"), "{}", err.message);

    // `experiment_sweep` of `exp-only` draws from exploration pool `rd`.
    let sweep = h
        .call(
            "experiment_sweep",
            json!({"ritual": "exp-only", "models": ["mock/keyword"]}),
        )
        .unwrap();
    assert_eq!(sweep["trial_count"], 1);
    let pools = h.call("pool_list", json!({})).unwrap();
    let rd = pools.as_array().unwrap().iter().find(|p| p["name"] == "rd").unwrap();
    assert!(rd["spent_microusd"].as_u64().unwrap() > 0, "{rd}");
}

#[test]
fn expired_and_killed_pools_stop_new_draws() {
    let (h, f) = core_with(
        "pools:\n  old:\n    cost: \"$10\"\n    every: 30d\n    expires: \"2020-01-01\"\n    rituals: [pooled]\n",
    );
    let err = h
        .call("invoke", json!({"target": f.to_str().unwrap()}))
        .unwrap_err();
    assert_eq!(err.exit, 10);
    assert!(err.message.contains("expired"), "{}", err.message);
    let draws = h.call("pool_draws", json!({"pool": "old"})).unwrap();
    assert_eq!(draws.as_array().unwrap().len(), 0);

    // Now test `pool_kill` on an active pool.
    let (h2, f2) = core_with("pools:\n  live:\n    cost: \"$10\"\n    every: 30d\n");
    let killed = h2.call("pool_kill", json!({"pool": "live"})).unwrap();
    assert_eq!(killed["killed"], true);
    let list = h2.call("pool_list", json!({})).unwrap();
    assert_eq!(list[0]["killed"], true);
    assert_eq!(list[0]["remaining_microusd"], 0);
    let err = h2
        .call("invoke", json!({"target": f2.to_str().unwrap()}))
        .unwrap_err();
    assert!(err.message.contains("killed"), "{}", err.message);
}

#[test]
fn pool_draws_record_cadastral_metadata_and_epitaph_hash() {
    let (h, f) = core_priced(
        10.0,
        "pools:\n  ops:\n    cost: \"$5\"\n    every: 30d\n    owner: team-ops\n    cost_center: cc-42\n",
    );
    let ended = run(&h, &f);
    assert_eq!(ended["outcome"], "returned", "{ended}");
    let draws = h
        .call("pool_draws", json!({"cost_center": "cc-42"}))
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
    let (h, _f) = core_priced(
        10.0,
        "shadow_costs:\n  petition_review_usd: 0.50\n  retry_usd: 0.05\n  validation_failure_usd: 0.25\npools:\n  ops:\n    cost: \"$1.00\"\n    every: 30d\n",
    );
    let held_path = h.root.join("held.yaml");
    let out_dir = h.root.join("out");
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
    h.inscribe(&held_path, false);
    h.call(
        "grant",
        json!({"ritual": "held-pooled", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root_str}}),
    )
    .unwrap();
    let ended = h.run(json!({"target": "held-pooled"}));
    assert_eq!(ended["outcome"], "held", "{ended}");
    // 1 held petition => $0.50 = 500_000 microusd shadow cost.
    assert_eq!(ended["shadow_cost_microusd"], 500_000, "{ended}");
    let real_cost = ended["cost_microusd"].as_u64().unwrap();
    assert!(real_cost > 0 && real_cost < 500_000);

    let pools = h.call("pool_list", json!({})).unwrap();
    let p = &pools[0];
    assert_eq!(p["spent_microusd"], real_cost);
    assert_eq!(p["shadow_cost_microusd"], 500_000);
    // Remaining is strictly real money (1_000_000 - real_cost), never reduced by shadow cost.
    assert_eq!(p["remaining_microusd"], 1_000_000 - real_cost);
}

#[test]
fn epitaph_seals_realized_usage_and_catches_cost_tampering() {
    let (h, f) = core_priced(10.0, "");
    let ended = run(&h, &f);
    assert_eq!(ended["outcome"], "returned", "{ended}");
    let summon_id = ended["id"].as_str().unwrap();
    assert!(ended["cost_microusd"].as_u64().unwrap() > 0);

    let ok = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(ok["ok"], true, "{ok}");

    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE summons SET cost_microusd = 0 WHERE id = ?1",
            params![summon_id],
        )
        .unwrap();
    let tampered = h.call("chain_verify", json!({})).unwrap();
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
    let (h, f) = core_priced(
        10_000.0,
        "shadow_costs:\n  validation_failure_usd: 0.25\n",
    );
    h.inscribe(&f, false);
    // Each trial costs > $0.05 at $10,000/Mtok; max_cost of $0.01 stops after the first trial.
    let sweep = h
        .call(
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
    let judged = h
        .call("experiment_judge", json!({"experiment": sweep["experiment"]}))
        .unwrap();
    assert_eq!(judged["trials"][0]["shadow_cost_microusd"], 250_000, "{judged}");
    assert!(
        judged["variants"][0]["mean_total_cost_microusd"].as_f64().unwrap() >= 250_000.0,
        "{judged}"
    );
}

#[test]
fn watermarks_fire_once_per_window_in_events_audit_log_and_pool_list() {
    let (h, f) = core_priced(
        10.0,
        "pools:\n  reqs:\n    requests: 4\n    every: 1h\n",
    );
    // Run 1: 1/4 = 25% -> no watermark yet.
    let r1 = run(&h, &f);
    assert_eq!(r1["outcome"], "returned", "{r1}");
    let ev1 = h.call("events", json!({"summon": r1["id"]})).unwrap();
    assert!(!ev1.as_array().unwrap().iter().any(|e| e["kind"] == "pool.watermark"));

    // Run 2: 2/4 = 50% -> crosses 50% watermark once.
    let r2 = run(&h, &f);
    assert_eq!(r2["outcome"], "returned", "{r2}");
    let ev2 = h.call("events", json!({"summon": r2["id"]})).unwrap();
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
    let r3 = run(&h, &f);
    assert_eq!(r3["outcome"], "returned", "{r3}");
    let ev3 = h.call("events", json!({"summon": r3["id"]})).unwrap();
    assert!(!ev3.as_array().unwrap().iter().any(|e| e["kind"] == "pool.watermark"));

    // Run 4: 4/4 = 100% -> crosses 80% watermark.
    let r4 = run(&h, &f);
    assert_eq!(r4["outcome"], "returned", "{r4}");
    let ev4 = h.call("events", json!({"summon": r4["id"]})).unwrap();
    let wm4: Vec<_> = ev4
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "pool.watermark")
        .collect();
    assert_eq!(wm4.len(), 1, "{ev4}");
    assert_eq!(wm4[0]["data"]["threshold_pct"], 80);

    // Run 5: pool is dry -> still ends exhausted (watermarks never alter behaviour).
    let r5 = run(&h, &f);
    assert_eq!(r5["outcome"], "exhausted", "{r5}");

    // Audit log recorded exactly two pool.watermark warnings (50% and 80%).
    let audit = h
        .call("audit_list", json!({"action": "pool.watermark"}))
        .unwrap();
    let entries = audit.as_array().unwrap();
    assert_eq!(entries.len(), 2, "{audit}");

    // pool_list exposes both crossed watermarks.
    let pools = h.call("pool_list", json!({})).unwrap();
    let wms = pools[0]["watermarks"].as_array().unwrap();
    assert_eq!(wms.len(), 2, "{pools}");
    assert_eq!(wms[0]["threshold_pct"], 50);
    assert_eq!(wms[1]["threshold_pct"], 80);
    assert_eq!(pools[0]["requests"]["remaining"], 0);
}

#[test]
fn token_request_and_time_pools_enforce_and_reserve_in_parallel() {
    // 1. Parallel reservation for tokens and requests under one lock:
    let (h, _f) = core_with(
        "pools:\n  cap:\n    tokens: 1000\n    requests: 3\n    time: 60s\n    every: 1h\n",
    );
    let own = pools::PoolCaps {
        cost_microusd: None,
        tokens: Some(600),
        requests: Some(2),
        time_ms: Some(40_000),
    };
    let (first, _) =
        h.core.draw_pools_caps("s-1", "r", "", "", own, crate::util::PoolKind::Production);
    let (second, _) =
        h.core.draw_pools_caps("s-2", "r", "", "", own, crate::util::PoolKind::Production);
    let (third, _) =
        h.core.draw_pools_caps("s-3", "r", "", "", own, crate::util::PoolKind::Production);
    assert_eq!((first.tokens, second.tokens, third.tokens), (Some(600), Some(400), Some(0)));
    assert_eq!((first.requests, second.requests, third.requests), (Some(2), Some(1), Some(0)));
    assert_eq!((first.time_ms, second.time_ms, third.time_ms), (Some(40_000), Some(20_000), Some(0)));

    // 2. End-to-end request-only pool (no `cost:` declared):
    let (h2, f2) = core_with("pools:\n  req_only:\n    requests: 2\n    every: 1h\n");
    assert_eq!(run(&h2, &f2)["outcome"], "returned");
    assert_eq!(run(&h2, &f2)["outcome"], "returned");
    let third_run = run(&h2, &f2);
    assert_eq!(third_run["outcome"], "exhausted", "{third_run}");
    assert!(
        third_run["error"].as_str().unwrap_or("").contains("request limit"),
        "{third_run}"
    );

    // 3. End-to-end token-only pool:
    let (h3, f3) = core_with("pools:\n  tok_only:\n    tokens: 5\n    every: 1h\n");
    let tok_run = run(&h3, &f3);
    assert_eq!(tok_run["outcome"], "exhausted", "{tok_run}");
    assert!(
        tok_run["error"].as_str().unwrap_or("").contains("token"),
        "{tok_run}"
    );

    // 4. End-to-end time-only pool:
    let (h4, f4) = core_with("pools:\n  time_only:\n    time: 0ms\n    every: 1h\n");
    let time_run = run(&h4, &f4);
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
        let err = crate::util::load_config(&p).unwrap_err();
        assert!(err.contains("pools.p"), "{bad}: {err}");
    }
}

#[test]
fn long_running_open_reservation_survives_rolling_window() {
    let (h, _f) = core_with(
        "pools:\n  tight:\n    cost: \"$0.01\"\n    tokens: 1000\n    requests: 2\n    time: 60s\n    every: 1h\n",
    );
    let now = crate::util::now_ms();
    let old_at = now - 2 * 3_600_000; // outside the 1h rolling window

    // Insert an open (still-running) summon and an ended summon at the same old timestamp.
    {
        let db = h.core.db.lock().unwrap();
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
    let status = h.call("pool_list", json!({})).unwrap();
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
    let (capped, _) = h
        .core
        .draw_pools_caps("s-next", "pooled", "", "", own, crate::util::PoolKind::Production);
    assert_eq!(capped.requests, Some(0), "second run must not overspend open reservation");
    assert_eq!(capped.cost_microusd, Some(0));
    assert_eq!(capped.tokens, Some(0));
    assert_eq!(capped.time_ms, Some(0));

    // Once `s-open` ends at `now` (inside the 1h window), its reservation becomes its
    // realized spend counted by end time, even though it started outside the window.
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE summons SET status='ended', outcome='returned', ended=?1, requests=1, tokens=250, cost_microusd=3000 WHERE id='s-open'",
            params![now],
        )
        .unwrap();
    let after_end = h.call("pool_list", json!({})).unwrap();
    assert_eq!(after_end[0]["requests"]["reserved"], 0, "{after_end}");
    assert_eq!(after_end[0]["requests"]["spent"], 1, "{after_end}");
    assert_eq!(after_end[0]["requests"]["remaining"], 1, "{after_end}");
    assert_eq!(after_end[0]["spent_microusd"], 3000, "{after_end}");
    assert_eq!(after_end[0]["tokens"]["spent"], 250, "{after_end}");

    // Even if `s-open` is pruned while its epitaph records `ended = now`, its spend still counts.
    {
        let mut db = h.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        crate::core::epitaphs::write_epitaph(&tx, &h.core.key, "s-open").unwrap();
        tx.execute("DELETE FROM summons WHERE id='s-open'", []).unwrap();
        tx.commit().unwrap();
    }
    let after_prune = h.call("pool_list", json!({})).unwrap();
    assert_eq!(after_prune[0]["requests"]["spent"], 1, "{after_prune}");
    assert_eq!(after_prune[0]["requests"]["remaining"], 1, "{after_prune}");
    assert_eq!(after_prune[0]["spent_microusd"], 3000, "{after_prune}");

    // Only once an ended run's end time falls outside the window does it age out.
    let aged_body = json!({
        "v": 1, "run": "s-open", "started": old_at, "ended": old_at + 1000,
        "outcome": "returned", "usage": {"requests": 1, "tokens": 250, "cost_microusd": 3000}
    });
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE epitaphs SET body=?1 WHERE run='s-open'",
            params![aged_body.to_string()],
        )
        .unwrap();
    let after_age = h.call("pool_list", json!({})).unwrap();
    assert_eq!(after_age[0]["requests"]["spent"], 0, "{after_age}");
    assert_eq!(after_age[0]["requests"]["remaining"], 2, "{after_age}");
}

#[test]
fn pruning_settled_run_preserves_pool_remainder_and_next_ceiling() {
    let (h, _f) = core_priced(
        10.0,
        "pools:\n  cap:\n    cost: \"$1\"\n    tokens: 10000\n    requests: 10\n    time: 60s\n    every: 1h\n",
    );
    let ritual_file = h.root.join("reserve10-use1.yaml");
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

    let ended = run(&h, &ritual_file);
    assert_eq!(ended["outcome"], "returned", "{ended}");
    assert_eq!(ended["requests"], 1, "{ended}");

    let before = h.call("pool_list", json!({})).unwrap();
    assert_eq!(before[0]["requests"]["spent"], 1, "{before}");
    assert_eq!(before[0]["requests"]["remaining"], 9, "{before}");

    // Prune the ended summon row (`days: 0`), leaving its epitaph intact.
    let pruned = h.call("audit_prune", json!({"days": 0})).unwrap();
    assert_eq!(pruned["pruned"], 1, "{pruned}");
    let summon_count: i64 = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM summons", [], |r| r.get(0))
        .unwrap();
    assert_eq!(summon_count, 0);

    // Pool remainder across every dimension must be unchanged by pruning.
    let after = h.call("pool_list", json!({})).unwrap();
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
    let (next_caps, _) = h.core.draw_pools_caps(
        "s-after-prune",
        "reserve10-use1",
        "",
        "",
        own,
        crate::util::PoolKind::Production,
    );
    assert_eq!(next_caps.requests, Some(9));
}

#[test]
fn crash_recovery_finalizes_pool_draw_with_epitaph_hash() {
    let h = Home::new("pools:\n  ops:\n    requests: 4\n    every: 1h\n    warn_at: [50, 80]\n");
    let now = crate::util::now_ms();
    {
        let db = h.core.db.lock().unwrap();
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
    let h = h.restart();
    let ep_hash: String = h
        .core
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

    let audit_entries = h.call("audit_list", json!({"limit": 50})).unwrap();
    let finished = audit_entries
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "summon.finished" && e["target"] == "s-crashed")
        .expect("summon.finished audit entry for interrupted run");
    assert_eq!(finished["detail"]["epitaph_hash"], ep_hash);

    let draws = h.call("pool_draws", json!({"pool": "ops"})).unwrap();
    let draw = draws
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["summon"] == "s-crashed")
        .expect("pool draw for interrupted run");
    assert_eq!(draw["epitaph_hash"], ep_hash, "crash recovery must link pool draw to epitaph: {draw}");

    // Crash recovery also evaluates pool watermarks (3/4 requests = 75% crosses 50%).
    let status = h.call("pool_list", json!({})).unwrap();
    let watermarks = status[0]["watermarks"].as_array().unwrap();
    assert!(
        watermarks.iter().any(|w| w["dimension"] == "requests" && w["threshold_pct"] == 50),
        "crash recovery must record crossed pool watermark: {status}"
    );
    let events = h.call("events", json!({"summon": "s-crashed"})).unwrap();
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

#[test]
fn pool_values_must_fit_sqlite_integer() {
    let (_root, paths) = paths();
    std::fs::create_dir_all(&paths.config).unwrap();
    let mut accepted = Vec::new();
    for (field, value) in [
        ("tokens", "9223372036854775808"),
        ("requests", "18446744073709551615"),
        ("time", "9223372036854775808ms"),
        ("cost", "$9223372036854.775808"),
        ("every", "9223372036854775808ms"),
    ] {
        let other = if field == "every" { "tokens: 1" } else { "every: 1d" };
        let yaml = format!("pools:\n  p:\n    {other}\n    {field}: {value}\n");
        std::fs::write(paths.config.join("config.yaml"), yaml).unwrap();
        if crate::util::load_config(&paths).is_ok() {
            accepted.push(field);
        }
    }
    assert!(accepted.is_empty(), "out-of-range values admitted for {accepted:?}");
    std::fs::write(paths.config.join("config.yaml"),
        "pools:\n  p:\n    tokens: 9223372036854775807\n    every: 1d\n").unwrap();
    crate::util::load_config(&paths).unwrap();
}

#[test]
fn shadow_cost_cannot_wrap_to_negative_on_finalization() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE summons (id TEXT, shadow_cost_microusd INTEGER);
        CREATE TABLE pool_draws (summon TEXT, epitaph_hash TEXT, shadow_cost_microusd INTEGER);
        INSERT INTO summons VALUES ('s', NULL);
        INSERT INTO pool_draws VALUES ('s', NULL, NULL);").unwrap();
    let tx = db.transaction().unwrap();
    pools::finalize_draw_tx(&tx, "s", "hash", u64::MAX).unwrap();
    let costs: (i64,i64) = tx.query_row(
        "SELECT s.shadow_cost_microusd, d.shadow_cost_microusd FROM summons s JOIN pool_draws d ON s.id=d.summon", [],
        |row| Ok((row.get(0)?,row.get(1)?))).unwrap();
    assert_eq!(costs,(i64::MAX,i64::MAX));
}
