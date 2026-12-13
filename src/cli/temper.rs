//! CLI handlers for `temper` (Thymic selection gate) and `inquest` (bounded
//! zero-mana tool-backed verification tribunal).
use super::output::{
    format_row, format_rubric, read_regular_file_to_string, read_stdin_to_string,
    sanitize_terminal_strict, MAX_CLI_FILE_BYTES,
};
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::theme::{bold, paint, Ink};
use crate::util::parse_duration;
use crate::{finish, s};
use serde_json::{json, Value};

fn validate_temper_clauses(op: &Op) -> Result<(), RpcErr> {
    if op.positionals.len() > 1 {
        return Err(RpcErr::syntax("`temper` takes one candidate JSON file"));
    }
    let allowed = Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        demo_repo: op.demo_repo.clone(),
        ..Op::default()
    };
    if *op != allowed {
        return Err(RpcErr::syntax("unknown or unsupported option for `temper`"));
    }
    Ok(())
}

fn validate_inquest_clauses(op: &Op) -> Result<(), RpcErr> {
    if op.positionals.len() > 1 {
        return Err(RpcErr::syntax("`inquest` takes one petition ID"));
    }
    let allowed = Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        demo_repo: op.demo_repo.clone(),
        budget: op.budget.clone(),
        timeout: op.timeout.clone(),
        ..Op::default()
    };
    if *op != allowed {
        return Err(RpcErr::syntax("unknown or unsupported option for `inquest`"));
    }
    Ok(())
}

fn parse_inquest_budget(raw_budget: &str) -> Result<usize, RpcErr> {
    match raw_budget.parse::<usize>() {
        Ok(b) if (1..=8).contains(&b) => Ok(b),
        _ => Err(RpcErr::syntax(format!(
            "invalid inquest budget `{}`: expected 1..=8",
            sanitize_terminal_strict(raw_budget)
        ))),
    }
}

fn validate_brace_clauses(op: &Op) -> Result<(), RpcErr> {
    if op.positionals.len() > 1 {
        return Err(RpcErr::syntax("`brace` takes one fault JSON file"));
    }
    let allowed = Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        demo_repo: op.demo_repo.clone(),
        ..Op::default()
    };
    if *op != allowed {
        return Err(RpcErr::syntax("unknown or unsupported option for `brace`"));
    }
    Ok(())
}

fn validate_repute_clauses(op: &Op) -> Result<(), RpcErr> {
    if op.positionals.len() > 1 {
        return Err(RpcErr::syntax("`repute` takes one subject name"));
    }
    let allowed = Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        ..Op::default()
    };
    if *op != allowed {
        return Err(RpcErr::syntax("unknown or unsupported option for `repute`"));
    }
    Ok(())
}

fn validate_apert_clauses(op: &Op) -> Result<(), RpcErr> {
    if op.positionals.len() > 1 {
        return Err(RpcErr::syntax(
            "`apert` takes at most one subcommand: `open`, `close`, or `status`",
        ));
    }
    let is_open = op.positionals.first().map(String::as_str) == Some("open");
    let allowed = Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        demo_repo: op.demo_repo.clone(),
        cloister: if is_open { op.cloister.clone() } else { None },
        apert_for: if is_open { op.apert_for.clone() } else { None },
        ..Op::default()
    };
    if *op != allowed {
        return Err(RpcErr::syntax("unknown or unsupported option for `apert`"));
    }
    Ok(())
}

fn validate_feint_clauses(op: &Op) -> Result<(), RpcErr> {
    if op.positionals.len() > 1 {
        return Err(RpcErr::syntax("`feint` takes at most one foil JSON file"));
    }
    let allowed = Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        simulate: op.simulate,
        timeout: op.timeout.clone(),
        ..Op::default()
    };
    if *op != allowed {
        return Err(RpcErr::syntax("unknown or unsupported option for `feint`"));
    }
    Ok(())
}

