//! Owner review of proposed rituals: `offering` (plain `proposal`) `list`,
//! `show ID`, `accept ID`, `reject ID`. The CLI only asks the core; the core
//! decides. Accepting or rejecting belongs to the owner, so nothing here is
//! reachable over MCP.
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::theme::{bold, paint, Ink};
use crate::util::fmt_ago;
use crate::{finish, s};
use serde_json::{json, Value};

/// One parsed proposal command and the core RPC it calls.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Action {
    List,
    Show(String),
    Accept(String),
    Reject(String),
}

impl Action {
    pub(crate) fn rpc(&self) -> (&'static str, Value) {
        match self {
            Action::List => ("proposal_list", json!({})),
            Action::Show(id) => ("proposal_show", json!({"id": id})),
            Action::Accept(id) => ("proposal_accept", json!({"id": id})),
            Action::Reject(id) => ("proposal_reject", json!({"id": id})),
        }
    }
}

const USAGE: &str = "proposal list | proposal show ID | proposal accept ID | proposal reject ID";

/// Read the action from a parsed operation. Only `returning json` / `--json`
/// is a valid clause; an unknown action, a missing or extra ID, or any other
/// clause is an error, never a guess.
pub(crate) fn action(op: &Op) -> Result<Action, RpcErr> {
    let bare = Op { verb: op.verb.clone(), positionals: op.positionals.clone(), json: op.json, ..Op::default() };
    if *op != bare {
        return Err(RpcErr::syntax(format!(
            "proposal commands take only an ID and `returning json` (`--json`): {USAGE}"
        )));
    }
    let mut words = op.positionals.iter().map(String::as_str);
    let verb = words.next();
    let id = words.next();
    if let Some(extra) = words.next() {
        return Err(crate::syntax_at(3, format!(
            "unexpected `{extra}`: proposal commands act on one ID at a time: {USAGE}"
        )));
    }
    let id_for = |what: &str| {
        id.map(String::from)
            .ok_or_else(|| crate::syntax_at(1, format!("`proposal {what}` needs a proposal ID: proposal {what} ID")))
    };
    match verb {
        None | Some("list") => match id {
            None => Ok(Action::List),
            Some(x) => Err(crate::syntax_at(2, format!(
                "`proposal list` takes no ID; to read `{x}` use `proposal show {x}`"
            ))),
        },
        Some("show") => id_for("show").map(Action::Show),
        Some("accept") => id_for("accept").map(Action::Accept),
        Some("reject") => id_for("reject").map(Action::Reject),
        Some(other) => Err(crate::syntax_at(1, format!(
            "unknown proposal operation `{other}`: {USAGE}"
        ))),
    }
}

pub(crate) fn proposal_command(op: &Op, client: &mut Client) -> i32 {
    let act = match action(op) {
        Ok(a) => a,
        Err(e) => return finish(Err(e), op.json, |_| {}),
    };
    let (method, params) = act.rpc();
    let res = client.call(method, params);
    let view: fn(&Value) -> Vec<String> = match act {
        Action::List => list_lines,
        Action::Show(_) => show_lines,
        Action::Accept(_) => accepted_lines,
        Action::Reject(_) => rejected_lines,
    };
    finish(res, op.json, |d| {
        for line in view(d) {
            println!("{line}");
        }
    })
}

