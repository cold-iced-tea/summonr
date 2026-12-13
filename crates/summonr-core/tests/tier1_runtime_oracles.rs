//! Tier 1 External Deterministic Seeded Runtime Oracles for `summonr-core`.
//!
//! Drives the real `Core` over its external Unix-socket JSON-RPC boundary
//! (`Core::open` + `Core::serve` + `rpc::connect_core`) with zero private
//! internals and zero external RNG crates (SplitMix64 with fixed explicit seeds).
//!
//! Covers Threat 6 (Honest-voter blindness ahead of `hold: true`):
//!   1. Authority & grant monotonicity across randomized grant/revoke/child-ritual sequences.
//!   2. `hold: true` non-bypassability across direct & child rituals, denials, revocations,
//!      and authorized releases (plus negative control).
//!   3. Differential live execution vs. cassette/event replay parity across randomized
//!      multi-step rituals (plus cassette mutation sanity check).

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use summonr_core::core::Core;
use summonr_core::rpc::{self, Client, RpcErr};
use summonr_proto::config::Paths;

const SEED_GRANT_MONOTONICITY: u64 = 0x5012_0001_CAFE_BABE;
const SEED_HOLD_NON_BYPASS: u64 = 0x5012_0002_DEAD_BEEF;
const SEED_REPLAY_PARITY: u64 = 0x5012_0003_1337_C0DE;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Deterministic SplitMix64 PRNG (zero external dependencies).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    fn gen_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.gen_range(items.len())]
    }
}

/// Isolated test harness running a real `Core` on a private Unix socket.
struct LiveCore {
    root: PathBuf,
    paths: Paths,
    server: Option<thread::JoinHandle<Result<(), String>>>,
}

