//! `summonr allow` (`grant`) and `summonr revoke` CLI handlers.

use crate::cli;
use crate::cli::output::count;
use crate::grammar::Op;
use crate::rpc;
use crate::theme::{bold, paint, Ink};
use crate::{finish, s, target, Style};
use serde_json::{json, Value};

const DIFF_LINE_LIMIT: usize = 40;

fn format_grant_confirm(d: &Value, style: Style, show_diff: bool) -> String {
    let mut lines = Vec::new();
    let pending = d["pending"].as_array().map(Vec::as_slice).unwrap_or_default();
    let confirmed = d["confirmed"].as_array().map_or(0, Vec::len);
    if confirmed == 0 && pending.is_empty() {
        let state = if d["active"] == true { "its grants are active for" } else { "no grants are active for" };
        lines.push(format!("No suspended grants for {}; {state} version {}.", s(d, "ritual"), d["version"]));
        return lines.join("\n");
    }

    let mut diff_lines = Vec::new();
    for diff in d["effect_diff"].as_array().into_iter().flatten() {
        diff_lines.push(format!("Changes since {}", s(diff, "from_hash")));
        for diagnostic in diff["previous_diagnostics"].as_array().into_iter().flatten() {
            diff_lines.push(format!("  Previous contract: {}", diagnostic.as_str().unwrap_or("")));
        }
        for (key, marker) in [("removed", "-"), ("added", "+")] {
            for effect in diff[key].as_array().into_iter().flatten() {
                diff_lines.push(format!("  {marker} {} {} ({})", s(effect, "step"), s(effect, "what"), s(effect, "effect")));
                for note in effect["notes"].as_array().into_iter().flatten() {
                    diff_lines.push(format!("      {}", note.as_str().unwrap_or("")));
                }
            }
        }
        for change in diff["definition_diff"].as_array().into_iter().flatten() {
            diff_lines.push(format!("  {} {}", s(change, "kind"), s(change, "path")));
            if s(change, "kind") != "added" {
                diff_lines.push(format!("    - {}", change["before"]));
            }
            if s(change, "kind") != "removed" {
                diff_lines.push(format!("    + {}", change["after"]));
            }
        }
        if diff["removed"].as_array().is_some_and(Vec::is_empty)
            && diff["added"].as_array().is_some_and(Vec::is_empty)
            && diff["definition_diff"].as_array().is_some_and(Vec::is_empty)
            && diff["previous_diagnostics"].as_array().is_some_and(Vec::is_empty)
        {
            diff_lines.push("  No changes.".to_string());
        }
    }

    if !diff_lines.is_empty() {
        if show_diff || diff_lines.len() <= DIFF_LINE_LIMIT {
            lines.extend(diff_lines);
        } else if confirmed == 0 {
            let how = if style == Style::Keyword {
                format!("`summonr grant {} confirm diff`", s(d, "ritual"))
            } else {
                format!("`summonr allow {} --confirm --diff`", s(d, "ritual"))
            };
            lines.push(format!(
                "Definition diff omitted ({} lines; run {how} to show it).",
                diff_lines.len()
            ));
        } else {
            let flag = if style == Style::Keyword { "`diff`" } else { "`--diff`" };
            lines.push(format!(
                "Definition diff omitted ({} lines; pass {flag} before or during confirmation to show it).",
                diff_lines.len()
            ));
        }
    }

    if confirmed == 0 {
        lines.push(format!("Review suspended grants for {} at {}.", s(d, "ritual"), s(d, "hash")));
        for grant in pending {
            lines.push(format!("  {}.{}{}", s(grant, "reagent"), s(grant, "action"), cli::output::grant_scope(grant)));
        }
        if let Some(command) = d["next"].as_str().or_else(|| d["confirm_command"].as_str()) {
            if style == Style::Keyword {
                lines.push(format!("Keyword spelling: summonr grant {} confirm hash {}", s(d, "ritual"), s(d, "hash")));
            }
            lines.push(format!("To approve exactly this version, run: {command}"));
        }
        lines.push("Review only — nothing approved yet.".to_string());
    } else {
        lines.push(format!(
            "Confirmed {} for {} at {}.",
            count(confirmed as u64, "grant", "grants"),
            s(d, "ritual"),
            s(d, "hash")
        ));
    }
    lines.join("\n")
}

pub(crate) fn grant_confirm_command(op: &Op, style: Style, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
    let res = target(op, "a ritual name").and_then(|name| {
        client.call("grant_confirm", json!({"ritual": name, "expected_hash": op.expected_hash}))
    });
    finish(res, json_out, |d| {
        println!("{}", format_grant_confirm(d, style, op.diff));
    })
}

