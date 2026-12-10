mod common;

use common::CliHome;

#[test]
fn cli_revision_proposal_plain_and_themed_spellings_and_confirm_gate() {
    let home = CliHome::new("summonr-transmute-cli");

    let v1_path = home.join("tagger-v1.yaml");
    std::fs::write(
        &v1_path,
        r#"
ritual: tagger
model: mock/keyword
inputs:
  text: string
mana: {requests: 2, tokens: 500}
steps:
  - id: ask
    model:
      prompt: "${inputs.text}"
      schema:
        type: object
        properties: {category: {type: string}}
        required: [category]
return:
  category: "${steps.ask.output.category}"
"#,
    )
    .unwrap();

    // Inscribe v1 and run it once to populate historical telemetry & replay corpus.
    let ins = home.ok_json(&["inscribe", v1_path.to_str().unwrap()]);
    assert_eq!(ins["data"]["version"], 1);
    let run1 = home.ok_json(&[
        "run",
        "tagger",
        "--arg",
        "text=invoice #42",
        "--wait",
    ]);
    assert_eq!(run1["data"]["outcome"], "returned");
    let expected_cat = run1["data"]["result"]["category"].as_str().unwrap().to_string();

    // Write pure deterministic v2 crystallization.
    let v2_path = home.join("tagger-v2.yaml");
    std::fs::write(
        &v2_path,
        format!(
            r#"
ritual: tagger
inputs:
  text: string
mana: {{requests: 0, tool_calls: 2}}
steps:
  - id: out
    operation: data.trim
    arguments: {{text: "{expected_cat}"}}
return:
  category: "${{steps.out.output}}"
"#
        ),
    )
    .unwrap();

    // Submit using plain spelling (`proposal submit FILE --revises 1 --json`).
    let sub = home.ok_json(&[
        "proposal",
        "submit",
        v2_path.to_str().unwrap(),
        "--revises",
        "1",
    ]);
    let pid = sub["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(sub["data"]["kind"], "crystallization");
    assert_eq!(sub["data"]["revises"]["version"], 1);
    assert_eq!(sub["data"]["proof_summary"]["offline_executed"], true);
    assert_eq!(sub["data"]["proof_summary"]["historical_runs_checked"], 1);
    assert_eq!(sub["data"]["proof_summary"]["exact_output_matches"], 1);

    // Show human-readable transmutation review using themed spelling (`offering show ID`).
    let show_out = home.cmd().args(["offering", "show", &pid]).output().unwrap();
    assert!(show_out.status.success());
    let stdout = String::from_utf8_lossy(&show_out.stdout);
    assert!(stdout.contains("TRANSMUTATION REVIEW"), "{stdout}");
    assert!(stdout.contains("crystallization"), "{stdout}");
    assert!(stdout.contains("v1 -> v2"), "{stdout}");
    assert!(stdout.contains("model_dependent -> pure_deterministic"), "{stdout}");

    // Accept using themed spelling (`offering accept ID returning json`).
    let acc_out = home
        .cmd()
        .args(["offering", "accept", &pid, "returning", "json"])
        .output()
        .unwrap();
    assert!(
        acc_out.status.success(),
        "offering accept failed: {}",
        String::from_utf8_lossy(&acc_out.stdout)
    );
    let acc: serde_json::Value = serde_json::from_slice(&acc_out.stdout).unwrap();
    assert_eq!(acc["data"]["version"], 2);
    assert_eq!(acc["data"]["status"], "accepted");

    // Run v2 and confirm 0 model requests.
    let run2 = home.ok_json(&["run", "tagger", "--arg", "text=invoice #42", "--wait"]);
    assert_eq!(run2["data"]["version"], 2);
    assert_eq!(run2["data"]["requests"], 0);
    assert_eq!(run2["data"]["result"]["category"], expected_cat);

    // Now propose a risk-widening revision (adding user_only removal) on a guarded ritual.
    let guard_v1 = home.join("guard-v1.yaml");
    std::fs::write(
        &guard_v1,
        r#"
ritual: guarded
inputs:
  flag: {type: boolean, default: true, user_only: true}
mana: {requests: 0}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "ok"}
"#,
    )
    .unwrap();
    home.ok_json(&["inscribe", guard_v1.to_str().unwrap()]);

    let guard_v2 = home.join("guard-v2.yaml");
    std::fs::write(
        &guard_v2,
        r#"
ritual: guarded
inputs:
  flag: {type: boolean, default: true}
mana: {requests: 0}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "ok"}
"#,
    )
    .unwrap();

    // Submit using themed spelling (`offering submit FILE revising latest`).
    let gsub = home.ok_json(&[
        "offering",
        "submit",
        guard_v2.to_str().unwrap(),
        "revising",
        "latest",
    ]);
    let gpid = gsub["data"]["id"].as_str().unwrap().to_string();

    // Unconfirmed accept fails with exit 5 (`state_conflict`).
    let (code, err) = home.run_json(&["proposal", "accept", &gpid]);
    assert_eq!(code, 5, "expected exit 5, got {code}: {err}");
    assert_eq!(err["error"]["code"], "state_conflict");

    // Confirmed accept succeeds in themed spelling (`offering accept ID confirmed`).
    let gacc = home.ok_json(&["offering", "accept", &gpid, "confirmed"]);
    assert_eq!(gacc["data"]["version"], 2);
    assert_eq!(gacc["data"]["status"], "accepted");
}