impl LiveCore {
    fn start(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "summonr-t1-oracle-{tag}-{}-{seq}",
            std::process::id()
        ));
        let paths = Paths {
            runtime: root.join("run"),
            state: root.join("state"),
            config: root.join("config"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(paths.config.join("config.yaml"), "").unwrap();

        let core: Arc<Core> = Core::open(paths.clone()).unwrap();
        let handle = thread::spawn(move || core.serve());

        // Wait until the Unix socket accepts connections.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(mut client) = rpc::connect_core(&paths) {
                if client.call("ping", json!({})).is_ok() {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for core socket");
            thread::sleep(Duration::from_millis(10));
        }

        Self {
            root,
            paths,
            server: Some(handle),
        }
    }

    fn client(&self) -> Client {
        rpc::connect_core(&self.paths).expect("connect to live test core")
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, RpcErr> {
        self.client().call(method, params)
    }

    fn inscribe_yaml(&self, filename: &str, yaml: &str) -> Value {
        let path = self.root.join(filename);
        std::fs::write(&path, yaml).unwrap();
        self.call(
            "inscribe",
            json!({"path": path.to_string_lossy(), "replace": true}),
        )
        .unwrap_or_else(|e| panic!("inscribe {filename} failed: {e:?}"))
    }

    fn run_and_wait(&self, params: Value) -> Result<Value, RpcErr> {
        let started = self.call("invoke", params)?;
        let summon = started["summon"].as_str().unwrap().to_string();
        self.call("wait", json!({"summon": summon, "timeout_ms": 10_000}))
    }
}

impl Drop for LiveCore {
    fn drop(&mut self) {
        if let Ok(mut client) = rpc::connect_core(&self.paths) {
            let _ = client.call("shutdown", json!({}));
        }
        if let Some(handle) = self.server.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write_fixture_file(dir: &Path, name: &str, contents: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, contents).unwrap();
    p
}

#[test]
fn tier1_oracle_live_grant_revoke_child_monotonicity_seeded() {
    let mut rng = Rng::new(SEED_GRANT_MONOTONICITY);
    let core = LiveCore::start("mono");

    let root_a = core.root.join("root_a");
    let root_b = core.root.join("root_b");
    let _file_a = write_fixture_file(&root_a, "data.txt", "alpha-secret");
    let _file_b = write_fixture_file(&root_b, "data.txt", "beta-secret");
    let roots = [
        root_a.to_string_lossy().to_string(),
        root_b.to_string_lossy().to_string(),
    ];
    let expected_contents = ["alpha-secret", "beta-secret"];

    let child_yaml = r#"
ritual: oracle-child-reader
inputs:
  root: { type: string }
  path: { type: string }
reagents:
  file: { select: [read_text] }
requires:
  - { reagent: file, action: read_text, on: { root: "${inputs.root}" } }
steps:
  - id: rd
    operation: file.read_text
    arguments: { root: "${inputs.root}", path: "${inputs.path}" }
return:
  content: "${steps.rd.output.text}"
"#;
    core.inscribe_yaml("child.yaml", child_yaml);

    let parent_yaml = r#"
ritual: oracle-parent-caller
inputs:
  root: { type: string }
  path: { type: string }
reagents:
  file: { select: [read_text] }
requires:
  - { reagent: file, action: read_text, on: { root: "${inputs.root}" } }
steps:
  - id: sub
    ritual: oracle-child-reader
    arguments: { root: "${inputs.root}", path: "${inputs.path}" }
return:
  content: "${steps.sub.output.content}"
"#;
    core.inscribe_yaml("parent.yaml", parent_yaml);

    // Reference model: granted[ritual_idx][root_idx]
    // ritual 0 = oracle-parent-caller, ritual 1 = oracle-child-reader
    let rituals = ["oracle-parent-caller", "oracle-child-reader"];
    let mut granted = [[false; 2]; 2];

    for step in 0..60 {
        let op = rng.gen_range(3);
        if op == 0 {
            // Grant a random (ritual, root).
            let r = rng.gen_range(2);
            let k = rng.gen_range(2);
            core.call(
                "grant",
                json!({
                    "ritual": rituals[r],
                    "scopes": [{"reagent": "file", "select": ["read_text"]}],
                    "on": {"root": roots[k]},
                }),
            )
            .unwrap();
            granted[r][k] = true;
        } else if op == 1 {
            // Revoke a specific (ritual, root) grant (check Result — never silently ignore!).
            let r = rng.gen_range(2);
            let k = rng.gen_range(2);
            if granted[r][k] {
                core.call(
                    "revoke",
                    json!({
                        "ritual": rituals[r],
                        "scopes": [{"reagent": "file", "select": ["read_text"]}],
                        "on": {"root": roots[k]},
                    }),
                )
                .unwrap();
                granted[r][k] = false;
            }
        } else {
            // Invoke parent targeting root k; child grants MUST NEVER widen parent authority.
            // Execution succeeds if and only if parent currently holds a grant for root k.
            let k = rng.gen_range(2);
            let expected_allowed = granted[0][k];
            let res = core.run_and_wait(json!({
                "target": "oracle-parent-caller",
                "args": {"root": roots[k], "path": "data.txt"},
            }));
            if expected_allowed {
                let run = res.unwrap_or_else(|e| {
                    panic!("step {step}: intersected grant present for root {k} but invoke failed: {e:?}")
                });
                assert_eq!(
                    run["outcome"], "returned",
                    "step {step}: expected completed, got {run}"
                );
                assert_eq!(run["result"]["content"], expected_contents[k]);
            } else {
                match res {
                    Err(_) => {} // Refused at invoke time (not authorized) — expected!
                    Ok(run) => {
                        assert_ne!(
                            run["outcome"], "returned",
                            "step {step}: authority widened! parent={}, child={} for root {k}, yet run completed: {run}",
                            granted[0][k], granted[1][k]
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn tier1_oracle_hold_true_non_bypassability_seeded() {
    let mut rng = Rng::new(SEED_HOLD_NON_BYPASS);
    let core = LiveCore::start("hold");

    let work_dir = core.root.join("work");
    std::fs::create_dir_all(&work_dir).unwrap();
    let root_str = work_dir.to_string_lossy().to_string();

    // Direct held writer (`hold: true` on step).
    let direct_held_yaml = r#"
ritual: oracle-direct-held
inputs:
  root: { type: string }
  path: { type: string }
  body: { type: string }
reagents:
  file: { select: [write_text] }
requires:
  - { reagent: file, action: write_text, on: { root: "${inputs.root}" } }
steps:
  - id: wr
    operation: file.write_text
    arguments: { root: "${inputs.root}", path: "${inputs.path}", text: "${inputs.body}" }
    open_target: true
    hold: true
return:
  wrote: true
"#;
    core.inscribe_yaml("direct-held.yaml", direct_held_yaml);

    // Child-ritual wrapper calling the held writer.
    let parent_held_yaml = r#"
ritual: oracle-parent-held
inputs:
  root: { type: string }
  path: { type: string }
  body: { type: string }
reagents:
  file: { select: [write_text] }
requires:
  - { reagent: file, action: write_text, on: { root: "${inputs.root}" } }
steps:
  - id: sub
    ritual: oracle-direct-held
    arguments: { root: "${inputs.root}", path: "${inputs.path}", body: "${inputs.body}" }
return:
  wrote: "${steps.sub.output.wrote}"
"#;
    core.inscribe_yaml("parent-held.yaml", parent_held_yaml);

    // Negative control: unheld writer with `hold: never` grant MUST write immediately.
    let unheld_yaml = r#"
ritual: oracle-unheld-control
inputs:
  root: { type: string }
  path: { type: string }
  body: { type: string }
reagents:
  file: { select: [write_text] }
requires:
  - { reagent: file, action: write_text, on: { root: "${inputs.root}" } }
steps:
  - id: wr
    operation: file.write_text
    arguments: { root: "${inputs.root}", path: "${inputs.path}", text: "${inputs.body}" }
    open_target: true
return:
  wrote: true
"#;
    core.inscribe_yaml("unheld.yaml", unheld_yaml);
    core.call(
        "grant",
        json!({
            "ritual": "oracle-unheld-control",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_str},
            "hold": "never",
            "open_targets": true,
            "confirm": true,
        }),
    )
    .unwrap();
    let ctrl_path = work_dir.join("control.txt");
    let ctrl_run = core
        .run_and_wait(json!({
            "target": "oracle-unheld-control",
            "args": {"root": root_str, "path": "control.txt", "body": "control-ok"},
        }))
        .unwrap();
    assert_eq!(ctrl_run["outcome"], "returned");
    assert_eq!(
        std::fs::read_to_string(&ctrl_path).unwrap(),
        "control-ok",
        "negative control must write to prove filesystem observation is live"
    );

    // Grant even `hold: never` on held rituals — step-level `hold: true` MUST STILL HOLD!
    for case in 0..32 {
        for r in ["oracle-direct-held", "oracle-parent-held"] {
            core.call(
                "grant",
                json!({
                    "ritual": r,
                    "scopes": [{"reagent": "file", "select": ["write_text"]}],
                    "on": {"root": root_str},
                    "hold": "never",
                    "open_targets": true,
                    "confirm": true,
                }),
            )
            .unwrap();
        }

        let via_child = rng.gen_bool();
        let target_ritual = if via_child {
            "oracle-parent-held"
        } else {
            "oracle-direct-held"
        };
        let rel_name = format!("held_{case}.txt");
        let out_file = work_dir.join(&rel_name);
        let payload = format!("payload-{case}");

        let run = core
            .run_and_wait(json!({
                "target": target_ritual,
                "args": {"root": root_str, "path": rel_name, "body": payload},
            }))
            .unwrap();
        assert_eq!(run["outcome"], "held", "case {case}: {run}");

        // INVARIANT: Before explicit authorized release, the held file MUST NOT exist!
        assert!(
            !out_file.exists(),
            "case {case} (via_child={via_child}): hold: true bypassed before petition decision!"
        );

        let pending = core
            .call("petitions", json!({"status": "pending"}))
            .unwrap();
        let arr = pending.as_array().unwrap();
        assert_eq!(arr.len(), 1, "case {case}: expected 1 pending petition");
        let pet_id = arr[0]["id"].as_str().unwrap().to_string();
        let pet_ritual = arr[0]["ritual"].as_str().unwrap().to_string();

        match rng.gen_range(3) {
            0 => {
                // Deny petition: file MUST NEVER be written.
                core.call("petition_decide", json!({"permit": false, "ids": [pet_id]}))
                    .unwrap();
                assert!(
                    !out_file.exists(),
                    "case {case}: denied petition still wrote file!"
                );
            }
            1 => {
                // Revoke grant on the held ritual chain before permitting: permit MUST NOT execute the write!
                for r in ["oracle-direct-held", "oracle-parent-held"] {
                    core.call(
                        "revoke",
                        json!({
                            "ritual": r,
                            "scopes": [{"reagent": "file", "select": ["write_text"]}],
                            "on": {"root": root_str},
                        }),
                    )
                    .unwrap();
                }
                let decided = core
                    .call("petition_decide", json!({"permit": true, "ids": [pet_id]}))
                    .unwrap_or_else(|e| {
                        panic!("case {case}: unexpected RPC error on revoked-grant petition_decide: {e:?}")
                    });
                let entries = decided["decided"]
                    .as_array()
                    .unwrap_or_else(|| panic!("case {case}: missing decided array: {decided}"));
                assert_eq!(entries.len(), 1, "case {case}: expected 1 decided entry: {decided}");
                assert_eq!(
                    entries[0]["status"], "failed",
                    "case {case}: permitting after revoking {pet_ritual} must fail, got: {decided}"
                );
                let err_msg = entries[0]["result"]["error"]
                    .as_str()
                    .unwrap_or_else(|| panic!("case {case}: missing result.error: {decided}"));
                assert!(
                    err_msg.contains("not authorized"),
                    "case {case}: expected 'not authorized' error after revoking {pet_ritual}, got: {err_msg}"
                );
                assert!(
                    !out_file.exists(),
                    "case {case}: permitting after revoking {pet_ritual} bypassed revocation!"
                );
            }
            _ => {
                // Explicit authorized release while grants are active: file MUST now exist with exact payload.
                core.call("petition_decide", json!({"permit": true, "ids": [pet_id]}))
                    .unwrap();
                assert_eq!(
                    std::fs::read_to_string(&out_file).unwrap(),
                    payload,
                    "case {case}: authorized release did not write expected payload"
                );
            }
        }
    }
}

#[test]
fn tier1_oracle_differential_live_vs_replay_parity_seeded() {
    let mut rng = Rng::new(SEED_REPLAY_PARITY);
    let core = LiveCore::start("replay");

    let docs_dir = core.root.join("docs");
    let cassettes_dir = core.root.join("cassettes");
    std::fs::create_dir_all(&docs_dir).unwrap();
    std::fs::create_dir_all(&cassettes_dir).unwrap();

    let prompts = [
        "  your RECEIPT for order 42  ",
        "  ACTION required on invoice  ",
        "  miscellaneous newsletter  ",
        "  RECEIPT attached today  ",
    ];
    let enum_sets: &[&[&str]] = &[
        &["receipt", "action", "abstain"],
        &["receipt", "other"],
        &["action", "receipt", "archive"],
    ];

    for case in 0..30 {
        let doc_text = *rng.pick(&prompts);
        let doc_rel = format!("doc_{case}.txt");
        let doc_path = write_fixture_file(&docs_dir, &doc_rel, doc_text);
        let labels = *rng.pick(enum_sets);
        let labels_yaml = labels
            .iter()
            .map(|l| format!("\"{l}\""))
            .collect::<Vec<_>>()
            .join(", ");

        let ritual_name = format!("oracle-replay-{case}");
        let yaml = format!(
            r#"
ritual: {ritual_name}
model: mock/keyword
inputs:
  root: {{ type: string }}
  path: {{ type: string }}
reagents:
  file: {{ select: [read_text] }}
requires:
  - {{ reagent: file, action: read_text, on: {{ root: "${{inputs.root}}" }} }}
steps:
  - id: read
    operation: file.read_text
    arguments: {{ root: "${{inputs.root}}", path: "${{inputs.path}}" }}
  - id: norm
    operation: data.trim
    arguments: {{ text: "${{steps.read.output.text}}" }}
  - id: classify
    model:
      prompt: "${{steps.norm.output}}"
      schema:
        type: object
        required: [label]
        additionalProperties: false
        properties:
          label: {{ type: string, enum: [{labels_yaml}] }}
return:
  cleaned: "${{steps.norm.output}}"
  label: "${{steps.classify.output.label}}"
"#
        );
        core.inscribe_yaml(&format!("r_{case}.yaml"), &yaml);
        core.call(
            "grant",
            json!({
                "ritual": ritual_name,
                "scopes": [{"reagent": "file", "select": ["read_text"]}],
                "on": {"root": docs_dir.to_string_lossy()},
            }),
        )
        .unwrap();

        let cassette = cassettes_dir.join(format!("case_{case}.json"));

        // 1. Live execution with recording.
        let live = core
            .run_and_wait(json!({
                "target": ritual_name,
                "model": "mock/keyword",
                "args": {"root": docs_dir.to_string_lossy(), "path": doc_rel},
                "record": cassette.to_string_lossy(),
            }))
            .unwrap_or_else(|e| panic!("case {case} live run failed: {e:?}"));
        assert_eq!(live["outcome"], "returned", "case {case} live: {live}");

        // 2. Replay execution from recorded cassette (even after deleting the live file!).
        std::fs::remove_file(&doc_path).unwrap();
        let replayed = core
            .run_and_wait(json!({
                "target": ritual_name,
                "model": "mock/keyword",
                "args": {"root": docs_dir.to_string_lossy(), "path": doc_rel},
                "replay": cassette.to_string_lossy(),
            }))
            .unwrap_or_else(|e| panic!("case {case} replay failed: {e:?}"));

        // Differential parity: live vs. replay MUST match identically on final state
        // AND on the full step/event trace!
        assert_eq!(
            live["outcome"], replayed["outcome"],
            "case {case}: outcome diverged between live and replay"
        );
        assert_eq!(
            live["result"], replayed["result"],
            "case {case}: result diverged between live and replay"
        );

        let live_id = live["id"].as_str().expect("live summon id");
        let replay_id = replayed["id"].as_str().expect("replay summon id");
        let live_events = core.call("events", json!({"summon": live_id})).unwrap();
        let replay_events = core.call("events", json!({"summon": replay_id})).unwrap();
        let normalize_trace = |ev_val: &Value, allow_replay_drift: bool| -> Vec<(String, Option<String>, Option<Value>)> {
            let arr = ev_val
                .as_array()
                .or_else(|| ev_val.get("events").and_then(Value::as_array))
                .unwrap_or_else(|| panic!("case {case}: unexpected events payload: {ev_val}"));
            arr.iter()
                .filter(|ev| !(allow_replay_drift && ev["kind"].as_str() == Some("drift")))
                .map(|ev| {
                    let kind = ev["kind"].as_str().unwrap_or("").to_string();
                    let step = ev
                        .get("step")
                        .and_then(Value::as_str)
                        .or_else(|| ev.get("data").and_then(|d| d.get("step")).and_then(Value::as_str))
                        .map(str::to_string);
                    let output = ev
                        .get("output")
                        .or_else(|| ev.get("data").and_then(|d| d.get("output")))
                        .cloned();
                    (kind, step, output)
                })
                .collect()
        };
        let live_trace = normalize_trace(&live_events, false);
        let replay_trace = normalize_trace(&replay_events, true);
        assert!(
            live_trace.iter().any(|(k, s, _)| k == "op" && s.as_deref() == Some("read"))
                && live_trace.iter().any(|(k, s, _)| k == "op" && s.as_deref() == Some("norm"))
                && live_trace.iter().any(|(k, s, _)| k == "model" && s.as_deref() == Some("classify")),
            "case {case}: expected read/norm/classify step events in live trace: {live_trace:?}"
        );
        assert_eq!(
            live_trace, replay_trace,
            "case {case}: step/event trace diverged between live and replay"
        );

        // Negative mutation sanity check on case 0: mutating the recorded model output
        // in the cassette MUST produce a different replay result (proving replay is real).
        if case == 0 {
            let live_label = live["result"]["label"].as_str().unwrap();
            let alt_label = labels.iter().copied().find(|l| *l != live_label).unwrap();
            let raw = std::fs::read_to_string(&cassette).unwrap();
            let mutated = raw.replace(
                &format!("\\\"label\\\":\\\"{live_label}\\\""),
                &format!("\\\"label\\\":\\\"{alt_label}\\\""),
            );
            let mutated = if mutated == raw {
                raw.replace(
                    &format!("\"label\":\"{live_label}\""),
                    &format!("\"label\":\"{alt_label}\""),
                )
            } else {
                mutated
            };
            let mutated_cassette = cassettes_dir.join("case_0_mutated.json");
            std::fs::write(&mutated_cassette, mutated).unwrap();

            let drifted = core
                .run_and_wait(json!({
                    "target": ritual_name,
                    "model": "mock/keyword",
                    "args": {"root": docs_dir.to_string_lossy(), "path": doc_rel},
                    "replay": mutated_cassette.to_string_lossy(),
                }))
                .unwrap();
            assert_ne!(
                live["result"]["label"], drifted["result"]["label"],
                "negative sanity check: mutating recorded cassette did not change replay output!"
            );
        }
    }

    // Verify the core's cryptographic audit chain remained intact across all 60+ runs.
    let audit = core.call("audit_verify", json!({})).unwrap();
    assert_eq!(audit["ok"], true, "audit_verify failed: {audit}");
}
