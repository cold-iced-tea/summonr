use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::theme::{paint, Ink};
use super::output::{
    count, finish_with_exit, read_json_file, sanitize_terminal, sanitize_terminal_strict,
};
use crate::{cwd, finish, row, rubric, s, target};
use serde_json::{json, Value};

/// Validate and extract `attune.probe` exit code without i64->i32 truncation;
/// missing, negative, or out-of-range (>255) exit codes fail closed as 11.
pub(crate) fn attune_exit_code(report: &Value) -> i32 {
    match report.get("exit_code").and_then(Value::as_i64) {
        Some(n) if (0..=255).contains(&n) => n as i32,
        _ => 11,
    }
}

/// Checked drill exit code: fails closed (14) on any failed case, touchstone
/// error, or missing/non-integer count, using saturating addition.
pub(crate) fn drill_exit_code(d: &Value) -> i32 {
    let Some(failed) = d.get("failed").and_then(Value::as_u64) else {
        return 14;
    };
    let touchstone_errors = match d.get("touchstone_errors") {
        None | Some(Value::Null) => 0,
        Some(v) => match v.as_u64() {
            Some(n) => n,
            None => return 14,
        },
    };
    if failed.saturating_add(touchstone_errors) > 0 {
        14
    } else {
        0
    }
}

/// Parse an `--against` experiment sweep YAML/JSON document using bounded
/// depth, node-count (anti-alias-bomb), and duplicate-key checks, requiring a
/// mapping root.
pub(crate) fn parse_experiment_sweep_yaml(path: &str, text: &str, ritual: &str) -> Result<Value, RpcErr> {
    let mut v = summonr_ritual::ritual::parse_yaml_value(text)
        .map_err(|e| RpcErr::invalid(format!("{path}: {e}")))?;
    let Some(obj) = v.as_object_mut() else {
        return Err(RpcErr::invalid(format!(
            "{path}: experiment sweep file must be a YAML/JSON mapping"
        )));
    };
    if !obj.contains_key("ritual") {
        obj.insert("ritual".into(), json!(ritual));
    }
    Ok(v)
}

/// Decide whether an `assay compare` argument names a file path (stdin `-`,
/// contains `/` or `\`, starts with `.`, or ends with `.json`) rather than a
/// bare series ID. Never probes CWD with `Path::exists()`, so ambient files,
/// symlinks, or directories cannot shadow series IDs.
pub(crate) fn is_assay_compare_file_spec(spec: &str) -> bool {
    spec == "-"
        || spec.contains('/')
        || spec.contains('\\')
        || spec.starts_with('.')
        || spec.ends_with(".json")
}

pub(crate) fn attune(op: &Op, client: &mut Client) -> i32 {
    let result = target(op, "a <provider>/<model>")
        .and_then(|model| client.call("attune.probe", json!({"model": model})));
    finish_with_exit(
        result,
        op.json,
        attune_exit_code,
        |report| {
            rubric(&format!(
                "ATTUNE · {}",
                sanitize_terminal_strict(s(report, "model"))
            ));
            row("summon", &sanitize_terminal_strict(s(report, "summon")));
            row(
                "engine",
                &sanitize_terminal_strict(s(&report["engine"], "digest")),
            );
            if let Some(ctx) = report["context_window"].as_u64() {
                row("context window", &count(ctx, "token", "tokens"));
            }
            let cost = &report["cost"];
            let dollars = cost["cost_microusd"]
                .as_u64()
                .map(crate::util::fmt_cost_microusd)
                .unwrap_or_else(|| "unknown cost".into());
            row(
                "usage",
                &format!(
                    "{} · {} · {dollars}",
                    count(cost["requests"].as_u64().unwrap_or(0), "request", "requests"),
                    count(cost["tokens"].as_u64().unwrap_or(0), "token", "tokens")
                ),
            );
            for cap in report["capabilities"].as_array().into_iter().flatten() {
                println!(
                    "  {}: {} → {} ({})",
                    sanitize_terminal_strict(s(cap, "name")),
                    sanitize_terminal_strict(cap["declared"].as_str().unwrap_or("undeclared")),
                    sanitize_terminal_strict(s(cap, "observed")),
                    sanitize_terminal_strict(s(cap, "verdict")),
                );
            }
            match attune_exit_code(report) {
                8 => row("status", "engine unreachable"),
                10 => row("status", "mana exhausted"),
                11 => row("status", "cancelled or failed"),
                _ => {}
            }
            println!("{}", sanitize_terminal(s(report, "suggestion")));
        },
    )
}

