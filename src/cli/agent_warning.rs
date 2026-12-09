use crate::grammar::Op;

// Match only executable basenames, never substrings of a command line.
const AGENTS: &[&str] = &[
    "claude",
    "codex",
    "gemini",
    "antigravity",
    "cursor-agent",
    "aider",
    "opencode",
    "goose",
];

fn owner_command(op: &Op) -> bool {
    let action = op.positionals.first().map(String::as_str);
    match op.verb.as_str() {
        "grant" => action != Some("check") || op.confirm,
        "revoke" | "efface" | "operator" | "charter" | "owner" | "key" | "exhume" => true,
        "petition" => matches!(action, Some("permit" | "deny")),
        "offering" => action == Some("accept"),
        "familiar" => matches!(action, Some("new" | "allow" | "grant")),
        "possess" => action != Some("list"),
        "org" => matches!(action, Some("activate" | "admit" | "charter")),
        "presence" => matches!(action, Some("enroll" | "remove" | "reset" | "write-policy")),
        "witness" => matches!(action, Some("accept" | "drop")),
        "peer" => matches!(action, Some("add" | "remove")),
        "fence" => action == Some("clear"),
        "pact" => matches!(action, Some("agree" | "accept" | "admit")),
        _ => false,
    }
}

fn ancestor(
    start: u32,
    mut read: impl FnMut(u32) -> Option<(u32, Option<String>)>,
) -> Option<String> {
    let mut pid = start;
    // A missing process can race with exit. A hard bound also handles a
    // malformed or cycling ancestry.
    for _ in 0..128 {
        let (parent, name) = read(pid)?;
        if let Some(agent) = name.filter(|name| AGENTS.contains(&name.as_str())) {
            return Some(agent);
        }
        if parent <= 1 || parent == pid {
            break;
        }
        pid = parent;
    }
    None
}

#[cfg(target_os = "linux")]
fn process(pid: u32) -> Option<(u32, Option<String>)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let parent = parent_pid(&stat)?;
    let executable = std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|path| path.file_name()?.to_str().map(str::to_owned));
    Some((parent, executable))
}

#[cfg(any(target_os = "linux", test))]
fn parent_pid(stat: &str) -> Option<u32> {
    // The parenthesized comm field can itself contain spaces or parentheses.
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

#[cfg(not(target_os = "linux"))]
fn process(_: u32) -> Option<(u32, Option<String>)> {
    None
}

pub(crate) fn warning(op: &Op) -> Option<String> {
    if op.help
        || !owner_command(op)
        || std::env::var("SUMMONR_NO_AGENT_WARNING").as_deref() == Ok("1")
    {
        return None;
    }
    let agent = ancestor(std::process::id(), process)?;
    Some(warning_line(&agent))
}

fn warning_line(agent: &str) -> String {
    format!("{agent} is you: https://cold-iced-tea.github.io/summonr/start/agent-isolation.html")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_fits_one_terminal_line() {
        for agent in AGENTS {
            let line = format!("warning: {}", warning_line(agent));
            assert!(line.chars().count() <= 100, "{line}");
            assert!(line.ends_with("start/agent-isolation.html"));
        }
    }

    #[test]
    fn ancestry_matches_nearest_known_executable_and_tolerates_gaps() {
        let read = |pid| match pid {
            42 => Some((40, Some("summonr".into()))),
            40 => Some((20, Some("codex-wrapper".into()))),
            20 => Some((10, Some("claude".into()))),
            10 => Some((1, Some("codex".into()))),
            _ => None,
        };
        assert_eq!(ancestor(42, read).as_deref(), Some("claude"));
        assert_eq!(ancestor(2, read), None);
        assert_eq!(ancestor(42, |_| Some((42, None))), None);
        assert_eq!(parent_pid("42 (tricky ) name) S 40 0 0"), Some(40));
    }

    #[test]
    fn owner_action_detection() {
        let is_owner = |cmd: &str| {
            let args = cmd
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            owner_command(&crate::grammar::parse_cli(&args).unwrap())
        };
        for cmd in [
            "grant notes --confirm",
            "disallow notes --from file --select write_text",
            "unsave notes",
            "efface notes version 2",
            "petition permit p-1",
            "petition deny p-1",
            "proposal accept pr-1",
            "familiar new claude",
            "familiar allow claude notes",
            "operator list",
            "scope show owner",
            "org activate",
            "key show",
            "exhume ./runs.jsonl",
            "launch check",
            "possess check lilith",
        ] {
            assert!(is_owner(cmd), "{cmd}");
        }
        for cmd in [
            "run notes",
            "allow check notes",
            "petition list",
            "proposal show pr-1",
            "familiar show claude",
            "org show claude",
            "launch list",
        ] {
            assert!(!is_owner(cmd), "{cmd}");
        }
    }
}
