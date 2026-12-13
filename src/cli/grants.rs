//! `summonr allow` (`grant`) and `summonr revoke` CLI handlers.

use crate::cli;
use crate::cli::output::{count, sanitize_terminal_strict};
use crate::grammar::Op;
use crate::rpc;
use crate::theme::{bold, paint, Ink};
use crate::{finish, s, target, Style};
use serde_json::{json, Value};

const DIFF_LINE_LIMIT: usize = 40;

fn clean(text: &str) -> String {
    sanitize_terminal_strict(text)
}

fn format_grant_confirm(d: &Value, style: Style, show_diff: bool) -> String {
    let mut lines = Vec::new();
    let ritual = clean(s(d, "ritual"));
    let hash = clean(s(d, "hash"));
    let version = clean(&d["version"].to_string());
    let pending = d["pending"].as_array().map(Vec::as_slice).unwrap_or_default();
    let confirmed = d["confirmed"].as_array().map_or(0, Vec::len);
    if confirmed == 0 && pending.is_empty() {
        let state = if d["active"] == true { "its grants are active for" } else { "no grants are active for" };
        lines.push(format!("No suspended grants for {ritual}; {state} version {version}."));
        return lines.join("\n");
    }

    let mut diff_lines = Vec::new();
    for diff in d["effect_diff"].as_array().into_iter().flatten() {
        diff_lines.push(format!("Changes since {}", clean(s(diff, "from_hash"))));
        for diagnostic in diff["previous_diagnostics"].as_array().into_iter().flatten() {
            diff_lines.push(format!("  Previous contract: {}", clean(diagnostic.as_str().unwrap_or(""))));
        }
        for (key, marker) in [("removed", "-"), ("added", "+")] {
            for effect in diff[key].as_array().into_iter().flatten() {
                diff_lines.push(format!(
                    "  {marker} {} {} ({})",
                    clean(s(effect, "step")),
                    clean(s(effect, "what")),
                    clean(s(effect, "effect"))
                ));
                for note in effect["notes"].as_array().into_iter().flatten() {
                    diff_lines.push(format!("      {}", clean(note.as_str().unwrap_or(""))));
                }
            }
        }
        for change in diff["definition_diff"].as_array().into_iter().flatten() {
            let kind = s(change, "kind");
            diff_lines.push(format!("  {} {}", clean(kind), clean(s(change, "path"))));
            if kind != "added" {
                diff_lines.push(format!("    - {}", clean(&change["before"].to_string())));
            }
            if kind != "removed" {
                diff_lines.push(format!("    + {}", clean(&change["after"].to_string())));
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
                format!("`summonr grant {ritual} confirm diff`")
            } else {
                format!("`summonr allow {ritual} --confirm --diff`")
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
        lines.push(format!("Review suspended grants for {ritual} at {hash}."));
        for grant in pending {
            lines.push(format!(
                "  {}.{}{}",
                clean(s(grant, "reagent")),
                clean(s(grant, "action")),
                clean(&cli::output::grant_scope(grant))
            ));
        }
        if let Some(command) = d["next"].as_str().or_else(|| d["confirm_command"].as_str()) {
            if style == Style::Keyword {
                lines.push(format!("Keyword spelling: summonr grant {ritual} confirm hash {hash}"));
            }
            lines.push(format!("To approve exactly this version, run: {}", clean(command)));
        }
        lines.push("Review only — nothing approved yet.".to_string());
    } else {
        lines.push(format!(
            "Confirmed {} for {ritual} at {hash}.",
            count(confirmed as u64, "grant", "grants")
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

fn format_grant_list(d: &Value) -> String {
    let mut lines = Vec::new();
    let grants = d["grants"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut bindings = std::collections::BTreeMap::<_, Vec<_>>::new();
    for grant in grants {
        bindings.entry((s(grant, "ritual"), s(grant, "hash"))).or_default().push(grant);
    }
    let mut previous = None;
    for ((ritual, hash), rows) in bindings {
        if previous != Some(ritual) {
            lines.push(clean(ritual));
            let names: Vec<_> = rows[0]["familiars"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(clean)
                .collect();
            if !names.is_empty() {
                lines.push(format!("  Familiars allowed to invoke: {}", names.join(", ")));
            }
            previous = Some(ritual);
        }
        let hash_short = if hash.is_empty() {
            "unknown".to_string()
        } else {
            clean(hash.get(..12).unwrap_or(hash))
        };
        let state = if rows[0]["suspended"] == true { "suspended for the latest version" } else { "active" };
        lines.push(format!("  {hash_short} · {state}"));
        let tools: Vec<_> = rows
            .iter()
            .map(|grant| format!("{}.{}", clean(s(grant, "reagent")), clean(s(grant, "action"))))
            .collect();
        let width = tools.iter().map(String::len).max().unwrap_or(0);
        for (tool, grant) in tools.iter().zip(rows) {
            let scope = clean(&cli::output::grant_scope(grant));
            if scope.is_empty() {
                lines.push(format!("    {tool}"));
            } else {
                lines.push(format!("    {tool:<width$}{scope}"));
            }
        }
    }
    if grants.is_empty() {
        lines.push("No standing grants.".to_string());
    }
    lines.join("\n")
}

pub(crate) fn grant_list_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
    let res = client.call("grant_list", json!({"ritual": op.positionals.get(1)}));
    finish(res, json_out, |d| {
        println!("{}", format_grant_list(d));
    })
}

fn format_grant_check(d: &Value) -> String {
    let mut lines = Vec::new();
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
        let ritual_name = clean(s(r, "ritual"));
        let version = clean(&r["version"].to_string());
        lines.push(format!("{} v{} {}", bold(Ink::Bone, &ritual_name), version, state));
        if let Some(by) = r["called_by"].as_str() {
            for m in list(&r["under_caller"]["missing"]) {
                lines.push(format!(
                    "  {} {}",
                    clean(m.as_str().unwrap_or("")),
                    paint(Ink::Dim, "is not covered by what its caller holds")
                ));
            }
            for m in list(&r["under_caller"]["depends_on_inputs"]) {
                lines.push(format!(
                    "  {} {}",
                    clean(m.as_str().unwrap_or("")),
                    paint(Ink::Dim, "is covered or not depending on the inputs; check with --arg")
                ));
            }
            if !missing.is_empty() || !depends.is_empty() {
                lines.push(format!(
                    "  {}",
                    paint(
                        Ink::Dim,
                        &format!("called by {}; its own grants matter only if invoked directly", clean(by))
                    )
                ));
            }
            continue;
        }
        let grant_commands = list(&r["grant_commands"]);
        for (i, m) in missing.iter().enumerate() {
            lines.push(format!("  {}", clean(m.as_str().unwrap_or(""))));
            if let Some(cmd) = grant_commands.get(i).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                lines.push(format!("    {}", paint(Ink::Dim, &clean(cmd))));
            }
        }
        for m in &depends {
            lines.push(format!(
                "  {} {}",
                clean(m.as_str().unwrap_or("")),
                paint(Ink::Dim, "is scoped by an input; granted for some inputs only. Check with --arg")
            ));
        }
    }
    if d["ready"] == true {
        lines.push("Ready: every ritual that can be invoked has the authority it declares.".to_string());
    } else if d["depends_on_inputs"] == true {
        lines.push("Not known: whether the grants cover the run depends on its inputs. Check with --arg k=v.".to_string());
    }
    lines.join("\n")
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
        println!("{}", format_grant_check(d));
    })
}

fn format_grant_or_revoke(verb: &str, d: &Value) -> String {
    let mut lines = Vec::new();
    let (key, word) = if verb == "grant" {
        ("granted", "Granted")
    } else {
        ("revoked", "Revoked")
    };
    let ritual = clean(s(d, "ritual"));
    let items = d[key].as_array().map(Vec::as_slice).unwrap_or_default();
    if items.is_empty() {
        lines.push("Nothing matched.".to_string());
    }
    for g in items {
        lines.push(format!(
            "{word} {ritual} {}.{}{}",
            clean(s(g, "reagent")),
            clean(s(g, "action")),
            paint(Ink::Dim, &clean(&cli::output::grant_scope(g)))
        ));
    }
    if verb == "grant" && items.iter().any(|g| g["hold"].as_str() == Some("always")) {
        lines.push(format!(
            "  {}",
            paint(
                Ink::Dim,
                &format!("lower with: summonr allow {ritual} … --hold never (needs presence)")
            )
        ));
    }
    if let Some(open) = d["open_target_steps"].as_array().filter(|a| !a.is_empty()) {
        let list: Vec<_> = open.iter().filter_map(Value::as_str).map(clean).collect();
        lines.push(format!(
            "  {}",
            paint(
                Ink::Gold,
                &format!("warning: unwarded write targets (open_target: true) on step(s): {}", list.join(", "))
            )
        ));
    }
    lines.join("\n")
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
        println!("{}", format_grant_or_revoke(&op.verb, d));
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

    #[test]
    fn r21_0006_grants_cli_sanitizes_terminal_and_never_truncates_missing_grants() {
        let evil = "bad\x1b[1A\x1b[2K\u{202E}spoof";

        // 1. format_grant_confirm sanitizes ritual, hash, diagnostics, effects, notes, and definition_diff.
        let confirm_val = json!({
            "ritual": evil,
            "hash": evil,
            "version": 1,
            "pending": [{"reagent": evil, "action": evil, "on": {}, "into": {}}],
            "confirmed": [],
            "next": evil,
            "effect_diff": [{
                "from_hash": evil,
                "previous_diagnostics": [evil],
                "removed": [],
                "added": [{"step": evil, "what": evil, "effect": evil, "notes": [evil]}],
                "definition_diff": [{"kind": "changed", "path": evil, "before": evil, "after": evil}],
            }],
        });
        let confirm_out = format_grant_confirm(&confirm_val, Style::Flag, true);
        assert!(!confirm_out.contains('\x1b'), "raw ESC leaked in grant_confirm: {confirm_out:?}");
        assert!(!confirm_out.contains('\u{202E}'), "raw RLO leaked in grant_confirm: {confirm_out:?}");

        // 2. format_grant_list sanitizes ritual, familiars, hash, reagent/action, and scope.
        let list_val = json!({
            "grants": [{
                "ritual": evil,
                "hash": evil,
                "suspended": false,
                "familiars": [evil],
                "reagent": evil,
                "action": evil,
                "on": {"path": evil},
                "into": {},
            }]
        });
        let list_out = format_grant_list(&list_val);
        assert!(!list_out.contains('\x1b'), "raw ESC leaked in grant_list: {list_out:?}");
        assert!(!list_out.contains('\u{202E}'), "raw RLO leaked in grant_list: {list_out:?}");

        // 3. format_grant_check sanitizes all fields AND never truncates missing grants via .zip().
        let check_val = json!({
            "ready": false,
            "rituals": [{
                "ritual": evil,
                "version": 1,
                "missing": ["file.read_text", "file.write_text", "git.commit"],
                "grant_commands": ["summonr allow r --from file --only read_text"],
                "depends_on_inputs": [evil],
            }]
        });
        let check_out = format_grant_check(&check_val);
        assert!(check_out.contains("file.read_text"), "{check_out}");
        assert!(check_out.contains("file.write_text"), "second missing grant truncated: {check_out}");
        assert!(check_out.contains("git.commit"), "third missing grant truncated: {check_out}");
        assert!(!check_out.contains('\u{202E}'), "raw RLO leaked in grant_check: {check_out:?}");
        assert!(!check_out.contains("\x1b[1A"), "raw CSI cursor-up leaked in grant_check: {check_out:?}");

        // 4. format_grant_or_revoke sanitizes ritual, reagent/action, scope, and open_target_steps.
        let grant_val = json!({
            "ritual": evil,
            "granted": [{"reagent": evil, "action": evil, "hold": "always", "on": {}, "into": {}}],
            "open_target_steps": [evil],
        });
        let grant_out = format_grant_or_revoke("grant", &grant_val);
        assert!(!grant_out.contains('\u{202E}'), "raw RLO leaked in grant_or_revoke: {grant_out:?}");
        assert!(!grant_out.contains("\x1b[1A"), "raw CSI cursor-up leaked in grant_or_revoke: {grant_out:?}");
    }
}