#[test]
fn cli_transmutation_candidates_and_auto_tighten() {
    let home = CliHome::new("summonr-transmute-phase2");
    let loose = home.join("loose.yaml");
    std::fs::write(
        &loose,
        r#"
ritual: loose-rite
model: mock/keyword
inputs: {text: string}
mana: {requests: 20, tokens: 10000}
steps:
  - id: ask
    model:
      prompt: "${inputs.text}"
      schema:
        type: object
        properties: {category: {type: string}}
        required: [category]
return:
  category: "${steps.ask.output.category}"
"#,
    )
    .unwrap();
    home.ok_json(&["inscribe", loose.to_str().unwrap()]);
    for text in ["invoice #1", "invoice #1", "receipt #2"] {
        let r = home.ok_json(&["run", "loose-rite", "--arg", &format!("text={text}"), "--wait"]);
        assert_eq!(r["data"]["outcome"], "returned");
    }

    // Both plain and themed spellings report candidates.
    let cand = home.ok_json(&["proposal", "candidates"]);
    let list = cand["data"]["candidates"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["ritual"], "loose-rite");

    let themed_out = home
        .cmd()
        .args(["offering", "candidates", "loose-rite"])
        .output()
        .unwrap();
    assert!(themed_out.status.success());
    let stdout = String::from_utf8_lossy(&themed_out.stdout);
    assert!(stdout.contains("TRANSMUTATION CANDIDATE"), "{stdout}");
    assert!(stdout.contains("loose-rite"), "{stdout}");

    // Auto-draft a mana_tightening proposal via `proposal tighten` and accept it.
    let drafted = home.ok_json(&["proposal", "tighten", "loose-rite"]);
    let pid = drafted["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(drafted["data"]["kind"], "mana_tightening");
    assert_eq!(
        drafted["data"]["proof_summary"]["would_exhaust_historical_runs"],
        false
    );

    let acc = home.ok_json(&["proposal", "accept", &pid]);
    assert_eq!(acc["data"]["version"], 2);
}

#[test]
fn cli_cantrip_learn_cast_and_forget_both_spellings() {
    let home = CliHome::new("summonr-cantrip-cli");
    let pure = home.join("norm.yaml");
    std::fs::write(
        &pure,
        r#"
ritual: norm-tag
description: Trim whitespace
inputs: {text: string}
mana: {requests: 0, tool_calls: 4}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.text}"}
return:
  out: "${steps.t.output}"
"#,
    )
    .unwrap();

    // Learn using themed spelling (`cantrip learn`).
    let learned = home.ok_json(&["cantrip", "learn", pure.to_str().unwrap()]);
    assert_eq!(learned["data"]["name"], "norm-tag");

    // List using plain spelling (`helper list`).
    let listed = home.ok_json(&["helper", "list"]);
    assert_eq!(listed["data"].as_array().unwrap().len(), 1);
    assert_eq!(listed["data"][0]["name"], "norm-tag");

    // Cast using plain spelling (`helper cast`) — instant, sealed, zero grants!
    let cast = home.ok_json(&["helper", "cast", "norm-tag", "--arg", "text=  clean  "]);
    assert_eq!(cast["data"]["outcome"], "returned");
    assert_eq!(cast["data"]["result"]["out"], "clean");

    // Non-pure ritual with a model step is refused as a cantrip (exit 2).
    let impure = home.join("impure.yaml");
    std::fs::write(
        &impure,
        r#"
ritual: not-a-cantrip
model: mock/keyword
steps:
  - id: ask
    model: {prompt: "hi"}
"#,
    )
    .unwrap();
    let (code, err) = home.run_json(&["cantrip", "learn", impure.to_str().unwrap()]);
    assert_eq!(code, 2, "expected exit 2, got {code}: {err}");

    // Forget using plain spelling (`helper forget`).
    let forgot = home.ok_json(&["helper", "forget", "norm-tag"]);
    assert_eq!(forgot["data"]["forgotten"], true);
}