fn validate_whet_clauses(op: &Op) -> Result<(), RpcErr> {
    if op.positionals.len() > 1 {
        return Err(RpcErr::syntax("`whet` takes one lapse ID"));
    }
    let allowed = Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        demo_repo: op.demo_repo.clone(),
        ..Op::default()
    };
    if *op != allowed {
        return Err(RpcErr::syntax("unknown or unsupported option for `whet`"));
    }
    Ok(())
}

pub(crate) fn temper_command(op: &Op, client: &mut Client) -> i32 {
    if let Err(err) = validate_temper_clauses(op) {
        return finish(Err(err), op.json, |_| {});
    }
    let Some(file) = op.positionals.first() else {
        return finish(
            Err(crate::syntax_at(
                1,
                "`temper` needs a candidate JSON file: temper CANDIDATE.json [--repo PATH]",
            )),
            op.json,
            |_| {},
        );
    };
    let text = match read_regular_file_to_string(file, MAX_CLI_FILE_BYTES) {
        Ok(t) => t,
        Err(e) => {
            return finish(Err(e), op.json, |_| {});
        }
    };
    let candidate: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            return finish(
                Err(RpcErr::invalid(format!("invalid candidate JSON in `{file}`: {e}"))),
                op.json,
                |_| {},
            );
        }
    };
    let mut params = json!({"candidate": candidate});
    if let Some(repo) = &op.demo_repo {
        params["repo_root"] = json!(repo);
    }
    let res = client.call("temper_candidate", params);
    finish(res, op.json, |d| {
        for line in format_temper_lines(d) {
            println!("{line}");
        }
    })
}

fn format_temper_lines(d: &Value) -> Vec<String> {
    let verdict_raw = s(d, "verdict");
    let verdict = sanitize_terminal_strict(verdict_raw);
    let ink = if verdict_raw == "proof" {
        Ink::Verdigris
    } else {
        Ink::Rubric
    };
    let mut out = vec![
        format_rubric("TEMPER VERDICT"),
        format_row("candidate", &sanitize_terminal_strict(s(d, "candidate_id"))),
        format!("  {:14} {}", paint(Ink::Dim, "verdict"), bold(ink, &verdict)),
    ];
    if let Some(gate) = d["failing_gate"].as_str() {
        out.push(format_row("failing_gate", &sanitize_terminal_strict(gate)));
    }
    if let Some(witness) = d["witness_id"].as_str() {
        out.push(format_row("witness_id", &sanitize_terminal_strict(witness)));
    }
    out
}

pub(crate) fn inquest_command(op: &Op, client: &mut Client) -> i32 {
    if let Err(err) = validate_inquest_clauses(op) {
        return finish(Err(err), op.json, |_| {});
    }
    let Some(petition_id) = op.positionals.first() else {
        return finish(
            Err(crate::syntax_at(
                1,
                "`inquest` needs a petition ID: inquest PETITION_ID [--repo PATH] [--budget N] [--timeout DUR]",
            )),
            op.json,
            |_| {},
        );
    };
    let mut params = json!({"petition_id": petition_id});
    if let Some(repo) = &op.demo_repo {
        params["repo_root"] = json!(repo);
    }
    if let Some(raw_budget) = &op.budget {
        match parse_inquest_budget(raw_budget) {
            Ok(b) => params["budget"] = json!(b),
            Err(e) => return finish(Err(e), op.json, |_| {}),
        }
    }
    if let Some(raw_timeout) = &op.timeout {
        match parse_duration(raw_timeout) {
            Ok(ms) => params["timeout_ms"] = json!(ms),
            Err(e) => {
                return finish(Err(RpcErr::syntax(e)), op.json, |_| {});
            }
        }
    }
    let res = client.call("inquest_petition", params);
    finish(res, op.json, |d| {
        println!("{}", format_rubric("INQUEST TRIBUNAL (ADVISORY ONLY)"));
        println!("{}", format_row("format", &sanitize_terminal_strict(s(d, "format"))));
        println!("{}", format_row("authority", &sanitize_terminal_strict(s(d, "authority"))));
        println!("{}", format_row("petition", &sanitize_terminal_strict(s(&d["layer0"], "petition_id"))));
        let writs = d["layer0"]["writs"].as_array().map_or(0, Vec::len);
        let tallies = d["tallies"].as_array().map_or(0, Vec::len);
        let struck = d["hearsay_struck"].as_array().map_or(0, Vec::len);
        println!(
            "  {} writs, {} tallies, {} hearsay struck (degraded={})",
            writs,
            tallies,
            struck,
            d["degraded"].as_bool().unwrap_or(false)
        );
    })
}