/// Make agent-supplied text safe to read in a terminal without changing what
/// it says: C0 controls other than newline, DEL, C1 controls and Unicode bidi
/// formatting characters are shown as `⟦U+XXXX⟧`. `⟦` itself is escaped the
/// same way, so the shown text maps back to exactly one original. The stored
/// bytes and the JSON envelope are never altered; this is display only.
pub(crate) fn escape_for_terminal(text: &str) -> String {
    fn hidden(c: char) -> bool {
        matches!(c,
            '\u{0}'..='\u{9}' | '\u{B}'..='\u{1F}' | '\u{7F}'..='\u{9F}'
            | '\u{61C}' | '\u{200E}' | '\u{200F}'
            | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            | '⟦')
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if hidden(c) {
            out.push_str(&format!("⟦U+{:04X}⟧", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// A field of the reply, escaped for display.
fn field(v: &Value, k: &str) -> String {
    escape_for_terminal(s(v, k))
}

/// Who submitted a proposal: the core's audited `submitter`, shown exactly
/// (escaped for the terminal), with no reading of what kind of identity it is.
pub(crate) fn submitter_label(p: &Value) -> String {
    escape_for_terminal(s(p, "submitter"))
}

fn created_label(p: &Value) -> String {
    p["created"].as_i64().map(fmt_ago).unwrap_or_default()
}

/// The owner's row: `{id, name, hash, status, submitter, created}`.
fn list_row(p: &Value) -> String {
    format!(
        "{}\n  {:<12} {}",
        summary_line(p),
        "",
        paint(Ink::Dim, &format!("by {} · {}", submitter_label(p), created_label(p)))
    )
}

/// `{id, name, hash, status}`, the fields every proposal reply carries.
fn summary_line(p: &Value) -> String {
    format!(
        "  {} {} {} {}",
        bold(Ink::Bone, &format!("{:<12}", field(p, "id"))),
        paint(Ink::Gold, &format!("{:<24}", field(p, "name"))),
        paint(Ink::Dim, &format!("{:<10}", field(p, "status"))),
        paint(Ink::Dim, &field(p, "hash"))
    )
}

fn list_lines(d: &Value) -> Vec<String> {
    let list = d.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return vec![paint(Ink::Dim, "No proposals await review.")];
    }
    let mut out = vec![heading(&format!("{} PROPOSAL(S)", list.len()))];
    out.extend(list.iter().map(list_row));
    out.push(paint(Ink::Dim, "\n  review: summonr proposal show ID\n  decide: summonr proposal accept ID   or   summonr proposal reject ID"));
    out
}

fn heading(s: &str) -> String {
    bold(Ink::Rubric, &format!("{} {s}", crate::theme::ornament()))
}

fn kv(key: &str, value: &str) -> String {
    format!("  {} {value}", paint(Ink::Dim, &format!("{key:<10}")))
}

fn show_lines(d: &Value) -> Vec<String> {
    let id = field(d, "id");
    let mut out = vec![
        heading(&format!("PROPOSAL {id}")),
        kv("name", &field(d, "name")),
        kv("hash", &field(d, "hash")),
        kv("status", &field(d, "status")),
        kv("by", &submitter_label(d)),
        kv("created", &created_label(d)),
        heading("REVIEW · deterministic, computed by the core"),
    ];
    out.extend(review_lines(&d["review"]).into_iter().map(|l| format!("  {l}")));
    out.push(heading("DEFINITION · the proposed source; ⟦U+XXXX⟧ marks an escaped character"));
    out.extend(definition_lines(s(d, "definition")));
    out.push(paint(Ink::Dim, &format!("\n  accept: summonr proposal accept {id}\n  reject: summonr proposal reject {id}")));
    out
}

/// The proposed source line by line, escaped for the terminal.
pub(crate) fn definition_lines(source: &str) -> Vec<String> {
    source.split('\n').map(escape_for_terminal).collect()
}

/// Every field of the review object, in the core's order, nothing dropped.
pub(crate) fn review_lines(review: &Value) -> Vec<String> {
    fn scalar(v: &Value) -> String {
        escape_for_terminal(&match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    }
    fn walk(out: &mut Vec<String>, key: &str, v: &Value, depth: usize) {
        let pad = "  ".repeat(depth);
        let key = escape_for_terminal(key);
        match v {
            Value::Object(m) if m.is_empty() => out.push(format!("{pad}{key}: {{}}")),
            Value::Array(a) if a.is_empty() => out.push(format!("{pad}{key}: none")),
            Value::Object(m) => {
                out.push(format!("{pad}{key}:"));
                for (k, x) in m {
                    walk(out, k, x, depth + 1);
                }
            }
            Value::Array(a) => {
                out.push(format!("{pad}{key}:"));
                for x in a {
                    out.push(format!("{pad}  - {}", scalar(x)));
                }
            }
            _ => out.push(format!("{pad}{key}: {}", scalar(v))),
        }
    }
    let mut out = Vec::new();
    for (k, v) in review.as_object().into_iter().flatten() {
        walk(&mut out, k, v, 0);
    }
    out
}

fn accepted_lines(d: &Value) -> Vec<String> {
    vec![
        format!("{} {} as version {}", paint(Ink::Verdigris, "accepted"), summary_line(d).trim_start(), d["version"]),
        paint(Ink::Dim, "  Accepting inscribes the ritual; it holds no grants. Check them: summonr allow check"),
    ]
}

fn rejected_lines(d: &Value) -> Vec<String> {
    vec![format!("{} {}", paint(Ink::Dim, "rejected"), summary_line(d).trim_start())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grammar::parse;

    fn act(s: &str) -> Result<Action, RpcErr> {
        let args: Vec<String> = s.split_whitespace().map(String::from).collect();
        action(&parse(&args).unwrap_or_else(|e| panic!("{s}: {e}")))
    }

    #[test]
    fn both_spellings_name_the_same_action() {
        for (kw, plain, want) in [
            ("offering list", "proposal list", Action::List),
            ("offering", "proposal", Action::List),
            ("offering show pr-1", "proposal show pr-1", Action::Show("pr-1".into())),
            ("offering accept pr-1", "proposal accept pr-1", Action::Accept("pr-1".into())),
            ("offering reject pr-1", "proposal reject pr-1", Action::Reject("pr-1".into())),
            ("offering show pr-1 returning json", "proposal show pr-1 --json", Action::Show("pr-1".into())),
        ] {
            assert_eq!(act(kw).unwrap(), want, "{kw}");
            assert_eq!(act(plain).unwrap(), want, "{plain}");
        }
    }

    #[test]
    fn actions_call_the_core_rpcs() {
        assert_eq!(Action::List.rpc(), ("proposal_list", json!({})));
        assert_eq!(Action::Show("a".into()).rpc(), ("proposal_show", json!({"id": "a"})));
        assert_eq!(Action::Accept("a".into()).rpc(), ("proposal_accept", json!({"id": "a"})));
        assert_eq!(Action::Reject("a".into()).rpc(), ("proposal_reject", json!({"id": "a"})));
    }

    #[test]
    fn nothing_is_guessed() {
        for bad in [
            "proposal show",
            "proposal accept",
            "proposal reject",
            "proposal list pr-1",
            "proposal accept pr-1 pr-2",
            "proposal approve pr-1",
            "proposal accept --all",
            "proposal reject pr-1 because no",
            "proposal accept pr-1 --model mock/keyword",
            "proposal accept pr-1 --wait",
        ] {
            let args: Vec<String> = bad.split_whitespace().map(String::from).collect();
            if let Ok(op) = parse(&args) {
                let e = action(&op).expect_err(bad);
                assert_eq!(e.exit, 2, "{bad}: invalid input exits 2");
            }
        }
    }

    /// The lines without the theme's colour codes (present when a test runs
    /// with its stdout on a terminal), so only the content is compared.
    fn unpainted(lines: &[String]) -> String {
        let joined = lines.join("\n");
        let mut out = String::new();
        let mut it = joined.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\u{1b}' && it.peek() == Some(&'[') {
                for x in it.by_ref() {
                    if x == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn source_is_shown_with_controls_escaped_and_newlines_kept() {
        let src = "ritual: x\n# ok\u{202E}evil\u{202C}\r\nnote: \u{1b}[2Jgone\u{7}\ttab\u{9b}c\n";
        let lines = definition_lines(src);
        assert_eq!(lines, vec![
            "ritual: x",
            "# ok⟦U+202E⟧evil⟦U+202C⟧⟦U+000D⟧",
            "note: ⟦U+001B⟧[2Jgone⟦U+0007⟧⟦U+0009⟧tab⟦U+009B⟧c",
            "",
        ]);
        // No raw control or bidi character reaches the terminal.
        for l in &lines {
            assert!(!l.chars().any(|c| c.is_control() || ('\u{2066}'..='\u{2069}').contains(&c) || ('\u{202A}'..='\u{202E}').contains(&c)), "{l:?}");
        }
        // Ordinary text, including non-ASCII, is untouched.
        assert_eq!(escape_for_terminal("naïve — 日本 \\u{202E}"), "naïve — 日本 \\u{202E}");
        // The escape bracket is itself escaped, so a source cannot spoof one.
        assert_eq!(escape_for_terminal("⟦U+202E⟧"), "⟦U+27E6⟧U+202E⟧");
        for c in ['\u{61C}', '\u{200E}', '\u{200F}', '\u{2066}', '\u{2069}'] {
            assert_eq!(escape_for_terminal(&c.to_string()), format!("⟦U+{:04X}⟧", c as u32));
        }
    }

    #[test]
    fn show_renders_summary_review_and_source() {
        let d = json!({
            "id": "pr-1", "name": "x\u{202E}", "hash": "abc", "status": "pending", "submitter": "local:uid=1000:pid=42", "created": 0,
            "definition": "ritual: x\nsteps: []\n",
            "review": {"valid": true, "effects": ["file.write_text"], "missing_grants": [], "warnings": ["w\u{1b}"]},
        });
        let text = unpainted(&show_lines(&d));
        for needle in ["pr-1", "x⟦U+202E⟧", "abc", "pending", "valid: true", "by         local:uid=1000:pid=42", "- file.write_text", "missing_grants: none", "- w⟦U+001B⟧", "ritual: x\nsteps: []\n", "proposal accept pr-1"] {
            assert!(text.contains(needle), "{needle:?} in\n{text}");
        }
        assert!(!text.contains('\u{202E}') && !text.contains('\u{1b}'));
    }

    #[test]
    fn list_and_decisions_use_the_contract_fields() {
        let list = json!([
            {"id": "pr-1", "name": "a", "hash": "h1", "status": "pending", "submitter": "local:uid=1000:pid=42", "created": 0},
            {"id": "pr-2", "name": "b", "hash": "h2", "status": "pending", "submitter": "familiar:drafter", "created": 0},
        ]);
        let text = unpainted(&list_lines(&list));
        assert!(text.contains("pr-1") && text.contains("h1") && text.contains("pending"), "{text}");
        // The audited value exactly as the core recorded it.
        assert!(text.contains("by local:uid=1000:pid=42 · "), "{text}");
        assert!(text.contains("by familiar:drafter · "), "{text}");
        assert_eq!(submitter_label(&json!({"submitter": "familiar:drafter"})), "familiar:drafter");
        // Escaped like any agent-supplied text; never reinterpreted.
        assert_eq!(submitter_label(&json!({"submitter": "familiar:a\u{1b}\u{202E}"})), "familiar:a⟦U+001B⟧⟦U+202E⟧");
        assert!(list_lines(&json!([]))[0].contains("No proposals"));
        let acc = unpainted(&accepted_lines(&json!({"id": "pr-1", "name": "a", "hash": "h1", "status": "accepted", "version": 4})));
        assert!(acc.contains("accepted") && acc.contains("as version 4"), "{acc}");
        let rej = unpainted(&rejected_lines(&json!({"id": "pr-1", "name": "a", "hash": "h1", "status": "rejected"})));
        assert!(rej.starts_with("rejected pr-1"), "{rej}");
    }
}