pub(crate) fn experiment_sweep(op: &Op, client: &mut Client) -> i32 {
    let res = target(op, "a ritual name").and_then(|ritual| {
        let mut body = if let Some(path) = &op.against {
            let text = super::output::read_regular_file_to_string(
                path,
                super::output::MAX_CLI_FILE_BYTES,
            )?;
            parse_experiment_sweep_yaml(path, &text, &ritual)?
        } else {
            let mut models = Vec::new();
            if let Some(m) = &op.model {
                models.push(m.clone());
            }
            let settings = if op.settings.is_empty() {
                vec![]
            } else {
                vec![op.settings.clone()]
            };
            let cases = if op.args.is_empty() {
                vec![]
            } else {
                vec![json!({"id": "case_1", "inputs": op.args})]
            };
            json!({"ritual": ritual, "models": models, "settings": settings, "cases": cases})
        };
        if op.live {
            body["live"] = json!(true);
        }
        if let Some(v) = op.version {
            body["version"] = json!(v);
        }
        client.call("experiment_sweep", body)
    });
    finish(res, op.json, |d| {
        println!(
            "experiment {} ({} trials for {})",
            sanitize_terminal_strict(s(d, "experiment")),
            d["trial_count"],
            sanitize_terminal_strict(s(d, "ritual"))
        );
    })
}

pub(crate) fn experiment_judge(op: &Op, client: &mut Client) -> i32 {
    let res = target(op, "an experiment ID").and_then(|exp| {
        client.call(
            "experiment_judge",
            json!({"experiment": exp, "touchstone": op.against}),
        )
    });
    finish(res, op.json, |d| {
        println!(
            "experiment {}: {}/{} passed",
            sanitize_terminal_strict(s(d, "experiment")),
            d["passed"],
            d["total"]
        );
    })
}

pub(crate) fn experiment_weigh(op: &Op, client: &mut Client) -> i32 {
    let res = target(op, "an experiment ID").and_then(|exp| {
        client.call(
            "experiment_weigh",
            json!({"experiment": exp, "against": op.against}),
        )
    });
    finish(res, op.json, |d| {
        println!(
            "winner: {}",
            sanitize_terminal_strict(d["winner"].as_str().unwrap_or("-"))
        );
    })
}