pub(crate) fn brace_command(op: &Op, client: &mut Client) -> i32 {
    if let Err(err) = validate_brace_clauses(op) {
        return finish(Err(err), op.json, |_| {});
    }
    let Some(file) = op.positionals.first() else {
        return finish(
            Err(crate::syntax_at(
                1,
                "`brace` needs a fault JSON file: brace FAULT.json [--repo PATH]",
            )),
            op.json,
            |_| {},
        );
    };
    let text = match read_regular_file_to_string(file, MAX_CLI_FILE_BYTES) {
        Ok(t) => t,
        Err(e) => {
            return finish(Err(e), op.json, |_| {});
        }
    };
    let fault: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            return finish(
                Err(RpcErr::invalid(format!("invalid fault JSON in `{file}`: {e}"))),
                op.json,
                |_| {},
            );
        }
    };
    let mut params = json!({"fault": fault});
    if let Some(repo) = &op.demo_repo {
        params["repo_root"] = json!(repo);
    }
    let res = client.call("brace_fault", params);
    finish(res, op.json, |d| {
        let verdict_raw = s(&d["temper_report"], "verdict");
        let verdict = sanitize_terminal_strict(verdict_raw);
        let ink = if verdict_raw == "proof" {
            Ink::Verdigris
        } else {
            Ink::Rubric
        };
        println!("{}", format_rubric("PREEMPTIVE BRACE PROPOSAL (UNACTIVATED)"));
        println!("{}", format_row("fault", &sanitize_terminal_strict(s(d, "fault_id"))));
        println!("  {:14} {}", paint(Ink::Dim, "verdict"), bold(ink, &verdict));
        println!(
            "{}",
            format_row(
                "activated",
                if d["activated"].as_bool().unwrap_or(false) { "true" } else { "false (owner permit required)" }
            )
        );
    })
}

pub(crate) fn repute_command(op: &Op, client: &mut Client) -> i32 {
    if let Err(err) = validate_repute_clauses(op) {
        return finish(Err(err), op.json, |_| {});
    }
    let Some(subject) = op.positionals.first() else {
        return finish(
            Err(crate::syntax_at(
                1,
                "`repute` needs a subject name: repute SUBJECT [--json]",
            )),
            op.json,
            |_| {},
        );
    };
    let res = client.call("actuarial_snapshot", json!({"subject": subject}));
    finish(res, op.json, |d| {
        println!("{}", format_rubric("ACTUARIAL REPUTE & STIPEND"));
        println!("{}", format_row("format", &sanitize_terminal_strict(s(d, "format"))));
        println!("{}", format_row("subject", &sanitize_terminal_strict(s(d, "subject"))));
        println!(
            "{}",
            format_row("repute", &format!("{:.4}", d["repute"].as_f64().unwrap_or(0.0)))
        );
        println!(
            "{}",
            format_row(
                "stipend",
                &format!(
                    "req={}/{} tok={}/{}",
                    d["stipend"]["requests"],
                    d["owner_hard_ceiling"]["requests"],
                    d["stipend"]["tokens"],
                    d["owner_hard_ceiling"]["tokens"],
                )
            )
        );
        println!(
            "{}",
            format_row(
                "ward_floor",
                &format!(
                    "{} (hold={})",
                    sanitize_terminal_strict(s(d, "ward_floor")),
                    d["hold"].as_bool().unwrap_or(false)
                )
            )
        );
    })
}

