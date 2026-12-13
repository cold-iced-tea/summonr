//! Mana prices inference and contact with the world; pure code is free,
//! bounded only by time and the data limits.
use super::test_home::Home;
use super::*;

/// `(tool_calls, requests)` as the run record holds them.
fn spent(h: &Home, run: &Value) -> (Option<i64>, i64) {
    h.core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT tool_calls, requests FROM summons WHERE id=?1",
            rusqlite::params![run["id"].as_str().unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

fn error(run: &Value) -> &str {
    run["error"].as_str().unwrap_or_default()
}

#[test]
fn pure_steps_spend_nothing_anywhere() {
    let h = Home::new("");
    h.inscribe_def(super::test_home::pure_ritual("leaf"), false);
    // One tool call and one item would not cover any of this if pure work
    // spent: map, each (with if, fallback and a child ritual), finally.
    let def = json!({
            "ritual": "all-pure",
            "reagents": {"data": {"select": ["range", "map", "arithmetic", "parse_json", "compare"]}},
            "mana": {"requests": 0, "tool_calls": 1, "items": 1, "time": "30s"},
            "steps": [
                {"id": "nums", "operation": "data.range", "arguments": {"start": 0, "end": 5}},
                {"id": "doubled", "operation": "data.map", "arguments": {"values": "${steps.nums.output}",
                    "operation": "data.arithmetic", "arguments": {"left": "${item}", "right": 2, "operator": "multiply"}}},
                {"id": "loop", "each": "n in steps.nums.output", "steps": [
                    {"id": "big", "operation": "data.compare", "arguments": {"operator": "gt", "left": "${n}", "right": 2}},
                    {"id": "branch", "if": "steps.big.output", "then": [
                        {"id": "parsed", "operation": "data.parse_json", "arguments": {"text": "not json"},
                         "fallback": [{"id": "fb", "operation": "data.arithmetic", "arguments": {"left": 1, "right": 1, "operator": "add"}}]}
                    ]},
                    {"id": "kid", "ritual": "leaf"}
                ]}
            ],
            "finally": [{"id": "tidy", "operation": "data.arithmetic", "arguments": {"left": 2, "right": 2, "operator": "add"}}],
            "return": {"doubled": "${steps.doubled.output}"}
        });
    h.inscribe_def(def.clone(), false);
    let run = h.run(json!({"target": "all-pure"}));
    assert_eq!(run["outcome"], "returned", "{run}");
    assert_eq!(run["result"]["doubled"], json!([0, 2, 4, 6, 8]));
    assert_eq!(spent(&h, &run), (Some(0), 0), "{run}");

    // The effect listing says so before the run.
    let compiled = h.call("compile", json!({"definition": def})).unwrap();
    let each = compiled["effects"].as_array().unwrap().iter().find(|e| e["kind"] == "each").unwrap().clone();
    assert!(each["notes"][0].as_str().unwrap().starts_with("pure body: spends no items"), "{each}");
}

#[test]
fn non_pure_operations_still_spend_and_exhaustion_names_the_spenders() {
    let h = Home::new("");
    // lot.draw draws entropy: not pure, so it spends a tool call.
    let def = json!({
            "ritual": "draws",
            "reagents": {"data": {"select": ["arithmetic"]}},
            "mana": {"requests": 0, "tool_calls": 2, "time": "30s"},
            "steps": [
                {"id": "free", "operation": "data.arithmetic", "arguments": {"left": 1, "right": 1, "operator": "add"}},
                {"id": "first", "operation": "lot.draw", "arguments": {"from": [1, 2, 3], "count": 1}},
                {"id": "batch", "each": "x in [1, 2]", "steps": [
                    {"id": "pick", "operation": "lot.draw", "arguments": {"from": [1, 2, 3], "count": 1}}
                ]}
            ],
            "return": {"ok": true}
        });
    h.inscribe_def(def.clone(), false);
    let run = h.run(json!({"target": "draws"}));
    assert_eq!(run["outcome"], "exhausted", "{run}");
    assert_eq!(
        error(&run),
        "mana exhausted: tool call limit reached (2); most spent by batch/pick (1), first (1)",
        "{run}"
    );
    assert_eq!(spent(&h, &run).0, Some(2));

    // The loop body draws, so it is not pure: each iteration spends an item.
    let compiled = h.call("compile", json!({"definition": def})).unwrap();
    let each = compiled["effects"].as_array().unwrap().iter().find(|e| e["kind"] == "each").unwrap().clone();
    assert_eq!(each["notes"][0], "each iteration spends one item", "{each}");
}

#[test]
fn a_collection_cannot_hide_a_non_pure_inner_operation() {
    let h = Home::new("");
    for inner in ["lot.draw", "file.read_text"] {
        let def = json!({
            "ritual": "hide",
            "reagents": {"data": {"select": ["map"]}},
            "mana": {"requests": 0, "time": "30s"},
            "steps": [{"id": "m", "operation": "data.map", "arguments": {"values": [1, 2],
                "operation": inner, "arguments": {"from": [1], "count": 1}}}],
            "return": {"ok": true}
        });
        let err = h.call("compile", json!({"definition": def})).unwrap_err();
        assert!(err.message.contains("collections accept only data operations"), "{inner}: {}", err.message);
    }
}

#[test]
fn a_pure_loop_around_a_model_child_charges_the_parent() {
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "asker", "model": "mock/keyword",
            "mana": {"requests": 5, "time": "30s"},
            "steps": [{"id": "say", "model": {"prompt": "your receipt"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "asks",
            "mana": {"requests": 2, "items": 10, "time": "30s"},
            "steps": [{"id": "batch", "each": "x in [1, 2, 3]", "steps": [{"id": "ask", "ritual": "asker"}]}],
            "return": {"ok": true}
        }),
        false,
    );
    let run = h.run(json!({"target": "asks"}));
    assert_eq!(run["outcome"], "exhausted", "{run}");
    assert!(error(&run).contains("request limit of 2 reached; most spent by batch/ask>say (2)"), "{run}");
    assert_eq!(spent(&h, &run).1, 2);
    // The child's model step makes the body impure: the loop spent items.
    let items: i64 = h.core.db.lock().unwrap()
        .query_row("SELECT COUNT(*) FROM summons WHERE parent=?1", rusqlite::params![run["id"].as_str().unwrap()], |r| r.get(0))
        .unwrap();
    assert_eq!(items, 3, "three iterations started a child");

    // And a loop around a child that reaches the world spends tool calls.
    h.inscribe_def(
        json!({
            "ritual": "drawer",
            "mana": {"requests": 0, "time": "30s"},
            "steps": [{"id": "d", "operation": "lot.draw", "arguments": {"from": [1, 2], "count": 1}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "draws-in-children",
            "mana": {"requests": 0, "tool_calls": 2, "items": 2, "time": "30s"},
            "steps": [{"id": "batch", "each": "x in [1, 2, 3]", "steps": [{"id": "kid", "ritual": "drawer"}]}],
            "return": {"ok": true}
        }),
        false,
    );
    let run = h.run(json!({"target": "draws-in-children"}));
    assert_eq!(run["outcome"], "exhausted", "{run}");
    assert!(error(&run).contains("limit reached (2)"), "{run}");
}

fn nested_pure_loops(h: &Home, time: Option<&str>) {
    let mut mana = json!({"requests": 0, "tool_calls": 1, "items": 1});
    if let Some(time) = time {
        mana["time"] = json!(time);
    }
    h.inscribe_def(
        json!({
            "ritual": "nested",
            "reagents": {"data": {"select": ["range", "arithmetic"]}},
            "mana": mana,
            "steps": [
                {"id": "nums", "operation": "data.range", "arguments": {"start": 0, "end": 10000}},
                {"id": "outer", "each": "a in steps.nums.output", "steps": [
                    {"id": "inner", "each": "b in steps.nums.output", "steps": [
                        {"id": "sum", "operation": "data.arithmetic", "arguments": {"left": "${a}", "right": "${b}", "operator": "add"}}
                    ]}
                ]}
            ],
            "return": {"ok": true}
        }),
        false,
    );
}

#[test]
fn nested_pure_loops_are_stopped_by_the_data_limit() {
    let h = Home::new("");
    nested_pure_loops(&h, None);
    let started = std::time::Instant::now();
    let run = h.run(json!({"target": "nested"}));
    assert_eq!(run["outcome"], "invalid", "{run}");
    assert!(error(&run).contains("passed 1048576 bytes (limits.data_bytes); raise limits.data_bytes"), "{run}");
    assert!(started.elapsed() < std::time::Duration::from_secs(120));
    assert_eq!(spent(&h, &run), (Some(0), 0));
}

#[test]
fn a_time_ceiling_does_not_lift_the_data_limit_on_pure_loops() {
    // Time bounds how long a pure loop works, not how much it keeps.
    let h = Home::new("");
    nested_pure_loops(&h, Some("120s"));
    let run = h.run(json!({"target": "nested"}));
    assert_eq!(run["outcome"], "invalid", "{run}");
    assert!(error(&run).contains("passed 1048576 bytes (limits.data_bytes)"), "{run}");
}

#[test]
fn a_parallel_pure_loop_stops_before_it_has_produced_every_item() {
    // Each item keeps about 100 KiB; ten thousand of them would be a
    // gigabyte if every item were produced before the first was charged.
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "wide",
            "reagents": {"data": {"select": ["range", "value"]}},
            "inputs": {"text": {"type": "string"}},
            "mana": {"requests": 0, "time": "120s"},
            "steps": [
                {"id": "nums", "operation": "data.range", "arguments": {"start": 0, "end": 10000}},
                {"id": "copies", "each": "n in steps.nums.output", "parallel": 4, "steps": [
                    {"id": "copy", "operation": "data.value", "arguments": {"value": "${inputs.text}"}}
                ]}
            ],
            "return": {"ok": true}
        }),
        false,
    );
    let started = std::time::Instant::now();
    let run = h.run(json!({"target": "wide", "args": {"text": "x".repeat(100 * 1024)}}));
    assert_eq!(run["outcome"], "invalid", "{run}");
    assert!(error(&run).contains("passed 1048576 bytes (limits.data_bytes)"), "{run}");
    // A dozen items pass the limit; four workers may each finish one more.
    assert!(run["done"].as_u64().unwrap_or(0) < 100, "{run}");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
}

#[test]
fn a_parallel_pure_loop_under_the_limit_finishes_across_rounds() {
    // Each item makes 20 KiB and keeps none of it. The workers' rough
    // count passes the 64 KiB limit before every item is done, so the loop
    // pauses and is recorded more than once; the records themselves stay
    // within the limit, and every item runs exactly once, in order.
    let h = Home::new("limits:\n  data_bytes: 65536\n");
    h.inscribe_def(
        json!({
            "ritual": "rounds",
            "reagents": {"data": {"select": ["range", "value"]}},
            "inputs": {"text": {"type": "string"}},
            "mana": {"requests": 0, "time": "120s"},
            "steps": [
                {"id": "nums", "operation": "data.range", "arguments": {"start": 0, "end": 500}},
                {"id": "copies", "each": "n in steps.nums.output", "parallel": 4, "keep": [], "steps": [
                    {"id": "copy", "operation": "data.value", "arguments": {"value": "${inputs.text}"}}
                ]}
            ],
            "return": {"n": "${steps.copies.counts.returned}", "labels": "${steps.copies.output}"}
        }),
        false,
    );
    let run = h.run(json!({"target": "rounds", "args": {"text": "x".repeat(20 * 1024)}}));
    assert_eq!(run["outcome"], "returned", "{}", error(&run));
    assert_eq!(run["result"]["n"], 500, "{}", error(&run));
    let labels: Vec<String> = run["result"]["labels"].as_array().unwrap().iter().map(|i| i["item"].as_str().unwrap().to_string()).collect();
    let expected: Vec<String> = (0..500).map(|i| i.to_string()).collect();
    assert_eq!(labels, expected, "every item once, in order");
}

/// A failed item's error waits to be recorded as much as an output does,
/// and is recorded whole: a loop of large failures passes the limit after
/// a few items, not after all of them have run.
#[test]
fn a_parallel_pure_loop_of_large_failures_stops_early() {
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "loud",
            "reagents": {"data": {"select": ["range", "choose"]}},
            "inputs": {"text": {"type": "string"}},
            "mana": {"requests": 0, "time": "120s"},
            "steps": [
                {"id": "nums", "operation": "data.range", "arguments": {"start": 0, "end": 10000}},
                {"id": "fails", "each": "n in steps.nums.output", "parallel": 4, "on_failure": "continue", "steps": [
                    {"id": "no", "operation": "data.choose", "arguments": {"from": {}, "key": "${inputs.text}"}}
                ]}
            ],
            "return": {"ok": true}
        }),
        false,
    );
    let started = std::time::Instant::now();
    let run = h.run(json!({"target": "loud", "args": {"text": "x".repeat(200 * 1024)}}));
    assert_eq!(run["outcome"], "invalid", "{}", error(&run).chars().take(300).collect::<String>());
    assert!(error(&run).contains("(limits.data_bytes)"), "{}", error(&run).chars().take(300).collect::<String>());
    assert!(started.elapsed() < std::time::Duration::from_secs(15));
}