/// Exit 14 when any drill case failed or its touchstone could not answer;
/// 0 when all passed.
pub(crate) fn drill(op: &Op, client: &mut Client) -> i32 {
    let res = target(op, "a ritual name").and_then(|name| {
        let against = op.against.clone().ok_or_else(|| {
            crate::syntax_at(
                0,
                "name the drill file: `drill RITUAL against FILE` (`cases RITUAL --against FILE`)",
            )
        })?;
        client.call(
            "drill",
            json!({
                "ritual": name,
                "version": op.version,
                "against": against,
                "cwd": cwd(),
                "inputs": op.args,
            }),
        )
    });
    finish_with_exit(
        res,
        op.json,
        drill_exit_code,
        |d| {
            for c in d["cases"].as_array().into_iter().flatten() {
                let id = sanitize_terminal_strict(s(c, "id"));
                if c["passed"] == true {
                    println!("{} {id}", paint(Ink::Verdigris, "✓"));
                } else if let (Some(err), true) = (
                    c["touchstone_error"].as_str(),
                    c["reasons"].as_array().is_some_and(Vec::is_empty),
                ) {
                    println!(
                        "{} {id}: touchstone could not answer: {}",
                        paint(Ink::Gold, "?"),
                        sanitize_terminal(err),
                    );
                } else {
                    let reasons: Vec<String> = c["reasons"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(sanitize_terminal)
                        .collect();
                    println!(
                        "{} {id}: {}",
                        paint(Ink::Rubric, "✕"),
                        reasons.join("; ")
                    );
                }
            }
            match d["touchstone_errors"].as_u64() {
                Some(n) if n > 0 => println!(
                    "{} passed, {} failed, {}",
                    d["passed"],
                    d["failed"],
                    count(n, "touchstone error", "touchstone errors")
                ),
                _ => println!("{} passed, {} failed", d["passed"], d["failed"]),
            }
        },
    )
}

pub(crate) fn assay(op: &Op, client: &mut Client) -> i32 {
    if op.positionals.first().map(String::as_str) == Some("compare") {
        let p = &op.positionals;
        if p.len() != 3 {
            return finish(
                Err(crate::syntax_at(
                    1,
                    "use: assay compare A B (where A and B are series IDs or JSON files)",
                )),
                op.json,
                |_| {},
            );
        }
        let load_side = |spec: &str| -> Result<Value, RpcErr> {
            if is_assay_compare_file_spec(spec) {
                read_json_file(spec, true)
            } else {
                Ok(Value::String(spec.to_string()))
            }
        };
        let res = (|| -> Result<Value, RpcErr> {
            let a = load_side(&p[1])?;
            let b = load_side(&p[2])?;
            client.call("assay_compare", json!({"a": a, "b": b}))
        })();
        return finish(res, op.json, |d| {
            rubric("ASSAY COMPARISON");
            row(
                "matched",
                &format!(
                    "{} (unmatched a: {}, b: {})",
                    d["matched"], d["unmatched_a"], d["unmatched_b"]
                ),
            );
            row(
                "contingency",
                &format!(
                    "both: {}, only a: {}, only b: {}, neither: {}",
                    d["both_correct"], d["only_a_correct"], d["only_b_correct"], d["both_wrong"]
                ),
            );
            row(
                "accuracy a",
                &format!("{:.1}%", d["accuracy_a"].as_f64().unwrap_or(0.0) * 100.0),
            );
            row(
                "accuracy b",
                &format!("{:.1}%", d["accuracy_b"].as_f64().unwrap_or(0.0) * 100.0),
            );
            row(
                "delta (b-a)",
                &format!(
                    "{:+.1}%",
                    d["accuracy_delta"].as_f64().unwrap_or(0.0) * 100.0
                ),
            );
            row(
                "McNemar chi2",
                &format!(
                    "{:.3} (significant_at_05: {})",
                    d["mcnemar_chi2"].as_f64().unwrap_or(0.0),
                    d["significant_at_05"]
                ),
            );
        });
    }
    let res = target(op, "a ritual name").and_then(|name| {
        client.call("assay", json!({"ritual": name, "version": op.version, "against": op.against, "baseline": op.baseline, "live": op.live, "model": op.model, "cwd": cwd()}))
    });
    // Exit codes let a scheduler act on the verdict: 12 drifted, 13 inconclusive.
    finish_with_exit(
        res,
        op.json,
        |d| match d["drift"]["verdict"].as_str() {
            Some("drifted") => 12,
            Some("inconclusive") => 13,
            _ => 0,
        },
        |d| {
            let a = &d["account"];
            rubric(&format!(
                "ACCOUNT · {} version {} against {}",
                sanitize_terminal_strict(s(d, "ritual")),
                d["version"],
                sanitize_terminal_strict(s(&d["set"], "name"))
            ));
            row(
                "model",
                &sanitize_terminal_strict(d["model"].as_str().unwrap_or("none")),
            );
            row(
                "cases",
                &format!(
                    "{} · {} correct · {} wrong · {} invalid · {} failed · {} abstentions",
                    a["cases"], a["correct"], a["wrong"], a["invalid"], a["failed"], a["abstained"]
                ),
            );
            let iv = &a["accuracy_interval_95"];
            row(
                "accuracy",
                &format!(
                    "{}  (95% interval {:.0}–{:.0}%)",
                    paint(
                        Ink::Phosphor,
                        &format!("{:.1}%", a["accuracy"].as_f64().unwrap_or(0.0) * 100.0)
                    ),
                    iv[0].as_f64().unwrap_or(0.0) * 100.0,
                    iv[1].as_f64().unwrap_or(0.0) * 100.0
                ),
            );
            row(
                "abstained",
                &format!(
                    "{:.1}%",
                    a["abstention_rate"].as_f64().unwrap_or(0.0) * 100.0
                ),
            );
            row(
                "cost",
                &format!(
                    "{} ms mean per case · {}",
                    a["mean_ms"],
                    count(a["tokens"].as_u64().unwrap_or(0), "token", "tokens")
                ),
            );
            for t in d["trials"].as_array().into_iter().flatten() {
                if t["correct"] != true {
                    let got_str = t["error"]
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| t["got"].to_string());
                    println!(
                        "  {} {:<14} {} expected {} got {}",
                        paint(Ink::Rubric, "✕"),
                        sanitize_terminal_strict(s(t, "case")),
                        paint(Ink::Dim, &sanitize_terminal_strict(s(t, "outcome"))),
                        sanitize_terminal(&t["expected"].to_string()),
                        sanitize_terminal(&got_str),
                    );
                }
            }
            if d["baseline"] == "recorded" {
                println!(
                    "{}",
                    paint(Ink::Verdigris, "  Baseline recorded for this version.")
                );
            }
            if let Some(dr) = d["drift"].as_object() {
                let verdict = dr["verdict"].as_str().unwrap_or("");
                let ink = match verdict {
                    "within tolerance" => Ink::Verdigris,
                    "drifted" => Ink::Rubric,
                    _ => Ink::Ember,
                };
                rubric("DRIFT");
                row("verdict", &paint(ink, &sanitize_terminal_strict(verdict)));
                row(
                    "change",
                    &format!(
                        "accuracy {:+.1} points · abstention {:+.1} points",
                        dr["accuracy_change"].as_f64().unwrap_or(0.0) * 100.0,
                        dr["abstention_change"].as_f64().unwrap_or(0.0) * 100.0
                    ),
                );
                row(
                    "backend",
                    if dr["fingerprint_changed"] == true {
                        "fingerprint changed since the baseline"
                    } else {
                        "fingerprint unchanged"
                    },
                );
                for r in dr["reasons"].as_array().into_iter().flatten() {
                    row("because", &sanitize_terminal(r.as_str().unwrap_or("")));
                }
                println!(
                    "{}",
                    paint(
                        Ink::Dim,
                        &format!("  {}", sanitize_terminal(dr["note"].as_str().unwrap_or("")))
                    )
                );
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r24_0004_experiment_yaml_rejects_alias_bomb_dup_keys_depth_and_non_mapping() {
        // YAML billion-laughs alias bomb must fail closed.
        let bomb = "a: &a [x, x, x, x, x, x, x, x, x, x]\n\
                    b: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a, *a]\n\
                    c: &c [*b, *b, *b, *b, *b, *b, *b, *b, *b, *b]\n\
                    d: &d [*c, *c, *c, *c, *c, *c, *c, *c, *c, *c]\n\
                    e: [*d, *d, *d, *d, *d, *d, *d, *d, *d, *d]\n";
        assert!(parse_experiment_sweep_yaml("bomb.yaml", bomb, "demo").is_err());

        // Duplicate keys must be rejected.
        let dup = "models: [mock/keyword]\nmodels: [ollama/x]\n";
        assert!(parse_experiment_sweep_yaml("dup.yaml", dup, "demo").is_err());

        // Non-object root scalar/sequence must be rejected (no silent mutation).
        assert!(parse_experiment_sweep_yaml("scalar.yaml", "just-a-string\n", "demo").is_err());
        assert!(parse_experiment_sweep_yaml("seq.yaml", "- a\n- b\n", "demo").is_err());

        // Valid mapping injects ritual when absent.
        let ok = parse_experiment_sweep_yaml("ok.yaml", "models: [mock/keyword]\n", "demo").unwrap();
        assert_eq!(ok["ritual"], "demo");
    }

    #[test]
    fn r24_0004_assay_compare_does_not_shadow_series_ids_and_exit_codes_fail_closed() {
        // Bare series IDs are never treated as file paths (even if a CWD file shares the name).
        assert!(!is_assay_compare_file_spec("as_01JXYZ"));
        assert!(!is_assay_compare_file_spec("s-123456"));
        assert!(is_assay_compare_file_spec("-"));
        assert!(is_assay_compare_file_spec("./a.json"));
        assert!(is_assay_compare_file_spec("/tmp/a.json"));
        assert!(is_assay_compare_file_spec("run_a.json"));

        // attune exit code: missing, negative, or overflowing (>255) fail closed as 11.
        assert_eq!(attune_exit_code(&json!({"exit_code": 0})), 0);
        assert_eq!(attune_exit_code(&json!({"exit_code": 12})), 12);
        assert_eq!(attune_exit_code(&json!({})), 11);
        assert_eq!(attune_exit_code(&json!({"exit_code": -1})), 11);
        assert_eq!(attune_exit_code(&json!({"exit_code": 1_i64 << 32})), 11);

        // drill exit code: saturating add prevents overflow and fails closed on missing counts.
        assert_eq!(drill_exit_code(&json!({"failed": 0, "touchstone_errors": 0})), 0);
        assert_eq!(drill_exit_code(&json!({"failed": u64::MAX, "touchstone_errors": 1})), 14);
        assert_eq!(drill_exit_code(&json!({})), 14);
    }
}