pub(crate) fn apert_command(op: &Op, client: &mut Client) -> i32 {
    if let Err(err) = validate_apert_clauses(op) {
        return finish(Err(err), op.json, |_| {});
    }
    let sub = op.positionals.first().map(String::as_str).unwrap_or("status");
    match sub {
        "open" => {
            let Some(cloister) = &op.cloister else {
                return finish(
                    Err(crate::syntax_at(
                        1,
                        "`apert open` requires `--cloister NAME` (or `cloister NAME`)",
                    )),
                    op.json,
                    |_| {},
                );
            };
            let mut params = json!({"cloister": cloister});
            if let Some(dur) = &op.apert_for {
                match parse_duration(dur) {
                    Ok(ms) => params["duration_ms"] = json!(ms),
                    Err(e) => return finish(Err(RpcErr::syntax(e)), op.json, |_| {}),
                }
            }
            if let Some(repo) = &op.demo_repo {
                params["repo_root"] = json!(repo);
            }
            let res = client.call("apert_open", params);
            finish(res, op.json, |d| {
                println!("{}", format_rubric("APERT WINDOW OPENED"));
                println!("{}", format_row("apert_id", &sanitize_terminal_strict(s(d, "apert_id"))));
                println!("{}", format_row("opened_by", &sanitize_terminal_strict(s(d, "opened_by"))));
                println!("{}", format_row("expires_at", &sanitize_terminal_strict(&d["expires_at"].to_string())));
            })
        }
        "close" => {
            let mut params = json!({});
            if let Some(repo) = &op.demo_repo {
                params["repo_root"] = json!(repo);
            }
            let res = client.call("apert_close", params);
            finish(res, op.json, |d| {
                println!("{}", format_rubric("APERT WINDOW SEALED"));
                println!("{}", format_row("status", &sanitize_terminal_strict(s(d, "status"))));
                println!(
                    "{}",
                    format_row(
                        "batched_sealed",
                        &d["report"]["batched_sealed_count"].to_string()
                    )
                );
                println!(
                    "{}",
                    format_row("mana_spent", &d["report"]["mana_spent"].to_string())
                );
            })
        }
        "status" => {
            let mut params = json!({});
            if let Some(repo) = &op.demo_repo {
                params["repo_root"] = json!(repo);
            }
            let res = client.call("apert_status", params);
            finish(res, op.json, |d| {
                println!("{}", format_rubric("APERT WINDOW STATUS"));
                println!(
                    "{}",
                    format_row(
                        "effectively_open",
                        if d["effectively_open"].as_bool().unwrap_or(false) { "true" } else { "false" }
                    )
                );
                println!(
                    "{}",
                    format_row(
                        "expired",
                        if d["expired"].as_bool().unwrap_or(false) { "true" } else { "false" }
                    )
                );
                let queued = d["batched_offerings"].as_array().map_or(0, Vec::len);
                println!("{}", format_row("batched_offerings", &queued.to_string()));
            })
        }
        other => finish(
            Err(crate::syntax_at(
                1,
                format!(
                    "unknown `apert` subcommand `{}`; expected `open`, `close`, or `status`",
                    sanitize_terminal_strict(other)
                ),
            )),
            op.json,
            |_| {},
        ),
    }
}

