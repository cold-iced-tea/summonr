//! `summonr inscribe`, `summonr efface` and `summonr grimoire` CLI handlers.

use crate::cli;
use crate::cli::output::{count, sanitize_terminal, sanitize_terminal_strict};
use crate::grammar::Op;
use crate::rpc;
use crate::theme::{bold, paint, Ink};
use crate::util::fmt_ago;
use crate::{cwd, effects, finish, print_warnings, row, rubric, s, syntax_at, target};
use serde_json::{json, Value};

/// Check whether a single RFC-6902-style `definition_diff` path touches
/// authority-relevant ritual sections (`requires`, model/prompt/system,
/// step arguments/operations/child calls/holds/scopes, inputs, bindings, mana,
/// or finally blocks). Fails closed if the path is missing or touches any
/// sensitive segment.
fn diff_entry_requires_manual_confirm(entry: &Value) -> bool {
    let Some(path) = entry.get("path").and_then(Value::as_str) else {
        return true;
    };
    if path.is_empty() || path == "/" {
        return true;
    }
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let Some(&first) = segments.first() else {
        return true;
    };
    if matches!(
        first,
        "requires" | "inputs" | "bindings" | "mana" | "model" | "finally" | "reagents"
    ) {
        return true;
    }
    segments.iter().any(|seg| {
        matches!(
            *seg,
            "requires"
                | "model"
                | "prompt"
                | "system"
                | "messages"
                | "arguments"
                | "args"
                | "operation"
                | "op"
                | "ritual"
                | "call"
                | "hold"
                | "on"
                | "into"
                | "bindings"
                | "inputs"
                | "mana"
                | "reagents"
        )
    })
}