pub(crate) fn grant_list_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let res = client.call("grant_list", json!({"ritual": op.positionals.get(1)}));
            finish(res, json_out, |d| {
                let grants = d["grants"].as_array().map(Vec::as_slice).unwrap_or_default();
                let mut bindings = std::collections::BTreeMap::<_, Vec<_>>::new();
                for grant in grants {
                    bindings.entry((s(grant, "ritual"), s(grant, "hash"))).or_default().push(grant);
                }
                let mut previous = None;
                for ((ritual, hash), rows) in bindings {
                    if previous != Some(ritual) {
                        println!("{ritual}");
                        let names: Vec<_> = rows[0]["familiars"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                        if !names.is_empty() {
                            println!("  Familiars allowed to invoke: {}", names.join(", "));
                        }
                        previous = Some(ritual);
                    }
                    let hash = if hash.is_empty() { "unknown" } else { hash.get(..12).unwrap_or(hash) };
                    let state = if rows[0]["suspended"] == true { "suspended for the latest version" } else { "active" };
                    println!("  {hash} · {state}");
                    let tools: Vec<_> = rows.iter().map(|grant| format!("{}.{}", s(grant, "reagent"), s(grant, "action"))).collect();
                    let width = tools.iter().map(String::len).max().unwrap_or(0);
                    for (tool, grant) in tools.iter().zip(rows) {
                        let scope = cli::output::grant_scope(grant);
                        if scope.is_empty() {
                            println!("    {tool}");
                        } else {
                            println!("    {tool:<width$}{scope}");
                        }
                    }
                }
                if grants.is_empty() {
                    println!("No standing grants.");
                }
            })
}

pub(crate) fn grant_check_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let ritual = op.positionals.get(1).cloned();
            let args: serde_json::Map<String, Value> = op
                .args
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect();
            let res = client.call("grant_check", json!({"ritual": ritual, "args": args}));
            finish(res, json_out, |d| {
                let list = |v: &Value| v.as_array().map(Vec::as_slice).unwrap_or_default().to_vec();
                for r in d["rituals"].as_array().into_iter().flatten() {
                    let missing = list(&r["missing"]);
                    let depends = list(&r["depends_on_inputs"]);
                    let state = match r["called_by"].as_str() {
                        Some(_) => {
                            let under_missing = list(&r["under_caller"]["missing"]);
                            let under_depends = list(&r["under_caller"]["depends_on_inputs"]);
                            if !under_missing.is_empty() {
                                paint(Ink::Rubric, "missing under its caller's grants")
                            } else if !under_depends.is_empty() {
                                paint(Ink::Dim, "under its caller's grants: depends on inputs")
                            } else {
                                paint(Ink::Verdigris, "covered by its caller's grants")
                            }
                        }
                        None if !missing.is_empty() => paint(Ink::Rubric, "missing"),
                        None if !depends.is_empty() => paint(Ink::Dim, "depends on inputs"),
                        None => paint(Ink::Verdigris, "granted"),
                    };
                    println!("{} v{} {}", bold(Ink::Bone, s(r, "ritual")), r["version"], state);
                    if let Some(by) = r["called_by"].as_str() {
                        for m in list(&r["under_caller"]["missing"]) {
                            println!("  {} {}", m.as_str().unwrap_or(""), paint(Ink::Dim, "is not covered by what its caller holds"));
                        }
                        for m in list(&r["under_caller"]["depends_on_inputs"]) {
                            println!("  {} {}", m.as_str().unwrap_or(""), paint(Ink::Dim, "is covered or not depending on the inputs; check with --arg"));
                        }
                        if !missing.is_empty() || !depends.is_empty() {
                            println!("  {}", paint(Ink::Dim, &format!("called by {by}; its own grants matter only if invoked directly")));
                        }
                        continue;
                    }
                    for (m, c) in missing.iter().zip(list(&r["grant_commands"])) {
                        println!("  {}", m.as_str().unwrap_or(""));
                        println!("    {}", paint(Ink::Dim, c.as_str().unwrap_or("")));
                    }
                    for m in &depends {
                        println!("  {} {}", m.as_str().unwrap_or(""), paint(Ink::Dim, "is scoped by an input; granted for some inputs only. Check with --arg"));
                    }
                }
                if d["ready"] == true {
                    println!("Ready: every ritual that can be invoked has the authority it declares.");
                } else if d["depends_on_inputs"] == true {
                    println!("Not known: whether the grants cover the run depends on its inputs. Check with --arg k=v.");
                }
            })
}