pub(crate) fn feint_command(op: &Op, client: &mut Client) -> i32 {
    if let Err(err) = validate_feint_clauses(op) {
        return finish(Err(err), op.json, |_| {});
    }
    if !op.simulate {
        return finish(
            Err(RpcErr::invalid(
                "`feint` requires explicit `--simulate` (`simulating`); live execution is forbidden",
            )),
            op.json,
            |_| {},
        );
    }
    let source_label = op.positionals.first().map(String::as_str).unwrap_or("-");
    let text = if source_label == "-" {
        match read_stdin_to_string(MAX_CLI_FILE_BYTES) {
            Ok(t) => t,
            Err(e) => return finish(Err(e), op.json, |_| {}),
        }
    } else {
        match read_regular_file_to_string(source_label, MAX_CLI_FILE_BYTES) {
            Ok(t) => t,
            Err(e) => return finish(Err(e), op.json, |_| {}),
        }
    };
    let parsed: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            return finish(
                Err(RpcErr::invalid(format!(
                    "invalid foil JSON in `{source_label}`: {e}"
                ))),
                op.json,
                |_| {},
            );
        }
    };
    let mut params = match build_feint_params(op.simulate, parsed) {
        Ok(p) => p,
        Err(e) => return finish(Err(e), op.json, |_| {}),
    };
    if let Some(raw_timeout) = &op.timeout {
        match parse_duration(raw_timeout) {
            Ok(ms) => params["timeout_ms"] = json!(ms),
            Err(e) => return finish(Err(RpcErr::syntax(e)), op.json, |_| {}),
        }
    }
    let res = client.call("feint_run", params);
    finish(res, op.json, |d| {
        println!("{}", format_rubric("FEINT INOCULATION (--simulate ONLY)"));
        println!("{}", format_row("format", &sanitize_terminal_strict(s(d, "format"))));
        println!(
            "{}",
            format_row("mutants_evaluated", &d["mutants_evaluated"].to_string())
        );
        println!(
            "{}",
            format_row("caught_count", &d["caught_count"].to_string())
        );
        println!(
            "{}",
            format_row("lapse_count", &d["lapse_count"].to_string())
        );
    })
}

fn build_feint_params(simulate: bool, parsed: Value) -> Result<Value, RpcErr> {
    if !parsed.is_object() && !parsed.is_array() {
        return Err(RpcErr::invalid(
            "foil JSON must be a JSON object or array",
        ));
    }
    if parsed.get("foils").is_some() && parsed.get("mutants").is_some() {
        return Err(RpcErr::invalid(
            "foil JSON cannot contain both `foils` and `mutants`",
        ));
    }
    if let Some(foils_val) = parsed.get("foils") {
        let Some(foils) = foils_val.as_array() else {
            return Err(RpcErr::invalid("`foils` must be a JSON array"));
        };
        let top_aspect = parsed.get("aspect").filter(|v| !v.is_null()).cloned();
        let top_target = parsed
            .get("target")
            .and_then(Value::as_str)
            .map(str::to_string);
        let enriched: Vec<Value> = foils
            .iter()
            .cloned()
            .map(|mut item| {
                if let Some(obj) = item.as_object_mut() {
                    if obj.get("aspect").is_none_or(Value::is_null) {
                        if let Some(ref a) = top_aspect {
                            obj.insert("aspect".into(), a.clone());
                        }
                    }
                    if obj.get("target_symbol").is_none_or(Value::is_null) {
                        if let Some(ref t) = top_target {
                            obj.insert("target_symbol".into(), json!(t));
                        }
                    }
                }
                item
            })
            .collect();
        Ok(json!({
            "simulate": simulate,
            "mutants": enriched,
        }))
    } else if let Some(mutants_val) = parsed.get("mutants") {
        if !mutants_val.is_array() {
            return Err(RpcErr::invalid("`mutants` must be a JSON array"));
        }
        Ok(json!({
            "simulate": simulate,
            "mutants": mutants_val,
        }))
    } else if parsed.is_array() {
        Ok(json!({
            "simulate": simulate,
            "mutants": parsed,
        }))
    } else {
        Ok(json!({
            "simulate": simulate,
            "foil": parsed,
        }))
    }
}