#[test]
fn a_priced_pure_operation_draws_nothing() {
    let h = Home::new("costs:\n  data.arithmetic: \"$1\"\n");
    h.inscribe_def(
        json!({
            "ritual": "priced-pure",
            "reagents": {"data": {"select": ["arithmetic"]}},
            "mana": {"requests": 0, "cost": "$0.10", "time": "30s"},
            "steps": [{"id": "n", "operation": "data.arithmetic", "arguments": {"left": 1, "right": 1, "operator": "add"}}],
            "return": {"n": "${steps.n.output}"}
        }),
        false,
    );
    let run = h.run(json!({"target": "priced-pure"}));
    assert_eq!(run["outcome"], "returned", "{run}");
    assert!(run["cost_microusd"].is_null() || run["cost_microusd"] == 0, "{run}");
}

#[test]
fn a_run_with_no_time_ends_at_the_owner_run_time_inside_a_slow_collection() {
    // A filter whose predicate scans a big list per value: quadratic work,
    // no loop records, no mana.time. limits.run_time still ends it.
    // About 1 MiB each: 10,000 strings sharing a long prefix, so every
    // comparison reads most of it, and no value is in the other list.
    // The filter alone takes well over 20s; building the lists, well under 5s.
    let h = Home::new("limits:\n  data_bytes: 4194304\n  run_time: 5s\n");
    let prefix = "p".repeat(90);
    let strings = |tag: &str| json!({"values": "${steps.nums.output}", "operation": "data.trim",
        "arguments": {"text": format!("{prefix}-{tag}-${{item}}")}});
    h.inscribe_def(
        json!({
            "ritual": "slow-filter",
            "reagents": {"data": {"select": ["range", "map", "trim", "filter"]}},
            "mana": {"requests": 0},
            "steps": [
                {"id": "nums", "operation": "data.range", "arguments": {"start": 0, "end": 10000}},
                {"id": "values", "operation": "data.map", "arguments": strings("a")},
                {"id": "big", "operation": "data.map", "arguments": strings("b")},
                {"id": "slow", "operation": "data.filter", "arguments": {"values": "${steps.values.output}",
                    "predicate": "item in params.big or item + \"-\" in params.big or item + \"+\" in params.big", "params": {"big": "${steps.big.output}"}}}
            ],
            "return": {"kept": "${steps.slow.output}"}
        }),
        false,
    );
    let started = std::time::Instant::now();
    let run = h.run(json!({"target": "slow-filter"}));
    let took = started.elapsed();
    assert_eq!(run["outcome"], "exhausted", "{run}");
    assert!(error(&run).contains("time limit reached (limits.run_time"), "{run}");
    assert!(error(&run).contains("in step slow"), "{run}");
    assert!(took < std::time::Duration::from_secs(15), "stopped {took:?} after starting");
}

#[test]
fn replay_nested_pure_loops_keeps_live_limits() {
    for (time, expected) in [(None, "invalid"), (Some("1s"), "exhausted")] {
        let h = Home::new("");
        nested_pure_loops(&h, time);
        let cassette = h.path("pure.json");
        std::fs::write(&cassette, r#"{"cassette_version":2,"entries":[]}"#).unwrap();
        let run = h.run(json!({"target":"nested","replay":cassette}));
        assert_eq!(run["outcome"], expected, "{run}");
        assert_eq!(spent(&h, &run), (Some(0), 0));
        assert!(error(&run).contains(if time.is_some() {
            "time limit"
        } else {
            "limits.data_bytes"
        }));
    }
}