pub(crate) fn grant_or_revoke_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
            let res = target(op, "a ritual name").and_then(|name| {
                let mut body = json!({"ritual": name, "scopes": op.scopes, "on": op.on, "into": op.into, "expected_hash": op.expected_hash});
                if op.verb == "grant" && op.confirm {
                    body["confirm"] = json!(true);
                }
                if op.verb == "grant" {
                    if let Some(hold) = op.hold {
                        body["hold"] = json!(hold);
                    }
                    if let Some(open) = op.open_targets {
                        body["open_targets"] = json!(open);
                    }
                }
                client.call(&op.verb, body)
            });
            finish(res, json_out, |d| {
                let (key, word) = if op.verb == "grant" {
                    ("granted", "Granted")
                } else {
                    ("revoked", "Revoked")
                };
                let items = d[key].as_array().map(Vec::as_slice).unwrap_or_default();
                if items.is_empty() {
                    println!("Nothing matched.");
                }
                for g in items {
                    println!(
                        "{word} {} {}.{}{}",
                        s(d, "ritual"),
                        s(g, "reagent"),
                        s(g, "action"),
                        paint(Ink::Dim, &cli::output::grant_scope(g))
                    );
                }
                if op.verb == "grant" && items.iter().any(|g| g["hold"].as_str() == Some("always")) {
                    println!(
                        "  {}",
                        paint(
                            Ink::Dim,
                            &format!("lower with: summonr allow {} … --hold never (needs presence)", s(d, "ritual"))
                        )
                    );
                }
                if let Some(open) = d["open_target_steps"].as_array().filter(|a| !a.is_empty()) {
                    let list: Vec<_> = open.iter().filter_map(Value::as_str).collect();
                    println!(
                        "  {}",
                        paint(
                            Ink::Gold,
                            &format!("warning: unwarded write targets (open_target: true) on step(s): {}", list.join(", "))
                        )
                    );
                }
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_diff(n_changes: usize) -> Value {
        let changes: Vec<Value> = (0..n_changes)
            .map(|i| json!({"kind": "changed", "path": format!("steps.{i}.prompt"), "before": "old", "after": "new"}))
            .collect();
        json!([{
            "from_hash": "aaaa1111",
            "previous_diagnostics": [],
            "removed": [],
            "added": [],
            "definition_diff": changes,
        }])
    }

    #[test]
    fn confirm_puts_outcome_line_last_and_hides_long_diff_unless_requested() {
        // Short diff: printed above the outcome line.
        let short = json!({
            "ritual": "tidy",
            "hash": "bbbb2222",
            "version": 2,
            "pending": [],
            "confirmed": [{"reagent": "file", "action": "read_text"}],
            "effect_diff": sample_diff(3),
        });
        let out = format_grant_confirm(&short, Style::Flag, false);
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[0].starts_with("Changes since aaaa1111"), "{out}");
        assert_eq!(lines.last().copied(), Some("Confirmed 1 grant for tidy at bbbb2222."), "{out}");

        // Long diff (> 40 lines) after confirmation: omitted by default without suggesting
        // a non-working re-run of `--confirm --diff`, and outcome is still last.
        let long = json!({
            "ritual": "tidy",
            "hash": "bbbb2222",
            "version": 2,
            "pending": [],
            "confirmed": [{"reagent": "file", "action": "read_text"}],
            "effect_diff": sample_diff(20),
        });
        let compact = format_grant_confirm(&long, Style::Flag, false);
        let compact_lines: Vec<&str> = compact.lines().collect();
        assert!(compact.contains("Definition diff omitted"), "{compact}");
        assert!(compact.contains("`--diff`"), "{compact}");
        assert!(!compact.contains("run `summonr allow tidy --confirm --diff`"), "{compact}");
        assert_eq!(compact_lines.last().copied(), Some("Confirmed 1 grant for tidy at bbbb2222."), "{compact}");

        // Long diff in review mode (confirmed == 0): DOES suggest running `--confirm --diff`.
        let long_review = json!({
            "ritual": "tidy",
            "hash": "bbbb2222",
            "version": 2,
            "pending": [{"reagent": "file", "action": "read_text", "on": {}, "into": {}}],
            "confirmed": [],
            "effect_diff": sample_diff(20),
            "next": "summonr allow tidy --confirm --hash bbbb2222",
        });
        let rev_compact = format_grant_confirm(&long_review, Style::Flag, false);
        assert!(rev_compact.contains("run `summonr allow tidy --confirm --diff`"), "{rev_compact}");
        assert_eq!(rev_compact.lines().last(), Some("Review only — nothing approved yet."), "{rev_compact}");

        // With --diff: full diff is shown, and outcome is STILL last.
        let full = format_grant_confirm(&long, Style::Flag, true);
        let full_lines: Vec<&str> = full.lines().collect();
        assert!(full_lines.len() > DIFF_LINE_LIMIT, "{full}");
        assert!(full_lines[0].starts_with("Changes since aaaa1111"), "{full}");
        assert_eq!(full_lines.last().copied(), Some("Confirmed 1 grant for tidy at bbbb2222."), "{full}");

        // Review mode (confirmed == 0): outcome line is also last, after the diff.
        let review = json!({
            "ritual": "tidy",
            "hash": "bbbb2222",
            "version": 2,
            "pending": [{"reagent": "file", "action": "read_text", "on": {}, "into": {}}],
            "confirmed": [],
            "effect_diff": sample_diff(2),
            "next": "summonr allow tidy --confirm --hash bbbb2222",
        });
        let rev_out = format_grant_confirm(&review, Style::Keyword, false);
        let rev_lines: Vec<&str> = rev_out.lines().collect();
        assert!(rev_lines[0].starts_with("Changes since aaaa1111"), "{rev_out}");
        assert_eq!(rev_lines.last().copied(), Some("Review only — nothing approved yet."), "{rev_out}");
    }
}