pub(crate) fn whet_command(op: &Op, client: &mut Client) -> i32 {
    if let Err(err) = validate_whet_clauses(op) {
        return finish(Err(err), op.json, |_| {});
    }
    let Some(lapse_id) = op.positionals.first() else {
        return finish(
            Err(crate::syntax_at(
                1,
                "`whet` needs a lapse ID: whet LAPSE_ID [--repo PATH]",
            )),
            op.json,
            |_| {},
        );
    };
    let mut params = json!({"lapse_id": lapse_id});
    if let Some(repo) = &op.demo_repo {
        params["repo_root"] = json!(repo);
    }
    let res = client.call("whet_lapse", params);
    finish(res, op.json, |d| {
        let verdict_raw = s(&d["temper_report"], "verdict");
        let verdict = sanitize_terminal_strict(verdict_raw);
        let ink = if verdict_raw == "proof" {
            Ink::Verdigris
        } else {
            Ink::Rubric
        };
        println!("{}", format_rubric("WHET SHARPENING PIPELINE (UNACTIVATED)"));
        println!("{}", format_row("lapse_id", &sanitize_terminal_strict(s(d, "lapse_id"))));
        println!("{}", format_row("bane_id", &sanitize_terminal_strict(s(d, "bane_id"))));
        println!("  {:14} {}", paint(Ink::Dim, "verdict"), bold(ink, &verdict));
        println!(
            "{}",
            format_row(
                "activated",
                if d["activated"].as_bool().unwrap_or(false) { "true" } else { "false (owner permit required)" }
            )
        );
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn feint_cli_accepts_simulate_in_both_spellings_and_rejects_omission() {
        for args in [
            vec!["feint", "/work/alice/foil.json", "--simulate", "--timeout", "5s", "--json"],
            vec!["feint", "/work/alice/foil.json", "simulating", "within", "5s", "returning", "json"],
            vec!["inoculate", "/work/alice/foil.json", "--simulate", "--timeout", "5s", "--json"],
        ] {
            let owned: Vec<String> = args.into_iter().map(String::from).collect();
            let op = crate::grammar::parse(&owned).expect("feint --simulate must parse cleanly");
            assert_eq!(op.verb, "feint");
            assert!(op.simulate);
            assert!(op.json);
            assert_eq!(op.timeout.as_deref(), Some("5s"));
        }
        // Without --simulate, grammar parses but feint_command refuses live execution with exit 2.
        let owned: Vec<String> = ["feint", "/work/alice/foil.json", "--json"]
            .into_iter()
            .map(String::from)
            .collect();
        let op = crate::grammar::parse(&owned).unwrap();
        assert_eq!(op.verb, "feint");
        assert!(!op.simulate);
    }

    #[test]
    fn feint_cli_accepts_stdin_and_leyline_foil_v1_envelope_and_rejects_fifo() {
        // 1. No file positional parses cleanly (for piping `leyline foil ... | summonr feint --simulate --json`).
        let piped: Vec<String> = ["feint", "--simulate", "--json"]
            .into_iter()
            .map(String::from)
            .collect();
        let op = crate::grammar::parse(&piped).expect("feint --simulate --json without file must parse");
        assert_eq!(op.verb, "feint");
        assert!(op.simulate);
        assert!(op.positionals.is_empty());

        // 2. build_feint_params unwraps leyline-foil/1 `foils` array and propagates top-level `aspect`.
        let leyline_foil = serde_json::json!({
            "format": "leyline-foil/1",
            "status": "ok",
            "sim": true,
            "target": "src/lib.rs:alpha",
            "aspect": "@aspect sig=[fn:alpha] taint=[] motif=[4a9f04c4]",
            "count": 1,
            "foils": [{
                "foil_id": "foil-01",
                "sim": true,
                "target_symbol": "alpha",
                "mutation_kind": "negate_cond",
                "foil_digest": "0123456789abcdef"
            }]
        });
        let params = super::build_feint_params(true, leyline_foil).unwrap();
        assert_eq!(params["simulate"], true);
        let mutants = params["mutants"].as_array().unwrap();
        assert_eq!(mutants.len(), 1);
        assert_eq!(
            mutants[0]["aspect"],
            "@aspect sig=[fn:alpha] taint=[] motif=[4a9f04c4]"
        );

        // 3. summonr-wave3-diogenes-0013: read_regular_file_to_string rejects a named FIFO
        // immediately with exit 2 without blocking.
        let dir = summonr_test_support::TempDir::new("summonr-cli-fifo");
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("trap.fifo");
        let fifo_c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        let err = super::read_regular_file_to_string(fifo.to_str().unwrap(), super::MAX_CLI_FILE_BYTES)
            .expect_err("FIFO must be rejected immediately without hanging");
        assert_eq!(err.exit, 2, "expected exit 2 for FIFO, got {err:?}");
        assert!(
            err.message.contains("regular file"),
            "unexpected error message: {}",
            err.message
        );
    }

    #[test]
    fn r23_0004_wave3_cli_clauses_inquest_budget_feint_params_and_sanitization() {
        use super::*;

        // Inquest budget must enforce 1..=8.
        assert!(parse_inquest_budget("0").is_err());
        assert!(parse_inquest_budget("9").is_err());
        assert!(parse_inquest_budget(&usize::MAX.to_string()).is_err());
        assert_eq!(parse_inquest_budget("1").unwrap(), 1);
        assert_eq!(parse_inquest_budget("8").unwrap(), 8);

        // build_feint_params rejects conflicting foils+mutants and scalar JSON, and backfills aspect: null.
        assert!(build_feint_params(true, json!({"foils": [], "mutants": []})).is_err());
        assert!(build_feint_params(true, json!(null)).is_err());
        assert!(build_feint_params(true, json!(123)).is_err());
        assert!(build_feint_params(true, json!("raw")).is_err());
        assert!(build_feint_params(true, json!({"foils": "not-array"})).is_err());
        assert!(build_feint_params(true, json!({"mutants": 42})).is_err());

        let with_null_aspect = build_feint_params(
            true,
            json!({
                "aspect": "@aspect sig=[fn:f]",
                "target": "src/a.rs:f",
                "foils": [{"foil_id": "f1", "aspect": null, "target_symbol": null}]
            }),
        )
        .unwrap();
        assert_eq!(
            with_null_aspect["mutants"][0]["aspect"],
            "@aspect sig=[fn:f]"
        );
        assert_eq!(
            with_null_aspect["mutants"][0]["target_symbol"],
            "src/a.rs:f"
        );

        // Clause & extra-positional validation across all 7 Wave 3 handlers.
        let bad_temper = Op { verb: "temper".into(), positionals: vec!["a".into(), "b".into()], ..Op::default() };
        assert!(validate_temper_clauses(&bad_temper).is_err());
        let bad_inquest = Op { verb: "inquest".into(), positionals: vec!["p".into()], wait: true, ..Op::default() };
        assert!(validate_inquest_clauses(&bad_inquest).is_err());
        let bad_brace = Op { verb: "brace".into(), positionals: vec!["f".into()], brief: true, ..Op::default() };
        assert!(validate_brace_clauses(&bad_brace).is_err());
        let bad_repute = Op { verb: "repute".into(), positionals: vec!["s".into()], demo_repo: Some("r".into()), ..Op::default() };
        assert!(validate_repute_clauses(&bad_repute).is_err());
        let bad_apert = Op { verb: "apert".into(), positionals: vec!["status".into()], cloister: Some("c".into()), ..Op::default() };
        assert!(validate_apert_clauses(&bad_apert).is_err());
        let bad_feint = Op { verb: "feint".into(), simulate: true, wait: true, ..Op::default() };
        assert!(validate_feint_clauses(&bad_feint).is_err());
        let bad_whet = Op { verb: "whet".into(), positionals: vec!["l".into(), "extra".into()], ..Op::default() };
        assert!(validate_whet_clauses(&bad_whet).is_err());

        // Terminal sanitization on printed temper rows.
        let lines = format_temper_lines(&json!({
            "candidate_id": "c\x1b[31m1",
            "verdict": "reject\x1b[2J",
            "failing_gate": "g\x1b]52;c;x\x07",
            "witness_id": "w\x1b[32m1"
        }));
        let joined = lines.join("\n");
        assert!(joined.contains("c⟦U+001B⟧[31m1"), "{joined}");
        assert!(joined.contains("reject⟦U+001B⟧[2J"), "{joined}");
        assert!(joined.contains("g⟦U+001B⟧]52;c;x⟦U+0007⟧"), "{joined}");
        assert!(joined.contains("w⟦U+001B⟧[32m1"), "{joined}");
        assert!(!joined.contains('\x07'));
    }
}