/// Fail-closed check for whether `inscribe --replace --confirm` may
/// auto-confirm pending standing grants based on the `grant_confirm` preview.
pub(crate) fn preview_safe_to_auto_confirm(preview: &Value, expected_hash: &str) -> bool {
    if expected_hash.is_empty() || preview["hash"].as_str() != Some(expected_hash) {
        return false;
    }
    let has_pending = preview["pending"].as_array().is_some_and(|a| !a.is_empty());
    if !has_pending {
        return false;
    }
    let has_open_targets = preview["open_target_steps"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    if has_open_targets {
        return false;
    }
    let Some(diffs) = preview["effect_diff"].as_array() else {
        return false;
    };
    if diffs.is_empty() {
        return false;
    }
    diffs.iter().all(|diff| {
        let no_added_effects = diff["added"].as_array().is_some_and(Vec::is_empty);
        let no_prev_diags = diff["previous_diagnostics"]
            .as_array()
            .is_some_and(Vec::is_empty);
        let safe_def_diff = diff["definition_diff"]
            .as_array()
            .is_some_and(|entries| !entries.iter().any(diff_entry_requires_manual_confirm));
        no_added_effects && no_prev_diags && safe_def_diff
    })
}

fn try_auto_confirm_entry(d: &mut Value, client: &mut rpc::Client) {
    if d["unchanged"] == true {
        return;
    }
    let ritual_name = s(d, "ritual").to_string();
    let hash = s(d, "hash").to_string();
    if ritual_name.is_empty() || hash.is_empty() {
        return;
    }
    // The save is done by now. A confirmation that fails
    // must not hide what the save reported.
    if let Err(e) = (|| -> Result<(), rpc::RpcErr> {
        let preview = client.call("grant_confirm", json!({"ritual": ritual_name}))?;
        let has_pending = preview["pending"].as_array().is_some_and(|a| !a.is_empty());
        if preview_safe_to_auto_confirm(&preview, &hash) {
            let confirmed = client.call(
                "grant_confirm",
                json!({"ritual": ritual_name, "expected_hash": hash}),
            )?;
            d["grants_confirmed"] = confirmed["confirmed"].clone();
        } else if has_pending {
            d["grants_pending_confirm"] = preview["confirm_command"].clone();
        }
        Ok(())
    })() {
        d["grants_confirm_error"] = json!(e.message);
    }
}

pub(crate) fn inscribe_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
    if op.confirm && !op.replace {
        return finish(
            Err(crate::RpcErr::syntax(
                "`--confirm` on `save`/`inscribe` requires `--replace`",
            )),
            json_out,
            |_| {},
        );
    }
    let res = if let Some(sess) = &op.session {
        target(op, "a ritual name").and_then(|ritual| {
            client.call(
                "session_inscribe",
                json!({"session": sess, "ritual": ritual, "replace": op.replace}),
            )
        })
    } else {
        target(op, "a ritual file").and_then(|path| {
            client.call(
                "inscribe",
                json!({"path": path, "cwd": cwd(), "name": op.name, "replace": op.replace}),
            )
        })
    }
    .map(|mut d| {
        if op.replace && op.confirm {
            if let Some(all) = d.get_mut("inscribed").and_then(Value::as_array_mut) {
                for entry in all {
                    try_auto_confirm_entry(entry, client);
                }
            } else {
                try_auto_confirm_entry(&mut d, client);
            }
        }
        d
    });
    crate::cli::output::finish_with_exit(
        res,
        json_out,
        // Saved, but the confirmation asked for did not happen.
        |d| {
            let single_err = !d["grants_confirm_error"].is_null();
            let dir_err = d["inscribed"]
                .as_array()
                .is_some_and(|all| all.iter().any(|r| !r["grants_confirm_error"].is_null()));
            i32::from(single_err || dir_err)
        },
        |d| match d["inscribed"].as_array() {
            // A directory, children first.
            Some(all) => {
                for r in all {
                    let state = if r["unchanged"] == true {
                        "unchanged"
                    } else {
                        "inscribed"
                    };
                    println!(
                        "  {} v{} {}",
                        bold(Ink::Bone, &sanitize_terminal_strict(s(r, "ritual"))),
                        r["version"],
                        paint(Ink::Dim, state)
                    );
                    if let Some(confirmed) =
                        r["grants_confirmed"].as_array().filter(|a| !a.is_empty())
                    {
                        row(
                            "grants",
                            &format!(
                                "{} auto-confirmed (no new authority)",
                                count(confirmed.len() as u64, "grant", "grants")
                            ),
                        );
                    } else if let Some(cmd) = r["grants_pending_confirm"].as_str() {
                        row(
                            "grants",
                            &format!(
                                "authority changed; confirm with `{}`",
                                sanitize_terminal_strict(cmd)
                            ),
                        );
                    }
                    if let Some(why) = r["grants_confirm_error"].as_str() {
                        row(
                            "grants",
                            &format!(
                                "saved; the confirmation did not complete ({}). See what is in force with `summonr allow list {}`",
                                sanitize_terminal(why),
                                sanitize_terminal_strict(s(r, "ritual"))
                            ),
                        );
                    }
                    print_warnings(&r["warnings"]);
                }
                println!(
                    "{} from {}, in dependency order.",
                    count(all.len() as u64, "ritual", "rituals"),
                    sanitize_terminal_strict(s(d, "directory"))
                );
            }
            None => {
                if d["unchanged"] == true {
                    println!(
                        "{} is already inscribed as version {} with these exact contents.",
                        sanitize_terminal_strict(s(d, "ritual")),
                        d["version"]
                    );
                } else {
                    println!(
                        "Inscribed {} as version {}.",
                        bold(Ink::Bone, &sanitize_terminal_strict(s(d, "ritual"))),
                        d["version"]
                    );
                }
                row("hash", &sanitize_terminal_strict(s(d, "hash")));
                if let Some(confirmed) = d["grants_confirmed"].as_array().filter(|a| !a.is_empty()) {
                    row(
                        "grants",
                        &format!(
                            "{} auto-confirmed (no new authority)",
                            count(confirmed.len() as u64, "grant", "grants")
                        ),
                    );
                } else if let Some(cmd) = d["grants_pending_confirm"].as_str() {
                    row(
                        "grants",
                        &format!(
                            "authority changed; confirm with `{}`",
                            sanitize_terminal_strict(cmd)
                        ),
                    );
                }
                if let Some(why) = d["grants_confirm_error"].as_str() {
                    row(
                        "grants",
                        &format!(
                            "saved; the confirmation did not complete ({}). See what is in force with `summonr allow list {}`",
                            sanitize_terminal(why),
                            sanitize_terminal_strict(s(d, "ritual"))
                        ),
                    );
                }
                effects(&d["effects"]);
                print_warnings(&d["warnings"]);
            }
        },
    )
}

