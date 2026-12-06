use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempHome(PathBuf);

impl TempHome {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "summonr-panel-draw-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn cmd(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &self.0)
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }

    fn ok_json(&self, args: &[&str]) -> Value {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "summonr {args:?} failed (code {:?}):\nstdout: {}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &self.0)
            .args(["core", "stop", "--json"])
            .output();
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const PANEL_RITUAL: &str = r#"ritual: judge-panel
description: Draw a random panel of 5 judges from distinct families, vote blind in parallel, and tally in pure code.
inputs:
  claim: {type: string}
  count: {type: integer, default: 5}
  pool:
    type: list
    schema:
      type: array
      items:
        type: object
        required: [model, family]
        properties:
          model: {type: string}
          family: {type: string}
mana: {requests: 5, tool_calls: 20, time: 1m}
steps:
  - id: draw
    operation: lot.draw
    arguments:
      from: "${inputs.pool}"
      count: "${inputs.count}"
      distinct_by: item.family
  - id: votes
    each: j in steps.draw.output.drawn
    parallel: 5
    steps:
      - id: vote
        model:
          one_of: [mock/qwen-a, mock/qwen-b, mock/gemma, mock/llama, mock/mistral, mock/phi]
          choose: "${j.model}"
          prompt: "Evaluate claim: ${inputs.claim}"
          schema:
            type: object
            required: [verdict]
            additionalProperties: false
            properties:
              verdict: {type: string, enum: [pass, fail, abstain]}
  - id: passes
    operation: data.filter
    arguments:
      values: "${steps.votes.output}"
      predicate: item.outputs.vote.verdict == "pass"
  - id: pass_count
    operation: data.count
    arguments: {value: "${steps.passes.output}"}
  - id: decision
    operation: data.select
    arguments:
      condition: true
      then: "${steps.pass_count.output}"
      else: 0
output_schema:
  type: object
  required: [drawn, seed, sources, pass_count]
  additionalProperties: false
  properties:
    drawn: {type: array}
    seed: {type: string}
    sources: {type: array, items: {type: string}}
    pass_count: {type: integer}
return:
  drawn: "${steps.draw.output.drawn}"
  seed: "${steps.draw.output.seed}"
  sources: "${steps.draw.output.sources}"
  pass_count: "${steps.decision.output}"
"#;

const POOL_JSON: &str = r#"[{"model":"mock/qwen-a","family":"qwen"},{"model":"mock/qwen-b","family":"qwen"},{"model":"mock/gemma","family":"gemma"},{"model":"mock/llama","family":"llama"},{"model":"mock/mistral","family":"mistral"},{"model":"mock/phi","family":"phi"}]"#;

#[test]
fn bare_template_model_name_is_refused_at_compile_time() {
    let home = TempHome::new();
    let bad = home.0.join("bad-template.yaml");
    std::fs::write(
        &bad,
        r#"ritual: bad-panel
mana: {requests: 2}
steps:
  - id: votes
    each: 'j in ["mock/keyword", "mock/zzz"]'
    steps:
      - id: v
        model: {name: "${j}", prompt: "hi"}
return: {out: "${steps.votes.output}"}
"#,
    )
    .unwrap();
    let out = home.cmd(&["compile", bad.to_str().unwrap(), "--json"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    let msg = body["error"]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("cannot be a template") && msg.contains("one_of"),
        "{body}"
    );
}

#[test]
fn panel_draw_compile_preview_live_runs_cassette_replay_and_mana() {
    let home = TempHome::new();
    let ritual_path = home.0.join("judge-panel.yaml");
    std::fs::write(&ritual_path, PANEL_RITUAL).unwrap();

    // 1. Compile lists lot.draw as "random draw, recorded" and all candidate models.
    let compiled = home.ok_json(&["compile", ritual_path.to_str().unwrap(), "--json"]);
    assert_eq!(compiled["data"]["valid"], true, "{compiled}");
    let effects = compiled["data"]["effects"].as_array().unwrap();
    let draw_eff = effects
        .iter()
        .find(|e| e["what"] == "lot.draw")
        .expect("lot.draw in effects");
    assert_eq!(draw_eff["effect"], "read");
    assert_eq!(draw_eff["determinism"], "random draw, recorded");

    // 2. Preview lists all candidate models and requires no grants for lot.draw.
    home.ok_json(&["inscribe", ritual_path.to_str().unwrap(), "--json"]);
    let preview = home.ok_json(&[
        "rehearse",
        "judge-panel",
        "--arg",
        "claim=tests pass",
        "--arg",
        &format!("pool={POOL_JSON}"),
        "--json",
    ]);
    let preview_str = preview.to_string();
    for m in [
        "mock/qwen-a",
        "mock/qwen-b",
        "mock/gemma",
        "mock/llama",
        "mock/mistral",
        "mock/phi",
    ] {
        assert!(preview_str.contains(m), "preview missing {m}: {preview_str}");
    }

    // 3. Record a live run to a cassette (no grants needed!).
    let cassette = home.0.join("panel.cassette.json");
    let rec = home.ok_json(&[
        "run",
        "judge-panel",
        "--record",
        cassette.to_str().unwrap(),
        "--arg",
        "claim=tests pass",
        "--arg",
        &format!("pool={POOL_JSON}"),
        "--wait",
        "--json",
    ]);
    let run1_id = rec["data"]["id"]
        .as_str()
        .or_else(|| rec["data"]["run_id"].as_str())
        .unwrap_or_else(|| panic!("no run id in {rec}"))
        .to_string();
    let res1 = &rec["data"]["result"];
    let drawn1 = res1["drawn"].as_array().unwrap();
    assert_eq!(drawn1.len(), 5, "{res1}");
    let families: HashSet<&str> = drawn1
        .iter()
        .map(|j| j["family"].as_str().unwrap())
        .collect();
    assert_eq!(families.len(), 5, "distinct_by family violated: {drawn1:?}");
    assert_eq!(res1["seed"].as_str().unwrap().len(), 64);
    assert_eq!(
        res1["sources"],
        json!(["os_csprng", "run_id", "step_inputs"])
    );
    assert_eq!(res1["pass_count"], 5);

    // Verify full draw result is recorded in the run's evidence.
    let record_view = home.ok_json(&["record", &run1_id, "--json"]);
    let record_str = record_view.to_string();
    assert!(
        record_str.contains(res1["seed"].as_str().unwrap()),
        "seed should appear in run evidence: {record_str}"
    );

    // 4. A second live run with the exact same inputs gets a different seed.
    let run2 = home.ok_json(&[
        "run",
        "judge-panel",
        "--arg",
        "claim=tests pass",
        "--arg",
        &format!("pool={POOL_JSON}"),
        "--wait",
        "--json",
    ]);
    let res2 = &run2["data"]["result"];
    assert_ne!(
        res1["seed"], res2["seed"],
        "two live draws must have distinct seeds"
    );

    // 5. Strict replay reproduces the exact recorded draw and seed.
    let replayed = home.ok_json(&[
        "run",
        "judge-panel",
        "--replay",
        cassette.to_str().unwrap(),
        "--strict",
        "--arg",
        "claim=tests pass",
        "--arg",
        &format!("pool={POOL_JSON}"),
        "--wait",
        "--json",
    ]);
    let res_rep = &replayed["data"]["result"];
    assert_eq!(res_rep["seed"], res1["seed"]);
    assert_eq!(res_rep["drawn"], res1["drawn"]);
    assert_eq!(res_rep["sources"], res1["sources"]);
    assert_eq!(res_rep["pass_count"], res1["pass_count"]);

    // 6. Impossible distinct_by constraint (6 from 5 families) fails clearly.
    let impossible = home.cmd(&[
        "run",
        "judge-panel",
        "--arg",
        "claim=tests pass",
        "--arg",
        "count=6",
        "--arg",
        &format!("pool={POOL_JSON}"),
        "--wait",
        "--json",
    ]);
    assert!(!impossible.status.success(), "{impossible:?}");
    let imp_body: Value = serde_json::from_slice(&impossible.stdout).unwrap();
    assert!(
        imp_body.to_string().contains("distinct group"),
        "{imp_body}"
    );

    // 7. `data.*` purity is unchanged and `lot.draw` is labelled honestly in satchel.
    let satchel = home.ok_json(&["satchel", "--json"]);
    let tools = satchel["data"].as_array().unwrap();
    for t in tools {
        if t["reagent"] == "data" {
            assert_eq!(t["effect"], "pure", "{t}");
            assert_eq!(t["determinism"], "deterministic", "{t}");
        }
        if t["reagent"] == "lot" && t["name"] == "draw" {
            assert_eq!(t["effect"], "read", "{t}");
            assert_eq!(t["determinism"], "random draw, recorded", "{t}");
        }
    }
}
