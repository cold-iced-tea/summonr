use crate::finish;
use summonr_core::core;
use crate::grammar::Op;
use crate::rpc::RpcErr;
use crate::util::{self, Paths};
use serde_json::{json, Value};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

const RITUAL_YAML: &str = include_str!("../../examples/tatqa/tatqa-demo.yaml");
const SAMPLE_JSON: &str = include_str!("../../examples/tatqa/sample-5.json");
const CALC_PY: &str = include_str!("../../examples/tatqa/tatqa-calc.py");
const CASSETTE_JSON: &str =
    include_str!("../../examples/tatqa/gemma-4-26b-sample.cassette.json");

const RECORDED_MODEL: &str = "openai/local-worker";
const INSTALL_LINK: &str =
    "https://github.com/cold-iced-tea/summonr/blob/master/book/src/start/install.md#connect-a-model";
const METHOD_LINK: &str =
    "https://github.com/cold-iced-tea/summonr/blob/master/book/src/examples/tatqa.md";

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Result<Self, RpcErr> {
        let temp = std::fs::canonicalize(std::env::temp_dir()).map_err(storage)?;
        let path = temp.join(util::new_id("summonr-tatqa-demo"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(storage)?;
        Ok(Self(path))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn storage(error: io::Error) -> RpcErr {
    RpcErr::new("storage_failed", 11, error.to_string())
}

fn failed(message: impl Into<String>) -> RpcErr {
    RpcErr::new("demo_failed", 11, message)
}

fn format_scale(scale: &str) -> &str {
    if scale.is_empty() || scale == "none" {
        "(none)"
    } else {
        scale
    }
}

fn normalize_scale(scale: &str) -> &str {
    if scale == "none" {
        ""
    } else {
        scale
    }
}

fn format_num(v: &Value) -> String {
    match v.as_f64() {
        Some(f) if (f - f.round()).abs() < 1e-9 => format!("{}", f.round() as i64),
        Some(f) => format!("{f:.2}"),
        None => v.to_string(),
    }
}

fn exact_match(answer: &Value, scale: &str, gold_answer: &Value, gold_scale: &str) -> bool {
    let (Some(a), Some(g)) = (answer.as_f64(), gold_answer.as_f64()) else {
        return false;
    };
    (a - g).abs() <= 0.01 && normalize_scale(scale) == normalize_scale(gold_scale)
}

fn table_preview(context: &str) -> String {
    let mut lines = Vec::new();
    for line in context.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "TABLE" {
            continue;
        }
        if trimmed.starts_with("TEXT") {
            break;
        }
        lines.push(trimmed);
        if lines.len() == 4 {
            break;
        }
    }
    lines.join("\n    ")
}

pub(super) fn command(op: &Op, configured_paths: &Paths, live: bool) -> i32 {
    let result = run(op, configured_paths, live);
    finish(result, op.json, |data| {
        if data["mode"] == "replay" {
            println!(
                "No model found: replaying a real recorded run (Gemma 4 26B, 2026-12-05). Get a model to run it live: {INSTALL_LINK}"
            );
            println!();
        } else {
            println!(
                "SUMMONR DEMO · TAT-QA arithmetic benchmark (live on {})",
                data["model"].as_str().unwrap_or("")
            );
            println!();
        }
        if let Some(questions) = data["questions"].as_array() {
            for (i, q) in questions.iter().enumerate() {
                println!(
                    "[{}/{}] {}",
                    i + 1,
                    questions.len(),
                    q["question"].as_str().unwrap_or("")
                );
                if let Some(tbl) = q["table_preview"].as_str() {
                    println!("  Table (excerpt):\n    {tbl}");
                }
                let expr = q["expression"].as_str().unwrap_or("(none)");
                let nums = q["numbers"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                println!("  Model picked: [{nums}] -> expression: {expr}");
                let gold = format!(
                    "{} {}",
                    format_num(&q["gold_answer"]),
                    format_scale(q["gold_scale"].as_str().unwrap_or(""))
                );
                if q["status"] == "returned" {
                    let got = format!(
                        "{} {}",
                        format_num(&q["answer"]),
                        format_scale(q["scale"].as_str().unwrap_or(""))
                    );
                    let mark = if q["matched"] == true { "MATCH" } else { "MISS" };
                    println!("  Code computed: {got}  |  Gold: {gold}  [{mark}]");
                } else {
                    let err = q["error"].as_str().unwrap_or("refused");
                    println!("  Code refused:  {err}  |  Gold: {gold}  [REFUSED]");
                }
                println!();
            }
        }
        println!(
            "Sample score (first 5 of pre-registered TAT-QA test 300): {}/{} exact match ({} grounded-check refusal).",
            data["matched"], data["total"], data["refused"]
        );
        println!();
        println!("Full 300-question TAT-QA arithmetic benchmark (local Gemma 4 26B, temperature 0):");
        println!("  Method              Test 300 EM   Tokens/q   Time/q");
        println!("  direct              53.0%         657        0.5 s");
        println!("  chain of thought    57.3%         2,912      16.3 s");
        println!("  Summonr             78.0%         874        0.7 s");
        println!("Method & caveats: {METHOD_LINK}");
        println!(
            "Receipt: verified ({} epitaphs). Cassette: {}.",
            data["epitaphs_checked"],
            if data["mode"] == "replay" {
                "verified (0 live model calls)"
            } else {
                "live run"
            }
        );
    })
}

fn run(op: &Op, configured_paths: &Paths, live: bool) -> Result<Value, RpcErr> {
    let config =
        util::load_config(configured_paths).map_err(|e| RpcErr::new("invalid_config", 2, e))?;
    let model = if live {
        super::work::demo_model(op.model.as_deref(), &config)?
    } else {
        RECORDED_MODEL.to_string()
    };

    let workspace = Workspace::new()?;
    let root = workspace.0.clone();
    let home = root.join("home");
    let paths = Paths {
        runtime: home.join("run"),
        state: home.join("state"),
        config: home.join("config"),
    };
    for path in [&paths.runtime, &paths.state, &paths.config] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(storage)?;
    }

    let calc_path = root.join("tatqa-calc.py");
    std::fs::write(&calc_path, CALC_PY).map_err(storage)?;

    let mut temp_cfg = json!({
        "commands": {
            "tatqa-calc": {
                "program": "python3",
                "args": [calc_path.to_string_lossy(), "--expr=${expression}"],
                "stdin": "context",
                "cwd": root.to_string_lossy(),
                "effect": "read",
                "params": {
                    "expression": {"max_length": 300},
                    "context": {"max_length": 65536}
                }
            }
        }
    });
    if live {
        let (provider, _) = summonr_backend::backend::split_model(&model).map_err(RpcErr::invalid)?;
        let providers = config
            .providers
            .get_key_value(provider)
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>();
        temp_cfg["ollama_url"] = json!(config.ollama_url);
        temp_cfg["openai_url"] = json!(config.openai_url);
        temp_cfg["anthropic_url"] = json!(config.anthropic_url);
        temp_cfg["providers"] = json!(providers);
    }
    std::fs::write(paths.config.join("config.yaml"), temp_cfg.to_string()).map_err(storage)?;

    let core = core::Core::open(paths).map_err(|e| RpcErr::new("storage_failed", 11, e))?;
    let _principal =
        core::principal::PrincipalGuard::enter(core::principal::PrincipalId::Owner);
    let ritual_path = root.join("tatqa-demo.yaml");
    std::fs::write(&ritual_path, RITUAL_YAML).map_err(storage)?;
    core.dispatch("inscribe", json!({"path": ritual_path}))?;
    core.dispatch(
        "grant",
        json!({
            "ritual": "tatqa-demo",
            "scopes": [{"reagent": "cmd", "select": ["read"]}],
            "on": {"command": "tatqa-calc"},
            "into": {}
        }),
    )?;

    let sample: Vec<Value> =
        serde_json::from_str(SAMPLE_JSON).map_err(|e| failed(e.to_string()))?;

    let mut invoke_params = json!({
        "target": "tatqa-demo",
        "model": model,
        "args": {"cases": sample},
    });
    if !live {
        let cassette_path = root.join("gemma-4-26b-sample.cassette.json");
        std::fs::write(&cassette_path, CASSETTE_JSON).map_err(storage)?;
        invoke_params["replay"] = json!(cassette_path);
    }
    let started = core.dispatch("invoke", invoke_params)?;
    let summon_id = started["summon"]
        .as_str()
        .ok_or_else(|| failed("missing summon id"))?
        .to_string();
    let waited = core.dispatch("wait", json!({"summon": summon_id, "timeout_ms": 180_000}))?;
    let verified = core.dispatch("chain_verify", json!({}))?;
    if verified["ok"] != true {
        return Err(failed(format!(
            "epitaph verification failed: {}",
            verified["problem"]
        )));
    }

    let items = waited["result"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut questions = Vec::with_capacity(sample.len());
    let mut matched = 0usize;
    let mut refused = 0usize;
    for (case, item) in sample.iter().zip(items.iter()) {
        let status = item["status"].as_str().unwrap_or("failed");
        let plan = &item["outputs"]["plan"];
        let res = &item["outputs"]["result"];
        let scale = plan["scale"].as_str().unwrap_or("none");
        let answer = &res["rounded"];
        let is_match = if status == "returned" {
            exact_match(
                answer,
                scale,
                &case["gold_answer"],
                case["gold_scale"].as_str().unwrap_or(""),
            )
        } else {
            refused += 1;
            false
        };
        if is_match {
            matched += 1;
        }
        questions.push(json!({
            "id": case["id"],
            "question": case["question"],
            "table_preview": table_preview(case["context"].as_str().unwrap_or("")),
            "expression": plan["expression"],
            "numbers": res["numbers"],
            "answer": answer,
            "scale": scale,
            "gold_answer": case["gold_answer"],
            "gold_scale": case["gold_scale"],
            "status": status,
            "error": item["error"],
            "matched": is_match,
        }));
    }

    drop(core);
    drop(workspace);

    Ok(json!({
        "mode": if live { "live" } else { "replay" },
        "model": if live { model } else { "Gemma 4 26B (recorded 2026-12-05)".to_string() },
        "live_model_calls": if live { waited["usage"]["requests"].as_u64().unwrap_or(0) } else { 0 },
        "questions": questions,
        "matched": matched,
        "refused": refused,
        "total": sample.len(),
        "benchmark_300": {
            "direct_em": 53.0,
            "cot_em": 57.3,
            "summonr_em": 78.0,
            "method_url": METHOD_LINK,
        },
        "chain_verified": true,
        "epitaphs_checked": verified["checked"],
        "ephemeral_root": root,
        "cleaned_up": true,
    }))
}