/// `summonr efface NAME [version N]` (`unsave`): remove saved versions.
pub(crate) fn efface_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let res = target(op, "a ritual name").and_then(|name| {
        client.call("ritual_remove", json!({"name": name, "version": op.version}))
    });
    finish(res, op.json, |d| {
        let versions: Vec<String> = d["removed"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| format!("v{}", r["version"]))
            .collect();
        println!("Effaced {} {}.", bold(Ink::Bone, s(d, "ritual")), versions.join(", "));
        match d["latest"].as_u64() {
            Some(v) => row("latest", &format!("v{v}")),
            None => row("latest", "none; no version remains saved"),
        }
        let grants = d["grants_removed"].as_array().map_or(0, Vec::len);
        if grants > 0 {
            row("grants", &format!("{} withdrawn", count(grants as u64, "grant", "grants")));
        }
        let familiars: Vec<&str> = d["familiars"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).collect();
        if !familiars.is_empty() {
            row("familiars", &format!("no longer allowed: {}", familiars.join(", ")));
        }
        println!("{}", paint(Ink::Dim, "Past runs keep their records and epitaphs."));
        print_warnings(&d["warnings"]);
    })
}

pub(crate) fn grimoire_command(op: &Op, client: &mut rpc::Client) -> i32 {
    let json_out = op.json;
    match op.positionals.first().map(String::as_str) {
            Some("read") => {
                let res = op
                    .positionals
                    .get(1)
                    .cloned()
                    .ok_or_else(|| syntax_at(1, "name the ritual: grimoire read NAME"))
                    .and_then(|name| {
                        match client.call("ritual_read", json!({"name": name, "version": op.version})) {
                            Ok(v) => Ok(v),
                            Err(e) if e.code == "not_authorized" && op.version.is_none() => {
                                client.call("contract", json!({"name": name}))
                            }
                            Err(e) => Err(e),
                        }
                    });
                finish(res, json_out, |d| {
                    rubric(&format!("{} · version {}", s(d, "ritual"), d["version"]));
                    row("hash", s(d, "hash"));
                    if d["definition"].is_null() {
                        println!(
                            "{}",
                            serde_yaml::to_string(d).unwrap_or_default()
                        );
                        return;
                    }
                    let grants = d["grants"].as_array().map(Vec::as_slice).unwrap_or_default();
                    if grants.is_empty() {
                        row("grants", "none");
                    }
                    for g in grants {
                        row("grant", &format!("{}.{}{}", s(g, "reagent"), s(g, "action"), cli::output::grant_scope(g)));
                    }
                    match d["baseline"].as_object() {
                        Some(b) => row(
                            "baseline",
                            &format!(
                                "{} · accuracy {:.0}% over {} · recorded {}",
                                b["set"].as_str().unwrap_or(""),
                                b["account"]["accuracy"].as_f64().unwrap_or(0.0) * 100.0,
                                count(b["account"]["cases"].as_u64().unwrap_or(0), "case", "cases"),
                                fmt_ago(b["created"].as_i64().unwrap_or(0))
                            ),
                        ),
                        None => row("baseline", "none recorded"),
                    }
                    print_warnings(&d["warnings"]);
                    println!(
                        "{}",
                        serde_yaml::to_string(&d["definition"]).unwrap_or_default()
                    );
                })
            }
            Some(other) => finish(
                Err(syntax_at(1, format!(
                    "unknown grimoire operation `{other}`; try `grimoire` or `grimoire read NAME`"
                ))),
                json_out,
                |_| {},
            ),
            None => finish(client.call("rituals", json!({})), json_out, |d| {
                let rows = d.as_array().map(Vec::as_slice).unwrap_or_default();
                if rows.is_empty() {
                    println!("{}", paint(Ink::Dim, "The grimoire is empty. To inscribe a ritual, run `summonr inscribe ./ritual.yaml`."));
                }
                for r in rows {
                    println!(
                        "{} {} {}",
                        bold(Ink::Bone, &format!("{:<22}", sanitize_terminal_strict(s(r, "ritual")))),
                        paint(Ink::Gold, &format!("v{}", r["version"])),
                        paint(
                            Ink::Dim,
                            &format!(
                                "{}{} · saved {}",
                                sanitize_terminal_strict(r["model"].as_str().unwrap_or("no model of its own")),
                                if r["baseline"] == true {
                                    " · baseline recorded"
                                } else {
                                    ""
                                },
                                fmt_ago(r["saved"].as_i64().unwrap_or(0))
                            )
                        )
                    );
                    if !s(r, "description").is_empty() {
                        println!("  {}", paint(Ink::Dim, &sanitize_terminal(s(r, "description"))));
                    }
                }
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_preview(hash: &str, def_diff: Value, prev_diags: Value) -> Value {
        json!({
            "ritual": "demo",
            "hash": hash,
            "pending": [{"id": "g-1"}],
            "open_target_steps": [],
            "effect_diff": [{
                "from_hash": "sha256:old",
                "removed": [],
                "added": [],
                "definition_diff": def_diff,
                "previous_diagnostics": prev_diags,
            }],
            "confirm_command": "summonr allow demo --confirm --hash sha256:new"
        })
    }

    #[test]
    fn r24_0003_rejects_auto_confirm_on_requires_prompt_args_diags_and_hash_mismatch() {
        // Pure metadata change is safe to auto-confirm when hash matches.
        let safe = base_preview(
            "sha256:new",
            json!([{"path": "/description", "before": "old", "after": "new", "kind": "changed"}]),
            json!([]),
        );
        assert!(preview_safe_to_auto_confirm(&safe, "sha256:new"));

        // Mismatched hash must fail closed.
        assert!(!preview_safe_to_auto_confirm(&safe, "sha256:other"));

        // Adding or widening declared `requires` must fail closed.
        let req_added = base_preview(
            "sha256:new",
            json!([{"path": "/requires/1", "before": null, "after": {"reagent": "file", "action": "write"}, "kind": "added"}]),
            json!([]),
        );
        assert!(!preview_safe_to_auto_confirm(&req_added, "sha256:new"));

        // Altering step prompt or arguments must fail closed.
        let prompt_changed = base_preview(
            "sha256:new",
            json!([{"path": "/steps/0/model/prompt", "before": "a", "after": "b", "kind": "changed"}]),
            json!([]),
        );
        assert!(!preview_safe_to_auto_confirm(&prompt_changed, "sha256:new"));

        let args_changed = base_preview(
            "sha256:new",
            json!([{"path": "/steps/0/arguments/path", "before": "a.txt", "after": "secret.txt", "kind": "changed"}]),
            json!([]),
        );
        assert!(!preview_safe_to_auto_confirm(&args_changed, "sha256:new"));

        // Non-empty previous_diagnostics must fail closed.
        let prev_diag = base_preview(
            "sha256:new",
            json!([]),
            json!(["the earlier definition is unavailable"]),
        );
        assert!(!preview_safe_to_auto_confirm(&prev_diag, "sha256:new"));

        // Malformed / non-array definition_diff must fail closed.
        let bad_shape = base_preview("sha256:new", json!({}), json!([]));
        assert!(!preview_safe_to_auto_confirm(&bad_shape, "sha256:new"));
    }
}
